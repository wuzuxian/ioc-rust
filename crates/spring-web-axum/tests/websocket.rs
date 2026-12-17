//! WebSocket adapter integration tests (require the `ws` feature): real
//! handshakes over TCP driven by a tokio-tungstenite client, covering echo,
//! handshake middleware rejection, disconnect propagation, subprotocol
//! negotiation and shutdown within the drain budget.

#![cfg(feature = "ws")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use spring::lifecycle::{AppContext, ReadySignal, Server};
use spring::SpringResult;
use spring_web::{ws_handler_fn, RouteDef, RouteTable, WsClose, WsMessage};
use tokio_tungstenite::tungstenite::Message;

/// Starts an [`AxumWebServer`] on an ephemeral port on a dedicated thread
/// (the way the generated wiring runs it) and returns its `127.0.0.1` port.
fn start_server(
    routes: Vec<RouteDef>,
    drain_timeout: Option<Duration>,
) -> SpringResult<(u16, AppContext, Arc<spring_web_axum::AxumWebServer>)> {
    let mut server =
        spring_web_axum::AxumWebServer::new(Arc::new(RouteTable::new(routes)), "127.0.0.1:0")?;
    if let Some(budget) = drain_timeout {
        server = server.with_drain_timeout(budget);
    }
    let server = Arc::new(server);
    let port = server
        .url()
        .rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .expect("url has a port");

    let ctx = AppContext::new();
    let ready = ReadySignal::new(1);
    let barrier = ready.clone();
    let run_server = server.clone();
    let run_ctx = ctx.clone();
    std::thread::spawn(move || {
        run_server.run(run_ctx, ready).expect("server thread runs");
    });
    // Wait for the ready barrier before returning: traffic must only flow
    // once the server reported ready.
    while !barrier.is_released() {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok((port, ctx, server))
}

fn ws_url(port: u16, path: &str) -> String {
    format!("ws://127.0.0.1:{port}{path}")
}

#[tokio::test]
async fn echo_over_upgraded_session() {
    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move {
            while let Some(message) = session.recv().await {
                match message? {
                    WsMessage::Text(text) => {
                        session
                            .send(WsMessage::Text(format!("echo: {text}")))
                            .await?;
                    }
                    WsMessage::Binary(bytes) => {
                        session.send(WsMessage::Binary(bytes)).await?;
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
            Ok(())
        },
    );
    let (port, ctx, server) = start_server(vec![RouteDef::ws("/ws/echo", handler)], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/echo"))
        .await
        .expect("handshake succeeds");
    client
        .send(Message::Text("ping".into()))
        .await
        .expect("send works");
    let reply = client
        .next()
        .await
        .expect("reply arrives")
        .expect("reply is clean");
    assert_eq!(reply, Message::Text("echo: ping".into()));

    // Binary frames round-trip untouched.
    client
        .send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .expect("binary send works");
    let reply = client
        .next()
        .await
        .expect("reply arrives")
        .expect("reply is clean");
    assert_eq!(reply, Message::Binary(vec![1, 2, 3].into()));

    // A client close frame ends the session from the handler side.
    client.close(None).await.expect("close works");

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn handshake_middleware_short_circuit_rejects_the_upgrade() {
    struct Reject;
    impl spring_web::Middleware for Reject {
        fn process(
            &self,
            _request: spring_web::Request,
            _next: &dyn Fn(spring_web::Request) -> SpringResult<spring_web::Response>,
        ) -> SpringResult<spring_web::Response> {
            Ok(spring_web::Response::error(401, "not authenticated"))
        }
    }
    let handler = ws_handler_fn(
        |_session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move { Ok(()) },
    );
    let route = RouteDef::ws("/ws/guarded", handler).with_middleware(Arc::new(Reject));
    let (port, ctx, server) = start_server(vec![route], None).unwrap();

    let error = tokio_tungstenite::connect_async(ws_url(port, "/ws/guarded"))
        .await
        .expect_err("the upgrade is rejected");
    assert!(
        error.to_string().contains("401"),
        "rejection surfaces the middleware status: {error}"
    );

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn handshake_middleware_extensions_reach_the_session() {
    /// Identity installed at handshake time, read by the session handler.
    #[derive(Clone)]
    struct Identity(String);
    struct InstallIdentity;
    impl spring_web::Middleware for InstallIdentity {
        fn process(
            &self,
            mut request: spring_web::Request,
            next: &dyn Fn(spring_web::Request) -> SpringResult<spring_web::Response>,
        ) -> SpringResult<spring_web::Response> {
            request.set_extension(Identity("user-42".to_string()));
            next(request)
        }
    }

    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, request: spring_web::Request| async move {
            let identity = request
                .extension::<Identity>()
                .expect("handshake middleware extension reaches the session");
            session
                .send(WsMessage::Text(format!("hello {}", identity.0)))
                .await?;
            Ok(())
        },
    );
    let route = RouteDef::ws("/ws/identity", handler).with_middleware(Arc::new(InstallIdentity));
    let (port, ctx, server) = start_server(vec![route], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/identity"))
        .await
        .expect("handshake succeeds");
    let greeting = client
        .next()
        .await
        .expect("greeting arrives")
        .expect("clean");
    assert_eq!(greeting, Message::Text("hello user-42".into()));

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn peer_disconnect_propagates_into_the_session() {
    let disconnected = Arc::new(AtomicBool::new(false));
    let flag = disconnected.clone();
    let handler = ws_handler_fn(
        move |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| {
            let flag = flag.clone();
            async move {
                // One echo to prove liveness, then wait for the peer to go.
                while let Some(message) = session.recv().await {
                    if let WsMessage::Text(text) = message? {
                        session.send(WsMessage::Text(text)).await?;
                    }
                }
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    let (port, ctx, server) =
        start_server(vec![RouteDef::ws("/ws/room/{name}", handler)], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/room/demo"))
        .await
        .expect("handshake succeeds");
    client
        .send(Message::Text("hello".into()))
        .await
        .expect("send works");
    let reply = client
        .next()
        .await
        .expect("reply arrives")
        .expect("reply is clean");
    assert_eq!(reply, Message::Text("hello".into()));

    client.close(None).await.expect("close works");
    let observed = tokio::time::timeout(Duration::from_secs(5), async {
        while !disconnected.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(observed.is_ok(), "handler observes the disconnect");

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn session_request_snapshot_carries_params_and_headers() {
    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, request: spring_web::Request| async move {
            let room = request.path_param("name")?.to_string();
            let agent = request.header("user-agent").unwrap_or("none").to_string();
            session
                .send(WsMessage::Text(format!("{room}/{agent}")))
                .await?;
            Ok(())
        },
    );
    let (port, ctx, server) =
        start_server(vec![RouteDef::ws("/ws/room/{name}", handler)], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(
        tokio_tungstenite::tungstenite::http::Request::builder()
            .uri(ws_url(port, "/ws/room/lobby"))
            .header("host", "127.0.0.1")
            .header("user-agent", "integration-test")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .body(())
            .unwrap(),
    )
    .await
    .expect("handshake succeeds");
    let reply = client
        .next()
        .await
        .expect("snapshot reply arrives")
        .expect("clean");
    assert_eq!(reply, Message::Text("lobby/integration-test".into()));

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn route_subprotocols_negotiate() {
    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move {
            session.send(WsMessage::Text("ready".to_string())).await?;
            Ok(())
        },
    );
    let route = RouteDef::ws("/ws/chat", handler)
        .with_subprotocols(["chat.v1".to_string(), "chat.v2".to_string()]);
    let (port, ctx, server) = start_server(vec![route], None).unwrap();

    // The client offers both protocols; the server picks the first match.
    let (_client, response) = tokio_tungstenite::connect_async(
        tokio_tungstenite::tungstenite::http::Request::builder()
            .uri(ws_url(port, "/ws/chat"))
            .header("host", "127.0.0.1")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-protocol", "chat.v1, chat.v2")
            .body(())
            .unwrap(),
    )
    .await
    .expect("handshake succeeds");
    let negotiated = response
        .headers()
        .get("sec-websocket-protocol")
        .expect("protocol negotiated")
        .to_str()
        .unwrap();
    assert_eq!(negotiated, "chat.v1", "first offered match wins");

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn too_small_write_buffer_bound_is_rejected_at_startup() {
    let handler = ws_handler_fn(
        |_session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move { Ok(()) },
    );
    // 64 KiB sits below axum's internal 128 KiB write buffer, where axum
    // would panic at upgrade time; the adapter refuses it at startup.
    let route = RouteDef::ws("/ws/tiny", handler).with_max_write_buffer_size(64 * 1024);
    let server =
        spring_web_axum::AxumWebServer::new(Arc::new(RouteTable::new(vec![route])), "127.0.0.1:0")
            .unwrap();
    // `run` bridges through the framework runtime, so call it from a plain
    // thread like the generated wiring does.
    let error = tokio::task::spawn_blocking(move || {
        server.run(AppContext::new(), ReadySignal::new(1)).err()
    })
    .await
    .expect("blocking task finishes")
    .expect("an undersized write buffer bound is rejected");
    assert!(
        error.to_string().contains("max_write_buffer_size"),
        "the error names the offending setting: {error}"
    );
}

#[tokio::test]
async fn close_reason_round_trips_in_both_directions() {
    // The server closes with an explanatory reason; the client must read the
    // code and the text, not just the code.
    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move {
            session
                .close(WsClose::with_reason(4001, "room is full"))
                .await?;
            Ok(())
        },
    );
    let (port, ctx, server) = start_server(vec![RouteDef::ws("/ws/full", handler)], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/full"))
        .await
        .expect("handshake succeeds");
    let frame = loop {
        match client
            .next()
            .await
            .expect("a frame arrives")
            .expect("clean")
        {
            Message::Close(frame) => break frame.expect("close frame carries a payload"),
            _ => continue,
        }
    };
    assert_eq!(u16::from(frame.code), 4001);
    assert_eq!(frame.reason.as_str(), "room is full");

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn peer_close_reason_reaches_the_handler() {
    // The client closes with a reason; the handler observes code and text.
    let seen = Arc::new(std::sync::Mutex::new(None));
    let handler = {
        let seen = seen.clone();
        ws_handler_fn(
            move |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| {
                let seen = seen.clone();
                async move {
                    while let Some(frame) = session.recv().await {
                        if let WsMessage::Close(close) = frame? {
                            *seen.lock().unwrap() = Some(close);
                            break;
                        }
                    }
                    Ok(())
                }
            },
        )
    };
    let (port, ctx, server) = start_server(vec![RouteDef::ws("/ws/bye", handler)], None).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/bye"))
        .await
        .expect("handshake succeeds");
    client
        .close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
            code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Library(4100),
            reason: "gone fishing".into(),
        }))
        .await
        .expect("close sent");

    let observed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if seen.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(observed.is_ok(), "handler observes the peer close");
    let close = seen
        .lock()
        .unwrap()
        .clone()
        .expect("close reached the handler");
    assert_eq!(close.code, Some(4100));
    assert_eq!(close.reason.as_deref(), Some("gone fishing"));

    ctx.cancel();
    server.stop().unwrap();
}

#[tokio::test]
async fn open_session_shuts_down_within_the_drain_budget() {
    // The handler greets once and then waits on recv forever; only the
    // server's drain budget may tear the session down.
    let handler = ws_handler_fn(
        |mut session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move {
            session.send(WsMessage::Text("welcome".to_string())).await?;
            while let Some(message) = session.recv().await {
                if let Ok(WsMessage::Close(_)) = message {
                    break;
                }
            }
            Ok(())
        },
    );
    let budget = Duration::from_millis(300);
    let (port, ctx, server) =
        start_server(vec![RouteDef::ws("/ws/hold", handler)], Some(budget)).unwrap();

    let (mut client, _response) = tokio_tungstenite::connect_async(ws_url(port, "/ws/hold"))
        .await
        .expect("handshake succeeds");
    let greeting = client
        .next()
        .await
        .expect("greeting arrives")
        .expect("clean");
    assert_eq!(greeting, Message::Text("welcome".into()));

    let started = std::time::Instant::now();
    server.stop().expect("stop accepted");
    // run() itself runs on its own thread; poll for the listener going away
    // by asserting a fresh connect eventually fails, within budget + slack.
    let mut shut_down = false;
    while started.elapsed() < Duration::from_secs(3) {
        if tokio_tungstenite::connect_async(ws_url(port, "/ws/hold"))
            .await
            .is_err()
        {
            shut_down = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        shut_down,
        "drain budget closes the listener despite the open session"
    );
    ctx.cancel();
}
