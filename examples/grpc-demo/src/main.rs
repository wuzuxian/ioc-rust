//! gRPC demo: a proto-first application on `spring-grpc`. The service
//! implementation is an ordinary bean; the `#[bean(server)]` factory wires
//! it into the framework lifecycle.
//!
//! Run with `cargo run -p grpc-demo`; the unary RPC answers with the
//! configured greeting prefix, and `Countdown` streams numbered replies.

use std::sync::Arc;
use std::time::Duration;

use spring::prelude::*;
use spring_grpc::{GrpcOptions, GrpcServer, GrpcServerProperties};

pub mod pb;

use pb::greeter_server::{Greeter, GreeterServer};
use pb::{CountdownRequest, HelloReply, HelloRequest};
use tokio_stream::{wrappers::ReceiverStream, Stream};
use tonic::{Request, Response, Status};

/// A tiny config-carrying bean the greeting pulls from: demonstrates that
/// the gRPC implementation is a normal bean with normal injection.
#[service]
pub struct GreetingCounter {
    #[value("grpc-demo.greeting-prefix", default = "Hello")]
    pub(crate) prefix: String,
}

#[service(name = "greeterService")]
pub struct GreeterImpl {
    #[inject]
    pub(crate) counter: Arc<GreetingCounter>,
}

#[tonic::async_trait]
impl Greeter for GreeterImpl {
    async fn say_hello(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        let name = request.into_inner().name;
        if name.trim().is_empty() {
            return Err(Status::invalid_argument("`name` must not be blank"));
        }
        Ok(Response::new(HelloReply {
            message: format!("{}, {name}!", self.counter.prefix),
        }))
    }

    type CountdownStream =
        std::pin::Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send + 'static>>;

    async fn countdown(
        &self,
        request: Request<CountdownRequest>,
    ) -> Result<Response<Self::CountdownStream>, Status> {
        let from = request.into_inner().from;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            let mut remaining = from;
            loop {
                if remaining == 0 {
                    break;
                }
                let reply = HelloReply {
                    message: format!("{remaining}…"),
                };
                if tx.send(Ok(reply)).await.is_err() {
                    // The client went away: stop producing.
                    return;
                }
                remaining -= 1;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
        Ok(Response::new(
            Box::pin(ReceiverStream::new(rx)) as Self::CountdownStream
        ))
    }
}

/// The server factory: proto types stay in the application, the framework
/// gets a plain `AsyncServer`. The transport and surface knobs are `#[value]`
/// fields, so they bind through the same configuration channel as every
/// other bean; [`GrpcServerProperties`] offers the whole struct when an
/// application prefers binding it in one go.
#[configuration]
pub(crate) struct GrpcConfig {
    #[value("spring.grpc.server.addr", default = ":50051")]
    pub(crate) addr: String,
    #[value("spring.grpc.server.drain-timeout-ms", default = 500)]
    pub(crate) drain_timeout_ms: u64,
    #[value("spring.grpc.server.timeout-ms", default = 5000)]
    pub(crate) timeout_ms: u64,
    #[value("spring.grpc.server.health", default = true)]
    pub(crate) health: bool,
    #[value("spring.grpc.server.reflection", default = true)]
    pub(crate) reflection: bool,
}

impl GrpcConfig {
    #[bean(server)]
    #[conditional(any(
        not(property = "spring.grpc.server.enabled"),
        property = "spring.grpc.server.enabled",
        value = "true"
    ))]
    pub(crate) fn grpc_server(
        &self,
        greeter: Arc<GreeterImpl>,
    ) -> SpringResult<Arc<dyn AsyncServer>> {
        // Reflection needs the demo's own descriptors to describe
        // `greeter.Greeter`; `build.rs` emits them next to the generated code.
        let descriptors: Option<&'static [u8]> = if self.reflection {
            Some(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/greeter_descriptor.bin"
            )))
        } else {
            None
        };
        Ok(Arc::new(
            GrpcServer::builder(&self.addr)?
                // `from_arc` shares the container-held singleton with tonic
                // instead of moving it into the generated wrapper.
                .add_service(GreeterServer::from_arc(greeter))
                .options(GrpcOptions {
                    request_timeout: Some(Duration::from_millis(self.timeout_ms)),
                    health: self.health,
                    reflection: self.reflection,
                    reflection_descriptors: descriptors,
                    ..GrpcOptions::default()
                })
                .drain_timeout(Duration::from_millis(self.drain_timeout_ms))
                .build()?,
        ))
    }
}

/// Startup probe: proves the whole container (including the gRPC server
/// bean) refreshed before traffic flows.
#[service]
pub struct StartupReport;

impl Runner for StartupReport {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        println!(
            "grpc-demo refreshed (uptime {}ms); serving gRPC",
            ctx.uptime_ms()
        );
        Ok(())
    }
}

/// The `#[tokio::main]` unified-runtime template: the framework's async
/// machinery (bean factories, runners, the gRPC server) shares this
/// application's runtime.
#[tokio::main]
async fn main() -> SpringResult<()> {
    let mut app = SpringApplication::builder()
        .config_file("application.toml")
        .runtime(tokio::runtime::Handle::current())
        .definitions(generated::definitions())
        .run_async()?;

    // The same properties any starter reads; shown here so the demo is
    // self-documenting about its configuration surface.
    let properties = GrpcServerProperties::bind(app.context().config())?;
    println!(
        "grpc server on {} (drain {:?})",
        properties.addr,
        properties.drain_timeout()
    );

    println!("grpc-demo running; Ctrl-C to stop");
    app.wait_for_shutdown_async().await;
    app.shutdown();
    Ok(())
}

mod generated;
