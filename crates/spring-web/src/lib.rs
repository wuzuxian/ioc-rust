//! Transport-agnostic MVC abstractions for the Rust Spring framework.
//!
//! This crate models HTTP concerns as plain data — [`Request`],
//! [`Response`], [`RouteDef`], [`RouteTable`] and the [`Handler`] /
//! [`AsyncHandler`] / [`Middleware`] traits — so controllers stay portable
//! across HTTP engines. It never depends on a concrete web framework;
//! adapters such as `spring-web-axum` translate the abstractions onto their
//! own runtime.
//!
//! Handlers come in two shapes. Sync handlers run off the adapter's event
//! loop (`spawn_blocking`); async handlers (declared `async fn` in
//! controllers, wrapped by [`async_handler_fn`]) are awaited natively. A sync
//! middleware chain in front of an async handler is still supported: the
//! adapter runs the blocking [`RouteDef::execute`], which bridges the async
//! tail through the framework runtime.
//!
//! ```ignore
//! use spring::prelude::*;
//! use spring_web::prelude::*;
//!
//! #[controller]
//! pub struct UserController;
//!
//! impl UserController {
//!     #[get("/users/{id}")]
//!     pub fn get_user(&self, request: Request) -> SpringResult<Response> {
//!         let id: i64 = request.path_param("id")?.parse().map_err(|_| {
//!             SpringError::Other { message: "invalid user id".into() }
//!         })?;
//!         Response::json(200, &serde_json::json!({ "id": id }))
//!     }
//!
//!     #[get("/users/{id}/profile")]
//!     pub async fn get_profile(&self, request: Request) -> SpringResult<Response> {
//!         let profile = self.repo.load_profile(request.path_param("id")?).await?;
//!         Response::json(200, &profile)
//!     }
//! }
//! ```
//!
//! Routing metadata comes from the route annotations consumed by
//! `cargo spring generate`; see the `spring-web-axum` starter for the
//! server-side wiring.

pub mod handler;
pub mod http;
pub mod middleware;
pub mod props;
pub mod route;
pub mod ws;

pub mod encoder;

pub use encoder::{default_error_response, ErrorEncoder};
pub use handler::{async_handler_fn, handler_fn, AsyncHandler, FnAsyncHandler, FnHandler, Handler};
pub use http::{percent_decode, HeaderMap, HttpMethod};
pub use http::{BodyStream, Request, Response};
pub use middleware::{chain_async, AsyncMiddleware, AsyncNext, Middleware};
pub use props::HttpServerProperties;
pub use route::{
    path_param_names, validate_path, MiddlewareLayer, RouteDef, RouteHandler, RouteKind,
    RouteTable, RouteTableBuilder, WsOptions,
};
pub use ws::{ws_handler_fn, FnWsHandler, WsClose, WsHandler, WsMessage, WsSession};

/// Generated-code-friendly prelude.
pub mod prelude {
    pub use crate::encoder::{default_error_response, ErrorEncoder};
    pub use crate::handler::{async_handler_fn, handler_fn, AsyncHandler, Handler};
    pub use crate::http::{HttpMethod, Request, Response};
    pub use crate::middleware::{AsyncMiddleware, AsyncNext, Middleware};
    pub use crate::props::HttpServerProperties;
    pub use crate::route::{RouteDef, RouteHandler, RouteKind, RouteTable, WsOptions};
    pub use crate::ws::{ws_handler_fn, WsClose, WsHandler, WsMessage, WsSession};
    pub use spring::prelude::*;
}
