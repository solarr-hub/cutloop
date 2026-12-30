//! CutLoop v1.0 Extended HTTP API Routes:
//! * Multi-Agent Studio, Hermes/OpenClaw Personas & Skills, FTS5 Recall, Schedules
//! * Unlimited Multi-Account Auto-Posting (YouTube Shorts, TikTok, Instagram Reels) & Max Stat Tracking
//! * 6-Dimension Self-Learning AI Rating Engine, Motion Reframe, Pre-Flight, B-Roll, TTS
//! * Guided Hardware-Aware Onboarding Wizard (incl. Tesla P40, 128 GB Server, OpenRouter) & 30s Demo
//! * Distributed Worker Hub, Auto-LoRA Eval Gate, Cloud Sync (GDrive/OneDrive/Dropbox), Brain Packs
//! * Remote Phone Access Outside Wi-Fi (Cloudflare Tunnel + Tailscale + SVG QR Code) & Desktop Controls

use crate::{
    agents, auth, board, browser_publisher, cluster, collab_timeline, comfy, config, db, jobs, nextgen,
    onboarding, packs, production, providers, publisher, remote, swarm_scheduler, telemetry, updater, vault, workflows,
};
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
    match crate::posting::cancel(&id).await {
        Ok(()) => ok(json!({"ok": true})),
        Err(e) => bad(e),
    }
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

async fn api_setup_components() -> Response {
    ok(crate::installer::component_report().await)
}

#[derive(Deserialize, Default)]
struct SetupInstallReq {
    #[serde(default)]
    components: Vec<String>,
    #[serde(default)]
    editor_model: String,
    #[serde(default)]
    vision_model: String,
}

/// Queue the one-click installer for whatever no install in line already brings. They run one at a time.
async fn api_setup_install(body: Option<Json<SetupInstallReq>>) -> Response {
    let b = body.map(|j| j.0).unwrap_or_default();
    if let Some(unknown) = b.components.iter().find(|c| !crate::installer::COMPONENTS.contains(&c.as_str())) {
        return bad(format!("Unknown component: {unknown}"));
    }
    let model_ok = |m: &str| m.len() <= 120 && m.chars().all(|c| c.is_ascii_alphanumeric() || "._:-/".contains(c));
    if !model_ok(&b.editor_model) || !model_ok(&b.vision_model) {
        return bad("Invalid model name");
    }
    // Pressing two buttons quickly shouldn't queue the same part twice.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let mut wanted = json!({"components": b.components, "editor_model": b.editor_model, "vision_model": b.vision_model});
    let active: Vec<db::JobRecord> = db::unfinished_jobs().into_iter().filter(|j| j.kind == "install_deps").collect();
    let coming: Vec<Value> = active.iter().map(|j| j.payload.clone()).collect();
    let (all, missing) = crate::installer::still_needed(&coming, &wanted);
    // Everything somebody has to wait for, the last to finish at the end.
    let mut jobs: Vec<db::JobRecord> = active.into_iter().filter(|j| all.iter().any(|p| crate::installer::brings(&j.payload, p, &wanted))).collect();
    let ids = |jobs: &[db::JobRecord]| jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>();
    if missing.is_empty() {
        return ok(json!({"ok": true, "already_running": true, "job": jobs.last(), "jobs": ids(&jobs)}));
    }
    if missing.len() < all.len() {
        wanted["components"] = json!(missing);
    }
    match crate::jobs::enqueue("install_deps", "", "", wanted).await {
        Ok(job) => {
            jobs.push(job);
            (StatusCode::ACCEPTED, Json(json!({"ok": true, "job": jobs.last(), "jobs": ids(&jobs)}))).into_response()
        }
        Err(e) => bad(e),
    }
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
    match crate::domain::turn_off() {
        Ok(()) => ok(json!({"ok": true, "remote": remote::remote_status()})),
        Err(e) => bad(e),
    }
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

// ---------------------------------------------------------------------------
// Phase 8: Durable Workflows, Chrome CDP Auto-Scheduler, Zernio & Single-Use IG Media Token
// ---------------------------------------------------------------------------

async fn public_once_media(AxPath(token): AxPath<String>) -> Response {
    let Some(path) = db::consume_one_time_token(&token) else {
        return (StatusCode::NOT_FOUND, "Expired or revoked media token").into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "video/mp4"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Media file missing").into_response(),
    }
}

async fn api_workflows_list() -> Response {
    workflows::ensure_default_workflow();
    ok(json!({
        "definitions": db::list_workflow_defs(),
        "runs": db::list_workflow_runs(30),
        "chrome_available": browser_publisher::find_chrome_binary().is_some(),
        "chrome_profile_dir": browser_publisher::chrome_profile_dir().to_string_lossy()
    }))
}

#[derive(Deserialize)]
struct SaveWorkflowReq {
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    channel_slug: String,
    #[serde(default = "default_trig")]
    trigger_kind: String,
    #[serde(default)]
    cron_expr: String,
    #[serde(default)]
    steps: Value,
    #[serde(default)]
    driver_chain: Value,
    #[serde(default = "default_true")]
    enabled: bool,
}
fn default_trig() -> String {
    "ClipApproved".into()
}

async fn api_workflow_save(Json(b): Json<SaveWorkflowReq>) -> Response {
    let steps = if b.steps.is_array() { b.steps } else { json!(workflows::DEFAULT_STEPS) };
    let drivers = if b.driver_chain.is_array() { b.driver_chain } else { json!(["chrome_cdp", "zernio", "official_api", "mobile_pack"]) };
    match db::save_workflow_def(&b.id, &b.name, &b.channel_slug, &b.trigger_kind, &b.cron_expr, &steps, &drivers, b.enabled) {
        Ok(v) => ok(json!({"ok": true, "workflow": v})),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct RunWorkflowReq {
    #[serde(default = "default_wf_id")]
    workflow_id: String,
    clip_id: String,
    #[serde(default)]
    dry_run: bool,
}
fn default_wf_id() -> String {
    "default-shorts-pipeline".into()
}

async fn api_workflow_run(Json(b): Json<RunWorkflowReq>) -> Response {
    match workflows::run_workflow_for_clip(&b.workflow_id, &b.clip_id, b.dry_run).await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize, Default)]
struct BrowserLoginReq {
    #[serde(default)]
    platform: Option<String>,
}

async fn api_browser_login(body: Option<Json<BrowserLoginReq>>) -> Response {
    let plat = body.and_then(|b| b.0.platform);
    match browser_publisher::open_login_browser(plat.as_deref()) {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_browser_unpause(AxPath(account_id): AxPath<String>) -> Response {
    db::unpause_account_cdp(&account_id);
    ok(json!({"ok": true, "account_id": account_id}))
}

async fn api_mobile_ready_pack(AxPath(clip_id): AxPath<String>, Query(q): Query<PlatformQ>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let pkg = db::get_package(&clip.id).unwrap_or_else(|| {
        let prof = crate::vault::load_channel_profile(&clip.channel_slug);
        publisher::fallback_package(&clip, "", &prof)
    });
    ok(browser_publisher::build_mobile_ready_pack(&clip, &pkg, &q.platform))
}

async fn api_debug_screenshot(AxPath(name): AxPath<String>) -> Response {
    let safe = crate::util::sanitize_filename(&name);
    let path = browser_publisher::debug_screenshots_dir().join(safe);
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "image/png")], bytes).into_response(),
        Err(_) => not_found("Screenshot not found"),
    }
}

async fn api_clip_ratings_history(AxPath(clip_id): AxPath<String>) -> Response {
    ok(json!({"ratings": db::list_clip_ratings(&clip_id)}))
}

// ---------------------------------------------------------------------------
// Next-10 Power Features Routes
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DubReq {
    lang: String,
    #[serde(default)]
    voice: Option<String>,
}

async fn api_clip_dub(AxPath(clip_id): AxPath<String>, Json(b): Json<DubReq>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    match nextgen::dub_clip_to_language(&clip, &b.lang, b.voice.as_deref()).await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_clip_beats(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let p = if Path::new(&clip.export_path).is_file() { clip.export_path.clone() } else { clip.source_path.clone() };
    let res = tokio::task::spawn_blocking(move || nextgen::detect_audio_beats(Path::new(&p))).await.unwrap_or_default();
    ok(res)
}

async fn api_clip_dedupe(AxPath(clip_id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&clip_id) else {
        return not_found("Clip not found");
    };
    let res = tokio::task::spawn_blocking(move || nextgen::check_cross_channel_duplicate(&clip)).await.unwrap_or_default();
    ok(res)
}

async fn api_clip_voice_critique(AxPath(clip_id): AxPath<String>, mut mp: Multipart) -> Response {
    while let Ok(Some(field)) = mp.next_field().await {
        if let Ok(bytes) = field.bytes().await
            && !bytes.is_empty()
        {
            let tmp = config::uploads_dir().join(format!("vc_{}.webm", uuid::Uuid::new_v4().simple()));
            if tokio::fs::write(&tmp, &bytes).await.is_ok() {
                let res = nextgen::process_voice_critique(&clip_id, &tmp).await;
                let _ = tokio::fs::remove_file(&tmp).await;
                return match res {
                    Ok(v) => ok(v),
                    Err(e) => bad(e),
                };
            }
        }
    }
    bad("Upload a voice critique audio clip")
}

async fn api_list_competitors(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"competitors": db::list_competitors(ch)}))
}

#[derive(Deserialize)]
struct CompetitorScanReq {
    channel_slug: String,
    handle: String,
    #[serde(default = "default_yt")]
    platform: String,
    #[serde(default)]
    avg_views: i64,
    #[serde(default)]
    sample_videos: Vec<Value>,
}

async fn api_scan_competitor(Json(b): Json<CompetitorScanReq>) -> Response {
    ok(nextgen::analyze_competitor_outliers(&b.channel_slug, &b.handle, &b.platform, b.avg_views, &b.sample_videos).await)
}

async fn api_list_ctas(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"ctas": db::list_ctas(ch)}))
}

#[derive(Deserialize)]
struct SaveCtaReq {
    #[serde(default)]
    id: String,
    channel_slug: String,
    #[serde(default = "default_cta_kind")]
    kind: String,
    text: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    affiliate_code: String,
    #[serde(default)]
    revenue_est: f64,
    #[serde(default = "default_true")]
    enabled: bool,
}
fn default_cta_kind() -> String {
    "cta".into()
}

async fn api_save_cta(Json(b): Json<SaveCtaReq>) -> Response {
    match db::upsert_cta(&b.id, &b.channel_slug, &b.kind, &b.text, &b.url, &b.affiliate_code, b.revenue_est, b.enabled) {
        Ok(v) => ok(json!({"ok": true, "cta": v})),
        Err(e) => bad(e),
    }
}

async fn api_next_cta(AxPath(slug): AxPath<String>) -> Response {
    ok(nextgen::pick_next_cta(&slug))
}

#[derive(Deserialize)]
struct CommentDraftReq {
    #[serde(default)]
    channel_slug: String,
    comments: Vec<String>,
}

async fn api_draft_comments(Json(b): Json<CommentDraftReq>) -> Response {
    ok(nextgen::draft_comment_replies(&b.channel_slug, &b.comments).await)
}

async fn api_list_voices(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(json!({"voices": db::list_voice_avatars(ch)}))
}

#[derive(Deserialize)]
struct SaveVoiceReq {
    channel_slug: String,
    name: String,
    #[serde(default = "default_voice_id")]
    voice_id: String,
    #[serde(default = "default_kokoro")]
    tts_provider: String,
    #[serde(default)]
    avatar_path: String,
    #[serde(default)]
    style_prompt: String,
}
fn default_voice_id() -> String {
    "af_heart".into()
}
fn default_kokoro() -> String {
    "kokoro".into()
}

async fn api_save_voice(Json(b): Json<SaveVoiceReq>) -> Response {
    match db::upsert_voice_avatar(&b.channel_slug, &b.name, &b.voice_id, &b.tts_provider, &b.avatar_path, &b.style_prompt) {
        Ok(v) => ok(json!({"ok": true, "voice": v})),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct BenchModelItem {
    model: String,
    base_url: String,
    #[serde(default)]
    api_key: String,
}

#[derive(Deserialize)]
struct BenchReq {
    models: Vec<BenchModelItem>,
}

async fn api_run_benchmark(Json(b): Json<BenchReq>) -> Response {
    let list: Vec<(String, String, String)> = b.models.into_iter().map(|m| (m.model, m.base_url, m.api_key)).collect();
    ok(nextgen::run_model_benchmark(&list).await)
}

async fn api_list_benchmarks() -> Response {
    ok(json!({"benchmarks": db::list_model_benchmarks()}))
}

async fn api_list_streams() -> Response {
    ok(json!({"streams": db::list_stream_monitors()}))
}

#[derive(Deserialize)]
struct SaveStreamReq {
    channel_slug: String,
    #[serde(default = "default_twitch")]
    platform: String,
    stream_url: String,
    #[serde(default = "default_chat_th")]
    chat_threshold: i64,
}
fn default_twitch() -> String {
    "twitch".into()
}
fn default_chat_th() -> i64 {
    15
}

async fn api_save_stream(Json(b): Json<SaveStreamReq>) -> Response {
    match db::upsert_stream_monitor(&b.channel_slug, &b.platform, &b.stream_url, b.chat_threshold, "monitoring") {
        Ok(v) => ok(json!({"ok": true, "stream": v})),
        Err(e) => bad(e),
    }
}

// ---------------------------------------------------------------------------
// v1.2: Agent Message Board, Red-Pin Board, AI Graph Advisor, ComfyUI & 18 Niche Presets
// ---------------------------------------------------------------------------

async fn api_board_get(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(board::get_board_snapshot(ch))
}

#[derive(Deserialize)]
struct BoardMsgReq {
    #[serde(default)]
    channel_slug: String,
    #[serde(default = "default_human")]
    author_role: String,
    body: String,
    #[serde(default)]
    pin_id: String,
}
fn default_human() -> String {
    "human".into()
}

async fn api_board_post_msg(Json(b): Json<BoardMsgReq>) -> Response {
    if b.body.trim().is_empty() {
        return bad("Message body cannot be empty");
    }
    ok(board::post_and_dispatch(&b.channel_slug, &b.author_role, &b.body, &b.pin_id).await)
}

#[derive(Deserialize)]
struct BoardPinReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    channel_slug: String,
    #[serde(default = "default_note_kind")]
    kind: String,
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default = "default_px")]
    x: f64,
    #[serde(default = "default_py")]
    y: f64,
    #[serde(default = "default_red")]
    color: String,
}
fn default_note_kind() -> String {
    "note".into()
}
fn default_px() -> f64 {
    240.0
}
fn default_py() -> f64 {
    180.0
}
fn default_red() -> String {
    "#ef4444".into()
}

async fn api_board_add_pin(Json(b): Json<BoardPinReq>) -> Response {
    if b.title.trim().is_empty() {
        return bad("Pin title required");
    }
    let pin = db::upsert_board_pin(&b.id, &b.channel_slug, &b.kind, &b.title, &b.subtitle, b.x, b.y, &b.color, "", &json!({}));
    ok(json!({"ok": true, "pin": pin}))
}

#[derive(Deserialize)]
struct MovePinReq {
    x: f64,
    y: f64,
}

async fn api_board_move_pin(AxPath(id): AxPath<String>, Json(b): Json<MovePinReq>) -> Response {
    ok(json!({"ok": db::move_board_pin(&id, b.x.clamp(20.0, 2000.0), b.y.clamp(20.0, 1400.0))}))
}

async fn api_board_del_pin(AxPath(id): AxPath<String>) -> Response {
    ok(json!({"ok": db::delete_board_pin(&id)}))
}

#[derive(Deserialize)]
struct BoardEdgeReq {
    from_pin_id: String,
    to_pin_id: String,
    #[serde(default)]
    label: String,
    #[serde(default = "default_red")]
    color: String,
}

async fn api_board_add_edge(Json(b): Json<BoardEdgeReq>) -> Response {
    if b.from_pin_id.is_empty() || b.to_pin_id.is_empty() || b.from_pin_id == b.to_pin_id {
        return bad("Pick two distinct pins to connect with red string");
    }
    ok(json!({"ok": true, "edge": db::add_board_edge(&b.from_pin_id, &b.to_pin_id, &b.label, &b.color)}))
}

async fn api_board_del_edge(AxPath(id): AxPath<String>) -> Response {
    ok(json!({"ok": db::delete_board_edge(&id)}))
}

async fn api_board_sync(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.is_empty() { None } else { Some(q.channel.as_str()) };
    ok(board::auto_populate_red_pin_board(ch))
}

#[derive(Deserialize, Default)]
struct AdvisorReq {
    #[serde(default)]
    channel_slug: String,
}

async fn api_advisor_analyze(body: Option<Json<AdvisorReq>>) -> Response {
    let ch = body.map(|b| b.0.channel_slug).unwrap_or_default();
    ok(board::analyze_graphs_and_recommend_titles(&ch).await)
}

#[derive(Deserialize)]
struct AdvisorApplyReq {
    advice_id: String,
    #[serde(default)]
    channel_slug: String,
    formulas: Vec<String>,
}

async fn api_advisor_apply(Json(b): Json<AdvisorApplyReq>) -> Response {
    ok(board::apply_graph_advice(&b.advice_id, &b.channel_slug, &b.formulas))
}

async fn api_comfy_status() -> Response {
    ok(comfy::comfy_status().await)
}

#[derive(Deserialize)]
struct ComfyGenReq {
    #[serde(default)]
    channel_slug: String,
    #[serde(default = "default_img_kind")]
    kind: String,
    #[serde(default = "default_flux")]
    preset_id: String,
    prompt: String,
    #[serde(default)]
    negative_prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    custom_workflow: Option<Value>,
    #[serde(default = "default_cw")]
    width: u32,
    #[serde(default = "default_ch_h")]
    height: u32,
    #[serde(default = "default_csteps")]
    steps: u32,
}
fn default_img_kind() -> String {
    "image".into()
}
fn default_flux() -> String {
    "flux_realistic_img".into()
}
fn default_cw() -> u32 {
    768
}
fn default_ch_h() -> u32 {
    1344
}
fn default_csteps() -> u32 {
    8
}

async fn api_comfy_generate(Json(b): Json<ComfyGenReq>) -> Response {
    match comfy::generate_media(
        &b.channel_slug,
        &b.kind,
        &b.preset_id,
        &b.prompt,
        &b.negative_prompt,
        b.model.as_deref(),
        b.custom_workflow.as_ref(),
        b.width.clamp(256, 2048),
        b.height.clamp(256, 2048),
        b.steps.clamp(1, 60),
    )
    .await
    {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_niche_presets() -> Response {
    ok(json!({"presets": comfy::all_niche_presets()}))
}

#[derive(Deserialize)]
struct InstallNicheReq {
    preset_id: String,
    #[serde(default)]
    custom_slug: Option<String>,
}

async fn api_install_niche_preset(Json(b): Json<InstallNicheReq>) -> Response {
    match comfy::install_niche_preset(&b.preset_id, b.custom_slug.as_deref()) {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

// ---------------------------------------------------------------------------
// Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler & Shared-Weights KV Pool
// ---------------------------------------------------------------------------

async fn api_swarm_config_get() -> Response {
    ok(swarm_scheduler::get_swarm_config())
}

#[derive(Deserialize)]
struct SwarmConfigReq {
    execution_mode: String,
    #[serde(default = "default_swarm_agents")]
    max_agents_per_clip: usize,
    #[serde(default)]
    auto_parallel_threshold: Option<usize>,
    #[serde(default)]
    max_kv_slots: Option<usize>,
    #[serde(default)]
    vllm_channel_lora_map: Option<String>,
}
fn default_swarm_agents() -> usize {
    6
}

async fn api_swarm_config_save(Json(b): Json<SwarmConfigReq>) -> Response {
    match swarm_scheduler::save_swarm_config(
        &b.execution_mode,
        b.max_agents_per_clip,
        b.auto_parallel_threshold,
        b.max_kv_slots,
        b.vllm_channel_lora_map.as_deref(),
    ) {
        Ok(v) => ok(json!({"ok": true, "config": v})),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize, Default)]
struct SwarmDispatchReq {
    #[serde(default)]
    clip_id: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    urgent: bool,
    #[serde(default)]
    live_stream_drop: bool,
    #[serde(default)]
    queue_depth: Option<usize>,
    #[serde(default)]
    agents_per_clip: Option<usize>,
    #[serde(default)]
    simulate_slice_failure: Option<usize>,
}

async fn api_swarm_dispatch(body: Option<Json<SwarmDispatchReq>>) -> Response {
    let b = body.map(|x| x.0).unwrap_or_default();
    match swarm_scheduler::dispatch_swarm(
        b.clip_id.as_deref(),
        b.mode.as_deref(),
        b.urgent,
        b.live_stream_drop,
        b.queue_depth,
        b.agents_per_clip,
        b.simulate_slice_failure,
    )
    .await
    {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_swarm_runs() -> Response {
    let runs = db::list_swarm_runs(25);
    let latest_slices = runs
        .first()
        .and_then(|r| r["id"].as_str())
        .map(db::list_swarm_slices)
        .unwrap_or_default();
    ok(json!({"runs": runs, "latest_slices": latest_slices}))
}

#[derive(Deserialize, Default)]
struct ClipFilter {
    #[serde(default)]
    clip_id: String,
}

async fn api_swarm_cursors(Query(q): Query<ClipFilter>) -> Response {
    let cid = if q.clip_id.trim().is_empty() { None } else { Some(q.clip_id.trim()) };
    ok(collab_timeline::global().snapshot_cursors(cid))
}

async fn api_provider_kv_slots() -> Response {
    let snap = tokio::task::spawn_blocking(telemetry::snapshot).await.unwrap_or_else(|_| json!({}));
    let ram_gb = snap["memory"]["total_gb"].as_f64().unwrap_or(16.0);
    let gpus = snap["gpus"].as_array().cloned().unwrap_or_default();
    let vram_gb: f64 = gpus.iter().map(|g| g["mem_total_mb"].as_f64().unwrap_or(0.0) / 1024.0).sum();
    let gpu_name = gpus.first().and_then(|g| g["name"].as_str()).unwrap_or("");
    ok(providers::provider_kv_status(vram_gb, ram_gb, gpu_name))
}

// ---------------------------------------------------------------------------
// Buffer First-Class Integration: Channel Discovery & 1-Click Sync
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct BufferSyncReq {
    #[serde(default)]
    channel_slug: String,
    #[serde(default)]
    token: String,
    #[serde(default = "default_true")]
    save_token: bool,
}

async fn api_buffer_channels() -> Response {
    match publisher::buffer_list_channels(None).await {
        Ok(channels) => ok(json!({"ok": true, "channels": channels})),
        Err(e) => bad(e),
    }
}

async fn api_buffer_sync(Json(b): Json<BufferSyncReq>) -> Response {
    let tok = if b.token.trim().is_empty() { None } else { Some(b.token.as_str()) };
    match publisher::sync_buffer_channels_to_accounts(&b.channel_slug, tok, b.save_token).await {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

// ---------------------------------------------------------------------------
// v1.8: Video Style Presets ("Studio Packs") & Full VOD Auto-Clipper
// ---------------------------------------------------------------------------

async fn api_studio_packs_list() -> Response {
    ok(packs::list_packs_with_status())
}

#[derive(Deserialize)]
struct CustomPackReq {
    repo_url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    category: String,
}

async fn api_studio_packs_add_custom(Json(b): Json<CustomPackReq>) -> Response {
    match packs::add_custom_pack(&b.repo_url, Some(&b.name), Some(&b.tagline), Some(&b.category)) {
        Ok(pack) => ok(json!({"ok": true, "pack": pack, "catalog": packs::list_packs_with_status()})),
        Err(e) => bad(e),
    }
}

async fn api_studio_packs_delete(AxPath(id): AxPath<String>) -> Response {
    match packs::remove_pack(&id) {
        Ok(v) => ok(v),
        Err(e) => bad(e),
    }
}

async fn api_studio_pack_install(AxPath(id): AxPath<String>) -> Response {
    if packs::find_pack(&id).is_none() {
        return not_found("Style preset not found");
    }
    match jobs::enqueue("pack_install", "", "", json!({"pack_id": id})).await {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job": job}))).into_response(),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct PackGenerateReq {
    #[serde(default)]
    channel_slug: String,
    topic: String,
    #[serde(default = "default_dur_45")]
    duration_sec: u64,
    #[serde(default)]
    auto_upload: bool,
}
fn default_dur_45() -> u64 {
    45
}

async fn api_studio_pack_generate(AxPath(id): AxPath<String>, Json(b): Json<PackGenerateReq>) -> Response {
    if packs::find_pack(&id).is_none() {
        return not_found("Style preset not found");
    }
    if b.topic.trim().is_empty() {
        return bad("Enter a topic or story idea first");
    }
    let ch = if b.channel_slug.trim().is_empty() { "starter".to_string() } else { vault::slugify(&b.channel_slug) };
    vault::ensure_channel_vault(&ch, &ch, "General Shorts", "faceless_explainer", &[], "full_action");
    let payload = json!({
        "pack_id": id,
        "channel_slug": ch,
        "topic": b.topic.trim(),
        "duration_sec": b.duration_sec.clamp(15, 180),
        "auto_upload": b.auto_upload,
    });
    match jobs::enqueue("pack_generate", &ch, "", payload).await {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job": job}))).into_response(),
        Err(e) => bad(e),
    }
}

fn default_autopilot_cfg() -> Value {
    json!({
        "enabled": false,
        "auto_download": true,
        "auto_clip": true,
        "auto_upload": false,
        "watch_urls": [],
        "clip_count": 3,
        "min_sec": 30,
        "max_sec": 75,
        "layout_mode": "full_action",
        "check_every_hours": 6
    })
}

async fn api_autopilot_get(Query(q): Query<ChannelFilter>) -> Response {
    let ch = if q.channel.trim().is_empty() {
        vault::list_channels()
            .first()
            .and_then(|c| c["slug"].as_str())
            .unwrap_or("starter")
            .to_string()
    } else {
        vault::slugify(&q.channel)
    };
    let prof = vault::load_channel_profile(&ch);
    let mut cfg = default_autopilot_cfg();
    if let (Some(dst), Some(src)) = (cfg.as_object_mut(), prof["autopilot"].as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let accounts = db::list_social_accounts(Some(&ch));
    ok(json!({
        "channel_slug": ch,
        "config": cfg,
        "connected_accounts": accounts,
        "has_yt_dlp": packs::tool_exists("yt-dlp"),
    }))
}

#[derive(Deserialize)]
struct AutopilotConfigReq {
    channel_slug: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_true")]
    auto_download: bool,
    #[serde(default = "default_true")]
    auto_clip: bool,
    #[serde(default)]
    auto_upload: bool,
    #[serde(default)]
    watch_urls: Vec<String>,
    #[serde(default = "default_clip_count")]
    clip_count: u64,
    #[serde(default = "default_min_sec")]
    min_sec: u64,
    #[serde(default = "default_max_sec")]
    max_sec: u64,
    #[serde(default = "default_layout_full")]
    layout_mode: String,
    #[serde(default = "default_check_hours")]
    check_every_hours: u64,
}
fn default_clip_count() -> u64 { 3 }
fn default_min_sec() -> u64 { 30 }
fn default_max_sec() -> u64 { 75 }
fn default_layout_full() -> String { "full_action".into() }
fn default_check_hours() -> u64 { 6 }

async fn api_autopilot_save(Json(b): Json<AutopilotConfigReq>) -> Response {
    let ch = vault::slugify(&b.channel_slug);
    vault::ensure_channel_vault(&ch, &ch, "General Shorts", "vod_clip", &[], &b.layout_mode);
    let mut clean_urls = Vec::new();
    for u in &b.watch_urls {
        let t = u.trim();
        if t.is_empty() {
            continue;
        }
        match crate::util::validate_remote_media_url(t) {
            Ok(valid) => clean_urls.push(valid),
            Err(e) => return bad(format!("Invalid watch URL '{t}': {e}")),
        }
    }
    let mut prof = vault::load_channel_profile(&ch);
    if !prof.is_object() {
        prof = json!({});
    }
    let cfg = json!({
        "enabled": b.enabled,
        "auto_download": b.auto_download,
        "auto_clip": b.auto_clip,
        "auto_upload": b.auto_upload,
        "watch_urls": clean_urls,
        "clip_count": b.clip_count.clamp(1, 10),
        "min_sec": b.min_sec.clamp(10, 180),
        "max_sec": b.max_sec.clamp(15, 300),
        "layout_mode": b.layout_mode,
        "check_every_hours": b.check_every_hours.clamp(1, 48),
    });
    prof["autopilot"] = cfg.clone();
    if let Err(e) = vault::save_channel_profile(&ch, &prof) {
        return bad(e);
    }
    for u in &clean_urls {
        let plat = if u.to_ascii_lowercase().contains("twitch.tv") { "twitch" } else { "youtube" };
        let _ = db::upsert_stream_monitor(&ch, plat, u, 15, if b.enabled { "monitoring" } else { "paused" });
    }
    ok(json!({"ok": true, "channel_slug": ch, "config": cfg}))
}

#[derive(Deserialize)]
struct AutopilotRunReq {
    channel_slug: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    vod_id: String,
    #[serde(default = "default_true")]
    auto_clip: bool,
    #[serde(default)]
    auto_upload: bool,
    #[serde(default = "default_clip_count")]
    clip_count: u64,
    #[serde(default = "default_min_sec")]
    min_sec: u64,
    #[serde(default = "default_max_sec")]
    max_sec: u64,
    #[serde(default = "default_layout_full")]
    layout_mode: String,
}

async fn api_autopilot_run(Json(b): Json<AutopilotRunReq>) -> Response {
    let ch = vault::slugify(&b.channel_slug);
    vault::ensure_channel_vault(&ch, &ch, "General Shorts", "vod_clip", &[], &b.layout_mode);
    let mut target_url = b.url.trim().to_string();
    if target_url.is_empty() && b.vod_id.trim().is_empty() {
        let prof = vault::load_channel_profile(&ch);
        if let Some(first) = prof["autopilot"]["watch_urls"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
            target_url = first.to_string();
        }
    }
    if target_url.is_empty() && b.vod_id.trim().is_empty() {
        return bad("Paste a YouTube/Twitch VOD or creator channel link (or add one to your Watchlist).");
    }
    if !target_url.is_empty() {
        match crate::util::validate_remote_media_url(&target_url) {
            Ok(v) => target_url = v,
            Err(e) => return bad(format!("{e} (full http(s) YouTube or Twitch URL)")),
        }
    }
    let payload = json!({
        "channel_slug": ch,
        "url": target_url,
        "vod_id": b.vod_id.trim(),
        "auto_clip": b.auto_clip,
        "auto_upload": b.auto_upload,
        "clip_count": b.clip_count.clamp(1, 10),
        "min_sec": b.min_sec.clamp(10, 180),
        "max_sec": b.max_sec.clamp(15, 300),
        "layout_mode": b.layout_mode,
    });
    match jobs::enqueue("vod_autopilot", &ch, "", payload).await {
        Ok(job) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job": job}))).into_response(),
        Err(e) => bad(e),
    }
}

pub fn v1_routes() -> Router {
    Router::new()
        .route("/sw.js", get(service_worker_js))
        .route("/public/once/{token}", get(public_once_media))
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
        .route("/api/clips/{id}/ratings", get(api_clip_ratings_history))
        .route("/api/clips/{id}/calibrate", post(api_calibrate_clip))
        .route("/api/clips/{id}/reframe", post(api_reframe_clip))
        .route("/api/clips/{id}/preflight", get(api_preflight))
        .route("/api/broll/search", get(api_broll_search))
        .route("/api/tts/synthesize", post(api_tts_synth))
        // Phase 5: Guided Onboarding & 30s Demo
        .route("/api/onboarding/hardware", get(api_onboarding_hardware))
        .route("/api/setup/components", get(api_setup_components))
        .route("/api/setup/install", post(api_setup_install))
        .route("/api/onboarding/pull-model", post(api_onboarding_pull_model))
        .route("/api/onboarding/complete", post(api_onboarding_complete))
        .route("/api/onboarding/demo", post(api_onboarding_demo))
        // Phase 6: Cluster, Auto-LoRA, Cloud Sync, Brains, Packs, Diagnostics
        .route("/api/workers", get(api_list_workers))
        .route("/api/worker/heartbeat", post(api_worker_heartbeat))
        .route("/api/training/eval-gate/{slug}", get(api_lora_eval_gate))
        .route("/api/cloud/sync", post(api_cloud_sync))
        .route("/api/brains/{slug}/export", get(api_brain_export))
        .route("/api/brains/{slug}/import", post(api_brain_import).layer(crate::server::upload_body_limit()))
        .route("/api/packs", get(api_list_packs))
        .route("/api/packs/install", post(api_install_pack))
        .route("/api/system/diagnostics", get(api_diagnostics))
        // Phase 7: Remote Phone Access, Revoke Sessions, Desktop Shutdown
        .route("/api/remote/status", get(api_remote_status))
        .route("/api/remote/start", post(api_remote_start))
        .route("/api/remote/stop", post(api_remote_stop))
        .route("/api/auth/revoke-sessions", post(api_revoke_sessions))
        .route("/api/system/shutdown", post(api_shutdown_studio))
        // Phase 8: Durable Workflows, Chrome CDP Auto-Scheduler, Zernio & Mobile Export Pack
        .route("/api/workflows", get(api_workflows_list).post(api_workflow_save))
        .route("/api/workflows/run", post(api_workflow_run))
        .route("/api/browser/login", post(api_browser_login))
        .route("/api/browser/unpause/{id}", post(api_browser_unpause))
        .route("/api/publish/{id}/mobile-pack", get(api_mobile_ready_pack))
        .route("/api/debug/screenshot/{name}", get(api_debug_screenshot))
        // Next-10 Power Features
        .route("/api/clips/{id}/dub", post(api_clip_dub))
        .route("/api/clips/{id}/beats", get(api_clip_beats))
        .route("/api/clips/{id}/dedupe", get(api_clip_dedupe))
        .route("/api/clips/{id}/voice-critique", post(api_clip_voice_critique).layer(crate::server::upload_body_limit()))
        .route("/api/competitors", get(api_list_competitors).post(api_scan_competitor))
        .route("/api/ctas", get(api_list_ctas).post(api_save_cta))
        .route("/api/ctas/next/{slug}", post(api_next_cta))
        .route("/api/comments/draft", post(api_draft_comments))
        .route("/api/voices", get(api_list_voices).post(api_save_voice))
        .route("/api/benchmark/run", get(api_list_benchmarks).post(api_run_benchmark))
        .route("/api/streams", get(api_list_streams).post(api_save_stream))
        // v1.2: Agent Message Board, Red-Pin Evidence Board, AI Graph Advisor, ComfyUI & 18 Niche Presets
        .route("/api/board", get(api_board_get))
        .route("/api/board/messages", post(api_board_post_msg))
        .route("/api/board/pins", post(api_board_add_pin))
        .route("/api/board/pins/{id}", put(api_board_move_pin).delete(api_board_del_pin))
        .route("/api/board/edges", post(api_board_add_edge))
        .route("/api/board/edges/{id}", delete(api_board_del_edge))
        .route("/api/board/sync", post(api_board_sync))
        .route("/api/advisor/analyze", post(api_advisor_analyze))
        .route("/api/advisor/apply", post(api_advisor_apply))
        .route("/api/comfy/status", get(api_comfy_status))
        .route("/api/comfy/generate", post(api_comfy_generate))
        .route("/api/niche-presets", get(api_niche_presets))
        .route("/api/niche-presets/install", post(api_install_niche_preset))
        // Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler, Live 10-Cursor Timeline & Shared KV Slots
        .route("/api/swarm/config", get(api_swarm_config_get).post(api_swarm_config_save))
        .route("/api/swarm/dispatch", post(api_swarm_dispatch))
        .route("/api/swarm/runs", get(api_swarm_runs))
        .route("/api/swarm/cursors", get(api_swarm_cursors))
        .route("/api/providers/kv-slots", get(api_provider_kv_slots))
        // Buffer First-Class Channel Discovery & 1-Click Account Sync
        .route("/api/social/buffer/channels", get(api_buffer_channels))
        .route("/api/social/buffer/sync", post(api_buffer_sync))
        // v1.8: Video Style Presets ("Studio Packs") & Full VOD Auto-Clipper
        .route("/api/studio/packs", get(api_studio_packs_list))
        .route("/api/studio/packs/custom", post(api_studio_packs_add_custom))
        .route("/api/studio/packs/{id}", delete(api_studio_packs_delete))
        .route("/api/studio/packs/{id}/install", post(api_studio_pack_install))
        .route("/api/studio/packs/{id}/generate", post(api_studio_pack_generate))
        .route("/api/clips/autopilot", get(api_autopilot_get))
        .route("/api/clips/autopilot/config", post(api_autopilot_save))
        .route("/api/clips/autopilot/run", post(api_autopilot_run))
}
