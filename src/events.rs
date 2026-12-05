//! In-process event bus for `GET /api/v1/events` (server-sent events).
//!
//! Best effort: subscribers that fall behind miss events and are told to refetch. REST
//! resources stay authoritative (PLAN.md §6).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use tokio::sync::broadcast;

/// Buffered events per subscriber before it is considered lagging.
const CAPACITY: usize = 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    /// Monotonic per process; restarts from 1 when the service restarts.
    pub seq: u64,
    /// `operation`, `run` or `progress`.
    pub kind: &'static str,
    pub data: serde_json::Value,
}

#[derive(Debug)]
pub struct EventBus {
    tx: broadcast::Sender<Arc<Event>>,
    seq: AtomicU64,
}

impl Default for EventBus {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(CAPACITY).0,
            seq: AtomicU64::new(0),
        }
    }
}

impl EventBus {
    pub fn publish(&self, kind: &'static str, data: impl Serialize) {
        let Ok(data) = serde_json::to_value(data) else {
            return;
        };
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        // No receivers is fine.
        let _ = self.tx.send(Arc::new(Event { seq, kind, data }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }

    /// Sequence number of the latest published event.
    pub fn last_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }
}
