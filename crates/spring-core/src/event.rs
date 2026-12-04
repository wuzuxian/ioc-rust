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
            kind,
            bean,
            message,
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
