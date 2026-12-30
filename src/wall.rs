//! The clip wall: every suggested moment as a card you can preview, judge and turn into a clip.
//!
//! Suggestions play straight out of the source stream, so nothing is rendered until it's wanted.

use crate::db::{self, VodRecord};
use crate::taste::{self, Features, Judgement};
use crate::{captions, harvester, installer, jobs, learning, server, vault, watchlist};
use axum::extract::{Path as AxPath, Query};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;
use tokio::sync::Semaphore;

fn ok(v: Value) -> Response {
    Json(v).into_response()
}

pub(crate) fn fail(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

/// The clip somebody wants to change, or why it can't be changed right now. Ask this first: whatever
/// is worked out or saved for a change that's then turned down would be left lying around.
pub(crate) fn to_change(id: &str) -> Result<db::ClipRecord, (StatusCode, &'static str)> {
    let clip = db::get_clip(id).ok_or((StatusCode::NOT_FOUND, "That clip is gone."))?;
    if clip.status == "trashed" {
        return Err((StatusCode::CONFLICT, "This clip was thrown away, so it can't be changed."));
    }
    if db::clip_job(id).is_some() {
        return Err((StatusCode::CONFLICT, db::CLIP_BUSY));
    }
    Ok(clip)
}

/// The same, for a change that makes the video again.
pub(crate) fn to_render(id: &str) -> Result<db::ClipRecord, (StatusCode, &'static str)> {
    let clip = to_change(id)?;
    if !Path::new(&clip.source_path).is_file() {
        return Err((StatusCode::CONFLICT, "The stream's video was deleted, so this clip can't be changed."));
    }
    Ok(clip)
}

/// Queue one change to a clip. Another one can still get in between [`to_change`] and this.
pub(crate) async fn change(clip: &db::ClipRecord, mut what: Value) -> Result<String, (StatusCode, String)> {
    what["clip_id"] = json!(clip.id);
    let job = jobs::enqueue("manual_edit", &clip.channel_slug, &clip.id, what).await;
    job.map(|j| j.id).map_err(|e| (if e == db::CLIP_BUSY { StatusCode::CONFLICT } else { StatusCode::INTERNAL_SERVER_ERROR }, e))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.051
}

/// Record a judgement of one suggested window, with the measurements it was suggested on.
pub fn judge(vod_id: &str, start: f64, end: f64, good: bool, reasons: &[String], note: &str) -> Result<Judgement, String> {
    judge_with_fix(vod_id, start, end, good, reasons, note, None)
}

fn judge_with_fix(vod_id: &str, start: f64, end: f64, good: bool, reasons: &[String], note: &str, fix: Option<(f64, f64)>) -> Result<Judgement, String> {
    let vod = db::get_vod(vod_id).ok_or("That stream is gone")?;
    if !(start.is_finite() && end.is_finite() && end > start && start >= 0.0) {
        return Err("That isn't a valid part of the stream".into());
    }
    let cand = vod.candidates.as_array().into_iter().flatten().find(|c| close(c["start"].as_f64().unwrap_or(-1.0), start) && close(c["end"].as_f64().unwrap_or(-1.0), end)).cloned();
    let known = db::list_judgements(&vod.channel_slug).into_iter().find(|j| j.vod_id == vod_id && close(j.start, start) && close(j.end, end));
    let (features, text, trim) = match (&cand, &known) {
        (Some(c), _) => (
            serde_json::from_value::<Features>(c["features"].clone()).unwrap_or_default(),
            c["snippet"].as_str().unwrap_or("").to_string(),
            serde_json::from_value(c["trim"].clone()).unwrap_or((0.0, 0.0)),
        ),
        (None, Some(k)) => (k.features.clone(), k.text.clone(), k.trim),
        (None, None) => return Err("That suggestion is no longer on the wall. Refresh and try again.".into()),
    };
    let mut reasons: Vec<String> = reasons.iter().filter(|r| taste::is_reason(r)).cloned().collect();
    reasons.extend(taste::reasons_from_note(note));
    reasons.sort();
    reasons.dedup();
    // A trim made by hand outlives a later tap on the same moment.
    let fix = fix.or_else(|| taste::keep_fix(known.as_ref().and_then(|k| k.fix), &reasons));
    let j = Judgement {
        vod_id: vod_id.into(),
        channel_slug: vod.channel_slug.clone(),
        start,
        end,
        good,
        reasons,
        note: note.chars().take(500).collect(),
        features,
        text,
        created_at: 0.0,
        trim,
        fix,
    };
    db::save_judgement(&j)?;
    Ok(j)
}

fn vod_card(v: &VodRecord) -> Value {
    json!({
        "id": v.id, "title": v.title, "status": v.status, "duration": v.duration_sec, "url": v.source_url,
        "curve": v.signals["curve"], "error": v.signals["error"], "created_at": v.created_at,
        "has_chat": v.signals["chat_messages"].as_u64().unwrap_or(0) > 0,
        "viewer_clips": v.signals["viewer_clips"]["clips"], "viewer_clips_from": v.signals["viewer_clips"]["from"], "viewer_clips_failed": v.signals["viewer_clips"]["error"].is_string(),
        "language": captions::language_of(Path::new(&v.source_path)),
        "words_failed": v.signals["transcript"]["error"].is_string(), "has_replay": v.signals["has_heatmap"], "has_words": v.signals["transcript"]["words"].as_u64().unwrap_or(0) > 0,
    })
}

/// All moments of one stream: current suggestions plus everything already judged.
/// `making` are the clips still waiting or rendering, which have no clip row yet.
fn moments_of(v: &VodRecord, js: &[Judgement], clips: &[db::ClipRecord], making: &[db::JobRecord]) -> Vec<Value> {
    let clip_for = |s: f64, e: f64| {
        clips
            .iter()
            .map(|c| (&c.id, &c.plan["source_vod"]))
            .chain(making.iter().map(|j| (&j.clip_id, &j.payload["vod"])))
            .find(|(_, src)| src["vod_id"] == json!(v.id) && taste::same_moment((s, e), (src["start"].as_f64().unwrap_or(-9.0), src["end"].as_f64().unwrap_or(-8.0))))
            .map(|(id, _)| id.clone())
    };
    let mine: Vec<&Judgement> = js.iter().filter(|j| j.vod_id == v.id).collect();
    let mut out: Vec<Value> = Vec::new();
    for c in v.candidates.as_array().into_iter().flatten() {
        let (s, e) = (c["start"].as_f64().unwrap_or(0.0), c["end"].as_f64().unwrap_or(0.0));
        let exact = mine.iter().find(|j| close(j.start, s) && close(j.end, e));
        // Already kept in another trim: don't suggest it twice.
        if exact.is_none() && mine.iter().any(|j| j.good && taste::same_moment((j.start, j.end), (s, e))) {
            continue;
        }
        out.push(json!({
            "vod_id": v.id, "start": s, "end": e, "duration": c["duration"], "score": c["score"], "peak": c["peak_t"],
            "why": c["reasons"], "text": c["snippet"], "taste": c["taste"],
            "state": match exact { Some(j) if j.good => "good", Some(_) => "bad", None => "new" },
            "reasons": exact.map(|j| j.reasons.clone()).unwrap_or_default(), "note": exact.map(|j| j.note.clone()).unwrap_or_default(),
            "clip_id": clip_for(s, e),
        }));
    }
    for j in mine {
        if !out.iter().any(|m| close(m["start"].as_f64().unwrap_or(-1.0), j.start) && close(m["end"].as_f64().unwrap_or(-1.0), j.end)) {
            out.push(json!({
                "vod_id": v.id, "start": j.start, "end": j.end, "duration": (j.duration() * 10.0).round() / 10.0, "score": null, "peak": j.start + j.duration() * 0.35,
                "why": [], "text": j.text, "taste": 0.0, "state": if j.good { "good" } else { "bad" }, "reasons": j.reasons, "note": j.note, "clip_id": clip_for(j.start, j.end),
            }));
        }
    }
    out
}

#[derive(Deserialize)]
struct WallQuery {
    #[serde(default)]
    channel: String,
}

fn pick_channel(q: &str) -> String {
    if !q.trim().is_empty() {
        return vault::slugify(q);
    }
    // The sample's channel sorts before most, and nobody means that one when they have their own.
    let all = vault::list_channels();
    let own = all.iter().find(|c| c["slug"] != "demo-studio").or(all.first());
    own.and_then(|c| c["slug"].as_str()).unwrap_or("my-clips").to_string()
}

/// Did this clip get its captions and bleeps? Clips made before this was written down count as fine.
fn captions_view(c: &db::ClipRecord, can_listen: bool) -> Value {
    let (made, asked) = (&c.vl_report["render"]["captions"], &c.plan["captions"]);
    let bleep = made["bleep_wanted"].as_bool().or(asked["censor"].as_bool()).unwrap_or(false);
    let wanted = bleep || made["enabled"].as_bool().or(asked["enabled"].as_bool()).unwrap_or(false);
    let state = match () {
        _ if !wanted => "ok",
        _ if made["error"].is_string() => "failed",
        _ if made["skipped"].is_string() => "skipped",
        _ => "ok",
    };
    let missing = state != "ok";
    json!({"state": state, "bleep_missing": missing && bleep, "can_redo": missing && can_listen && Path::new(&c.source_path).is_file()})
}

fn taste_view(ch: &str) -> Value {
    let m = taste::load(ch);
    json!({"good": m.good, "bad": m.bad, "learned": m.explain(), "edits": learning::learned_edits(ch)})
}

fn wall_state(ch: &str) -> Value {
    let vods = db::list_vods(Some(ch));
    let js = db::list_judgements(ch);
    // Jobs before clips: one that finishes in between is then in at least one of the two.
    let open = db::unfinished_jobs();
    let making: Vec<db::JobRecord> = open.iter().filter(|j| j.kind == "import_render").cloned().collect();
    let clips = db::list_clips(Some(ch));
    let moments: Vec<Value> = vods.iter().flat_map(|v| moments_of(v, &js, &clips, &making)).collect();
    let prof = vault::load_channel_profile(ch);
    let watch: Vec<Value> = prof["autopilot"]["watch_urls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|u| {
            let st = db::get_watch_state(ch, u);
            json!({"url": u, "last_checked": st.as_ref().map(|s| s.last_checked), "note": st.as_ref().map(|s| s.last_note.clone()), "ok": st.as_ref().is_none_or(|s| s.ok)})
        })
        .collect();
    let channels = vault::list_channels();
    // Everybody's jobs, because another channel's scan is why this one waits.
    let name_of = |slug: &str| channels.iter().find(|c| c["slug"] == slug).map_or(json!(slug), |c| c["display_name"].clone());
    let installing = installer::essentials_pending();
    let jobs: Vec<Value> = open
        .iter()
        .map(|j| {
            let waits = installing && j.status == "queued" && !matches!(j.kind.as_str(), "install_deps" | "publish_package");
            json!({
                "id": j.id, "kind": j.kind, "clip_id": j.clip_id, "vod_id": j.payload["vod_id"], "status": j.status, "pct": j.progress_pct, "text": j.progress_text,
                "channel": j.channel_slug, "channel_name": if j.channel_slug.is_empty() { Value::Null } else { name_of(&j.channel_slug) },
                "waiting_for": waits.then_some("The parts it needs are still being installed"),
            })
        })
        .collect();
    let can_listen = captions::stt_configured();
    json!({
        "channel": ch,
        "first_time": vods.is_empty() && clips.is_empty() && !crate::config::load_settings().onboarding_completed && channels.is_empty(),
        "channels": channels.iter().map(|c| json!({"slug": c["slug"], "name": c["display_name"]})).collect::<Vec<_>>(),
        "vods": vods.iter().map(vod_card).collect::<Vec<_>>(),
        "moments": moments,
        "clips": clips.iter().filter(|c| c.status != "trashed").map(|c| json!({
            "id": c.id, "title": c.title, "status": c.status, "version": c.version, "url": format!("/media/{}?ver={}", c.id, c.version),
            "thumb": format!("/media/{}/thumb?ver={}", c.id, c.version), "duration": c.probes["video"]["duration_sec"], "ready": !c.export_path.is_empty(), "voice": if c.plan["voice_line"].is_object() { json!({"text": c.plan["voice_line"]["text"], "at": c.plan["voice_line"]["at_sec"], "provider": c.plan["voice_line"]["provider"], "voice": c.plan["voice_line"]["voice"]}) } else { Value::Null }, "opener": c.plan["opener"]["text"], "shape": c.plan["composition"]["mode"], "extras": crate::extras::Extras::of(&c.plan["extras"]), "captions": captions_view(c, can_listen), "updated_at": c.updated_at,
        })).collect::<Vec<_>>(),
        "taste": taste_view(ch),
        "liked": crate::judge::liked(ch).iter().rev().map(|l| json!({"url": l.url, "title": l.title})).collect::<Vec<_>>(),
        // The watchlist looks at both. With downloading left off it never checks anybody.
        "watch": {"enabled": prof["autopilot"]["enabled"].as_bool().unwrap_or(false) && prof["autopilot"]["auto_download"].as_bool().unwrap_or(true), "every_hours": prof["autopilot"]["check_every_hours"].as_u64().unwrap_or(6), "creators": watch},
        "twitch": prof["twitch"],
        "calm": crate::calm::status(),
        "jobs": jobs,
        "reasons": taste::REASONS.iter().map(|(id, l)| json!({"id": id, "label": l})).collect::<Vec<_>>(),
        "tools": {"links": installer::find_tool("yt-dlp").is_some(), "video": installer::ffmpeg_ready(), "words": can_listen},
    })
}

async fn api_wall(Query(q): Query<WallQuery>) -> Response {
    let ch = pick_channel(&q.channel);
    match tokio::task::spawn_blocking(move || wall_state(&ch)).await {
        Ok(v) => ok(v),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct AddReq {
    #[serde(default)]
    channel: String,
    url: String,
}

/// What has to be installed before a stream can be scanned. A part that's on its way is waited for.
pub(crate) async fn missing_part(link: bool) -> Option<&'static str> {
    tokio::task::spawn_blocking(move || look_for_parts(link)).await.ok().flatten()
}

fn look_for_parts(link: bool) -> Option<&'static str> {
    let coming = |part: &str| db::unfinished_jobs().iter().any(|j| j.kind == "install_deps" && installer::brings(&j.payload, part, &Value::Null));
    if !installer::ffmpeg_ready() && !coming("ffmpeg") {
        return Some("This needs the video engine. Install it above.");
    }
    (link && installer::find_tool("yt-dlp").is_none() && !coming("yt_dlp")).then_some("Links need the free downloader (yt-dlp). Install it with the button above, or drop in a video file.")
}

/// Held from looking for a stream or its scan until the new one is in line, so tapping twice can't add it twice.
static ADDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn same_video(a: &str, b: &str) -> bool {
    a == b || watchlist::pick_new(&[(a.into(), String::new())], &[b.into()], false).is_empty()
}

fn accepted(v: Value) -> Response {
    (StatusCode::ACCEPTED, Json(v)).into_response()
}

async fn api_add(Json(b): Json<AddReq>) -> Response {
    let url = match crate::util::validate_remote_media_url(&b.url) {
        Ok(u) => u,
        Err(_) => return fail(StatusCode::BAD_REQUEST, "That doesn't look like a link. Paste the whole thing, starting with https://"),
    };
    let ch = pick_channel(&b.channel);
    let _one = ADDING.lock().await;
    // A creator's page means their newest stream, which can be another one by now.
    if !harvester::looks_like_channel(&url) {
        let working = |id: Value, job: &str| ok(json!({"ok": true, "vod_id": id, "job_id": job, "existing": true, "note": "I'm already working on that one."}));
        let open = db::unfinished_jobs();
        if let Some(v) = db::list_vods(Some(&ch)).into_iter().find(|v| !v.source_url.is_empty() && same_video(&v.source_url, &url)) {
            if let Some(j) = open.iter().find(|j| j.payload["vod_id"] == json!(v.id) || j.payload["scanning"] == json!(v.id)) {
                return working(json!(v.id), &j.id);
            }
            if v.status == "ready" && Path::new(&v.source_path).is_file() {
                return ok(json!({"ok": true, "vod_id": v.id, "job_id": null, "existing": true, "note": "That stream is already here."}));
            }
            return scan_again(v).await;
        }
        // Found by the watchlist, and not started yet.
        if let Some(j) = open.iter().find(|j| j.kind == "vod_autopilot" && j.channel_slug == ch && j.payload["url"].as_str().is_some_and(|u| same_video(u, &url))) {
            return working(Value::Null, &j.id);
        }
    }
    if let Some(m) = missing_part(true).await {
        return fail(StatusCode::CONFLICT, m);
    }
    vault::ensure_channel_vault(&ch, &ch, "General", "vod_clip", &[], "full_action");
    let vod = match harvester::create_vod(&ch, &url, "", "") {
        Ok(v) => v,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match jobs::enqueue("vod_harvest", &ch, "", scan_payload(&vod.id)).await {
        Ok(job) => accepted(json!({"ok": true, "vod_id": vod.id, "job_id": job.id, "existing": false})),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn scan_payload(vod_id: &str) -> Value {
    json!({"vod_id": vod_id, "min_sec": 15.0, "max_sec": 60.0, "top_k": 10, "use_transcript": true})
}

async fn api_rescan(AxPath(id): AxPath<String>) -> Response {
    let _one = ADDING.lock().await;
    match db::get_vod(&id) {
        Some(vod) => scan_again(vod).await,
        None => fail(StatusCode::NOT_FOUND, "That stream is gone"),
    }
}

/// Scan a stream that's already here, and download it again if its video is gone. Call it holding [`ADDING`].
async fn scan_again(mut vod: VodRecord) -> Response {
    // One that's running may be past the part this was asked for, so only a waiting one will do.
    let waiting = db::unfinished_jobs().into_iter().find(|j| j.kind == "vod_harvest" && j.status == "queued" && j.payload["vod_id"] == json!(vod.id));
    if let Some(j) = waiting {
        return accepted(json!({"ok": true, "vod_id": vod.id, "job_id": j.id, "existing": true}));
    }
    let here = Path::new(&vod.source_path).is_file();
    if !here && vod.source_url.is_empty() {
        return fail(StatusCode::CONFLICT, "This stream's video file is gone, so it can't be scanned again.");
    }
    if let Some(m) = missing_part(!here).await {
        return fail(StatusCode::CONFLICT, m);
    }
    // It's waiting now, so the page shouldn't go on saying it didn't work.
    let failed = vod.status == "failed";
    if failed {
        vod.status = "queued".into();
        let _ = db::upsert_vod(&vod);
    }
    match jobs::enqueue("vod_harvest", &vod.channel_slug, "", scan_payload(&vod.id)).await {
        Ok(job) => accepted(json!({"ok": true, "vod_id": vod.id, "job_id": job.id, "existing": true})),
        Err(e) => {
            if failed {
                vod.status = "failed".into();
                let _ = db::upsert_vod(&vod);
            }
            fail(StatusCode::INTERNAL_SERVER_ERROR, e)
        }
    }
}

#[derive(Deserialize)]
struct LanguageReq {
    /// A code like "es", or a name. Empty has it worked out from the sound again.
    #[serde(default)]
    language: String,
}

/// Say what's spoken in a stream. The next scan, and clips made from here on, listen for that.
async fn api_language(AxPath(id): AxPath<String>, Json(b): Json<LanguageReq>) -> Response {
    let Some(vod) = db::get_vod(&id) else { return fail(StatusCode::NOT_FOUND, "That stream is gone") };
    let file = Path::new(&vod.source_path);
    if !file.is_file() {
        return fail(StatusCode::CONFLICT, "This stream's video isn't on this computer, so there's nothing to listen to.");
    }
    match captions::set_language(file, Some(&b.language)) {
        Ok(()) => ok(json!({"ok": true, "language": captions::language_of(file)})),
        Err(e) => fail(StatusCode::BAD_REQUEST, e),
    }
}

/// Stop something that's waiting or running.
async fn api_stop(AxPath(id): AxPath<String>) -> Response {
    if db::get_job(&id).is_none() {
        return fail(StatusCode::NOT_FOUND, "That job is gone.");
    }
    match jobs::cancel(&id) {
        Ok(()) => ok(json!({"ok": true})),
        Err(e) => fail(StatusCode::CONFLICT, e),
    }
}

/// Make the same clip again, for when its captions or bleeps didn't work out.
async fn api_redo(AxPath(id): AxPath<String>) -> Response {
    let clip = match to_render(&id) {
        Ok(c) => c,
        Err((code, m)) => return fail(code, m),
    };
    if captions_view(&clip, true)["state"] != "ok" && !captions::stt_configured() {
        return fail(StatusCode::CONFLICT, "There's still nothing here that can listen, so it would come out the same. Install the listener first.");
    }
    match change(&clip, json!({"redo": true})).await {
        Ok(job) => accepted(json!({"ok": true, "job_id": job})),
        Err((code, m)) => fail(code, m),
    }
}

#[derive(Deserialize)]
struct LikeReq {
    #[serde(default)]
    channel: String,
    url: String,
    #[serde(default)]
    remove: bool,
}

/// "Find me more like this one."
async fn api_like(Json(b): Json<LikeReq>) -> Response {
    let ch = pick_channel(&b.channel);
    if b.remove {
        let mut l = crate::judge::liked(&ch);
        l.retain(|x| x.url != b.url);
        return match crate::judge::save_liked(&ch, &l) {
            Ok(()) => ok(json!({"ok": true})),
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
    }
    let url = match crate::util::validate_remote_media_url(&b.url) {
        Ok(u) => u,
        Err(e) => return fail(StatusCode::BAD_REQUEST, e),
    };
    match jobs::enqueue("like_clip", &ch, "", json!({"channel_slug": ch, "url": url})).await {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job_id": job.id}))).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct TwitchReq {
    #[serde(default)]
    channel: String,
    /// Their Twitch name or link. Empty forgets it.
    name: String,
    #[serde(default)]
    vod_id: String,
}

/// Remember who this channel clips on Twitch, so clips viewers made there count for streams that
/// came from somewhere else, and look at one stream again with that.
async fn api_twitch(Json(b): Json<TwitchReq>) -> Response {
    let ch = pick_channel(&b.channel);
    let name = crate::crowd::login(&b.name);
    if name.is_none() && !b.name.trim().is_empty() {
        return fail(StatusCode::BAD_REQUEST, "That doesn't look like a Twitch name. It's the part after twitch.tv/");
    }
    let mut prof = vault::load_channel_profile(&ch);
    let before = std::mem::replace(&mut prof["twitch"], json!(name));
    if let Err(e) = vault::save_channel_profile(&ch, &prof) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    if let (Some(n), Some(mut v)) = (&name, db::get_vod(&b.vod_id).filter(|v| v.channel_slug == ch)) {
        // Kept with the stream too, because one channel can clip several people.
        v.signals["twitch"] = json!(n);
        if let Err(e) = db::upsert_vod(&v) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        return api_rescan(AxPath(b.vod_id)).await;
    }
    if name.is_none() {
        // The streams it was kept with would go on using it. So would the one it's asked for, whatever its name.
        for mut v in db::list_vods(Some(&ch)).into_iter().filter(|v| v.signals["twitch"].is_string() && (v.signals["twitch"] == before || v.id == b.vod_id)) {
            v.signals["twitch"] = Value::Null;
            if let Err(e) = db::upsert_vod(&v) {
                return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
            }
        }
    }
    ok(json!({"ok": true, "twitch": name}))
}

#[derive(Deserialize)]
struct JudgeReq {
    vod_id: String,
    start: f64,
    end: f64,
    /// `good` | `bad` | `clear`
    verdict: String,
    #[serde(default)]
    reasons: Vec<String>,
    #[serde(default)]
    note: String,
}

async fn api_judge(Json(b): Json<JudgeReq>) -> Response {
    let res = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let vod = db::get_vod(&b.vod_id).ok_or("That stream is gone")?;
        let understood = match b.verdict.as_str() {
            "clear" => {
                db::delete_judgement(&b.vod_id, b.start, b.end)?;
                Vec::new()
            }
            "good" | "bad" => judge(&b.vod_id, b.start, b.end, b.verdict == "good", &b.reasons, b.note.trim())?.reasons,
            other => return Err(format!("Unknown verdict: {other}")),
        };
        let missed = !b.note.trim().is_empty() && taste::reasons_from_note(&b.note).is_empty();
        Ok(json!({"ok": true, "understood": understood, "note_missed": missed, "taste": taste_view(&vod.channel_slug)}))
    })
    .await;
    match res {
        Ok(Ok(v)) => ok(v),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Re-sort every scanned stream of a channel with the latest taste. Counts the ones it did, and the
/// ones an older version scanned, which can't be.
fn resort(ch: &str) -> (usize, usize) {
    let (done, skipped): (Vec<_>, Vec<_>) = db::list_vods(Some(ch)).into_iter().filter(|v| v.status == "ready").map(|v| harvester::rerank(&v.id)).partition(Result::is_ok);
    (done.len(), skipped.len())
}

async fn api_resort(Query(q): Query<WallQuery>) -> Response {
    let ch = pick_channel(&q.channel);
    let res = tokio::task::spawn_blocking(move || {
        let (done, skipped) = resort(&ch);
        json!({"ok": true, "sorted": done, "skipped": skipped, "wall": wall_state(&ch)})
    })
    .await;
    match res {
        Ok(v) => ok(v),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct MakeReq {
    vod_id: String,
    start: f64,
    end: f64,
    /// The suggested window, when the person re-trimmed it before making the clip.
    #[serde(default)]
    from: Option<(f64, f64)>,
    #[serde(default)]
    layout: String,
    /// The camera box, when the person drew or moved it.
    #[serde(default)]
    cam: Option<crate::facecam::Area>,
    #[serde(default)]
    title: String,
}

async fn api_make(Json(b): Json<MakeReq>) -> Response {
    let Some(vod) = db::get_vod(&b.vod_id) else { return fail(StatusCode::NOT_FOUND, "That stream is gone") };
    if !Path::new(&vod.source_path).is_file() {
        return fail(StatusCode::CONFLICT, "The stream's video file was deleted, so this clip can't be made.");
    }
    let end = if vod.duration_sec > 0.0 { b.end.min(vod.duration_sec) } else { b.end };
    if !(b.start.is_finite() && end.is_finite()) || b.start < 0.0 || end - b.start < 1.0 || end - b.start > 600.0 {
        return fail(StatusCode::BAD_REQUEST, "A clip has to be between 1 second and 10 minutes long.");
    }
    let layout = match b.layout.as_str() {
        l if crate::facecam::SHAPES.contains(&l) => l.to_string(),
        _ => "full_action".to_string(),
    };
    let (s0, e0) = b.from.unwrap_or((b.start, b.end));
    // Making a clip is the strongest yes there is, and a hand-made trim shows exactly what was off.
    let fix = (s0 - b.start, end - e0);
    let judged = judge_with_fix(&vod.id, s0, e0, true, &[], "", Some(fix));
    let title: String = if b.title.trim().is_empty() {
        let (v, s) = (vod.clone(), b.start);
        let said = tokio::task::spawn_blocking(move || crate::titles::best(&crate::titles::of_stream(&v, s, end))).await.ok().flatten();
        said.unwrap_or_else(|| format!("{} @{}", if vod.title.is_empty() { "Clip".into() } else { vod.title.chars().take(60).collect::<String>() }, server::fmt_ts(b.start)))
    } else {
        b.title.trim().chars().take(100).collect()
    };
    if let Some(a) = &b.cam {
        crate::facecam::remember(&vod, a);
    }
    let clip_id = learning::new_clip_id(&vod.channel_slug);
    let why = judged.map(|j| j.text).unwrap_or_default();
    let payload = json!({
        "clip_id": clip_id, "channel_slug": vod.channel_slug, "title": title, "pipeline": "vod_clip", "layout_mode": layout, "source_path": vod.source_path,
        "cuts": [{"start": b.start, "end": end, "speed": 1.0}], "eyes": false, "cam": b.cam,
        "vod": {"vod_id": vod.id, "start": s0, "end": e0, "said": why},
    });
    match jobs::enqueue("import_render", &vod.channel_slug, &clip_id, payload).await {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "clip_id": clip_id, "job_id": job.id}))).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct ForgetReq {
    #[serde(default)]
    channel: String,
    /// A learned edit (`bgm.volume`) or `moments` for everything learned about picking.
    what: String,
}

async fn api_forget(Json(b): Json<ForgetReq>) -> Response {
    let ch = pick_channel(&b.channel);
    let res = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        if b.what != "moments" {
            let changed = learning::forget_edit(&ch, &b.what)?;
            return Ok(json!({"ok": true, "changed": changed, "taste": taste_view(&ch)}));
        }
        let changed = db::clear_judgements(&ch)? > 0;
        // Or the wall would keep the order and the marks of the taste that's gone.
        let (done, skipped) = resort(&ch);
        Ok(json!({"ok": true, "changed": changed, "taste": taste_view(&ch), "sorted": done, "skipped": skipped, "wall": wall_state(&ch)}))
    })
    .await;
    match res {
        Ok(Ok(v)) => ok(v),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct WatchReq {
    #[serde(default)]
    channel: String,
    #[serde(default)]
    add: String,
    #[serde(default)]
    remove: String,
    #[serde(default)]
    enabled: Option<bool>,
}

/// Edit the watchlist without touching the other Auto-Clipper settings.
async fn api_watch(Json(b): Json<WatchReq>) -> Response {
    let ch = pick_channel(&b.channel);
    vault::ensure_channel_vault(&ch, &ch, "General", "vod_clip", &[], "full_action");
    let mut prof = vault::load_channel_profile(&ch);
    if !prof["autopilot"].is_object() {
        // From here, new streams land on the wall. Nothing is rendered or uploaded by itself.
        prof["autopilot"] = json!({"enabled": true, "auto_download": true, "auto_clip": false, "auto_upload": false, "clip_count": 3, "min_sec": 15, "max_sec": 60, "layout_mode": "full_action", "check_every_hours": 6});
    }
    let mut urls: Vec<String> = prof["autopilot"]["watch_urls"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    if !b.remove.is_empty() {
        urls.retain(|u| *u != b.remove);
    }
    if !b.add.trim().is_empty() {
        match crate::util::validate_remote_media_url(b.add.trim()) {
            Ok(u) if harvester::looks_like_channel(&u) => {
                if !urls.contains(&u) {
                    urls.push(u);
                }
                prof["autopilot"]["enabled"] = json!(true);
                prof["autopilot"]["auto_download"] = json!(true);
            }
            Ok(_) => return fail(StatusCode::BAD_REQUEST, "That's one video. Paste the creator's page, like youtube.com/@name or twitch.tv/name"),
            Err(_) => return fail(StatusCode::BAD_REQUEST, "That doesn't look like a link. Paste the whole thing, starting with https://"),
        }
    }
    if let Some(e) = b.enabled {
        prof["autopilot"]["enabled"] = json!(e);
        if e {
            // Left off by an older version, this would keep the watchlist from ever looking.
            prof["autopilot"]["auto_download"] = json!(true);
        }
    }
    prof["autopilot"]["watch_urls"] = json!(urls);
    if let Err(e) = vault::save_channel_profile(&ch, &prof) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    if !b.add.trim().is_empty() {
        watchlist::tick();
    }
    ok(json!({"ok": true, "wall": wall_state(&ch)}))
}

/// Remove a stream from the wall and delete its downloaded video. Finished clips are kept.
async fn api_delete_vod(AxPath(id): AxPath<String>) -> Response {
    match tokio::task::spawn_blocking(move || harvester::delete_vod(&id)).await {
        Ok(Ok(())) => ok(json!({"ok": true})),
        Ok(Err(e)) => fail(StatusCode::BAD_REQUEST, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct FrameQuery {
    t: f64,
}

static FRAME_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(3));

/// A still from the stream, made on first request and cached.
async fn vod_frame(AxPath(id): AxPath<String>, Query(q): Query<FrameQuery>) -> Response {
    let Some(vod) = db::get_vod(&id) else { return fail(StatusCode::NOT_FOUND, "No such stream") };
    let t = if q.t.is_finite() { q.t.clamp(0.0, vod.duration_sec.max(0.5) - 0.5) } else { 0.0 };
    let dir = harvester::vod_dir(&vod.channel_slug).join("frames").join(&vod.id);
    let file = dir.join(format!("{}.jpg", (t * 10.0) as u64));
    if !file.is_file() {
        let Ok(_permit) = FRAME_SLOTS.acquire().await else { return fail(StatusCode::SERVICE_UNAVAILABLE, "Shutting down") };
        let _ = tokio::fs::create_dir_all(&dir).await;
        let tmp = dir.join(format!("{}.part.jpg", (t * 10.0) as u64));
        let made = crate::util::tokio_cmd("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.1}"), "-i"])
            .arg(&vod.source_path)
            .args(["-frames:v", "1", "-vf", "scale=640:-2", "-q:v", "5"])
            .arg(&tmp)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await;
        if !made.is_ok_and(|o| o.status.success()) || tokio::fs::rename(&tmp, &file).await.is_err() {
            return fail(StatusCode::NOT_FOUND, "No picture at that time");
        }
    }
    match tokio::fs::read(&file).await {
        Ok(b) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=86400")], b).into_response(),
        Err(_) => fail(StatusCode::NOT_FOUND, "No picture"),
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/wall", get(api_wall))
        .route("/api/wall/add", post(api_add))
        .route("/api/wall/judge", post(api_judge))
        .route("/api/wall/resort", post(api_resort))
        .route("/api/wall/make", post(api_make))
        .route("/api/wall/forget", post(api_forget))
        .route("/api/wall/watch", post(api_watch))
        .route("/api/wall/twitch", post(api_twitch))
        .route("/api/wall/like", post(api_like))
        .route("/api/wall/streams/{id}", delete(api_delete_vod))
        .route("/api/wall/streams/{id}/rescan", post(api_rescan))
        .route("/api/wall/streams/{id}/language", post(api_language))
        .route("/api/wall/clips/{id}/redo", post(api_redo))
        .route("/api/wall/jobs/{id}/stop", post(api_stop))
        .route("/media/vod/{id}/frame", get(vod_frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_still_being_made_is_not_offered_again() {
        let v = VodRecord { id: "V".into(), candidates: json!([{"start": 10.0, "end": 30.0}, {"start": 100.0, "end": 130.0}]), ..Default::default() };
        let job = |vod: &str| db::JobRecord { clip_id: "C".into(), payload: json!({"vod": {"vod_id": vod, "start": 10.0, "end": 30.0}}), ..Default::default() };
        let ids = |jobs: &[db::JobRecord]| moments_of(&v, &[], &[], jobs).iter().map(|m| m["clip_id"].clone()).collect::<Vec<_>>();
        assert_eq!(ids(&[job("V")]), vec![json!("C"), Value::Null]);
        assert_eq!(ids(&[job("another stream")]), vec![Value::Null, Value::Null]);
        assert_eq!(ids(&[]), vec![Value::Null, Value::Null], "a failed job brings Make clip back");
    }
}
