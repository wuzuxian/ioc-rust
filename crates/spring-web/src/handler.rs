//! The synchronous handler contract every adapter calls into.

use std::sync::Arc;

use spring::SpringResult;

use crate::http::{Request, Response};

/// A unit that turns a [`Request`] into a [`Response`].
///
/// Handlers are synchronous: the container is threaded, AOP static proxies
/// only wrap sync methods, and adapters are expected to move calls off their
/// event loop when needed.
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
}
