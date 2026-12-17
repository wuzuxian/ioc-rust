//! Transport-neutral WebSocket session protocol.
//!
//! The abstractions here mirror the HTTP half of the crate: [`WsMessage`],
//! [`WsSession`] and [`WsHandler`] are plain data and traits, so handlers stay
//! portable across engines. An adapter (e.g. `spring-web-axum` behind its `ws`
//! feature) performs the HTTP upgrade, wraps its native socket into a
//! [`WsSession`] and drives [`WsHandler::handle`] to completion — returning
//! from `handle` ends the session.
//!
//! Shutdown is a two-layer contract: long-lived handlers observe
//! `AppContext` cancellation themselves, and the adapter's drain budget
//! force-closes the transport if a session outlives it. Middleware (route
//! `middleware = "..."`) only scopes to the handshake: it sees the upgrade
//! request, and a short-circuit response rejects the upgrade; per-frame
//! interception is deliberately not part of this protocol.

use std::future::Future;
use std::sync::Arc;

use spring::SpringResult;

use crate::http::Request;

/// A single WebSocket frame, independent of any engine's message type.
///
/// Control frames are surfaced to the handler: a received
/// [`WsMessage::Close`] means the peer initiated the close handshake (the
/// adapter answers it automatically); ping/pong are visible but adapters may
/// answer pings themselves. `Close` carries only the status code — reason
/// text is intentionally not part of the neutral protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// `None` means a close frame without a status code.
    Close(Option<u16>),
}

/// One upgraded WebSocket connection, seen from the handler side.
///
/// `recv` returning `None` is the definitive end: the peer closed or the
/// transport failed. Sending after that fails. There is no separate split
/// sink/stream pair — full-duplex handlers drive `recv` and compose sends
/// through `select!` on other sources (channels, timers, `AppContext`).
#[spring::async_trait]
pub trait WsSession: Send {
    /// Next frame from the peer; `None` when the session is closed.
    async fn recv(&mut self) -> Option<SpringResult<WsMessage>>;

    async fn send(&mut self, message: WsMessage) -> SpringResult<()>;

    /// Sends a close frame; `code` defaults to a frame without a status.
    /// The peer's acknowledgement (or session teardown) still ends `recv`.
    async fn close(&mut self, code: Option<u16>) -> SpringResult<()>;
}

/// A WebSocket endpoint: called once after the HTTP upgrade succeeded,
/// returning exactly when the session ends (peer close, handler choice or
/// context cancellation). `request` is a snapshot of the upgrade request —
/// headers, path, path params, query and extensions are available; the body
/// is empty. Extensions are the ones the handshake middleware chain left on
/// the request (an authenticated identity, request ids, …), so handlers read
/// handshake-installed context the same way HTTP handlers do.
#[spring::async_trait]
pub trait WsHandler: Send + Sync {
    async fn handle(&self, session: Box<dyn WsSession>, request: Request) -> SpringResult<()>;
}

/// Adapts an async controller method into an [`Arc<dyn WsHandler>`], the
/// same role [`crate::async_handler_fn`] plays for HTTP routes. Generated
/// code calls this for `#[ws]` routes; hand-built route tables can too.
pub fn ws_handler_fn<F, Fut>(function: F) -> Arc<dyn WsHandler>
where
    F: Fn(Box<dyn WsSession>, Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = SpringResult<()>> + Send + 'static,
{
    Arc::new(FnWsHandler { function })
}

/// The [`WsHandler`] produced by [`ws_handler_fn`].
pub struct FnWsHandler<F, Fut>
where
    F: Fn(Box<dyn WsSession>, Request) -> Fut + Send + Sync,
    Fut: Future<Output = SpringResult<()>> + Send,
{
    function: F,
}

#[spring::async_trait]
impl<F, Fut> WsHandler for FnWsHandler<F, Fut>
where
    F: Fn(Box<dyn WsSession>, Request) -> Fut + Send + Sync,
    Fut: Future<Output = SpringResult<()>> + Send,
{
    async fn handle(&self, session: Box<dyn WsSession>, request: Request) -> SpringResult<()> {
        (self.function)(session, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal in-memory session driving an echo handler without any
    /// transport, proving the trait shapes compose on their own terms.
    struct LoopbackSession {
        inbox: tokio::sync::mpsc::Receiver<WsMessage>,
        sent: Arc<std::sync::Mutex<Vec<WsMessage>>>,
    }

    #[spring::async_trait]
    impl WsSession for LoopbackSession {
        async fn recv(&mut self) -> Option<SpringResult<WsMessage>> {
            // A closed inbox is the neutral "peer closed" signal.
            self.inbox.recv().await.map(Ok)
        }

        async fn send(&mut self, message: WsMessage) -> SpringResult<()> {
            self.sent.lock().unwrap().push(message);
            Ok(())
        }

        async fn close(&mut self, code: Option<u16>) -> SpringResult<()> {
            self.send(WsMessage::Close(code)).await
        }
    }

    #[tokio::test]
    async fn ws_handler_fn_drives_a_session_to_its_end() {
        let (tx, rx) = tokio::sync::mpsc::channel::<WsMessage>(4);
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler = ws_handler_fn(
            move |mut session: Box<dyn WsSession>, request: Request| async move {
                assert_eq!(request.path, "/ws/echo");
                while let Some(message) = session.recv().await {
                    match message? {
                        WsMessage::Text(text) => {
                            session
                                .send(WsMessage::Text(format!("echo: {text}")))
                                .await?;
                        }
                        WsMessage::Close(_) => break,
                        _ => {}
                    }
                }
                Ok(())
            },
        );

        let session: Box<dyn WsSession> = Box::new(LoopbackSession {
            inbox: rx,
            sent: sent.clone(),
        });
        let request = Request::new(crate::http::HttpMethod::Get, "/ws/echo");
        let drive = async move {
            tx.send(WsMessage::Text("one".to_string())).await.unwrap();
            tx.send(WsMessage::Text("two".to_string())).await.unwrap();
            // A peer close frame ends the loop without an echo; dropping `tx`
            // afterwards makes the next `recv` return `None`.
            tx.send(WsMessage::Close(Some(1000))).await.unwrap();
            drop(tx);
        };
        tokio::join!(handler.handle(session, request), drive)
            .0
            .expect("session ends cleanly");

        let echo_log = sent.lock().unwrap();
        assert_eq!(
            &*echo_log,
            &[
                WsMessage::Text("echo: one".to_string()),
                WsMessage::Text("echo: two".to_string()),
            ]
        );
    }
}
