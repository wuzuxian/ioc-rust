//! Route metadata: a [`RouteTable`] is plain data an adapter can translate
//! onto any router implementation.

use std::sync::Arc;

use crate::handler::{handler_fn, AsyncHandler, Handler};
use crate::http::HttpMethod;
use crate::middleware::Middleware;

/// What serves a route. Synchronous handlers are executed off the adapter's
/// event loop (bridging an async tail with [`spring::async_rt::block_on`]
/// when sync middleware wraps one); async handlers are awaited natively.
#[derive(Clone)]
pub enum RouteHandler {
    Sync(Arc<dyn Handler>),
    Async(Arc<dyn AsyncHandler>),
}

/// One declared endpoint: verb + path template + handler plus the ordered
/// middleware chain wrapping it.
#[derive(Clone)]
pub struct RouteDef {
    pub method: HttpMethod,
    /// Path template starting with `/`; parameters use `{name}` segments,
    /// e.g. `/users/{id}`.
    pub path: String,
    pub handler: RouteHandler,
    /// Ordered so the first entry runs outermost.
    pub middlewares: Vec<Arc<dyn Middleware>>,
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
            method,
            path: path.into(),
            handler,
            middlewares: Vec::new(),
        }
    }

    /// True when this route can be awaited natively on the event loop: an
    /// async handler with no sync middleware in front of it.
    pub fn is_async_native(&self) -> bool {
        matches!(self.handler, RouteHandler::Async(_)) && self.middlewares.is_empty()
    }

    /// Applies the middleware chain (first entry outermost) and then the
    /// handler. This is the *blocking* entry point: an async handler tail is
    /// bridged with [`spring::async_rt::block_on`], so callers must run it off
    /// their event loop (e.g. `spawn_blocking`). Async-native routes should
    /// use [`RouteDef::execute_async`] instead.
    pub fn execute(
        &self,
        request: crate::http::Request,
    ) -> spring::SpringResult<crate::http::Response> {
        let handler: Arc<dyn Handler> = match &self.handler {
            RouteHandler::Sync(handler) => handler.clone(),
            RouteHandler::Async(handler) => {
                // Sync middleware needs a synchronous `next`; bridge the async
                // tail through the framework runtime.
                let handler = handler.clone();
                handler_fn(move |request| spring::async_rt::block_on(handler.handle(request)))
            }
        };
        if self.middlewares.is_empty() {
            return handler.handle(request);
        }
        let next = crate::middleware::chain(&self.middlewares, handler);
        next(request)
    }

    /// Native async entry point: awaits the handler on the caller's executor.
    /// For routes that are not [`RouteDef::is_async_native`] this falls back
    /// to the blocking [`RouteDef::execute`] on the framework runtime.
    pub fn execute_async(
        &self,
        request: crate::http::Request,
    ) -> spring::async_rt::BoxFuture<'static, spring::SpringResult<crate::http::Response>> {
        match &self.handler {
            RouteHandler::Async(handler) if self.middlewares.is_empty() => {
                let handler = handler.clone();
                // Move the Arc into the future so it outlives this function.
                Box::pin(async move { handler.handle(request).await })
            }
            _ => {
                let route = self.clone();
                Box::pin(async move { route.execute(request) })
            }
        }
    }

    pub fn with_middleware(mut self, middleware: Arc<dyn Middleware>) -> Self {
        self.middlewares.push(middleware);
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
}
