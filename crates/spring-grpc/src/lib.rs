//! gRPC starter for the Rust Spring framework: runs [tonic] services as a
//! plain [`AsyncServer`] bean beside the HTTP server, with zero new
//! dependencies for applications that do not use it.
//!
//! The framework deliberately keeps no proto pipeline: **proto stays in the
//! application**. Each app carries `proto/*.proto` and a `build.rs` calling
//! `tonic_prost_build::compile_protos`, and the generated service trait is
//! implemented by a normal bean wired through a `#[bean(server)]` factory:
//!
//! ```ignore
//! use std::sync::Arc;
//! use std::time::Duration;
//!
//! use spring::prelude::*;
//! use spring_grpc::GrpcServer;
//!
//! #[service(name = "greeterService")]
//! pub struct GreeterImpl { /* #[inject] / #[value] as usual */ }
//!
//! #[tonic::async_trait]
//! impl pb::greeter_server::Greeter for GreeterImpl {
//!     async fn say_hello(
//!         &self,
//!         request: tonic::Request<pb::HelloRequest>,
//!     ) -> Result<pb::HelloReply, tonic::Status> {
//!         Ok(pb::HelloReply { message: format!("Hello, {}!", request.into_inner().name) })
//!     }
//! }
//!
//! #[configuration]
//! pub(crate) struct GrpcConfig {
//!     #[value("spring.grpc.server.addr", default = ":50051")]
//!     pub(crate) addr: String,
//!     #[value("spring.grpc.server.drain-timeout-ms", default = 500)]
//!     pub(crate) drain_timeout_ms: u64,
//! }
//!
//! impl GrpcConfig {
//!     #[bean(server)]
//!     pub(crate) fn grpc_server(
//!         &self,
//!         greeter: Arc<GreeterImpl>,
//!     ) -> SpringResult<Arc<dyn AsyncServer>> {
//!         Ok(Arc::new(
//!             GrpcServer::builder(&self.addr)
//!                 .add_service(pb::greeter_server::GreeterServer::new(greeter))
//!                 .drain_timeout(Duration::from_millis(self.drain_timeout_ms))
//!                 .build()?,
//!         ))
//!     }
//! }
//! ```
//!
//! Boundaries, by design:
//!
//! - The gRPC transport is tonic's own (hyper), not routed through
//!   `spring-web`'s buffered `Request` model — the two coexist as parallel
//!   [`Server`] beans on their own ports.
//! - The tonic service trait is generated code, not a local trait, so it is
//!   **not proxied for AOP**; wrap notifications around a business trait
//!   underneath the implementation instead.
//! - Streaming RPCs (unary / server / client / bidi) live inside the tonic
//!   transport; the framework only owns bind, readiness, cancellation and
//!   the drain budget.
//!
//! Configuration keys: `spring.grpc.server.addr` (default `:50051`),
//! `spring.grpc.server.enabled` (default `true`; wire the `#[conditional]`
//! on the bean factory as in the example above) and
//! `spring.grpc.server.drain-timeout-ms`. See [`GrpcServerProperties`].
//!
//! [tonic]: https://docs.rs/tonic

pub mod props;
pub mod server;

pub use props::GrpcServerProperties;
pub use server::{GrpcOptions, GrpcServer, GrpcServerBuilder};
