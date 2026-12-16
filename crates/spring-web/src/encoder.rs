//! Error → HTTP mapping contract.
//!
//! Handler (and middleware) failures funnel through [`SpringError`]. By
//! default every failure becomes a 500 JSON body. Registering a single
//! [`ErrorEncoder`] bean lets an application map error kinds onto statuses
//! and payloads — the compile-time counterpart of Spring's
//! `@ExceptionHandler`: the wiring is generated, adapters resolve the encoder
//! from the container at start-up, and at most one candidate may exist.

use spring::SpringError;

use crate::http::Response;

/// Maps a [`SpringError`] onto an HTTP [`Response`]. Implement it on a bean
/// and inject `Option<Arc<dyn ErrorEncoder>>` into the HTTP server starter.
pub trait ErrorEncoder: Send + Sync {
    fn encode(&self, error: &SpringError) -> Response;
}

/// The encoding every adapter falls back to when no [`ErrorEncoder`] bean is
/// registered: a 500 JSON body shaped as `{"error": message}`.
pub fn default_error_response(error: &SpringError) -> Response {
    Response::from_error(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NotFoundAs404;

    impl ErrorEncoder for NotFoundAs404 {
        fn encode(&self, error: &SpringError) -> Response {
            match error {
                SpringError::MissingBean { .. } => Response::error(404, error.to_string()),
                _ => default_error_response(error),
            }
        }
    }

    #[test]
    fn encoder_can_specialise_statuses() {
        let error = SpringError::MissingBean { name: "x".into() };
        let response = NotFoundAs404.encode(&error);
        assert_eq!(response.status, 404);

        let other = SpringError::Other {
            message: "boom".into(),
        };
        let response = NotFoundAs404.encode(&other);
        assert_eq!(response.status, 500);
    }

    #[test]
    fn default_encoding_stays_500_json() {
        let response = default_error_response(&SpringError::Other {
            message: "boom".into(),
        });
        assert_eq!(response.status, 500);
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert!(response.body_string().contains("boom"));
    }
}
