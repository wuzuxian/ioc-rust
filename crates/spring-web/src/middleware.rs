//! The middleware contract shared by every transport adapter.

use std::sync::Arc;

use spring::SpringResult;

use crate::handler::Handler;
use crate::http::{Request, Response};

/// Wraps handler invocation: short-circuit, mutate the request, or post-
/// process the response.
///
/// `next` is the rest of the chain (remaining middlewares followed by the
/// handler). Implementations call it to continue; returning without calling
/// short-circuits the request.
pub trait Middleware: Send + Sync {
    fn process(
        &self,
        request: Request,
        next: &dyn Fn(Request) -> SpringResult<Response>,
    ) -> SpringResult<Response>;
}

/// Builds the closure a middleware receives as `next`, layering
/// middlewares in declaration order so the first one runs outermost.
pub fn chain(
    middlewares: &[Arc<dyn Middleware>],
    handler: Arc<dyn Handler>,
) -> Box<dyn Fn(Request) -> SpringResult<Response> + Send + Sync> {
    let mut next = Box::new(move |request: Request| handler.handle(request))
        as Box<dyn Fn(Request) -> SpringResult<Response> + Send + Sync>;
    for middleware in middlewares.iter().rev() {
        let middleware = middleware.clone();
        let inner = next;
        next = Box::new(move |request: Request| middleware.process(request, &inner));
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::handler_fn;
    use crate::http::HttpMethod;

    struct Tag(&'static str);

    impl Middleware for Tag {
        fn process(
            &self,
            request: Request,
            next: &dyn Fn(Request) -> SpringResult<Response>,
        ) -> SpringResult<Response> {
            let mut response = next(request)?;
            response.set_header("x-tag", self.0);
            Ok(response)
        }
    }

    #[test]
    fn chain_wraps_first_middleware_outermost() {
        let handler = handler_fn(|request: Request| Ok(Response::text(200, request.path.clone())));
        let chain = chain(&[Arc::new(Tag("outer")), Arc::new(Tag("inner"))], handler);
        let response = chain(Request::new(HttpMethod::Get, "/m")).unwrap();
        // On the way out the inner middleware writes first, then the outer
        // one appends its value, so arrival order proves the layering.
        assert_eq!(response.headers().get_all("x-tag"), vec!["inner", "outer"]);
    }

    #[test]
    fn middleware_can_short_circuit() {
        struct Reject;
        impl Middleware for Reject {
            fn process(
                &self,
                _request: Request,
                _next: &dyn Fn(Request) -> SpringResult<Response>,
            ) -> SpringResult<Response> {
                Ok(Response::error(403, "rejected"))
            }
        }
        let handler = handler_fn(|_request: Request| Ok(Response::text(200, "never reached")));
        let chain = chain(&[Arc::new(Reject)], handler);
        let response = chain(Request::new(HttpMethod::Get, "/m")).unwrap();
        assert_eq!(response.status, 403);
        assert!(response.body_string().contains("rejected"));
    }
}
