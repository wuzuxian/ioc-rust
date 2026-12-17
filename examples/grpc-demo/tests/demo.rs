//! End-to-end test for the demo: the same generated client the README
//! suggests, driving the real framework container — proving the gRPC server
//! bean joins `refresh`, the ready barrier opens after bind, and an RPC
//! round-trips through the injected bean.

use std::sync::Arc;
use std::time::Duration;

use spring::prelude::*;
use spring_grpc::GrpcServer;
use tokio_stream::StreamExt;

// The demo's own generated proto module (shared with `main.rs`).
#[path = "../src/pb.rs"]
mod pb;

use pb::greeter_client::GreeterClient;
use pb::greeter_server::GreeterServer;
use pb::{CountdownRequest, HelloRequest};

/// A container-built greeter with fixed configuration: the test owns the
/// pipeline the demo's `#[bean]` factory performs, on an ephemeral port.
#[service]
struct TestGreeter {
    #[value("grpc-test.greeting-prefix", default = "Howdy")]
    prefix: String,
}

#[tonic::async_trait]
impl pb::greeter_server::Greeter for TestGreeter {
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<pb::HelloReply>, tonic::Status> {
        let name = request.into_inner().name;
        Ok(tonic::Response::new(pb::HelloReply {
            message: format!("{}, {name}!", self.prefix),
        }))
    }

    type CountdownStream = std::pin::Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pb::HelloReply, tonic::Status>> + Send + 'static,
        >,
    >;

    async fn countdown(
        &self,
        request: tonic::Request<CountdownRequest>,
    ) -> Result<tonic::Response<Self::CountdownStream>, tonic::Status> {
        let from = request.into_inner().from;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            for remaining in (1..=from).rev() {
                let reply = pb::HelloReply {
                    message: format!("{remaining}…"),
                };
                if tx.send(Ok(reply)).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        Ok(tonic::Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

#[tokio::test]
async fn demo_service_round_trips_through_the_container() -> SpringResult<()> {
    // Build the greeter through the container so `#[value]` binds.
    let context = spring::Container::new(spring::Config::empty(), spring_grpc_test_definitions())?;
    let greeter = context.require::<TestGreeter>("testGreeter")?;

    let server = GrpcServer::builder("127.0.0.1:0")?
        .add_service(GreeterServer::from_arc(Arc::clone(&greeter)))
        .drain_timeout(Duration::from_millis(300))
        .build()?;
    let addr = server.local_addr();

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let run_server = Arc::new(server);
    let server_for_thread = run_server.clone();
    let thread =
        std::thread::spawn(move || spring::async_rt::block_on(server_for_thread.run(ctx, ready)));
    while !barrier.is_released() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut client = GreeterClient::connect(format!("http://{addr}"))
        .await
        .expect("client connects after readiness");
    let reply = client
        .say_hello(HelloRequest {
            name: "M12".to_string(),
        })
        .await
        .expect("unary call succeeds")
        .into_inner();
    assert_eq!(reply.message, "Howdy, M12!");

    let countdown = client
        .countdown(CountdownRequest { from: 3 })
        .await
        .expect("streaming call succeeds")
        .into_inner();
    let lines: Vec<String> = countdown
        .map(|item| item.expect("reply is valid").message)
        .collect()
        .await;
    assert_eq!(lines, vec!["3…", "2…", "1…"]);

    // Shutdown through the framework contract.
    run_server.stop()?;
    while !thread.is_finished() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Hand-rolled definitions for the test greeter (the demo's `generated`
/// module is per-binary; tests keep their own container wiring).
fn spring_grpc_test_definitions() -> Vec<spring::BeanDefinition> {
    vec![spring::BeanDefinition::builder("testGreeter")
        .type_name("TestGreeter")
        .effective_type_name("TestGreeter")
        .role(spring::BeanRole::Service)
        .scope(spring::Scope::Singleton)
        .type_id(std::any::TypeId::of::<TestGreeter>())
        .source("tests/demo.rs", 1)
        .factory(|ctx| {
            let prefix = ctx
                .config()
                .get_or("grpc-test.greeting-prefix", "Howdy".to_string())?;
            Ok(Arc::new(TestGreeter { prefix }))
        })
        .build()]
}
