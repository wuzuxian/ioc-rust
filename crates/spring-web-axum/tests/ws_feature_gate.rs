//! Default-build behaviour for WebSocket routes (runs without the `ws`
//! feature): a route table containing a WS route must fail at start-up with
//! a guiding error, not silently skip the route.

#![cfg(not(feature = "ws"))]

use std::sync::Arc;

use spring::lifecycle::AppContext;
use spring::Server as _;
use spring_web::{ws_handler_fn, RouteDef, RouteTable};

#[test]
fn ws_route_without_the_feature_fails_with_a_guiding_error() {
    let handler = ws_handler_fn(
        |_session: Box<dyn spring_web::WsSession>, _request: spring_web::Request| async move { Ok(()) },
    );
    let server = spring_web_axum::AxumWebServer::new(
        Arc::new(RouteTable::new(vec![RouteDef::ws("/ws/chat", handler)])),
        "127.0.0.1:0",
    )
    .unwrap();

    let error = server
        .run(AppContext::new(), spring::lifecycle::ReadySignal::new(1))
        .err()
        .expect("a WS route without the ws feature must fail at start-up");
    let message = error.to_string();
    assert!(
        message.contains("`ws` feature"),
        "the error names the feature to enable: {message}"
    );
    assert!(
        message.contains("features = [\"ws\"]"),
        "the error shows the cargo snippet: {message}"
    );
}
