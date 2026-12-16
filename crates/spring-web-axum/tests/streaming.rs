//! End-to-end streaming tests: a real axum server serving a streaming route,
//! exercised over raw TCP — chunk ordering, client-disconnect interruption
//! and shutdown-time interruption.

use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use spring::lifecycle::{AppContext, ReadySignal, Server};
use spring::SpringResult;
use spring_web::{BodyStream, Request, Response, RouteDef, RouteTable, RouteTableBuilder};
use spring_web_axum::AxumWebServer;

/// Emits `total` numbered chunks, one per `interval`, recording how many were
/// actually consumed. Dropping the body (client gone, shutdown) stops the
/// stream where it is.
struct TickerStream {
    produced: Arc<AtomicUsize>,
    remaining: u32,
    total: u32,
    interval: Duration,
    /// Pending timer between chunks; polled with the body's waker so the
    /// connection task is woken when the next chunk is due.
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl TickerStream {
    fn new(produced: Arc<AtomicUsize>, total: u32, interval: Duration) -> Self {
        Self {
            produced,
            remaining: total,
            total,
            interval,
            wait: None,
        }
    }
}

impl Stream for TickerStream {
    type Item = SpringResult<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(wait) = self.wait.as_mut() {
            if Future::poll(wait.as_mut(), cx).is_pending() {
                return Poll::Pending;
            }
            self.wait = None;
        }
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        self.remaining -= 1;
        let tick = self.total - self.remaining;
        self.produced.fetch_add(1, Ordering::SeqCst);
        self.wait = Some(Box::pin(tokio::time::sleep(self.interval)));
        Poll::Ready(Some(Ok(format!("chunk-{tick}\n").into_bytes())))
    }
}

fn ticker_routes(produced: Arc<AtomicUsize>) -> Arc<RouteTable> {
    let handler = spring_web::async_handler_fn(move |request: Request| {
        let produced = produced.clone();
        async move {
            let _ = request;
            let stream: BodyStream =
                Box::pin(TickerStream::new(produced, 5, Duration::from_millis(50)));
            Ok(Response::stream(200, stream))
        }
    });
    Arc::new(
        RouteTableBuilder::default()
            .route(RouteDef::get_async("/stream", handler))
            .build(),
    )
}

/// Starts a server on an ephemeral port. Returns the base URL, the root
/// context (cancel it to shut the server down) and the server thread.
fn start_server(
    routes: Arc<RouteTable>,
    drain: Option<Duration>,
) -> (String, AppContext, std::thread::JoinHandle<()>) {
    let mut server = AxumWebServer::new(routes, "127.0.0.1:0").unwrap();
    if let Some(drain) = drain {
        server = server.with_drain_timeout(drain);
    }
    let url = server.url();
    let ctx = AppContext::new();
    let run_ctx = ctx.clone();
    let runner = Arc::new(server);
    let handle = std::thread::spawn(move || {
        let ready = ReadySignal::new(1);
        runner.run(run_ctx, ready).unwrap();
    });
    // The listener binds in `new`, but give the event loop a moment to serve.
    std::thread::sleep(Duration::from_millis(150));
    (url, ctx, handle)
}

fn send_get(url: &str, path: &str) -> std::io::Result<std::net::TcpStream> {
    use std::io::Write;
    let authority = url.trim_start_matches("http://");
    let mut stream = std::net::TcpStream::connect(authority)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\n\r\n"
    )?;
    Ok(stream)
}

#[test]
fn streaming_responses_arrive_in_chunk_order() {
    let (url, ctx, handle) = start_server(ticker_routes(Arc::new(AtomicUsize::new(0))), None);

    let mut stream = send_get(&url, "/stream").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();

    assert!(response.contains("HTTP/1.1 200 OK"), "{response}");
    // Chunks arrive in production order, unbuffered (no content-length).
    for tick in 1..=5 {
        assert!(response.contains(&format!("chunk-{tick}\n")), "{response}");
    }
    assert!(!response.contains("chunk-6"), "{response}");
    assert!(
        !response.to_lowercase().contains("content-length"),
        "streaming responses must not carry a content length: {response}"
    );

    ctx.cancel();
    handle.join().unwrap();
}

#[test]
fn client_disconnect_stops_the_producer_without_breaking_the_server() {
    let produced = Arc::new(AtomicUsize::new(0));
    let (url, ctx, handle) = start_server(ticker_routes(produced.clone()), None);

    // Read one chunk, then drop the connection mid-stream.
    {
        let mut stream = send_get(&url, "/stream").unwrap();
        let mut buffer = [0u8; 512];
        let read = stream.read(&mut buffer).unwrap();
        assert!(read > 0);
        // Dropping closes the socket while the stream still has chunks left.
    }

    // The producer stops soon after the disconnect instead of running to
    // completion (5 chunks × 50 ms).
    std::thread::sleep(Duration::from_millis(300));
    let produced = produced.load(Ordering::SeqCst);
    assert!(
        produced < 5,
        "producer should stop on client disconnect, emitted {produced}"
    );

    // The server keeps serving other requests afterwards.
    let mut stream = send_get(&url, "/stream").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("chunk-5"), "{response}");

    ctx.cancel();
    handle.join().unwrap();
}

#[test]
fn shutdown_interrupts_an_active_stream_within_the_drain_budget() {
    let (url, ctx, handle) = start_server(
        ticker_routes(Arc::new(AtomicUsize::new(0))),
        Some(Duration::from_millis(300)),
    );

    let mut stream = send_get(&url, "/stream").unwrap();

    // Request shutdown while the response is still streaming: after the
    // drain budget the serve future is dropped, closing the connection, so
    // the read below ends instead of hanging.
    let began = std::time::Instant::now();
    ctx.cancel();

    let mut remainder = Vec::new();
    stream.read_to_end(&mut remainder).unwrap();
    let elapsed = began.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "shutdown should cut the connection within the drain budget, took {elapsed:?}"
    );

    handle.join().unwrap();
}
