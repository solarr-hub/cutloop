//! Posting: one queue on this PC that feeds every service, free or paid.
//!
//! CutLoop owns the calendar, so there is no limit on how much can be lined up. When a service can
//! hold a post for later, it gets it early and posts it even with the PC off. When its own line is
//! full, the post waits here until there's room.
//!
//! * `reminder`    CutLoop's own. At the right time it hands over the video and words; a person taps Post.
//! * `youtube`     Straight from this PC with the user's own Google project.
//! * `buffer`, `zernio`, `uploadpost`, `postiz`, `vidiq`   The user's own account there.
//!
//! Two rules keep this safe: a post counts as posted only once the service says so, and a post is
//! never sent again by itself when it might already have gone out.

use crate::config::load_settings;
use crate::db::{self, ClipRecord, ScheduledPost, SocialAccount};
use crate::{events, publisher, vault};
use axum::extract::{Path as AxPath, Query};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{Local, NaiveDate, TimeZone, Utc};
use rand::RngCore;
use reqwest::{RequestBuilder, multipart};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

struct Service {
    id: &'static str,
    name: &'static str,
    about: &'static str,
    /// `none`, `key`, `login` (sign in on their site) or `google` (own project, then sign in).
    connect: &'static str,
    /// Holds posts for later itself, so the PC can be off when they go out.
    cloud: bool,
    key_page: &'static str,
}

const SERVICES: &[Service] = &[
    Service { id: "reminder", name: "CutLoop reminder", about: "Free, no limit, no account. When it's time, CutLoop gives you the video and the words and you tap Post.", connect: "none", cloud: false, key_page: "" },
    Service { id: "buffer", name: "Buffer", about: "Posts by itself. The free plan holds 10 posts per account at a time, and CutLoop refills it as they go out.", connect: "key", cloud: true, key_page: "https://publish.buffer.com/settings/api" },
    Service { id: "zernio", name: "Zernio", about: "Posts by itself. Zernio says your first 2 accounts are free.", connect: "key", cloud: true, key_page: "https://zernio.com" },
    Service { id: "vidiq", name: "vidIQ", about: "Posts by itself through the accounts you linked in vidIQ.", connect: "login", cloud: true, key_page: "" },
    Service { id: "uploadpost", name: "Upload-Post", about: "Posts by itself. The free plan is 10 uploads a month, without TikTok.", connect: "key", cloud: true, key_page: "https://app.upload-post.com" },
    Service { id: "postiz", name: "Postiz", about: "Posts by itself. Free if you run Postiz on your own computer.", connect: "key", cloud: true, key_page: "https://docs.postiz.com" },
    Service { id: "youtube", name: "YouTube from this PC", about: "Free, no middleman. Needs your own Google project, and YouTube keeps the videos private until Google approves that project.", connect: "google", cloud: true, key_page: "https://console.cloud.google.com/apis/credentials" },
];

fn service(id: &str) -> Option<&'static Service> {
    SERVICES.iter().find(|s| s.id == id)
}

const PLATFORMS: &[(&str, &str)] = &[("youtube", "YouTube"), ("tiktok", "TikTok"), ("instagram", "Instagram")];

/// The three places clips go, whatever a service calls them.
fn platform_of(raw: &str) -> Option<&'static str> {
    let r = raw.to_lowercase();
    PLATFORMS.iter().map(|p| p.0).find(|p| r.contains(p))
}

/// Services that make the person choose TikTok's settings themselves.
fn wants_tiktok_choices(service: &str) -> bool {
    matches!(service, "zernio" | "uploadpost" | "postiz" | "vidiq")
}

const MINUTE: f64 = 60.0;
const HOUR: f64 = 3600.0;
const DAY: f64 = 86_400.0;
/// Older than this when the PC wakes up: ask instead of posting it hours late.
const TOO_LATE: f64 = 6.0 * HOUR;
/// How far ahead posts are handed to a service.
const HAND_OVER_AHEAD: f64 = 30.0 * DAY;
const MAX_TRIES: i64 = 5;
/// How long to leave a service alone after it couldn't be reached.
const OFFLINE_WAIT: f64 = 5.0 * MINUTE;

// ---------------------------------------------------------------------------
// Talking to services
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Fail {
    /// The service has no room right now. Not the post's fault.
    Wait(String),
    /// No connection, so this request never left. Costs nothing to try again.
    Offline(String),
    /// Nothing was sent. Safe to try again.
    Retry(String),
    /// The service wants the person to sign in again. Not the post's fault.
    SignIn(String),
    /// Trying again won't help.
    Stop(String),
    /// The service says clearly that it doesn't have this.
    Gone(String),
    /// It may have gone out. A person has to look.
    Unsure(String),
}
use Fail::{Gone, Offline, Retry, SignIn, Stop, Unsure, Wait};

impl Fail {
    fn text(&self) -> &str {
        match self {
            Wait(m) | Offline(m) | Retry(m) | SignIn(m) | Stop(m) | Gone(m) | Unsure(m) => m,
        }
    }
}

#[derive(Debug, Default)]
struct Sent {
    id: String,
    url: String,
    note: String,
}

pub(crate) fn base(real: &str) -> String {
    let t = load_settings().posting_base_url;
    if t.is_empty() { real.to_string() } else { t.trim_end_matches('/').to_string() }
}

fn http(secs: u64) -> Result<reqwest::Client, Fail> {
    reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(secs)).build().map_err(|e| Stop(e.to_string()))
}

/// The service's own words for what went wrong, short enough to show.
fn said(v: &Value) -> String {
    let t = [&v["error"]["message"], &v["message"], &v["error_description"], &v["error"], &v["detail"], &v["msg"], &v["message"][0], &v["errors"][0]["message"]].into_iter().find_map(|x| x.as_str()).unwrap_or("");
    t.chars().filter(|c| !c.is_control()).take(240).collect()
}

/// Send one request. `creates` marks the call that makes the post: if the answer to that one gets
/// lost, nobody knows whether the post exists.
async fn ask(name: &str, req: RequestBuilder, creates: bool) -> Result<(HeaderMap, Value), Fail> {
    let lost = |m: String| if creates { Unsure(format!("{name} didn't answer, so this may have gone out. Look there before you try again.")) } else { Retry(m) };
    let r = match req.send().await {
        Ok(r) => r,
        Err(e) if e.is_connect() => return Err(Offline(format!("Couldn't reach {name}. Is the internet on?"))),
        Err(e) if e.is_builder() => return Err(Retry(format!("Couldn't reach {name}. Is the internet on?"))),
        Err(_) => return Err(lost(format!("{name} took too long to answer."))),
    };
    let (code, head) = (r.status().as_u16(), r.headers().clone());
    let Ok(raw) = r.text().await else { return Err(lost(format!("{name} stopped in the middle of answering."))) };
    // vidIQ may answer as an event stream: the reply is the last data line.
    let body = raw.lines().rev().find_map(|l| l.strip_prefix("data:")).unwrap_or(&raw);
    let v: Value = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
    let why = said(&v);
    let tail = if why.is_empty() { String::new() } else { format!(" It said: {why}") };
    // Google says no with a 400 or 403 when the day's allowance is gone. There's room again tomorrow.
    // Its own words for this have web code in them, so they stay out of the note.
    let spent = matches!(v["error"]["errors"][0]["reason"].as_str(), Some("quotaExceeded" | "dailyLimitExceeded" | "uploadLimitExceeded" | "rateLimitExceeded" | "userRateLimitExceeded"));
    match code {
        200..=299 => Ok((head, v)),
        400 | 403 if spent => Err(Wait(format!("{name}'s limit is used up for now. CutLoop will send this by itself when there's room."))),
        401 => Err(SignIn(format!("{name} didn't accept your sign-in. Connect it again.{tail}"))),
        402 => Err(Stop(format!("{name} wants a paid plan for this.{tail}"))),
        // A web page saying "not found", or a server that doesn't know the address, says nothing about the post.
        404 if v.is_object() && !why.starts_with("Cannot ") => Err(Gone(format!("{name} refused it (error 404).{tail}"))),
        408 | 500..=599 => Err(lost(format!("{name} is having problems (error {code})."))),
        429 => Err(Wait(format!("{name} is full for now. CutLoop will send this when there's room.{tail}"))),
        _ => Err(Stop(format!("{name} refused it (error {code}).{tail}"))),
    }
}

/// Upload links come from the service, so only ever send a video to a secure address.
fn upload_link(v: &Value) -> Result<String, Fail> {
    let u = v.as_str().unwrap_or("");
    if u.starts_with("https://") || (!load_settings().posting_base_url.is_empty() && u.starts_with("http://127.0.0.1")) { Ok(u.into()) } else { Err(Stop("The service sent back a bad upload address.".into())) }
}

async fn video(clip: &ClipRecord) -> Result<Vec<u8>, Fail> {
    tokio::fs::read(&clip.export_path).await.map_err(|_| Stop("The finished video file is missing. Make the clip again.".into()))
}

fn iso(t: f64) -> String {
    Utc.timestamp_opt(t as i64, 0).single().unwrap_or_else(Utc::now).format("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

/// Everything a service needs to know about one post.
struct Job<'a> {
    post: &'a ScheduledPost,
    clip: &'a ClipRecord,
    creds: Value,
    account: &'a SocialAccount,
    platform: &'static str,
    title: String,
    caption: String,
    /// When it should go out: the chosen time, or in two minutes if that has passed.
    at: f64,
    file: String,
    /// Who can watch it on YouTube: `public`, `unlisted` or `private`.
    privacy: String,
}

impl Job<'_> {
    fn opt(&self, k: &str) -> &str {
        self.post.options[k].as_str().unwrap_or("")
    }
    fn tiktok_comments(&self) -> bool {
        self.post.options["tiktok_comments"].as_bool().unwrap_or(false)
    }
}

/// What the person picked for this post, else what the account says, else the one in Settings.
fn youtube_privacy(p: &ScheduledPost, creds: &Value) -> String {
    pick_privacy(&p.options, creds)
}

fn pick_privacy(options: &Value, creds: &Value) -> String {
    let s = load_settings();
    [options["youtube_privacy"].as_str(), creds["privacy"].as_str(), Some(s.youtube_privacy.as_str())].into_iter().flatten().find(|v| matches!(*v, "public" | "unlisted" | "private")).unwrap_or("private").to_string()
}

fn creds_of(a: &SocialAccount) -> Value {
    serde_json::from_str(&crate::auth::decrypt_secret(&a.credentials_enc).unwrap_or_default()).unwrap_or(Value::Null)
}

const PERSON: &str = "TikTok wants a person to choose who can watch. Use Post it on the clip.";

/// TikTok accounts that only take a post after a person has picked who can watch it.
pub(crate) fn needs_person(a: &SocialAccount) -> bool {
    wants_tiktok_choices(&a.platform) && place(a) == Some("tiktok")
}

/// Where an account posts to.
pub(crate) fn place(a: &SocialAccount) -> Option<&'static str> {
    platform_of(creds_of(a)["service"].as_str().unwrap_or(&a.platform)).or_else(|| platform_of(&a.external_id))
}

fn secret(service: &str, creds: &Value) -> String {
    if let Some(k) = creds["access_token"].as_str().filter(|k| !k.trim().is_empty()) {
        return k.trim().to_string();
    }
    if let Some(k) = db::post_service(service).and_then(|v| v["key"].as_str().map(String::from)) {
        return k;
    }
    let s = load_settings();
    match service {
        "buffer" => s.buffer_access_token.trim().to_string(),
        "zernio" => s.zernio_api_key.trim().to_string(),
        _ => String::new(),
    }
}

// --- Buffer ---

async fn buffer_gql(key: &str, query: &str, vars: Value, creates: bool) -> Result<Value, Fail> {
    let (_, v) = ask("Buffer", http(60)?.post(base("https://api.buffer.com")).bearer_auth(key).json(&json!({"query": query, "variables": vars})), creates).await?;
    if let Some(e) = v["errors"].get(0) {
        let m = said(&v);
        return Err(match e["extensions"]["code"].as_str().unwrap_or("") {
            "RATE_LIMIT_EXCEEDED" => Wait("Buffer asked CutLoop to slow down. It'll try again soon.".into()),
            "UNAUTHORIZED" | "UNAUTHENTICATED" => SignIn("Buffer didn't accept your key. Connect it again.".into()),
            "NOT_FOUND" => Gone(format!("Buffer refused it. It said: {m}")),
            // Trouble on their side isn't a no: the post may have been made first.
            "" | "UNEXPECTED" | "INTERNAL_ERROR" | "INTERNAL_SERVER_ERROR" | "DOWNSTREAM_SERVICE_ERROR" | "SERVICE_UNAVAILABLE" | "TIMEOUT" if creates => Unsure(format!("Buffer had a problem, so this may have gone out. Look there before you try again. It said: {m}")),
            _ => Stop(format!("Buffer refused it. It said: {m}")),
        });
    }
    Ok(v["data"].clone())
}

/// Where the parts of a big video go. The key goes along, so it has to be the same secure place.
fn parts_address(start: &str, loc: &str) -> Result<reqwest::Url, Fail> {
    let bad = |_| Retry("Buffer didn't start the upload.".into());
    let from = reqwest::Url::parse(start).map_err(bad)?;
    let url = from.join(loc).map_err(bad)?;
    if url.origin() == from.origin() { Ok(url) } else { Err(Stop("Buffer sent back a bad upload address.".into())) }
}

/// Buffer takes the file itself: one request up to 100 MB, in parts above that.
async fn buffer_upload(key: &str, org: &str, name: &str, bytes: Vec<u8>) -> Result<String, Fail> {
    const PART: usize = 48 << 20;
    let start = format!("{}/uploads", base("https://uploads.buffer.com"));
    let c = http(900)?;
    let whole = bytes.len() <= 95 << 20;
    let first = c.post(&start).bearer_auth(key).header("Tus-Resumable", "1.0.0").header("Upload-Length", bytes.len()).header("Upload-Metadata", format!("filename {},organizationId {}", STANDARD.encode(name), STANDARD.encode(org)));
    let map = |e: Fail| match e {
        Stop(m) if m.contains("error 403") => Stop("Your Buffer key can't upload videos. Make a new key in Buffer with uploading (assets) turned on, then connect again.".into()),
        e => e,
    };
    let v = if whole {
        ask("Buffer", first.header("Content-Type", "application/offset+octet-stream").body(bytes), false).await.map_err(map)?.1
    } else {
        let (h, _) = ask("Buffer", first, false).await.map_err(map)?;
        let loc = h.get("location").and_then(|l| l.to_str().ok()).unwrap_or("");
        let url = parts_address(&start, loc)?;
        let (mut at, mut last) = (0, Value::Null);
        for part in bytes.chunks(PART) {
            last = ask("Buffer", c.patch(url.clone()).bearer_auth(key).header("Tus-Resumable", "1.0.0").header("Upload-Offset", at).header("Content-Type", "application/offset+octet-stream").body(part.to_vec()), false).await?.1;
            at += part.len();
        }
        last
    };
    v["id"].as_str().map(String::from).ok_or_else(|| Retry("Buffer didn't keep the video.".into()))
}

fn buffer_input(j: &Job, asset: &str) -> Value {
    let mut i = json!({
        "channelId": j.account.external_id, "text": j.caption, "mode": "customScheduled", "dueAt": iso(j.at),
        "schedulingType": if j.creds["remind_only"] == true { "notification" } else { "automatic" },
        "assets": [{"video": {"id": asset}}],
    });
    match j.platform {
        "youtube" => i["metadata"] = json!({"youtube": {"title": j.title, "categoryId": "24", "privacy": j.privacy, "type": "short", "madeForKids": false}}),
        "instagram" => i["metadata"] = json!({"instagram": {"type": "reel", "shouldShareToFeed": true}}),
        _ => {}
    }
    i
}

async fn buffer_send(j: &Job<'_>, key: &str) -> Result<Sent, Fail> {
    let org = match j.creds["organization_id"].as_str().filter(|o| !o.is_empty() && *o != "legacy") {
        Some(o) => o.to_string(),
        None => buffer_gql(key, "query { account { organizations { id } } }", json!({}), false).await?["account"]["organizations"][0]["id"].as_str().unwrap_or("").to_string(),
    };
    // While it waits for a spot, use the video already sent instead of sending it over and over.
    let sent_at = j.post.options["buffer_asset_at"].as_f64().unwrap_or(0.0);
    let asset = match j.post.options["buffer_asset"].as_str().filter(|_| db::now_f64() - sent_at < 6.0 * HOUR) {
        Some(a) => a.to_string(),
        None => {
            let a = buffer_upload(key, &org, &j.file, video(j.clip).await?).await?;
            let mut o = j.post.options.clone();
            o["buffer_asset"] = json!(a);
            o["buffer_asset_at"] = json!(db::now_f64());
            db::set_post_options(&j.post.id, &o);
            a
        }
    };
    let q = "mutation CreatePost($input: CreatePostInput!) { createPost(input: $input) { __typename ... on PostActionSuccess { post { id } } ... on MutationError { message } } }";
    let r = buffer_gql(key, q, json!({"input": buffer_input(j, &asset)}), true).await?["createPost"].clone();
    if let Some(id) = r["post"]["id"].as_str() {
        return Ok(Sent { id: id.into(), note: if j.creds["remind_only"] == true { "Buffer can't post to this kind of Instagram account, so its phone app will remind you.".into() } else { String::new() }, ..Default::default() });
    }
    let m = said(&r);
    Err(match r["__typename"].as_str() {
        Some("LimitReachedError") => Wait(format!("Buffer's line is full. CutLoop will send this when a spot opens. It said: {m}")),
        Some(t) if !matches!(t, "PostActionSuccess" | "UnexpectedError") => Stop(format!("Buffer refused it. It said: {m}")),
        _ => Unsure("Buffer answered strangely. Look there before you try again.".into()),
    })
}

// --- Zernio ---

fn zernio_body(j: &Job, media: &str) -> Value {
    let options = match j.platform {
        "youtube" => json!({"title": j.title, "visibility": j.privacy, "madeForKids": false}),
        "tiktok" => json!({"privacyLevel": j.opt("tiktok_privacy"), "allowComment": j.tiktok_comments(), "allowDuet": false, "allowStitch": false, "contentPreviewConfirmed": true, "expressConsentGiven": true}),
        _ => json!({}),
    };
    json!({"content": j.caption, "scheduledFor": iso(j.at), "mediaItems": [{"type": "video", "url": media}], "platforms": [{"platform": j.platform, "accountId": j.account.external_id, "platformOptions": options}]})
}

async fn zernio_send(j: &Job<'_>, key: &str) -> Result<Sent, Fail> {
    let api = base("https://api.zernio.com/v2");
    let c = http(900)?;
    // The same key with the same body can't post twice, so the exact body is kept for a retry.
    let body = if j.post.options["zernio_body"].is_object() {
        j.post.options["zernio_body"].clone()
    } else {
        let bytes = video(j.clip).await?;
        let (_, up) = ask("Zernio", c.post(format!("{api}/media/uploads")).bearer_auth(key).header("Idempotency-Key", uuid::Uuid::new_v4().to_string()).json(&json!({"filename": j.file, "contentType": "video/mp4"})), false).await?;
        ask("Zernio", c.put(upload_link(&up["uploadUrl"])?).header("Content-Type", "video/mp4").body(bytes), false).await?;
        let id = up["id"].as_str().or_else(|| up["uploadId"].as_str()).ok_or_else(|| Retry("Zernio didn't start the upload.".into()))?;
        let (_, done) = ask("Zernio", c.post(format!("{api}/media/uploads/{}/complete", seg(id)?)).bearer_auth(key), false).await?;
        let b = zernio_body(j, done["url"].as_str().ok_or_else(|| Retry("Zernio didn't keep the video.".into()))?);
        let mut o = j.post.options.clone();
        o["zernio_body"] = b.clone();
        db::set_post_options(&j.post.id, &o);
        b
    };
    let made = ask("Zernio", c.post(format!("{api}/posts")).bearer_auth(key).header("Idempotency-Key", format!("cutloop-{}", j.post.id)).json(&body), false).await;
    if matches!(made, Err(Retry(_))) {
        // The answer got lost, so the post may exist. The key makes a few more tries safe, not days of them.
        if let Some(mut p) = db::get_scheduled_post(&j.post.id) {
            p.options["create_lost"] = json!(true);
            db::set_post_options(&p.id, &p.options);
        }
    }
    let (_, v) = made?;
    v["id"].as_str().map(|id| Sent { id: id.into(), ..Default::default() }).ok_or_else(|| Unsure("Zernio answered strangely. Look there before you try again.".into()))
}

/// Ids come from outside; keep them from changing the address they're put into.
fn seg(id: &str) -> Result<&str, Fail> {
    if !id.is_empty() && id.len() <= 120 && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !id.contains("..") { Ok(id) } else { Err(Stop("The service sent back a strange id.".into())) }
}

// --- Upload-Post ---

async fn uploadpost_send(j: &Job<'_>, key: &str) -> Result<Sent, Fail> {
    let user = j.creds["profile"].as_str().unwrap_or("").to_string();
    let part = multipart::Part::bytes(video(j.clip).await?).file_name(j.file.clone()).mime_str("video/mp4").map_err(|e| Stop(e.to_string()))?;
    let mut f = multipart::Form::new().text("user", user).text("platform[]", j.platform).text("scheduled_date", iso(j.at)).text("async_upload", "true").part("video", part);
    f = match j.platform {
        "youtube" => f.text("title", j.title.clone()).text("description", j.caption.clone()).text("privacyStatus", j.privacy.clone()),
        "tiktok" => f.text("title", j.caption.clone()).text("privacy_level", j.opt("tiktok_privacy").to_string()).text("disable_comment", (!j.tiktok_comments()).to_string()),
        _ => f.text("title", j.caption.clone()),
    };
    // The form changes between tries (its time moves on), so the key alone may not stop a second
    // post. A lost answer is for a person to look at.
    let (_, v) = ask("Upload-Post", http(900)?.post(format!("{}/upload", base("https://api.upload-post.com/api"))).header("Authorization", format!("Apikey {key}")).header("Idempotency-Key", format!("cutloop-{}", j.post.id)).multipart(f), true).await?;
    if v["success"] == false {
        return Err(Stop(format!("Upload-Post refused it. It said: {}", said(&v))));
    }
    v["job_id"].as_str().map(|id| Sent { id: id.into(), ..Default::default() }).ok_or_else(|| Unsure("Upload-Post answered strangely. Look there before you try again.".into()))
}

// --- Postiz ---

fn postiz_api() -> Result<String, Fail> {
    let u = db::post_service("postiz").and_then(|v| v["url"].as_str().map(String::from)).unwrap_or_default();
    Ok(base(if u.is_empty() { "https://api.postiz.com/public/v1" } else { &u }))
}

fn postiz_body(j: &Job, media: &Value) -> Value {
    let settings = match j.platform {
        "youtube" => json!({"__type": "youtube", "title": j.title, "type": j.privacy, "selfDeclaredMadeForKids": "no", "tags": []}),
        "tiktok" => json!({"__type": "tiktok", "privacy_level": j.opt("tiktok_privacy"), "duet": false, "stitch": false, "comment": j.tiktok_comments(), "autoAddMusic": "no", "brand_content_toggle": false, "brand_organic_toggle": false, "content_posting_method": "DIRECT_POST"}),
        _ => json!({"__type": j.creds["kind"].as_str().unwrap_or("instagram"), "post_type": "post"}),
    };
    json!({"type": "schedule", "date": iso(j.at), "shortLink": false, "tags": [], "posts": [{"integration": {"id": j.account.external_id}, "value": [{"content": j.caption, "image": [{"id": media["id"], "path": media["path"]}]}], "settings": settings}]})
}

async fn postiz_send(j: &Job<'_>, key: &str) -> Result<Sent, Fail> {
    let (api, c) = (postiz_api()?, http(900)?);
    let part = multipart::Part::bytes(video(j.clip).await?).file_name(j.file.clone()).mime_str("video/mp4").map_err(|e| Stop(e.to_string()))?;
    let (_, m) = ask("Postiz", c.post(format!("{api}/upload")).header("Authorization", key).multipart(multipart::Form::new().part("file", part)), false).await?;
    if m["id"].as_str().is_none() {
        return Err(Retry("Postiz didn't keep the video.".into()));
    }
    let (_, v) = ask("Postiz", c.post(format!("{api}/posts")).header("Authorization", key).json(&postiz_body(j, &m)), true).await?;
    v[0]["postId"].as_str().map(|id| Sent { id: id.into(), ..Default::default() }).ok_or_else(|| Unsure("Postiz answered strangely. Look there before you try again.".into()))
}

// --- vidIQ (its public app connection, MCP over HTTP) ---

const VIDIQ: &str = "https://mcp.vidiq.com/mcp";

struct Vidiq {
    http: reqwest::Client,
    token: String,
    session: String,
}

impl Vidiq {
    async fn open() -> Result<Self, Fail> {
        let mut s = Vidiq { http: http(120)?, token: login_token("vidiq").await?, session: String::new() };
        let (h, _) = s.rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "CutLoop", "version": env!("CARGO_PKG_VERSION")}}}), false).await?;
        s.session = h.get("mcp-session-id").and_then(|v| v.to_str().ok()).unwrap_or("").into();
        s.rpc(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), false).await?;
        Ok(s)
    }

    async fn rpc(&self, body: Value, creates: bool) -> Result<(HeaderMap, Value), Fail> {
        let mut r = self.http.post(base(VIDIQ)).bearer_auth(&self.token).header("Accept", "application/json, text/event-stream").header("MCP-Protocol-Version", "2025-06-18").json(&body);
        if !self.session.is_empty() {
            r = r.header("Mcp-Session-Id", &self.session);
        }
        ask("vidIQ", r, creates).await
    }

    async fn tool(&self, name: &str, args: Value, creates: bool) -> Result<Value, Fail> {
        let (_, v) = self.rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": args}}), creates).await?;
        let r = &v["result"];
        let text = r["content"][0]["text"].as_str().unwrap_or("");
        if r["isError"] == true || v["error"].is_object() {
            let inner: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            let m = [said(&inner), said(&v), text.chars().take(240).collect()].into_iter().find(|m| !m.is_empty()).unwrap_or_default();
            return Err(Stop(format!("vidIQ refused it. It said: {m}")));
        }
        if r["structuredContent"].is_object() { Ok(r["structuredContent"].clone()) } else { serde_json::from_str(text).map_err(|_| if creates { Unsure("vidIQ answered strangely. Look there before you try again.".into()) } else { Retry("vidIQ answered strangely.".into()) }) }
    }
}

/// vidIQ hands out its upload address inside a ready-made script. Only the address is read; the
/// script itself is never run.
fn vidiq_upload_link(command: &str) -> Option<Value> {
    command.split('\'').filter(|p| p.len() > 60).filter_map(|p| STANDARD.decode(p).ok()).filter_map(|b| serde_json::from_slice::<Value>(&b).ok()).find_map(|v| v["startUrl"].as_str().map(|u| json!(u)))
}

fn vidiq_destination(j: &Job) -> Value {
    let mut d = json!({"platform": j.platform.to_uppercase(), "platformAccountId": j.account.external_id, "publishAt": iso(j.at), "text": j.caption, "allowDeferral": true});
    match j.platform {
        "youtube" => {
            d["title"] = json!(j.title);
            d["privacyStatus"] = json!(j.privacy);
        }
        "tiktok" => {
            d["privacyLevel"] = json!(j.opt("tiktok_privacy"));
            d["allowComment"] = json!(j.tiktok_comments());
            d["musicUsageConfirmed"] = json!(j.post.options["tiktok_music"] == true);
        }
        _ => {}
    }
    d
}

/// First explanation found anywhere in a reply.
fn reason_in(v: &Value) -> Option<String> {
    match v {
        Value::Object(m) => ["reason", "message", "refusalReason", "error"].iter().filter_map(|k| m.get(*k)).find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(|s| s.chars().take(240).collect())).or_else(|| m.values().find_map(reason_in)),
        Value::Array(a) => a.iter().find_map(reason_in),
        _ => None,
    }
}

async fn vidiq_send(j: &Job<'_>) -> Result<Sent, Fail> {
    let v = Vidiq::open().await?;
    let bytes = video(j.clip).await?;
    let slot = v.tool("vidiq_video_upload", json!({"localFile": {"path": j.file, "sizeBytes": bytes.len(), "contentType": "video/mp4"}, "title": j.title}), false).await?;
    let up = slot["uploadId"].as_str().unwrap_or("").to_string();
    let start = upload_link(&vidiq_upload_link(slot["command"].as_str().unwrap_or("")).unwrap_or(Value::Null))?;
    let c = http(900)?;
    let (h, _) = ask("vidIQ", c.post(start).header("x-goog-resumable", "start").header("x-upload-content-type", "video/mp4").header("x-upload-content-length", bytes.len()).header("Content-Length", 0), false).await?;
    let to = upload_link(&h.get("location").and_then(|l| l.to_str().ok()).map_or(Value::Null, |l| json!(l)))?;
    ask("vidIQ", c.put(to).header("Content-Type", "video/mp4").body(bytes), false).await?;
    let mut ready = false;
    for wait in [0, 2, 4, 8, 15, 30, 30, 30] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if v.tool("vidiq_video_upload", json!({"uploadId": up}), false).await?["status"] == "ready" {
            ready = true;
            break;
        }
    }
    if !ready {
        return Err(Retry("vidIQ is still working on the video.".into()));
    }
    let d = v.tool("vidiq_social_post_draft_create", json!({"destinations": [vidiq_destination(j)], "media": [{"type": "video", "id": up}]}), false).await?;
    let (Some(id), Some(rev)) = (d["postId"].as_str(), d["revision"].as_str()) else { return Err(Stop(format!("vidIQ refused it. It said: {}", reason_in(&d).unwrap_or_else(|| "nothing".into())))) };
    if d["ready"] == false {
        return Err(Stop(format!("vidIQ refused it. It said: {}", reason_in(&d["destinations"]).unwrap_or_else(|| "it isn't ready to post".into()))));
    }
    v.tool("vidiq_social_post_publish", json!({"postId": id, "revision": rev}), true).await?;
    Ok(Sent { id: id.into(), ..Default::default() })
}

// --- YouTube, straight from this PC ---

async fn google_token(refresh: &str, creds: &Value) -> Result<String, Fail> {
    let own = db::post_service("youtube").unwrap_or(Value::Null);
    let s = load_settings();
    let pick = |k: &str, env: &str| [creds[k].as_str(), own[k].as_str(), Some(env)].into_iter().flatten().find(|v| !v.is_empty()).unwrap_or("").to_string();
    let form = [("client_id", pick("client_id", &s.youtube_client_id)), ("client_secret", pick("client_secret", &s.youtube_client_secret)), ("refresh_token", refresh.to_string()), ("grant_type", "refresh_token".into())];
    match ask("Google", http(30)?.post(format!("{}/token", base("https://oauth2.googleapis.com"))).form(&form), false).await {
        Ok((_, v)) => v["access_token"].as_str().map(String::from).ok_or_else(|| SignIn("Google signed CutLoop out. Connect YouTube again.".into())),
        Err(Stop(_) | SignIn(_) | Gone(_)) => Err(SignIn("Google signed CutLoop out. Connect YouTube again.".into())),
        Err(e) => Err(e),
    }
}

/// Everything an account signs in with right now, to tell whether that has changed.
fn sign_in(account: &str) -> Option<(String, String, Option<Value>)> {
    let a = db::get_social_account(account)?;
    let creds = creds_of(&a);
    Some((secret(&a.platform, &creds), refresh_of(&a, &creds), db::post_service(&a.platform)))
}

/// The service said no to this sign-in. Holds the account's line, unless somebody connected it again
/// in the meantime: then the no was for the old one. Returns whether it's held.
fn signed_out(account: &str, used: &Option<(String, String, Option<Value>)>) -> bool {
    let same = sign_in(account) == *used;
    if same {
        db::set_needs_signin(account);
    }
    same
}

fn refresh_of(a: &SocialAccount, creds: &Value) -> String {
    let r = crate::auth::decrypt_secret(&a.refresh_token_enc).unwrap_or_default();
    if r.is_empty() { creds["refresh_token"].as_str().unwrap_or("").to_string() } else { r }
}

fn youtube_meta(j: &Job, now: f64) -> Value {
    let tags: Vec<&str> = j.caption.split_whitespace().filter_map(|w| w.strip_prefix('#')).filter(|t| !t.is_empty()).take(15).collect();
    let mut status = json!({"privacyStatus": j.privacy, "selfDeclaredMadeForKids": false});
    // YouTube holds it as private and flips it itself, so the PC can be off. If the time passes
    // while the video is still uploading, YouTube makes it public right away.
    if j.privacy == "public" && j.post.scheduled_for > now {
        status["privacyStatus"] = json!("private");
        status["publishAt"] = json!(iso(j.post.scheduled_for));
    }
    json!({"snippet": {"title": j.title, "description": j.caption, "tags": tags, "categoryId": "24"}, "status": status})
}

async fn youtube_send(j: &Job<'_>) -> Result<Sent, Fail> {
    let token = google_token(&refresh_of(j.account, &j.creds), &j.creds).await?;
    let (bytes, c) = (video(j.clip).await?, http(900)?);
    // Kept, so the check afterwards knows what to expect even if Settings change in between.
    let mut o = j.post.options.clone();
    o["sent_privacy"] = json!(j.privacy);
    db::set_post_options(&j.post.id, &o);
    let (h, _) = ask("YouTube", c.post(format!("{}/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status", base("https://www.googleapis.com"))).bearer_auth(&token).header("X-Upload-Content-Length", bytes.len()).header("X-Upload-Content-Type", "video/mp4").json(&youtube_meta(j, db::now_f64())), false).await?;
    let to = upload_link(&h.get("location").and_then(|l| l.to_str().ok()).map_or(Value::Null, |l| json!(l)))?;
    let (_, v) = ask("YouTube", c.put(to).header("Content-Type", "video/mp4").body(bytes), true).await?;
    let id = v["id"].as_str().ok_or_else(|| Unsure("YouTube answered strangely. Look in YouTube Studio before you try again.".into()))?;
    Ok(Sent { id: id.into(), url: format!("https://www.youtube.com/shorts/{id}"), note: String::new() })
}

// ---------------------------------------------------------------------------
// The queue
// ---------------------------------------------------------------------------

async fn hand_over(p: &ScheduledPost, acc: &SocialAccount, clip: &ClipRecord) -> Result<Sent, Fail> {
    let creds = creds_of(acc);
    let platform = platform_of(creds["service"].as_str().unwrap_or(&acc.platform)).unwrap_or("tiktok");
    let (title, caption) = words(p, clip, platform);
    let j = Job { post: p, clip, account: acc, platform, title, caption, at: p.scheduled_for.max(db::now_f64() + 2.0 * MINUTE), file: format!("{}.mp4", clip.id), privacy: youtube_privacy(p, &creds), creds };
    if platform == "tiktok" && wants_tiktok_choices(&acc.platform) && j.opt("tiktok_privacy").is_empty() {
        return Err(Stop(PERSON.into()));
    }
    let key = secret(&acc.platform, &j.creds);
    if matches!(acc.platform.as_str(), "buffer" | "zernio" | "uploadpost" | "postiz") && key.is_empty() {
        return Err(SignIn(format!("{} isn't connected any more. Connect it again.", service(&acc.platform).map_or("It", |s| s.name))));
    }
    match acc.platform.as_str() {
        "buffer" => buffer_send(&j, &key).await,
        "zernio" => zernio_send(&j, &key).await,
        "uploadpost" => uploadpost_send(&j, &key).await,
        "postiz" => postiz_send(&j, &key).await,
        "vidiq" => vidiq_send(&j).await,
        _ => youtube_send(&j).await,
    }
}

/// Title and caption for one post: what the person typed, else the clip's saved package.
fn words(p: &ScheduledPost, clip: &ClipRecord, platform: &str) -> (String, String) {
    words_from(&p.options, &db::get_package(&clip.id).unwrap_or(Value::Null), clip, platform)
}

/// What a post nobody typed anything for would look like. Sends and saves nothing.
pub(crate) fn preview(acc: &SocialAccount, clip: &ClipRecord, pack: &Value) -> Value {
    let to = place(acc).unwrap_or("");
    let (title, caption) = words_from(&Value::Null, pack, clip, to);
    let mut v = json!({"dry_run": true, "driver": acc.platform, "service": service(&acc.platform).map_or("Studio", |s| s.name), "title": title, "caption": caption});
    if to == "youtube" {
        v["privacy"] = json!(pick_privacy(&Value::Null, &creds_of(acc)));
    }
    v
}

fn words_from(typed: &Value, pack: &Value, clip: &ClipRecord, platform: &str) -> (String, String) {
    let k = match platform {
        "youtube" => "youtube_shorts",
        "instagram" => "instagram_reels",
        _ => "tiktok",
    };
    let pick = |typed: &Value, saved: &Value, other: &str| typed.as_str().or_else(|| saved.as_str().filter(|s| !s.is_empty())).unwrap_or(other).trim().to_string();
    let title = pick(&typed["title"], &pack["platforms"][k]["title"], crate::titles::without_time(&clip.title));
    let caption = pick(&typed["caption"], &pack["platforms"][k]["caption"], &title);
    (publisher::truncate_words(&publisher::no_brackets(&title), 100), if platform == "youtube" { publisher::no_brackets(&caption) } else { caption })
}

/// What people call the service an account is reached through.
fn name_of(acc: &SocialAccount) -> &'static str {
    service(&acc.platform).map_or("the service", |s| s.name)
}

/// Some services tidy up after posting, so "not found" doesn't say it never went out.
fn may_be_out(acc: &SocialAccount) -> String {
    format!("{} doesn't have this any more, so CutLoop can't tell whether it went out. Look there before you try again.", name_of(acc))
}

fn is_cloud(acc: &SocialAccount) -> bool {
    // A YouTube account typed in with only a short-lived token keeps using the old direct upload.
    service(&acc.platform).is_some_and(|s| s.cloud) && (acc.platform != "youtube" || !refresh_of(acc, &creds_of(acc)).is_empty())
}

fn tell(p: &ScheduledPost, status: &str) {
    events::publish("posting", json!({"id": p.id, "clip_id": p.clip_id, "status": status}));
}

fn settle(p: &ScheduledPost, status: &str, tries: i64, note: &str, sent: &Sent) {
    db::update_scheduled_post(&p.id, status, tries, note, &sent.id, &sent.url, None);
    tell(p, status);
}

/// Services that couldn't be reached, and when to try each again. Their posts stay as they are, so
/// whether one is late still goes by its own time.
static UNREACHED: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Default::default);

fn unreached(service: &str, now: f64) -> bool {
    // A longer wait than CutLoop ever sets means the PC's clock was changed.
    UNREACHED.lock().unwrap_or_else(|e| e.into_inner()).get(service).is_some_and(|t| (0.0..=OFFLINE_WAIT).contains(&(t - now)))
}

/// Something answered, or a person is asking now: don't wait any longer.
fn reached(service: &str) {
    UNREACHED.lock().unwrap_or_else(|e| e.into_inner()).remove(service);
}

static WORKING: LazyLock<tokio::sync::Mutex<bool>> = LazyLock::new(|| tokio::sync::Mutex::new(false));

/// Look at the queue now, in the background. Only one pass runs at a time.
pub fn kick() {
    tokio::spawn(async {
        run_queue(db::now_f64()).await;
    });
}

fn thrown_away(clip_id: &str) -> bool {
    db::get_clip(clip_id).is_some_and(|c| c.status == "trashed")
}

/// Reminders send nothing, so they come up on time even while a long upload is going.
fn ring_reminders(now: f64) {
    for p in db::scheduled_posts_in(&["scheduled"]).into_iter().filter(|p| p.platform == "reminder" && p.scheduled_for <= now) {
        let on = db::get_social_account(&p.account_id).is_some_and(|a| a.enabled);
        let there = db::get_clip(&p.clip_id).is_some_and(|c| c.status != "trashed" && std::path::Path::new(&c.export_path).is_file());
        if on && there && db::claim_post(&p.id, "ready", p.attempts) {
            tell(&p, "ready");
        }
    }
}

/// `start` is the time the pass begins at.
pub async fn run_queue(start: f64) {
    ring_reminders(start);
    let Ok(mut recovered) = WORKING.try_lock() else { return };
    if !*recovered {
        *recovered = true;
        for p in db::scheduled_posts_in(&["posting"]) {
            settle(&p, "failed", p.attempts, "CutLoop closed while sending this, so it may have gone out. Look there before you try again.", &Sent::default());
        }
    }
    // One upload can take minutes, so look at the clock and the whole line again after each one.
    // A post gets one try per pass.
    let began = std::time::Instant::now();
    let time = || start + began.elapsed().as_secs_f64();
    let mut tried = Vec::new();
    while send_next(time(), &mut tried).await {}
    check_handed(time()).await;
}

/// Send the soonest post that can go now. False when there's nothing left to send.
async fn send_next(now: f64, tried: &mut Vec<String>) -> bool {
    let flags = db::account_flags();
    for p in db::scheduled_posts_in(&["scheduled"]) {
        if p.next_try > now || tried.contains(&p.id) {
            continue;
        }
        let Some(acc) = db::get_social_account(&p.account_id) else {
            // Connecting it again picks this up, so there's no hurry before it's due.
            if p.scheduled_for <= now {
                settle(&p, "failed", p.attempts, "That account isn't connected any more.", &Sent::default());
            }
            continue;
        };
        let cloud = is_cloud(&acc);
        if !acc.enabled || p.scheduled_for > now + if cloud { HAND_OVER_AHEAD } else { 0.0 } {
            continue;
        }
        if thrown_away(&p.clip_id) {
            settle(&p, "failed", p.attempts, "You threw this clip away, so it wasn't posted.", &Sent::default());
            continue;
        }
        let clip = db::get_clip(&p.clip_id).filter(|c| std::path::Path::new(&c.export_path).is_file());
        let Some(clip) = clip else {
            settle(&p, "failed", p.attempts, "The finished video is gone.", &Sent::default());
            continue;
        };
        if acc.platform == "reminder" {
            continue; // ring_reminders looks after these
        }
        // Waiting for a spot doesn't make it late; the PC being off or cut off does.
        let signed_out = cloud && flags.get(&acc.id).is_some_and(|f| f.needs_signin);
        if now - p.scheduled_for.max(p.next_try) > TOO_LATE {
            let why = if signed_out { format!("CutLoop was signed out of {} when this was due. Connect it again, then pick a new time or post it now.", name_of(&acc)) } else { "CutLoop was closed or couldn't get through when this was due. Pick a new time, or post it now.".into() };
            settle(&p, "failed", p.attempts, &why, &Sent::default());
            continue;
        }
        if signed_out || (cloud && unreached(&acc.platform, now)) {
            continue;
        }
        tried.push(p.id.clone());
        if cloud { send_cloud(&p, &acc, &clip, now).await } else { send_direct(&p, &acc, &clip, now).await }
        return true;
    }
    false
}

fn try_later(p: &ScheduledPost, tries: i64, note: &str, at: f64) {
    db::update_scheduled_post(&p.id, "scheduled", tries, note, "", "", None);
    db::set_post_next_try(&p.id, at);
    tell(p, "scheduled");
}

/// Mark a post as being sent. Unless that is saved, nothing may go out: it was just cancelled, or
/// the disk is full and the queue would send it again and again.
fn claim(p: &ScheduledPost, tries: i64) -> bool {
    let ok = db::claim_post(&p.id, "posting", tries);
    if ok {
        tell(p, "posting");
    } else {
        tracing::warn!(post = %p.id, "not sent: it was cancelled or couldn't be marked as being sent");
    }
    ok
}

/// Remember which version of the clip goes out, so the page can say when there's a newer one.
fn note_version(p: &ScheduledPost, clip: &ClipRecord) -> ScheduledPost {
    let mut p = p.clone();
    // Zernio gets the exact same request again, with the video it was first made with.
    if p.options["zernio_body"].is_object() || p.options["clip_version"] == clip.version {
        return p;
    }
    if let Some(o) = p.options.as_object_mut() {
        // This upload was the older version.
        o.remove("buffer_asset");
        o.remove("buffer_asset_at");
    }
    p.options["clip_version"] = json!(clip.version);
    db::set_post_options(&p.id, &p.options);
    p
}

/// Did the service get an older version of the clip than the one there is now?
fn older_version(p: &ScheduledPost, clip: Option<&ClipRecord>) -> bool {
    matches!(p.status.as_str(), "posting" | "handed" | "posted" | "unknown") && clip.zip(p.options["clip_version"].as_i64()).is_some_and(|(c, sent)| sent < c.version)
}

async fn send_cloud(p: &ScheduledPost, acc: &SocialAccount, clip: &ClipRecord, now: f64) {
    let n = p.attempts + 1;
    if !claim(p, n) {
        return;
    }
    let p = &note_version(p, clip);
    let used = sign_in(&acc.id);
    let out = hand_over(p, acc, clip).await;
    let log = |ok: bool, v: Value| db::log_publication(&clip.id, &acc.platform, &format!("account:{}", acc.account_name), if ok { "ok" } else { "failed" }, &v);
    // Did an earlier answer, or this one, get lost? Then the post may exist, and waiting for days isn't safe.
    let lost = db::get_scheduled_post(&p.id).is_some_and(|x| x.options["create_lost"] == true);
    if !matches!(out, Err(Offline(_))) {
        reached(&acc.platform);
    }
    match out {
        Ok(s) => {
            settle(p, "handed", n, &s.note, &s);
            db::set_post_next_try(&p.id, p.scheduled_for.max(now + 2.0 * MINUTE) + 3.0 * MINUTE);
            log(true, json!({"id": s.id}));
            // Thrown away during the upload: nothing could stop it then, so take it back now.
            if thrown_away(&clip.id)
                && let Err(m) = cancel(&p.id).await
            {
                settle(p, "handed", n, &format!("You threw this clip away while it was being sent. {m}"), &s);
            }
        }
        Err(Offline(m)) if !lost => {
            UNREACHED.lock().unwrap_or_else(|e| e.into_inner()).insert(acc.platform.clone(), now + OFFLINE_WAIT);
            try_later(p, p.attempts, &format!("{m} CutLoop keeps trying."), p.next_try);
        }
        Err(SignIn(m)) if !lost => {
            // The rest of this account's line would only hear the same.
            let held = signed_out(&acc.id, &used);
            try_later(p, p.attempts, if held { &m } else { "" }, p.next_try);
        }
        Err(Wait(m)) if !lost => {
            // Room opens when one of our own goes out. Everything else for this account waits too,
            // so a full service isn't asked again for every post in line.
            let opens = db::scheduled_posts_in(&["handed"]).iter().filter(|x| x.account_id == acc.id && x.scheduled_for > now).map(|x| x.scheduled_for + 5.0 * MINUTE).fold(f64::MAX, f64::min);
            let at = if opens == f64::MAX { now + HOUR } else { opens.clamp(now + 30.0 * MINUTE, now + 12.0 * HOUR) };
            for x in db::scheduled_posts_in(&["scheduled"]).iter().filter(|x| x.account_id == acc.id && x.id != p.id) {
                try_later(x, x.attempts, &m, x.next_try.max(at));
            }
            try_later(p, p.attempts, &m, at);
        }
        Err(Retry(m) | Offline(m) | Wait(m)) if n < MAX_TRIES => try_later(p, n, &m, now + 2.0 * MINUTE * f64::from(1 << n.min(6) as u32)),
        Err(e) => {
            let look = if lost && !matches!(e, Unsure(_)) { " Look there before you try again." } else { "" };
            settle(p, "failed", n, &format!("{}{look}", e.text()), &Sent::default());
            log(false, json!({"error": e.text()}));
        }
    }
}

/// Set one thing in a saved package, whatever shape it was saved in.
fn put_words(pkg: &mut Value, platform: &str, k: &str, v: Value) {
    let mut at = pkg;
    for step in ["platforms", platform] {
        at = &mut at[step];
        if !at.is_object() {
            *at = json!({});
        }
    }
    at[k] = v;
}

/// Accounts from the old Studio (TikTok, Instagram, webhooks) that post the moment they're called.
async fn send_direct(p: &ScheduledPost, acc: &SocialAccount, clip: &ClipRecord, now: f64) {
    let day = Utc::now().format("%Y-%m-%d").to_string();
    if acc.posts_day_key == day && acc.posts_today >= acc.rate_limit_per_day.max(1) {
        return try_later(p, p.attempts, "That account hit its daily limit. Trying again in an hour.", now + HOUR);
    }
    let mut pkg = db::get_package(&clip.id).filter(Value::is_object).unwrap_or_else(|| publisher::fallback_package(clip, "", &vault::load_channel_profile(&clip.channel_slug)));
    for (k, typed) in [("title", &p.options["title"]), ("caption", &p.options["caption"])] {
        for s in publisher::PLATFORMS {
            if typed.is_string() {
                put_words(&mut pkg, s, k, typed.clone());
            }
        }
    }
    if place(acc) == Some("youtube") {
        put_words(&mut pkg, "youtube_shorts", "privacy", json!(youtube_privacy(p, &creds_of(acc))));
    }
    let n = p.attempts + 1;
    if !claim(p, n) {
        return;
    }
    let p = &note_version(p, clip);
    match publisher::push_to_account(acc, clip, &pkg).await {
        Ok(r) => {
            db::record_social_post(&acc.id, &day);
            let id = r["id"].as_str().or_else(|| r["publish_id"].as_str()).unwrap_or("").to_string();
            let note = match place(acc) {
                Some("tiktok") if r["mode"] == "inbox" => "It's in your TikTok inbox. Open TikTok to finish posting it.",
                _ if thrown_away(&clip.id) => "You threw this clip away while it was being sent, so it went out anyway. Delete it there if you don't want it up.",
                Some("youtube") if r["privacy"] == "private" => "It's on YouTube as private, so only you can watch it.",
                _ => "",
            };
            settle(p, "posted", n, note, &Sent { id, url: r["url"].as_str().unwrap_or("").into(), ..Default::default() });
            db::log_publication(&clip.id, &acc.platform, &format!("account:{}", acc.account_name), "ok", &r);
        }
        Err(e) => {
            // These calls can't tell whether the post went out, so a person decides.
            settle(p, "failed", n, &format!("{} Check {} before you try again.", e.chars().take(240).collect::<String>(), acc.account_name), &Sent::default());
            db::log_publication(&clip.id, &acc.platform, &format!("account:{}", acc.account_name), "failed", &json!({"error": e}));
        }
    }
}

enum Seen {
    Not,
    Live(String),
    Bad(String),
    /// The service said clearly that it doesn't have it any more. Never guessed from an error.
    Gone,
}

/// Look one post up by its id. Only here does "not found" mean the post is gone.
fn or_gone<T>(r: Result<T, Fail>) -> Result<Option<T>, Fail> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Gone(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn look(p: &ScheduledPost, acc: &SocialAccount, now: f64) -> Result<Seen, Fail> {
    let creds = creds_of(acc);
    let (key, id, c) = (secret(&acc.platform, &creds), seg(&p.remote_post_id)?, http(30)?);
    let link = |v: &Value| v.as_str().filter(|u| u.starts_with("https://")).unwrap_or("").to_string();
    Ok(match acc.platform.as_str() {
        "buffer" => {
            let q = "query GetPost($input: PostInput!) { post(input: $input) { status externalLink error { message } } }";
            let Some(v) = or_gone(buffer_gql(&key, q, json!({"input": {"id": id}}), false).await)? else { return Ok(Seen::Gone) };
            let v = &v["post"];
            match v["status"].as_str().unwrap_or("") {
                "sent" => Seen::Live(link(&v["externalLink"])),
                "error" => Seen::Bad(said(v)),
                _ => Seen::Not,
            }
        }
        "zernio" => {
            let Some((_, v)) = or_gone(ask("Zernio", c.get(format!("{}/posts/{id}", base("https://api.zernio.com/v2"))).bearer_auth(&key), false).await)? else { return Ok(Seen::Gone) };
            match v["status"].as_str().unwrap_or("") {
                "published" => Seen::Live(link(&v["platforms"][0]["platformPostUrl"])),
                "failed" | "partial" => Seen::Bad(said(&v["platforms"][0])),
                _ => Seen::Not,
            }
        }
        "uploadpost" => {
            let status = c.get(format!("{}/uploadposts/status", base("https://api.upload-post.com/api"))).query(&[("job_id", id)]).header("Authorization", format!("Apikey {key}"));
            let Some((_, v)) = or_gone(ask("Upload-Post", status, false).await)? else { return Ok(Seen::Gone) };
            let r = &v["results"][0];
            match v["status"].as_str().unwrap_or("") {
                "completed" if r["success"] == true => Seen::Live(link(&r["post_url"])),
                "completed" | "failed" | "retryable" => Seen::Bad(said(if r.is_object() { r } else { &v })),
                _ => Seen::Not,
            }
        }
        "postiz" => {
            let (_, v) = ask("Postiz", c.get(format!("{}/posts", postiz_api()?)).query(&[("startDate", iso(p.scheduled_for - DAY)), ("endDate", iso(p.scheduled_for + 2.0 * DAY))]).header("Authorization", &key), false).await?;
            let row = v["posts"].as_array().into_iter().flatten().find(|x| x["id"] == id).cloned().unwrap_or(Value::Null);
            match row["state"].as_str().unwrap_or("") {
                "PUBLISHED" => Seen::Live(link(&row["releaseURL"])),
                "ERROR" => Seen::Bad(said(&row)),
                _ => Seen::Not,
            }
        }
        "vidiq" => {
            let v = Vidiq::open().await?.tool("vidiq_social_post_status", json!({"postId": id}), false).await?;
            let d = ["destinations", "publications"].iter().map(|k| &v[*k][0]).find(|d| d.is_object()).unwrap_or(&v);
            let s = d["status"].as_str().unwrap_or("").to_lowercase();
            if s == "completed" || s == "published" {
                Seen::Live(["url", "postUrl", "link", "permalink"].iter().map(|k| link(&d[*k])).find(|u| !u.is_empty()).unwrap_or_default())
            } else if s.contains("fail") {
                Seen::Bad(reason_in(d).unwrap_or_default())
            } else if s.contains("cancel") || s == "not_found" {
                Seen::Gone
            } else {
                Seen::Not
            }
        }
        _ => {
            let token = google_token(&refresh_of(acc, &creds), &creds).await?;
            let (_, v) = ask("YouTube", c.get(format!("{}/youtube/v3/videos", base("https://www.googleapis.com"))).query(&[("part", "status"), ("id", id)]).bearer_auth(token), false).await?;
            if v["items"].as_array().is_some_and(Vec::is_empty) {
                return Ok(Seen::Gone);
            }
            let Some(s) = v["items"][0]["status"].as_object() else { return Ok(Seen::Not) };
            let up = s.get("uploadStatus").and_then(Value::as_str).unwrap_or("");
            let is = s.get("privacyStatus").and_then(Value::as_str).unwrap_or("");
            let sent_as = p.options["sent_privacy"].as_str().or_else(|| p.options["youtube_privacy"].as_str()).unwrap_or("");
            if matches!(up, "rejected" | "failed") {
                Seen::Bad("YouTube rejected the video. Look in YouTube Studio.".into())
            } else if is == "public" || sent_as == "private" || (sent_as == "unlisted" && is == "unlisted") {
                Seen::Live(p.remote_url.clone())
            } else if now - p.scheduled_for.max(p.created_at) > 20.0 * MINUTE {
                Seen::Bad("It's on YouTube but still private. YouTube does that until Google approves your project. The video is already there, so look in YouTube Studio before you try again.".into())
            } else {
                Seen::Not
            }
        }
    })
}

/// Ask each service what really happened to posts whose time has come.
async fn check_handed(now: f64) {
    let flags = db::account_flags();
    let days_late = |p: &ScheduledPost| now - p.scheduled_for.max(p.created_at) > DAY;
    // No use asking while signed out. It's looked at again after signing in, or given up on after a day.
    let shut = |p: &ScheduledPost| !days_late(p) && flags.get(&p.account_id).is_some_and(|f| f.needs_signin);
    for p in db::scheduled_posts_in(&["handed"]).into_iter().filter(|p| p.next_try <= now && !shut(p)).take(20) {
        let Some(acc) = db::get_social_account(&p.account_id) else {
            settle(&p, "unknown", p.attempts, "That account isn't connected any more, so CutLoop can't check on this one.", &Sent { id: p.remote_post_id.clone(), url: p.remote_url.clone(), ..Default::default() });
            continue;
        };
        let keep = |url: String| Sent { id: p.remote_post_id.clone(), url: if url.is_empty() { p.remote_url.clone() } else { url }, ..Default::default() };
        let name = service(&acc.platform).map_or("The service", |s| s.name);
        let used = sign_in(&acc.id);
        match look(&p, &acc, now).await {
            Ok(Seen::Live(url)) => settle(&p, "posted", p.attempts, &p.last_error, &keep(url)),
            Ok(Seen::Bad(m)) => settle(&p, "failed", p.attempts, &if acc.platform == "youtube" { m } else { format!("{name} couldn't post it. It said: {m}") }, &keep(String::new())),
            Ok(Seen::Gone) => {
                let (status, m) = match acc.platform.as_str() {
                    "youtube" => ("failed", "The video isn't on YouTube any more.".to_string()),
                    "vidiq" => ("failed", "vidIQ says this was cancelled or removed.".into()),
                    _ => ("unknown", may_be_out(&acc)),
                };
                settle(&p, status, p.attempts, &m, &keep(String::new()));
            }
            Err(SignIn(m)) => {
                signed_out(&acc.id, &used);
                if days_late(&p) {
                    settle(&p, "unknown", p.attempts, &format!("{m} CutLoop couldn't check whether this went out, so look there before you try again."), &keep(String::new()));
                } else {
                    tell(&p, "handed");
                }
            }
            _ if days_late(&p) => settle(&p, "unknown", p.attempts, &format!("{name} never said whether this went out. Look there."), &keep(String::new())),
            _ => db::set_post_next_try(&p.id, now + 10.0 * MINUTE),
        }
    }
}

/// Take a post back from a service that already has it.
async fn take_back(p: &ScheduledPost, acc: &SocialAccount) -> Result<(), Fail> {
    let creds = creds_of(acc);
    let (key, id, c) = (secret(&acc.platform, &creds), seg(&p.remote_post_id)?, http(30)?);
    match acc.platform.as_str() {
        "buffer" => {
            let r = buffer_gql(&key, "mutation DeletePost($input: DeletePostInput!) { deletePost(input: $input) { __typename ... on MutationError { message } } }", json!({"input": {"id": id}}), false).await?["deletePost"].clone();
            if r["__typename"] == "DeletePostSuccess" { Ok(()) } else { Err(Stop(format!("Buffer wouldn't cancel it. It said: {}", said(&r)))) }
        }
        "zernio" => ask("Zernio", c.delete(format!("{}/posts/{id}", base("https://api.zernio.com/v2"))).bearer_auth(&key), false).await.map(|_| ()),
        "uploadpost" => ask("Upload-Post", c.delete(format!("{}/uploadposts/schedule/{id}", base("https://api.upload-post.com/api"))).header("Authorization", format!("Apikey {key}")), false).await.map(|_| ()),
        "postiz" => ask("Postiz", c.delete(format!("{}/posts/{id}", postiz_api()?)).header("Authorization", &key), false).await.map(|_| ()),
        "vidiq" => Err(Stop("vidIQ already has this one. Cancel it on vidIQ's site, then try this again in a few minutes.".into())),
        _ => Err(Stop("The video is already on YouTube. Delete it in YouTube Studio, then try this again in a few minutes.".into())),
    }
}

// ---------------------------------------------------------------------------
// Free times
// ---------------------------------------------------------------------------

/// Times of day (in minutes) for each number of posts a day.
fn day_plan(per_day: u32) -> Vec<u32> {
    match per_day.clamp(1, 12) {
        1 => vec![17 * 60],
        2 => vec![12 * 60, 18 * 60],
        n => (0..n).map(|i| 9 * 60 + i * (12 * 60 / (n - 1))).collect(),
    }
}

/// The next `count` free times, skipping any that sit close to a post already there.
fn free_times<T: TimeZone>(tz: &T, today: NaiveDate, now: f64, taken: &[f64], per_day: u32, count: usize) -> Vec<f64> {
    let gap = if per_day > 8 { 20.0 } else { 40.0 } * MINUTE;
    let mut out: Vec<f64> = Vec::new();
    for d in 0..730 {
        for m in day_plan(per_day) {
            if out.len() >= count {
                return out;
            }
            let Some(at) = today.checked_add_days(chrono::Days::new(d)).and_then(|x| x.and_hms_opt(m / 60, m % 60, 0)) else { continue };
            // An hour the clocks skip has no answer; use the next one.
            let Some(t) = tz.from_local_datetime(&at).earliest().map(|t| t.timestamp() as f64) else { continue };
            if t > now + 10.0 * MINUTE && taken.iter().all(|x| (x - t).abs() >= gap) {
                out.push(t);
            }
        }
    }
    out
}

const LIVE: &[&str] = &["scheduled", "posting", "handed", "ready", "posted"];

/// These accounts, and every other saved one that is really the same: connected on two channels, one
/// TikTok has an id on each. Reached through two services it still counts as two.
pub(crate) fn same_accounts(ids: &[String]) -> Vec<String> {
    let all = db::list_social_accounts(None);
    let real = |a: &SocialAccount| (a.platform.clone(), a.external_id.trim().to_string());
    // Every channel's reminders are called the same and belong to nobody.
    let ours: Vec<_> = all.iter().filter(|a| ids.contains(&a.id) && a.platform != "reminder" && !a.external_id.trim().is_empty()).map(real).collect();
    all.iter().filter(|a| ids.contains(&a.id) || ours.contains(&real(a))).map(|a| a.id.clone()).collect()
}

fn next_free(accounts: &[String], per_day: u32) -> Option<f64> {
    let accounts = same_accounts(accounts);
    let taken: Vec<f64> = db::scheduled_posts_in(LIVE).into_iter().filter(|p| accounts.contains(&p.account_id)).map(|p| p.scheduled_for).collect();
    free_times(&Local, Local::now().date_naive(), db::now_f64(), &taken, per_day, 1).first().copied()
}

// ---------------------------------------------------------------------------
// Posting by itself
// ---------------------------------------------------------------------------

/// Accounts of one channel that clips don't go to by themselves, and why. Until somebody chooses,
/// only an account that's alone at its place gets them: with two, one may belong to another channel.
pub(crate) fn auto_off(accounts: &[SocialAccount]) -> HashMap<String, String> {
    let flags = db::account_flags();
    let can: Vec<_> = accounts.iter().filter(|a| a.enabled && a.platform != "reminder").map(|a| (a, place(a))).collect();
    can.iter()
        .filter_map(|(a, at)| {
            let why = match (flags.get(&a.id).and_then(|f| f.auto_post), at) {
                (Some(true), _) | (None, None) => return None,
                (Some(false), _) => "Automatic posting is off for this account. You can turn it on under Where clips get posted.".to_string(),
                (None, Some(at)) if can.iter().filter(|(_, b)| *b == Some(*at)).count() > 1 => {
                    let name = PLATFORMS.iter().find(|p| p.0 == *at).map_or("", |p| p.1);
                    format!("This channel has more than one {name} account. Choose which ones get clips by themselves under Where clips get posted.")
                }
                _ => return None,
            };
            Some((a.id.clone(), why))
        })
        .collect()
}

/// Why this clip shouldn't go out by itself, if it shouldn't. A person can still post it.
pub fn hold_reason(clip: &ClipRecord) -> Option<String> {
    let c = &clip.vl_report["render"]["captions"];
    if c["bleep_wanted"] != true || (c["skipped"].is_null() && c["error"].is_null()) {
        return None;
    }
    let why = if c["error"].is_null() { "there was no listener when it was made" } else { "the listener didn't work when it was made" };
    Some(format!("Swearing may still be heard in this clip, because {why}. Make it again, or use Post it if it's fine."))
}

/// Why this clip doesn't go to this account by itself. `off` comes from [`auto_off`].
pub(crate) fn auto_skip(clip: &ClipRecord, acc: &SocialAccount, off: &HashMap<String, String>) -> Option<String> {
    hold_reason(clip).or_else(|| needs_person(acc).then(|| PERSON.into())).or_else(|| off.get(&acc.id).cloned())
}

// ---------------------------------------------------------------------------
// Connecting
// ---------------------------------------------------------------------------

struct Found {
    external: String,
    name: String,
    creds: Value,
}

async fn find_accounts(id: &str, key: &str) -> Result<Vec<Found>, Fail> {
    let c = http(30)?;
    let mut out = Vec::new();
    let mut add = |external: &str, raw: &str, name: &str, extra: Value| {
        let (Some(platform), false) = (platform_of(raw), external.is_empty()) else { return };
        let mut creds = extra;
        creds["service"] = json!(platform);
        out.push(Found { external: external.into(), name: name.chars().filter(|c| !c.is_control()).take(80).collect(), creds });
    };
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    match id {
        "buffer" => {
            let a = buffer_gql(key, "query { account { organizations { id } } }", json!({}), false).await?;
            for o in a["account"]["organizations"].as_array().into_iter().flatten() {
                let q = "query GetChannels($input: ChannelsInput!) { channels(input: $input) { id name displayName service type isDisconnected isLocked } }";
                let v = buffer_gql(key, q, json!({"input": {"organizationId": o["id"]}}), false).await?;
                for ch in v["channels"].as_array().into_iter().flatten().filter(|c| c["isDisconnected"] != true && c["isLocked"] != true) {
                    let name = [s(&ch["displayName"]), s(&ch["name"])].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
                    add(&s(&ch["id"]), &s(&ch["service"]), &name, json!({"organization_id": o["id"], "remind_only": ch["service"] == "instagram" && ch["type"] == "profile"}));
                }
            }
        }
        "zernio" => {
            let (_, v) = ask("Zernio", c.get(format!("{}/accounts", base("https://api.zernio.com/v2"))).bearer_auth(key), false).await?;
            for a in v["data"].as_array().into_iter().flatten() {
                let name = ["displayName", "username", "name"].iter().map(|k| s(&a[*k])).find(|n| !n.is_empty()).unwrap_or_default();
                add(&s(&a["id"]), &s(&a["platform"]), &name, json!({}));
            }
        }
        "uploadpost" => {
            let (_, v) = ask("Upload-Post", c.get(format!("{}/uploadposts/users", base("https://api.upload-post.com/api"))).header("Authorization", format!("Apikey {key}")), false).await?;
            for p in v["profiles"].as_array().into_iter().flatten() {
                for (k, a) in p["social_accounts"].as_object().into_iter().flatten().filter(|(_, a)| a.is_object()) {
                    let user = s(&p["username"]);
                    let name = [s(&a["display_name"]), user.clone()].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
                    add(&format!("{user}|{k}"), k, &name, json!({"profile": user}));
                }
            }
        }
        "postiz" => {
            let (_, v) = ask("Postiz", c.get(format!("{}/integrations", postiz_api()?)).header("Authorization", key), false).await?;
            for a in v.as_array().into_iter().flatten().filter(|a| a["disabled"] != true) {
                add(&s(&a["id"]), &s(&a["identifier"]), &s(&a["name"]), json!({"kind": a["identifier"]}));
            }
        }
        _ => {
            let v = Vidiq::open().await?.tool("vidiq_social_account_list", json!({"canPublishOnly": true}), false).await?;
            for a in v["accounts"].as_array().into_iter().flatten().filter(|a| a["canPublish"] == true) {
                let name = [s(&a["displayName"]), s(&a["username"])].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
                add(&s(&a["platformAccountId"]), &s(&a["platform"]), &name, json!({}));
            }
        }
    }
    Ok(out)
}

fn save_account(service: &str, channel: &str, f: &Found, refresh: &str) -> Result<(), String> {
    let h = hex::encode(Sha256::digest(format!("{service}|{channel}|{}", f.external)));
    db::upsert_social_account(&SocialAccount {
        id: format!("p_{}", &h[..16]),
        channel_slug: channel.into(),
        platform: service.into(),
        account_name: f.name.clone(),
        external_id: f.external.clone(),
        credentials_enc: crate::auth::encrypt_secret(&f.creds.to_string()),
        refresh_token_enc: crate::auth::encrypt_secret(refresh),
        rate_limit_per_day: 50,
        enabled: true,
        ..Default::default()
    })
    .map(|_| ())
}

/// Before accounts of a channel go away: one of two leaving doesn't choose the other. That's still up
/// to a person.
pub(crate) fn keep_unchosen(accounts: &[SocialAccount]) -> Result<(), String> {
    auto_off(accounts).keys().try_for_each(|a| db::set_auto_post(a, false))
}

/// Bring a channel's list in line with what the service has now. Returns how many there are.
async fn refresh_accounts(id: &str, channel: &str) -> Result<usize, Fail> {
    let found = find_accounts(id, &secret(id, &Value::Null)).await?;
    let all = db::list_social_accounts(Some(channel));
    let (gone, old): (Vec<_>, Vec<_>) = all.iter().filter(|a| a.platform == id).partition(|a| !found.iter().any(|f| f.external == a.external_id));
    if !gone.is_empty() {
        keep_unchosen(&all).map_err(Stop)?;
    }
    for a in gone {
        db::delete_social_account(&a.id);
    }
    for f in &found {
        match old.iter().find(|a| a.external_id == f.external) {
            // Same account, newest name and details. Keeping its id keeps its posts attached.
            Some(a) => db::upsert_social_account(&SocialAccount { account_name: f.name.clone(), credentials_enc: crate::auth::encrypt_secret(&f.creds.to_string()), enabled: true, ..(*a).clone() }).map(|_| ()),
            None => save_account(id, channel, f, ""),
        }
        .map_err(Stop)?;
    }
    // The sign-in works, and every channel uses the same one.
    db::signed_in(id);
    reached(id);
    kick();
    Ok(found.len())
}

/// Reminders need no account, so every channel simply has them.
fn ensure_reminders(channel: &str) {
    let have = db::list_social_accounts(Some(channel));
    for (p, name) in PLATFORMS {
        if !have.iter().any(|a| a.platform == "reminder" && a.external_id == *p) {
            let _ = save_account("reminder", channel, &Found { external: (*p).into(), name: (*name).into(), creds: json!({"service": p}) }, "");
        }
    }
}

// --- signing in on the service's own site ---

struct Login {
    service: String,
    channel: String,
    verifier: String,
    redirect: String,
    client: Value,
    at: f64,
}
static LOGINS: LazyLock<Mutex<HashMap<String, Login>>> = LazyLock::new(Default::default);

fn random() -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

async fn login_start(id: &str, channel: &str, redirect: String) -> Result<String, Fail> {
    let (page, client, scope) = if id == "vidiq" {
        let (_, v) = ask("vidIQ", http(30)?.post(format!("{}/register", base(VIDIQ))).json(&json!({"client_name": "CutLoop", "redirect_uris": [redirect], "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none", "scope": "api"})), false).await?;
        if v["client_id"].as_str().is_none() {
            return Err(Stop("vidIQ didn't let CutLoop in.".into()));
        }
        (format!("{}/authorize", base(VIDIQ)), json!({"client_id": v["client_id"]}), "api")
    } else {
        let s = load_settings();
        let c = db::post_service("youtube").filter(|v| v["client_id"].is_string()).unwrap_or_else(|| json!({"client_id": s.youtube_client_id, "client_secret": s.youtube_client_secret}));
        if c["client_id"].as_str().unwrap_or("").is_empty() {
            return Err(Stop("Paste your Google project's client ID and secret first.".into()));
        }
        (base("https://accounts.google.com/o/oauth2/v2") + "/auth", c, "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly")
    };
    let (state, verifier) = (random(), random());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let mut u = reqwest::Url::parse(&page).map_err(|e| Stop(e.to_string()))?;
    u.query_pairs_mut().append_pair("response_type", "code").append_pair("client_id", client["client_id"].as_str().unwrap_or("")).append_pair("redirect_uri", &redirect).append_pair("scope", scope).append_pair("state", &state).append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256");
    if id == "youtube" {
        u.query_pairs_mut().append_pair("access_type", "offline").append_pair("prompt", "consent");
    } else {
        u.query_pairs_mut().append_pair("resource", VIDIQ);
    }
    let now = db::now_f64();
    let mut l = LOGINS.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|_, x| now - x.at < 900.0);
    l.insert(state, Login { service: id.into(), channel: channel.into(), verifier, redirect, client, at: now });
    Ok(u.into())
}

async fn login_finish(l: Login, code: &str) -> Result<usize, Fail> {
    let s = |k: &str| l.client[k].as_str().unwrap_or("").to_string();
    let mut form = vec![("grant_type", "authorization_code".to_string()), ("code", code.into()), ("redirect_uri", l.redirect.clone()), ("client_id", s("client_id")), ("code_verifier", l.verifier.clone())];
    if l.service == "youtube" {
        form.push(("client_secret", s("client_secret")));
        let (_, t) = ask("Google", http(30)?.post(format!("{}/token", base("https://oauth2.googleapis.com"))).form(&form), false).await?;
        let refresh = t["refresh_token"].as_str().ok_or_else(|| Stop("Google didn't give lasting access. Try again.".into()))?;
        let (_, v) = ask("YouTube", http(30)?.get(format!("{}/youtube/v3/channels?part=snippet&mine=true", base("https://www.googleapis.com"))).bearer_auth(t["access_token"].as_str().unwrap_or("")), false).await?;
        let ch = &v["items"][0];
        let id = ch["id"].as_str().ok_or_else(|| Stop("That Google account has no YouTube channel.".into()))?;
        let creds = json!({"service": "youtube", "client_id": s("client_id"), "client_secret": s("client_secret")});
        save_account("youtube", &l.channel, &Found { external: id.into(), name: ch["snippet"]["title"].as_str().unwrap_or("YouTube").into(), creds }, refresh).map_err(Stop)?;
        reached("youtube");
        kick();
        return Ok(1);
    }
    form.push(("resource", VIDIQ.into()));
    let (_, t) = ask("vidIQ", http(30)?.post(format!("{}/token", base(VIDIQ))).form(&form), false).await?;
    keep_token("vidiq", &s("client_id"), &t, "")?;
    refresh_accounts("vidiq", &l.channel).await
}

fn keep_token(id: &str, client: &str, t: &Value, old_refresh: &str) -> Result<String, Fail> {
    let a = t["access_token"].as_str().ok_or_else(|| SignIn("vidIQ didn't let CutLoop in. Connect it again.".into()))?;
    db::set_post_service(id, Some(&json!({"client_id": client, "access": a, "refresh": t["refresh_token"].as_str().unwrap_or(old_refresh), "until": db::now_f64() + t["expires_in"].as_f64().unwrap_or(HOUR) - 60.0}))).map_err(Stop)?;
    Ok(a.into())
}

/// A working sign-in, renewed when it has run out. One at a time: each renewal replaces the last.
async fn login_token(id: &str) -> Result<String, Fail> {
    static ONE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);
    let _g = ONE.lock().await;
    let v = db::post_service(id).ok_or_else(|| SignIn("vidIQ isn't connected. Connect it first.".into()))?;
    if v["until"].as_f64().unwrap_or(0.0) > db::now_f64() {
        return Ok(v["access"].as_str().unwrap_or("").into());
    }
    let (client, refresh) = (v["client_id"].as_str().unwrap_or(""), v["refresh"].as_str().unwrap_or(""));
    match ask("vidIQ", http(30)?.post(format!("{}/token", base(VIDIQ))).form(&[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client), ("resource", VIDIQ)]), false).await {
        Ok((_, t)) => keep_token(id, client, &t, refresh),
        Err(Stop(_) | SignIn(_) | Gone(_)) => Err(SignIn("vidIQ signed CutLoop out. Connect it again.".into())),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

fn fail(m: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": m.into()}))).into_response()
}

fn is_connected(s: &Service, accounts: &[SocialAccount]) -> bool {
    match s.id {
        "reminder" => true,
        "youtube" => accounts.iter().any(|a| a.platform == "youtube"),
        "vidiq" => db::post_service("vidiq").is_some(),
        id => !secret(id, &Value::Null).is_empty(),
    }
}

pub fn state(channel: &str) -> Value {
    ensure_reminders(channel);
    let accounts = db::list_social_accounts(Some(channel));
    let places: HashMap<&str, &'static str> = accounts.iter().map(|a| (a.id.as_str(), place(a).unwrap_or(""))).collect();
    let has_project = db::post_service("youtube").is_some_and(|v| v["client_id"].is_string()) || !load_settings().youtube_client_id.is_empty();
    let (off, flags) = (auto_off(&accounts), db::account_flags());
    let signed_out = |a: &SocialAccount| flags.get(&a.id).is_some_and(|f| f.needs_signin);
    // Nothing to switch where a person has to choose every time.
    let by_itself = |a: &SocialAccount| (!needs_person(a)).then(|| a.platform != "reminder" && !off.contains_key(&a.id));
    let shown: Vec<Value> = accounts.iter().filter(|a| a.enabled).map(|a| json!({"id": a.id, "service": a.platform, "service_name": service(&a.platform).map_or("Studio", |s| s.name), "platform": places[a.id.as_str()], "name": a.account_name, "tiktok_choices": needs_person(a), "auto": a.platform != "reminder", "auto_post": by_itself(a), "needs_signin": signed_out(a)})).collect();
    let now = db::now_f64();
    let floor = now - 14.0 * DAY;
    let all = db::list_scheduled_posts(Some(channel), 5000);
    let (views, top) = crate::views::standing(&all, |id| {
        accounts.iter().find(|a| a.id == id).map_or("a removed account".into(), |a| match places[id] {
            "youtube" => "YouTube",
            "tiktok" => "TikTok",
            "instagram" => "Instagram",
            _ => a.account_name.as_str(),
        }.to_string())
    });
    let shine: Vec<&str> = top["posts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    // One that didn't go out stays for 30 days, until it's dismissed, the same clip gets there after
    // all or the clip is thrown away.
    let open = |p: &ScheduledPost| matches!(p.status.as_str(), "failed" | "unknown") && p.scheduled_for > floor - 16.0 * DAY && !all.iter().any(|x| x.status == "posted" && x.clip_id == p.clip_id && x.account_id == p.account_id && x.created_at > p.created_at) && !thrown_away(&p.clip_id);
    let posts: Vec<Value> = all
        .iter()
        .filter(|p| p.scheduled_for > floor || open(p) || shine.contains(&p.id.as_str()) || matches!(p.status.as_str(), "scheduled" | "posting" | "handed" | "ready"))
        .map(|p| {
            let acc = accounts.iter().find(|a| a.id == p.account_id);
            let clip = db::get_clip(&p.clip_id);
            let platform = acc.map_or("", |a| places[a.id.as_str()]);
            let (title, caption) = clip.as_ref().map(|c| words(p, c, platform)).unwrap_or_default();
            let note = match acc {
                None if p.status == "scheduled" => "That account isn't connected any more. Connect it again, or this can't go out.".to_string(),
                Some(a) if p.status == "scheduled" && signed_out(a) => format!("CutLoop is signed out of {}. Connect it again and this carries on.", name_of(a)),
                Some(a) if p.status == "handed" && p.scheduled_for <= now && signed_out(a) => format!("CutLoop can't check whether it went out until you connect {} again.", name_of(a)),
                _ => p.last_error.clone(),
            };
            json!({
                "id": p.id, "clip_id": p.clip_id, "when": p.scheduled_for, "status": p.status, "note": note, "url": p.remote_url,
                "platform": platform, "service": acc.map_or("", |a| a.platform.as_str()), "service_name": acc.and_then(|a| service(&a.platform)).map_or("", |s| s.name), "account": acc.map_or("a removed account", |a| a.account_name.as_str()),
                "title": title, "caption": caption, "older_version": older_version(p, clip.as_ref()), "clip_title": clip.as_ref().map(|c| c.title.clone()),
                "seen": views.get(&p.id), "thumb": clip.as_ref().map(|c| format!("/media/{}/thumb?ver={}", c.id, c.version)), "video": clip.as_ref().map(|c| format!("/media/{}?download=1", c.id)),
            })
        })
        .collect();
    json!({
        "services": SERVICES.iter().map(|s| json!({"id": s.id, "name": s.name, "about": s.about, "connect": s.connect, "key_page": s.key_page, "connected": is_connected(s, &accounts), "has_project": s.id == "youtube" && has_project})).collect::<Vec<_>>(),
        "accounts": shown, "posts": posts, "top": top,
    })
}

#[derive(Deserialize)]
struct ChannelQuery {
    #[serde(default)]
    channel: String,
    /// Also suggest words for this clip.
    #[serde(default)]
    clip: String,
}

async fn api_state(Query(q): Query<ChannelQuery>) -> Response {
    let ch = vault::slugify(&q.channel);
    match tokio::task::spawn_blocking(move || {
        let mut v = state(&ch);
        if let Some(c) = db::get_clip(&q.clip) {
            v["draft"] = crate::titles::draft(&c);
        }
        v
    })
    .await
    {
        Ok(v) => Json(v).into_response(),
        Err(e) => fail(e.to_string()),
    }
}

#[derive(Deserialize)]
struct PostReq {
    clip_id: String,
    accounts: Vec<String>,
    /// `"now"`, `"next"` (the next free time) or seconds since 1970.
    when: Value,
    #[serde(default)]
    per_day: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    caption: String,
    #[serde(default)]
    youtube_privacy: String,
    #[serde(default)]
    tiktok_privacy: String,
    #[serde(default)]
    tiktok_comments: bool,
    #[serde(default)]
    tiktok_music: bool,
}

async fn api_post(Json(b): Json<PostReq>) -> Response {
    static ONE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);
    let _g = ONE.lock().await; // two quick taps can't both pass the "already lined up" check
    let Some(clip) = db::get_clip(&b.clip_id) else { return fail("That clip is gone.") };
    if !std::path::Path::new(&clip.export_path).is_file() {
        return fail("The finished video is missing. Make the clip again.");
    }
    let accounts: Vec<SocialAccount> = b.accounts.iter().filter_map(|id| db::get_social_account(id)).filter(|a| a.enabled && a.channel_slug == clip.channel_slug).collect();
    if accounts.is_empty() || accounts.len() != b.accounts.len() {
        return fail("Pick at least one place to post it.");
    }
    let (title, caption) = (b.title.trim(), b.caption.trim());
    if title.is_empty() {
        return fail("Give it a title.");
    }
    if title.chars().count() > 100 || caption.chars().count() > 2200 {
        return fail("That's too long. Titles can be 100 characters and captions 2,200.");
    }
    let live = db::scheduled_posts_in(LIVE);
    for a in &accounts {
        if live.iter().any(|p| p.clip_id == clip.id && p.account_id == a.id) {
            return fail(format!("This clip is already lined up for {} on {}.", a.account_name, service(&a.platform).map_or("that account", |s| s.name)));
        }
        if needs_person(a) {
            if !["PUBLIC_TO_EVERYONE", "MUTUAL_FOLLOW_FRIENDS", "FOLLOWER_OF_CREATOR", "SELF_ONLY"].contains(&b.tiktok_privacy.as_str()) {
                return fail("TikTok wants you to choose who can watch.");
            }
            if !b.tiktok_music {
                return fail("TikTok wants you to agree to its music rules first.");
            }
        }
    }
    let now = db::now_f64();
    let at = match (&b.when, b.when.as_f64()) {
        (Value::String(s), _) if s == "now" => now,
        (_, Some(t)) if t > now - 5.0 * MINUTE && t < now + 364.0 * DAY => t.max(now),
        (_, Some(_)) => return fail("Pick a time in the next year."),
        _ => match next_free(&b.accounts, if b.per_day == 0 { 2 } else { b.per_day }) {
            Some(t) => t,
            None => return fail("There's no free time left. Pick one yourself."),
        },
    };
    let options = json!({"title": title, "caption": caption, "youtube_privacy": b.youtube_privacy, "tiktok_privacy": b.tiktok_privacy, "tiktok_comments": b.tiktok_comments, "tiktok_music": b.tiktok_music});
    for a in &accounts {
        if let Err(e) = db::create_scheduled_post_with(&clip.id, &clip.channel_slug, &a.id, &a.platform, at, &options) {
            return fail(e);
        }
        reached(&a.platform);
    }
    kick();
    Json(json!({"ok": true, "at": at, "count": accounts.len()})).into_response()
}

const SENDING: &str = "It's being sent right now. Wait a moment.";

/// Take a post off the schedule, and back from the service if it already has it.
pub async fn cancel(id: &str) -> Result<(), String> {
    let p = db::get_scheduled_post(id).ok_or("That post is gone.")?;
    if p.status == "posting" {
        return Err(SENDING.into());
    }
    if p.status == "handed" {
        let acc = db::get_social_account(&p.account_id).ok_or("That account isn't connected any more. Cancel it on their site.")?;
        if let Err(e) = take_back(&p, &acc).await {
            let now = db::now_f64();
            let seen = match e {
                // Upload-Post also says this about one it has already posted, so look that one up.
                Gone(_) if acc.platform != "uploadpost" => Ok(Seen::Gone),
                Gone(_) | Stop(_) => look(&p, &acc, now).await,
                _ => return Err(e.text().to_string()),
            };
            match seen {
                // One that was only just made may not show up there yet, so that isn't called gone.
                Ok(Seen::Gone) if now - p.updated_at <= 5.0 * MINUTE => {
                    return Err(if matches!(e, Gone(_)) { format!("{} doesn't show this one yet. Try again in a few minutes.", name_of(&acc)) } else { e.text().to_string() });
                }
                // Its time has passed. Only YouTube and vidIQ keep what they posted.
                Ok(Seen::Gone) if p.scheduled_for <= now && !matches!(acc.platform.as_str(), "youtube" | "vidiq") => {
                    let m = may_be_out(&acc);
                    settle(&p, "unknown", p.attempts, &m, &Sent { id: p.remote_post_id.clone(), url: p.remote_url.clone(), ..Default::default() });
                    return Err(m);
                }
                Ok(Seen::Gone) => {}
                // Without this, somebody who did delete it there would only be told to delete it again.
                Err(why @ (SignIn(_) | Offline(_) | Retry(_) | Wait(_))) => return Err(format!("{} CutLoop couldn't look there just now: {}", e.text(), why.text())),
                _ => return Err(e.text().to_string()),
            }
        }
        db::delete_scheduled_post(id);
    } else if !db::delete_post_if(id, &p.status) {
        // The queue picked it up between the look above and now.
        return Err(SENDING.into());
    }
    tell(&p, "cancelled");
    Ok(())
}

async fn api_act(AxPath((id, what)): AxPath<(String, String)>) -> Response {
    let Some(p) = db::get_scheduled_post(&id) else { return fail("That post is gone.") };
    let had = Sent { id: p.remote_post_id.clone(), url: p.remote_url.clone(), ..Default::default() };
    match (what.as_str(), p.status.as_str()) {
        ("done", "ready" | "unknown" | "failed") => settle(&p, "posted", p.attempts, "", &had),
        // Trying again is a person saying it did not go out.
        ("again", "failed" | "unknown" | "scheduled") => {
            let mut o = p.options.clone();
            if let Some(m) = o.as_object_mut() {
                for k in ["zernio_body", "create_lost", "buffer_asset", "buffer_asset_at", "sent_privacy"] {
                    m.remove(k);
                }
            }
            // The old row goes first: if the queue just took it, or this was tapped twice, there
            // must not be a second one.
            if !db::delete_post_if(&p.id, &p.status) {
                return fail(SENDING);
            }
            // A fresh row, so the service doesn't mistake it for the old one.
            let now = db::now_f64();
            if let Err(e) = db::create_scheduled_post_with(&p.clip_id, &p.channel_slug, &p.account_id, &p.platform, p.scheduled_for.max(now), &o) {
                return fail(e);
            }
            reached(&p.platform);
            kick();
        }
        ("cancel", _) => {
            if let Err(e) = cancel(&id).await {
                return fail(e);
            }
        }
        _ => return fail("That can't be done right now."),
    }
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct ConnectReq {
    service: String,
    channel: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
}

async fn api_connect(headers: HeaderMap, Json(b): Json<ConnectReq>) -> Response {
    let ch = vault::slugify(&b.channel);
    let Some(s) = service(&b.service).filter(|s| s.connect != "none") else { return fail("I don't know that service.") };
    if s.connect != "key" {
        if s.connect == "google" && !b.client_id.trim().is_empty() {
            if !b.client_id.trim().ends_with(".apps.googleusercontent.com") || b.client_secret.trim().is_empty() {
                return fail("That doesn't look right. The client ID ends in .apps.googleusercontent.com, and the secret is next to it.");
            }
            if let Err(e) = db::set_post_service("youtube", Some(&json!({"client_id": b.client_id.trim(), "client_secret": b.client_secret.trim()}))) {
                return fail(e);
            }
        }
        // The service sends the browser back to this address, so it has to be this computer.
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        let port = host.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()).unwrap_or(80);
        if !["localhost", "127.0.0.1"].contains(&crate::util::host_without_port(host).as_str()) {
            return fail("Do this one on the computer CutLoop runs on.");
        }
        return match login_start(s.id, &ch, format!("http://127.0.0.1:{port}/public/signed-in")).await {
            Ok(u) => Json(json!({"ok": true, "open": u})).into_response(),
            Err(e) => fail(e.text()),
        };
    }
    let key = b.key.trim().to_string();
    if !key.is_empty() {
        if key.len() > 600 || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return fail("That doesn't look like a key. Copy the whole thing and paste it again.");
        }
        let url = b.url.trim().trim_end_matches('/');
        if !url.is_empty() && !reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty()) {
            return fail("The Postiz address has to start with http:// or https://");
        }
        let old = db::post_service(s.id);
        if let Err(e) = db::set_post_service(s.id, Some(&json!({"key": key, "url": url}))) {
            return fail(e);
        }
        // Only keep a key that works.
        if let Err(e) = refresh_accounts(s.id, &ch).await {
            let _ = db::set_post_service(s.id, old.as_ref());
            return fail(e.text());
        }
    } else if let Err(e) = refresh_accounts(s.id, &ch).await {
        return fail(e.text());
    }
    Json(state(&ch)).into_response()
}

async fn api_refresh(Json(b): Json<ConnectReq>) -> Response {
    let ch = vault::slugify(&b.channel);
    if !matches!(b.service.as_str(), "buffer" | "zernio" | "uploadpost" | "postiz" | "vidiq") {
        return fail("Nothing to look up there.");
    }
    match refresh_accounts(&b.service, &ch).await {
        Ok(_) => Json(state(&ch)).into_response(),
        Err(e) => fail(e.text()),
    }
}

#[derive(Deserialize)]
struct AutoReq {
    account: String,
    on: bool,
}

/// Choose whether clips go to this account by themselves.
async fn api_auto(Json(b): Json<AutoReq>) -> Response {
    let Some(a) = db::get_social_account(&b.account).filter(|a| a.enabled) else { return fail("That account isn't connected any more.") };
    if a.platform == "reminder" {
        return fail("Reminders always wait for you to tap Post.");
    }
    if needs_person(&a) {
        return fail(PERSON);
    }
    if let Err(e) = db::set_auto_post(&a.id, b.on) {
        return fail(e);
    }
    let mut v = state(&a.channel_slug);
    v["ok"] = json!(true);
    Json(v).into_response()
}

async fn api_disconnect(Json(b): Json<ConnectReq>) -> Response {
    let ch = vault::slugify(&b.channel);
    if b.service == "reminder" || service(&b.service).is_none() {
        return fail("There's nothing to disconnect.");
    }
    let gone: Vec<SocialAccount> = db::list_social_accounts(None).into_iter().filter(|a| a.platform == b.service).collect();
    for c in gone.iter().map(|a| a.channel_slug.as_str()).collect::<std::collections::BTreeSet<_>>() {
        if let Err(e) = keep_unchosen(&db::list_social_accounts(Some(c))) {
            return fail(e);
        }
    }
    if let Err(e) = db::set_post_service(&b.service, None) {
        return fail(e);
    }
    if let Some(k) = [("buffer", "BUFFER_ACCESS_TOKEN"), ("zernio", "ZERNIO_API_KEY")].iter().find(|x| x.0 == b.service) {
        let _ = crate::config::save_env_updates(&HashMap::from([(k.1.to_string(), String::new())]));
    }
    for a in gone {
        db::delete_social_account(&a.id);
    }
    Json(state(&ch)).into_response()
}

#[derive(Deserialize, Default)]
struct BackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
}

/// Where the service sends the browser after signing in. Open to anyone, so it only answers to a
/// sign-in started here in the last 15 minutes, once.
async fn signed_in(Query(q): Query<BackQuery>) -> Response {
    let l = LOGINS.lock().unwrap_or_else(|e| e.into_inner()).remove(&q.state).filter(|l| db::now_f64() - l.at < 900.0);
    let (code, msg) = match l {
        None => (StatusCode::BAD_REQUEST, "This sign-in ran out. Go back to CutLoop and press Connect again.".to_string()),
        Some(_) if q.code.is_empty() => (StatusCode::BAD_REQUEST, "Nothing was connected. Go back to CutLoop to try again.".into()),
        Some(l) => match login_finish(l, &q.code).await {
            Ok(n) => (StatusCode::OK, format!("Connected, {n} account{} found. You can close this tab and go back to CutLoop.", if n == 1 { "" } else { "s" })),
            Err(e) => (StatusCode::BAD_REQUEST, format!("That didn't work. {}", e.text())),
        },
    };
    events::publish("posting", json!({"status": "connected"}));
    let safe = msg.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    (code, [(header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer")], Html(format!("<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'><title>CutLoop</title><link rel=stylesheet href=/static/wall.css><main class=blank style='padding:48px 24px'><h1>CutLoop</h1><p>{safe}</p></main>"))).into_response()
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/wall/posting", get(api_state).post(api_post))
        .route("/api/wall/posting/connect", post(api_connect))
        .route("/api/wall/posting/refresh", post(api_refresh))
        .route("/api/wall/posting/disconnect", post(api_disconnect))
        .route("/api/wall/posting/auto", post(api_auto))
        .route("/api/wall/posting/{id}/{what}", post(api_act))
        .route("/public/signed-in", get(signed_in))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_times_fill_days_in_order_and_skip_taken_ones() {
        let day = NaiveDate::from_ymd_opt(2027, 3, 1).unwrap();
        let at = |d: u32, h: u32| Utc.with_ymd_and_hms(2027, 3, d, h, 0, 0).unwrap().timestamp() as f64;
        // 1 pm: noon is gone, 6 pm is taken by a post at 6:15.
        let got = free_times(&Utc, day, at(1, 13), &[at(1, 18) + 900.0], 2, 3);
        assert_eq!(got, vec![at(2, 12), at(2, 18), at(3, 12)]);
        for n in 1..=12 {
            let p = day_plan(n);
            assert_eq!(p.len(), n as usize);
            assert!(p.windows(2).all(|w| w[0] < w[1]) && p.iter().all(|m| *m < 24 * 60));
        }
        // Lots at once never collide.
        let many = free_times(&Utc, day, at(1, 1), &[], 12, 500);
        assert_eq!(many.len(), 500);
        assert!(many.windows(2).all(|w| w[1] - w[0] >= 20.0 * MINUTE));
    }

    #[test]
    fn upload_link_is_read_out_of_the_script_without_running_it() {
        let data = STANDARD.encode(json!({"filePath": "C:/x.mp4", "startUrl": "https://storage.googleapis.com/a?b=c", "sizeBytes": 5}).to_string());
        assert_eq!(vidiq_upload_link(&format!("& {{ $x = 'a' }} '{data}'")).unwrap(), "https://storage.googleapis.com/a?b=c");
        assert!(vidiq_upload_link("rm -rf 'something that is long enough to be looked at but is not base64 at all, really'").is_none());
    }

    #[test]
    fn parts_of_a_big_video_stay_at_the_same_secure_address() {
        let start = "https://uploads.buffer.com/uploads";
        assert_eq!(parts_address(start, "/uploads/abc").unwrap().as_str(), "https://uploads.buffer.com/uploads/abc");
        assert!(parts_address(start, "https://uploads.buffer.com/uploads/abc").is_ok());
        for bad in ["http://uploads.buffer.com/uploads/abc", "https://uploads.buffer.com:8443/abc", "https://example.com/abc"] {
            assert!(matches!(parts_address(start, bad), Err(Stop(_))), "{bad}");
        }
        assert!(parts_address("http://127.0.0.1:5000/uploads", "/uploads/abc").is_ok());
    }

    #[test]
    fn outside_ids_and_names_are_checked() {
        assert!(seg("65f1c0a9-e2_b.5").is_ok());
        for bad in ["", "a/b", "../x", "a?b", "a b"] {
            assert!(seg(bad).is_err(), "{bad}");
        }
        assert_eq!(platform_of("instagram-standalone"), Some("instagram"));
        assert_eq!(platform_of("YOUTUBE"), Some("youtube"));
        assert_eq!(platform_of("linkedin"), None);
        assert_eq!(said(&json!({"error": {"message": "Too\u{7} long"}})), "Too long");
    }
}
