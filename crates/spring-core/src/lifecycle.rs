//! Application lifecycle: the root context, one-shot runners and long-running
//! servers.
//!
//! Start-up order mirrors the documented Go-Spring phases: beans are created
//! (`Container::refresh`), runners execute in definition order, then servers run
//! in parallel and must all report ready before the application is considered
//! started.

use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::watch;

use crate::bean::BeanDefinition;
use crate::{Container, SpringResult};

use crate::event::now_ms;

/// Cheap-to-clone handle to the application-wide root context.
///
/// It is registered as a bean named `appContext`, so components can inject
/// `Arc<AppContext>` and observe shutdown instead of polling a flag.
#[derive(Clone)]
pub struct AppContext {
    inner: Arc<AppContextInner>,
}

pub(crate) struct AppContextInner {
    started_at_ms: u64,
    state: Mutex<ContextState>,
    condition: Condvar,
    /// Async mirror of `state.cancelled`; async code awaits this instead of
    /// blocking on the condvar.
    cancelled_watch: watch::Sender<bool>,
}

#[derive(Default)]
struct ContextState {
    cancelled: bool,
    reason: Option<String>,
}

impl AppContext {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(AppContextInner {
                started_at_ms: now_ms(),
                state: Mutex::new(ContextState::default()),
                condition: Condvar::new(),
                cancelled_watch: watch::channel(false).0,
            }),
        }
    }

    /// Cancels the context. Safe to call more than once; the first reason wins.
    pub fn cancel(&self) {
        self.cancel_with(None);
    }

    pub fn cancel_with(&self, reason: Option<String>) {
        let mut state = lock(&self.inner.state);
        if state.cancelled {
            return;
        }
        state.cancelled = true;
        state.reason = reason;
        drop(state);
        self.inner.condition.notify_all();
        // Wake async waiters (`cancelled_async`) alongside the condvar.
        self.inner.cancelled_watch.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        lock(&self.inner.state).cancelled
    }

    pub fn cancel_reason(&self) -> Option<String> {
        lock(&self.inner.state).reason.clone()
    }

    /// Blocks until the context is cancelled.
    pub fn cancelled(&self) {
        let mut state = lock(&self.inner.state);
        while !state.cancelled {
            state = self
                .inner
                .condition
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Blocks until the context is cancelled or the timeout expires. Returns
    /// `true` when the context was cancelled.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.inner.state);
        while !state.cancelled {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, result) = self
                .inner
                .condition
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if result.timed_out() && !state.cancelled {
                return false;
            }
        }
        true
    }

    /// Awaits cancellation without blocking the executor thread. The async
    /// counterpart of [`AppContext::cancelled`].
    pub async fn cancelled_async(&self) {
        let mut watch_rx = self.inner.cancelled_watch.subscribe();
        while !*watch_rx.borrow_and_update() {
            // The sender lives as long as the context, so `Err` can only mean
            // every other handle was dropped; treat it as cancelled.
            if watch_rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Awaits cancellation or the timeout, whichever comes first. Returns
    /// `true` when the context was cancelled. The async counterpart of
    /// [`AppContext::wait_timeout`].
    pub async fn wait_timeout_async(&self, timeout: Duration) -> bool {
        let mut watch_rx = self.inner.cancelled_watch.subscribe();
        let deadline = Instant::now() + timeout;
        loop {
            if *watch_rx.borrow_and_update() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match tokio::time::timeout(remaining, watch_rx.changed()).await {
                Ok(Ok(())) => continue,
                Ok(Err(_)) => return true,
                Err(_elapsed) => return *watch_rx.borrow_and_update(),
            }
        }
    }

    pub fn started_at_ms(&self) -> u64 {
        self.inner.started_at_ms
    }

    pub fn uptime_ms(&self) -> u64 {
        now_ms().saturating_sub(self.inner.started_at_ms)
    }

    pub(crate) fn downgrade(&self) -> Weak<AppContextInner> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn upgrade(weak: &Weak<AppContextInner>) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner })
    }
}

impl Default for AppContext {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AppContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppContext")
            .field("started_at_ms", &self.inner.started_at_ms)
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// A one-shot start-up task. Runners execute in definition order after every
/// bean is created and before any server starts; the first failure aborts
/// start-up.
pub trait Runner: Send + Sync {
    fn run(&self, ctx: &AppContext) -> SpringResult<()>;
}

/// The async counterpart of [`Runner`]. Implement this trait to `.await`
/// during start-up; the framework drives it on the shared async runtime
/// (see [`crate::async_rt`]) through [`AsyncRunnerAdapter`].
#[async_trait]
pub trait AsyncRunner: Send + Sync {
    async fn run(&self, ctx: &AppContext) -> SpringResult<()>;
}

/// A long-running service. `run` must block until the context is cancelled or
/// the service exits, and must trigger the ready signal only after it can serve
/// traffic.
pub trait Server: Send + Sync {
    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()>;

    fn stop(&self) -> SpringResult<()>;

    fn name(&self) -> &str {
        "server"
    }

    /// How long shutdown may wait for this server to drain in-flight work
    /// after `stop()`. `None` (the default) waits unboundedly unless a
    /// builder-level [`crate::SpringApplication::drain_timeout`] fallback is
    /// set; a server exceeding its budget is abandoned and recorded with a
    /// `shutdown_timeout` event while the rest of the shutdown proceeds.
    fn drain_timeout(&self) -> Option<Duration> {
        None
    }
}

/// The async counterpart of [`Server`]. The framework drives it on the shared
/// async runtime through [`AsyncServerAdapter`], reusing the same ready barrier
/// and shutdown machinery as sync servers.
#[async_trait]
pub trait AsyncServer: Send + Sync {
    async fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()>;

    fn stop(&self) -> SpringResult<()>;

    fn name(&self) -> &str {
        "server"
    }

    /// Drain budget for shutdown; see [`Server::drain_timeout`].
    fn drain_timeout(&self) -> Option<Duration> {
        None
    }
}

/// Presents an [`AsyncRunner`] as a [`Runner`] so the synchronous runner phase
/// can execute it via [`crate::async_rt::block_on`].
pub struct AsyncRunnerAdapter {
    inner: Arc<dyn AsyncRunner>,
}

impl AsyncRunnerAdapter {
    pub fn new(inner: Arc<dyn AsyncRunner>) -> Self {
        Self { inner }
    }
}

impl Runner for AsyncRunnerAdapter {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        crate::async_rt::block_on(self.inner.run(ctx))
    }
}

/// Presents an [`AsyncServer`] as a [`Server`] so the synchronous server phase
/// (dedicated thread, ready barrier, shutdown) can execute it.
pub struct AsyncServerAdapter {
    inner: Arc<dyn AsyncServer>,
}

impl AsyncServerAdapter {
    pub fn new(inner: Arc<dyn AsyncServer>) -> Self {
        Self { inner }
    }
}

impl Server for AsyncServerAdapter {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        crate::async_rt::block_on(self.inner.run(ctx, ready))
    }

    fn stop(&self) -> SpringResult<()> {
        self.inner.stop()
    }

    fn drain_timeout(&self) -> Option<Duration> {
        self.inner.drain_timeout()
    }
}

/// Barrier shared by every server: once all of them reported ready, the
/// application finishes start-up.
#[derive(Clone)]
pub struct ReadySignal {
    inner: Arc<ReadyInner>,
}

struct ReadyInner {
    state: Mutex<ReadyState>,
    condition: Condvar,
    /// Async mirror of `released`/`aborted` for `wait_async`.
    snapshot: watch::Sender<ReadySnapshot>,
}

#[derive(Clone, Copy)]
struct ReadySnapshot {
    released: bool,
    aborted: bool,
}

struct ReadyState {
    pending: usize,
    ready: usize,
    released: bool,
    aborted: bool,
}

impl ReadySignal {
    /// Creates a barrier waiting for `pending` servers. Public so tests and
    /// embedders can drive `Server::run` outside `SpringApplication`.
    pub fn new(pending: usize) -> Self {
        let initial = ReadySnapshot {
            released: pending == 0,
            aborted: false,
        };
        Self {
            inner: Arc::new(ReadyInner {
                state: Mutex::new(ReadyState {
                    pending,
                    ready: 0,
                    released: pending == 0,
                    aborted: false,
                }),
                condition: Condvar::new(),
                snapshot: watch::channel(initial).0,
            }),
        }
    }

    /// Marks this server ready and waits until every server is ready.
    pub fn trigger_and_wait(&self) {
        self.trigger();
        self.wait();
    }

    /// Marks this server ready and awaits the barrier. The async-friendly
    /// counterpart of [`ReadySignal::trigger_and_wait`] for
    /// [`AsyncServer`] implementations.
    pub async fn trigger_and_wait_async(&self) -> bool {
        self.trigger();
        self.wait_async().await
    }

    pub fn trigger(&self) {
        let snapshot = {
            let mut state = lock(&self.inner.state);
            state.ready = state.ready.saturating_add(1);
            if state.ready >= state.pending {
                state.released = true;
            }
            ReadySnapshot {
                released: state.released,
                aborted: state.aborted,
            }
        };
        self.inner.condition.notify_all();
        self.inner.snapshot.send_replace(snapshot);
    }

    /// Blocks until the barrier is released. Returns `false` when a server
    /// failed to become ready.
    pub fn wait(&self) -> bool {
        let mut state = lock(&self.inner.state);
        while !state.released {
            state = self
                .inner
                .condition
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        !state.aborted
    }

    /// Awaits the barrier without blocking the executor thread. Returns
    /// `false` when a server failed to become ready.
    pub async fn wait_async(&self) -> bool {
        let mut snapshot_rx = self.inner.snapshot.subscribe();
        loop {
            let snapshot = *snapshot_rx.borrow_and_update();
            if snapshot.released {
                return !snapshot.aborted;
            }
            // The sender lives as long as the barrier, so `Err` cannot happen
            // in practice; treat it as released to avoid a hang.
            if snapshot_rx.changed().await.is_err() {
                return true;
            }
        }
    }

    /// Releases the barrier because a server failed.
    pub fn abort(&self) {
        let snapshot = {
            let mut state = lock(&self.inner.state);
            state.aborted = true;
            state.released = true;
            ReadySnapshot {
                released: state.released,
                aborted: state.aborted,
            }
        };
        self.inner.condition.notify_all();
        self.inner.snapshot.send_replace(snapshot);
    }

    pub fn pending(&self) -> usize {
        lock(&self.inner.state).pending
    }

    pub fn is_released(&self) -> bool {
        lock(&self.inner.state).released
    }
}

/// Threads and completion channel for the servers started by
/// [`crate::SpringApplication`].
pub(crate) struct StartedServers {
    pub(crate) servers: Vec<ServerThread>,
    pub(crate) finished: mpsc::Receiver<usize>,
    pub(crate) signal: ReadySignal,
}

pub(crate) struct ServerThread {
    pub(crate) name: String,
    pub(crate) server: Arc<dyn Server>,
    pub(crate) join: Option<std::thread::JoinHandle<()>>,
    pub(crate) done: bool,
}

impl StartedServers {
    /// Blocks until every server reports ready. Returns `false` when one of them
    /// failed first.
    pub(crate) fn wait_ready(&self) -> bool {
        self.signal.wait()
    }
}

struct CompletionGuard {
    index: usize,
    sender: mpsc::Sender<usize>,
    signal: ReadySignal,
}

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        // A server that exits without reporting ready must not leave start-up
        // blocked on the barrier forever.
        if !self.signal.is_released() {
            self.signal.abort();
        }
        let _ = self.sender.send(self.index);
    }
}

pub(crate) fn start_servers(
    container: &Arc<Container>,
    servers: Vec<(String, Arc<dyn Server>)>,
) -> SpringResult<StartedServers> {
    let signal = ReadySignal::new(servers.len());
    let (sender, finished) = mpsc::channel::<usize>();
    let mut threads = Vec::with_capacity(servers.len());

    for (index, (name, server)) in servers.into_iter().enumerate() {
        let ctx = container.context().clone();
        let signal_for_thread = signal.clone();
        let container_for_thread = container.clone();
        let server_for_thread = server.clone();
        let name_for_thread = name.clone();
        let sender = sender.clone();
        let join = std::thread::Builder::new()
            .name(format!("spring-server-{name}"))
            .spawn(move || {
                // Reports completion even if the server panics, so shutdown
                // never waits on a thread that will not signal.
                let _guard = CompletionGuard {
                    index,
                    sender,
                    signal: signal_for_thread.clone(),
                };
                let ready = signal_for_thread.clone();
                match server_for_thread.run(ctx, ready) {
                    Ok(()) => {}
                    Err(error) => {
                        container_for_thread.events().emit(
                            "server_failed",
                            Some(name_for_thread.clone()),
                            error.to_string(),
                        );
                        if !signal_for_thread.is_released() {
                            signal_for_thread.abort();
                        }
                        container_for_thread.request_shutdown();
                    }
                }
            })
            .map_err(|error| {
                crate::SpringError::invalid_definition(format!(
                    "cannot spawn server `{name}`: {error}"
                ))
            })?;
        threads.push(ServerThread {
            name,
            server,
            join: Some(join),
            done: false,
        });
    }

    Ok(StartedServers {
        servers: threads,
        finished,
        signal,
    })
}

/// Built-in bean definitions every application receives.
pub fn builtin_definitions() -> Vec<BeanDefinition> {
    vec![BeanDefinition::builder("appContext")
        .type_name("AppContext")
        .effective_type_name("AppContext")
        .type_id(std::any::TypeId::of::<AppContext>())
        .factory(|ctx| Ok(Arc::new(ctx.context().clone())))
        .source("spring-core", 0)
        .build()]
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_wakes_waiters() {
        let ctx = AppContext::new();
        let waiter = ctx.clone();
        let handle = std::thread::spawn(move || waiter.wait_timeout(Duration::from_secs(5)));
        // Cancel immediately: whether the waiter is already parked or has not
        // yet reached the condvar, both orders observe cancellation (the
        // condvar check runs under the lock). No sleep-based race window.
        ctx.cancel();
        assert!(handle.join().unwrap());
    }

    #[test]
    fn wait_timeout_returns_false_without_cancel() {
        let ctx = AppContext::new();
        assert!(!ctx.wait_timeout(Duration::from_millis(10)));
        assert!(!ctx.is_cancelled());
    }

    #[test]
    fn ready_signal_releases_when_all_servers_report() {
        let signal = ReadySignal::new(2);
        let first = signal.clone();
        let handle = std::thread::spawn(move || {
            first.trigger_and_wait();
        });
        assert!(!signal.is_released());
        signal.trigger_and_wait();
        handle.join().unwrap();
        assert!(signal.is_released());
        assert!(signal.wait());
    }

    #[test]
    fn aborted_ready_signal_returns_false() {
        let signal = ReadySignal::new(1);
        signal.abort();
        assert!(!signal.wait());
    }

    #[test]
    fn cancelled_async_wakes_waiters() {
        let ctx = AppContext::new();
        let waiter = ctx.clone();
        let handle = std::thread::spawn(move || {
            crate::async_rt::block_on(async move {
                waiter.wait_timeout_async(Duration::from_secs(5)).await
            })
        });
        // Same reasoning as the condvar test: cancellation before or after
        // the watcher subscribes is observed (the watch channel holds the
        // latest value), so no sleep-based race window is needed.
        ctx.cancel();
        assert!(handle.join().unwrap());
    }

    #[test]
    fn wait_timeout_async_returns_false_without_cancel() {
        let ctx = AppContext::new();
        assert!(!crate::async_rt::block_on(
            ctx.wait_timeout_async(Duration::from_millis(10))
        ));
        assert!(!ctx.is_cancelled());
    }

    #[test]
    fn ready_signal_wait_async_returns_after_all_triggers() {
        let signal = ReadySignal::new(2);
        let waiter = signal.clone();
        let handle = std::thread::spawn(move || {
            crate::async_rt::block_on(async move {
                waiter.trigger();
                waiter.wait_async().await
            })
        });
        signal.trigger();
        assert!(handle.join().unwrap());
        assert!(signal.is_released());
    }

    #[test]
    fn async_runner_adapter_executes_on_block_on() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Recording {
            ran: Arc<AtomicUsize>,
        }
        #[async_trait]
        impl AsyncRunner for Recording {
            async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
                self.ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let ran = Arc::new(AtomicUsize::new(0));
        let adapter = AsyncRunnerAdapter::new(Arc::new(Recording { ran: ran.clone() }));
        adapter.run(&AppContext::new()).unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }
}
