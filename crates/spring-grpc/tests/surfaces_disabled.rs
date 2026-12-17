//! Default-build guards: requesting a feature-gated surface without its
//! cargo feature must fail at `build` with a guiding error, never silently
//! drop the surface.

#![cfg(not(all(feature = "health", feature = "reflection")))]

use std::pin::Pin;

use spring_grpc::{GrpcOptions, GrpcServer};
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

mod pb {
    include!(concat!(env!("OUT_DIR"), "/greeter.rs"));
}

use pb::greeter_server::Greeter;
use pb::{greeter_server::GreeterServer, HelloReply, HelloRequest};

/// Minimal service so a registration exists; the guards only need it to be
/// registrable.
struct TestGreeter;

#[tonic::async_trait]
impl Greeter for TestGreeter {
    async fn say_hello(
        &self,
        _request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        Ok(Response::new(HelloReply::default()))
    }

    type LotsOfRepliesStream =
        Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send + 'static>>;

    async fn lots_of_replies(
        &self,
        _request: Request<HelloRequest>,
    ) -> Result<Response<Self::LotsOfRepliesStream>, Status> {
        Ok(Response::new(
            Box::pin(tokio_stream::empty()) as Self::LotsOfRepliesStream
        ))
    }
}

#[cfg(not(feature = "health"))]
#[test]
fn health_without_feature_is_rejected_with_guidance() {
    let error = GrpcServer::builder("127.0.0.1:0")
        .unwrap()
        .add_service(GreeterServer::new(TestGreeter))
        .options(GrpcOptions {
            health: true,
            ..GrpcOptions::default()
        })
        .build()
        .err()
        .expect("health without the feature is rejected");
    assert!(
        error.to_string().contains("`health` feature"),
        "the error names the feature: {error}"
    );
}

#[cfg(not(feature = "reflection"))]
#[test]
fn reflection_without_feature_is_rejected_with_guidance() {
    let error = GrpcServer::builder("127.0.0.1:0")
        .unwrap()
        .add_service(GreeterServer::new(TestGreeter))
        .options(GrpcOptions {
            reflection: true,
            ..GrpcOptions::default()
        })
        .build()
        .err()
        .expect("reflection without the feature is rejected");
    assert!(
        error.to_string().contains("`reflection` feature"),
        "the error names the feature: {error}"
    );
}

#[test]
fn empty_server_is_rejected_before_surface_checks() {
    let error = GrpcServer::builder("127.0.0.1:0")
        .unwrap()
        .options(GrpcOptions {
            health: true,
            reflection: true,
            ..GrpcOptions::default()
        })
        .build()
        .err()
        .expect("an empty server is rejected");
    assert!(
        error.to_string().contains("no gRPC service"),
        "the empty-server error wins: {error}"
    );
}
