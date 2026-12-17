//! Axum adapter starter for `spring-web`.
//!
//! This crate is a plain library: it exposes [`AxumWebServer`], a
//! [`spring::Server`] that serves a [`spring_web::RouteTable`] with axum.
//! Wiring it into an application happens at generate time — declare a
//! `#[bean(server)]` factory on a `#[configuration]` class so
//! `cargo spring generate` attaches the server hook:
//!
//! ```ignore
//! use spring::prelude::*;
//! use spring_web::prelude::*;
//!
//! #[configuration]
//! struct WebConfig {
//!     #[value("spring.http.server.addr", default = ":9090")]
//!     addr: String,
//! }
//!
//! impl WebConfig {
//!     #[bean(server)]
//!     fn http_server(
//!         &self,
//!         routes: Arc<spring_web::RouteTable>,
//!     ) -> SpringResult<Arc<spring_web_axum::AxumWebServer>> {
//!         spring_web_axum::AxumWebServer::new(routes, &self.addr)
//!             .map(|server| Arc::new(server) as _)
//!     }
//! }
//! ```
//!
//! The generated `webRoutes` bean carries every route declared with route
//! annotations (`#[get(...)]`, `#[post(...)]`, …, and `#[ws(...)]` for
//! WebSocket sessions); `AxumWebServer` receives it as an ordinary injected
//! dependency. Configuration keys (read via
//! [`spring_web::HttpServerProperties`] if you prefer binding the whole
//! struct): `spring.http.server.addr` (default `:9090`).
//!
//! Lifecycle: the listener binds at bean creation (port conflicts fail
//! fast), readiness goes through the standard [`spring::ReadySignal`]
//! barrier, and shutdown honours both [`spring::AppContext`] cancellation
//! and [`Server::stop`], letting axum drain in-flight requests. Route
//! execution shares the framework async runtime
//! ([`spring::async_rt::runtime_handle`]): `async fn` handlers run natively
//! on the event loop, sync handlers on the blocking pool.
//!
//! WebSocket routes (spring-web's `RouteKind::Ws`) require the crate's `ws`
//! feature (default off, mirroring the YAML gating discipline):
//! `spring-web-axum = { features = ["ws"] }`. Enabled, the adapter upgrades
//! the handshake and drives the neutral `WsHandler` session; disabled, a
//! route table containing WS routes fails at start-up with a guiding error
//! instead of silently skipping them. Middleware on a WS route scopes to the
//! handshake — a short-circuit response rejects the upgrade.

mod server;
#[cfg(feature = "ws")]
pub(crate) mod ws;

pub use server::AxumWebServer;
