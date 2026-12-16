//! Async runtime integration: async servers/runners through the full
//! application lifecycle, cancellation awaited from async tasks, and
//! `block_on` inside async contexts.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use spring_core::{
    AppContext, AsyncRunner, AsyncRunnerAdapter, AsyncServer, AsyncServerAdapter, BeanDefinition,
    BeanInstance, ReadySignal, Runner, Server, SpringApplication, SpringError, SpringResult,
};

struct RecordingServer {
    ran: Arc<AtomicUsize>,
    stopped: Arc<AtomicUsize>,
}

#[async_trait]
impl AsyncServer for RecordingServer {
    async fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        // Must not block the executor: await the barrier.
        let released = ready.trigger_and_wait_async().await;
        if !released {
            return Err(SpringError::Server {
                name: "recording".to_string(),
                message: "barrier aborted".to_string(),
            });
        }
        ctx.cancelled_async().await;
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        self.stopped.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn name(&self) -> &str {
        "recording"
    }
}

/// Mirrors what the codegen emits for a bean implementing `AsyncServer`.
fn recording_server_definition(ran: Arc<AtomicUsize>, stopped: Arc<AtomicUsize>) -> BeanDefinition {
    BeanDefinition::builder("recordingServer")
        .type_name("RecordingServer")
        .factory(move |_| -> SpringResult<BeanInstance> {
            Ok(Arc::new(RecordingServer {
                ran: ran.clone(),
                stopped: stopped.clone(),
            }) as Arc<dyn Any + Send + Sync>)
        })
        .server(|instance| {
            instance
                .clone()
                .downcast::<RecordingServer>()
                .ok()
                .map(|bean| Arc::new(AsyncServerAdapter::new(bean)) as Arc<dyn Server>)
        })
        .build()
}

#[test]
fn async_server_runs_behind_the_ready_barrier_and_shuts_down() {
    let ran = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));

    let mut app = SpringApplication::builder()
        .definitions(vec![recording_server_definition(
            ran.clone(),
            stopped.clone(),
        )])
        .disable_dashboard()
        .run_async()
        .expect("start-up completes once the async server reports ready");
    assert_eq!(ran.load(Ordering::SeqCst), 1);

    app.shutdown();
    assert_eq!(stopped.load(Ordering::SeqCst), 1);
}

struct RecordingRunner {
    ran: Arc<AtomicUsize>,
}

#[async_trait]
impl AsyncRunner for RecordingRunner {
    async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn async_runner_runs_before_servers_via_the_runner_phase() {
    let ran = Arc::new(AtomicUsize::new(0));
    let server_ran = Arc::new(AtomicUsize::new(0));
    let server_stopped = Arc::new(AtomicUsize::new(0));

    let runner_ran = ran.clone();
    let runner_definition = BeanDefinition::builder("warmupRunner")
        .type_name("RecordingRunner")
        .factory(move |_| -> SpringResult<BeanInstance> {
            Ok(Arc::new(RecordingRunner {
                ran: runner_ran.clone(),
            }) as Arc<dyn Any + Send + Sync>)
        })
        .runner(|instance| {
            instance
                .clone()
                .downcast::<RecordingRunner>()
                .ok()
                .map(|bean| Arc::new(AsyncRunnerAdapter::new(bean)) as Arc<dyn Runner>)
        })
        .build();

    let mut app = SpringApplication::builder()
        .definitions(vec![
            runner_definition,
            recording_server_definition(server_ran.clone(), server_stopped.clone()),
        ])
        .disable_dashboard()
        .run_async()
        .unwrap();

    // Runners finish before servers report ready, so by the time start-up
    // completed the async runner has run.
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    assert_eq!(server_ran.load(Ordering::SeqCst), 1);

    app.shutdown();
    assert_eq!(server_stopped.load(Ordering::SeqCst), 1);
}

#[test]
fn block_on_works_from_inside_a_multithread_runtime() {
    // `block_on` from an async context parks the worker (`block_in_place`);
    // this exercises the path #[tokio::main] applications hit during startup.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .unwrap();
    let outcome = runtime.block_on(async { spring_core::async_rt::block_on(async { 21 * 2 }) });
    assert_eq!(outcome, 42);
}

#[test]
fn cancelled_async_wakes_from_another_thread() {
    let ctx = AppContext::new();
    let waiter = ctx.clone();
    let handle = std::thread::spawn(move || {
        spring_core::async_rt::block_on(async move { waiter.cancelled_async().await })
    });
    std::thread::sleep(Duration::from_millis(20));
    ctx.cancel_with(Some("test".to_string()));
    handle.join().unwrap();
    assert_eq!(ctx.cancel_reason().as_deref(), Some("test"));
}

#[tokio::test(flavor = "multi_thread")]
async fn wait_timeout_async_times_out_without_cancellation() {
    let ctx = AppContext::new();
    assert!(!ctx.wait_timeout_async(Duration::from_millis(20)).await);
    assert!(!ctx.is_cancelled());
}
