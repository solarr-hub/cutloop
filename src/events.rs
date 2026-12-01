//! In-process live event bus feeding `GET /api/events` (Server-Sent Events).
//!
//! Every job progress tick, VL Eyes step, auto-updater transition and telemetry sample is
//! published here; in `QUEUE_BACKEND=redis` mode, remote worker events are re-published too.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StudioEvent {
    pub id: u64,
    /// `job` | `vl` | `update` | `system` | `clip` | `vod` | `log`
    pub kind: String,
    pub ts: f64,
    pub data: Value,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static BUS: LazyLock<broadcast::Sender<StudioEvent>> = LazyLock::new(|| broadcast::channel(1024).0);

pub fn subscribe() -> broadcast::Receiver<StudioEvent> {
    BUS.subscribe()
}

pub fn subscriber_count() -> usize {
    BUS.receiver_count()
}

/// Publish an event to every connected Studio tab. Never blocks; drops silently with no listeners.
pub fn publish(kind: &str, data: Value) -> StudioEvent {
    let ev = StudioEvent {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        kind: kind.to_string(),
        ts: crate::db::now_f64(),
        data,
    };
    let _ = BUS.send(ev.clone());
    ev
}

/// Re-publish an event that originated on another node (keeps the remote payload, assigns a local id).
pub fn republish(remote: StudioEvent) {
    let mut ev = remote;
    ev.id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let _ = BUS.send(ev);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn publish_reaches_subscribers_in_order() {
        let mut rx = subscribe();
        let a = publish("job", json!({"n": 1}));
        let b = publish("vl", json!({"n": 2}));
        assert!(b.id > a.id);
        // Other tests may publish concurrently on the shared bus; find ours by id.
        let mut seen = Vec::new();
        while seen.len() < 2 {
            let ev = rx.recv().await.unwrap();
            if ev.id == a.id || ev.id == b.id {
                seen.push(ev);
            }
        }
        assert_eq!(seen[0].kind, "job");
        assert_eq!(seen[1].data["n"], 2);
    }
}
