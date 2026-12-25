//! Watchlist: checks saved creators on a schedule and scans each new finished stream exactly once.

use crate::db::{self, WatchState};
use crate::{harvester, jobs, vault};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

static BUSY: AtomicBool = AtomicBool::new(false);
/// Streams are big; stop adding new ones when the disk gets this full.
const MIN_FREE_GB: f64 = 15.0;
const MAX_NEW_PER_CHECK: usize = 3;

/// Which listed videos to scan now, given what was already seen.
///
/// The first check of a creator takes only their newest stream, not their whole back catalogue.
pub fn pick_new(listed: &[(String, String)], seen: &[String], first_check: bool) -> Vec<(String, String)> {
    let limit = if first_check { 1 } else { MAX_NEW_PER_CHECK };
    listed.iter().filter(|(u, _)| !seen.contains(u)).take(limit).cloned().collect()
}

pub fn is_due(state: Option<&WatchState>, every_hours: f64, now: f64) -> bool {
    match state {
        None => true,
        // A failed check is retried after 30 minutes instead of a whole interval.
        Some(s) if !s.ok => now - s.last_checked >= 1800.0,
        Some(s) => now - s.last_checked >= every_hours.max(1.0) * 3600.0,
    }
}

/// Start a background pass over due creators. Never blocks the scheduler; one pass at a time.
pub fn tick() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async {
        run_due(db::now_f64()).await;
        BUSY.store(false, Ordering::SeqCst);
    });
}

async fn run_due(now: f64) {
    for ch in vault::list_channels() {
        let (Some(slug), cfg) = (ch["slug"].as_str(), &ch["autopilot"]) else { continue };
        if !cfg["enabled"].as_bool().unwrap_or(false) {
            continue;
        }
        let every = cfg["check_every_hours"].as_f64().unwrap_or(6.0);
        for url in cfg["watch_urls"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if is_due(db::get_watch_state(slug, url).as_ref(), every, now) {
                check(slug, url, cfg).await;
            }
        }
    }
}

/// Check one creator now and queue scans for anything new. Returns the note shown to the user.
pub async fn check(channel: &str, url: &str, cfg: &Value) -> WatchState {
    let prev = db::get_watch_state(channel, url);
    let first = prev.as_ref().is_none_or(|p| p.seen.is_empty());
    let mut st = prev.unwrap_or(WatchState { channel_slug: channel.into(), url: url.into(), ..Default::default() });
    st.last_checked = db::now_f64();
    match queue_new(channel, url, cfg, &mut st.seen, first).await {
        Ok(note) => (st.ok, st.last_note) = (true, note),
        Err(e) => (st.ok, st.last_note) = (false, e),
    }
    let _ = db::save_watch_state(&st);
    crate::events::publish("watch", json!({"channel_slug": channel, "url": url, "note": st.last_note, "ok": st.ok}));
    st
}

async fn queue_new(channel: &str, url: &str, cfg: &Value, seen: &mut Vec<String>, first: bool) -> Result<String, String> {
    let free = crate::installer::free_disk_gb(&crate::config::uploads_dir());
    if free < MIN_FREE_GB {
        return Err(format!("Paused: only {free:.0} GB free on this drive. Delete some old streams."));
    }
    let listed = if harvester::looks_like_channel(url) { harvester::recent_vods(url, 8).await? } else { vec![(url.to_string(), String::new())] };
    // Anything pasted in by hand counts as seen too.
    let have: Vec<String> = db::list_vods(Some(channel)).into_iter().map(|v| v.source_url).collect();
    let known: Vec<String> = seen.iter().cloned().chain(have).collect();
    let new = pick_new(&listed, &known, first);
    for (u, _) in &new {
        let payload = json!({
            "channel_slug": channel, "url": u, "auto_clip": cfg["auto_clip"].as_bool().unwrap_or(true), "auto_upload": cfg["auto_upload"].as_bool().unwrap_or(false),
            "clip_count": cfg["clip_count"], "min_sec": cfg["min_sec"], "max_sec": cfg["max_sec"], "layout_mode": cfg["layout_mode"].as_str().unwrap_or("full_action"),
        });
        jobs::enqueue("vod_autopilot", channel, "", payload).await?;
        seen.push(u.clone());
    }
    if first {
        for (u, _) in &listed {
            if !seen.contains(u) {
                seen.push(u.clone());
            }
        }
    }
    let extra = seen.len().saturating_sub(300);
    seen.drain(..extra);
    Ok(match new.len() {
        0 => "No new streams".into(),
        1 => format!("Found a new stream{}", if new[0].1.is_empty() { String::new() } else { format!(": {}", new[0].1) }),
        n => format!("Found {n} new streams"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(ids: &[&str]) -> Vec<(String, String)> {
        ids.iter().map(|i| (i.to_string(), String::new())).collect()
    }

    #[test]
    fn first_check_takes_only_the_newest() {
        assert_eq!(pick_new(&l(&["c", "b", "a"]), &[], true), l(&["c"]));
        assert_eq!(pick_new(&l(&["e", "d", "c"]), &["c".into()], false), l(&["e", "d"]));
        assert!(pick_new(&l(&["c"]), &["c".into()], false).is_empty());
    }

    #[test]
    fn due_times() {
        assert!(is_due(None, 6.0, 0.0));
        let ok = WatchState { ok: true, last_checked: 1000.0, ..Default::default() };
        assert!(!is_due(Some(&ok), 6.0, 1000.0 + 5.9 * 3600.0));
        assert!(is_due(Some(&ok), 6.0, 1000.0 + 6.0 * 3600.0));
        let failed = WatchState { ok: false, ..ok };
        assert!(is_due(Some(&failed), 6.0, 1000.0 + 1800.0));
    }
}
