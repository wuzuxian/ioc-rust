//! The synchronous handler contract every adapter calls into, plus the async
//! counterpart for handlers that `.await`.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;

use spring::SpringResult;

use crate::http::{Request, Response};

/// A unit that turns a [`Request`] into a [`Response`].
///
/// Handlers are synchronous: the container is threaded, AOP static proxies
/// only wrap sync methods, and adapters are expected to move handler calls
/// off their event loop when needed. Handlers that need to `.await` should
/// implement [`AsyncHandler`] instead — the codegen picks that shape up and
/// adapters execute it natively on their event loop.
pub trait Handler: Send + Sync {
    fn handle(&self, request: Request) -> SpringResult<Response>;
}

/// Wraps a plain function so it can be stored in a [`crate::RouteDef`].
pub struct FnHandler<F>
where
    F: Fn(Request) -> SpringResult<Response> + Send + Sync,
{
    function: F,
}

impl<F> Handler for FnHandler<F>
where
    F: Fn(Request) -> SpringResult<Response> + Send + Sync,
{
    fn handle(&self, request: Request) -> SpringResult<Response> {
        (self.function)(request)
    }
}

/// Adapts a function into a type-erased [`Handler`].
pub fn handler_fn<F>(function: F) -> Arc<dyn Handler>
where
    F: Fn(Request) -> SpringResult<Response> + Send + Sync + 'static,
{
    Arc::new(FnHandler { function })
}

/// The async counterpart of [`Handler`]: the handler may `.await` and runs on
/// the adapter's event loop. Generated code stores these in
/// [`crate::RouteDef`]s through [`crate::RouteHandler::Async`].
#[async_trait]
pub trait AsyncHandler: Send + Sync {
    async fn handle(&self, request: Request) -> SpringResult<Response>;
}

/// Wraps an async function so it can be stored in a [`crate::RouteDef`].
pub struct FnAsyncHandler<F> {
    function: F,
}

#[async_trait]
impl<F, Fut> AsyncHandler for FnAsyncHandler<F>
where
    F: Fn(Request) -> Fut + Send + Sync,
    Fut: Future<Output = SpringResult<Response>> + Send,
{
    async fn handle(&self, request: Request) -> SpringResult<Response> {
        (self.function)(request).await
    }
}

/// Adapts an async function into a type-erased [`AsyncHandler`]. Generated
/// route registrations pass `move |request| controller.method(request)` for
/// `async fn` controller methods.
pub fn async_handler_fn<F, Fut>(function: F) -> Arc<dyn AsyncHandler>
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = SpringResult<Response>> + Send + 'static,
{
    Arc::new(FnAsyncHandler { function })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spring::SpringError;

    #[test]
    fn fn_handler_invokes_closure() {
        let handler = handler_fn(|request: Request| Ok(Response::text(200, request.path.clone())));
        let response = handler
            .handle(Request::new(crate::HttpMethod::Get, "/ping"))
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body_string(), "/ping");
    }

    #[test]
    fn handler_errors_propagate() {
        let handler = handler_fn(|_request: Request| -> SpringResult<Response> {
            Err(SpringError::Other {
                message: "boom".into(),
            })
        });
        assert!(handler
            .handle(Request::new(crate::HttpMethod::Get, "/"))
            .is_err());
    }

    #[test]
    fn async_handler_fn_invokes_closure() {
        async fn echo(request: Request) -> SpringResult<Response> {
            Ok(Response::text(200, format!("async {}", request.path)))
        }
        let handler = async_handler_fn(move |request: Request| echo(request));
        let response = spring::async_rt::block_on(
            handler.handle(Request::new(crate::HttpMethod::Get, "/ping")),
        );
        assert_eq!(response.unwrap().body_string(), "async /ping");
    }
}
