use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct BeanEvent {
    pub id: u64,
    /// Unix epoch milliseconds.
    pub at: u64,
    pub kind: String,
    pub bean: Option<String>,
    pub message: String,
    pub duration_ms: Option<f64>,
    pub thread: String,
}

pub struct EventBus {
    capacity: usize,
    inner: Mutex<EventLog>,
}

#[derive(Default)]
struct EventLog {
    seq: u64,
    events: VecDeque<BeanEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(32),
            inner: Mutex::new(EventLog::default()),
        }
    }

    pub fn emit(
        &self,
        kind: impl Into<String>,
        bean: Option<String>,
        message: impl Into<String>,
    ) -> BeanEvent {
        self.emit_inner(kind.into(), bean, message.into(), None)
    }

    pub fn emit_timed(
        &self,
        kind: impl Into<String>,
        bean: Option<String>,
        message: impl Into<String>,
        duration_ms: f64,
    ) -> BeanEvent {
        self.emit_inner(kind.into(), bean, message.into(), Some(duration_ms))
    }

    fn emit_inner(
        &self,
        kind: String,
        bean: Option<String>,
        message: String,
        duration_ms: Option<f64>,
    ) -> BeanEvent {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.seq += 1;
        let event = BeanEvent {
            id: inner.seq,
            at: now_ms(),
            kind: kind.clone(),
            bean: bean.clone(),
            message: message.clone(),
            duration_ms,
            thread: std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string(),
        };
        inner.events.push_back(event.clone());
        while inner.events.len() > self.capacity {
            inner.events.pop_front();
        }
        drop(inner);
        #[cfg(feature = "tracing")]
        bridge_to_tracing(&event);
        event
    }

    /// Returns events with an id strictly greater than `since`, oldest first.
    pub fn since(&self, since: u64, limit: usize) -> Vec<BeanEvent> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut events: Vec<BeanEvent> = inner
            .events
            .iter()
            .filter(|event| event.id > since)
            .cloned()
            .collect();
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
        events
    }

    /// Returns the most recent `limit` events, oldest first.
    pub fn tail(&self, limit: usize) -> Vec<BeanEvent> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let skip = inner.events.len().saturating_sub(limit);
        inner.events.iter().skip(skip).cloned().collect()
    }

    pub fn last_id(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .seq
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Mirrors an event into `tracing` when the `tracing` feature is enabled.
/// Failure-ish kinds log at warn/error, everything else at info; the fields
/// keep the bean name and duration so `RUST_LOG=spring_core=debug` style
/// filters stay useful.
#[cfg(feature = "tracing")]
fn bridge_to_tracing(event: &BeanEvent) {
    let failed = event.kind.ends_with("_failed");
    let degraded = event.kind == "shutdown_timeout" || event.kind == "server_stop_failed";
    let name = event.bean.as_deref().unwrap_or("-");
    match event.duration_ms {
        Some(duration) => {
            let duration = duration as u64;
            if failed {
                tracing::error!(
                    kind = event.kind.as_str(),
                    bean = name,
                    duration_ms = duration,
                    "{}",
                    event.message
                );
            } else if degraded {
                tracing::warn!(
                    kind = event.kind.as_str(),
                    bean = name,
                    duration_ms = duration,
                    "{}",
                    event.message
                );
            } else {
                tracing::info!(
                    kind = event.kind.as_str(),
                    bean = name,
                    duration_ms = duration,
                    "{}",
                    event.message
                );
            }
        }
        None => {
            if failed {
                tracing::error!(kind = event.kind.as_str(), bean = name, "{}", event.message);
            } else if degraded {
                tracing::warn!(kind = event.kind.as_str(), bean = name, "{}", event.message);
            } else {
                tracing::info!(kind = event.kind.as_str(), bean = name, "{}", event.message);
            }
        }
    }
}

#[cfg(all(test, feature = "tracing"))]
mod tracing_tests {
    use super::*;

    /// The bridge must never break the in-memory event log: with or without
    /// a subscriber installed, events land in the ring buffer unchanged.
    #[test]
    fn events_still_recorded_alongside_tracing() {
        let bus = EventBus::new(64);
        let event = bus.emit("bean_created", Some("demo".to_string()), "created");
        assert_eq!(event.kind, "bean_created");
        let failed = bus.emit("runner_failed", Some("demo".to_string()), "boom");
        assert_eq!(failed.kind, "runner_failed");
        let timed = bus.emit_timed("bean_created", None, "slow", 12.5);
        assert_eq!(timed.duration_ms, Some(12.5));
        let tail = bus.tail(10);
        assert_eq!(tail.len(), 3);
    }
}
