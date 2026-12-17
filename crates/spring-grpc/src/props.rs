//! Configuration contract for the gRPC starter.
//!
//! Keys mirror the HTTP starter's shape: `spring.grpc.server.addr`,
//! `spring.grpc.server.enabled` and `spring.grpc.server.drain-timeout-ms`
//! (kebab-case under the shared `spring.` prefix).

use std::time::Duration;

use spring::config::Config;
use spring::SpringResult;

/// Server options the gRPC starter understands.
#[derive(Debug, Clone)]
pub struct GrpcServerProperties {
    /// Listen address, e.g. `:50051` or `127.0.0.1:50051`.
    pub addr: String,
    /// Whether the server should start at all.
    pub enabled: bool,
    /// Graceful-drain budget in milliseconds: after the stop signal,
    /// in-flight streams and unary handlers have this long before the server
    /// is force-closed. `None` drains without a limit (the application-level
    /// `drain_timeout` still applies).
    pub drain_timeout_ms: Option<u64>,
}

impl Default for GrpcServerProperties {
    fn default() -> Self {
        Self {
            addr: ":50051".to_string(),
            enabled: true,
            drain_timeout_ms: None,
        }
    }
}

impl GrpcServerProperties {
    pub fn new(addr: impl Into<String>) -> Self {
        Self {
            addr: addr.into(),
            ..Self::default()
        }
    }

    /// The drain budget as a [`Duration`], if configured.
    pub fn drain_timeout(&self) -> Option<Duration> {
        self.drain_timeout_ms.map(Duration::from_millis)
    }

    /// Reads `spring.grpc.server.*` from the layered configuration with
    /// defaults applied for absent keys.
    pub fn bind(config: &Config) -> SpringResult<Self> {
        Ok(Self {
            addr: config.get_or("spring.grpc.server.addr", Self::default().addr)?,
            enabled: config.get_or("spring.grpc.server.enabled", Self::default().enabled)?,
            drain_timeout_ms: config
                .get_optional::<u64>("spring.grpc.server.drain-timeout-ms")
                .ok()
                .flatten(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_without_config() {
        let config = Config::empty();
        let props = GrpcServerProperties::bind(&config).unwrap();
        assert_eq!(props.addr, ":50051");
        assert!(props.enabled);
        assert_eq!(props.drain_timeout(), None);
    }

    #[test]
    fn config_values_override_defaults() {
        let mut config = Config::empty();
        config.set("spring.grpc.server.addr", serde_json::json!(":50062"));
        config.set("spring.grpc.server.enabled", serde_json::json!(false));
        config.set(
            "spring.grpc.server.drain-timeout-ms",
            serde_json::json!(750),
        );
        let props = GrpcServerProperties::bind(&config).unwrap();
        assert_eq!(props.addr, ":50062");
        assert!(!props.enabled);
        assert_eq!(props.drain_timeout(), Some(Duration::from_millis(750)));
    }
}
