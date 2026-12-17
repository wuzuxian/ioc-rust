//! Axum's WebSocket session, wrapped into the transport-neutral
//! [`WsSession`] protocol (`spring-web`, zero new dependencies there). The
//! adapter performs the HTTP upgrade; handlers only ever see the neutral
//! message types.

use spring::{async_trait, SpringError, SpringResult};
use spring_web::{WsClose, WsMessage, WsSession};

/// RFC 6455 caps a close frame's reason at 123 bytes (control frame payload
/// limit minus the 2-byte code). Longer reasons are truncated by the adapter
/// — failing the close would hide the far more useful status code.
const MAX_CLOSE_REASON_BYTES: usize = 123;

/// A live upgraded connection implementing the neutral session protocol.
///
/// Mapping notes:
/// - axum answers pings and the close handshake automatically; `recv`
///   surfaces a peer-initiated [`WsMessage::Close`] once (so handlers can
///   inspect the code and reason) and then returns `None`.
/// - `send` after the peer closed fails with a `SpringError::Other`.
pub(crate) struct AxumWsSession {
    socket: axum::extract::ws::WebSocket,
}

impl AxumWsSession {
    pub(crate) fn new(socket: axum::extract::ws::WebSocket) -> Self {
        Self { socket }
    }
}

#[async_trait]
impl WsSession for AxumWsSession {
    async fn recv(&mut self) -> Option<SpringResult<WsMessage>> {
        match self.socket.recv().await {
            None => None,
            Some(Err(error)) => Some(Err(SpringError::Other {
                message: format!("websocket receive failed: {error}"),
            })),
            Some(Ok(message)) => Some(Ok(map_incoming(message))),
        }
    }

    async fn send(&mut self, message: WsMessage) -> SpringResult<()> {
        self.socket
            .send(map_outgoing(message))
            .await
            .map_err(|error| SpringError::Other {
                message: format!("websocket send failed: {error}"),
            })
    }

    async fn close(&mut self, close: WsClose) -> SpringResult<()> {
        self.send(WsMessage::Close(close)).await
    }
}

fn map_incoming(message: axum::extract::ws::Message) -> WsMessage {
    match message {
        axum::extract::ws::Message::Text(text) => WsMessage::Text(text.to_string()),
        axum::extract::ws::Message::Binary(bytes) => WsMessage::Binary(bytes.to_vec()),
        axum::extract::ws::Message::Ping(bytes) => WsMessage::Ping(bytes.to_vec()),
        axum::extract::ws::Message::Pong(bytes) => WsMessage::Pong(bytes.to_vec()),
        axum::extract::ws::Message::Close(frame) => {
            WsMessage::Close(frame.map_or_else(WsClose::empty, |frame| WsClose {
                code: Some(frame.code),
                reason: if frame.reason.is_empty() {
                    None
                } else {
                    Some(frame.reason.to_string())
                },
            }))
        }
    }
}

fn map_outgoing(message: WsMessage) -> axum::extract::ws::Message {
    use axum::extract::ws::{CloseFrame, Message};
    match message {
        WsMessage::Text(text) => Message::Text(text.into()),
        WsMessage::Binary(bytes) => Message::Binary(bytes.into()),
        WsMessage::Ping(payload) => Message::Ping(payload.into()),
        WsMessage::Pong(payload) => Message::Pong(payload.into()),
        WsMessage::Close(close) => Message::Close(close.code.map(|code| CloseFrame {
            code,
            reason: truncate_reason(close.reason.as_deref().unwrap_or("")).into(),
        })),
    }
}

/// Cut the reason to the RFC 6455 limit on a character boundary.
fn truncate_reason(reason: &str) -> String {
    if reason.len() <= MAX_CLOSE_REASON_BYTES {
        return reason.to_string();
    }
    let mut end = MAX_CLOSE_REASON_BYTES;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_string()
}
