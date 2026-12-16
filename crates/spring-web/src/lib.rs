//! Transport-agnostic MVC abstractions for the Rust Spring framework.
//!
//! This crate models HTTP concerns as plain data — [`Request`],
//! [`Response`], [`RouteDef`], [`RouteTable`] and the [`Handler`] /
//! [`Middleware`] traits — so controllers stay portable across HTTP engines.
//! It never depends on a concrete web framework; adapters such as
//! `spring-web-axum` translate the abstractions onto their own runtime.
//!
//! Handlers are synchronous on purpose: the container runtime is a plain
//! threaded model and AOP static proxies only wrap synchronous methods. An
//! adapter is responsible for moving handler calls off its async event loop.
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

pub use handler::{handler_fn, FnHandler, Handler};
pub use http::{percent_decode, HeaderMap, HttpMethod};
pub use http::{Request, Response};
pub use middleware::Middleware;
pub use props::HttpServerProperties;
pub use route::{path_param_names, validate_path, RouteDef, RouteTable, RouteTableBuilder};

/// Generated-code-friendly prelude.
pub mod prelude {
    pub use crate::handler::{handler_fn, Handler};
    pub use crate::http::{HttpMethod, Request, Response};
    pub use crate::middleware::Middleware;
    pub use crate::props::HttpServerProperties;
    pub use crate::route::{RouteDef, RouteTable};
    pub use spring::prelude::*;
}
