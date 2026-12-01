//! Collaborative Multi-Agent Timeline Lock Manager & Live 10-Cursor Broadcaster.
//!
//! Enables up to 10 Clip-Swarm agents to edit disjoint slices `[start_ms..end_ms]` of the
//! exact same video concurrently without overwriting each other's cuts, motion tracks, or
//! captions — while broadcasting real-time colored `AgentCursorEvent` telemetry over SSE
//! (`GET /api/events`) so the Web Studio renders up to 10 cursors moving side-by-side.

use crate::events;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Distinct high-contrast neon palette for up to 10 concurrent swarm agents.
pub const AGENT_CURSOR_COLORS: [&str; 10] = [
    "#38bdf8", // cyan
    "#f43f5e", // rose
    "#a855f7", // violet
    "#22c55e", // emerald
    "#f59e0b", // amber
    "#ec4899", // pink
    "#14b8a6", // teal
    "#6366f1", // indigo
    "#eab308", // yellow
    "#fb7185", // coral
];

pub fn agent_color(index: usize) -> &'static str {
    AGENT_CURSOR_COLORS[index % AGENT_CURSOR_COLORS.len()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineLease {
    pub lease_id: String,
    pub clip_id: String,
    pub agent_id: String,
    pub role: String,
    pub slice_index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub color: String,
    pub ttl_ms: u64,
    #[serde(skip)]
    pub expires_at: Option<Instant>,
}

impl TimelineLease {
    pub fn overlaps(&self, start_ms: u64, end_ms: u64) -> bool {
        self.start_ms < end_ms && start_ms < self.end_ms
    }

    pub fn is_expired(&self) -> bool {
        self.expires_at.map(|t| Instant::now() >= t).unwrap_or(false)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCursorEvent {
    pub clip_id: String,
    pub agent_id: String,
    pub role: String,
    pub slice_index: usize,
    pub color: String,
    pub position_ms: u64,
    pub slice_start_ms: u64,
    pub slice_end_ms: u64,
    pub action: String,
    pub progress_pct: u8,
    pub status: String, // "working" | "reassigned" | "done" | "error"
    pub updated_at: f64,
}

#[derive(Default)]
pub struct TimelineLockManager {
    leases: Mutex<HashMap<String, Vec<TimelineLease>>>,
    cursors: Mutex<HashMap<String, HashMap<String, AgentCursorEvent>>>,
}

static GLOBAL_LOCK_MGR: LazyLock<TimelineLockManager> = LazyLock::new(TimelineLockManager::default);

pub fn global() -> &'static TimelineLockManager {
    &GLOBAL_LOCK_MGR
}

impl TimelineLockManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquire an exclusive region lease `[start_ms..end_ms]` for an agent on a clip.
    /// Rejects overlapping ranges currently held by a different active agent.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_lease(
        &self,
        clip_id: &str,
        agent_id: &str,
        role: &str,
        slice_index: usize,
        start_ms: u64,
        end_ms: u64,
        ttl_ms: u64,
    ) -> Result<TimelineLease, String> {
        if end_ms <= start_ms {
            return Err(format!("Invalid lease range [{start_ms}..{end_ms}]"));
        }
        let mut map = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(clip_id.to_string()).or_default();
        // Reap expired leases first
        entry.retain(|l| !l.is_expired());
        // Check overlap against other agents
        for existing in entry.iter() {
            if existing.agent_id != agent_id && existing.overlaps(start_ms, end_ms) {
                return Err(format!(
                    "Region [{start_ms}..{end_ms}] overlaps active lease held by {} [{:.0}..{:.0}]",
                    existing.agent_id, existing.start_ms, existing.end_ms
                ));
            }
        }
        // Replace any previous lease for the same agent on this clip
        entry.retain(|l| l.agent_id != agent_id);
        let lease = TimelineLease {
            lease_id: format!("lease_{}_{}", slice_index, &uuid::Uuid::new_v4().simple().to_string()[..8]),
            clip_id: clip_id.to_string(),
            agent_id: agent_id.to_string(),
            role: role.to_string(),
            slice_index,
            start_ms,
            end_ms,
            color: agent_color(slice_index).to_string(),
            ttl_ms: ttl_ms.max(1_000),
            expires_at: Some(Instant::now() + Duration::from_millis(ttl_ms.max(1_000))),
        };
        entry.push(lease.clone());
        Ok(lease)
    }

    /// Release an agent's lease on a clip.
    pub fn release_lease(&self, clip_id: &str, agent_id: &str) {
        let mut map = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(list) = map.get_mut(clip_id) {
            list.retain(|l| l.agent_id != agent_id && !l.is_expired());
            if list.is_empty() {
                map.remove(clip_id);
            }
        }
    }

    /// List active non-expired leases for a clip.
    pub fn active_leases(&self, clip_id: &str) -> Vec<TimelineLease> {
        let mut map = self.leases.lock().unwrap_or_else(|p| p.into_inner());
        let Some(list) = map.get_mut(clip_id) else {
            return Vec::new();
        };
        list.retain(|l| !l.is_expired());
        list.clone()
    }

    /// Broadcast and record a live `AgentCursorEvent` for Web Studio 10-cursor timeline rendering.
    pub fn broadcast_cursor(&self, ev: AgentCursorEvent) {
        {
            let mut map = self.cursors.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(ev.clip_id.clone())
                .or_default()
                .insert(ev.agent_id.clone(), ev.clone());
        }
        events::publish("agent_cursor", serde_json::to_value(&ev).unwrap_or_else(|_| json!({})));
    }

    /// Return all active/recent cursors for a clip (or across all clips if `clip_id` is None).
    pub fn snapshot_cursors(&self, clip_id: Option<&str>) -> Value {
        let map = self.cursors.lock().unwrap_or_else(|p| p.into_inner());
        let mut list: Vec<AgentCursorEvent> = match clip_id {
            Some(cid) => map.get(cid).map(|m| m.values().cloned().collect()).unwrap_or_default(),
            None => map.values().flat_map(|m| m.values().cloned()).collect(),
        };
        list.sort_by_key(|c| (c.clip_id.clone(), c.slice_index));
        let leases: Vec<TimelineLease> = match clip_id {
            Some(cid) => self.active_leases(cid),
            None => {
                let mut lmap = self.leases.lock().unwrap_or_else(|p| p.into_inner());
                let mut all = Vec::new();
                for v in lmap.values_mut() {
                    v.retain(|l| !l.is_expired());
                    all.extend(v.iter().cloned());
                }
                all
            }
        };
        json!({
            "cursors": list,
            "active_leases": leases,
            "palette": AGENT_CURSOR_COLORS
        })
    }

    /// Clear completed cursor entries for a clip before starting a fresh swarm run.
    pub fn reset_clip_cursors(&self, clip_id: &str) {
        let mut map = self.cursors.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(clip_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_region_leases_block_overlap_and_allow_disjoint_slices() {
        let mgr = TimelineLockManager::new();
        let l1 = mgr.acquire_lease("C1", "agent-0", "slice_editor", 0, 0, 10_000, 30_000).unwrap();
        let l2 = mgr.acquire_lease("C1", "agent-1", "slice_editor", 1, 10_000, 20_000, 30_000).unwrap();
        assert_eq!(l1.slice_index, 0);
        assert_eq!(l2.slice_index, 1);

        // Overlapping range by another agent must fail
        let err = mgr.acquire_lease("C1", "agent-2", "slice_editor", 2, 9_500, 15_000, 30_000);
        assert!(err.is_err());

        // Releasing agent-1 frees [10_000..20_000] for reassignment
        mgr.release_lease("C1", "agent-1");
        let reassigned = mgr.acquire_lease("C1", "agent-peer", "slice_editor", 1, 10_000, 20_000, 30_000);
        assert!(reassigned.is_ok());
    }
}
