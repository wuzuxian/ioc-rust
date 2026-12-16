use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spring_core::lifecycle::{AppContext, ReadySignal, Runner, Server};
use spring_core::{
    BeanDefinition, Config, Container, SpringApplication, SpringError, SpringResult, WiringInfo,
};

fn record(log: &Arc<Mutex<Vec<String>>>, entry: impl Into<String>) {
    log.lock().unwrap().push(entry.into());
}

#[test]
fn destroy_runs_in_reverse_creation_order() {
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let log_for_dep = log.clone();
    let dep = BeanDefinition::builder("dep")
        .factory(|_| Ok(Arc::new(String::from("dep"))))
        .destroy(move |_| {
            log_for_dep.lock().unwrap().push("destroy:dep".to_string());
            Ok(())
        })
        .build();

    let log_for_consumer = log.clone();
    let consumer = BeanDefinition::builder("consumer")
        .dependencies(["dep"])
        .factory(|ctx| {
            let dep: Arc<String> = ctx.require("dep")?;
            Ok(Arc::new(format!("consumer({dep})")))
        })
        .destroy(move |_| {
            log_for_consumer
                .lock()
                .unwrap()
                .push("destroy:consumer".to_string());
            Ok(())
        })
        .build();

    let container = Container::new(Default::default(), vec![dep, consumer]).unwrap();
    container.refresh().unwrap();
    container.close();

    // `dep` was created first, so it is destroyed last.
    assert_eq!(
        *log.lock().unwrap(),
        vec!["destroy:consumer".to_string(), "destroy:dep".to_string()]
    );
}

#[test]
fn destroy_errors_are_reported_but_do_not_block_close() {
    let definition = BeanDefinition::builder("fragile")
        .factory(|_| Ok(Arc::new(1u8)))
        .destroy(|_| Err(SpringError::lifecycle("fragile", "destroy", "boom")))
        .build();
    let container = Container::new(Default::default(), vec![definition]).unwrap();
    container.refresh().unwrap();
    container.close();

    let events = container.events().tail(50);
    assert!(
        events.iter().any(|event| event.kind == "destroy_failed"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| event.kind == "closed"),
        "{events:?}"
    );
}

#[test]
fn close_is_idempotent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_hook = calls.clone();
    let definition = BeanDefinition::builder("once")
        .factory(|_| Ok(Arc::new(1u8)))
        .destroy(move |_| {
            calls_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .build();
    let container = Container::new(Default::default(), vec![definition]).unwrap();
    container.refresh().unwrap();
    container.close();
    container.close();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct RecordingRunner {
    name: String,
    log: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl Runner for RecordingRunner {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        assert!(!ctx.is_cancelled());
        record(&self.log, format!("run:{}", self.name));
        if self.fail {
            return Err(SpringError::runner("boom", "runner exploded"));
        }
        Ok(())
    }
}

fn runner_definition(runner: RecordingRunner) -> BeanDefinition {
    let runner = Arc::new(runner);
    BeanDefinition::builder("recordingRunner")
        .type_name("RecordingRunner")
        .factory(move |_| Ok(runner.clone() as Arc<dyn std::any::Any + Send + Sync>))
        .runner(move |instance| {
            let bean = instance.clone().downcast::<RecordingRunner>().ok()?;
            Some(bean as Arc<dyn Runner>)
        })
        .build()
}

#[test]
fn runners_execute_before_startup_completes() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let runner = RecordingRunner {
        name: "one".to_string(),
        log: log.clone(),
        fail: false,
    };
    let mut started = SpringApplication::builder()
        .definitions(vec![runner_definition(runner)])
        .start()
        .unwrap();
    started.shutdown();

    assert_eq!(*log.lock().unwrap(), vec!["run:one".to_string()]);
}

#[test]
fn runner_failure_aborts_startup_and_destroys_beans() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let runner = RecordingRunner {
        name: "boom".to_string(),
        log: log.clone(),
        fail: true,
    };
    let destroyed = Arc::new(AtomicUsize::new(0));
    let destroyed_for_hook = destroyed.clone();
    let service = BeanDefinition::builder("service")
        .factory(|_| Ok(Arc::new(1u8)))
        .destroy(move |_| {
            destroyed_for_hook.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .build();

    let error = SpringApplication::builder()
        .definitions(vec![service, runner_definition(runner)])
        .start()
        .err()
        .expect("start-up must fail when a runner fails");

    assert!(error.to_string().contains("runner"), "{error}");
    assert_eq!(
        destroyed.load(Ordering::SeqCst),
        1,
        "beans must be destroyed"
    );
}

struct RecordingServer {
    name: String,
    log: Arc<Mutex<Vec<String>>>,
    ready: Arc<AtomicUsize>,
}

impl Server for RecordingServer {
    fn name(&self) -> &str {
        &self.name
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        record(&self.log, format!("start:{}", self.name));
        std::thread::sleep(Duration::from_millis(30));
        self.ready.fetch_add(1, Ordering::SeqCst);
        ready.trigger_and_wait();
        record(&self.log, format!("serving:{}", self.name));
        ctx.cancelled();
        record(&self.log, format!("stop:{}", self.name));
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        record(&self.log, format!("stop-called:{}", self.name));
        Ok(())
    }
}

fn server_definition(
    name: &str,
    log: Arc<Mutex<Vec<String>>>,
    ready: Arc<AtomicUsize>,
) -> BeanDefinition {
    let server = Arc::new(RecordingServer {
        name: name.to_string(),
        log,
        ready,
    });
    BeanDefinition::builder(name)
        .type_name("RecordingServer")
        .factory(move |_| Ok(server.clone() as Arc<dyn std::any::Any + Send + Sync>))
        .server(move |instance| {
            instance
                .clone()
                .downcast::<RecordingServer>()
                .ok()
                .map(|bean| bean as Arc<dyn Server>)
        })
        .build()
}

#[test]
fn servers_start_in_parallel_and_gate_startup_on_ready() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let ready = Arc::new(AtomicUsize::new(0));

    let mut started = SpringApplication::builder()
        .definitions(vec![
            server_definition("alpha", log.clone(), ready.clone()),
            server_definition("beta", log.clone(), ready.clone()),
        ])
        .start()
        .unwrap();

    assert_eq!(
        ready.load(Ordering::SeqCst),
        2,
        "start() must not return before every server reports ready"
    );

    started.shutdown();

    let log = log.lock().unwrap().clone();
    assert!(log.contains(&"serving:alpha".to_string()), "{log:?}");
    assert!(log.contains(&"serving:beta".to_string()), "{log:?}");
    assert!(log.contains(&"stop-called:alpha".to_string()), "{log:?}");
    assert!(log.contains(&"stop:alpha".to_string()), "{log:?}");
}

#[test]
fn app_context_is_injectable_as_a_bean() {
    let captured: Arc<Mutex<Option<AppContext>>> = Arc::new(Mutex::new(None));
    let captured_for_factory = captured.clone();
    let service = BeanDefinition::builder("ctxHolder")
        .type_name("CtxHolder")
        .factory(move |ctx| {
            let app_context: Arc<AppContext> = ctx.require("appContext")?;
            *captured_for_factory.lock().unwrap() = Some(app_context.as_ref().clone());
            Ok(Arc::new(app_context))
        })
        .build();

    let mut started = SpringApplication::builder()
        .definitions(vec![service])
        .start()
        .unwrap();

    let context = captured
        .lock()
        .unwrap()
        .clone()
        .expect("appContext bean must be injectable");
    assert!(!context.is_cancelled());

    started.shutdown();
    assert!(
        context.is_cancelled(),
        "shutdown must cancel the injected root context"
    );
}

#[test]
fn shutdown_cancels_context_before_destroying_beans() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_for_destroy = log.clone();
    let holder: Arc<Mutex<Option<AppContext>>> = Arc::new(Mutex::new(None));
    let holder_for_factory = holder.clone();

    let service = BeanDefinition::builder("watcher")
        .factory(move |ctx| {
            let app_context: Arc<AppContext> = ctx.require("appContext")?;
            *holder_for_factory.lock().unwrap() = Some(app_context.as_ref().clone());
            Ok(Arc::new(app_context))
        })
        .destroy(move |instance| {
            let app_context = instance
                .downcast_ref::<Arc<AppContext>>()
                .expect("watcher holds the root context");
            let state = if app_context.is_cancelled() {
                "cancelled"
            } else {
                "running"
            };
            log_for_destroy.lock().unwrap().push(state.to_string());
            Ok(())
        })
        .build();

    let mut started = SpringApplication::builder()
        .definitions(vec![service])
        .start()
        .unwrap();
    started.shutdown();

    assert_eq!(*log.lock().unwrap(), vec!["cancelled".to_string()]);
    assert!(holder.lock().unwrap().as_ref().unwrap().is_cancelled());
}

struct CancellingRunner {
    delay: Duration,
}

impl Runner for CancellingRunner {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        let context = ctx.clone();
        let delay = self.delay;
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            context.cancel();
        });
        Ok(())
    }
}

fn cancelling_runner_definition(delay: Duration) -> BeanDefinition {
    let runner = Arc::new(CancellingRunner { delay });
    BeanDefinition::builder("cancellingRunner")
        .type_name("CancellingRunner")
        .factory(move |_| Ok(runner.clone() as Arc<dyn std::any::Any + Send + Sync>))
        .runner(|instance| {
            instance
                .clone()
                .downcast::<CancellingRunner>()
                .ok()
                .map(|bean| bean as Arc<dyn Runner>)
        })
        .build()
}

#[test]
fn run_blocks_until_shutdown_without_dashboard() {
    let started = std::time::Instant::now();
    let result = SpringApplication::builder()
        .definitions(vec![cancelling_runner_definition(Duration::from_millis(
            60,
        ))])
        .disable_dashboard()
        .run(|_| Ok(()));

    assert!(result.is_ok(), "{result:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(60),
        "run() must block even when the dashboard is disabled"
    );
}

struct FailingServer {
    panic_instead: bool,
}

impl Server for FailingServer {
    fn run(&self, _ctx: AppContext, _ready: ReadySignal) -> SpringResult<()> {
        if self.panic_instead {
            panic!("server panicked before reporting ready");
        }
        Err(SpringError::server("failing", "boom"))
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}

fn failing_server_definition(panic_instead: bool) -> BeanDefinition {
    let server = Arc::new(FailingServer { panic_instead });
    BeanDefinition::builder("failingServer")
        .type_name("FailingServer")
        .factory(move |_| Ok(server.clone() as Arc<dyn std::any::Any + Send + Sync>))
        .server(|instance| {
            instance
                .clone()
                .downcast::<FailingServer>()
                .ok()
                .map(|bean| bean as Arc<dyn Server>)
        })
        .build()
}

#[test]
fn server_failure_aborts_startup() {
    let error = SpringApplication::builder()
        .definitions(vec![failing_server_definition(false)])
        .start()
        .err()
        .expect("a failing server must abort start-up");
    assert!(error.to_string().contains("server"), "{error}");
}

#[test]
fn panicking_server_does_not_hang_startup() {
    let error = SpringApplication::builder()
        .definitions(vec![failing_server_definition(true)])
        .start()
        .err()
        .expect("a panicking server must abort start-up");
    assert!(error.to_string().contains("ready"), "{error}");
}

/// A server that acknowledges `stop()` but refuses to leave its run loop, so
/// only the drain budget can keep shutdown moving.
struct StuckServer {
    log: Arc<Mutex<Vec<String>>>,
}

impl Server for StuckServer {
    fn name(&self) -> &str {
        "stuck"
    }

    fn drain_timeout(&self) -> Option<Duration> {
        Some(Duration::from_millis(250))
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        record(&self.log, "start:stuck");
        ready.trigger_and_wait();
        ctx.cancelled();
        record(&self.log, "cancelled:stuck");
        loop {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop(&self) -> SpringResult<()> {
        record(&self.log, "stop-called:stuck");
        Ok(())
    }
}

struct HealthyServer {
    log: Arc<Mutex<Vec<String>>>,
}

impl Server for HealthyServer {
    fn name(&self) -> &str {
        "healthy"
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        record(&self.log, "start:healthy");
        ready.trigger_and_wait();
        record(&self.log, "serving:healthy");
        ctx.cancelled();
        record(&self.log, "stop:healthy");
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        record(&self.log, "stop-called:healthy");
        Ok(())
    }
}

#[test]
fn shutdown_abandons_servers_that_exceed_their_drain_budget() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let destroyed = Arc::new(AtomicBool::new(false));

    let stuck = Arc::new(StuckServer { log: log.clone() });
    let healthy = Arc::new(HealthyServer { log: log.clone() });

    let mut started = SpringApplication::builder()
        .definitions(vec![
            BeanDefinition::builder("stuckServer")
                .type_name("StuckServer")
                .factory(move |_| Ok(stuck.clone() as Arc<dyn std::any::Any + Send + Sync>))
                .server(|instance| {
                    instance
                        .clone()
                        .downcast::<StuckServer>()
                        .ok()
                        .map(|bean| bean as Arc<dyn Server>)
                })
                .build(),
            BeanDefinition::builder("healthyServer")
                .type_name("HealthyServer")
                .factory(move |_| Ok(healthy.clone() as Arc<dyn std::any::Any + Send + Sync>))
                .server(|instance| {
                    instance
                        .clone()
                        .downcast::<HealthyServer>()
                        .ok()
                        .map(|bean| bean as Arc<dyn Server>)
                })
                .destroy({
                    let destroyed = destroyed.clone();
                    move |_| {
                        destroyed.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                })
                .build(),
        ])
        .start()
        .expect("both servers should become ready");

    // `start()` returns as soon as the ready barrier releases; the healthy
    // server logs "serving" right after, so poll briefly for it.
    let serving = (0..100).any(|_| {
        if log.lock().unwrap().contains(&"serving:healthy".to_string()) {
            true
        } else {
            std::thread::sleep(Duration::from_millis(10));
            false
        }
    });
    assert!(
        serving,
        "healthy server should reach its serving state, log: {:#?}",
        log.lock().unwrap()
    );

    let began = Instant::now();
    started.shutdown();
    let elapsed = began.elapsed();
    // Without the drain budget this would hang forever; with it, shutdown
    // finishes shortly after the budget expires.
    assert!(
        elapsed < Duration::from_secs(3),
        "shutdown should finish shortly after the drain budget, took {elapsed:?}"
    );

    let entries = log.lock().unwrap().clone();
    // The healthy server drained completely while the stuck one was waiting.
    assert!(
        entries.contains(&"stop:healthy".to_string()),
        "healthy server should exit cleanly, log: {entries:?}"
    );
    assert!(
        entries.contains(&"stop-called:stuck".to_string()),
        "stop() must still reach the stuck server, log: {entries:?}"
    );

    // The event stream records which server exceeded its budget.
    let events = started.context().events().tail(100);
    let timeout_event = events
        .iter()
        .find(|event| event.kind == "shutdown_timeout")
        .expect("shutdown_timeout should be recorded");
    assert_eq!(
        timeout_event.bean.as_deref(),
        Some("stuckServer"),
        "the stuck server should be named, events: {events:?}"
    );

    // The destroy phase still runs after the abandoned server is given up on.
    assert!(
        destroyed.load(Ordering::SeqCst),
        "beans should be destroyed even when a server was abandoned"
    );
}

/// `#[bean] async fn -> SpringResult<Arc<dyn AsyncServer>>` stores the trait
/// object behind a sized `Arc<Arc<dyn _>>` wrapper (generated code mirrors
/// this shape), so the caster unwraps it and the adapter drives it.
#[test]
fn trait_object_async_server_runs_and_shuts_down() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use spring_core::lifecycle::AsyncServer;

    struct TinyGrpc {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl AsyncServer for TinyGrpc {
        async fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
            self.started.store(true, Ordering::SeqCst);
            ready.trigger_and_wait_async().await;
            ctx.cancelled_async().await;
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&self) -> SpringResult<()> {
            Ok(())
        }
    }

    let started = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    let server = Arc::new(TinyGrpc {
        started: started.clone(),
        stopped: stopped.clone(),
    });

    // The generated factory wraps the fat pointer once more so `Any`
    // downcasts (which need `Sized`) can recover it.
    let mut app = SpringApplication::builder()
        .definitions(vec![BeanDefinition::builder("grpcServer")
            .type_name("AsyncServer")
            .factory(move |_| {
                Ok(
                    Arc::new(server.clone() as Arc<dyn spring_core::AsyncServer>)
                        as Arc<dyn std::any::Any + Send + Sync>,
                )
            })
            .server(|instance| {
                instance
                    .clone()
                    .downcast::<Arc<dyn spring_core::AsyncServer>>()
                    .ok()
                    .map(Arc::unwrap_or_clone)
                    .map(|server| {
                        Arc::new(spring_core::AsyncServerAdapter::new(server)) as Arc<dyn Server>
                    })
            })
            .build()])
        .start()
        .expect("trait-object async server should start");

    assert!(
        started.load(Ordering::SeqCst),
        "the adapter should drive the async server"
    );
    // Injection-shaped access mirrors the generated `require` expression.
    let handle = app
        .context()
        .require::<Arc<dyn spring_core::AsyncServer>>("grpcServer")
        .expect("the wrapper should downcast back to Arc<dyn AsyncServer>");
    let _ = Arc::unwrap_or_clone(handle);

    app.shutdown();
    assert!(
        stopped.load(Ordering::SeqCst),
        "the async server should observe cancellation and stop"
    );
}

/// `Lazy<T>` wiring: factories hand the container fill steps, which run at
/// the end of refresh — the exact shape the generated code emits — so beans
/// referencing each other only through lazy slots start cleanly.
#[test]
fn lazy_cycle_wires_after_refresh() {
    use spring_core::{lazy, Lazy};

    struct A {
        peer: Lazy<B>,
    }
    struct B {
        peer: Lazy<A>,
    }

    let definitions = vec![
        BeanDefinition::builder("a")
            .factory(move |ctx| {
                let (peer, slot) = lazy::pending::<B>();
                ctx.defer_fill(Box::new(move |ctx| {
                    let dependency: Arc<B> = ctx.require("b")?;
                    slot.fill(dependency);
                    Ok(())
                }));
                Ok(Arc::new(A { peer }) as Arc<dyn std::any::Any + Send + Sync>)
            })
            .build(),
        BeanDefinition::builder("b")
            .factory(move |ctx| {
                let (peer, slot) = lazy::pending::<A>();
                ctx.defer_fill(Box::new(move |ctx| {
                    let dependency: Arc<A> = ctx.require("a")?;
                    slot.fill(dependency);
                    Ok(())
                }));
                Ok(Arc::new(B { peer }) as Arc<dyn std::any::Any + Send + Sync>)
            })
            .build(),
    ];

    let mut app = SpringApplication::builder()
        .definitions(definitions)
        .start()
        .expect("a fully lazy cycle should start");

    let a = app.context().require::<A>("a").unwrap();
    let b = app.context().require::<B>("b").unwrap();
    assert!(a.peer.is_filled(), "fill phase should have run");
    assert!(b.peer.is_filled());
    // The slots point at each other's instances.
    let peer_of_a = a.peer.get().unwrap().clone();
    assert!(Arc::ptr_eq(&peer_of_a, &b));

    app.shutdown();
}

#[test]
fn created_events_carry_structured_wiring_fields() {
    let definition = BeanDefinition::builder("greeter")
        .type_name("Greeter")
        .wiring(vec![WiringInfo {
            owner: "greeter".to_string(),
            site: "field `repository`".to_string(),
            requested: "trait `GreetingRepository`".to_string(),
            candidates: vec!["alpha".to_string(), "beta".to_string()],
            selected: vec!["beta".to_string()],
            reason: "primary candidate".to_string(),
        }])
        .factory(|_| Ok(Arc::new(String::from("hi")) as Arc<dyn std::any::Any + Send + Sync>))
        .build();
    let container = Container::new(Config::empty(), vec![definition]).unwrap();
    container.refresh().unwrap();

    let created = container
        .events()
        .tail(200)
        .into_iter()
        .find(|event| event.kind == "created" && event.bean.as_deref() == Some("greeter"))
        .expect("created event should be recorded");
    assert_eq!(created.owner.as_deref(), Some("greeter"));
    assert_eq!(
        created.candidates,
        vec!["alpha".to_string(), "beta".to_string()]
    );
    assert_eq!(created.selected, vec!["beta".to_string()]);

    container.close();
}
