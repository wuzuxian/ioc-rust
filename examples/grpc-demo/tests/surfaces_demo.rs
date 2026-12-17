//! Demo surface smoke: the configured health and reflection services answer
//! on the demo's server. Uses the same container wiring path as `main` but on
//! an ephemeral port so the test never fights a running demo.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use spring::prelude::*;
use spring_grpc::{GrpcOptions, GrpcServer};
use tokio_stream::{Stream, StreamExt};

#[path = "../src/pb.rs"]
mod pb;

use pb::greeter_server::{Greeter, GreeterServer};
use pb::{HelloReply, HelloRequest};
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

struct GreeterImpl;

#[tonic::async_trait]
impl Greeter for GreeterImpl {
    async fn say_hello(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        Ok(Response::new(HelloReply {
            message: format!("Hello, {}!", request.into_inner().name),
        }))
    }

    type CountdownStream = Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send + 'static>>;

    async fn countdown(
        &self,
        _request: Request<pb::CountdownRequest>,
    ) -> Result<Response<Self::CountdownStream>, Status> {
        Ok(Response::new(
            Box::pin(tokio_stream::empty()) as Self::CountdownStream
        ))
    }
}

#[tokio::test]
async fn demo_health_and_reflection_answer() -> SpringResult<()> {
    let descriptors: &'static [u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/greeter_descriptor.bin"));
    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::new(GreeterImpl))
        .options(GrpcOptions {
            health: true,
            reflection: true,
            reflection_descriptors: Some(descriptors),
            ..GrpcOptions::default()
        })
        .drain_timeout(Duration::from_millis(300))
        .build()?;
    let port = server.local_addr().port();

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let server = Arc::new(server);
    let run_server = server.clone();
    let run_ctx = ctx.clone();
    let run = tokio::spawn(async move { run_server.run(run_ctx, ready).await });
    while !barrier.is_released() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let channel = Channel::from_shared(format!("http://127.0.0.1:{port}"))
        .expect("valid uri")
        .connect()
        .await
        .expect("channel connects");

    // Health reports the demo service and overall health as SERVING.
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel.clone());
    for service in ["", "greeter.Greeter"] {
        let reply = health
            .check(tonic_health::pb::HealthCheckRequest {
                service: service.to_string(),
            })
            .await
            .unwrap_or_else(|error| panic!("health check for `{service}`: {error}"))
            .into_inner();
        assert_eq!(
            reply.status,
            tonic_health::pb::health_check_response::ServingStatus::Serving as i32
        );
    }

    // Reflection can describe the demo's own proto from its descriptor set.
    let mut reflection =
        tonic_reflection::pb::v1::server_reflection_client::ServerReflectionClient::new(channel);
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    tx.send(tonic_reflection::pb::v1::ServerReflectionRequest {
        host: String::new(),
        message_request: Some(
            tonic_reflection::pb::v1::server_reflection_request::MessageRequest::FileContainingSymbol(
                "greeter.Greeter".to_string(),
            ),
        ),
    })
    .await
    .unwrap();
    drop(tx);
    let mut replies = reflection
        .server_reflection_info(tokio_stream::wrappers::ReceiverStream::new(rx))
        .await
        .expect("reflection stream accepted")
        .into_inner();
    let reply = replies
        .next()
        .await
        .expect("a reflection reply arrives")
        .expect("reply is valid");
    assert!(
        matches!(
            reply.message_response,
            Some(
                tonic_reflection::pb::v1::server_reflection_response::MessageResponse::FileDescriptorResponse(_)
            )
        ),
        "reflection resolves greeter.Greeter to its descriptor: {reply:?}"
    );

    ctx.cancel();
    run.await.expect("run task completes")?;
    Ok(())
}
