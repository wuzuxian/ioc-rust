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
use spring_web::{
    default_error_response, percent_decode, ErrorEncoder, HttpMethod, Request, Response, RouteDef,
    RouteKind, RouteTable,
};

/// Maximum accepted request body (16 MiB), matching typical JSON payloads.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Poll interval for the explicit `stop()` flag in the graceful-shutdown
/// future; context cancellation is awaited event-driven.
const STOP_POLL: Duration = Duration::from_millis(200);

/// axum's default internal WebSocket write buffer; `max_write_buffer_size`
/// must exceed it or axum panics when the upgrade is configured.
const AXUM_MIN_WS_WRITE_BUFFER: usize = 128 * 1024;

/// Serves a [`RouteTable`] with axum. The listener is bound at construction
/// time so port conflicts fail fast during container refresh; readiness is
/// reported through the [`Server`] ready barrier before traffic is served.
///
/// The route execution happens on the framework async runtime
/// ([`async_rt::runtime_handle`]): async handlers are awaited natively on the
/// event loop, sync routes run on the blocking pool.
pub struct AxumWebServer {
    routes: Arc<RouteTable>,
    /// Optional application-provided error mapping; `None` keeps the default
    /// 500 JSON encoding for handler failures.
    error_encoder: Option<Arc<dyn ErrorEncoder>>,
    listener: Mutex<Option<std::net::TcpListener>>,
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    drain_timeout: Option<Duration>,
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
            error_encoder: None,
            listener: Mutex::new(Some(listener)),
            addr,
            shutdown: Arc::new(AtomicBool::new(false)),
            drain_timeout: None,
        })
    }

    /// Installs the application's [`ErrorEncoder`] so handler failures map
    /// onto application-specific statuses and payloads. Without one the
    /// default 500 JSON encoding applies.
    pub fn with_error_encoder(mut self, encoder: Option<Arc<dyn ErrorEncoder>>) -> Self {
        self.error_encoder = encoder;
        self
    }

    /// Bounds the graceful drain: after the stop signal, in-flight requests
    /// have this long before the server is force-closed, so one stuck
    /// connection cannot hold up the whole shutdown. Without it, drain waits
    /// unboundedly (or until the application-level drain budget cuts in).
    pub fn with_drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = Some(timeout);
        self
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

    fn drain_timeout(&self) -> Option<Duration> {
        self.drain_timeout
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

        let app = build_router(self.routes.clone(), self.error_encoder.clone())?;
        let shutdown = self.shutdown.clone();
        let cancelled_ctx = ctx.clone();
        // Completes when graceful drain starts; a `watch` lets the serve
        // loop start the drain budget countdown at the same moment.
        let (drain_started, drain_watch) = tokio::sync::watch::channel(false);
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
            let _ = drain_started.send(true);
        };

        runtime.block_on(async move {
            let serve = axum::serve(tokio_listener, app).with_graceful_shutdown(shutdown_future);
            // Without a budget the drain is unbounded: graceful shutdown
            // alone decides when in-flight requests are done. With one, the
            // serve future is dropped once the budget elapses, closing the
            // listener and any connections that refuse to finish.
            let budget = self.drain_timeout;
            let mut drain_watch = drain_watch;
            tokio::select! {
                result = serve => result.map_err(|error| SpringError::Server {
                    name: "web".to_string(),
                    message: format!("axum serve failed: {error}"),
                }),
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
        })
    }

    fn stop(&self) -> SpringResult<()> {
        self.request_shutdown();
        Ok(())
    }
}

/// Translates the framework-neutral route table into an axum router. Routes
/// sharing the same path template are merged into one `MethodRouter`.
///
/// WebSocket routes ([`RouteKind::Ws`]) ride the same table and register on
/// the `GET` verb (the upgrade travels on a GET). Without the crate's `ws`
/// feature a table containing WS routes fails here with a guiding error —
/// startup refuses silently dropping routes.
fn build_router(
    routes: Arc<RouteTable>,
    error_encoder: Option<Arc<dyn ErrorEncoder>>,
) -> SpringResult<Router> {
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
        let ws_defs: Vec<&RouteDef> = defs.iter().filter(|def| def.is_ws()).collect();
        if !ws_defs.is_empty() {
            #[cfg(not(feature = "ws"))]
            {
                let _ = ws_defs;
                return Err(SpringError::Server {
                    name: "web".to_string(),
                    message: format!(
                        "route table contains WebSocket route `{path}` but spring-web-axum was \
                         built without its `ws` feature; enable it with \
                         `spring-web-axum = {{ features = [\"ws\"] }}`"
                    ),
                });
            }
            #[cfg(feature = "ws")]
            {
                if ws_defs.len() > 1 {
                    return Err(SpringError::Server {
                        name: "web".to_string(),
                        message: format!(
                            "route table declares {} WebSocket routes on `{path}`; one endpoint \
                             can host exactly one WS session handler",
                            ws_defs.len()
                        ),
                    });
                }
                if defs
                    .iter()
                    .any(|def| def.kind == RouteKind::Http && def.method == HttpMethod::Get)
                {
                    return Err(SpringError::Server {
                        name: "web".to_string(),
                        message: format!(
                            "route table declares both GET and WebSocket routes on `{path}`; \
                             the upgrade rides on GET, so the two cannot coexist"
                        ),
                    });
                }
                // axum panics inside its WebSocket config when the bound is
                // not above its own write buffer; catch it at startup with a
                // usable message instead of on the first connection.
                if let Some(size) = ws_defs[0].ws_options.max_write_buffer_size {
                    if size <= AXUM_MIN_WS_WRITE_BUFFER {
                        return Err(SpringError::Server {
                            name: "web".to_string(),
                            message: format!(
                                "WebSocket route `{path}` sets max_write_buffer_size = {size}, \
                                 which axum rejects: it must be greater than the engine's write \
                                 buffer ({AXUM_MIN_WS_WRITE_BUFFER} bytes)"
                            ),
                        });
                    }
                }
            }
        }

        let error_encoder_for_path = error_encoder.clone();
        let mut method_router = MethodRouter::new();
        for def in defs {
            let route = Arc::new(def);
            // Cloned per definition: only one verb arm captures it.
            let error_encoder = error_encoder_for_path.clone();
            method_router = match (&route.kind, &route.method) {
                (RouteKind::Ws, _) => {
                    #[cfg(not(feature = "ws"))]
                    {
                        let _ = &route;
                        unreachable!("WS routes were rejected above without the ws feature")
                    }
                    #[cfg(feature = "ws")]
                    method_router.get(move |params: RawPathParams, ws, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_ws_route(route, error_encoder, params, ws, request).await }
                    })
                }
                (_, HttpMethod::Get) => {
                    method_router.get(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Post) => {
                    method_router.post(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Put) => {
                    method_router.put(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Delete) => {
                    method_router.delete(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Patch) => {
                    method_router.patch(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Head) => {
                    method_router.head(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
                (_, HttpMethod::Options) => {
                    method_router.options(move |params: RawPathParams, request: AxumRequest| {
                        let route = route.clone();
                        async move { serve_route(route, error_encoder, params, request).await }
                    })
                }
            };
        }
        router = router.route(&path, method_router);
    }

    router = router.fallback(|| async { to_axum_response(Response::error(404, "not found")) });
    Ok(router)
}

/// Converts the axum request into the neutral [`Request`], runs the route
/// (natively on this event loop for async handlers, on the blocking pool
/// otherwise), and converts back.
async fn serve_route(
    route: Arc<RouteDef>,
    error_encoder: Option<Arc<dyn ErrorEncoder>>,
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
            return to_axum_response(Response::error(400, format!("cannot read body: {error}")))
        }
    };
    spring_request = spring_request.with_body(body);

    let encode_error = |error: &spring::SpringError| match &error_encoder {
        Some(encoder) => encoder.encode(error),
        None => default_error_response(error),
    };
    let response = if route.is_async_native() {
        // Async handler, only async middleware (or none): the whole chain is
        // awaited natively on this event loop.
        match route.execute_async(spring_request).await {
            Ok(response) => response,
            Err(error) => encode_error(&error),
        }
    } else {
        // Sync handler or any sync middleware layer: the blocking chain (and
        // its async bridges) runs on the blocking pool.
        let result = tokio::task::spawn_blocking(move || route.execute(spring_request)).await;
        match result {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => encode_error(&error),
            Err(join_error) => Response::error(500, format!("handler task failed: {join_error}")),
        }
    };
    to_axum_response(response)
}

/// Converts a neutral response onto the wire. Streaming bodies pass through
/// untouched: chunks are written as the handler produces them, with no
/// content length and no buffering. Takes the response by value so streaming
/// bodies are moved, never dropped by a clone.
fn to_axum_response(mut response: Response) -> AxumResponse {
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
    let body = if let Some(stream) = response.take_stream() {
        axum::body::Body::from_stream(stream)
    } else {
        axum::body::Body::from(response.body_bytes().to_vec())
    };
    builder.body(body).unwrap_or_else(|_| {
        AxumResponse::builder()
            .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
            .body(axum::body::Body::from(Vec::new()))
            .expect("static fallback response is valid")
    })
}

/// Serves a WebSocket route: runs the handshake middleware chain (whose tail
/// is the neutral `101` sentinel), then upgrades and drives the session
/// handler to completion.
///
/// Middleware scoping: the chain sees the upgrade request as an ordinary
/// `Request -> Response` exchange; a short-circuit response (any non-`101`
/// status, including error-encoded handler failures) is returned to the
/// client and no upgrade happens. Per-frame interception is deliberately not
/// part of the protocol — sessions handle that themselves.
#[cfg(feature = "ws")]
async fn serve_ws_route(
    route: Arc<RouteDef>,
    error_encoder: Option<Arc<dyn ErrorEncoder>>,
    params: RawPathParams,
    ws: axum::extract::ws::WebSocketUpgrade,
    request: AxumRequest,
) -> AxumResponse {
    let path = percent_decode(request.uri().path(), false);
    let raw_query = request.uri().query().unwrap_or("").to_string();

    // Snapshot of the upgrade request the handler receives: headers, path
    // params and query are available, the body is empty (there is none
    // before an upgrade).
    let mut snapshot = Request::new(HttpMethod::Get, path).with_raw_query(raw_query);
    for (name, value) in request.headers() {
        if let Ok(value) = value.to_str() {
            snapshot = snapshot.with_header(name.as_str(), value);
        }
    }
    // RawPathParams values are percent-encoded; decode before exposing.
    for (key, value) in params.iter() {
        snapshot = snapshot.with_path_param(key, percent_decode(value, false));
    }

    let encode_error = |error: &spring::SpringError| match &error_encoder {
        Some(encoder) => encoder.encode(error),
        None => default_error_response(error),
    };
    // The handshake chain's tail is a synchronous `101` sentinel (the
    // handler installed by `RouteDef::ws`), so the dispatch always lands on
    // the blocking path — async middleware layers bridge through the
    // framework runtime exactly like they do around sync HTTP handlers.
    let route_for_chain = route.clone();
    let chain_request = snapshot.clone();
    let outcome =
        tokio::task::spawn_blocking(move || route_for_chain.execute_handshake(chain_request)).await;
    let (response, handshake_request) = match outcome {
        Ok(Ok(ok)) => ok,
        Ok(Err(error)) => (encode_error(&error), None),
        Err(join_error) => (
            Response::error(500, format!("handshake task failed: {join_error}")),
            None,
        ),
    };

    if response.status != 101 {
        // Short-circuited (or failed): the client gets an ordinary HTTP
        // response and no upgrade happens.
        return to_axum_response(response);
    }
    // The request the middleware chain let through carries everything the
    // chain installed — notably request extensions such as an authenticated
    // identity — so the session handler sees the same view the middleware
    // did. Falls back to the pre-chain snapshot should the sentinel not have
    // captured one (it always does on the `101` path).
    let session_request = handshake_request.unwrap_or(snapshot);

    let mut ws = ws;
    // Route-declared subprotocols, plus any `sec-websocket-protocol` the
    // handshake chain produced on the sentinel response (the middleware
    // channel for negotiation). axum picks the first client-offered protocol
    // the server also accepts.
    let mut protocols = route.ws_options.subprotocols.clone();
    if let Some(negotiated) = response.headers().get("sec-websocket-protocol") {
        protocols.extend(
            negotiated
                .split(',')
                .map(|protocol| protocol.trim().to_string())
                .filter(|protocol| !protocol.is_empty()),
        );
    }
    if !protocols.is_empty() {
        ws = ws.protocols(protocols);
    }
    if let Some(max_write_buffer_size) = route.ws_options.max_write_buffer_size {
        ws = ws.max_write_buffer_size(max_write_buffer_size);
    }

    let handler = route
        .ws_handler
        .clone()
        .expect("ws route carries a handler");
    ws.on_upgrade(move |socket| async move {
        let session: Box<dyn spring_web::WsSession> =
            Box::new(crate::ws::AxumWsSession::new(socket));
        // Returning — Ok or Err — ends the session: the socket drops and the
        // close handshake completes. After the 101 nothing can be sent to
        // the peer about a handler failure, so the error is only surfaced on
        // the server side.
        if let Err(error) = handler.handle(session, session_request).await {
            eprintln!("[spring-web] websocket handler failed: {error}");
        }
    })
}
