//! Axum HTTP API + embedded Web Studio PWA.

use crate::audio_lib;
use crate::auth::{
    COOKIE_NAME, SESSION_TTL_SEC, check_rate_limit, clear_failed_login, client_ip, create_session_token, is_password_enabled, renewed_session_token, set_password,
    take_a_login_try, verify_headers_session, verify_password,
};
use crate::config::{Settings, backups_dir, load_settings, save_env_updates, uploads_dir};
use crate::db::{self, ClipRecord};
use crate::events;
use crate::harvester;
use crate::jobs;
use crate::learning::{self, dataset_summary};
use crate::posting;
use crate::publisher;
use crate::renderer::{encoder_name, list_plugins};
use crate::router::probe_endpoint;
use crate::telemetry;
use crate::updater;
use crate::util::{has_extension, sanitize_filename};
use crate::vault::{
    build_graph, consolidate_channel_rules, ensure_channel_vault, list_channels, list_notes, load_channel_profile, read_note_rel, resolve_wikilink, rule_views,
    save_channel_profile, save_note_rel, search_notes, slugify,
};
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path as AxPath, Query, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

#[derive(RustEmbed)]
#[folder = "assets/web/"]
struct WebAssets;

#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

/// Boxed error response (keeps `Result` small on the hot path).
pub struct ApiErr(Box<Response>);

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        *self.0
    }
}

type ApiResult = Result<Response, ApiErr>;

fn err_resp(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

fn err(code: StatusCode, msg: impl Into<String>) -> ApiErr {
    ApiErr(Box::new(err_resp(code, msg)))
}

fn bad(msg: impl Into<String>) -> ApiErr {
    err(StatusCode::BAD_REQUEST, msg)
}

fn not_found(msg: impl Into<String>) -> ApiErr {
    err(StatusCode::NOT_FOUND, msg)
}

/// Why a job couldn't be lined up. A clip that's still being changed is a conflict, not a mistake.
fn not_queued(why: String) -> ApiErr {
    err(if why == db::CLIP_BUSY { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST }, why)
}

fn ok(v: Value) -> ApiResult {
    Ok(Json(v).into_response())
}

fn accepted(v: Value) -> ApiResult {
    Ok((StatusCode::ACCEPTED, Json(v)).into_response())
}

// ---------------------------------------------------------------------------
// Middleware
// ---------------------------------------------------------------------------

/// Empty page shells. They hold nothing until the person has unlocked CutLoop.
const PAGES: &[&str] = &["/", "/studio", "/start", "/numbers", "/notes", "/address"];

/// Routes reachable without a session.
pub fn is_public_path(path: &str) -> bool {
    PAGES.contains(&path)
        || path == "/sw.js"
        || path == "/health"
        || path == "/api/auth/status"
        || path == "/api/auth/login"
        || path == "/api/auth/logout"
        || path == "/api/worker/heartbeat"
        || path.starts_with("/static/")
        || path.starts_with("/public/")
}

/// Is `host` (a `Host` header or Origin authority) one we serve without a password?
/// Domain names are refused unless explicitly allowed, which blocks DNS-rebinding attacks
/// where a malicious website resolves its own domain to 127.0.0.1 to drive the local API.
pub fn host_is_trusted(host: &str, s: &crate::config::Settings) -> bool {
    if host.is_empty() || crate::util::is_local_or_ip_host(host) {
        return true;
    }
    let bare = crate::util::host_without_port(host);
    if s.allowed_hosts.iter().any(|h| crate::util::host_without_port(h) == bare) {
        return true;
    }
    let base = crate::util::url_authority(&s.public_base_url).map(|a| crate::util::host_without_port(&a));
    let tunnel = crate::remote::active_tunnel_authority().map(|a| crate::util::host_without_port(&a));
    base.as_deref() == Some(bare.as_str()) || tunnel.as_deref() == Some(bare.as_str())
}

/// Passwordless-mode request filter: DNS-rebinding (Host) + cross-site form / fetch (Origin).
/// With a password set, sessions are host-bound `SameSite=Lax` cookies, which already defeat both.
pub fn open_mode_violation(method: &axum::http::Method, headers: &HeaderMap, s: &crate::config::Settings) -> Option<&'static str> {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_ascii_lowercase();
    if !host_is_trusted(&host, s) {
        return Some("Blocked: unknown Host header (DNS-rebinding protection). Set a Studio password or add the hostname to CUTLOOP_ALLOWED_HOSTS.");
    }
    let unsafe_method = !matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);
    if unsafe_method
        && let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !crate::util::url_authority(origin).is_some_and(|a| !host.is_empty() && a == host)
    {
        return Some("Blocked: cross-site request (Origin does not match this Studio).");
    }
    None
}

async fn guard(mut req: Request, next: Next) -> Response {
    let s = load_settings();
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    // Behind our own `cloudflared` tunnel every request arrives from loopback; use Cloudflare's
    // client IP so one internet attacker cannot lock the owner out of the login form.
    let cf_ip = (!s.trust_proxy && peer.is_some_and(|p| p.ip().is_loopback()) && crate::remote::cloudflare_tunnel_active())
        .then(|| req.headers().get("cf-connecting-ip").and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string()))
        .flatten()
        .filter(|v| v.parse::<std::net::IpAddr>().is_ok());
    let ip = cf_ip.unwrap_or_else(|| client_ip(req.headers(), peer, s.trust_proxy));
    req.extensions_mut().insert(ClientIp(ip));
    let path = req.uri().path().to_string();
    if !is_password_enabled()
        && let Some(why) = open_mode_violation(req.method(), req.headers(), &s)
    {
        tracing::warn!(path = %path, "{why}");
        return err_resp(StatusCode::FORBIDDEN, why);
    }
    if !is_public_path(&path) && !verify_headers_session(req.headers()) {
        return err_resp(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    // Opening a page or changing something means a person is here, so their login keeps going. The
    // rest a page also fetches by itself (even `/api/auth/status`, each time the live feed drops), and
    // one left open for a week isn't somebody using it.
    let used = PAGES.contains(&path.as_str()) || !matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);
    let renewed = if used { renewed_session_token(req.headers()).and_then(|t| session_cookie(&t, req.headers())) } else { None };
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    // Logging in, logging out and changing the password already said what the cookie should be.
    if let Some(c) = renewed.filter(|_| !h.contains_key(header::SET_COOKIE)) {
        h.insert(header::SET_COOKIE, c);
    }
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    if PAGES.contains(&path.as_str()) {
        h.insert(
            "content-security-policy",
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; worker-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'",
            ),
        );
    }
    resp
}

// ---------------------------------------------------------------------------
// Static, health, auth
// ---------------------------------------------------------------------------

/// The clip wall: the default, simple dashboard.
async fn index_html() -> Response {
    embedded_page("wall.html")
}

/// Setup, Numbers, Notes and Web address share one shell.
async fn hub_html() -> Response {
    embedded_page("hub.html")
}

/// The full Studio with every advanced tool.
async fn studio_html() -> Response {
    embedded_page("index.html")
}

fn embedded_page(name: &str) -> Response {
    match WebAssets::get(name) {
        Some(f) => ([(header::CACHE_CONTROL, "no-cache")], Html(String::from_utf8_lossy(&f.data).to_string())).into_response(),
        None => (StatusCode::NOT_FOUND, "page missing").into_response(),
    }
}

async fn static_asset(AxPath(path): AxPath<String>) -> impl IntoResponse {
    let clean = path.trim_start_matches('/');
    match WebAssets::get(clean) {
        Some(f) => {
            let mime = mime_guess::from_path(clean).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, "no-cache".to_string())], f.data.into_owned()).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

async fn health() -> impl IntoResponse {
    Json(json!({"ok": true, "service": "cutloop-rust", "version": env!("CARGO_PKG_VERSION"), "schema": db::schema_version()}))
}

async fn auth_status(headers: HeaderMap) -> impl IntoResponse {
    let limit = upload_limit_mb(load_settings().max_upload_mb, headers.contains_key("cf-ray"));
    Json(status_view(is_password_enabled(), verify_headers_session(&headers), limit))
}

/// Cloudflare turns away anything over 100 MB before it gets here. A little under that leaves room for the rest of the form.
fn upload_limit_mb(own: u64, through_cloudflare: bool) -> u64 {
    if through_cloudflare { own.min(95) } else { own }
}

fn status_view(password_enabled: bool, authenticated: bool, limit_mb: u64) -> Value {
    let mut v = json!({"password_enabled": password_enabled, "authenticated": authenticated});
    if authenticated {
        v["upload_max_mb"] = json!(limit_mb);
    }
    v
}

#[derive(Deserialize)]
struct LoginReq {
    password: String,
}

fn session_cookie(token: &str, headers: &HeaderMap) -> Option<HeaderValue> {
    let secure = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https");
    HeaderValue::from_str(&format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SEC}{}", if secure { "; Secure" } else { "" })).ok()
}

fn locked_out(mins: u64) -> Response {
    err_resp(StatusCode::TOO_MANY_REQUESTS, format!("Locked out. Try again in {mins} min."))
}

async fn auth_login(headers: HeaderMap, Extension(ClientIp(ip)): Extension<ClientIp>, Json(body): Json<LoginReq>) -> Response {
    if let Err(mins) = check_rate_limit(&ip) {
        return locked_out(mins);
    }
    // Locked because the settings can't be read, so no password would be right. Say that instead.
    if let Err(why) = crate::config::try_load_settings() {
        tracing::error!(error = %why, "login refused");
        let msg = if from_this_pc(&ip, &headers) { why } else { "CutLoop can't read its settings right now. Have a look on the computer it runs on.".into() };
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, msg);
    }
    if let Err(mins) = take_a_login_try(&ip) {
        return locked_out(mins);
    }
    // Checking a password takes a lot of work on purpose, so a flood of guesses would slow a game down.
    // One at a time from outside, and one at a time from this computer, which never waits for the others.
    static OUTSIDE: Semaphore = Semaphore::const_new(1);
    static HERE: Semaphore = Semaphore::const_new(1);
    let turn = if from_this_pc(&ip, &headers) { &HERE } else { &OUTSIDE }.acquire().await;
    let (pw, who) = (body.password, ip.clone());
    let valid = tokio::task::spawn_blocking(move || {
        // Held until the work is done, even if the person has gone.
        let _turn = turn;
        let right = verify_password(&pw);
        if right {
            clear_failed_login(&who);
        }
        right
    })
    .await
    .unwrap_or(false);
    if !valid {
        tracing::warn!(ip = %ip, "failed Studio login");
        return err_resp(StatusCode::UNAUTHORIZED, "Incorrect password.");
    }
    let mut resp = Json(json!({"ok": true})).into_response();
    if let Some(c) = session_cookie(&create_session_token(), &headers) {
        resp.headers_mut().insert(header::SET_COOKIE, c);
    }
    resp
}

async fn auth_logout() -> Response {
    let mut resp = Json(json!({"ok": true})).into_response();
    if let Ok(val) = HeaderValue::from_str(&format!("{COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_set_password(headers: HeaderMap, Json(body): Json<LoginReq>) -> Response {
    let pw = body.password;
    let res = tokio::task::spawn_blocking(move || set_password(&pw)).await;
    match res {
        Ok(Ok(())) => {
            // Immediately issue a valid session cookie so setting a password in the Setup Wizard
            // or Settings never locks the active user out on the very next request!
            let mut resp = Json(json!({"ok": true, "password_enabled": true, "authenticated": true})).into_response();
            if let Some(c) = session_cookie(&create_session_token(), &headers) {
                resp.headers_mut().insert(header::SET_COOKIE, c);
            }
            resp
        }
        Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, e),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Live events (SSE)
// ---------------------------------------------------------------------------

/// Live event stream. Each connection is fed by a small task that ends on shutdown, so
/// graceful shutdown never hangs on open Studio tabs.
async fn api_events() -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    let mut sub = events::subscribe();
    let mut shutdown = jobs::shutdown_signal();
    tokio::spawn(async move {
        let hello = Event::default().event("hello").data(json!({"version": updater::CURRENT_VERSION, "node": crate::config::node_id()}).to_string());
        if tx.send(Ok(hello)).await.is_err() || *shutdown.borrow() {
            return;
        }
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                r = sub.recv() => {
                    let ev = match r {
                        Ok(ev) => Event::default().event(ev.kind.clone()).id(ev.id.to_string()).json_data(&ev).unwrap_or_else(|_| Event::default().event("error").data("{}")),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Event::default().event("lagged").data("{}"),
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    if tx.send(Ok(ev)).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}

// ---------------------------------------------------------------------------
// System, telemetry, cleanup, backups
// ---------------------------------------------------------------------------

async fn api_system() -> ApiResult {
    let s = load_settings();
    // The one that really does the writing, which may have been picked on the front page.
    let writer = crate::router::editor_endpoint(None);
    let channels = list_channels();
    let clips = db::list_clips(None);
    let jobs = db::list_jobs(25);
    let total_dpo: u64 = channels.iter().map(|c| c["stats"]["dpo_pairs"].as_u64().unwrap_or(0)).sum();
    let total_refs: u64 = channels.iter().map(|c| c["stats"]["reference_shorts"].as_u64().unwrap_or(0)).sum();
    let snap = tokio::task::spawn_blocking(telemetry::snapshot).await.unwrap_or(json!({}));
    let gpu = snap["gpus"].get(0).cloned().unwrap_or(Value::Null);
    ok(json!({
        "platform": std::env::consts::OS,
        "version": updater::CURRENT_VERSION,
        "runtime": "Rust (native)",
        "encoder": encoder_name(),
        "gpu": gpu,
        "telemetry": snap,
        "queue_backend": s.queue_backend,
        "update": updater::get_status(),
        "plugins": list_plugins(),
        "stt": {"configured": crate::captions::stt_configured(), "provider": s.stt_provider},
        "models": {
            "editor": format!("{} · {}", writer.name.trim_start_matches("cli-"), writer.model),
            "vision": format!("{} · {}", s.vision_provider, s.vision_model),
            "teacher": if s.teacher_enabled { s.teacher_model } else { "Disabled ($0 local mode)".into() },
            "tts": s.tts_provider,
            "openpipe": s.openpipe_enabled
        },
        "counts": {
            "channels": channels.len(),
            "clips": clips.len(),
            "pending_clips": clips.iter().filter(|c| c.status == "pending").count(),
            "dpo_pairs": total_dpo,
            "reference_shorts": total_refs,
            "active_jobs": db::count_active_jobs()
        },
        "jobs": jobs
    }))
}

async fn api_telemetry() -> ApiResult {
    let snap = tokio::task::spawn_blocking(|| (telemetry::snapshot(), telemetry::storage(), telemetry::learning_curves())).await.map_err(|e| bad(e.to_string()))?;
    let models = telemetry::model_health().await;
    ok(json!({"system": snap.0, "storage": snap.1, "learning_curves": snap.2, "models": models}))
}

#[derive(Deserialize, Default)]
struct CleanupReq {
    #[serde(default = "def_true")]
    dry_run: bool,
}
fn def_true() -> bool {
    true
}

async fn api_cleanup(body: Option<Json<CleanupReq>>) -> ApiResult {
    let dry = body.map(|b| b.0.dry_run).unwrap_or(true);
    let res = tokio::task::spawn_blocking(move || telemetry::run_cleanup(dry)).await.map_err(|e| bad(e.to_string()))?;
    if !dry {
        tracing::info!(freed = res["freed_bytes"].as_u64().unwrap_or(0), "disk cleanup executed");
    }
    ok(res)
}

pub fn run_backup_now() -> Result<PathBuf, String> {
    let dest = backups_dir().join(format!("cutloop-{}.db", chrono::Utc::now().format("%Y%m%d")));
    db::backup_to(&dest)?;
    rotate_backups(load_settings().db_backup_keep.max(1));
    Ok(dest)
}

/// Keep only the newest `keep` daily backups.
pub fn rotate_backups(keep: usize) -> usize {
    let mut files: Vec<PathBuf> = std::fs::read_dir(backups_dir())
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.file_name().map(|n| n.to_string_lossy().starts_with("cutloop-")).unwrap_or(false) && has_extension(p, &["db"])).collect())
        .unwrap_or_default();
    files.sort();
    let mut removed = 0;
    while files.len() > keep {
        let p = files.remove(0);
        if std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

async fn api_backup() -> ApiResult {
    let p = tokio::task::spawn_blocking(run_backup_now).await.map_err(|e| bad(e.to_string()))?.map_err(bad)?;
    ok(json!({"ok": true, "path": p.to_string_lossy()}))
}

// ---------------------------------------------------------------------------
// Channels & references
// ---------------------------------------------------------------------------

async fn api_list_channels() -> ApiResult {
    ok(json!({"channels": list_channels()}))
}

#[derive(Deserialize)]
struct CreateChannelReq {
    display_name: String,
    #[serde(default)]
    handle: String,
    #[serde(default = "def_niche")]
    niche: String,
    #[serde(default)]
    purpose: String,
    #[serde(default)]
    bio: String,
    #[serde(default)]
    tone: String,
    #[serde(default)]
    default_pack_id: String,
    #[serde(default = "def_pipe")]
    pipeline: String,
    #[serde(default = "def_layout")]
    layout_mode: String,
    #[serde(default)]
    platforms: Vec<String>,
}
fn def_niche() -> String {
    "General Shorts".into()
}
fn def_pipe() -> String {
    "vod_clip".into()
}
fn def_layout() -> String {
    "auto".into()
}

fn apply_channel_meta(prof: &mut Value, body: &CreateChannelReq) {
    if !prof.is_object() {
        *prof = json!({});
    }
    if !body.display_name.trim().is_empty() {
        prof["display_name"] = json!(body.display_name.trim());
    }
    if !body.handle.trim().is_empty() {
        prof["handle"] = json!(body.handle.trim());
    }
    if !body.niche.trim().is_empty() {
        prof["niche"] = json!(body.niche.trim());
    }
    if !body.purpose.trim().is_empty() {
        prof["purpose"] = json!(body.purpose.trim());
    }
    if !body.bio.trim().is_empty() {
        prof["bio"] = json!(body.bio.trim());
    }
    if !body.tone.trim().is_empty() {
        prof["tone"] = json!(body.tone.trim());
    }
    if !body.default_pack_id.trim().is_empty() {
        prof["default_pack_id"] = json!(body.default_pack_id.trim());
    }
    if !body.pipeline.trim().is_empty() {
        prof["pipeline"] = json!(body.pipeline.trim());
    }
    if !body.platforms.is_empty() {
        prof["platforms"] = json!(body.platforms);
    }
    if !prof["layout"].is_object() {
        prof["layout"] = json!({});
    }
    if !body.layout_mode.trim().is_empty() {
        prof["layout"]["default_mode"] = json!(body.layout_mode.trim());
    }
}

async fn api_create_channel(Json(body): Json<CreateChannelReq>) -> ApiResult {
    if body.display_name.trim().is_empty() {
        return Err(bad("Channel name is required"));
    }
    let slug = slugify(&body.display_name);
    ensure_channel_vault(&slug, body.display_name.trim(), &body.niche, &body.pipeline, &body.platforms, &body.layout_mode);
    let mut prof = load_channel_profile(&slug);
    apply_channel_meta(&mut prof, &body);
    save_channel_profile(&slug, &prof).map_err(bad)?;
    let _ = consolidate_channel_rules(&slug);
    ok(json!({"ok": true, "slug": slug, "channels": list_channels()}))
}

async fn api_update_channel_meta(AxPath(slug): AxPath<String>, Json(body): Json<CreateChannelReq>) -> ApiResult {
    let cslug = slugify(&slug);
    ensure_channel_vault(&cslug, body.display_name.trim(), &body.niche, &body.pipeline, &body.platforms, &body.layout_mode);
    let mut prof = load_channel_profile(&cslug);
    apply_channel_meta(&mut prof, &body);
    save_channel_profile(&cslug, &prof).map_err(bad)?;
    let _ = consolidate_channel_rules(&cslug);
    ok(json!({"ok": true, "slug": cslug, "profile": prof, "channels": list_channels()}))
}

#[derive(Deserialize)]
struct UpdateProfileReq {
    profile: Value,
}

async fn api_update_profile(AxPath(slug): AxPath<String>, Json(body): Json<UpdateProfileReq>) -> ApiResult {
    save_channel_profile(&slug, &body.profile).map_err(bad)?;
    let _ = consolidate_channel_rules(&slug);
    ok(json!({"ok": true, "profile": load_channel_profile(&slug)}))
}

#[derive(Deserialize)]
struct RefUrlReq {
    channel_slug: String,
    url: String,
    #[serde(default)]
    label: String,
    #[serde(default = "def_true")]
    apply_to_profile: bool,
}

async fn api_ref_url(Json(body): Json<RefUrlReq>) -> ApiResult {
    if body.url.trim().is_empty() || body.channel_slug.trim().is_empty() {
        return Err(bad("channel_slug and url are required"));
    }
    // Never let a "URL" reach yt-dlp as a command-line option (e.g. `--exec=...`).
    let url = crate::util::validate_remote_media_url(&body.url).map_err(bad)?;
    let job = jobs::enqueue("reference_clone", &slugify(&body.channel_slug), "", json!({"channel_slug": body.channel_slug, "url": url, "label": body.label, "apply_to_profile": body.apply_to_profile}))
        .await
        .map_err(bad)?;
    accepted(json!({"ok": true, "job": job}))
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// Kept free while a file comes in, because everything else CutLoop saves needs room too.
const SPARE: u64 = GIB;
/// How often the free space is looked at again while a file comes in.
const LOOK_EVERY: u64 = 256 * MIB;
/// The words sent along with a file (channel, title and so on) are never longer than this.
const FIELD_MAX: usize = 64 * 1024;

/// A size the way the computer's own file window shows it.
fn size_text(bytes: u64) -> String {
    if bytes >= GIB { format!("{:.1} GB", bytes as f64 / GIB as f64) } else { format!("{} MB", bytes.div_ceil(MIB)) }
}

fn too_big(max: u64) -> ApiErr {
    err(StatusCode::PAYLOAD_TOO_LARGE, format!("This file is too big. CutLoop takes up to {} at a time. The limit is MAX_UPLOAD_MB in the .env file.", size_text(max)))
}

fn disk_full() -> ApiErr {
    err(StatusCode::INSUFFICIENT_STORAGE, "The disk is full, so the upload stopped. Free up some space, then try again.")
}

fn cut_off() -> ApiErr {
    bad("The connection dropped before the whole file arrived. Try again.")
}

fn save_failed(e: std::io::Error) -> ApiErr {
    if e.kind() == std::io::ErrorKind::StorageFull {
        return disk_full();
    }
    err(StatusCode::INTERNAL_SERVER_ERROR, format!("Couldn't save the file: {e}"))
}

/// Why an upload of `len` bytes would never fit, said before any of it is copied.
fn wont_fit(len: u64, max: u64, free: u64) -> Option<ApiErr> {
    // `len` counts the rest of the form too.
    if len > max.saturating_add(MIB) {
        return Some(too_big(max));
    }
    let need = len.saturating_add(SPARE);
    (need > free).then(|| {
        err(
            StatusCode::INSUFFICIENT_STORAGE,
            format!("This file needs {} of free space, counting 1 GB to spare, and there's {} left. Free up some space, then try again.", size_text(need), size_text(free)),
        )
    })
}

async fn free_bytes() -> u64 {
    let gb = tokio::task::spawn_blocking(|| crate::installer::free_disk_gb(&uploads_dir())).await.unwrap_or(f64::MAX);
    (gb * 1e9) as u64
}

/// A file that is still arriving. It is deleted when this goes away, so an upload that breaks off
/// leaves nothing behind. Once `move_into` has moved it there is nothing left to delete.
struct Incoming(PathBuf);

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Delete what a crash or a power cut left half copied. Anything younger may still be arriving.
fn sweep_incoming(dir: &Path) {
    let old = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(24 * 3600));
    for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && old(p)) {
        let _ = std::fs::remove_file(p);
    }
}

/// Stream one multipart file field straight to disk (no full-file buffering in RAM).
async fn save_field(mut field: axum::extract::multipart::Field<'_>, dest: &Path, max: u64) -> Result<u64, ApiErr> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(save_failed)?;
    }
    let mut f = tokio::fs::File::create(dest).await.map_err(save_failed)?;
    let (mut total, mut look_at) = (0u64, LOOK_EVERY);
    while let Some(chunk) = field.chunk().await.map_err(|_| cut_off())? {
        total += chunk.len() as u64;
        if total > max {
            return Err(too_big(max));
        }
        if total >= look_at {
            look_at = total + LOOK_EVERY;
            if free_bytes().await < SPARE {
                return Err(disk_full());
            }
        }
        f.write_all(&chunk).await.map_err(save_failed)?;
    }
    f.flush().await.map_err(save_failed)?;
    Ok(total)
}

/// The text fields of a form, and its file with the name it came with.
type Upload = (HashMap<String, String>, Option<(Incoming, String)>);

/// Read a multipart form: text fields into a map, the `file` field streamed into `incoming/`.
async fn read_upload(headers: &HeaderMap, mut mp: Multipart) -> Result<Upload, ApiErr> {
    let got = take_upload(headers, &mut mp).await;
    if got.is_err() {
        // A browser only looks at the answer once it has sent everything. Hanging up on it would show
        // "the upload stopped" instead of why, so let it finish for a while and keep none of it.
        tokio::spawn(tokio::time::timeout(Duration::from_secs(60), async move {
            while let Ok(Some(mut field)) = mp.next_field().await {
                while let Ok(Some(_)) = field.chunk().await {}
            }
        }));
    }
    got
}

async fn take_upload(headers: &HeaderMap, mp: &mut Multipart) -> Result<Upload, ApiErr> {
    let dir = uploads_dir().join("incoming");
    let d = dir.clone();
    let _ = tokio::task::spawn_blocking(move || sweep_incoming(&d)).await;
    let max = load_settings().max_upload_mb.saturating_mul(MIB);
    let len = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    if let Some(why) = wont_fit(len, max, free_bytes().await) {
        return Err(why);
    }
    let mut fields = HashMap::new();
    let mut file: Option<(Incoming, String)> = None;
    while let Some(mut field) = mp.next_field().await.map_err(|_| cut_off())? {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let fname = sanitize_filename(field.file_name().unwrap_or("upload.mp4"));
            let dest = Incoming(dir.join(format!("{}_{fname}", &Uuid::new_v4().simple().to_string()[..8])));
            if save_field(field, &dest.0, max).await? == 0 {
                return Err(bad("Uploaded file is empty"));
            }
            file = Some((dest, fname));
        } else {
            let mut text = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(|_| cut_off())? {
                text.extend_from_slice(&chunk);
                if text.len() > FIELD_MAX {
                    return Err(bad("One of the words sent with the file is far too long."));
                }
            }
            fields.insert(name, String::from_utf8_lossy(&text).into_owned());
        }
    }
    Ok((fields, file))
}

async fn move_into(src: Incoming, dir: &Path, name: &str) -> Result<PathBuf, ApiErr> {
    tokio::fs::create_dir_all(dir).await.map_err(save_failed)?;
    let dest = dir.join(name);
    if tokio::fs::rename(&src.0, &dest).await.is_err()
        && let Err(e) = tokio::fs::copy(&src.0, &dest).await
    {
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(save_failed(e));
    }
    Ok(dest)
}

async fn api_ref_upload(headers: HeaderMap, mp: Multipart) -> ApiResult {
    let (f, file) = read_upload(&headers, mp).await?;
    let (tmp, fname) = file.ok_or_else(|| bad("Attach a video file"))?;
    let cslug = slugify(f.get("channel_slug").map(String::as_str).unwrap_or(""));
    let dest = move_into(tmp, &uploads_dir().join("references").join(&cslug), &format!("ref_{}_{fname}", &Uuid::new_v4().simple().to_string()[..8])).await?;
    let job = jobs::enqueue(
        "reference_clone",
        &cslug,
        "",
        json!({"channel_slug": cslug, "path": dest.to_string_lossy(), "label": f.get("label").cloned().unwrap_or_default(), "apply_to_profile": f.get("apply_to_profile").map(|v| v != "false").unwrap_or(true)}),
    )
    .await
    .map_err(bad)?;
    accepted(json!({"ok": true, "job": job}))
}

// ---------------------------------------------------------------------------
// Clips, versions, critique, manual edits
// ---------------------------------------------------------------------------

fn media_url(clip_id: &str, version: i64) -> String {
    format!("/media/{clip_id}?ver={version}")
}

fn with_eye_urls(clip_id: &str, version: i64, vl: &Value) -> Value {
    let mut vl = vl.clone();
    if let Some(frames) = vl["frames"].as_array_mut() {
        for f in frames.iter_mut() {
            if let Some(file) = f["file"].as_str().map(String::from) {
                f["url"] = json!(format!("/media/{clip_id}/eyes/{version}/{file}"));
            }
        }
    }
    if let Some(sheet) = vl["contact_sheet"].as_str().map(String::from) {
        vl["contact_sheet_url"] = json!(format!("/media/{clip_id}/eyes/{version}/{sheet}"));
    }
    vl
}

pub fn clip_json(c: &ClipRecord) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or(json!({}));
    v["media_url"] = json!(if c.export_path.is_empty() { String::new() } else { media_url(&c.id, c.version) });
    v["vl_report"] = with_eye_urls(&c.id, c.version, &c.vl_report);
    v["feedback"] = json!(db::list_feedback(&c.id));
    v["has_thumbnail"] = json!(publisher::thumbnail_path(c).is_file());
    v
}

#[derive(Deserialize)]
struct ChannelQuery {
    #[serde(default)]
    channel: String,
    #[serde(default)]
    q: String,
}

async fn api_list_clips(Query(q): Query<ChannelQuery>) -> ApiResult {
    let list = db::list_clips(if q.channel.is_empty() { None } else { Some(&q.channel) });
    ok(json!({"clips": list.iter().map(clip_json).collect::<Vec<_>>()}))
}

async fn api_get_clip(AxPath(id): AxPath<String>) -> ApiResult {
    let c = db::get_clip(&id).ok_or_else(|| not_found("Clip not found"))?;
    ok(json!({"clip": clip_json(&c)}))
}

async fn api_import_clip(headers: HeaderMap, mp: Multipart) -> ApiResult {
    let (f, file) = read_upload(&headers, mp).await?;
    let (tmp, fname) = file.ok_or_else(|| bad("Attach a video file"))?;
    let cslug = slugify(f.get("channel_slug").map(String::as_str).unwrap_or("starter"));
    let clip_id = learning::new_clip_id(&cslug);
    let src = move_into(tmp, &uploads_dir().join("sources").join(&cslug), &format!("{clip_id}_{fname}")).await?;
    let get = |k: &str, d: &str| f.get(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| d.to_string());
    let payload = json!({
        "clip_id": clip_id,
        "channel_slug": cslug,
        "title": get("title", "Imported Short"),
        "pipeline": get("pipeline", "vod_clip"),
        "layout_mode": get("layout_mode", "auto"),
        "source_path": src.to_string_lossy()
    });
    let job = jobs::enqueue("import_render", &cslug, &clip_id, payload).await.map_err(bad)?;
    accepted(json!({"ok": true, "clip_id": clip_id, "job": job}))
}

#[derive(Deserialize)]
struct CritiqueReq {
    #[serde(default = "def_reedit")]
    verdict: String,
    #[serde(default)]
    critique: String,
    #[serde(default)]
    force_teacher: bool,
}
fn def_reedit() -> String {
    "RE_EDIT".into()
}

/// Stop everything lined up for a clip. Returns the accounts where it is out, or may still go out.
async fn stop_posts(clip_id: String) -> Vec<String> {
    // Nobody knows whether these went out, so there is nothing to take back, only something to check.
    let unsure = |p: &db::ScheduledPost| p.status == "unknown" || (p.status == "failed" && p.last_error.contains("before you try again"));
    let live: Vec<_> = db::scheduled_posts_in(&["scheduled", "ready", "handed", "posting", "unknown", "failed"])
        .into_iter()
        .filter(|p| p.clip_id == clip_id && (p.status != "failed" || unsure(p)))
        .collect();
    let stopped = futures_util::future::join_all(live.iter().map(|p| async move {
        !unsure(p)
            && match posting::cancel(&p.id).await {
                Ok(()) => true,
                // Somebody else took it off first, or "Throw away" was tapped twice.
                Err(_) if db::get_scheduled_post(&p.id).is_none() => true,
                Err(e) => {
                    tracing::warn!(post = %p.id, "a thrown away clip may still go out: {e}");
                    false
                }
            }
    }))
    .await;
    let mut names: Vec<String> = Vec::new();
    for (p, _) in live.iter().zip(stopped).filter(|(_, ok)| !ok) {
        let name = db::get_social_account(&p.account_id).map_or("an account you removed".to_string(), |a| a.account_name);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Asking for a change to a clip that was thrown away means the person wants it back. This has to
/// happen before the change is queued: a new version of a thrown away clip stays thrown away.
fn bring_back(clip: &ClipRecord) -> Result<(), ApiErr> {
    if clip.status == "trashed" {
        db::upsert_clip(&ClipRecord { status: "pending".into(), ..clip.clone() }).map_err(bad)?;
    }
    Ok(())
}

async fn api_critique(AxPath(clip_id): AxPath<String>, Json(body): Json<CritiqueReq>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let verdict = body.verdict.to_uppercase();
    match verdict.as_str() {
        "APPROVE" | "TRASH" => {
            learning::apply_verdict(&clip_id, &verdict, body.critique.trim()).map_err(bad)?;
            // On its own task, so closing the page straight after doesn't leave half of them lined up.
            let still_up = if verdict == "TRASH" { tokio::spawn(stop_posts(clip_id.clone())).await.map_err(|e| bad(e.to_string()))? } else { Vec::new() };
            ok(json!({"ok": true, "clip": clip_json(&db::get_clip(&clip_id).unwrap_or(clip)), "still_up": still_up}))
        }
        "RE_EDIT" => {
            if body.critique.trim().is_empty() {
                return Err(bad("Write what needs fixing (e.g. 'music too loud')"));
            }
            bring_back(&clip)?;
            let job = jobs::enqueue(
                "critique",
                &clip.channel_slug,
                &clip_id,
                json!({"clip_id": clip_id, "verdict": "RE_EDIT", "critique": body.critique.trim(), "force_teacher": body.force_teacher}),
            )
            .await
            .map_err(not_queued)?;
            accepted(json!({"ok": true, "job": job}))
        }
        other => Err(bad(format!("Unknown verdict {other}"))),
    }
}

async fn api_versions(AxPath(clip_id): AxPath<String>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let versions: Vec<Value> = db::list_versions(&clip_id)
        .into_iter()
        .map(|v| {
            json!({
                "version": v.version,
                "media_url": media_url(&clip_id, v.version),
                "available": Path::new(&v.export_path).is_file(),
                "note": v.note,
                "engine": v.engine,
                "created_at": v.created_at,
                "plan": v.plan,
                "probes": v.probes,
                "vl_report": with_eye_urls(&clip_id, v.version, &v.vl_report)
            })
        })
        .collect();
    ok(json!({"clip_id": clip_id, "current": clip.version, "versions": versions}))
}

#[derive(Deserialize)]
struct ManualEditReq {
    plan: Value,
    #[serde(default)]
    note: String,
}

async fn api_manual_edit(AxPath(clip_id): AxPath<String>, Json(body): Json<ManualEditReq>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    if !body.plan.is_object() {
        return Err(bad("plan must be an object"));
    }
    bring_back(&clip)?;
    let note = if body.note.trim().is_empty() { "Manual timeline / crop edit".to_string() } else { body.note.trim().to_string() };
    let job = jobs::enqueue("manual_edit", &clip.channel_slug, &clip_id, json!({"clip_id": clip_id, "plan": body.plan, "note": note})).await.map_err(not_queued)?;
    accepted(json!({"ok": true, "job": job}))
}

#[derive(Deserialize)]
struct FrameQuery {
    #[serde(default)]
    t: f64,
    #[serde(default = "def_frame_w")]
    w: u32,
}
fn def_frame_w() -> u32 {
    640
}

async fn api_source_frame(AxPath(clip_id): AxPath<String>, Query(q): Query<FrameQuery>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let src = PathBuf::from(&clip.source_path);
    if !src.is_file() {
        return Err(not_found("Source media missing"));
    }
    let out = crate::util::tokio_cmd("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{:.3}", q.t.max(0.0)), "-i"])
        .arg(&src)
        .args(["-frames:v", "1", "-vf", &format!("scale={}:-2", q.w.clamp(160, 1920)), "-f", "image2", "-c:v", "mjpeg", "pipe:1"])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| bad(format!("ffmpeg unavailable: {e}")))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(bad("Could not extract a frame at that time"));
    }
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "max-age=60")], out.stdout).into_response())
}

async fn api_source_info(AxPath(clip_id): AxPath<String>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let src = PathBuf::from(&clip.source_path);
    let meta = tokio::task::spawn_blocking(move || crate::probes::ffprobe_json(&src)).await.unwrap_or(json!({}));
    let v = meta["streams"].as_array().and_then(|a| a.iter().find(|s| s["codec_type"] == "video")).cloned().unwrap_or(json!({}));
    ok(json!({"width": v["width"], "height": v["height"], "duration_sec": crate::probes::duration_from_meta(&meta), "plan": clip.plan}))
}

// ---------------------------------------------------------------------------
// Media streaming (HTTP 206 ranges, async chunked)
// ---------------------------------------------------------------------------

/// Parse a single `Range: bytes=...` header. `Err(())` = unsatisfiable (416).
pub fn parse_range(spec: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let s = spec.trim().strip_prefix("bytes=")?;
    let first = s.split(',').next()?.trim();
    let (a, b) = first.split_once('-')?;
    if size == 0 {
        return Some(Err(()));
    }
    let r = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return Some(Err(()));
        }
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end: u64 = if b.is_empty() { size - 1 } else { b.parse::<u64>().ok()?.min(size - 1) };
        if start >= size || start > end {
            return Some(Err(()));
        }
        (start, end)
    };
    Some(Ok(r))
}

pub async fn stream_file(path: &Path, headers: &HeaderMap, content_type: &str) -> Response {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return (StatusCode::NOT_FOUND, "File missing").into_response();
    };
    let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| parse_range(r, size));
    let (status, start, end) = match range {
        Some(Ok((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
        Some(Err(())) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(Body::empty())
                .unwrap_or_default();
        }
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Seek failed").into_response();
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
    tokio::spawn(async move {
        let mut remaining = len;
        let mut buf = vec![0u8; 256 * 1024];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            match file.read(&mut buf[..want]).await {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    if tx.send(Ok(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });
    let mut b = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        b = b.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    b.body(Body::from_stream(ReceiverStream::new(rx))).unwrap_or_default()
}

#[derive(Deserialize)]
struct VerQuery {
    #[serde(default)]
    ver: Option<i64>,
}

async fn stream_media(headers: HeaderMap, AxPath(clip_id): AxPath<String>, Query(q): Query<VerQuery>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, "Clip not found").into_response();
    };
    let path = match q.ver.filter(|v| *v != clip.version) {
        Some(v) => match db::get_version(&clip_id, v) {
            Some(cv) => cv.export_path,
            None => return (StatusCode::NOT_FOUND, "Version not found").into_response(),
        },
        None => clip.export_path,
    };
    stream_file(Path::new(&path), &headers, "video/mp4").await
}

async fn eyes_frame(AxPath((clip_id, ver, file)): AxPath<(String, i64, String)>) -> Response {
    let export = match db::get_version(&clip_id, ver) {
        Some(v) => v.export_path,
        None => match db::get_clip(&clip_id).filter(|c| c.version == ver) {
            Some(c) => c.export_path,
            None => return (StatusCode::NOT_FOUND, "Version not found").into_response(),
        },
    };
    let clean = sanitize_filename(&file);
    if !has_extension(Path::new(&clean), &["jpg", "jpeg", "png"]) {
        return (StatusCode::BAD_REQUEST, "Invalid frame").into_response();
    }
    let p = learning::eyes_dir(Path::new(&export)).join(clean);
    match tokio::fs::read(&p).await {
        Ok(b) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "max-age=3600")], b).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Frame missing").into_response(),
    }
}

async fn clip_thumb(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, "Clip not found").into_response();
    };
    let path = publisher::thumbnail_path(&clip);
    if !path.is_file() {
        // Made the first time someone looks; a wall of clips asks for many at once, so take turns.
        static BUSY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let _turn = BUSY.acquire().await;
        if !path.is_file() {
            let _ = publisher::pick_thumbnail(&clip).await;
        }
    }
    match tokio::fs::read(&path).await {
        Ok(b) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-cache")], b).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "No thumbnail yet").into_response(),
    }
}

#[derive(Deserialize)]
struct SignedQuery {
    v: i64,
    exp: u64,
    sig: String,
}

/// Signed, time-limited public links (webhooks / Buffer can fetch media without a session).
async fn public_media(headers: HeaderMap, AxPath((clip_id, kind)): AxPath<(String, String)>, Query(q): Query<SignedQuery>) -> Response {
    if !publisher::verify_media_signature(&clip_id, &kind, q.v, q.exp, &q.sig) {
        return (StatusCode::FORBIDDEN, "Invalid or expired link").into_response();
    }
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, "Clip not found").into_response();
    };
    match kind.as_str() {
        "video" => {
            let path = if q.v == clip.version { clip.export_path.clone() } else { db::get_version(&clip_id, q.v).map(|v| v.export_path).unwrap_or_default() };
            stream_file(Path::new(&path), &headers, "video/mp4").await
        }
        "thumb" => stream_file(&publisher::thumbnail_path(&clip), &headers, "image/jpeg").await,
        _ => (StatusCode::NOT_FOUND, "Unknown media kind").into_response(),
    }
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default = "def_limit")]
    limit: usize,
}
fn def_limit() -> usize {
    50
}

async fn api_jobs(Query(q): Query<LimitQuery>) -> ApiResult {
    ok(json!({"jobs": db::list_jobs(q.limit.clamp(1, 500)), "capacity": jobs::worker_capacity(), "busy": jobs::busy_workers()}))
}

async fn api_job(AxPath(id): AxPath<String>) -> ApiResult {
    let j = db::get_job(&id).ok_or_else(|| not_found("Job not found"))?;
    ok(json!({"job": j}))
}

async fn api_job_retry(AxPath(id): AxPath<String>) -> ApiResult {
    let j = jobs::retry(&id).await.map_err(not_queued)?;
    accepted(json!({"ok": true, "job": j}))
}

// ---------------------------------------------------------------------------
// Taste Vault
// ---------------------------------------------------------------------------

async fn api_vault_graph(Query(q): Query<ChannelQuery>) -> ApiResult {
    ok(build_graph(if q.channel.is_empty() { None } else { Some(&q.channel) }))
}

async fn api_vault_notes(Query(q): Query<ChannelQuery>) -> ApiResult {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    let notes = if q.q.trim().is_empty() { list_notes(ch) } else { search_notes(&q.q, ch, 40) };
    let slim: Vec<Value> = notes
        .iter()
        .map(|n| json!({"rel_path": n.rel_path, "id": n.id, "title": n.title, "tags": n.tags, "links": n.links, "status": n.status(), "mtime": n.mtime}))
        .collect();
    ok(json!({"notes": slim}))
}

#[derive(Deserialize)]
struct NotePathQuery {
    path: String,
}

async fn api_get_note(Query(q): Query<NotePathQuery>) -> ApiResult {
    let n = read_note_rel(&q.path).ok_or_else(|| not_found("Note not found"))?;
    ok(json!({"note": n}))
}

#[derive(Deserialize)]
struct SaveNoteReq {
    path: String,
    raw: String,
}

async fn api_save_note(Json(body): Json<SaveNoteReq>) -> ApiResult {
    let n = save_note_rel(&body.path, &body.raw).map_err(bad)?;
    ok(json!({"ok": true, "note": n}))
}

#[derive(Deserialize)]
struct ResolveQuery {
    stem: String,
    #[serde(default)]
    channel: String,
}

async fn api_resolve_link(Query(q): Query<ResolveQuery>) -> ApiResult {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    let p = resolve_wikilink(&q.stem, ch).or_else(|| resolve_wikilink(&q.stem, None)).ok_or_else(|| not_found("No note for that [[link]]"))?;
    ok(json!({"path": p}))
}

async fn api_rules(Query(q): Query<ChannelQuery>) -> ApiResult {
    if q.channel.is_empty() {
        return Err(bad("channel is required"));
    }
    ok(json!({"rules": rule_views(&q.channel)}))
}

async fn api_consolidate(AxPath(slug): AxPath<String>) -> ApiResult {
    let c = consolidate_channel_rules(&slug).map_err(bad)?;
    ok(json!({"ok": true, "compiled": c}))
}

async fn api_datasets(AxPath(slug): AxPath<String>) -> ApiResult {
    ok(dataset_summary(&slug))
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

pub const PROVIDER_KEYS: &[&str] = &[
    "EDITOR_PROVIDER", "EDITOR_BASE_URL", "EDITOR_API_KEY", "EDITOR_MODEL",
    "VISION_PROVIDER", "VISION_BASE_URL", "VISION_API_KEY", "VISION_MODEL", "VISION_CONTACT_SHEET", "VISION_SEND_AUDIO",
    "TEACHER_ENABLED", "TEACHER_BASE_URL", "TEACHER_API_KEY", "TEACHER_MODEL",
    "OPENPIPE_ENABLED", "OPENPIPE_BASE_URL", "OPENPIPE_API_KEY",
    "TTS_PROVIDER", "ELEVENLABS_API_KEY", "ELEVENLABS_VOICE_ID",
    "FISH_API_KEY", "FISH_VOICE_ID", "FISH_PAID", "AZURE_SPEECH_KEY", "AZURE_SPEECH_REGION", "AZURE_SPEECH_VOICE", "SYSTEM_VOICE",
    "STT_PROVIDER", "STT_BASE_URL", "STT_API_KEY", "STT_MODEL", "WHISPER_CPP_BIN", "WHISPER_CPP_MODEL",
    "QUEUE_BACKEND", "REDIS_URL", "MAX_CONCURRENT_WORKERS", "WORKER_NODE_ID", "VIDEO_ENCODER", "MAX_UPLOAD_MB",
    "UPDATE_CHECK_ENABLED", "AUTO_UPDATE", "UPDATE_CHECK_INTERVAL_MIN", "UPDATE_REPO",
    "CUTLOOP_TRUST_PROXY", "DB_BACKUP_KEEP", "TELEMETRY_INTERVAL_SEC",
    "PUBLIC_BASE_URL", "PUBLISH_WEBHOOK_URL", "PUBLISH_WEBHOOK_SECRET", "BUFFER_ACCESS_TOKEN",
    "YOUTUBE_CLIENT_ID", "YOUTUBE_CLIENT_SECRET", "YOUTUBE_REFRESH_TOKEN", "YOUTUBE_PRIVACY",
    "ONBOARDING_COMPLETED", "AGENT_TEAM_PRESET", "AGENT_COUNT", "TARGET_CHANNELS", "AGENT_ROLE_MODELS_JSON",
    "DISCORD_WEBHOOK_URL", "TELEGRAM_BOT_TOKEN", "TELEGRAM_CHAT_ID",
    "TTS_BASE_URL", "TTS_API_KEY", "TTS_VOICE", "PEXELS_API_KEY", "PIXABAY_API_KEY",
    "WORKER_HUB_TOKEN", "AUTO_LORA_ENABLED", "AUTO_LORA_MIN_PAIRS", "BACKUP_SYNC_DIR",
    "REMOTE_TUNNEL_MODE", "CLOUDFLARE_TUNNEL_TOKEN", "AUTO_POST_APPROVED", "POSTS_PER_DAY_DEFAULT",
    "CLOUD_STORAGE_PROVIDER", "CLOUD_STORAGE_REMOTE",
    "LLAMACPP_CTX_SIZE", "LLAMACPP_MAX_TOKENS", "LLAMACPP_GPU_LAYERS",
    "ZERNIO_API_KEY", "ZERNIO_BASE_URL", "PUBLISH_DRIVER_CHAIN", "CHROME_BINARY_PATH", "CHROME_DRY_RUN",
    "COMFYUI_BASE_URL", "COMFYUI_IMAGE_MODEL", "COMFYUI_VIDEO_MODEL", "IMAGE_GEN_BASE_URL", "IMAGE_GEN_API_KEY",
    "OLLAMA_NUM_CTX", "SWARM_EXECUTION_MODE", "SWARM_MAX_AGENTS_PER_CLIP", "SWARM_AUTO_PARALLEL_THRESHOLD",
    "MAX_KV_SLOTS", "VLLM_CHANNEL_LORA_MAP",
];

async fn api_get_providers() -> ApiResult {
    let s = load_settings();
    ok(json!({
        "editor_provider": s.editor_provider, "editor_base_url": s.editor_base_url, "editor_model": s.editor_model,
        "editor_has_key": !s.editor_api_key.is_empty() && s.editor_api_key != "ollama" && s.editor_api_key != "local",
        "vision_provider": s.vision_provider, "vision_base_url": s.vision_base_url, "vision_model": s.vision_model,
        "vision_has_key": !s.vision_api_key.is_empty() && s.vision_api_key != "ollama" && s.vision_api_key != "local",
        "vision_contact_sheet": s.vision_contact_sheet, "vision_send_audio": s.vision_send_audio,
        "teacher_enabled": s.teacher_enabled, "teacher_base_url": s.teacher_base_url, "teacher_model": s.teacher_model, "teacher_has_key": !s.teacher_api_key.is_empty(),
        "openpipe_enabled": s.openpipe_enabled, "openpipe_base_url": s.openpipe_base_url, "openpipe_has_key": !s.openpipe_api_key.is_empty(),
        "tts_provider": s.tts_provider, "elevenlabs_voice_id": s.elevenlabs_voice_id, "elevenlabs_has_key": !s.elevenlabs_api_key.is_empty(),
        "stt_provider": s.stt_provider, "stt_base_url": s.stt_base_url, "stt_model": s.stt_model, "stt_has_key": !s.stt_api_key.is_empty(),
        "whisper_cpp_bin": s.whisper_cpp_bin, "whisper_cpp_model": s.whisper_cpp_model, "stt_configured": crate::captions::stt_configured(),
        "queue_backend": s.queue_backend, "redis_url_set": !s.redis_url.is_empty(), "max_concurrent_workers": s.max_concurrent_workers, "worker_node_id": s.worker_node_id,
        "video_encoder": s.video_encoder, "max_upload_mb": s.max_upload_mb,
        "update_check_enabled": s.update_check_enabled, "auto_update": s.auto_update, "update_check_interval_min": s.update_check_interval_min, "update_repo": s.update_repo,
        "trust_proxy": s.trust_proxy, "db_backup_keep": s.db_backup_keep,
        "public_base_url": s.public_base_url, "publish_webhook_url": s.publish_webhook_url, "webhook_has_secret": !s.publish_webhook_secret.is_empty(),
        "buffer_has_token": !s.buffer_access_token.is_empty(),
        "youtube_configured": !s.youtube_client_id.is_empty() && !s.youtube_client_secret.is_empty() && !s.youtube_refresh_token.is_empty(),
        "youtube_privacy": s.youtube_privacy,
        "onboarding_completed": s.onboarding_completed,
        "agent_team_preset": s.agent_team_preset, "agent_count": s.agent_count, "target_channels": s.target_channels,
        "discord_configured": !s.discord_webhook_url.is_empty(), "telegram_configured": !s.telegram_bot_token.is_empty() && !s.telegram_chat_id.is_empty(),
        "tts_base_url": s.tts_base_url, "tts_voice": s.tts_voice,
        "pexels_configured": !s.pexels_api_key.is_empty(), "pixabay_configured": !s.pixabay_api_key.is_empty(),
        "auto_lora_enabled": s.auto_lora_enabled, "auto_lora_min_pairs": s.auto_lora_min_pairs,
        "cloud_storage_provider": s.cloud_storage_provider, "cloud_storage_remote": s.cloud_storage_remote,
        "remote_tunnel_mode": s.remote_tunnel_mode, "cloudflare_has_token": !s.cloudflare_tunnel_token.is_empty(),
        "auto_post_approved": s.auto_post_approved, "posts_per_day_default": s.posts_per_day_default,
        "llamacpp_ctx_size": s.llamacpp_ctx_size, "llamacpp_max_tokens": s.llamacpp_max_tokens, "llamacpp_gpu_layers": s.llamacpp_gpu_layers,
        "zernio_configured": !s.zernio_api_key.is_empty(), "zernio_base_url": s.zernio_base_url,
        "publish_driver_chain": s.publish_driver_chain, "chrome_dry_run": s.chrome_dry_run,
        "comfyui_base_url": s.comfyui_base_url, "comfyui_image_model": s.comfyui_image_model, "comfyui_video_model": s.comfyui_video_model,
        "image_gen_base_url": s.image_gen_base_url, "image_gen_has_key": !s.image_gen_api_key.is_empty()
    }))
}

#[derive(Deserialize)]
struct UpdateProvidersReq {
    updates: HashMap<String, String>,
}

/// Settings that name a program to run, or where updates come from. Whoever can change one can run
/// anything on this computer, so being signed in from somewhere else isn't enough.
pub const THIS_PC_ONLY: &[&str] = &["WHISPER_CPP_BIN", "CHROME_BINARY_PATH", "UPDATE_REPO"];

/// Did this come from the computer CutLoop runs on? A tunnel or proxy on the same computer also
/// connects from here, but it passes on who is really asking or the outside address they used.
fn from_this_pc(ip: &str, headers: &HeaderMap) -> bool {
    let here = |v: &str| v == "localhost" || v.parse::<std::net::IpAddr>().is_ok_and(|a| a.to_canonical().is_loopback());
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).map(crate::util::host_without_port);
    let passed_on = ["cf-connecting-ip", "cf-ray", "x-forwarded-for", "x-forwarded-host", "x-real-ip", "forwarded"].iter().any(|h| headers.contains_key(*h));
    here(ip) && !passed_on && host.is_none_or(|h| here(&h))
}

/// The settings in `updates` that would change something only this computer may change. A form that
/// sends the old value along is fine.
fn locked_changes(s: &Settings, updates: &HashMap<String, String>) -> Vec<&'static str> {
    let now = |k: &str| match k {
        "WHISPER_CPP_BIN" => &s.whisper_cpp_bin,
        "CHROME_BINARY_PATH" => &s.chrome_binary_path,
        _ => &s.update_repo,
    };
    THIS_PC_ONLY.iter().copied().filter(|k| updates.get(*k).is_some_and(|v| v.trim() != now(k))).collect()
}

/// Same scheme, host and port. Comparing the text would let `api.openai.com.example.net` pass.
fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a.trim()), reqwest::Url::parse(b.trim())) {
        (Ok(x), Ok(y)) if x.origin().is_tuple() && y.origin().is_tuple() => x.origin() == y.origin(),
        _ => a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/'),
    }
}

/// The keys CutLoop fills in for programs on this computer that don't need one.
fn real_key(k: &str) -> bool {
    !matches!(k.trim(), "" | "ollama" | "local")
}

/// What has to change along with a new AI choice. A saved key stays with the address it was saved
/// for: a new address without its own key gets none. And picking another writing AI undoes the one
/// picked on the front page, which would win otherwise. Returns the keys that were dropped.
pub fn settle_ai_choice(s: &Settings, updates: &mut HashMap<String, String>) -> Vec<&'static str> {
    let homes = [
        ("EDITOR_BASE_URL", &s.editor_base_url, "EDITOR_API_KEY", &s.editor_api_key),
        ("VISION_BASE_URL", &s.vision_base_url, "VISION_API_KEY", &s.vision_api_key),
        ("TEACHER_BASE_URL", &s.teacher_base_url, "TEACHER_API_KEY", &s.teacher_api_key),
        ("OPENPIPE_BASE_URL", &s.openpipe_base_url, "OPENPIPE_API_KEY", &s.openpipe_api_key),
        ("STT_BASE_URL", &s.stt_base_url, "STT_API_KEY", &s.stt_api_key),
        ("TTS_BASE_URL", &s.tts_base_url, "TTS_API_KEY", &s.tts_api_key),
        ("ZERNIO_BASE_URL", &s.zernio_base_url, "ZERNIO_API_KEY", &s.zernio_api_key),
        ("IMAGE_GEN_BASE_URL", &s.image_gen_base_url, "IMAGE_GEN_API_KEY", &s.image_gen_api_key),
    ];
    let mut dropped = Vec::new();
    for (url, old_url, key, old_key) in homes {
        let moved = updates.get(url).is_some_and(|v| !same_origin(v, old_url));
        if moved && real_key(old_key) && updates.get(key).is_none_or(|k| k.trim().is_empty()) {
            updates.insert(key.into(), String::new());
            dropped.push(key);
        }
    }
    let other = |k: &str, old: &str| updates.get(k).is_some_and(|v| v.trim().trim_end_matches('/') != old.trim_end_matches('/'));
    if other("EDITOR_PROVIDER", &s.editor_provider) || other("EDITOR_BASE_URL", &s.editor_base_url) || other("EDITOR_MODEL", &s.editor_model) {
        updates.insert("WRITER".into(), String::new());
    }
    dropped
}

async fn api_save_providers(headers: HeaderMap, Extension(ClientIp(ip)): Extension<ClientIp>, Json(body): Json<UpdateProvidersReq>) -> ApiResult {
    let allowed: HashSet<&str> = PROVIDER_KEYS.iter().copied().collect();
    let rejected: Vec<String> = body.updates.keys().filter(|k| !allowed.contains(k.as_str())).cloned().collect();
    let mut filtered: HashMap<String, String> = body.updates.into_iter().filter(|(k, _)| allowed.contains(k.as_str())).collect();
    let s = load_settings();
    let locked = locked_changes(&s, &filtered);
    if !locked.is_empty() && !from_this_pc(&ip, &headers) {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("Nothing was saved. {} can only be changed on the computer CutLoop runs on. Open CutLoop there, or change it in the .env file.", locked.join(" and ")),
        ));
    }
    let dropped = settle_ai_choice(&s, &mut filtered);
    save_env_updates(&filtered).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    telemetry::invalidate_model_cache().await;
    let mut keys: Vec<&String> = filtered.keys().collect();
    keys.sort();
    ok(json!({"ok": true, "updated_keys": keys, "rejected_keys": rejected, "cleared_keys": dropped, "restart_needed": filtered.keys().any(|k| ["QUEUE_BACKEND", "MAX_CONCURRENT_WORKERS", "REDIS_URL", "VIDEO_ENCODER"].contains(&k.as_str()))}))
}

#[derive(Deserialize)]
struct TestProvReq {
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    role: String,
}

async fn api_test_provider(Json(body): Json<TestProvReq>) -> ApiResult {
    let s = load_settings();
    let typed = body.api_key.trim();
    if !typed.is_empty() && typed != "local" {
        return ok(probe_endpoint(&body.base_url, typed).await);
    }
    // A saved key only ever goes back to the address it was saved for.
    let (editor, vision) = ((&s.editor_base_url, &s.editor_api_key), (&s.vision_base_url, &s.vision_api_key));
    let saved = match body.role.as_str() {
        "vision" => vec![vision],
        "editor" => vec![editor],
        _ => vec![editor, vision],
    };
    let key = saved.iter().find(|(url, _)| same_origin(url, &body.base_url)).map(|(_, k)| k.as_str());
    let mut v = probe_endpoint(&body.base_url, key.unwrap_or("")).await;
    if key.is_none_or(|k| !real_key(k)) && matches!(v["status"].as_u64(), Some(401 | 403)) {
        v["error"] = json!("This address needs its own key. Paste it, then test again.");
    }
    ok(v)
}

// ---------------------------------------------------------------------------
// Auto-updater
// ---------------------------------------------------------------------------

async fn api_update_status() -> ApiResult {
    ok(serde_json::to_value(updater::get_status()).unwrap_or(json!({})))
}

async fn api_update_check() -> ApiResult {
    ok(serde_json::to_value(updater::check_for_updates().await).unwrap_or(json!({})))
}

#[derive(Deserialize, Default)]
struct ApplyUpdateReq {
    #[serde(default)]
    force: bool,
}

async fn api_update_apply(body: Option<Json<ApplyUpdateReq>>) -> ApiResult {
    let force = body.map(|b| b.0.force).unwrap_or(false);
    let active = db::count_active_jobs();
    if active > 0 && !force {
        return Err(err(StatusCode::CONFLICT, format!("{active} job(s) are queued or running — wait for them to finish, or force the update.")));
    }
    let st = updater::apply_update(force).await.map_err(bad)?;
    let restarting = st.status == "updated_pending_restart";
    if restarting {
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            updater::trigger_restart();
        });
    }
    ok(json!({"ok": true, "restarting": restarting, "update": st}))
}

// ---------------------------------------------------------------------------
// BGM / SFX asset library
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AssetQuery {
    #[serde(default)]
    channel: String,
    #[serde(default)]
    path: String,
}

async fn api_assets(Query(q): Query<AssetQuery>) -> ApiResult {
    let ch = q.channel.clone();
    let list = tokio::task::spawn_blocking(move || audio_lib::list_assets(if ch.is_empty() { None } else { Some(ch.as_str()) })).await.unwrap_or_default();
    ok(json!({"assets": list}))
}

async fn api_asset_upload(headers: HeaderMap, mp: Multipart) -> ApiResult {
    let (f, file) = read_upload(&headers, mp).await?;
    let (tmp, fname) = file.ok_or_else(|| bad("Attach an audio file"))?;
    let kind = f.get("kind").cloned().unwrap_or_else(|| "bgm".into());
    let ch = f.get("channel_slug").cloned().unwrap_or_default();
    let dest = audio_lib::upload_destination(&kind, if ch.is_empty() { None } else { Some(ch.as_str()) }, &fname).map_err(bad)?;
    let parent = dest.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(fname);
    move_into(tmp, &parent, &name).await?;
    ok(json!({"ok": true, "assets": audio_lib::list_assets(if ch.is_empty() { None } else { Some(ch.as_str()) })}))
}

async fn api_asset_delete(Query(q): Query<AssetQuery>) -> ApiResult {
    audio_lib::delete_asset(&q.path).map_err(bad)?;
    ok(json!({"ok": true}))
}

async fn api_asset_file(headers: HeaderMap, Query(q): Query<AssetQuery>) -> Response {
    match audio_lib::asset_abs_path(&q.path) {
        Ok(p) => {
            let mime = mime_guess::from_path(&p).first_or_octet_stream().to_string();
            stream_file(&p, &headers, &mime).await
        }
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

// ---------------------------------------------------------------------------
// VOD Harvester
// ---------------------------------------------------------------------------

async fn api_vods(Query(q): Query<ChannelQuery>) -> ApiResult {
    ok(json!({"vods": db::list_vods(if q.channel.is_empty() { None } else { Some(&q.channel) })}))
}

async fn api_vod(AxPath(id): AxPath<String>) -> ApiResult {
    let v = db::get_vod(&id).ok_or_else(|| not_found("VOD not found"))?;
    ok(json!({"vod": v}))
}

#[derive(Deserialize)]
struct VodUrlReq {
    channel_slug: String,
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    min_sec: Option<f64>,
    #[serde(default)]
    max_sec: Option<f64>,
    #[serde(default)]
    top_k: Option<u64>,
    #[serde(default = "def_true")]
    use_transcript: bool,
}

fn harvest_payload(vod_id: &str, min: Option<f64>, max: Option<f64>, top_k: Option<u64>, use_transcript: bool) -> Value {
    json!({"vod_id": vod_id, "min_sec": min.unwrap_or(30.0).clamp(5.0, 600.0), "max_sec": max.unwrap_or(90.0).clamp(5.0, 900.0), "top_k": top_k.unwrap_or(8).clamp(1, 60), "use_transcript": use_transcript})
}

async fn api_vod_url(Json(b): Json<VodUrlReq>) -> ApiResult {
    let url = crate::util::validate_remote_media_url(&b.url).map_err(|e| bad(format!("{e} (full http(s) VOD / stream URL)")))?;
    ensure_channel_vault(&b.channel_slug, &b.channel_slug, "General", "vod_clip", &[], "auto");
    let vod = harvester::create_vod(&b.channel_slug, &url, "", &b.title).map_err(bad)?;
    let job = jobs::enqueue("vod_harvest", &vod.channel_slug, "", harvest_payload(&vod.id, b.min_sec, b.max_sec, b.top_k, b.use_transcript)).await.map_err(bad)?;
    accepted(json!({"ok": true, "vod": vod, "job": job}))
}

async fn api_vod_upload(headers: HeaderMap, mp: Multipart) -> ApiResult {
    // Said before gigabytes are copied, not after.
    if crate::wall::missing_part(false).await.is_some() {
        return Err(err(StatusCode::CONFLICT, "This needs the video engine. Install it on your clips page, then try again."));
    }
    let (f, file) = read_upload(&headers, mp).await?;
    let (tmp, fname) = file.ok_or_else(|| bad("Attach a long-form video file"))?;
    let ch = slugify(f.get("channel_slug").map(String::as_str).unwrap_or("starter"));
    ensure_channel_vault(&ch, &ch, "General", "vod_clip", &[], "auto");
    let vod = harvester::create_vod(&ch, "", "", f.get("title").map(String::as_str).filter(|t| !t.is_empty()).unwrap_or(&fname)).map_err(bad)?;
    let dest = move_into(tmp, &harvester::vod_dir(&ch), &format!("{}_{fname}", vod.id)).await?;
    let mut v = vod.clone();
    v.source_path = dest.to_string_lossy().to_string();
    db::upsert_vod(&v).map_err(bad)?;
    let num = |k: &str| f.get(k).and_then(|s| s.parse::<f64>().ok());
    let job = jobs::enqueue(
        "vod_harvest",
        &ch,
        "",
        harvest_payload(&v.id, num("min_sec"), num("max_sec"), num("top_k").map(|x| x as u64), f.get("use_transcript").map(|s| s != "false").unwrap_or(true)),
    )
    .await
    .map_err(bad)?;
    accepted(json!({"ok": true, "vod": v, "job": job}))
}

#[derive(Deserialize)]
struct Moment {
    start: f64,
    end: f64,
}

#[derive(Deserialize)]
struct VodRenderReq {
    indices: Vec<usize>,
    /// The same moments by their times, which stay right when the list is sorted again.
    #[serde(default)]
    moments: Vec<Moment>,
    #[serde(default = "def_layout")]
    layout_mode: String,
    #[serde(default)]
    title_prefix: String,
}

async fn api_vod_render(AxPath(id): AxPath<String>, Json(b): Json<VodRenderReq>) -> ApiResult {
    let vod = db::get_vod(&id).ok_or_else(|| not_found("VOD not found"))?;
    let cands = vod.candidates.as_array().cloned().unwrap_or_default();
    let near = |v: &Value, t: f64| v.as_f64().is_some_and(|x| (x - t).abs() < 0.01);
    let picked: Vec<&Value> = if b.moments.is_empty() {
        b.indices.iter().filter_map(|i| cands.iter().find(|c| c["index"].as_u64() == Some(*i as u64))).collect()
    } else {
        b.moments.iter().filter_map(|m| cands.iter().find(|c| near(&c["start"], m.start) && near(&c["end"], m.end))).collect()
    };
    if b.indices.is_empty() && b.moments.is_empty() {
        return Err(bad("Select at least one candidate window"));
    }
    if picked.is_empty() {
        return Err(err(StatusCode::CONFLICT, "The list of moments just changed. Check your ticks and try again."));
    }
    let mut out = Vec::new();
    for c in picked.into_iter().take(20) {
        let clip_id = learning::new_clip_id(&vod.channel_slug);
        let title = format!(
            "{}{} @{}",
            if b.title_prefix.trim().is_empty() { String::new() } else { format!("{} ", b.title_prefix.trim()) },
            if vod.title.is_empty() { "VOD highlight".to_string() } else { vod.title.chars().take(60).collect() },
            fmt_ts(c["start"].as_f64().unwrap_or(0.0))
        );
        let payload = json!({
            "clip_id": clip_id,
            "channel_slug": vod.channel_slug,
            "title": title,
            "pipeline": "vod_clip",
            "layout_mode": b.layout_mode,
            "source_path": vod.source_path,
            "cuts": [{"start": c["start"], "end": c["end"], "speed": 1.0}],
            "vod": {"vod_id": vod.id, "candidate": c["index"], "start": c["start"], "end": c["end"], "reasons": c["reasons"]}
        });
        let job = jobs::enqueue("import_render", &vod.channel_slug, &clip_id, payload).await.map_err(bad)?;
        out.push(json!({"clip_id": clip_id, "job_id": job.id}));
    }
    accepted(json!({"ok": true, "queued": out}))
}

pub fn fmt_ts(t: f64) -> String {
    let s = t.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

async fn stream_vod(headers: HeaderMap, AxPath(id): AxPath<String>) -> Response {
    match db::get_vod(&id) {
        Some(v) if !v.source_path.is_empty() => stream_file(Path::new(&v.source_path), &headers, "video/mp4").await,
        _ => (StatusCode::NOT_FOUND, "VOD media not found").into_response(),
    }
}

// ---------------------------------------------------------------------------
// Publisher
// ---------------------------------------------------------------------------

async fn api_publish_get(AxPath(clip_id): AxPath<String>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let s = load_settings();
    ok(json!({
        "clip_id": clip_id,
        "package": db::get_package(&clip_id),
        "history": db::list_publications(&clip_id),
        "thumbnail_url": if publisher::thumbnail_path(&clip).is_file() { Some(format!("/media/{clip_id}/thumb")) } else { None },
        "targets": {
            "webhook": !s.publish_webhook_url.is_empty(),
            "buffer": !s.buffer_access_token.is_empty() && !s.public_base_url.is_empty(),
            "youtube": !s.youtube_refresh_token.is_empty()
        }
    }))
}

async fn api_publish_package(AxPath(clip_id): AxPath<String>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let job = jobs::enqueue("publish_package", &clip.channel_slug, &clip_id, json!({"clip_id": clip_id})).await.map_err(bad)?;
    accepted(json!({"ok": true, "job": job}))
}

#[derive(Deserialize)]
struct SavePackageReq {
    package: Value,
}

async fn api_publish_save(AxPath(clip_id): AxPath<String>, Json(b): Json<SavePackageReq>) -> ApiResult {
    db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let mut pkg = b.package;
    // Posting reads these by name, so anything else would only go wrong later.
    if !pkg["platforms"].as_object().is_some_and(|p| p.values().all(Value::is_object)) {
        return Err(bad("I can't save this, because the words for each platform aren't in it. Reload the page and try again."));
    }
    // Re-enforce platform limits on human edits too.
    for p in publisher::PLATFORMS {
        if pkg["platforms"][*p].is_object() {
            pkg["platforms"][*p] = publisher::enforce_limits(p, &pkg["platforms"][*p], &[]);
        }
    }
    pkg["edited_by_human"] = json!(true);
    db::save_package(&clip_id, &pkg).map_err(bad)?;
    ok(json!({"ok": true, "package": pkg}))
}

async fn api_publish_bundle(AxPath(clip_id): AxPath<String>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let pkg = db::get_package(&clip_id).ok_or_else(|| bad("Generate the package first"))?;
    let zip = publisher::build_bundle(&clip, &pkg).await.map_err(bad)?;
    db::log_publication(&clip_id, "all", "bundle", "ok", &json!({"zip": zip.to_string_lossy()}));
    ok(json!({"ok": true, "zip_url": format!("/api/publish/{clip_id}/bundle.zip"), "folder": publisher::bundle_dir(&clip).to_string_lossy()}))
}

async fn api_publish_bundle_zip(headers: HeaderMap, AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, "Clip not found").into_response();
    };
    let zip = publisher::bundle_dir(&clip).with_extension("zip");
    let mut resp = stream_file(&zip, &headers, "application/zip").await;
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}_v{}_bundle.zip\"", clip.id, clip.version)) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

#[derive(Deserialize)]
struct PushReq {
    target: String,
    #[serde(default)]
    platforms: Vec<String>,
}

async fn api_publish_push(AxPath(clip_id): AxPath<String>, Json(b): Json<PushReq>) -> ApiResult {
    let clip = db::get_clip(&clip_id).ok_or_else(|| not_found("Clip not found"))?;
    let pkg = db::get_package(&clip_id).ok_or_else(|| bad("Generate the package first"))?;
    let platforms = if b.platforms.is_empty() { publisher::PLATFORMS.iter().map(|s| s.to_string()).collect() } else { b.platforms.clone() };
    let res = match b.target.as_str() {
        "webhook" => publisher::push_webhook(&clip, &pkg).await,
        "youtube" => publisher::push_youtube(&clip, &pkg).await,
        "buffer" => publisher::push_buffer(&clip, &pkg, &platforms).await,
        other => Err(format!("Unknown publish target {other}")),
    };
    match res {
        Ok(v) => {
            db::log_publication(&clip_id, &platforms.join(","), &b.target, "ok", &v);
            ok(json!({"ok": true, "result": v}))
        }
        Err(e) => {
            db::log_publication(&clip_id, &platforms.join(","), &b.target, "failed", &json!({"error": e}));
            Err(bad(e))
        }
    }
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// Default request-body cap: JSON routes never buffer more than 2 MB into RAM.
pub const JSON_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// For upload routes that don't go through `read_upload`, which counts for itself. Those hold the
/// whole file in memory (a voice note, a zip of notes), so `MAX_UPLOAD_MB` would let one fill it.
pub fn upload_body_limit() -> DefaultBodyLimit {
    DefaultBodyLimit::max(64 * MIB as usize)
}

pub fn build_router() -> Router {

    Router::new()
        .route("/", get(index_html))
        .route("/studio", get(studio_html))
        .route("/static/{*path}", get(static_asset))
        .route("/health", get(health))
        .route("/start", get(hub_html))
        .route("/numbers", get(hub_html))
        .route("/notes", get(hub_html))
        .route("/address", get(hub_html))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/set-password", post(auth_set_password))
        .route("/api/events", get(api_events))
        .route("/api/system", get(api_system))
        .route("/api/system/telemetry", get(api_telemetry))
        .route("/api/system/cleanup", post(api_cleanup))
        .route("/api/system/backup", post(api_backup))
        .route("/api/update/status", get(api_update_status))
        .route("/api/update/check", post(api_update_check))
        .route("/api/update/apply", post(api_update_apply))
        .route("/api/channels", get(api_list_channels).post(api_create_channel))
        .route("/api/channels/{slug}", put(api_update_channel_meta))
        .route("/api/channels/{slug}/profile", put(api_update_profile))
        .route("/api/references/url", post(api_ref_url))
        .route("/api/references/upload", post(api_ref_upload).layer(DefaultBodyLimit::disable()))
        .route("/api/clips", get(api_list_clips))
        .route("/api/clips/import", post(api_import_clip).layer(DefaultBodyLimit::disable()))
        .route("/api/clips/{id}", get(api_get_clip))
        .route("/api/clips/{id}/critique", post(api_critique))
        .route("/api/clips/{id}/versions", get(api_versions))
        .route("/api/clips/{id}/manual-edit", post(api_manual_edit))
        .route("/api/clips/{id}/source-frame", get(api_source_frame))
        .route("/api/clips/{id}/source-info", get(api_source_info))
        .route("/api/jobs", get(api_jobs))
        .route("/api/jobs/{id}", get(api_job))
        .route("/api/jobs/{id}/retry", post(api_job_retry))
        .route("/media/{id}", get(stream_media))
        .route("/media/{id}/thumb", get(clip_thumb))
        .route("/media/{id}/eyes/{ver}/{file}", get(eyes_frame))
        .route("/media/vod/{id}", get(stream_vod))
        .route("/public/media/{id}/{kind}", get(public_media))
        .route("/api/vault/graph", get(api_vault_graph))
        .route("/api/vault/notes", get(api_vault_notes))
        .route("/api/vault/note", get(api_get_note).put(api_save_note))
        .route("/api/vault/resolve", get(api_resolve_link))
        .route("/api/vault/rules", get(api_rules))
        .route("/api/vault/consolidate/{slug}", post(api_consolidate))
        .route("/api/datasets/{slug}", get(api_datasets))
        .route("/api/providers", get(api_get_providers).post(api_save_providers))
        .route("/api/providers/test", post(api_test_provider))
        .route("/api/assets", get(api_assets).delete(api_asset_delete))
        .route("/api/assets/upload", post(api_asset_upload).layer(DefaultBodyLimit::disable()))
        .route("/api/assets/file", get(api_asset_file))
        .route("/api/vods", get(api_vods))
        .route("/api/vods/url", post(api_vod_url))
        .route("/api/vods/upload", post(api_vod_upload).layer(DefaultBodyLimit::disable()))
        .route("/api/vods/{id}", get(api_vod))
        .route("/api/vods/{id}/render", post(api_vod_render))
        .route("/api/publish/{id}", get(api_publish_get).put(api_publish_save))
        .route("/api/publish/{id}/package", post(api_publish_package))
        .route("/api/publish/{id}/bundle", post(api_publish_bundle))
        .route("/api/publish/{id}/bundle.zip", get(api_publish_bundle_zip))
        .route("/api/publish/{id}/push", post(api_publish_push))
        .merge(crate::server_v1::v1_routes())
        .merge(crate::wall::routes())
        .merge(crate::voices::routes())
        .merge(crate::posting::routes())
        .merge(crate::brain::routes())
        .merge(crate::titles::routes())
        .merge(crate::looks::routes())
        .merge(crate::facecam::routes())
        .merge(crate::script::routes())
        .merge(crate::extras::routes())
        .merge(crate::calm::routes())
        .merge(crate::space::routes())
        .merge(crate::views::routes())
        .merge(crate::library::routes())
        .merge(crate::study::routes())
        .merge(crate::starter::routes())
        .merge(crate::stats::routes())
        .merge(crate::domain::routes())
        .layer(middleware::from_fn(guard))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
}

/// Answer requests until `stop`. New ones are turned away from then on, and the open ones get `grace`
/// to finish: a paused video or a slow upload would otherwise hold everything up.
pub async fn serve(listener: tokio::net::TcpListener, app: Router, stop: impl Future<Output = ()> + Send + 'static, grace: Duration) {
    let (told, stopping) = tokio::sync::oneshot::channel::<()>();
    let served = async {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(async move {
                stop.await;
                let _ = told.send(());
            })
            .await
    };
    let enough = async {
        let _ = stopping.await;
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        r = served => if let Err(e) = r { tracing::error!(error = %e, "server error") },
        _ = enough => tracing::info!("not waiting any longer for requests that are still open"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stuck_request_doesnt_hold_up_closing() {
        let app = Router::new().route("/quick", get(|| async { "hi" })).route("/stuck", get(std::future::pending::<&'static str>));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, app, async move { drop(stopped.await) }, Duration::from_millis(300)));
        let ask = async |path: &str| {
            let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            s
        };
        let _stuck = ask("/stuck").await;
        let mut said = String::new();
        ask("/quick").await.read_to_string(&mut said).await.unwrap();
        assert!(said.ends_with("hi"), "{said}");
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server).await.expect("it closes anyway").unwrap();
        assert!(tokio::net::TcpStream::connect(at).await.is_err(), "and the port is free again");
    }

    #[test]
    fn a_key_belongs_to_one_origin() {
        let home = "https://api.openai.com/v1";
        for same in ["https://api.openai.com/v1/", "https://API.openai.com:443/other", " https://api.openai.com "] {
            assert!(same_origin(same, home), "{same}");
        }
        for other in ["https://api.openai.com.evil.example/v1", "https://api.openai.com@evil.example/v1", "http://api.openai.com/v1", "https://api.openai.com:8443/v1", "", "nonsense"] {
            assert!(!same_origin(other, home), "{other}");
        }
        assert!(same_origin("antigravity://local", "antigravity://local") && same_origin("", ""));
    }

    #[test]
    fn only_this_computer_counts_as_this_computer() {
        let with = |h: &[(&'static str, &str)]| h.iter().map(|(k, v)| (header::HeaderName::from_static(k), v.parse().unwrap())).collect::<HeaderMap>();
        assert!(from_this_pc("127.0.0.1", &with(&[("host", "localhost:8420")])));
        assert!(from_this_pc("::1", &with(&[("host", "[::1]:8420")])));
        assert!(from_this_pc("::ffff:127.0.0.1", &with(&[])));
        for (ip, h) in [
            ("192.168.1.20", with(&[("host", "192.168.1.5:8420")])),
            ("local", with(&[])),
            // Tunnels and proxies on this computer, which connect from 127.0.0.1 themselves.
            ("127.0.0.1", with(&[("host", "localhost:8420"), ("cf-connecting-ip", "8.8.8.8")])),
            ("127.0.0.1", with(&[("host", "localhost:8420"), ("x-forwarded-for", "127.0.0.1")])),
            ("127.0.0.1", with(&[("host", "clips.example.com")])),
        ] {
            assert!(!from_this_pc(ip, &h), "{ip} {h:?}");
        }
    }

    #[test]
    fn uploads_are_turned_away_before_they_start() {
        let code = |len, max, free| wont_fit(len, max, free).map(|e| e.0.status());
        assert!(code(8 * GIB, 8 * GIB, 100 * GIB).is_none());
        assert_eq!(code(9 * GIB, 8 * GIB, 100 * GIB), Some(StatusCode::PAYLOAD_TOO_LARGE));
        assert_eq!(code(9 * GIB, 64 * GIB, 9 * GIB), Some(StatusCode::INSUFFICIENT_STORAGE));
        assert_eq!(code(0, 64 * GIB, GIB / 2), Some(StatusCode::INSUFFICIENT_STORAGE), "no length sent, but the disk is already full");
        assert_eq!((size_text(16 * MIB), size_text(3 * GIB / 2)), ("16 MB".to_string(), "1.5 GB".to_string()));
    }

    #[test]
    fn the_upload_limit_is_only_told_to_someone_signed_in() {
        assert!(status_view(true, false, 8192).get("upload_max_mb").is_none());
        assert_eq!(status_view(true, true, 8192)["upload_max_mb"], 8192);
        assert_eq!((upload_limit_mb(8192, true), upload_limit_mb(8192, false), upload_limit_mb(16, true)), (95, 8192, 16));
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some(Ok((0, 99))));
        assert_eq!(parse_range("bytes=900-", 1000), Some(Ok((900, 999))));
        assert_eq!(parse_range("bytes=-100", 1000), Some(Ok((900, 999))));
        assert_eq!(parse_range("bytes=-5000", 1000), Some(Ok((0, 999))));
        assert_eq!(parse_range("bytes=0-5000", 1000), Some(Ok((0, 999))));
        assert_eq!(parse_range("bytes=1000-", 1000), Some(Err(())));
        assert_eq!(parse_range("bytes=5-1", 1000), Some(Err(())));
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(parse_range("bytes=0-1", 0), Some(Err(())));
    }

    #[test]
    fn public_paths() {
        assert!(is_public_path("/"));
        assert!(is_public_path("/static/app.js"));
        assert!(is_public_path("/public/media/x/video"));
        assert!(!is_public_path("/api/system"));
        assert!(!is_public_path("/media/abc"));
        assert!(!is_public_path("/api/events"));
    }

    #[test]
    fn timestamps() {
        assert_eq!(fmt_ts(65.0), "1:05");
        assert_eq!(fmt_ts(3725.0), "1:02:05");
    }
}
