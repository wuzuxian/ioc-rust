//! The shared tokio runtime every async feature of the framework runs on.
//!
//! Bean factories declared `async`, [`crate::AsyncRunner`]/[`crate::AsyncServer`]
//! implementations and async web handlers are all driven by a single runtime so
//! async IO resources created in one place can be awaited from another without
//! crossing runtime boundaries.
//!
//! The default is a lazily created multi-thread runtime owned by the framework.
//! Applications that already run inside tokio (typically under `#[tokio::main]`)
//! can unify everything onto their own runtime with
//! [`crate::SpringApplication::builder().runtime(handle)`](crate::SpringApplication::runtime).

use std::future::Future;
use std::sync::{OnceLock, RwLock, RwLockReadGuard};

use tokio::runtime::{Handle, Runtime};

static GLOBAL_RUNTIME: OnceLock<Runtime> = OnceLock::new();
static CONFIGURED: RwLock<Option<Handle>> = RwLock::new(None);

/// Runtime used when nothing was configured. Owned by the framework so the
/// entry point stays a plain `fn main()`.
fn global_runtime() -> &'static Runtime {
    GLOBAL_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .thread_name("spring-async")
            .enable_all()
            .build()
            .expect("framework async runtime must start")
    })
}

/// Installs the runtime handle every async feature should run on. Called by
/// [`crate::SpringApplication::runtime`]; the last call before start-up wins.
pub fn configure_runtime(handle: Handle) {
    let mut configured = CONFIGURED
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *configured = Some(handle);
}

/// The handle async bean factories, runners, servers and web handlers run on:
/// the configured handle if one was installed, otherwise the built-in runtime.
pub fn runtime_handle() -> Handle {
    lock()
        .clone()
        .unwrap_or_else(|| global_runtime().handle().clone())
}

/// Drives `future` to completion from synchronous code.
///
/// - Called from a plain thread (bean factories, runners, server threads) it
///   blocks on the configured or built-in runtime.
/// - Called from inside an async context (e.g. `#[tokio::main]` calling
///   `SpringApplication::start`) it parks the current worker with
///   `block_in_place`, which requires a multi-thread runtime flavor.
pub fn block_on<F: Future>(future: F) -> F::Output {
    match Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(future)),
        Err(_) => runtime_handle().block_on(future),
    }
}

/// Future bound used by the framework's async traits.
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn lock() -> RwLockReadGuard<'static, Option<Handle>> {
    CONFIGURED
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Duration;

    // `configure_runtime` mutates process-global state; keep these tests
    // serial so they cannot race each other's block_on calls.
    static RUNTIME_LOCK: Mutex<()> = Mutex::new(());

    fn lock_runtime() -> MutexGuard<'static, ()> {
        RUNTIME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn block_on_runs_futures_without_ambient_runtime() {
        let _guard = lock_runtime();
        let outcome = block_on(async { 21 * 2 });
        assert_eq!(outcome, 42);
    }

    #[test]
    fn block_on_can_await_timers() {
        let _guard = lock_runtime();
        block_on(async {
            tokio::time::sleep(Duration::from_millis(5)).await;
        });
    }

    #[test]
    fn global_runtime_executes_spawned_tasks() {
        let _guard = lock_runtime();
        let counter = Arc::new(AtomicUsize::new(0));
        let inner = counter.clone();
        runtime_handle().spawn(async move {
            inner.fetch_add(1, Ordering::SeqCst);
        });
        block_on(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn configured_handle_takes_precedence() {
        let _guard = lock_runtime();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        configure_runtime(runtime.handle().clone());
        let counter = Arc::new(AtomicUsize::new(0));
        let inner = counter.clone();
        runtime_handle().spawn(async move {
            inner.fetch_add(1, Ordering::SeqCst);
        });
        block_on(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        // Restore the built-in runtime while this runtime is still alive, so
        // later lookups never resolve to a shut-down runtime.
        configure_runtime(global_runtime().handle().clone());
    }
}
