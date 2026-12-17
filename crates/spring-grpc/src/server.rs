//! The gRPC server: runs tonic services inside the framework's
//! [`AsyncServer`] lifecycle on the shared async runtime.
//!
//! The listener is bound at construction time so port conflicts fail fast
//! during container refresh; readiness is reported through the ready barrier
//! before traffic is served. Shutdown follows the shared server contract:
//! context cancellation or `stop()` starts the graceful drain, and the
//! optional drain budget force-closes the transport when it elapses.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spring::lifecycle::{AppContext, AsyncServer, ReadySignal};
use spring::{async_trait, SpringError, SpringResult};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codegen::{http, Service};
use tonic::server::NamedService;
use tonic::transport::server::Router;
use tonic::transport::Server;

/// Poll interval for the explicit `stop()` flag in the graceful-shutdown
/// future; context cancellation is awaited event-driven. Same cadence as the
/// web adapter.
const STOP_POLL: Duration = Duration::from_millis(200);

/// Serves tonic services with the framework lifecycle. Build through
/// [`GrpcServer::builder`]; services are registered with
/// [`GrpcServerBuilder::add_service`].
pub struct GrpcServer {
    listener: Mutex<Option<std::net::TcpListener>>,
    addr: SocketAddr,
    /// Services accumulated onto the tonic router at build time. `None` is
    /// rejected by [`GrpcServerBuilder::build`].
    router: Option<Router>,
    shutdown: Arc<AtomicBool>,
    drain_timeout: Option<Duration>,
}

impl GrpcServer {
    /// Starts building a server that listens on `addr` (e.g. `:50051`).
    /// The bind happens in [`GrpcServerBuilder::build`] so port conflicts
    /// fail during bean construction.
    pub fn builder(addr: &str) -> SpringResult<GrpcServerBuilder> {
        GrpcServerBuilder::bind(addr)
    }

    /// The bound address; useful when the configured port was `0`.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    fn take_listener(&self) -> SpringResult<std::net::TcpListener> {
        self.listener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| SpringError::Server {
                name: "grpc".to_string(),
                message: "gRPC server was already started".to_string(),
            })
    }
}

/// Incremental builder for [`GrpcServer`].
pub struct GrpcServerBuilder {
    listener: std::net::TcpListener,
    addr: SocketAddr,
    router: Option<Router>,
    drain_timeout: Option<Duration>,
}

impl GrpcServerBuilder {
    /// Binds the listener up front: the design keeps the synchronous bind in
    /// bean construction so a taken port aborts refresh instead of hiding
    /// behind the ready barrier.
    fn bind(addr: &str) -> SpringResult<Self> {
        // `:50051` means "any interface"; binding via `(host, port)` keeps the
        // behaviour explicit and avoids hostname resolution of empty hosts.
        let (host, raw_port) = match addr.rsplit_once(':') {
            Some((host, port)) => (host, port),
            None => (addr, ""),
        };
        let host = if host.is_empty() { "0.0.0.0" } else { host };
        let port: u16 = raw_port.parse().map_err(|_| SpringError::Server {
            name: "grpc".to_string(),
            message: format!("invalid port in listen address `{addr}`"),
        })?;
        let listener =
            std::net::TcpListener::bind((host, port)).map_err(|error| SpringError::Server {
                name: "grpc".to_string(),
                message: format!("cannot bind gRPC server to {addr}: {error}"),
            })?;
        let resolved = listener.local_addr().map_err(|error| SpringError::Server {
            name: "grpc".to_string(),
            message: format!("cannot read local address: {error}"),
        })?;
        Ok(Self {
            listener,
            addr: resolved,
            router: None,
            drain_timeout: None,
        })
    }

    /// Registers one tonic service (e.g.
    /// `pb::greeter_server::GreeterServer::new(impl)`). Call repeatedly for
    /// multi-service servers; the bounds mirror tonic's own
    /// `Router::add_service` so any service tonic accepts compiles here too.
    /// (`axum` appears only in this bound mirror — tonic's `router` feature
    /// already brings it into the dependency tree.)
    pub fn add_service<S>(mut self, service: S) -> Self
    where
        S: Service<http::Request<tonic::body::Body>, Error = std::convert::Infallible>
            + NamedService
            + Clone
            + Send
            + Sync
            + 'static,
        S::Response: axum::response::IntoResponse,
        S::Future: Send + 'static,
    {
        self.router = Some(match self.router.take() {
            Some(router) => router.add_service(service),
            None => Server::builder().add_service(service),
        });
        self
    }

    /// Bounds the graceful drain: after the stop signal, in-flight RPCs have
    /// this long before the transport is force-closed, so one stuck stream
    /// cannot hold up the whole shutdown. Without it, drain waits unboundedly
    /// (or until the application-level drain budget cuts in).
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = Some(timeout);
        self
    }

    /// Finishes construction. Fails when no service was registered — an
    /// empty gRPC server would only ever hold the port.
    pub fn build(self) -> SpringResult<GrpcServer> {
        if self.router.is_none() {
            return Err(SpringError::Server {
                name: "grpc".to_string(),
                message: "no gRPC service registered; call `add_service` at least once".to_string(),
            });
        }
        Ok(GrpcServer {
            listener: Mutex::new(Some(self.listener)),
            addr: self.addr,
            router: self.router,
            shutdown: Arc::new(AtomicBool::new(false)),
            drain_timeout: self.drain_timeout,
        })
    }
}

#[async_trait]
impl AsyncServer for GrpcServer {
    fn name(&self) -> &str {
        "grpc"
    }

    fn drain_timeout(&self) -> Option<Duration> {
        self.drain_timeout
    }

    fn stop(&self) -> SpringResult<()> {
        self.request_shutdown();
        Ok(())
    }

    async fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        let listener = self.take_listener()?;
        // The listener is already bound, so it is safe to report ready; the
        // barrier still waits for every other server before traffic flows.
        ready.trigger_and_wait_async().await;

        listener
            .set_nonblocking(true)
            .map_err(|error| SpringError::Server {
                name: "grpc".to_string(),
                message: format!("cannot switch listener to non-blocking: {error}"),
            })?;
        // Everything async in the application shares one runtime; this future
        // is driven by `AsyncServerAdapter` on that runtime, so the transport
        // registers with the same event loop handlers and beans use.
        let tokio_listener =
            tokio::net::TcpListener::from_std(listener).map_err(|error| SpringError::Server {
                name: "grpc".to_string(),
                message: format!("cannot register listener with the runtime: {error}"),
            })?;

        let router = self
            .router
            .clone()
            .expect("build() rejects servers without services");
        let incoming = TcpListenerStream::new(tokio_listener);

        // Completes when graceful drain starts; a `watch` lets the serve
        // future start the drain budget countdown at the same moment.
        let (drain_started, drain_watch) = tokio::sync::watch::channel(false);
        let shutdown = self.shutdown.clone();
        let shutdown_future = async move {
            tokio::select! {
                _ = ctx.cancelled_async() => {}
                _ = async {
                    loop {
                        if shutdown.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(STOP_POLL).await;
                    }
                } => {}
            }
            let _ = drain_started.send(true);
        };

        // Without a budget the drain is unbounded: graceful shutdown alone
        // decides when in-flight RPCs are done. With one, the serve future is
        // dropped once the budget elapses, closing the listener and any
        // connection that refuses to finish — the same contract as the web
        // adapter.
        let budget = self.drain_timeout;
        let mut drain_watch = drain_watch;
        tokio::select! {
            result = router.serve_with_incoming_shutdown(incoming, shutdown_future) => {
                result.map_err(|error| SpringError::Server {
                    name: "grpc".to_string(),
                    message: format!("tonic serve failed: {error}"),
                })
            }
            _ = async {
                if let Some(budget) = budget {
                    while !*drain_watch.borrow_and_update() {
                        if drain_watch.changed().await.is_err() {
                            break;
                        }
                    }
                    tokio::time::sleep(budget).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_binds_and_resolves_the_address() {
        // An ephemeral port is resolved to the concrete bound port, so the
        // running server knows its real address.
        let builder = GrpcServer::builder("127.0.0.1:0").unwrap();
        assert_eq!(builder.addr.ip().to_string(), "127.0.0.1");
        assert_ne!(builder.addr.port(), 0);
    }

    #[test]
    fn builder_rejects_invalid_addresses() {
        assert!(GrpcServer::builder("127.0.0.1:port").is_err());
    }
}
