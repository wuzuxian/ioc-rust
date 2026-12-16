//! Axum adapter: translates a [`RouteTable`] onto the axum router and runs
//! it inside the framework's [`Server`] lifecycle on the shared async runtime.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{RawPathParams, Request as AxumRequest};
use axum::response::Response as AxumResponse;
use axum::routing::MethodRouter;
use axum::Router;
use spring::async_rt;
use spring::lifecycle::{AppContext, ReadySignal, Server};
use spring::{SpringError, SpringResult};
use spring_web::{percent_decode, HttpMethod, Request, Response, RouteDef, RouteTable};

/// Maximum accepted request body (16 MiB), matching typical JSON payloads.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Poll interval for the explicit `stop()` flag in the graceful-shutdown
/// future; context cancellation is awaited event-driven.
const STOP_POLL: Duration = Duration::from_millis(200);

/// Serves a [`RouteTable`] with axum. The listener is bound at construction
/// time so port conflicts fail fast during container refresh; readiness is
/// reported through the [`Server`] ready barrier before traffic is served.
///
/// The route execution happens on the framework async runtime
/// ([`async_rt::runtime_handle`]): async handlers are awaited natively on the
/// event loop, sync routes run on the blocking pool.
pub struct AxumWebServer {
    routes: Arc<RouteTable>,
    listener: Mutex<Option<std::net::TcpListener>>,
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
}

impl AxumWebServer {
    pub fn new(routes: Arc<RouteTable>, listen_addr: &str) -> SpringResult<Self> {
        // `:9090` means "any interface"; binding via `(host, port)` keeps the
        // behaviour explicit and avoids hostname resolution of empty hosts.
        let (host, raw_port) = match listen_addr.rsplit_once(':') {
            Some((host, port)) => (host, port),
            None => (listen_addr, ""),
        };
        let host = if host.is_empty() { "0.0.0.0" } else { host };
        let port: u16 = raw_port.parse().map_err(|_| SpringError::Server {
            name: "web".to_string(),
            message: format!("invalid port in listen address `{listen_addr}`"),
        })?;
        let listener =
            std::net::TcpListener::bind((host, port)).map_err(|error| SpringError::Server {
                name: "web".to_string(),
                message: format!("cannot bind web server to {listen_addr}: {error}"),
            })?;
        let addr = listener.local_addr().map_err(|error| SpringError::Server {
            name: "web".to_string(),
            message: format!("cannot read local address: {error}"),
        })?;
        Ok(Self {
            routes,
            listener: Mutex::new(Some(listener)),
            addr,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    /// `http://host:port` of the bound listener, with unspecified hosts
    /// rendered as `127.0.0.1`.
    pub fn url(&self) -> String {
        let host = if self.addr.ip().is_unspecified() {
            "127.0.0.1".to_string()
        } else {
            self.addr.ip().to_string()
        };
        format!("http://{host}:{}", self.addr.port())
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
                name: "web".to_string(),
                message: "web server was already started".to_string(),
            })
    }
}

impl Server for AxumWebServer {
    fn name(&self) -> &str {
        "web"
    }

    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        let listener = self.take_listener()?;
        // The listener is already bound, so it is safe to report ready; the
        // barrier still waits for every other server before traffic flows.
        ready.trigger_and_wait();

        // Everything async in the application (beans, servers, handlers)
        // shares one runtime: the configured handle or the built-in one.
        let runtime = async_rt::runtime_handle();

        listener
            .set_nonblocking(true)
            .map_err(|error| SpringError::Server {
                name: "web".to_string(),
                message: format!("cannot switch listener to non-blocking: {error}"),
            })?;
        let tokio_listener = runtime.block_on(async {
            tokio::net::TcpListener::from_std(listener).map_err(|error| SpringError::Server {
                name: "web".to_string(),
                message: format!("cannot register listener with the runtime: {error}"),
            })
        })?;

        let app = build_router(self.routes.clone());
        let shutdown = self.shutdown.clone();
        let cancelled_ctx = ctx.clone();
        let shutdown_future = async move {
            tokio::select! {
                _ = cancelled_ctx.cancelled_async() => {}
                _ = async {
                    loop {
                        if shutdown.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(STOP_POLL).await;
                    }
                } => {}
            }
        };

        runtime.block_on(async move {
            axum::serve(tokio_listener, app)
                .with_graceful_shutdown(shutdown_future)
                .await
                .map_err(|error| SpringError::Server {
                    name: "web".to_string(),
                    message: format!("axum serve failed: {error}"),
                })
        })
    }

    fn stop(&self) -> SpringResult<()> {
        self.request_shutdown();
        Ok(())
    }
}

/// Translates the framework-neutral route table into an axum router. Routes
/// sharing the same path template are merged into one `MethodRouter`.
fn build_router(routes: Arc<RouteTable>) -> Router {
    let mut grouped: std::collections::HashMap<String, Vec<RouteDef>> =
        std::collections::HashMap::new();
    for route in routes.routes() {
        grouped
            .entry(route.path.clone())
            .or_default()
            .push(route.clone());
    }

    let mut router = Router::new();
    for (path, defs) in grouped {
        let mut method_router = MethodRouter::new();
        for def in defs {
            let route = Arc::new(def);
            method_router = match route.method {
                HttpMethod::Get => {
                    method_router.get(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Post => {
                    method_router.post(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Put => {
                    method_router.put(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Delete => {
                    method_router.delete(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Patch => {
                    method_router.patch(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Head => {
                    method_router.head(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
                HttpMethod::Options => {
                    method_router.options(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, params, request).await }
                    })
                }
            };
        }
        router = router.route(&path, method_router);
    }

    router = router.fallback(|| async { to_axum_response(&Response::error(404, "not found")) });
    router
}

/// Converts the axum request into the neutral [`Request`], runs the route
/// (natively on this event loop for async handlers, on the blocking pool
/// otherwise), and converts back.
async fn serve_route(
    route: Arc<RouteDef>,
    params: RawPathParams,
    request: AxumRequest,
) -> AxumResponse {
    let method = HttpMethod::parse(request.method().as_str()).unwrap_or(HttpMethod::Get);
    let path = percent_decode(request.uri().path(), false);
    let raw_query = request.uri().query().unwrap_or("").to_string();

    let mut spring_request = Request::new(method, path).with_raw_query(raw_query);
    for (name, value) in request.headers() {
        if let Ok(value) = value.to_str() {
            spring_request = spring_request.with_header(name.as_str(), value);
        }
    }
    // RawPathParams values are percent-encoded; decode before exposing.
    for (key, value) in params.iter() {
        spring_request = spring_request.with_path_param(key, percent_decode(value, false));
    }

    let body = match axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await {
        Ok(bytes) => bytes.to_vec(),
        Err(error) => {
            return to_axum_response(&Response::error(400, format!("cannot read body: {error}")))
        }
    };
    spring_request = spring_request.with_body(body);

    let response = if route.is_async_native() {
        // Async handler, no middleware: await on this event loop.
        match route.execute_async(spring_request).await {
            Ok(response) => response,
            Err(error) => Response::from_error(&error),
        }
    } else {
        // Sync handler (or sync middleware chain): keep the event loop free.
        let result = tokio::task::spawn_blocking(move || route.execute(spring_request)).await;
        match result {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => Response::from_error(&error),
            Err(join_error) => Response::error(500, format!("handler task failed: {join_error}")),
        }
    };
    to_axum_response(&response)
}

fn to_axum_response(response: &Response) -> AxumResponse {
    let status = axum::http::StatusCode::from_u16(response.status)
        .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = AxumResponse::builder().status(status);
    for (name, value) in response.headers().iter() {
        if let (Ok(name), Ok(value)) = (
            name.parse::<axum::http::HeaderName>(),
            value.parse::<axum::http::HeaderValue>(),
        ) {
            builder = builder.header(name, value);
        }
    }
    builder
        .body(axum::body::Body::from(response.body_bytes().to_vec()))
        .unwrap_or_else(|_| {
            AxumResponse::builder()
                .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
                .body(axum::body::Body::from(Vec::new()))
                .expect("static fallback response is valid")
        })
}
