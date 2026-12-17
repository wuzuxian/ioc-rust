//! Route metadata: a [`RouteTable`] is plain data an adapter can translate
//! onto any router implementation.

use std::sync::Arc;

use crate::handler::{handler_fn, AsyncHandler, Handler};
use crate::http::HttpMethod;
use crate::middleware::{AsyncMiddleware, AsyncNext, Middleware};
use crate::ws::WsHandler;

/// What a route serves. HTTP routes answer request/response exchanges; a WS
/// route upgrades the connection (on the wire still `GET` + `Upgrade`)
/// and hands the socket to a [`WsHandler`] session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    Http,
    Ws,
}

/// Route-level WebSocket options; only meaningful for [`RouteKind::Ws`].
/// Subprotocols declared here are offered to the adapter's upgrade
/// negotiation alongside any `sec-websocket-protocol` the handshake
/// middleware chain produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WsOptions {
    pub subprotocols: Vec<String>,
    /// Adapter-specific send buffer bound (axum's `max_write_buffer_size`);
    /// `None` keeps the engine default.
    pub max_write_buffer_size: Option<usize>,
}

/// What serves a route. Synchronous handlers are executed off the adapter's
/// event loop (bridging an async tail with [`spring::async_rt::block_on`]
/// when sync middleware wraps one); async handlers are awaited natively.
#[derive(Clone)]
pub enum RouteHandler {
    Sync(Arc<dyn Handler>),
    Async(Arc<dyn AsyncHandler>),
}

/// One layer of the middleware chain wrapping a route. A sync [`Middleware`]
/// blocks (it bridges an async downstream through the framework runtime when
/// wrapping an async handler), while an [`AsyncMiddleware`] is awaited
/// natively on the event loop.
#[derive(Clone)]
pub enum MiddlewareLayer {
    Sync(Arc<dyn Middleware>),
    Async(Arc<dyn AsyncMiddleware>),
}

/// One declared endpoint: verb + path template + handler plus the ordered
/// middleware chain wrapping it.
#[derive(Clone)]
pub struct RouteDef {
    pub kind: RouteKind,
    /// HTTP verb of the endpoint. WS routes are `GET` on the wire; the
    /// generation-time duplicate check treats them as `GET` too.
    pub method: HttpMethod,
    /// Path template starting with `/`; parameters use `{name}` segments,
    /// e.g. `/users/{id}`.
    pub path: String,
    pub handler: RouteHandler,
    /// The session handler, set exactly when [`RouteDef::kind`] is
    /// [`RouteKind::Ws`].
    pub ws_handler: Option<Arc<dyn WsHandler>>,
    pub ws_options: WsOptions,
    /// Ordered so the first entry runs outermost. On WS routes this chain
    /// scopes to the handshake.
    pub middlewares: Vec<MiddlewareLayer>,
}

impl RouteDef {
    pub fn new(method: HttpMethod, path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::with_route_handler(method, path, RouteHandler::Sync(handler))
    }

    pub fn new_async(
        method: HttpMethod,
        path: impl Into<String>,
        handler: Arc<dyn AsyncHandler>,
    ) -> Self {
        Self::with_route_handler(method, path, RouteHandler::Async(handler))
    }

    fn with_route_handler(
        method: HttpMethod,
        path: impl Into<String>,
        handler: RouteHandler,
    ) -> Self {
        Self {
            kind: RouteKind::Http,
            method,
            path: path.into(),
            handler,
            ws_handler: None,
            ws_options: WsOptions::default(),
            middlewares: Vec::new(),
        }
    }

    /// Declares a WebSocket endpoint at `path` (on the wire `GET` +
    /// `Upgrade`). The handler runs for the whole session after the adapter
    /// performs the upgrade; middleware attached below only scopes to the
    /// handshake.
    pub fn ws(path: impl Into<String>, handler: Arc<dyn WsHandler>) -> Self {
        Self {
            kind: RouteKind::Ws,
            method: HttpMethod::Get,
            path: path.into(),
            handler: RouteHandler::Sync(Arc::new(HandshakeSentinel {
                // No capture: a plain route table carries no use for the tail
                // request; `execute_handshake` swaps in a capturing copy.
                capture: Arc::new(std::sync::Mutex::new(None)),
            })),
            ws_handler: Some(handler),
            ws_options: WsOptions::default(),
            middlewares: Vec::new(),
        }
    }

    /// Subprotocols this WS endpoint accepts (first match wins during the
    /// upgrade negotiation).
    pub fn with_subprotocols(mut self, subprotocols: impl IntoIterator<Item = String>) -> Self {
        self.ws_options.subprotocols = subprotocols.into_iter().collect();
        self
    }

    /// Bounds the adapter's WebSocket send buffer (axum's
    /// `max_write_buffer_size`).
    pub fn with_max_write_buffer_size(mut self, size: usize) -> Self {
        self.ws_options.max_write_buffer_size = Some(size);
        self
    }

    pub fn is_ws(&self) -> bool {
        self.kind == RouteKind::Ws
    }

    /// True when this route can be awaited natively on the event loop: an
    /// async handler whose middleware chain is either empty or entirely
    /// async — nothing in the chain ever blocks.
    pub fn is_async_native(&self) -> bool {
        matches!(self.handler, RouteHandler::Async(_))
            && self
                .middlewares
                .iter()
                .all(|layer| matches!(layer, MiddlewareLayer::Async(_)))
    }

    /// Applies the middleware chain (first entry outermost) and then the
    /// handler. This is the *blocking* entry point: async pieces of the chain
    /// (an async handler tail, async middleware layers) are bridged with
    /// [`spring::async_rt::block_on`], so callers must run it off their event
    /// loop (e.g. `spawn_blocking`). Async-native routes should use
    /// [`RouteDef::execute_async`] instead.
    pub fn execute(
        &self,
        request: crate::http::Request,
    ) -> spring::SpringResult<crate::http::Response> {
        // All-sync chains (the original shape) fold directly, exactly as
        // before async middleware existed.
        if !self
            .middlewares
            .iter()
            .any(|layer| matches!(layer, MiddlewareLayer::Async(_)))
        {
            let sync_layers: Vec<Arc<dyn Middleware>> = self
                .middlewares
                .iter()
                .filter_map(|layer| match layer {
                    MiddlewareLayer::Sync(middleware) => Some(middleware.clone()),
                    MiddlewareLayer::Async(_) => None,
                })
                .collect();
            let handler = self.sync_handler();
            if sync_layers.is_empty() {
                return handler.handle(request);
            }
            let next = crate::middleware::chain(&sync_layers, handler);
            return next(request);
        }

        // Mixed chains fold the same way; every async layer bridges with
        // `block_on`, and its downstream sync remainder runs on the blocking
        // pool so the runtime workers stay free.
        let mut next: crate::middleware::SyncNext = Box::new({
            let handler = self.sync_handler();
            move |request| handler.handle(request)
        });
        for layer in self.middlewares.iter().rev() {
            match layer {
                MiddlewareLayer::Sync(middleware) => {
                    let middleware = middleware.clone();
                    let inner = next;
                    next = Box::new(move |request| middleware.process(request, &inner));
                }
                MiddlewareLayer::Async(middleware) => {
                    let middleware = middleware.clone();
                    let inner = next;
                    // The async layer awaits the sync remainder once per
                    // request; share it up front (once per chain build, not
                    // per request) so the wrapping closure stays `Fn`.
                    let shared = Arc::new(move |request| (inner.as_ref())(request));
                    next = Box::new(move |request| {
                        let shared = shared.clone();
                        let async_next: AsyncNext = Arc::new(move |request| {
                            let shared = shared.clone();
                            Box::pin(async move {
                                tokio::task::spawn_blocking(move || (shared.as_ref())(request))
                                    .await
                                    .map_err(|join_error| spring::SpringError::Other {
                                        message: format!("route task failed: {join_error}"),
                                    })?
                            })
                        });
                        spring::async_rt::block_on(middleware.process(request, async_next))
                    });
                }
            }
        }
        next(request)
    }

    /// Native async entry point: awaits the whole chain on the caller's
    /// executor. Async-native routes (async handler, only async middleware)
    /// never touch a blocking thread; anything else falls back to the
    /// blocking [`RouteDef::execute`] on the blocking pool. Requires a tokio
    /// runtime context (the adapters and `async_rt::block_on` provide one).
    pub fn execute_async(
        &self,
        request: crate::http::Request,
    ) -> spring::async_rt::BoxFuture<'static, spring::SpringResult<crate::http::Response>> {
        if let RouteHandler::Async(handler) = &self.handler {
            if self.is_async_native() {
                let layers: Vec<Arc<dyn AsyncMiddleware>> = self
                    .middlewares
                    .iter()
                    .filter_map(|layer| match layer {
                        MiddlewareLayer::Async(middleware) => Some(middleware.clone()),
                        MiddlewareLayer::Sync(_) => None,
                    })
                    .collect();
                let handler = handler.clone();
                let next: AsyncNext = crate::middleware::chain_async(&layers, handler);
                return Box::pin(async move { next(request).await });
            }
        }
        let route = self.clone();
        Box::pin(async move {
            // Keep the caller's event loop free: the blocking chain (sync
            // handler or any sync middleware layer) runs on the blocking pool.
            tokio::task::spawn_blocking(move || route.execute(request))
                .await
                .map_err(|join_error| spring::SpringError::Other {
                    message: format!("route task failed: {join_error}"),
                })?
        })
    }

    /// Blocking entry point for a WS route's handshake: the middleware
    /// chain wraps the `101` sentinel tail, so the response is either the
    /// sentinel (upgrade allowed) or a middleware short-circuit rejection.
    /// Same dispatch rules as [`RouteDef::execute`]: async layers bridge
    /// through the framework runtime, so callers must run it off their event
    /// loop. Callers detect the sentinel by status (`101`).
    ///
    /// Returns the response plus the request that reached the chain's tail
    /// (only when the sentinel ran, i.e. the upgrade was not short-circuited
    /// — the outer `Option` mirrors that). That tail request carries
    /// everything handshake middleware installed — notably request
    /// extensions like an authenticated identity — so the session handler
    /// sees the same view the middleware chain did.
    pub fn execute_handshake(
        &self,
        request: crate::http::Request,
    ) -> spring::SpringResult<(crate::http::Response, Option<crate::http::Request>)> {
        debug_assert!(self.is_ws(), "handshake execution is for WS routes only");
        // Per-call sentinel: the capture slot must not be shared between
        // concurrent handshakes on the same route.
        let (route, slot) = self.with_capturing_sentinel();
        let response = route.execute(request)?;
        let tail = slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        Ok((response, tail))
    }

    /// Native async counterpart of [`RouteDef::execute_handshake`].
    pub fn execute_handshake_async(
        &self,
        request: crate::http::Request,
    ) -> spring::async_rt::BoxFuture<
        'static,
        spring::SpringResult<(crate::http::Response, Option<crate::http::Request>)>,
    > {
        debug_assert!(self.is_ws(), "handshake execution is for WS routes only");
        let (route, slot) = self.with_capturing_sentinel();
        Box::pin(async move {
            let response = route.execute_async(request).await?;
            let tail = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            Ok((response, tail))
        })
    }

    /// A copy of this WS route whose chain tail captures the request it
    /// receives into the returned slot instead of discarding it.
    fn with_capturing_sentinel(
        &self,
    ) -> (
        RouteDef,
        Arc<std::sync::Mutex<Option<crate::http::Request>>>,
    ) {
        let slot = Arc::new(std::sync::Mutex::new(None));
        let mut route = self.clone();
        route.handler = RouteHandler::Sync(Arc::new(HandshakeSentinel {
            capture: slot.clone(),
        }));
        (route, slot)
    }

    /// A synchronous view of this route: the sync handler itself, or the
    /// async handler bridged through [`spring::async_rt::block_on`].
    fn sync_handler(&self) -> Arc<dyn Handler> {
        match &self.handler {
            RouteHandler::Sync(handler) => handler.clone(),
            RouteHandler::Async(handler) => {
                let handler = handler.clone();
                handler_fn(move |request| spring::async_rt::block_on(handler.handle(request)))
            }
        }
    }

    pub fn with_middleware(mut self, middleware: Arc<dyn Middleware>) -> Self {
        self.middlewares.push(MiddlewareLayer::Sync(middleware));
        self
    }

    /// Appends an async middleware layer (outermost position follows call
    /// order, like [`RouteDef::with_middleware`]).
    pub fn with_async_middleware(mut self, middleware: Arc<dyn AsyncMiddleware>) -> Self {
        self.middlewares.push(MiddlewareLayer::Async(middleware));
        self
    }

    pub fn get(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Get, path, handler)
    }

    pub fn post(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Post, path, handler)
    }

    pub fn put(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Put, path, handler)
    }

    pub fn delete(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Delete, path, handler)
    }

    pub fn patch(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Patch, path, handler)
    }

    pub fn head(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Head, path, handler)
    }

    pub fn options(path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self::new(HttpMethod::Options, path, handler)
    }

    pub fn get_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Get, path, handler)
    }

    pub fn post_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Post, path, handler)
    }

    pub fn put_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Put, path, handler)
    }

    pub fn delete_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Delete, path, handler)
    }

    pub fn patch_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Patch, path, handler)
    }

    pub fn head_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Head, path, handler)
    }

    pub fn options_async(path: impl Into<String>, handler: Arc<dyn AsyncHandler>) -> Self {
        Self::new_async(HttpMethod::Options, path, handler)
    }
}

/// The tail of a WS route's handshake chain: the `101 Switching Protocols`
/// marker a middleware chain hands back when it permits the upgrade.
/// [`RouteDef::ws`] installs it as the route's handler, so handshake
/// execution reuses the ordinary chain machinery; the adapter inspects the
/// status and proceeds with the engine upgrade on `101`.
///
/// When it carries a `capture` slot it also stores the request it received —
/// the one the middleware chain let through — so the session handler observes
/// middleware-installed extensions. The slot is per handshake, never shared
/// across connections.
struct HandshakeSentinel {
    capture: Arc<std::sync::Mutex<Option<crate::http::Request>>>,
}

impl Handler for HandshakeSentinel {
    fn handle(&self, request: crate::http::Request) -> spring::SpringResult<crate::http::Response> {
        *self
            .capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(request);
        Ok(crate::Response::text(101, ""))
    }
}

/// All routes registered through route annotations (or a user-provided
/// `#[bean]`). Adapters read [`RouteTable::routes`] to build their native
/// router.
#[derive(Default)]
pub struct RouteTable {
    routes: Vec<RouteDef>,
}

impl RouteTable {
    pub fn new(routes: Vec<RouteDef>) -> Self {
        Self { routes }
    }

    pub fn builder() -> RouteTableBuilder {
        RouteTableBuilder::default()
    }

    pub fn routes(&self) -> &[RouteDef] {
        &self.routes
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }
}

/// Incremental builder used by generated code.
#[derive(Default)]
pub struct RouteTableBuilder {
    routes: Vec<RouteDef>,
}

impl RouteTableBuilder {
    pub fn route(mut self, route: RouteDef) -> Self {
        self.routes.push(route);
        self
    }

    pub fn build(self) -> RouteTable {
        RouteTable {
            routes: self.routes,
        }
    }
}

/// Parameter names in a path template, e.g. `["id", "postId"]` for
/// `/users/{id}/posts/{postId}`.
pub fn path_param_names(path: &str) -> Vec<&str> {
    path_param_names_impl(path).collect()
}

fn path_param_names_impl(path: &str) -> impl Iterator<Item = &str> {
    path.split('{').skip(1).filter_map(|rest| {
        if let Some((name, _)) = rest.split_once('}') {
            Some(name)
        } else {
            None
        }
    })
}

/// Validates a route path template: must start with `/`, parameters must use
/// `{name}` with a non-empty identifier and must not nest. Returns the
/// violated rule as a message otherwise.
pub fn validate_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err(format!("path `{path}` must start with `/`"));
    }
    if path.contains('}') && !path.contains('{') {
        return Err(format!("path `{path}` has a stray `}}`"));
    }
    for rest in path.split('{').skip(1) {
        let Some((name, after)) = rest.split_once('}') else {
            return Err(format!("path `{path}` has an unclosed `{{`"));
        };
        if name.is_empty() {
            return Err(format!("path `{path}` has an empty parameter name"));
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!(
                "path `{path}` parameter `{name}` must be an ASCII identifier"
            ));
        }
        if after.contains('{') {
            return Err(format!("path `{path}` nests parameter placeholders"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::handler_fn;
    use crate::http::Request;
    use spring::SpringResult;

    use crate::http::Response;

    /// Request-scoped identity installed by handshake middleware and read
    /// from the session handler's request snapshot.
    #[derive(Debug, Clone)]
    struct SessionUser {
        name: String,
    }

    fn ok_handler() -> Arc<dyn Handler> {
        handler_fn(|_request| -> SpringResult<_> { Ok(crate::Response::text(200, "ok")) })
    }

    #[test]
    fn builder_collects_routes() {
        let table = RouteTable::builder()
            .route(RouteDef::get("/ping", ok_handler()))
            .route(RouteDef::post("/users", ok_handler()))
            .build();
        assert_eq!(table.len(), 2);
        assert_eq!(table.routes()[0].method, HttpMethod::Get);
        assert_eq!(table.routes()[1].path, "/users");
    }

    #[test]
    fn path_param_names_extraction() {
        assert_eq!(
            path_param_names("/users/{id}/posts/{postId}"),
            vec!["id", "postId"]
        );
        assert!(path_param_names("/users").is_empty());
    }

    #[test]
    fn validate_path_rules() {
        assert!(validate_path("/users/{id}").is_ok());
        assert!(validate_path("users").is_err());
        assert!(validate_path("/users/{id").is_err());
        assert!(validate_path("/users/{}").is_err());
        assert!(validate_path("/users/{a{b}}").is_err());
        assert!(validate_path("/users/{bad name}").is_err());
    }

    async fn async_echo(request: Request) -> SpringResult<Response> {
        Ok(Response::text(200, format!("async {}", request.path)))
    }

    #[test]
    fn async_routes_execute_and_report_native() {
        let route = RouteDef::get_async("/async/ping", crate::async_handler_fn(async_echo));
        assert!(route.is_async_native());
        let response = spring::async_rt::block_on(async {
            route
                .execute_async(Request::new(HttpMethod::Get, "/async/ping"))
                .await
        })
        .unwrap();
        assert_eq!(response.body_string(), "async /async/ping");

        // The blocking entry bridges the async tail.
        let response = route
            .execute(Request::new(HttpMethod::Get, "/async/ping"))
            .unwrap();
        assert_eq!(response.body_string(), "async /async/ping");
    }

    #[test]
    fn sync_routes_are_not_async_native() {
        let route = RouteDef::get("/ping", ok_handler());
        assert!(!route.is_async_native());
        let response = spring::async_rt::block_on(async {
            route
                .execute_async(Request::new(HttpMethod::Get, "/ping"))
                .await
        })
        .unwrap();
        assert_eq!(response.body_string(), "ok");
    }

    struct AsyncTag(&'static str);

    #[async_trait::async_trait]
    impl crate::middleware::AsyncMiddleware for AsyncTag {
        async fn process(
            &self,
            request: Request,
            next: crate::middleware::AsyncNext,
        ) -> SpringResult<Response> {
            let mut response = next(request).await?;
            response.set_header("x-tag", self.0);
            Ok(response)
        }
    }

    #[tokio::test]
    async fn async_middleware_chains_run_natively() {
        let route = RouteDef::get_async(
            "/tagged",
            crate::async_handler_fn(async |request: Request| {
                Ok(Response::text(200, format!("async {}", request.path)))
            }),
        )
        .with_async_middleware(Arc::new(AsyncTag("outer")))
        .with_async_middleware(Arc::new(AsyncTag("inner")));
        assert!(route.is_async_native());
        let response = route
            .execute_async(Request::new(HttpMethod::Get, "/tagged"))
            .await
            .unwrap();
        assert_eq!(response.body_string(), "async /tagged");
        assert_eq!(response.headers().get_all("x-tag"), vec!["inner", "outer"]);
    }

    #[test]
    fn async_middleware_chains_bridge_for_sync_callers() {
        // The blocking entry drives the async chain with `block_on`, so it
        // must be called off the event loop — a plain thread here.
        let route = RouteDef::get_async(
            "/tagged",
            crate::async_handler_fn(async |request: Request| {
                Ok(Response::text(200, format!("async {}", request.path)))
            }),
        )
        .with_async_middleware(Arc::new(AsyncTag("outer")))
        .with_async_middleware(Arc::new(AsyncTag("inner")));
        let response = route
            .execute(Request::new(HttpMethod::Get, "/tagged"))
            .unwrap();
        assert_eq!(response.body_string(), "async /tagged");
        assert_eq!(response.headers().get_all("x-tag"), vec!["inner", "outer"]);
    }

    #[tokio::test]
    async fn mixed_chains_fall_back_to_the_blocking_pool() {
        struct SyncTag(&'static str);
        impl crate::middleware::Middleware for SyncTag {
            fn process(
                &self,
                request: Request,
                next: &dyn Fn(Request) -> SpringResult<Response>,
            ) -> SpringResult<Response> {
                let mut response = next(request)?;
                response.set_header("x-tag", self.0);
                Ok(response)
            }
        }

        let route = RouteDef::get_async(
            "/mixed",
            crate::async_handler_fn(async |_request: Request| Ok(Response::text(200, "mixed"))),
        )
        .with_middleware(Arc::new(SyncTag("sync")))
        .with_async_middleware(Arc::new(AsyncTag("async-inner")));
        assert!(!route.is_async_native());
        let response = route
            .execute_async(Request::new(HttpMethod::Get, "/mixed"))
            .await
            .unwrap();
        assert_eq!(response.body_string(), "mixed");
        // `sync` was declared first so it runs outermost; the inner async
        // layer writes its header on the way out first.
        assert_eq!(
            response.headers().get_all("x-tag"),
            vec!["async-inner", "sync"]
        );
    }

    #[test]
    fn ws_route_kind_and_handshake_sentinel() {
        let handler: Arc<dyn crate::ws::WsHandler> = crate::ws::ws_handler_fn(
            |_session: Box<dyn crate::ws::WsSession>, _request: Request| async move { Ok(()) },
        );
        let route = RouteDef::ws("/ws/echo", handler).with_subprotocols(["chat.v1".to_string()]);
        assert!(route.is_ws());
        assert_eq!(route.method, HttpMethod::Get);
        assert_eq!(
            route.ws_options,
            crate::route::WsOptions {
                subprotocols: vec!["chat.v1".to_string()],
                max_write_buffer_size: None,
            }
        );

        // Without middleware the handshake returns the 101 sentinel, and the
        // tail request is available for the session handler.
        let (response, tail) = route
            .execute_handshake(Request::new(HttpMethod::Get, "/ws/echo"))
            .unwrap();
        assert_eq!(response.status, 101);
        let tail = tail.expect("sentinel captured the handshake request");
        assert_eq!(tail.path, "/ws/echo");
    }

    #[test]
    fn ws_handshake_forwards_middleware_extensions_to_the_session() {
        /// Handshake middleware that authenticates and installs an identity
        /// extension — the pattern the design promises the session can read.
        struct Auth;
        impl crate::middleware::Middleware for Auth {
            fn process(
                &self,
                mut request: Request,
                next: &dyn Fn(Request) -> SpringResult<crate::http::Response>,
            ) -> SpringResult<crate::http::Response> {
                request.set_extension(crate::route::tests::SessionUser {
                    name: "ada".to_string(),
                });
                next(request)
            }
        }

        let handler: Arc<dyn crate::ws::WsHandler> = crate::ws::ws_handler_fn(
            |_session: Box<dyn crate::ws::WsSession>, _request: Request| async move { Ok(()) },
        );
        let route = RouteDef::ws("/ws/authed", handler).with_middleware(Arc::new(Auth));
        let (response, tail) = route
            .execute_handshake(Request::new(HttpMethod::Get, "/ws/authed"))
            .unwrap();
        assert_eq!(response.status, 101);
        let tail = tail.expect("sentinel captured the handshake request");
        let user = tail
            .extension::<SessionUser>()
            .expect("middleware-installed extension reaches the session handler");
        assert_eq!(user.name, "ada");
    }

    #[test]
    fn ws_handshake_middleware_short_circuit_yields_no_tail_request() {
        struct Reject;
        impl crate::middleware::Middleware for Reject {
            fn process(
                &self,
                _request: Request,
                _next: &dyn Fn(Request) -> SpringResult<crate::http::Response>,
            ) -> SpringResult<crate::http::Response> {
                Ok(crate::Response::error(401, "not authenticated"))
            }
        }
        let handler: Arc<dyn crate::ws::WsHandler> = crate::ws::ws_handler_fn(
            |_session: Box<dyn crate::ws::WsSession>, _request: Request| async move { Ok(()) },
        );
        let route = RouteDef::ws("/ws/guarded", handler).with_middleware(Arc::new(Reject));
        let (response, tail) = route
            .execute_handshake(Request::new(HttpMethod::Get, "/ws/guarded"))
            .unwrap();
        assert_eq!(response.status, 401);
        assert!(
            tail.is_none(),
            "a rejected upgrade never reaches the sentinel"
        );
    }
}
