//! The middleware contract shared by every transport adapter.

use std::sync::Arc;

use async_trait::async_trait;
use spring::async_rt::BoxFuture;
use spring::SpringResult;

use crate::handler::{AsyncHandler, Handler};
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

/// The synchronous `next` a [`Middleware`] receives: the rest of the chain.
pub type SyncNext = Box<dyn Fn(Request) -> SpringResult<Response> + Send + Sync>;

/// The rest of an async chain: remaining [`AsyncMiddleware`]s followed by the
/// [`AsyncHandler`]. Await it to continue; drop it to short-circuit.
pub type AsyncNext =
    Arc<dyn Fn(Request) -> BoxFuture<'static, SpringResult<Response>> + Send + Sync>;

/// The async counterpart of [`Middleware`]: the middleware may `.await` (for
/// upstream calls, throttling, …) and runs on the adapter's event loop. Async
/// middleware chains in front of an async handler execute without any
/// `spawn_blocking` bridge; routes mixing sync and async layers keep working
/// through the blocking entry point.
#[async_trait]
pub trait AsyncMiddleware: Send + Sync {
    async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response>;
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

/// Builds the [`AsyncNext`] for an all-async chain: async middlewares in
/// declaration order (first outermost) around the async handler.
pub fn chain_async(
    middlewares: &[Arc<dyn AsyncMiddleware>],
    handler: Arc<dyn AsyncHandler>,
) -> AsyncNext {
    let mut next: AsyncNext = Arc::new(move |request: Request| {
        let handler = handler.clone();
        Box::pin(async move { handler.handle(request).await })
    });
    for middleware in middlewares.iter().rev() {
        let middleware = middleware.clone();
        let inner = next;
        next = Arc::new(move |request: Request| {
            let middleware = middleware.clone();
            let inner = inner.clone();
            Box::pin(async move { middleware.process(request, inner).await })
        });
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

    async fn tag_async(
        request: Request,
        next: AsyncNext,
        tag: &'static str,
    ) -> SpringResult<Response> {
        let mut response = next(request).await?;
        response.set_header("x-tag", tag);
        Ok(response)
    }

    #[tokio::test]
    async fn async_chain_wraps_first_middleware_outermost() {
        use crate::handler::async_handler_fn;
        use spring::async_rt::BoxFuture;

        struct Tag(&'static str);

        #[async_trait]
        impl AsyncMiddleware for Tag {
            async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response> {
                tag_async(request, next, self.0).await
            }
        }

        async fn echo(request: Request) -> SpringResult<Response> {
            Ok(Response::text(200, format!("async {}", request.path)))
        }

        let handler = async_handler_fn(
            move |request: Request| -> BoxFuture<'static, SpringResult<Response>> {
                Box::pin(echo(request))
            },
        );
        let next = chain_async(&[Arc::new(Tag("outer")), Arc::new(Tag("inner"))], handler);
        let response = next(Request::new(HttpMethod::Get, "/m")).await.unwrap();
        assert_eq!(response.body_string(), "async /m");
        assert_eq!(response.headers().get_all("x-tag"), vec!["inner", "outer"]);
    }

    #[tokio::test]
    async fn async_middleware_can_short_circuit() {
        use crate::handler::async_handler_fn;
        use spring::async_rt::BoxFuture;

        struct Reject;

        #[async_trait]
        impl AsyncMiddleware for Reject {
            async fn process(&self, _request: Request, _next: AsyncNext) -> SpringResult<Response> {
                Ok(Response::error(403, "rejected"))
            }
        }

        async fn unreachable_handler(_request: Request) -> SpringResult<Response> {
            Ok(Response::text(200, "never reached"))
        }

        let handler = async_handler_fn(
            move |request: Request| -> BoxFuture<'static, SpringResult<Response>> {
                Box::pin(unreachable_handler(request))
            },
        );
        let next = chain_async(&[Arc::new(Reject)], handler);
        let response = next(Request::new(HttpMethod::Get, "/m")).await.unwrap();
        assert_eq!(response.status, 403);
        assert!(response.body_string().contains("rejected"));
    }
}
