use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bean::WiringInfo;

#[derive(Clone, Debug, Serialize)]
pub struct BeanEvent {
    pub id: u64,
    /// Unix epoch milliseconds.
    pub at: u64,
    pub kind: String,
    pub bean: Option<String>,
    pub message: String,
    pub duration_ms: Option<f64>,
    /// Structured wiring fields, filled from the definition's injection
    /// decisions on creation events. Skipped in the payload when absent so
    /// older consumers keep seeing the previous shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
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
        self.emit_inner(kind.into(), bean, message.into(), None, None)
    }

    pub fn emit_timed(
        &self,
        kind: impl Into<String>,
        bean: Option<String>,
        message: impl Into<String>,
        duration_ms: f64,
    ) -> BeanEvent {
        self.emit_inner(kind.into(), bean, message.into(), Some(duration_ms), None)
    }

    /// Emits a timed event enriched with the wiring summary of the bean's
    /// injection decisions: `owner` is the owning bean, `candidates` and
    /// `selected` are the de-duplicated unions across all sites.
    pub fn emit_timed_wiring(
        &self,
        kind: impl Into<String>,
        bean: Option<String>,
        message: impl Into<String>,
        duration_ms: f64,
        wiring: &[WiringInfo],
    ) -> BeanEvent {
        let mut owner = None;
        let mut candidates = Vec::new();
        let mut selected = Vec::new();
        for info in wiring {
            if owner.is_none() {
                owner = Some(info.owner.clone());
            }
            for candidate in &info.candidates {
                if !candidates.contains(candidate) {
                    candidates.push(candidate.clone());
                }
            }
            for choice in &info.selected {
                if !selected.contains(choice) {
                    selected.push(choice.clone());
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        selected.sort();
        selected.dedup();
        self.emit_inner(
            kind.into(),
            bean,
            message.into(),
            Some(duration_ms),
            Some((owner, candidates, selected)),
        )
    }

    fn emit_inner(
        &self,
        kind: String,
        bean: Option<String>,
        message: String,
        duration_ms: Option<f64>,
        wiring: Option<(Option<String>, Vec<String>, Vec<String>)>,
    ) -> BeanEvent {
        let (owner, candidates, selected) = wiring.unwrap_or((None, Vec::new(), Vec::new()));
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
            owner,
            candidates,
            selected,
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
/// filters stay useful. Structured wiring fields (owner/candidates/selected)
/// are passed through when present.
#[cfg(feature = "tracing")]
fn bridge_to_tracing(event: &BeanEvent) {
    let name = event.bean.as_deref().unwrap_or("-");
    let owner = event.owner.as_deref().unwrap_or(name);
    let candidates = event.candidates.join(",");
    let selected = event.selected.join(",");
    let has_wiring = event.owner.is_some() || !event.candidates.is_empty();

    // `tracing` levels must be constant expressions, so the level dispatch
    // selects a macro instead of a `Level` value; the arms repeat the
    // wiring/no-wiring field split.
    macro_rules! trace_event {
        ($level:ident) => {
            match (event.duration_ms, has_wiring) {
                (Some(duration), false) => tracing::$level!(
                    kind = event.kind.as_str(),
                    bean = name,
                    duration_ms = duration as u64,
                    "{}",
                    event.message
                ),
                (Some(duration), true) => tracing::$level!(
                    kind = event.kind.as_str(),
                    bean = name,
                    owner,
                    candidates = candidates.as_str(),
                    selected = selected.as_str(),
                    duration_ms = duration as u64,
                    "{}",
                    event.message
                ),
                (None, false) => {
                    tracing::$level!(kind = event.kind.as_str(), bean = name, "{}", event.message)
                }
                (None, true) => tracing::$level!(
                    kind = event.kind.as_str(),
                    bean = name,
                    owner,
                    candidates = candidates.as_str(),
                    selected = selected.as_str(),
                    "{}",
                    event.message
                ),
            }
        };
    }

    if event.kind.ends_with("_failed") {
        trace_event!(error);
    } else if event.kind == "shutdown_timeout" || event.kind == "server_stop_failed" {
        trace_event!(warn);
    } else {
        trace_event!(info);
    }
}

#[cfg(test)]
mod payload_shape_tests {
    use super::*;
    use crate::bean::WiringInfo;
    use serde_json::json;

    /// Events without wiring keep the pre-M8 payload shape: the structured
    /// fields are skipped entirely instead of serializing as null/empty.
    #[test]
    fn wiring_fields_are_skipped_when_absent() {
        let bus = EventBus::new(16);
        let event = bus.emit("created", Some("demo".to_string()), "plain");
        let payload = serde_json::to_value(&event).unwrap();
        assert!(payload.get("owner").is_none(), "{payload}");
        assert!(payload.get("candidates").is_none(), "{payload}");
        assert!(payload.get("selected").is_none(), "{payload}");
    }

    #[test]
    fn wiring_variant_unions_candidates_and_selected() {
        let wiring = [
            WiringInfo {
                owner: "demo".to_string(),
                site: "field `first`".to_string(),
                requested: "trait `T`".to_string(),
                candidates: vec!["b".to_string(), "a".to_string()],
                selected: vec!["a".to_string()],
                reason: "primary candidate".to_string(),
            },
            WiringInfo {
                owner: "demo".to_string(),
                site: "field `second`".to_string(),
                requested: "trait `T`".to_string(),
                candidates: vec!["a".to_string(), "c".to_string()],
                selected: vec!["c".to_string()],
                reason: "only candidate".to_string(),
            },
        ];
        let bus = EventBus::new(16);
        let event = bus.emit_timed_wiring(
            "created",
            Some("demo".to_string()),
            "with wiring",
            1.0,
            &wiring,
        );
        assert_eq!(event.owner.as_deref(), Some("demo"));
        assert_eq!(event.candidates, vec!["a", "b", "c"]);
        assert_eq!(event.selected, vec!["a", "c"]);

        let payload = serde_json::to_value(&event).unwrap();
        assert_eq!(payload["owner"], "demo");
        assert_eq!(payload["candidates"], json!(["a", "b", "c"]));
        assert_eq!(payload["selected"], json!(["a", "c"]));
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
