use crate::auth::{
    COOKIE_NAME, SESSION_TTL_SEC, check_rate_limit, clear_failed_login, client_ip_from_headers,
    create_session_token, is_password_enabled, record_failed_login, set_password,
    verify_headers_session, verify_password,
};
use crate::config::{exports_dir, load_settings, save_env_updates, uploads_dir};
use crate::db::{self, ClipRecord};
use crate::learning::{dataset_summary, handle_critique, learn_from_reference_short};
use crate::probes::run_signal_probes;
use crate::renderer::{default_plan, encoder_name, list_plugins, render_plan};
use crate::router::probe_endpoint;
use crate::updater;
use crate::vault::{
    build_graph, consolidate_channel_rules, ensure_channel_vault, list_channels, list_notes,
    load_channel_profile, read_note_rel, save_channel_profile, save_note_rel, search_notes,
    slugify,
};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxPath, Query};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use uuid::Uuid;

#[derive(RustEmbed)]
#[folder = "assets/web/"]
struct WebAssets;

fn unauth() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": "Unauthorized"}))).into_response()
}

fn gpu_snapshot() -> Value {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let line = String::from_utf8_lossy(&o.stdout);
            if let Some(first) = line.lines().next() {
                let p: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
                if p.len() >= 5 {
                    return json!({
                        "name": p[0],
                        "util_pct": p[1].parse::<f64>().unwrap_or(0.0) as i64,
                        "mem_used_mb": p[2].parse::<f64>().unwrap_or(0.0) as i64,
                        "mem_total_mb": p[3].parse::<f64>().unwrap_or(0.0) as i64,
                        "temp_c": p[4].parse::<f64>().unwrap_or(0.0) as i64
                    });
                }
            }
        }
    }
    Value::Null
}

async fn index_html() -> impl IntoResponse {
    match WebAssets::get("index.html") {
        Some(f) => Html(String::from_utf8_lossy(&f.data).to_string()).into_response(),
        None => (StatusCode::NOT_FOUND, "index.html missing").into_response(),
    }
}

async fn static_asset(AxPath(path): AxPath<String>) -> impl IntoResponse {
    let clean = path.trim_start_matches('/');
    match WebAssets::get(clean) {
        Some(f) => {
            let mime = mime_guess::from_path(clean).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string())], f.data.into_owned()).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

async fn health() -> impl IntoResponse {
    Json(json!({"ok": true, "service": "cutloop-rust", "version": env!("CARGO_PKG_VERSION")}))
}

async fn auth_status(headers: HeaderMap) -> impl IntoResponse {
    Json(json!({
        "password_enabled": is_password_enabled(),
        "authenticated": verify_headers_session(&headers)
    }))
}

#[derive(Deserialize)]
struct LoginReq {
    password: String,
}

async fn auth_login(headers: HeaderMap, Json(body): Json<LoginReq>) -> Response {
    let ip = client_ip_from_headers(&headers);
    if let Err(mins) = check_rate_limit(&ip) {
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"ok": false, "error": format!("Locked out. Try again in {mins} min.")}))).into_response();
    }
    if !verify_password(&body.password) {
        record_failed_login(&ip);
        return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "Incorrect password."}))).into_response();
    }
    clear_failed_login(&ip);
    let token = create_session_token();
    let secure = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https");
    let cookie = format!(
        "{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SEC}{}",
        if secure { "; Secure" } else { "" }
    );
    let mut resp = Json(json!({"ok": true})).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_logout() -> Response {
    let mut resp = Json(json!({"ok": true})).into_response();
    let cookie = format!("{COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_set_password(headers: HeaderMap, Json(body): Json<LoginReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    match set_password(&body.password) {
        Ok(()) => Json(json!({"ok": true, "password_enabled": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn api_system(headers: HeaderMap) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let s = load_settings();
    let channels = list_channels();
    let clips = db::list_clips(None);
    let jobs = db::list_jobs(20);
    let total_dpo: u64 = channels.iter().map(|c| c["stats"]["dpo_pairs"].as_u64().unwrap_or(0)).sum();
    let total_refs: u64 = channels.iter().map(|c| c["stats"]["reference_shorts"].as_u64().unwrap_or(0)).sum();
    let active_jobs = jobs.iter().filter(|j| j.status == "running").count();

    Json(json!({
        "platform": std::env::consts::OS,
        "version": updater::CURRENT_VERSION,
        "runtime": "Rust (native)",
        "encoder": encoder_name(),
        "gpu": gpu_snapshot(),
        "queue_backend": s.queue_backend,
        "update": updater::get_status(),
        "plugins": list_plugins(),
        "models": {
            "editor": format!("{} · {}", s.editor_provider, s.editor_model),
            "vision": format!("{} · {}", s.vision_provider, s.vision_model),
            "teacher": if s.teacher_enabled { s.teacher_model } else { "Disabled ($0 local mode)".into() },
            "tts": s.tts_provider,
            "openpipe": s.openpipe_enabled
        },
        "counts": {
            "channels": channels.len(),
            "clips": clips.len(),
            "dpo_pairs": total_dpo,
            "reference_shorts": total_refs,
            "active_jobs": active_jobs
        },
        "jobs": jobs
    })).into_response()
}

async fn api_list_channels(headers: HeaderMap) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(json!({"channels": list_channels()})).into_response()
}

#[derive(Deserialize)]
struct CreateChannelReq {
    display_name: String,
    #[serde(default = "def_niche")]
    niche: String,
    #[serde(default = "def_pipe")]
    pipeline: String,
    #[serde(default = "def_layout")]
    layout_mode: String,
    #[serde(default)]
    platforms: Vec<String>,
}
fn def_niche() -> String { "General Shorts".into() }
fn def_pipe() -> String { "vod_clip".into() }
fn def_layout() -> String { "full_action".into() }

async fn api_create_channel(headers: HeaderMap, Json(body): Json<CreateChannelReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let slug = slugify(&body.display_name);
    ensure_channel_vault(&slug, &body.display_name, &body.niche, &body.pipeline, &body.platforms, &body.layout_mode);
    Json(json!({"ok": true, "slug": slug, "channels": list_channels()})).into_response()
}

#[derive(Deserialize)]
struct UpdateProfileReq {
    profile: Value,
}

async fn api_update_profile(headers: HeaderMap, AxPath(slug): AxPath<String>, Json(body): Json<UpdateProfileReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    if let Err(e) = save_channel_profile(&slug, &body.profile) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response();
    }
    let _ = consolidate_channel_rules(&slug);
    Json(json!({"ok": true, "profile": load_channel_profile(&slug)})).into_response()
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
fn def_true() -> bool { true }

async fn api_ref_url(headers: HeaderMap, Json(body): Json<RefUrlReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let jid = db::create_job("reference_clone", &body.channel_slug, "", &format!("Cloning {}", body.url));
    match learn_from_reference_short(&body.channel_slug, None, &body.url, &body.label, body.apply_to_profile).await {
        Ok(res) => {
            db::update_job(&jid, "done", "probes+vl", "Reference Short style cloned into Taste Vault");
            Json(res).into_response()
        }
        Err(e) => {
            db::update_job(&jid, "failed", "", &e);
            (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response()
        }
    }
}

async fn api_ref_upload(headers: HeaderMap, mut mp: Multipart) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let mut channel_slug = String::new();
    let mut label = String::new();
    let mut apply = true;
    let mut saved_path: Option<std::path::PathBuf> = None;

    while let Ok(Some(field)) = mp.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "channel_slug" {
            channel_slug = field.text().await.unwrap_or_default();
        } else if name == "label" {
            label = field.text().await.unwrap_or_default();
        } else if name == "apply_to_profile" {
            apply = field.text().await.unwrap_or_else(|_| "true".into()) != "false";
        } else if name == "file" {
            let fname = field.file_name().unwrap_or("short.mp4").to_string();
            let clean = Path::new(&fname).file_name().unwrap_or_default().to_string_lossy().to_string();
            let bytes = field.bytes().await.unwrap_or_default();
            let rdir = uploads_dir().join("references").join(slugify(&channel_slug));
            let _ = std::fs::create_dir_all(&rdir);
            let dest = rdir.join(format!("ref_{}_{}", &Uuid::new_v4().simple().to_string()[..8], clean));
            if std::fs::write(&dest, &bytes).is_ok() {
                saved_path = Some(dest);
            }
        }
    }

    let jid = db::create_job("reference_clone", &channel_slug, "", "Analyzing uploaded Reference Short");
    match learn_from_reference_short(&channel_slug, saved_path, "", &label, apply).await {
        Ok(res) => {
            db::update_job(&jid, "done", "probes+vl", "Reference Short learned");
            Json(res).into_response()
        }
        Err(e) => {
            db::update_job(&jid, "failed", "", &e);
            (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct ChannelQuery {
    #[serde(default)]
    channel: String,
    #[serde(default)]
    q: String,
}

async fn api_list_clips(headers: HeaderMap, Query(q): Query<ChannelQuery>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let list = db::list_clips(if q.channel.is_empty() { None } else { Some(&q.channel) });
    let clips: Vec<Value> = list
        .into_iter()
        .map(|c| {
            let media_url = if c.export_path.is_empty() {
                "".into()
            } else {
                format!("/media/{}?v={}", c.id, c.version)
            };
            let fb = db::list_feedback(&c.id);
            let mut v = serde_json::to_value(&c).unwrap_or(json!({}));
            v["media_url"] = json!(media_url);
            v["feedback"] = json!(fb);
            v
        })
        .collect();
    Json(json!({"clips": clips})).into_response()
}

async fn api_import_clip(headers: HeaderMap, mut mp: Multipart) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let mut channel_slug = String::from("starter");
    let mut title = String::from("Imported Short");
    let mut pipeline = String::from("vod_clip");
    let mut layout_mode = String::from("full_action");
    let mut file_bytes: Vec<u8> = Vec::new();
    let mut file_name = String::from("clip.mp4");

    while let Ok(Some(field)) = mp.next_field().await {
        match field.name().unwrap_or("") {
            "channel_slug" => channel_slug = field.text().await.unwrap_or_default(),
            "title" => title = field.text().await.unwrap_or_default(),
            "pipeline" => pipeline = field.text().await.unwrap_or_default(),
            "layout_mode" => layout_mode = field.text().await.unwrap_or_default(),
            "file" => {
                if let Some(n) = field.file_name() {
                    file_name = Path::new(n).file_name().unwrap_or_default().to_string_lossy().to_string();
                }
                file_bytes = field.bytes().await.unwrap_or_default().to_vec();
            }
            _ => {}
        }
    }

    let cslug = slugify(&channel_slug);
    ensure_channel_vault(&cslug, &cslug, "General", &pipeline, &[], &layout_mode);
    let prefix: String = cslug.chars().take(4).collect::<String>().to_uppercase();
    let clip_id = format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..5].to_uppercase());

    let src_dir = uploads_dir().join("sources").join(&cslug);
    let _ = std::fs::create_dir_all(&src_dir);
    let src_path = src_dir.join(format!("{clip_id}_{file_name}"));
    if let Err(e) = std::fs::write(&src_path, &file_bytes) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response();
    }

    let prof = load_channel_profile(&cslug);
    let mut plan = default_plan(&pipeline, &prof, &src_path.to_string_lossy(), &title, &layout_mode);
    let src_probes = run_signal_probes(&src_path);
    let dur = src_probes["video"]["duration_sec"].as_f64().unwrap_or(15.0).clamp(2.0, 60.0);
    if plan["cuts"].is_array() {
        plan["cuts"] = json!([{"start": 0.0, "end": dur, "speed": 1.0}]);
    }

    let out_mp4 = exports_dir().join(&cslug).join(format!("{clip_id}_v1.mp4"));
    if let Err(e) = render_plan(&plan, &out_mp4) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
    }
    let out_probes = run_signal_probes(&out_mp4);

    let saved = db::upsert_clip(&ClipRecord {
        id: clip_id.clone(),
        channel_slug: cslug,
        pipeline,
        title,
        status: "pending".into(),
        version: 1,
        source_path: src_path.to_string_lossy().to_string(),
        export_path: out_mp4.to_string_lossy().to_string(),
        plan,
        probes: out_probes,
        vl_report: json!({}),
        reject_count: 0,
        created_at: 0.0,
        updated_at: 0.0,
    });

    match saved {
        Ok(c) => {
            let mut v = serde_json::to_value(&c).unwrap_or(json!({}));
            v["media_url"] = json!(format!("/media/{clip_id}?v=1"));
            Json(json!({"ok": true, "clip": v})).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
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
fn def_reedit() -> String { "RE_EDIT".into() }

async fn api_critique(headers: HeaderMap, AxPath(clip_id): AxPath<String>, Json(body): Json<CritiqueReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "Clip not found"}))).into_response();
    };
    let jid = db::create_job("critique_loop", &clip.channel_slug, &clip_id, &format!("{}: {}", body.verdict, body.critique));
    match handle_critique(&clip_id, &body.verdict, &body.critique, body.force_teacher).await {
        Ok(res) => {
            db::update_job(&jid, "done", res["engine"].as_str().unwrap_or(""), res["reasoning"].as_str().unwrap_or("Done"));
            Json(res).into_response()
        }
        Err(e) => {
            db::update_job(&jid, "failed", "", &e);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response()
        }
    }
}

/// Native HTTP 206 Partial Content Range streaming for crisp 9:16 video scrubbing on desktop & mobile!
async fn stream_media(headers: HeaderMap, AxPath(clip_id): AxPath<String>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let Some(clip) = db::get_clip(&clip_id) else {
        return (StatusCode::NOT_FOUND, "Clip not found").into_response();
    };
    let Ok(mut file) = File::open(&clip.export_path) else {
        return (StatusCode::NOT_FOUND, "Export missing").into_response();
    };
    let Ok(meta) = file.metadata() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Stat failed").into_response();
    };
    let file_size = meta.len();

    if let Some(range_str) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range_str.strip_prefix("bytes=") {
            let parts: Vec<&str> = spec.split('-').collect();
            let start: u64 = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
            let end: u64 = parts
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or_else(|| (start + 2 * 1024 * 1024 - 1).min(file_size.saturating_sub(1)))
                .min(file_size.saturating_sub(1));
            if start < file_size && start <= end {
                let len = (end - start + 1) as usize;
                let mut buf = vec![0u8; len];
                if file.seek(SeekFrom::Start(start)).is_ok() && file.read_exact(&mut buf).is_ok() {
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, "video/mp4")
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{file_size}"))
                        .header(header::CONTENT_LENGTH, len.to_string())
                        .body(Body::from(buf))
                        .unwrap();
                }
            }
        }
    }

    let mut buf = Vec::new();
    let _ = file.read_to_end(&mut buf);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, buf.len().to_string())
        .body(Body::from(buf))
        .unwrap()
}

// --- Taste Vault Routes ---
async fn api_vault_graph(headers: HeaderMap, Query(q): Query<ChannelQuery>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(build_graph(if q.channel.is_empty() { None } else { Some(&q.channel) })).into_response()
}

async fn api_vault_notes(headers: HeaderMap, Query(q): Query<ChannelQuery>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    let notes = if q.q.trim().is_empty() { list_notes(ch) } else { search_notes(&q.q, ch, 40) };
    Json(json!({"notes": notes})).into_response()
}

#[derive(Deserialize)]
struct NotePathQuery {
    path: String,
}

async fn api_get_note(headers: HeaderMap, Query(q): Query<NotePathQuery>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    match read_note_rel(&q.path) {
        Some(n) => Json(json!({"note": n})).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"error": "Note not found"}))).into_response(),
    }
}

#[derive(Deserialize)]
struct SaveNoteReq {
    path: String,
    raw: String,
}

async fn api_save_note(headers: HeaderMap, Json(body): Json<SaveNoteReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    match save_note_rel(&body.path, &body.raw) {
        Ok(n) => Json(json!({"ok": true, "note": n})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn api_consolidate(headers: HeaderMap, AxPath(slug): AxPath<String>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    match consolidate_channel_rules(&slug) {
        Ok(c) => Json(json!({"ok": true, "compiled": c})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn api_datasets(headers: HeaderMap, AxPath(slug): AxPath<String>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(dataset_summary(&slug)).into_response()
}

// --- Providers Routes ---
async fn api_get_providers(headers: HeaderMap) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let s = load_settings();
    Json(json!({
        "editor_provider": s.editor_provider,
        "editor_base_url": s.editor_base_url,
        "editor_model": s.editor_model,
        "vision_provider": s.vision_provider,
        "vision_base_url": s.vision_base_url,
        "vision_model": s.vision_model,
        "teacher_enabled": s.teacher_enabled,
        "teacher_base_url": s.teacher_base_url,
        "teacher_model": s.teacher_model,
        "teacher_has_key": !s.teacher_api_key.is_empty(),
        "openpipe_enabled": s.openpipe_enabled,
        "openpipe_base_url": s.openpipe_base_url,
        "openpipe_has_key": !s.openpipe_api_key.is_empty(),
        "tts_provider": s.tts_provider,
        "elevenlabs_voice_id": s.elevenlabs_voice_id,
        "elevenlabs_has_key": !s.elevenlabs_api_key.is_empty(),
        "queue_backend": s.queue_backend,
        "max_concurrent_workers": s.max_concurrent_workers,
        "video_encoder": s.video_encoder,
        "update_check_enabled": s.update_check_enabled,
        "auto_update": s.auto_update,
        "update_check_interval_min": s.update_check_interval_min,
        "update_repo": s.update_repo
    })).into_response()
}

#[derive(Deserialize)]
struct UpdateProvidersReq {
    updates: HashMap<String, String>,
}

async fn api_save_providers(headers: HeaderMap, Json(body): Json<UpdateProvidersReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let allowed: HashSet<&str> = [
        "EDITOR_PROVIDER", "EDITOR_BASE_URL", "EDITOR_API_KEY", "EDITOR_MODEL",
        "VISION_PROVIDER", "VISION_BASE_URL", "VISION_API_KEY", "VISION_MODEL",
        "TEACHER_ENABLED", "TEACHER_BASE_URL", "TEACHER_API_KEY", "TEACHER_MODEL",
        "OPENPIPE_ENABLED", "OPENPIPE_BASE_URL", "OPENPIPE_API_KEY",
        "TTS_PROVIDER", "ELEVENLABS_API_KEY", "ELEVENLABS_VOICE_ID",
        "QUEUE_BACKEND", "MAX_CONCURRENT_WORKERS", "VIDEO_ENCODER",
        "UPDATE_CHECK_ENABLED", "AUTO_UPDATE", "UPDATE_CHECK_INTERVAL_MIN", "UPDATE_REPO",
    ]
    .into_iter()
    .collect();
    let filtered: HashMap<String, String> = body
        .updates
        .into_iter()
        .filter(|(k, _)| allowed.contains(k.as_str()))
        .collect();
    match save_env_updates(&filtered) {
        Ok(()) => Json(json!({"ok": true, "updated_keys": filtered.keys().collect::<Vec<_>>()})).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct TestProvReq {
    base_url: String,
    #[serde(default)]
    api_key: String,
}

async fn api_test_provider(headers: HeaderMap, Json(body): Json<TestProvReq>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(probe_endpoint(&body.base_url, &body.api_key).await).into_response()
}

// --- Auto-Updater Routes ---
async fn api_update_status(headers: HeaderMap) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(updater::get_status()).into_response()
}

async fn api_update_check(headers: HeaderMap) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    Json(updater::check_for_updates().await).into_response()
}

#[derive(Deserialize, Default)]
struct ApplyUpdateReq {
    #[serde(default)]
    force: bool,
}

async fn api_update_apply(headers: HeaderMap, body: Option<Json<ApplyUpdateReq>>) -> Response {
    if !verify_headers_session(&headers) { return unauth(); }
    let force = body.map(|b| b.0.force).unwrap_or(false);
    match updater::apply_update(force).await {
        Ok(st) => {
            let restarting = st.status == "updated_pending_restart";
            if restarting {
                tokio::spawn(async {
                    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
                    updater::trigger_restart();
                });
            }
            Json(json!({"ok": true, "restarting": restarting, "update": st})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": e}))).into_response(),
    }
}

pub fn build_router() -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/static/{*path}", get(static_asset))
        .route("/health", get(health))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/set-password", post(auth_set_password))
        .route("/api/system", get(api_system))
        .route("/api/update/status", get(api_update_status))
        .route("/api/update/check", post(api_update_check))
        .route("/api/update/apply", post(api_update_apply))
        .route("/api/channels", get(api_list_channels).post(api_create_channel))
        .route("/api/channels/{slug}/profile", put(api_update_profile))
        .route("/api/references/url", post(api_ref_url))
        .route("/api/references/upload", post(api_ref_upload))
        .route("/api/clips", get(api_list_clips))
        .route("/api/clips/import", post(api_import_clip))
        .route("/api/clips/{id}/critique", post(api_critique))
        .route("/media/{id}", get(stream_media))
        .route("/api/vault/graph", get(api_vault_graph))
        .route("/api/vault/notes", get(api_vault_notes))
        .route("/api/vault/note", get(api_get_note).put(api_save_note))
        .route("/api/vault/consolidate/{slug}", post(api_consolidate))
        .route("/api/datasets/{slug}", get(api_datasets))
        .route("/api/providers", get(api_get_providers).post(api_save_providers))
        .route("/api/providers/test", post(api_test_provider))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024)) // Allow up to 512 MB Short/VOD uploads
}
