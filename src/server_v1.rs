//! CutLoop v1.0 Extended HTTP API Routes:
//! * Multi-Agent Studio, Hermes/OpenClaw Personas & Skills, FTS5 Recall, Schedules
//! * Unlimited Multi-Account Auto-Posting (YouTube Shorts, TikTok, Instagram Reels) & Max Stat Tracking
//! * 6-Dimension Self-Learning AI Rating Engine, Motion Reframe, Pre-Flight, B-Roll, TTS
//! * Guided Hardware-Aware Onboarding Wizard (incl. Tesla P40, 128 GB Server, OpenRouter) & 30s Demo
//! * Distributed Worker Hub, Auto-LoRA Eval Gate, Cloud Sync (GDrive/OneDrive/Dropbox), Brain Packs
//! * Remote Phone Access Outside Wi-Fi (Cloudflare Tunnel + Tailscale + SVG QR Code) & Desktop Controls

use crate::{agents, auth, cluster, config, db, onboarding, production, publisher, remote, updater};
use axum::extract::{Multipart, Path as AxPath, Query};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

fn ok(v: Value) -> Response {
    Json(v).into_response()
}

fn bad(msg: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

fn not_found(msg: impl Into<String>) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

// ---------------------------------------------------------------------------
// Phase 2: Multi-Agent Studio, Personas, Skills, FTS5 Recall & Schedules
// ---------------------------------------------------------------------------

async fn api_agents_team_get() -> Response {
    ok(agents::get_team_config())
}

#[derive(Deserialize)]
struct SaveTeamReq {
    preset: String,
    agent_count: usize,
    target_channels: usize,
    #[serde(default)]
    max_concurrent_workers: Option<usize>,
    #[serde(default)]
    role_models: HashMap<String, String>,
}

async fn api_agents_team_save(Json(b): Json<SaveTeamReq>) -> Response {
    match agents::save_team_config(&b.preset, b.agent_count, b.target_channels, b.max_concurrent_workers, &b.role_models) {
        Ok(v) => ok(json!({"ok": true, "team": v})),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct SavePersonaReq {
    soul: String,
    #[serde(default)]
    memory: Option<String>,
}

async fn api_save_persona(AxPath(role): AxPath<String>, Json(b): Json<SavePersonaReq>) -> Response {
    match agents::save_role_persona(&role, &b.soul, b.memory.as_deref()) {
        Ok(()) => ok(json!({"ok": true, "role": role})),
        Err(e) => bad(e),
    }
}

async fn api_list_skills() -> Response {
    ok(json!({"skills": agents::list_skills()}))
}

#[derive(Deserialize)]
struct SaveSkillReq {
    slug: String,
    name: String,
    #[serde(default)]
    triggers: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    body: String,
}

fn default_true() -> bool {
    true
}

async fn api_save_skill(Json(b): Json<SaveSkillReq>) -> Response {
    match agents::save_skill(&b.slug, &b.name, &b.triggers, b.enabled, &b.body) {
        Ok(s) => ok(json!({"ok": true, "skill": s})),
        Err(e) => bad(e),
    }
}

async fn api_delete_skill(AxPath(slug): AxPath<String>) -> Response {
    ok(json!({"ok": agents::delete_skill(&slug)}))
}

#[derive(Deserialize)]
struct NicheReq {
    #[serde(default)]
    interests: String,
    #[serde(default = "default_yt")]
    platform: String,
    #[serde(default = "default_ch_count")]
    target_channels: usize,
}
fn default_yt() -> String {
    "youtube_shorts".into()
}
fn default_ch_count() -> usize {
    3
}

async fn api_niche_finder(Json(b): Json<NicheReq>) -> Response {
    ok(agents::run_niche_finder(&b.interests, &b.platform, b.target_channels).await)
}

#[derive(Deserialize)]
struct TitleMakerReq {
    #[serde(default)]
    channel_slug: String,
    topic: String,
    #[serde(default)]
    clip_id: Option<String>,
    #[serde(default = "default_title_count")]
    count: usize,
}
fn default_title_count() -> usize {
    6
}

async fn api_title_maker(Json(b): Json<TitleMakerReq>) -> Response {
    ok(agents::run_title_maker(&b.channel_slug, &b.topic, b.clip_id.as_deref(), b.count).await)
}

#[derive(Deserialize)]
struct DescMakerReq {
    #[serde(default)]
    channel_slug: String,
    title: String,
    #[serde(default)]
    transcript: String,
    #[serde(default)]
    clip_id: Option<String>,
}

async fn api_desc_maker(Json(b): Json<DescMakerReq>) -> Response {
    ok(agents::run_description_maker(&b.channel_slug, &b.title, &b.transcript, b.clip_id.as_deref()).await)
}

#[derive(Deserialize)]
struct ScriptReq {
    #[serde(default)]
    channel_slug: String,
    topic: String,
    #[serde(default = "default_dur")]
    duration_sec: u32,
}
fn default_dur() -> u32 {
    45
}

async fn api_scriptwriter(Json(b): Json<ScriptReq>) -> Response {
    ok(agents::run_scriptwriter(&b.channel_slug, &b.topic, b.duration_sec).await)
}

async fn api_notify_review(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let vl_verdict = clip.vl_report["verdict"].as_str().unwrap_or("PENDING");
    ok(agents::send_remote_review_card(&clip, &clip.title, None, vl_verdict).await)
}

#[derive(Deserialize)]
struct RecallQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    channel: String,
}

async fn api_memory_recall(Query(q): Query<RecallQuery>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"hits": db::search_memory_fts(&q.q, ch, 20)}))
}

async fn api_list_schedules() -> Response {
    ok(json!({"schedules": db::list_schedules()}))
}

#[derive(Deserialize)]
struct SaveScheduleReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    channel_slug: String,
    kind: String,
    #[serde(default = "default_sched_min")]
    interval_min: i64,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    config: Value,
}
fn default_sched_min() -> i64 {
    1440
}

async fn api_save_schedule(Json(b): Json<SaveScheduleReq>) -> Response {
    let item = db::ScheduleItem {
        id: b.id,
        channel_slug: b.channel_slug,
        kind: b.kind,
        interval_min: b.interval_min,
        enabled: b.enabled,
        last_run_at: 0.0,
        next_run_at: 0.0,
        config: b.config,
        created_at: 0.0,
    };
    match db::upsert_schedule(&item) {
        Ok(saved) => ok(json!({"ok": true, "schedule": saved})),
        Err(e) => bad(e),
    }
}

async fn api_delete_schedule(AxPath(id): AxPath<String>) -> Response {
    ok(json!({"ok": db::delete_schedule(&id)}))
}

// ---------------------------------------------------------------------------
// Phase 3: Unlimited Social Accounts, Auto-Post Schedule & Max Stat Tracking
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ChannelFilter {
    #[serde(default)]
    channel: String,
}

async fn api_list_social_accounts(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"accounts": db::list_social_accounts(ch)}))
}

#[derive(Deserialize)]
struct AddSocialAccountReq {
    #[serde(default)]
    id: String,
    channel_slug: String,
    platform: String,
    account_name: String,
    #[serde(default)]
    external_id: String,
    #[serde(default)]
    credentials: Value,
    #[serde(default)]
    refresh_token: String,
    #[serde(default = "default_rate_limit")]
    rate_limit_per_day: i64,
    #[serde(default = "default_true")]
    enabled: bool,
}
fn default_rate_limit() -> i64 {
    6
}

async fn api_save_social_account(Json(b): Json<AddSocialAccountReq>) -> Response {
    if b.channel_slug.trim().is_empty() || b.platform.trim().is_empty() || b.account_name.trim().is_empty() {
        return bad("channel_slug, platform, and account_name are required");
    }
    let creds_enc = auth::encrypt_secret(&b.credentials.to_string());
    let refresh_enc = auth::encrypt_secret(&b.refresh_token);
    let acc = db::SocialAccount {
        id: b.id,
        channel_slug: b.channel_slug,
        platform: b.platform.to_lowercase(),
        account_name: b.account_name,
        external_id: b.external_id,
        credentials_enc: creds_enc,
        refresh_token_enc: refresh_enc,
        expires_at: 0.0,
        rate_limit_per_day: b.rate_limit_per_day.clamp(1, 50),
        posts_today: 0,
        posts_day_key: String::new(),
        last_post_at: 0.0,
        enabled: b.enabled,
        created_at: 0.0,
        updated_at: 0.0,
    };
    match db::upsert_social_account(&acc) {
        Ok(saved) => ok(json!({"ok": true, "account": saved})),
        Err(e) => bad(e),
    }
}

async fn api_delete_social_account(AxPath(id): AxPath<String>) -> Response {
    ok(json!({"ok": db::delete_social_account(&id)}))
}

async fn api_list_publish_schedule(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"items": db::list_scheduled_posts(ch, 200)}))
}

#[derive(Deserialize)]
struct CreatePubSchedReq {
    clip_id: String,
    account_id: String,
    #[serde(default)]
    scheduled_for: f64,
}

async fn api_create_publish_schedule(Json(b): Json<CreatePubSchedReq>) -> Response {
    let Some(clip) = db::get_clip(&b.clip_id) else {
        return not_found("Clip not found");
    };
    let Some(acc) = db::get_social_account(&b.account_id) else {
        return not_found("Social account not found");
    };
    let when = if b.scheduled_for > 0.0 { b.scheduled_for } else { db::now_f64() + 120.0 };
    match db::create_scheduled_post(&clip.id, &clip.channel_slug, &acc.id, &acc.platform, when) {
        Ok(sp) => ok(json!({"ok": true, "scheduled": sp})),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize, Default)]
struct AutoSchedReq {
    #[serde(default)]
    posts_per_day: Option<u32>,
    #[serde(default)]
    jitter_min: Option<u32>,
}

async fn api_auto_schedule_clip(AxPath(clip_id): AxPath<String>, body: Option<Json<AutoSchedReq>>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let s = config::load_settings();
    let req = body.map(|b| b.0).unwrap_or_default();
    let items = publisher::auto_schedule_clip(&clip, req.posts_per_day.unwrap_or(s.posts_per_day_default), req.jitter_min.unwrap_or(20));
    ok(json!({"ok": true, "scheduled": items}))
}

async fn api_delete_publish_schedule(AxPath(id): AxPath<String>) -> Response {
    ok(json!({"ok": db::delete_scheduled_post(&id)}))
}

async fn api_get_clip_metrics(AxPath(clip_id): AxPath<String>) -> Response {
    ok(json!({"metrics": db::list_clip_metrics(Some(&clip_id), None, 50)}))
}

#[derive(Deserialize)]
struct RecordMetricReq {
    platform: String,
    #[serde(default)]
    views: i64,
    #[serde(default)]
    stayed_pct: f64,
    #[serde(default)]
    avg_view_sec: f64,
    #[serde(default)]
    likes: i64,
    #[serde(default)]
    shares: i64,
    #[serde(default)]
    comments: i64,
    #[serde(default = "default_var")]
    variant: String,
    #[serde(default = "default_src")]
    source: String,
}
fn default_var() -> String {
    "default".into()
}
fn default_src() -> String {
    "manual".into()
}

async fn api_record_clip_metric(AxPath(clip_id): AxPath<String>, Json(b): Json<RecordMetricReq>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let m = db::ClipMetric {
        id: String::new(),
        clip_id: clip.id.clone(),
        channel_slug: clip.channel_slug.clone(),
        platform: b.platform,
        views: b.views,
        stayed_pct: b.stayed_pct,
        avg_view_sec: b.avg_view_sec,
        likes: b.likes,
        shares: b.shares,
        comments: b.comments,
        variant: b.variant,
        source: b.source,
        recorded_at: 0.0,
    };
    match publisher::record_performance_feedback(&m) {
        Ok(v) => {
            // Also calibrate the channel's 6D AI Critic based on real audience retention!
            let score = v["retention_score"].as_f64().unwrap_or(65.0);
            production::calibrate_from_outcome(&clip.channel_slug, 70.0, score);
            ok(v)
        }
        Err(e) => bad(e),
    }
}

async fn api_stats_overview(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    let rows = db::list_clip_metrics(None, ch, 500);
    let total_views: i64 = rows.iter().map(|r| r.views).sum();
    let total_likes: i64 = rows.iter().map(|r| r.likes).sum();
    let total_shares: i64 = rows.iter().map(|r| r.shares).sum();
    let avg_stayed = if rows.is_empty() { 0.0 } else { rows.iter().map(|r| r.stayed_pct).sum::<f64>() / rows.len() as f64 };
    let avg_avd = if rows.is_empty() { 0.0 } else { rows.iter().map(|r| r.avg_view_sec).sum::<f64>() / rows.len() as f64 };
    let mut top = rows.clone();
    top.sort_by_key(|r| std::cmp::Reverse(r.views));
    top.truncate(10);
    ok(json!({
        "total_views": total_views,
        "total_likes": total_likes,
        "total_shares": total_shares,
        "avg_stayed_pct": (avg_stayed * 10.0).round() / 10.0,
        "avg_view_sec": (avg_avd * 10.0).round() / 10.0,
        "tracked_posts": rows.len(),
        "top_clips": top
    }))
}

// ---------------------------------------------------------------------------
// Phase 4: 6-Dimension AI Rater, Motion Reframe, Pre-Flight, B-Roll & TTS
// ---------------------------------------------------------------------------

async fn api_rate_clip(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let pkg = db::get_package(&clip_id);
    ok(production::rate_full_clip(&clip, pkg.as_ref()).await)
}

#[derive(Deserialize)]
struct CalibrateReq {
    predicted_score: f64,
    human_score: f64,
}

async fn api_calibrate_clip(AxPath(clip_id): AxPath<String>, Json(b): Json<CalibrateReq>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let cal = production::calibrate_from_outcome(&clip.channel_slug, b.predicted_score, b.human_score.clamp(0.0, 100.0));
    ok(json!({"ok": true, "calibration": cal}))
}

async fn api_reframe_clip(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let src = if Path::new(&clip.source_path).is_file() { clip.source_path.clone() } else { clip.export_path.clone() };
    let res = tokio::task::spawn_blocking(move || production::analyze_motion_reframe(Path::new(&src)))
        .await
        .unwrap_or_else(|_| json!({"center_x": 0.5}));
    ok(res)
}

#[derive(Deserialize)]
struct PlatformQ {
    #[serde(default = "default_yt")]
    platform: String,
}

async fn api_preflight(AxPath(clip_id): AxPath<String>, Query(q): Query<PlatformQ>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    ok(production::preflight_check(&clip, &q.platform))
}

#[derive(Deserialize)]
struct BrollQ {
    #[serde(default)]
    q: String,
    #[serde(default = "default_broll_lim")]
    limit: usize,
}
fn default_broll_lim() -> usize {
    8
}

async fn api_broll_search(Query(q): Query<BrollQ>) -> Response {
    ok(production::search_stock_broll(&q.q, q.limit).await)
}

#[derive(Deserialize)]
struct TtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

async fn api_tts_synth(Json(b): Json<TtsReq>) -> Response {
    let name = b.filename.unwrap_or_else(|| format!("tts_{}.mp3", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let out = config::uploads_dir().join(crate::util::sanitize_filename(&name));
    match production::synthesize_tts(&b.text, b.voice.as_deref(), &out).await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

// ---------------------------------------------------------------------------
// Phase 5: Guided First-Run Onboarding, Hardware Scan, Ollama Pull & 30s Demo
// ---------------------------------------------------------------------------

async fn api_onboarding_hardware() -> Response {
    ok(onboarding::scan_hardware_and_deps().await)
}

#[derive(Deserialize)]
struct PullModelReq {
    model: String,
}

async fn api_onboarding_pull_model(Json(b): Json<PullModelReq>) -> Response {
    match onboarding::pull_ollama_model(&b.model).await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize, Default)]
struct CompleteOnboardingReq {
    #[serde(default)]
    updates: HashMap<String, String>,
}

async fn api_onboarding_complete(body: Option<Json<CompleteOnboardingReq>>) -> Response {
    let updates = body.map(|b| b.0.updates).unwrap_or_default();
    match onboarding::complete_onboarding(&updates) {
        Ok(()) => ok(json!({"ok": true, "onboarding_completed": true})),
        Err(e) => bad(e),
    }
}

async fn api_onboarding_demo() -> Response {
    match onboarding::run_interactive_demo().await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

// ---------------------------------------------------------------------------
// Phase 6: Cluster Workers, Auto-LoRA Eval Gate, Cloud Sync, Brains & Diagnostics
// ---------------------------------------------------------------------------

async fn api_list_workers() -> Response {
    ok(json!({"workers": db::list_remote_workers()}))
}

#[derive(Deserialize)]
struct WorkerBeatReq {
    id: String,
    name: String,
    #[serde(default)]
    capabilities: Value,
    #[serde(default = "default_online")]
    status: String,
}
fn default_online() -> String {
    "online".into()
}

async fn api_worker_heartbeat(headers: HeaderMap, Json(b): Json<WorkerBeatReq>) -> Response {
    let s = config::load_settings();
    if !auth::verify_worker_token(&headers, &s.worker_hub_token) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error": "Invalid worker hub token"}))).into_response();
    }
    db::upsert_remote_worker(&b.id, &b.name, &b.capabilities, &b.status);
    ok(json!({"ok": true, "node_id": b.id}))
}

async fn api_lora_eval_gate(AxPath(slug): AxPath<String>) -> Response {
    ok(cluster::evaluate_lora_gate(&slug))
}

#[derive(Deserialize)]
struct CloudSyncReq {
    #[serde(default = "default_scope")]
    scope: String,
}
fn default_scope() -> String {
    "vault".into()
}

async fn api_cloud_sync(Json(b): Json<CloudSyncReq>) -> Response {
    let scope = b.scope;
    match tokio::task::spawn_blocking(move || cluster::sync_to_cloud(&scope)).await {
        Ok(Ok(v)) => ok(v),
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

async fn api_brain_export(AxPath(slug): AxPath<String>) -> Response {
    match tokio::task::spawn_blocking(move || cluster::export_channel_brain(&slug)).await {
        Ok(Ok(path)) => match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("brain.zip");
                let mut resp = ([(header::CONTENT_TYPE, "application/zip")], bytes).into_response();
                if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{fname}\"")) {
                    resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
                }
                resp
            }
            Err(e) => bad(e.to_string()),
        },
        Ok(Err(e)) => bad(e),
        Err(e) => bad(e.to_string()),
    }
}

async fn api_brain_import(AxPath(slug): AxPath<String>, mut mp: Multipart) -> Response {
    while let Ok(Some(field)) = mp.next_field().await {
        if let Ok(bytes) = field.bytes().await
            && !bytes.is_empty()
        {
            match cluster::import_channel_brain(&bytes, &slug) {
                Ok(v) => return ok(v),
                Err(e) => return bad(e),
            }
        }
    }
    bad("Upload a .zip Channel Brain file")
}

async fn api_list_packs() -> Response {
    ok(json!({"packs": cluster::list_niche_packs()}))
}

#[derive(Deserialize)]
struct InstallPackReq {
    pack_id: String,
    channel_slug: String,
}

async fn api_install_pack(Json(b): Json<InstallPackReq>) -> Response {
    match cluster::install_niche_pack(&b.pack_id, &b.channel_slug) {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_diagnostics() -> Response {
    ok(cluster::sanitized_diagnostics())
}

// ---------------------------------------------------------------------------
// Phase 7: Remote Phone Access (Cloudflare/Tailscale/QR), Revoke Sessions, Desktop Shutdown, SW
// ---------------------------------------------------------------------------

async fn api_remote_status() -> Response {
    ok(remote::remote_status())
}

#[derive(Deserialize)]
struct StartRemoteReq {
    mode: String,
    #[serde(default)]
    token: Option<String>,
}

async fn api_remote_start(Json(b): Json<StartRemoteReq>) -> Response {
    match remote::start_tunnel(&b.mode, b.token.as_deref()) {
        Ok(v) => ok(json!({"ok": true, "remote": v})),
        Err(e) => bad(e),
    }
}

async fn api_remote_stop() -> Response {
    remote::stop_tunnel();
    ok(json!({"ok": true, "remote": remote::remote_status()}))
}

async fn api_revoke_sessions() -> Response {
    match auth::revoke_all_sessions() {
        Ok(()) => ok(json!({"ok": true, "message": "All remote sessions revoked. Log back in."})),
        Err(e) => bad(e),
    }
}

async fn api_shutdown_studio() -> Response {
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        remote::stop_tunnel();
        updater::trigger_shutdown();
    });
    ok(json!({"ok": true, "stopping": true}))
}

async fn service_worker_js() -> Response {
    let body = include_str!("../assets/web/sw.js");
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::HeaderName::from_static("service-worker-allowed"), "/"),
        ],
        body,
    )
        .into_response()
}

pub fn v1_routes() -> Router {
    Router::new()
        .route("/sw.js", get(service_worker_js))
        // Phase 2: Agents, Skills, Personas, Recall, Schedules
        .route("/api/agents/team", get(api_agents_team_get).post(api_agents_team_save))
        .route("/api/agents/persona/{role}", put(api_save_persona))
        .route("/api/skills", get(api_list_skills).post(api_save_skill))
        .route("/api/skills/{slug}", delete(api_delete_skill))
        .route("/api/agents/niche-finder", post(api_niche_finder))
        .route("/api/agents/title-maker", post(api_title_maker))
        .route("/api/agents/description-maker", post(api_desc_maker))
        .route("/api/agents/scriptwriter", post(api_scriptwriter))
        .route("/api/agents/notify-review/{id}", post(api_notify_review))
        .route("/api/memory/recall", get(api_memory_recall))
        .route("/api/schedules", get(api_list_schedules).post(api_save_schedule))
        .route("/api/schedules/{id}", delete(api_delete_schedule))
        // Phase 3: Unlimited Social Accounts, Auto-Post Schedule & Max Stats
        .route("/api/social/accounts", get(api_list_social_accounts).post(api_save_social_account))
        .route("/api/social/accounts/{id}", delete(api_delete_social_account))
        .route("/api/publish/schedule", get(api_list_publish_schedule).post(api_create_publish_schedule))
        .route("/api/publish/auto-schedule/{id}", post(api_auto_schedule_clip))
        .route("/api/publish/schedule/{id}", delete(api_delete_publish_schedule))
        .route("/api/clips/{id}/metrics", get(api_get_clip_metrics).post(api_record_clip_metric))
        .route("/api/stats/overview", get(api_stats_overview))
        // Phase 4: 6D AI Rater, Reframe, Pre-Flight, B-Roll, TTS
        .route("/api/clips/{id}/rate", post(api_rate_clip))
        .route("/api/clips/{id}/calibrate", post(api_calibrate_clip))
        .route("/api/clips/{id}/reframe", post(api_reframe_clip))
        .route("/api/clips/{id}/preflight", get(api_preflight))
        .route("/api/broll/search", get(api_broll_search))
        .route("/api/tts/synthesize", post(api_tts_synth))
        // Phase 5: Guided Onboarding & 30s Demo
        .route("/api/onboarding/hardware", get(api_onboarding_hardware))
        .route("/api/onboarding/pull-model", post(api_onboarding_pull_model))
        .route("/api/onboarding/complete", post(api_onboarding_complete))
        .route("/api/onboarding/demo", post(api_onboarding_demo))
        // Phase 6: Cluster, Auto-LoRA, Cloud Sync, Brains, Packs, Diagnostics
        .route("/api/workers", get(api_list_workers))
        .route("/api/worker/heartbeat", post(api_worker_heartbeat))
        .route("/api/training/eval-gate/{slug}", get(api_lora_eval_gate))
        .route("/api/cloud/sync", post(api_cloud_sync))
        .route("/api/brains/{slug}/export", get(api_brain_export))
        .route("/api/brains/{slug}/import", post(api_brain_import))
        .route("/api/packs", get(api_list_packs))
        .route("/api/packs/install", post(api_install_pack))
        .route("/api/system/diagnostics", get(api_diagnostics))
        // Phase 7: Remote Phone Access, Revoke Sessions, Desktop Shutdown
        .route("/api/remote/status", get(api_remote_status))
        .route("/api/remote/start", post(api_remote_start))
        .route("/api/remote/stop", post(api_remote_stop))
        .route("/api/auth/revoke-sessions", post(api_revoke_sessions))
        .route("/api/system/shutdown", post(api_shutdown_studio))
}
