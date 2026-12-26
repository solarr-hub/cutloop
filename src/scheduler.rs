//! Autonomous Heartbeat / Cron Scheduler (OpenClaw-inspired) + Auto-Posting Dispatcher.
//!
//! Runs quietly in the background:
//! * Executes enabled per-channel schedules (`niche_scout`, `vault_consolidate`, `backup`)
//! * Wakes the posting queue (`posting.rs`)

use crate::{agents, db, events, server, vault};
use std::time::Duration;

pub fn spawn_scheduler() {
    tokio::spawn(async {
        let mut shutdown = crate::jobs::shutdown_signal();
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(12)) => {}
        }
        loop {
            tick_schedules().await;
            crate::posting::kick();
            crate::views::tick();
            crate::stats::tick();
            let _ = tokio::task::spawn_blocking(crate::domain::tick).await;
            crate::watchlist::tick();
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

pub async fn tick_schedules() {
    let now = db::now_f64();
    for mut item in db::list_schedules() {
        if !item.enabled || item.next_run_at > now {
            continue;
        }
        tracing::info!(id = %item.id, kind = %item.kind, channel = %item.channel_slug, "running scheduled heartbeat task");
        match item.kind.as_str() {
            "vault_consolidate" if !item.channel_slug.is_empty() => {
                let _ = vault::consolidate_channel_rules(&item.channel_slug);
            }
            "niche_scout" => {
                let seed = item.config["interests"].as_str().unwrap_or("trending shorts");
                let _ = agents::run_niche_finder(seed, "youtube_shorts", 3).await;
            }
            "backup" => {
                let _ = tokio::task::spawn_blocking(server::run_backup_now).await;
            }
            _ => {}
        }
        item.last_run_at = now;
        item.next_run_at = now + (item.interval_min.max(5) as f64) * 60.0;
        let _ = db::upsert_schedule(&item);
        events::publish("schedule", serde_json::json!({"id": item.id, "kind": item.kind, "ran_at": now}));
    }
}
