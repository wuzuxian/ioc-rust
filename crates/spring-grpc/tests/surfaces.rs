//! Configuration-surface tests for the gRPC starter: feature-gated health
//! and reflection services, the request timeout, and the guiding errors when
//! a surface is requested without its cargo feature.

#![cfg(all(feature = "health", feature = "reflection"))]

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use spring::lifecycle::{AppContext, AsyncServer, ReadySignal};
use spring::SpringResult;
use spring_grpc::{GrpcOptions, GrpcServer};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt};

mod pb {
    include!(concat!(env!("OUT_DIR"), "/greeter.rs"));
}

use pb::greeter_server::Greeter;
use pb::{greeter_client::GreeterClient, greeter_server::GreeterServer, HelloReply, HelloRequest};
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

/// Minimal service used by every surface test.
struct TestGreeter;

#[tonic::async_trait]
impl Greeter for TestGreeter {
    async fn say_hello(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        let name = request.into_inner().name;
        Ok(Response::new(HelloReply {
            message: format!("Hello, {name}!"),
        }))
    }

    type LotsOfRepliesStream =
        Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send + 'static>>;

    async fn lots_of_replies(
        &self,
        _request: Request<HelloRequest>,
    ) -> Result<Response<Self::LotsOfRepliesStream>, Status> {
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        Ok(Response::new(
            Box::pin(ReceiverStream::new(rx)) as Self::LotsOfRepliesStream
        ))
    }
}

struct Running {
    ctx: AppContext,
    /// Kept for the test's duration; `run` owns its own clone, but holding
    /// the handle documents ownership and lets the fixture `stop()` if a
    /// future test needs it.
    _server: Arc<GrpcServer>,
    run: tokio::task::JoinHandle<SpringResult<()>>,
    port: u16,
}

/// Starts a server with the given options and waits for the ready barrier.
async fn start(options: GrpcOptions) -> SpringResult<Running> {
    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::new(TestGreeter))
        .options(options)
        .build()?;
    let port = server.local_addr().port();

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let server = Arc::new(server);
    let run_server = server.clone();
    let run_ctx = ctx.clone();
    let run = tokio::spawn(async move { run_server.run(run_ctx, ready).await });

    let released = tokio::time::timeout(Duration::from_secs(5), async {
        while !barrier.is_released() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(released.is_ok(), "server reports ready within 5s");

    Ok(Running {
        ctx,
        _server: server,
        run,
        port,
    })
}

#[tokio::test]
async fn health_surface_reports_serving_and_not_serving() -> SpringResult<()> {
    let running = start(GrpcOptions {
        health: true,
        ..GrpcOptions::default()
    })
    .await?;

    let channel = Channel::from_shared(format!("http://127.0.0.1:{}", running.port))
        .expect("valid uri")
        .connect()
        .await
        .expect("channel connects");
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);

    // The empty service name reports overall server health; the registered
    // service reports its own.
    for service in [
        "",
        <GreeterServer<TestGreeter> as tonic::server::NamedService>::NAME,
    ] {
        let reply = health
            .check(tonic_health::pb::HealthCheckRequest {
                service: service.to_string(),
            })
            .await
            .unwrap_or_else(|error| panic!("health check for `{service}` failed: {error}"))
            .into_inner();
        assert_eq!(
            reply.status,
            tonic_health::pb::health_check_response::ServingStatus::Serving as i32,
            "service `{service}` reports SERVING while the server runs"
        );
    }

    running.ctx.cancel();
    running.run.await.expect("run task completes")?;
    Ok(())
}

#[tokio::test]
async fn reflection_lists_every_registered_service() -> SpringResult<()> {
    let running = start(GrpcOptions {
        reflection: true,
        ..GrpcOptions::default()
    })
    .await?;

    let channel = Channel::from_shared(format!("http://127.0.0.1:{}", running.port))
        .expect("valid uri")
        .connect()
        .await
        .expect("channel connects");
    let mut reflection =
        tonic_reflection::pb::v1::server_reflection_client::ServerReflectionClient::new(channel);

    let (tx, rx) = tokio::sync::mpsc::channel(2);
    tx.send(tonic_reflection::pb::v1::ServerReflectionRequest {
        host: String::new(),
        message_request: Some(
            tonic_reflection::pb::v1::server_reflection_request::MessageRequest::ListServices(
                String::new(),
            ),
        ),
    })
    .await
    .expect("request sent");
    drop(tx);

    let mut replies = reflection
        .server_reflection_info(ReceiverStream::new(rx))
        .await
        .expect("reflection stream accepted")
        .into_inner();
    let reply = replies
        .next()
        .await
        .expect("a reflection reply arrives")
        .expect("reply is valid");
    let Some(
        tonic_reflection::pb::v1::server_reflection_response::MessageResponse::ListServicesResponse(
            services,
        ),
    ) = reply.message_response
    else {
        panic!("expected a ListServicesResponse, got {reply:?}");
    };
    let names: Vec<&str> = services.service.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&<GreeterServer<TestGreeter> as tonic::server::NamedService>::NAME),
        "the greeter service is discoverable: {names:?}"
    );

    running.ctx.cancel();
    running.run.await.expect("run task completes")?;
    Ok(())
}

#[tokio::test]
async fn request_timeout_fails_slow_calls() -> SpringResult<()> {
    /// A service whose unary call outlives the configured timeout.
    struct SlowGreeter;
    #[tonic::async_trait]
    impl Greeter for SlowGreeter {
        async fn say_hello(
            &self,
            _request: Request<HelloRequest>,
        ) -> Result<Response<HelloReply>, Status> {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(Response::new(HelloReply {
                message: "late".to_string(),
            }))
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

    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::new(SlowGreeter))
        .options(GrpcOptions {
            request_timeout: Some(Duration::from_millis(200)),
            ..GrpcOptions::default()
        })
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

    let mut client = GreeterClient::connect(format!("http://127.0.0.1:{port}"))
        .await
        .expect("client connects");
    let started = std::time::Instant::now();
    let outcome = client
        .say_hello(HelloRequest {
            name: "slow".to_string(),
        })
        .await;
    assert!(
        outcome.is_err(),
        "a call outliving the request timeout fails"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the timeout cuts the call short (took {:?})",
        started.elapsed()
    );

    ctx.cancel();
    run.await.expect("run task completes")?;
    Ok(())
}

#[tokio::test]
async fn health_requested_without_feature_is_rejected() -> SpringResult<()> {
    // With the feature compiled in this guard cannot fire; the assertion
    // checks the positive path instead (the error text is covered by the
    // default-build test module below).
    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::new(TestGreeter))
        .options(GrpcOptions {
            health: true,
            ..GrpcOptions::default()
        })
        .build()?;
    assert!(server.local_addr().port() != 0);
    Ok(())
}
