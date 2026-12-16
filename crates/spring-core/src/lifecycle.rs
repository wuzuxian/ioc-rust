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

/// A long-running service. `run` must block until the context is cancelled or
/// the service exits, and must trigger the ready signal only after it can serve
/// traffic.
pub trait Server: Send + Sync {
    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()>;

    fn stop(&self) -> SpringResult<()>;

    fn name(&self) -> &str {
        "server"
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
}

struct ReadyState {
    pending: usize,
    ready: usize,
    released: bool,
    aborted: bool,
}

impl ReadySignal {
    pub(crate) fn new(pending: usize) -> Self {
        Self {
            inner: Arc::new(ReadyInner {
                state: Mutex::new(ReadyState {
                    pending,
                    ready: 0,
                    released: pending == 0,
                    aborted: false,
                }),
                condition: Condvar::new(),
            }),
        }
    }

    /// Marks this server ready and waits until every server is ready.
    pub fn trigger_and_wait(&self) {
        self.trigger();
        self.wait();
    }

    pub fn trigger(&self) {
        let mut state = lock(&self.inner.state);
        state.ready = state.ready.saturating_add(1);
        if state.ready >= state.pending {
            state.released = true;
        }
        drop(state);
        self.inner.condition.notify_all();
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

    /// Releases the barrier because a server failed.
    pub fn abort(&self) {
        let mut state = lock(&self.inner.state);
        state.aborted = true;
        state.released = true;
        drop(state);
        self.inner.condition.notify_all();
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
        std::thread::sleep(Duration::from_millis(20));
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
}
