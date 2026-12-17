//! Integration tests: the crate's own test proto is served through
//! [`GrpcServer`] and exercised with the generated tonic client — unary and
//! server-streaming RPCs, the ready barrier, drain shutdown and the
//! `builder().runtime(handle)` unified-runtime scenario.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use spring::lifecycle::{AppContext, AsyncServer, AsyncServerAdapter, ReadySignal, Server};
use spring::SpringResult;
use spring_grpc::GrpcServer;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt};

mod pb {
    include!(concat!(env!("OUT_DIR"), "/greeter.rs"));
}

use pb::greeter_server::Greeter;
use pb::{greeter_client::GreeterClient, greeter_server::GreeterServer, HelloReply, HelloRequest};
use tonic::transport::Channel;
use tonic::{Request, Response, Status, Streaming};

/// Test service: unary greets the caller; server-streaming sends `count`
/// numbered replies. With `hold_open` the stream then stays open until the
/// transport tears it down (drain test); otherwise it ends normally.
#[derive(Default)]
struct TestGreeter {
    reply_count: usize,
    hold_open: bool,
}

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
        request: Request<HelloRequest>,
    ) -> Result<Response<Self::LotsOfRepliesStream>, Status> {
        let name = request.into_inner().name;
        let count = self.reply_count;
        let hold_open = self.hold_open;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            for i in 0..count {
                let reply = HelloReply {
                    message: format!("reply {i} for {name}"),
                };
                if tx.send(Ok(reply)).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // Hold the stream open until the transport closes it (the drain
            // budget is what cuts this loop short in the shutdown test).
            if hold_open {
                while !tx.is_closed() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            // Dropping `tx` ends the stream for normal calls.
        });
        Ok(Response::new(
            Box::pin(ReceiverStream::new(rx)) as Self::LotsOfRepliesStream
        ))
    }
}

/// A running server plus the handles needed to steer it: the client is
/// returned only after the server's ready barrier was released, which is the
/// contract under test (`run` reports ready only after bind).
struct Running {
    client: GreeterClient<Channel>,
    ctx: AppContext,
    server: Arc<GrpcServer>,
    run: tokio::task::JoinHandle<SpringResult<()>>,
}

async fn start_server(
    service: TestGreeter,
    drain_timeout: Option<Duration>,
) -> SpringResult<Running> {
    let mut builder = GrpcServer::builder("127.0.0.1:0")?.add_service(GreeterServer::new(service));
    if let Some(budget) = drain_timeout {
        builder = builder.drain_timeout(budget);
    }
    let server = Arc::new(builder.build()?);
    let addr = server.local_addr();

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let run_server = server.clone();
    let run_ctx = ctx.clone();
    let run = tokio::spawn(async move { run_server.run(run_ctx, ready).await });

    // The barrier opens only once `run` reported ready; wait for exactly
    // that instead of racing the first connect attempt.
    let released = tokio::time::timeout(Duration::from_secs(5), async {
        while !barrier.is_released() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(released.is_ok(), "server reports ready within 5s");

    let mut client = None;
    for _ in 0..100 {
        match GreeterClient::connect(format!("http://{addr}")).await {
            Ok(connected) => {
                client = Some(connected);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    let client = client.expect("server accepts clients after readiness");
    Ok(Running {
        client,
        ctx,
        server,
        run,
    })
}

#[tokio::test]
async fn unary_call_roundtrip() -> SpringResult<()> {
    let mut running = start_server(TestGreeter::default(), None).await?;

    let reply = running
        .client
        .say_hello(HelloRequest {
            name: "M12".to_string(),
        })
        .await
        .expect("unary call succeeds")
        .into_inner();
    assert_eq!(reply.message, "Hello, M12!");

    running.ctx.cancel();
    let outcome = running.run.await.expect("run task completes");
    assert!(outcome.is_ok(), "run() succeeds after cancellation");
    Ok(())
}

#[tokio::test]
async fn server_streaming_roundtrip() -> SpringResult<()> {
    let mut running = start_server(
        TestGreeter {
            reply_count: 3,
            hold_open: false,
        },
        None,
    )
    .await?;

    let stream: Streaming<HelloReply> = running
        .client
        .lots_of_replies(HelloRequest {
            name: "stream".to_string(),
        })
        .await
        .expect("streaming call accepted")
        .into_inner();
    let replies: Vec<String> = stream
        .map(|message| message.expect("reply is valid").message)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(replies.len(), 3, "all three replies arrive: {replies:?}");
    assert!(replies[0].contains("reply 0 for stream"));

    running.ctx.cancel();
    let outcome = running.run.await.expect("run task completes");
    assert!(outcome.is_ok(), "run() succeeds after cancellation");
    Ok(())
}

#[tokio::test]
async fn drain_budget_cuts_off_stuck_stream() -> SpringResult<()> {
    // The stream never finishes on its own; only the drain budget may close
    // the transport, so run() must return within the budget plus slack.
    let budget = Duration::from_millis(300);
    let mut running = start_server(
        TestGreeter {
            reply_count: 1,
            hold_open: true,
        },
        Some(budget),
    )
    .await?;

    let mut stream = running
        .client
        .lots_of_replies(HelloRequest {
            name: "stuck".to_string(),
        })
        .await
        .expect("streaming call accepted")
        .into_inner();
    let first = stream
        .message()
        .await
        .expect("first reply arrives")
        .expect("reply is present");
    assert!(first.message.contains("reply 0"));

    let started = std::time::Instant::now();
    running.server.stop()?;
    let outcome = running.run.await.expect("run task completes");
    let elapsed = started.elapsed();
    assert!(outcome.is_ok(), "run() succeeds after drain: {outcome:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "drain budget cuts the stuck stream short (took {elapsed:?})"
    );
    running.ctx.cancel();
    Ok(())
}

#[test]
fn bind_conflict_fails_fast_at_build() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    // The synchronous bind runs in `builder()`, so a taken port fails before
    // any container refresh machinery is involved.
    let error = GrpcServer::builder(&format!("127.0.0.1:{port}"))
        .err()
        .expect("binding an occupied port must fail fast");
    assert!(error.to_string().contains("cannot bind gRPC server"));
}

#[test]
fn builder_without_services_is_rejected() {
    let error = GrpcServer::builder("127.0.0.1:0")
        .unwrap()
        .build()
        .err()
        .expect("an empty gRPC server must be rejected");
    assert!(error.to_string().contains("no gRPC service"));
}

/// The `SpringApplication::builder().runtime(handle)` scenario: the shared
/// runtime handle points at an application-owned runtime and the server is
/// driven through `AsyncServerAdapter` on a plain thread — exactly how the
/// generated wiring runs it.
#[test]
fn unified_runtime_adapter_scenario() -> SpringResult<()> {
    // Snapshot the built-in runtime handle first so this test can restore it
    // before the runtime it created is dropped.
    let global_handle = std::thread::spawn(|| {
        spring::async_rt::block_on(async { tokio::runtime::Handle::current() })
    })
    .join()
    .expect("global runtime reachable");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("application runtime starts");
    spring::async_rt::configure_runtime(runtime.handle().clone());

    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::new(TestGreeter {
            reply_count: 2,
            hold_open: false,
        }))
        .build()?;
    let addr = server.local_addr();

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let adapter = Arc::new(AsyncServerAdapter::new(Arc::new(server)));
    let ctx_for_thread = ctx.clone();
    let thread = std::thread::spawn(move || adapter.run(ctx_for_thread, ready));

    // The adapter bridges run() onto the configured runtime; the barrier
    // opens from there.
    let released = {
        let barrier = barrier.clone();
        spring::async_rt::block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !barrier.is_released() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
        })
    };
    assert!(released.is_ok(), "adapter-driven server reports ready");

    runtime.block_on(async {
        let mut client = None;
        for _ in 0..100 {
            match GreeterClient::connect(format!("http://{addr}")).await {
                Ok(connected) => {
                    client = Some(connected);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        let mut client = client.expect("adapter-driven server becomes connectable");
        let stream = client
            .lots_of_replies(HelloRequest {
                name: "unified".to_string(),
            })
            .await
            .expect("streaming works through the unified runtime")
            .into_inner();
        let replies: Vec<String> = stream
            .map(|message| message.expect("reply is valid").message)
            .collect::<Vec<_>>()
            .await;
        assert_eq!(replies.len(), 2);
    });

    ctx.cancel();
    thread
        .join()
        .expect("adapter thread finishes")
        .expect("run() succeeds after cancellation");

    // Restore the built-in runtime while this runtime is still alive, so
    // later lookups never resolve to a shut-down runtime.
    spring::async_rt::configure_runtime(global_handle);
    Ok(())
}
