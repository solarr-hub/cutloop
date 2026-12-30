//! Watchlist: checks saved creators on a schedule and scans each new finished stream exactly once.

use crate::db::{self, WatchState};
use crate::{harvester, jobs, vault};
use serde_json::{Value, json};
use std::collections::HashSet;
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
    let seen: HashSet<String> = seen.iter().map(|u| video_key(u)).collect();
    listed.iter().filter(|(u, _)| !seen.contains(&video_key(u))).take(limit).cloned().collect()
}

/// What links to the same video have in common: YouTube's id, Twitch's number, or else the address.
fn video_key(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |x| x.1);
    let rest = rest.split('#').next().unwrap_or("");
    let (page, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = page.split_once('/').unwrap_or((page, ""));
    let host = host.to_ascii_lowercase();
    let site = host.strip_prefix("www.").or_else(|| host.strip_prefix("m.")).unwrap_or(&host);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let id = match (site, parts.as_slice()) {
        ("youtu.be", [id, ..]) | ("youtube.com", ["live" | "shorts" | "embed", id, ..]) | ("twitch.tv", ["videos", id, ..]) => Some(*id),
        ("youtube.com", ["watch"]) => query.split('&').find_map(|q| q.strip_prefix("v=")),
        _ => None,
    };
    match id {
        Some(id) => format!("{}:{id}", if site == "twitch.tv" { "twitch" } else { "youtube" }),
        // On other sites the part after the question mark may be all that tells two videos apart.
        None => format!("{site}/{}?{query}", parts.join("/")),
    }
}

/// Is this stream still going? When that can't be found out, the scan itself says what's wrong.
async fn on_air(url: &str) -> bool {
    let info = tokio::time::timeout(std::time::Duration::from_secs(120), harvester::ytdlp_info(url)).await;
    matches!(info, Ok(Ok(i)) if harvester::still_live(&i))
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

/// Is this channel's watchlist on? Older versions also had a switch for downloading. Someone who
/// turned that off was told nothing would be fetched, so it still counts as off.
fn watching(cfg: &Value) -> bool {
    cfg["enabled"].as_bool().unwrap_or(false) && cfg["auto_download"].as_bool().unwrap_or(true)
}

/// The shape automatic clips get. The front page used to write `full_action` for everybody, which
/// crops the webcam off. It only counts as somebody's choice once automatic clips were turned on.
pub fn layout_of(cfg: &Value) -> &str {
    match cfg["layout_mode"].as_str().unwrap_or("auto") {
        "full_action" if cfg["auto_clip"] == false && cfg["layout_chosen"] != true => "auto",
        l => l,
    }
}

async fn run_due(now: f64) {
    for ch in vault::list_channels() {
        let (Some(slug), cfg) = (ch["slug"].as_str(), &ch["autopilot"]) else { continue };
        if !watching(cfg) {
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
    let known: Vec<String> = seen.iter().cloned().chain(db::stream_urls(channel)).collect();
    // A stream that's still on isn't marked as seen, so a later check takes it once it's over.
    let (mut new, mut live) = (Vec::new(), Vec::new());
    for v in pick_new(&listed, &known, first) {
        if on_air(&v.0).await { live.push(v.0) } else { new.push(v) }
    }
    for (u, _) in &new {
        let payload = json!({
            "channel_slug": channel, "url": u, "auto_clip": cfg["auto_clip"].as_bool().unwrap_or(true), "auto_upload": cfg["auto_upload"].as_bool().unwrap_or(false),
            "clip_count": cfg["clip_count"], "min_sec": cfg["min_sec"], "max_sec": cfg["max_sec"], "layout_mode": layout_of(cfg),
        });
        jobs::enqueue("vod_autopilot", channel, "", payload).await?;
        seen.push(u.clone());
    }
    if first {
        for (u, _) in &listed {
            if !seen.contains(u) && !live.contains(u) {
                seen.push(u.clone());
            }
        }
    }
    let extra = seen.len().saturating_sub(300);
    seen.drain(..extra);
    Ok(match new.len() {
        0 if !live.is_empty() => "Live right now. I'll get the stream when it's over".into(),
        0 => "No new streams".into(),
        1 => format!("Found a new stream{}", if new[0].1.is_empty() { String::new() } else { format!(": {}", new[0].1) }),
        n => format!("Found {n} new streams"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_default_shape_is_not_a_choice() {
        for (cfg, shape) in [
            (json!({}), "auto"),
            (json!({"auto_clip": false, "layout_mode": "full_action"}), "auto"),
            (json!({"auto_clip": true, "layout_mode": "full_action"}), "full_action"),
            (json!({"auto_clip": false, "layout_mode": "full_action", "layout_chosen": true}), "full_action"),
            (json!({"auto_clip": false, "layout_mode": "split_facecam"}), "split_facecam"),
        ] {
            assert_eq!(layout_of(&cfg), shape, "{cfg}");
        }
    }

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
    fn a_pasted_stream_is_known_in_any_link_form() {
        let yt = l(&["https://www.youtube.com/watch?v=Ab_c-1"]);
        for pasted in ["https://youtu.be/Ab_c-1?si=xyz", "https://youtube.com/live/Ab_c-1?feature=share", "https://m.youtube.com/watch?app=desktop&v=Ab_c-1&t=9s", "http://WWW.youtube.com/shorts/Ab_c-1/"] {
            assert!(pick_new(&yt, &[pasted.into()], false).is_empty(), "{pasted}");
        }
        let tw = l(&["https://www.twitch.tv/videos/123"]);
        assert!(pick_new(&tw, &["https://twitch.tv/videos/123?filter=archives&sort=time".into()], false).is_empty());
        // Close, but not the same.
        assert_eq!(pick_new(&yt, &["https://youtu.be/ab_c-1".into(), "https://www.youtube.com/@name/live".into()], false), yt);
        assert_eq!(pick_new(&tw, &["https://www.twitch.tv/videos/1234".into()], false), tw);
        let other = l(&["https://a.com/show?id=2"]);
        assert_eq!(pick_new(&other, &["https://a.com/show?id=1".into()], false), other);
    }

    #[test]
    fn a_saved_download_switch_that_was_off_stays_off() {
        assert!(!watching(&json!({"enabled": true, "auto_download": false})));
        assert!(watching(&json!({"enabled": true})), "no switch saved: the front page's channels");
        assert!(watching(&json!({"enabled": true, "auto_download": true})));
        assert!(!watching(&json!({"enabled": false, "auto_download": true})));
        assert!(!watching(&Value::Null), "a channel without a watchlist");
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
