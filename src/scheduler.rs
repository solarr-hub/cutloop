//! Autonomous Heartbeat / Cron Scheduler (OpenClaw-inspired) + Auto-Posting Dispatcher.
//!
//! Runs quietly in the background:
//! * Executes enabled per-channel schedules (`niche_scout`, `vault_consolidate`, `backup`)
//! * Dispatches due scheduled posts from `publish_schedule` across unlimited YouTube / TikTok /
//!   Instagram / Webhook / Buffer accounts with rate-limit guards & exponential backoff.

use crate::{agents, db, events, publisher, server, vault};
use chrono::Utc;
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
            tick_publish_queue().await;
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

pub async fn tick_publish_queue() {
    let now = db::now_f64();
    let due = db::due_scheduled_posts(now, 8);
    if due.is_empty() {
        return;
    }
    let day_key = Utc::now().format("%Y-%m-%d").to_string();
    for item in due {
        let Some(clip) = db::get_clip(&item.clip_id) else {
            db::update_scheduled_post(&item.id, "failed", item.attempts + 1, "Clip deleted", "", "", None);
            continue;
        };
        let Some(acc) = db::get_social_account(&item.account_id) else {
            db::update_scheduled_post(&item.id, "failed", item.attempts + 1, "Account removed", "", "", None);
            continue;
        };
        if !acc.enabled {
            continue;
        }
        let posts_today = if acc.posts_day_key == day_key { acc.posts_today } else { 0 };
        if posts_today >= acc.rate_limit_per_day.max(1) {
            // Defer 1 hour when daily rate limit is reached
            db::update_scheduled_post(&item.id, "scheduled", item.attempts, "Daily rate limit reached; deferred 1h", "", "", Some(now + 3600.0));
            continue;
        }
        let pkg = match db::get_package(&clip.id) {
            Some(p) => p,
            None => {
                let prof = vault::load_channel_profile(&clip.channel_slug);
                let p = publisher::fallback_package(&clip, "", &prof);
                let _ = db::save_package(&clip.id, &p);
                p
            }
        };
        db::update_scheduled_post(&item.id, "posting", item.attempts + 1, "", "", "", None);
        match publisher::push_to_account(&acc, &clip, &pkg).await {
            Ok(resp) => {
                let r_id = resp["id"].as_str().or_else(|| resp["publish_id"].as_str()).unwrap_or("").to_string();
                let r_url = resp["url"].as_str().unwrap_or("").to_string();
                db::record_social_post(&acc.id, &day_key);
                db::update_scheduled_post(&item.id, "posted", item.attempts + 1, "", &r_id, &r_url, None);
                db::log_publication(&clip.id, &acc.platform, &format!("account:{}", acc.account_name), "ok", &resp);
                events::publish("publish", serde_json::json!({"schedule_id": item.id, "clip_id": clip.id, "platform": acc.platform, "status": "posted"}));
            }
            Err(e) => {
                let next_attempts = item.attempts + 1;
                if next_attempts >= 4 {
                    db::update_scheduled_post(&item.id, "failed", next_attempts, &e, "", "", None);
                } else {
                    let backoff = 300.0 * (2_f64.powi((next_attempts - 1) as i32));
                    db::update_scheduled_post(&item.id, "scheduled", next_attempts, &e, "", "", Some(now + backoff));
                }
                db::log_publication(&clip.id, &acc.platform, &format!("account:{}", acc.account_name), "failed", &serde_json::json!({"error": e}));
            }
        }
    }
}
