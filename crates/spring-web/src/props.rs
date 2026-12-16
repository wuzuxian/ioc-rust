//! Configuration contract for HTTP server starters.
//!
//! Keys follow the spring-go reference: `spring.http.server.addr` and
//! `spring.http.server.enabled` (kebab-case under the shared `spring.`
//! prefix).

use std::time::Duration;

use serde::Deserialize;
use spring::config::Config;
use spring::SpringResult;

/// Server options every adapter understands, independent of the engine
/// behind it.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct HttpServerProperties {
    /// Listen address, e.g. `:9090` or `127.0.0.1:8080`.
    pub addr: String,
    /// Whether the server should start at all.
    pub enabled: bool,
    /// Graceful-drain budget in milliseconds: after the stop signal,
    /// in-flight requests have this long before the server is force-closed.
    /// `None` drains without a limit (the application-level
    /// `drain_timeout` still applies).
    pub drain_timeout_ms: Option<u64>,
}

impl Default for HttpServerProperties {
    fn default() -> Self {
        Self {
            addr: ":9090".to_string(),
            enabled: true,
            drain_timeout_ms: None,
        }
    }
}

impl HttpServerProperties {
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

    /// Reads `spring.http.server.*` from the layered configuration with
    /// defaults applied for absent keys.
    pub fn bind(config: &Config) -> SpringResult<Self> {
        Ok(Self {
            addr: config.get_or("spring.http.server.addr", Self::default().addr)?,
            enabled: config.get_or("spring.http.server.enabled", Self::default().enabled)?,
            drain_timeout_ms: config
                .get_optional::<u64>("spring.http.server.drain-timeout-ms")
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
        let props = HttpServerProperties::bind(&config).unwrap();
        assert_eq!(props.addr, ":9090");
        assert!(props.enabled);
    }

    #[test]
    fn config_values_override_defaults() {
        let mut config = Config::empty();
        config.set("spring.http.server.addr", serde_json::json!(":8123"));
        config.set("spring.http.server.enabled", serde_json::json!(false));
        let props = HttpServerProperties::bind(&config).unwrap();
        assert_eq!(props.addr, ":8123");
        assert!(!props.enabled);
    }
}
