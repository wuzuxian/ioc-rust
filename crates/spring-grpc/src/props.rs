//! Configuration contract for the gRPC starter.
//!
//! Keys mirror the HTTP starter's shape: `spring.grpc.server.addr`,
//! `spring.grpc.server.enabled`, `spring.grpc.server.drain-timeout-ms`, plus
//! the transport tunables (`timeout-ms`, keepalive, stream limits) and the
//! optional health/reflection switches (kebab-case under the shared
//! `spring.` prefix).

use std::time::Duration;

use spring::config::Config;
use spring::SpringResult;

use crate::server::GrpcOptions;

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
    /// Per-request timeout in milliseconds (`spring.grpc.server.timeout-ms`);
    /// requests exceeding it fail with `DEADLINE_EXCEEDED`.
    pub timeout_ms: Option<u64>,
    /// HTTP/2 keepalive ping interval in milliseconds.
    pub keepalive_interval_ms: Option<u64>,
    /// Keepalive ping acknowledgement timeout in milliseconds.
    pub keepalive_timeout_ms: Option<u64>,
    /// Maximum concurrent HTTP/2 streams per connection.
    pub max_concurrent_streams: Option<u32>,
    /// Enable the health service (`grpc.health.v1.Health`); needs the
    /// `health` feature.
    pub health: bool,
    /// Enable server reflection; needs the `reflection` feature.
    pub reflection: bool,
}

impl Default for GrpcServerProperties {
    fn default() -> Self {
        Self {
            addr: ":50051".to_string(),
            enabled: true,
            drain_timeout_ms: None,
            timeout_ms: None,
            keepalive_interval_ms: None,
            keepalive_timeout_ms: None,
            max_concurrent_streams: None,
            health: false,
            reflection: false,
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

    /// Transport tunables and surfaces as the builder-level options. Drain is
    /// separate (`GrpcServerBuilder::drain_timeout`) because it belongs to the
    /// server lifecycle, not the transport.
    pub fn options(&self) -> GrpcOptions {
        GrpcOptions {
            request_timeout: self.timeout_ms.map(Duration::from_millis),
            keepalive_interval: self.keepalive_interval_ms.map(Duration::from_millis),
            keepalive_timeout: self.keepalive_timeout_ms.map(Duration::from_millis),
            max_concurrent_streams: self.max_concurrent_streams,
            health: self.health,
            reflection: self.reflection,
            reflection_descriptors: None,
        }
    }

    /// Reads `spring.grpc.server.*` from the layered configuration with
    /// defaults applied for absent keys.
    pub fn bind(config: &Config) -> SpringResult<Self> {
        let optional_u64 = |key: &str| config.get_optional::<u64>(key).ok().flatten();
        Ok(Self {
            addr: config.get_or("spring.grpc.server.addr", Self::default().addr)?,
            enabled: config.get_or("spring.grpc.server.enabled", Self::default().enabled)?,
            drain_timeout_ms: optional_u64("spring.grpc.server.drain-timeout-ms"),
            timeout_ms: optional_u64("spring.grpc.server.timeout-ms"),
            keepalive_interval_ms: optional_u64("spring.grpc.server.keepalive-interval-ms"),
            keepalive_timeout_ms: optional_u64("spring.grpc.server.keepalive-timeout-ms"),
            max_concurrent_streams: config
                .get_optional::<u32>("spring.grpc.server.max-concurrent-streams")
                .ok()
                .flatten(),
            health: config.get_or("spring.grpc.server.health", false)?,
            reflection: config.get_or("spring.grpc.server.reflection", false)?,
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
        assert!(!props.health);
        assert!(!props.reflection);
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
        config.set("spring.grpc.server.timeout-ms", serde_json::json!(1000));
        config.set(
            "spring.grpc.server.keepalive-interval-ms",
            serde_json::json!(5000),
        );
        config.set(
            "spring.grpc.server.max-concurrent-streams",
            serde_json::json!(64),
        );
        config.set("spring.grpc.server.health", serde_json::json!(true));
        config.set("spring.grpc.server.reflection", serde_json::json!(true));
        let props = GrpcServerProperties::bind(&config).unwrap();
        assert_eq!(props.addr, ":50062");
        assert!(!props.enabled);
        assert_eq!(props.drain_timeout(), Some(Duration::from_millis(750)));

        let options = props.options();
        assert_eq!(options.request_timeout, Some(Duration::from_millis(1000)));
        assert_eq!(
            options.keepalive_interval,
            Some(Duration::from_millis(5000))
        );
        assert_eq!(options.max_concurrent_streams, Some(64));
        assert!(options.health);
        assert!(options.reflection);
    }
}
