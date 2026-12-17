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

/// Tunables applied to the tonic transport builder. All optional: absent
/// values keep tonic's defaults, so the starter stays out of the way.
#[derive(Clone, Debug, Default)]
pub struct GrpcOptions {
    /// Per-request timeout (tonic's `Server::timeout`); requests exceeding it
    /// fail with `DEADLINE_EXCEEDED`.
    pub request_timeout: Option<Duration>,
    /// HTTP/2 keepalive ping interval (tonic's
    /// `http2_keepalive_interval`); pairs with
    /// [`GrpcOptions::keepalive_timeout`].
    pub keepalive_interval: Option<Duration>,
    /// How long to wait for a keepalive ping acknowledgement before closing
    /// the connection (tonic's `http2_keepalive_timeout`).
    pub keepalive_timeout: Option<Duration>,
    /// Maximum concurrent streams per HTTP/2 connection (tonic's
    /// `max_concurrent_streams`).
    pub max_concurrent_streams: Option<u32>,
    /// Enable the gRPC health service (`grpc.health.v1.Health`). Requires the
    /// `health` feature; a no-op with a build-time error otherwise.
    pub health: bool,
    /// Enable server reflection (`grpc.reflection.v1.ServerReflection`) so
    /// tools like grpcurl discover services without the proto files.
    /// Requires the `reflection` feature. Reflection only knows the services
    /// whose descriptors it is given: pass the encoded `FileDescriptorSet`
    /// (tonic-prost-build emits one when configured with
    /// `.file_descriptor_set_path(...)`) via
    /// [`GrpcOptions::reflection_descriptors`].
    pub reflection: bool,
    /// Encoded `FileDescriptorSet` bytes backing reflection. Without them
    /// reflection still serves (and lists) its own service, but cannot
    /// describe the application's.
    pub reflection_descriptors: Option<&'static [u8]>,
}

/// Serves tonic services with the framework lifecycle. Build through
/// [`GrpcServer::builder`]; services are registered with
/// [`GrpcServerBuilder::add_service`].
pub struct GrpcServer {
    listener: Mutex<Option<std::net::TcpListener>>,
    addr: SocketAddr,
    /// The fully assembled tonic router (transport tunables and surfaces
    /// already applied). Built once in `build`, cloned per `run`.
    router: Router,
    /// Names of the application's services; the health reporter reports
    /// each as SERVING once the ready barrier opens.
    service_names: Vec<String>,
    #[cfg(feature = "health")]
    health: Option<tonic_health::server::HealthReporter>,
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
///
/// Services are collected as boxed tower services rather than registered on
/// the tonic router immediately: transport tunables (`Server::timeout`,
/// keepalive, …) only exist on the `Server` builder, and adding a service
/// turns it into a `Router` without reaching back to the transport. So the
/// builder defers all registration to `build`, where the configured
/// `Server` finally takes the stage with every surface attached.
pub struct GrpcServerBuilder {
    listener: std::net::TcpListener,
    addr: SocketAddr,
    /// Services in registration order, applied at `build`.
    services: Vec<Box<dyn DeferredService>>,
    options: GrpcOptions,
    service_names: Vec<String>,
    drain_timeout: Option<Duration>,
}

/// One deferred service registration.
///
/// tonic's `Server::add_service` yields a `Router` and later services chain
/// onto that router; transport tunables only exist on the `Server`. Since
/// the builder accepts services in any order but tunables arrive separately,
/// registrations are deferred to `build`, where the configured `Server` is
/// final. This trait is the type-erased form of that deferral.
trait DeferredService: Send + Sync {
    fn register(&self, server: &Server, router: Option<Router>) -> Router;
}

impl<S> DeferredService for S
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
    fn register(&self, server: &Server, router: Option<Router>) -> Router {
        match router {
            Some(router) => router.add_service(self.clone()),
            None => server.clone().add_service(self.clone()),
        }
    }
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
            services: Vec::new(),
            options: GrpcOptions::default(),
            service_names: Vec::new(),
            drain_timeout: None,
        })
    }

    /// Applies transport tunables (request timeout, keepalive, stream
    /// limits) and the optional health/reflection surfaces. Chain in any
    /// position; the builder defers application to `build`.
    pub fn options(mut self, options: GrpcOptions) -> Self {
        self.options = options;
        self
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
        self.service_names.push(S::NAME.to_string());
        // Deferred registration: the configured `Server` is only final at
        // `build`, and a `Router` cannot carry transport tunables back.
        self.services.push(Box::new(service));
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

    /// Finishes construction: applies transport tunables, attaches the optional
    /// health/reflection surfaces, then registers the collected services. Fails
    /// when no service was registered — an empty gRPC server would only ever
    /// hold the port — and when a feature-gated surface (health/reflection) is
    /// requested without its cargo feature.
    pub fn build(self) -> SpringResult<GrpcServer> {
        if self.services.is_empty() {
            return Err(SpringError::Server {
                name: "grpc".to_string(),
                message: "no gRPC service registered; call `add_service` at least once".to_string(),
            });
        }
        #[cfg(not(feature = "health"))]
        if self.options.health {
            return Err(SpringError::Server {
                name: "grpc".to_string(),
                message: "health checking was requested but spring-grpc was built without its \
                          `health` feature; enable it with `spring-grpc = { features = [\"health\"] }`"
                    .to_string(),
            });
        }
        #[cfg(not(feature = "reflection"))]
        if self.options.reflection {
            return Err(SpringError::Server {
                name: "grpc".to_string(),
                message: "server reflection was requested but spring-grpc was built without its \
                          `reflection` feature; enable it with \
                          `spring-grpc = { features = [\"reflection\"] }`"
                    .to_string(),
            });
        }

        // Transport tunables first: they live on the `Server` builder, which
        // the first `add_service` converts into the router.
        let mut server = Server::builder();
        if let Some(timeout) = self.options.request_timeout {
            server = server.timeout(timeout);
        }
        if let Some(interval) = self.options.keepalive_interval {
            server = server.http2_keepalive_interval(Some(interval));
        }
        if let Some(timeout) = self.options.keepalive_timeout {
            server = server.http2_keepalive_timeout(Some(timeout));
        }
        if let Some(max_streams) = self.options.max_concurrent_streams {
            server = server.max_concurrent_streams(Some(max_streams));
        }

        // Surfaces come first so their names are part of the server's
        // service set, then the application's services in call order.
        let mut router: Option<Router> = None;

        #[cfg(feature = "health")]
        let health = if self.options.health {
            let (reporter, service) = tonic_health::server::health_reporter();
            router = Some(match router.take() {
                Some(router) => router.add_service(service),
                None => server.clone().add_service(service),
            });
            Some(reporter)
        } else {
            None
        };

        #[cfg(feature = "reflection")]
        if self.options.reflection {
            let mut builder = tonic_reflection::server::Builder::configure();
            if let Some(descriptors) = self.options.reflection_descriptors {
                builder = builder.register_encoded_file_descriptor_set(descriptors);
            }
            // Advertise the registered services by name so reflection lists
            // them even without their descriptor sets.
            for name in &self.service_names {
                builder = builder.with_service_name(name.clone());
            }
            let reflection = builder.build_v1().map_err(|error| SpringError::Server {
                name: "grpc".to_string(),
                message: format!("cannot build the reflection service: {error}"),
            })?;
            router = Some(match router.take() {
                Some(router) => router.add_service(reflection),
                None => server.clone().add_service(reflection),
            });
        }

        for service in &self.services {
            router = Some(service.register(&server, router.take()));
        }
        let router = router.expect("at least one service is registered");

        Ok(GrpcServer {
            listener: Mutex::new(Some(self.listener)),
            addr: self.addr,
            router,
            service_names: self.service_names,
            #[cfg(feature = "health")]
            health,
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

        let router = self.router.clone();
        let incoming = TcpListenerStream::new(tokio_listener);

        // Health reports SERVING for every service from the moment the barrier
        // opens, and NOT_SERVING once drain starts — the readiness semantics
        // orchestrators poll for.
        #[cfg(feature = "health")]
        if let Some(reporter) = &self.health {
            reporter
                .set_service_status("", tonic_health::ServingStatus::Serving)
                .await;
            for name in &self.service_names {
                reporter
                    .set_service_status(name.as_str(), tonic_health::ServingStatus::Serving)
                    .await;
            }
        }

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
        let outcome = tokio::select! {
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
        };

        #[cfg(feature = "health")]
        if let Some(reporter) = &self.health {
            for name in &self.service_names {
                reporter
                    .set_service_status(name.as_str(), tonic_health::ServingStatus::NotServing)
                    .await;
            }
            reporter
                .set_service_status("", tonic_health::ServingStatus::NotServing)
                .await;
        }
        outcome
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
