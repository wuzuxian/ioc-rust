use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spring_core::lifecycle::{AppContext, ReadySignal, Runner, Server};
use spring_core::{BeanDefinition, Container, SpringApplication, SpringError, SpringResult};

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
