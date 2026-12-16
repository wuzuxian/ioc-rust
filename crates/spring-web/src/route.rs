//! Route metadata: a [`RouteTable`] is plain data an adapter can translate
//! onto any router implementation.

use std::sync::Arc;

use crate::handler::Handler;
use crate::http::HttpMethod;
use crate::middleware::Middleware;

/// One declared endpoint: verb + path template + handler plus the ordered
/// middleware chain wrapping it.
#[derive(Clone)]
pub struct RouteDef {
    pub method: HttpMethod,
    /// Path template starting with `/`; parameters use `{name}` segments,
    /// e.g. `/users/{id}`.
    pub path: String,
    pub handler: Arc<dyn Handler>,
    /// Ordered so the first entry runs outermost.
    pub middlewares: Vec<Arc<dyn Middleware>>,
}

impl RouteDef {
    pub fn new(method: HttpMethod, path: impl Into<String>, handler: Arc<dyn Handler>) -> Self {
        Self {
            method,
            path: path.into(),
            handler,
            middlewares: Vec::new(),
        }
    }

    /// Applies the middleware chain (first entry outermost) and then the
    /// handler. Adapters call this once per request, off their event loop.
    pub fn execute(
        &self,
        request: crate::http::Request,
    ) -> spring::SpringResult<crate::http::Response> {
        if self.middlewares.is_empty() {
            return self.handler.handle(request);
        }
        let handler = self.handler.clone();
        let next = crate::middleware::chain(&self.middlewares, handler);
        next(request)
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
    use spring::SpringResult;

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
}
