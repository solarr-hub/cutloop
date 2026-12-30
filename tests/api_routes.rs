//! HTTP API integration tests (open local mode — no password).

mod common;

use axum::http::{StatusCode, header};
use common::*;
use cutloop::db::{self, ClipRecord};
use cutloop::vault::{NewRule, RuleSignal, get_compiled_context, record_learned_rule};
use serde_json::{Value, json};
use tokio_stream::StreamExt;

fn init() -> axum::Router {
    setup("routes", "MAX_UPLOAD_MB=16");
    app()
}

/// Tests that save settings take turns: they all share one `.env`.
static SAVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn save_settings(app: &axum::Router, updates: Value) -> Value {
    let r = send(app, json_req("POST", "/api/providers", &json!({ "updates": updates }))).await;
    assert_eq!(r.status(), StatusCode::OK);
    body_json(r).await
}

fn rule<'a>(slug: &'a str, body: &'a str, signals: &'a [RuleSignal]) -> NewRule<'a> {
    NewRule { subfolder: "mistakes", note_slug: slug, title: slug, body, tags: &[], signals, actor: "human" }
}

fn insert_clip(id: &str, export: &std::path::Path) -> ClipRecord {
    let rec = ClipRecord {
        id: id.into(),
        channel_slug: "api-chan".into(),
        pipeline: "vod_clip".into(),
        title: "API Clip".into(),
        status: "pending".into(),
        version: 1,
        export_path: export.to_string_lossy().to_string(),
        plan: json!({"bgm": {"volume": 0.3}, "cuts": [{"start": 0, "end": 5}]}),
        ..Default::default()
    };
    let saved = db::upsert_clip(&rec).unwrap();
    db::record_version(&saved, "v1 test", "test").unwrap();
    saved
}

#[tokio::test]
async fn health_index_and_static_assets() {
    let app = init();
    let r = send(&app, get("/health")).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = body_json(r).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["schema"], db::SCHEMA_VERSION);

    let r = send(&app, get("/")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers().get("content-security-policy").is_some());
    assert_eq!(r.headers()["x-frame-options"], "DENY");
    let html = String::from_utf8(body_bytes(r).await).unwrap();
    assert!(html.contains("CutLoop"));

    let r = send(&app, get("/static/app.js")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()[header::CONTENT_TYPE].to_str().unwrap().contains("javascript"));
    assert_eq!(send(&app, get("/static/nope.js")).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn system_endpoint_reports_telemetry_and_counts() {
    let app = init();
    let v = body_json(send(&app, get("/api/system")).await).await;
    assert!(v["telemetry"]["cpu"]["logical_cores"].as_u64().unwrap() >= 1);
    assert!(v["telemetry"]["memory"]["total_gb"].as_f64().unwrap() > 0.0);
    assert!(v["counts"]["channels"].is_number());
    assert!(v["update"]["current_version"].is_string());
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn channels_create_list_and_profile() {
    let app = init();
    let r = send(&app, json_req("POST", "/api/channels", &json!({"display_name": "How Cars Work", "niche": "Cars"}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = body_json(r).await;
    assert_eq!(v["slug"], "how-cars-work");
    let r = send(&app, json_req("POST", "/api/channels", &json!({"display_name": "   "}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    let list = body_json(send(&app, get("/api/channels")).await).await;
    let ch = list["channels"].as_array().unwrap().iter().find(|c| c["slug"] == "how-cars-work").cloned().unwrap();
    let mut prof = ch["profile"].clone();
    prof["audio"]["target_lufs"] = json!(-13.0);
    let r = send(&app, json_req("PUT", "/api/channels/how-cars-work/profile", &json!({"profile": prof}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["profile"]["audio"]["target_lufs"], -13.0);
    let r = send(&app, json_req("PUT", "/api/channels/how-cars-work/profile", &json!({"profile": [1, 2]}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "profile must be an object");
}

#[tokio::test]
async fn vault_notes_crud_and_traversal_protection() {
    let app = init();
    send(&app, json_req("POST", "/api/channels", &json!({"display_name": "Vault Chan"}))).await;
    let raw = "---\ntags: [test]\n---\n# My Pattern\n\nAlways see [[core_rules]].\n";
    let r = send(&app, json_req("PUT", "/api/vault/note", &json!({"path": "channels/vault-chan/patterns/my-pattern.md", "raw": raw}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = body_json(send(&app, get("/api/vault/note?path=channels/vault-chan/patterns/my-pattern.md")).await).await;
    assert_eq!(v["note"]["title"], "My Pattern");
    assert_eq!(v["note"]["links"], json!(["core_rules"]));

    for bad in ["../../evil.md", "/etc/evil.md", "C:/evil.md", "channels/vault-chan/x.exe", "channels/../../../evil.md"] {
        let r = send(&app, json_req("PUT", "/api/vault/note", &json!({"path": bad, "raw": "x"}))).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad} must be rejected");
    }
    assert_eq!(send(&app, get("/api/vault/note?path=../.env")).await.status(), StatusCode::NOT_FOUND);

    let r = body_json(send(&app, get("/api/vault/resolve?stem=core_rules&channel=vault-chan")).await).await;
    assert_eq!(r["path"], "_global/core_rules.md");
    let s = body_json(send(&app, get("/api/vault/notes?channel=vault-chan&q=pattern")).await).await;
    assert!(s["notes"].as_array().unwrap().iter().any(|n| n["id"] == "my-pattern"));
    let g = body_json(send(&app, get("/api/vault/graph?channel=vault-chan")).await).await;
    assert!(g["edges"].as_array().unwrap().iter().any(|e| e["target"] == "_global/core_rules.md"));
}

#[tokio::test]
async fn vault_rule_contradictions_supersede_old_rules() {
    let app = init();
    send(&app, json_req("POST", "/api/channels", &json!({"display_name": "Rules Chan"}))).await;
    let down = [RuleSignal::new("bgm.volume", "decrease")];
    let up = [RuleSignal::new("bgm.volume", "increase")];
    record_learned_rule("rules-chan", &rule("fix-a", "- Lowered the music a lot", &down)).unwrap();
    record_learned_rule("rules-chan", &rule("fix-b", "- Lowered the music again", &down)).unwrap();
    let out = record_learned_rule("rules-chan", &rule("fix-c", "- Music slightly louder please", &up)).unwrap();
    assert_eq!(out.superseded, vec!["fix-b".to_string()], "fix-a was already merged into fix-b");

    let v = body_json(send(&app, get("/api/vault/rules?channel=rules-chan")).await).await;
    let rules = v["rules"].as_array().unwrap();
    let status = |id: &str| rules.iter().find(|r| r["note"] == id).unwrap()["status"].as_str().unwrap().to_string();
    assert_eq!(status("fix-a"), "merged");
    assert_eq!(status("fix-b"), "superseded");
    assert_eq!(status("fix-c"), "active");
    assert_eq!(rules.iter().filter(|r| r["status"] == "active").count(), 1, "exactly one active rule per key");

    let compiled = body_json(send(&app, json_req("POST", "/api/vault/consolidate/rules-chan", &json!({}))).await).await["compiled"].as_str().unwrap().to_string();
    assert!(compiled.contains("**bgm.volume ↑**"));
    assert!(compiled.contains("## Superseded"));
    let ctx = get_compiled_context("rules-chan", "music volume");
    assert!(ctx.contains("Music slightly louder please"));
    assert!(!ctx.contains("Lowered the music again") && !ctx.contains("Lowered the music a lot"), "superseded rules never reach the LLM:\n{ctx}");
    assert!(send(&app, get("/api/vault/rules")).await.status() == StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn providers_filter_keys_and_hide_secrets() {
    let app = init();
    let _turn = SAVING.lock().await;
    let r = send(&app, json_req("POST", "/api/providers", &json!({"updates": {"EDITOR_MODEL": "qwen3:8b", "EDITOR_API_KEY": "sk-test-secret", "CUTLOOP_PASSWORD_HASH": "pwned"}}))).await;
    let v = body_json(r).await;
    assert_eq!(v["rejected_keys"], json!(["CUTLOOP_PASSWORD_HASH"]));
    let p = body_json(send(&app, get("/api/providers")).await).await;
    assert_eq!(p["editor_model"], "qwen3:8b");
    assert!(!p.to_string().contains("sk-test-secret"), "secrets are never echoed back");
    assert!(cutloop::config::load_settings().password_hash.is_empty(), "password hash cannot be set via providers");
}

#[tokio::test]
async fn clips_versions_verdicts_and_queued_critique() {
    let app = init();
    let dir = cutloop::config::exports_dir().join("api-chan");
    std::fs::create_dir_all(&dir).unwrap();
    let export = dir.join("APIC-000001_v1.mp4");
    std::fs::write(&export, b"0123456789abcdefghij").unwrap();
    insert_clip("APIC-000001", &export);

    let list = body_json(send(&app, get("/api/clips?channel=api-chan")).await).await;
    let c = list["clips"].as_array().unwrap().iter().find(|c| c["id"] == "APIC-000001").cloned().unwrap();
    assert_eq!(c["media_url"], "/media/APIC-000001?ver=1");
    let vers = body_json(send(&app, get("/api/clips/APIC-000001/versions")).await).await;
    assert_eq!(vers["versions"].as_array().unwrap().len(), 1);
    assert_eq!(vers["versions"][0]["available"], true);

    // Range streaming
    let r = send(&app, get_with("/media/APIC-000001", &[("range", "bytes=0-9")])).await;
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-9/20");
    assert_eq!(body_bytes(r).await, b"0123456789");
    let r = send(&app, get_with("/media/APIC-000001", &[("range", "bytes=-5")])).await;
    assert_eq!(body_bytes(r).await, b"fghij");
    let r = send(&app, get_with("/media/APIC-000001", &[("range", "bytes=50-")])).await;
    assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let r = send(&app, get("/media/APIC-000001")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_bytes(r).await.len(), 20);
    assert_eq!(send(&app, get("/media/APIC-000001?ver=9")).await.status(), StatusCode::NOT_FOUND);

    // RE_EDIT needs a critique; with one it is queued as an async job
    let r = send(&app, json_req("POST", "/api/clips/APIC-000001/critique", &json!({"verdict": "RE_EDIT", "critique": ""}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = send(&app, json_req("POST", "/api/clips/APIC-000001/critique", &json!({"verdict": "RE_EDIT", "critique": "music too loud"}))).await;
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let job_id = body_json(r).await["job"]["id"].as_str().unwrap().to_string();
    let j = body_json(send(&app, get(&format!("/api/jobs/{job_id}"))).await).await;
    assert_eq!(j["job"]["status"], "queued");
    assert_eq!(j["job"]["kind"], "critique");
    let r = send(&app, json_req("POST", &format!("/api/jobs/{job_id}/retry"), &json!({}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "cannot retry a queued job");

    // APPROVE is applied inline
    let r = send(&app, json_req("POST", "/api/clips/APIC-000001/critique", &json!({"verdict": "APPROVE"}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["clip"]["status"], "approved");
    assert_eq!(send(&app, json_req("POST", "/api/clips/NOPE/critique", &json!({"verdict": "APPROVE"}))).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn publish_package_limits_and_signed_links() {
    let app = init();
    let export = cutloop::config::exports_dir().join("api-chan").join("PUBL-000001_v1.mp4");
    std::fs::create_dir_all(export.parent().unwrap()).unwrap();
    std::fs::write(&export, b"video").unwrap();
    insert_clip("PUBL-000001", &export);
    let v = body_json(send(&app, get("/api/publish/PUBL-000001")).await).await;
    assert!(v["package"].is_null());
    let pkg = json!({"platforms": {"youtube_shorts": {"title": "t".repeat(300), "description": "d", "hashtags": ["cars"]}}});
    let saved = body_json(send(&app, json_req("PUT", "/api/publish/PUBL-000001", &json!({"package": pkg}))).await).await;
    assert!(saved["package"]["platforms"]["youtube_shorts"]["title"].as_str().unwrap().chars().count() <= 100);
    assert_eq!(saved["package"]["platforms"]["youtube_shorts"]["hashtags"][0], "#Shorts");
    let r = send(&app, json_req("POST", "/api/publish/PUBL-000001/push", &json!({"target": "webhook"}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "webhook not configured");
    let r = send(&app, get("/public/media/PUBL-000001/video?v=1&exp=99999999999&sig=deadbeef")).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn asset_library_upload_list_delete() {
    let app = init();
    let r = send(&app, multipart("/api/assets/upload", &[("kind", "bgm")], Some(("my song.wav", b"RIFF....WAVEfmt ")))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let list = body_json(send(&app, get("/api/assets")).await).await;
    let a = list["assets"].as_array().unwrap().iter().find(|a| a["name"] == "my song.wav").cloned().unwrap();
    assert_eq!(a["kind"], "bgm");
    let r = send(&app, multipart("/api/assets/upload", &[("kind", "bgm")], Some(("evil.exe", b"MZ")))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = send(&app, json_req("DELETE", "/api/assets?path=../.env", &json!({}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = send(&app, json_req("DELETE", &format!("/api/assets?path={}", a["rel_path"].as_str().unwrap().replace(' ', "%20")), &json!({}))).await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn vod_and_job_validation() {
    let app = init();
    let r = send(&app, json_req("POST", "/api/vods/url", &json!({"channel_slug": "x", "url": "not a url"}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, json_req("POST", "/api/jobs/missing/retry", &json!({}))).await.status(), StatusCode::BAD_REQUEST);
    let jobs = body_json(send(&app, get("/api/jobs?limit=5")).await).await;
    assert!(jobs["jobs"].is_array());
    let vods = body_json(send(&app, get("/api/vods")).await).await;
    assert!(vods["vods"].is_array());
}

#[tokio::test]
async fn cleanup_dry_run_and_backup() {
    let app = init();
    let v = body_json(send(&app, json_req("POST", "/api/system/cleanup", &json!({"dry_run": true}))).await).await;
    assert_eq!(v["dry_run"], true);
    assert!(v["items"].is_array());
    let b = body_json(send(&app, json_req("POST", "/api/system/backup", &json!({}))).await).await;
    assert_eq!(b["ok"], true);
    assert!(std::path::Path::new(b["path"].as_str().unwrap()).exists());
    for i in 0..3 {
        std::fs::write(cutloop::config::backups_dir().join(format!("cutloop-2000010{i}.db")), b"x").unwrap();
    }
    assert!(cutloop::server::rotate_backups(2) >= 2);
}

#[tokio::test]
async fn sse_stream_says_hello_and_relays_events() {
    let app = init();
    let r = send(&app, get("/api/events")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/event-stream"));
    use http_body_util::BodyExt;
    let mut body = r.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("event: hello"));
    cutloop::events::publish("job", json!({"job_id": "sse-test", "pct": 42}));
    let mut seen = String::new();
    for _ in 0..20 {
        let f = tokio::time::timeout(std::time::Duration::from_secs(3), body.frame()).await.unwrap().unwrap().unwrap();
        if let Ok(d) = f.into_data() {
            seen.push_str(&String::from_utf8_lossy(&d));
            if seen.contains("sse-test") {
                break;
            }
        }
    }
    assert!(seen.contains("event: job") && seen.contains("sse-test"), "{seen}");
}

#[tokio::test]
async fn telemetry_endpoint_has_learning_curves_and_models() {
    let app = init();
    let v: Value = body_json(send(&app, get("/api/system/telemetry")).await).await;
    assert!(v["system"]["cpu"]["cores"].is_array());
    assert!(v["storage"]["disk"].is_object() || v["storage"]["disk"].is_null());
    assert!(v["learning_curves"].is_object());
    assert!(v["models"]["endpoints"].is_array());
}

#[tokio::test]
async fn open_mode_blocks_dns_rebinding_and_cross_site_posts() {
    let app = init();
    // DNS rebinding: a foreign domain pointed at 127.0.0.1 must not reach the passwordless API.
    let r = send(&app, get_with("/api/providers", &[("host", "evil.example:8420")])).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    for ok_host in ["127.0.0.1:8420", "localhost:8420", "[::1]:8420"] {
        assert_eq!(send(&app, get_with("/api/system", &[("host", ok_host)])).await.status(), StatusCode::OK, "{ok_host}");
    }
    // Cross-site POST (form or fetch) with a foreign Origin is refused; same-origin is fine.
    let mut req = json_req("POST", "/api/channels", &json!({"display_name": "CSRF Chan"}));
    req.headers_mut().insert("host", "127.0.0.1:8420".parse().unwrap());
    req.headers_mut().insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(send(&app, req).await.status(), StatusCode::FORBIDDEN);
    let mut req = json_req("POST", "/api/channels", &json!({"display_name": "Same Origin Chan"}));
    req.headers_mut().insert("host", "127.0.0.1:8420".parse().unwrap());
    req.headers_mut().insert("origin", "http://127.0.0.1:8420".parse().unwrap());
    assert_eq!(send(&app, req).await.status(), StatusCode::OK);
    let mut req = json_req("POST", "/api/channels", &json!({"display_name": "Null Origin"}));
    req.headers_mut().insert("origin", "null".parse().unwrap());
    assert_eq!(send(&app, req).await.status(), StatusCode::FORBIDDEN, "sandboxed iframes send Origin: null");
}

#[tokio::test]
async fn ytdlp_option_injection_urls_are_rejected() {
    let app = init();
    for url in ["--exec=calc.exe", "-o/tmp/x", "file:///etc/passwd", "https://-evil"] {
        let r = send(&app, json_req("POST", "/api/references/url", &json!({"channel_slug": "x", "url": url}))).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "reference url {url}");
        let r = send(&app, json_req("POST", "/api/vods/url", &json!({"channel_slug": "x", "url": url}))).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "vod url {url}");
    }
}

#[tokio::test]
async fn json_routes_cap_request_bodies() {
    let app = init();
    let big = format!("{{\"display_name\":\"{}\"}}", "a".repeat(3 * 1024 * 1024));
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/channels")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(big))
        .unwrap();
    assert_eq!(send(&app, req).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn setup_installer_endpoints_validate_and_dedupe() {
    let app = init();
    let rep = body_json(send(&app, get("/api/setup/components")).await).await;
    let ids: Vec<&str> = rep["components"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["ffmpeg", "yt_dlp", "ollama", "whisper", "models", "cloudflared", "obsidian"]);
    assert!(rep["free_disk_gb"].is_number() && rep["missing_download_gb"].is_number());
    let r = send(&app, json_req("POST", "/api/setup/install", &json!({"components": ["rm -rf /"]}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "unknown components rejected");
    let r = send(&app, json_req("POST", "/api/setup/install", &json!({"editor_model": "qwen3:14b; calc.exe"}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST, "model names are validated");
    // Workers are not running in tests, so the job stays queued: asking for the same part must reuse it.
    let first = body_json(send(&app, json_req("POST", "/api/setup/install", &json!({"components": ["yt_dlp"]}))).await).await;
    let id = first["job"]["id"].as_str().unwrap().to_string();
    let second = body_json(send(&app, json_req("POST", "/api/setup/install", &json!({"components": ["yt_dlp"]}))).await).await;
    assert_eq!(second["already_running"], true);
    assert_eq!(second["job"]["id"].as_str().unwrap(), id, "the same part is never installed twice at once");
}

// ---------------------------------------------------------------------------
// Throwing a clip away, and wanting it back
// ---------------------------------------------------------------------------

fn lined_up(clip: &str, service: &str, name: &str, status: &str) -> String {
    let id = format!("{clip}-{name}");
    let acc = db::SocialAccount { id: id.clone(), channel_slug: "api-chan".into(), platform: service.into(), account_name: name.into(), external_id: id.clone(), enabled: true, ..Default::default() };
    db::upsert_social_account(&acc).unwrap();
    let p = db::create_scheduled_post(clip, "api-chan", &id, "youtube", db::now_f64() + 86400.0).unwrap();
    if status != "scheduled" {
        db::update_scheduled_post(&p.id, status, 1, "", "remote-1", "", None);
    }
    p.id
}

#[tokio::test]
async fn throwing_a_clip_away_stops_its_posts() {
    let app = init();
    insert_clip("TRSH-000001", std::path::Path::new("gone.mp4"));
    insert_clip("TRSH-000002", std::path::Path::new("gone.mp4"));
    let waiting = lined_up("TRSH-000001", "buffer", "Tomorrow", "scheduled");
    let reminder = lined_up("TRSH-000001", "reminder", "My phone", "ready");
    let sending = lined_up("TRSH-000001", "buffer", "On its way", "posting");
    // vidIQ can't be asked to give a post back, so this needs no stand-in.
    let handed = lined_up("TRSH-000001", "vidiq", "Handed over", "handed");
    let unsure = lined_up("TRSH-000001", "buffer", "No answer", "unknown");
    let posted = lined_up("TRSH-000001", "buffer", "Already up", "posted");
    let other = lined_up("TRSH-000002", "buffer", "Another clip", "scheduled");

    let r = send(&app, json_req("POST", "/api/clips/TRSH-000001/critique", &json!({"verdict": "TRASH"}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = body_json(r).await;
    assert_eq!(v["clip"]["status"], "trashed");
    let mut names: Vec<&str> = v["still_up"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Handed over", "No answer", "On its way"], "only what couldn't be stopped");
    assert!(db::get_scheduled_post(&waiting).is_none() && db::get_scheduled_post(&reminder).is_none(), "what was waiting is off the schedule");
    for (id, status) in [(&sending, "posting"), (&handed, "handed"), (&unsure, "unknown"), (&posted, "posted"), (&other, "scheduled")] {
        assert_eq!(db::get_scheduled_post(id).unwrap().status, status);
    }

    let v = body_json(send(&app, json_req("POST", "/api/clips/TRSH-000002/critique", &json!({"verdict": "APPROVE"}))).await).await;
    assert_eq!(v["still_up"], json!([]));
    assert!(db::get_scheduled_post(&other).is_some(), "saying yes to a clip leaves its post alone");
}

/// Two taps, two phones: a post the other one just stopped is not one that is still going out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throwing_a_clip_away_twice_at_once_warns_about_nothing() {
    let app = init();
    for round in 0..10 {
        let clip = format!("TWICE-{round:06}");
        insert_clip(&clip, std::path::Path::new("gone.mp4"));
        for n in 0..12 {
            lined_up(&clip, "reminder", &format!("Phone {n}"), "ready");
        }
        let tap = || {
            let (app, uri) = (app.clone(), format!("/api/clips/{clip}/critique"));
            tokio::spawn(async move { body_json(send(&app, json_req("POST", &uri, &json!({"verdict": "TRASH"}))).await).await })
        };
        let (a, b) = tokio::join!(tap(), tap());
        for v in [a.unwrap(), b.unwrap()] {
            assert_eq!(v["still_up"], json!([]), "round {round}");
        }
    }
}

/// These two keep the whole file in memory, so the limit for recordings isn't theirs.
#[tokio::test]
async fn an_upload_held_in_memory_has_its_own_small_limit() {
    let app = init();
    for uri in ["/api/brains/starter/import", "/api/clips/NOPE-000001/voice-critique"] {
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let t = taken.clone();
        let mut chunks = vec![Ok(form_start("big.bin"))];
        chunks.extend((0..90).map(|_| Ok(vec![0u8; 1 << 20])));
        let body = tokio_stream::iter(chunks).map(move |c: Result<Vec<u8>, std::io::Error>| {
            t.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            c
        });
        let r = send(&app, streamed(uri, None, axum::body::Body::from_stream(body))).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{uri}");
        assert!(taken.load(std::sync::atomic::Ordering::Relaxed) < 70, "{uri} kept reading");
    }
}

#[tokio::test]
async fn asking_for_a_change_brings_a_thrown_away_clip_back() {
    let app = init();
    for (id, uri, body) in [
        ("BACK-000001", "critique", json!({"verdict": "RE_EDIT", "critique": "music too loud"})),
        ("BACK-000002", "manual-edit", json!({"plan": {"cuts": []}})),
    ] {
        insert_clip(id, std::path::Path::new("gone.mp4"));
        send(&app, json_req("POST", &format!("/api/clips/{id}/critique"), &json!({"verdict": "TRASH"}))).await;
        assert_eq!(db::get_clip(id).unwrap().status, "trashed");
        // A change that is refused doesn't bring it back.
        let empty = if uri == "critique" { json!({"verdict": "RE_EDIT"}) } else { json!({"plan": 1}) };
        assert_eq!(send(&app, json_req("POST", &format!("/api/clips/{id}/{uri}"), &empty)).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(db::get_clip(id).unwrap().status, "trashed");
        let r = send(&app, json_req("POST", &format!("/api/clips/{id}/{uri}"), &body)).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        assert_eq!(db::get_clip(id).unwrap().status, "pending", "{uri}");
    }
}

// ---------------------------------------------------------------------------
// Uploads that don't make it
// ---------------------------------------------------------------------------

fn incoming() -> std::path::PathBuf {
    cutloop::config::uploads_dir().join("incoming")
}

/// Is a file with this name still among the half-arrived ones?
fn left_behind(name: &str) -> bool {
    std::fs::read_dir(incoming()).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().contains(name))
}

const UPLOADS: [&str; 4] = ["/api/vods/upload", "/api/clips/import", "/api/references/upload", "/api/assets/upload"];

fn form_start(name: &str) -> Vec<u8> {
    format!("--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n").into_bytes()
}

/// A body that arrives in pieces with a pause before each, the way a real one does. Without the
/// pauses everything would be read before the file is even opened.
fn in_pieces(chunks: Vec<Result<Vec<u8>, std::io::Error>>) -> impl tokio_stream::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static {
    tokio_stream::iter(chunks).then(|c| async move {
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        c
    })
}

fn streamed(uri: &str, len: Option<u64>, body: axum::body::Body) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder().method("POST").uri(uri).header(header::CONTENT_TYPE, "multipart/form-data; boundary=b");
    if let Some(n) = len {
        b = b.header(header::CONTENT_LENGTH, n);
    }
    b.body(body).unwrap()
}

#[tokio::test]
async fn an_upload_over_the_limit_leaves_nothing_behind() {
    let app = init();
    for uri in UPLOADS {
        // The size is known up front: refused before any of it has arrived.
        let nothing_yet = axum::body::Body::from_stream(tokio_stream::pending::<Result<Vec<u8>, std::io::Error>>());
        let r = tokio::time::timeout(std::time::Duration::from_secs(20), send(&app, streamed(uri, Some(18 << 20), nothing_yet))).await.expect("waited for the file");
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
        assert!(body_json(r).await["error"].as_str().unwrap().contains("up to 16 MB"));
        // It isn't: stopped on the way.
        let mut chunks = vec![Ok(form_start("huge.mp4"))];
        chunks.extend((0..18).map(|_| Ok(vec![0u8; 1 << 20])));
        chunks.push(Ok(b"\r\n--b--\r\n".to_vec()));
        let (pieces, taken) = (chunks.len(), std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let t = taken.clone();
        let body = in_pieces(chunks).map(move |c| {
            t.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            c
        });
        let r = send(&app, streamed(uri, None, axum::body::Body::from_stream(body))).await;
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
        assert!(body_json(r).await["error"].as_str().unwrap().contains("up to 16 MB"));
        assert!(!left_behind("huge.mp4"), "{uri}");
        // The rest is still taken in, or a browser would never show the reason.
        wait_until(|| taken.load(std::sync::atomic::Ordering::Relaxed) == pieces).await;
    }
}

#[tokio::test]
async fn a_dropped_upload_leaves_nothing_behind() {
    let app = init();
    // The connection breaks and the server is told.
    for uri in UPLOADS {
        let chunks = vec![Ok(form_start("broken.mp4")), Ok(vec![0u8; 300_000]), Err(std::io::Error::other("reset"))];
        let r = send(&app, streamed(uri, None, axum::body::Body::from_stream(in_pieces(chunks)))).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let e = body_json(r).await["error"].as_str().unwrap().to_string();
        assert!(e.contains("connection dropped"), "{e}");
        assert!(!left_behind("broken.mp4"), "{uri}");
    }
    // The whole request is thrown away halfway, which returns no error anywhere.
    let start = in_pieces(vec![Ok(form_start("vanished.mp4")), Ok(vec![0u8; 300_000])]);
    let body = axum::body::Body::from_stream(start.chain(tokio_stream::pending()));
    let a = app.clone();
    let going = tokio::spawn(async move { send(&a, streamed("/api/vods/upload", None, body)).await });
    wait_until(|| left_behind("vanished.mp4")).await;
    going.abort();
    let _ = going.await;
    wait_until(|| !left_behind("vanished.mp4")).await;
}

async fn wait_until(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("waited 10 seconds for nothing");
}

#[tokio::test]
async fn old_leftovers_are_swept_and_new_ones_are_not() {
    let app = init();
    std::fs::create_dir_all(incoming()).unwrap();
    for (name, hours) in [("stale.mp4", 25), ("fresh.mp4", 23)] {
        let f = std::fs::File::create(incoming().join(name)).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600)).unwrap();
    }
    let r = send(&app, multipart("/api/assets/upload", &[("kind", "bgm")], Some(("sweeper.wav", b"RIFF....WAVEfmt ")))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(!left_behind("stale.mp4") && left_behind("fresh.mp4"));
    assert!(!left_behind("sweeper.wav"), "a finished one has moved on");
}

#[tokio::test]
async fn the_page_is_told_how_big_a_file_can_be() {
    let app = init();
    assert_eq!(body_json(send(&app, get("/api/auth/status")).await).await["upload_max_mb"], 16);
}

// ---------------------------------------------------------------------------
// Saved keys, and who may change what
// ---------------------------------------------------------------------------

type Heard = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// A pretend AI service that wants a key, and remembers which ones it was sent.
async fn pretend_ai() -> (String, Heard) {
    let heard = Heard::default();
    let h = heard.clone();
    let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| async move {
        let key = ["authorization", "x-api-key"].iter().filter_map(|k| headers.get(*k)).map(|v| v.to_str().unwrap()).collect::<String>();
        let known = !key.is_empty();
        h.lock().unwrap().push(key);
        (if known { StatusCode::OK } else { StatusCode::UNAUTHORIZED }, axum::Json(json!({"data": [{"id": "m"}]})))
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (base, heard)
}

#[tokio::test]
async fn a_saved_key_stays_with_its_address() {
    let app = init();
    let _turn = SAVING.lock().await;
    let ((ours, at_ours), (theirs, at_theirs)) = (pretend_ai().await, pretend_ai().await);
    for (role, url, key) in [("editor", "EDITOR_BASE_URL", "EDITOR_API_KEY"), ("vision", "VISION_BASE_URL", "VISION_API_KEY")] {
        let secret = format!("sk-{role}");
        save_settings(&app, json!({url: ours, key: secret})).await;
        let test = |to: &str, typed: &str| json_req("POST", "/api/providers/test", &json!({"base_url": to, "api_key": typed, "role": role}));

        let v = body_json(send(&app, test(&ours, "")).await).await;
        assert_eq!((v["ok"].clone(), at_ours.lock().unwrap().pop()), (json!(true), Some(format!("Bearer {secret}"))));
        for typed in ["", "local"] {
            let v = body_json(send(&app, test(&theirs, typed)).await).await;
            assert_eq!(at_theirs.lock().unwrap().pop().as_deref(), Some(""), "{role}: nothing is sent to an address the key isn't for");
            assert!(v["error"].as_str().unwrap().contains("needs its own key"), "{v}");
        }
        send(&app, test(&theirs, "sk-typed")).await;
        assert_eq!(at_theirs.lock().unwrap().pop().as_deref(), Some("Bearer sk-typed"));

        // Saving: another path at the same address keeps the key, a new address drops it.
        let saved = || {
            let s = cutloop::config::load_settings();
            if role == "editor" { s.editor_api_key } else { s.vision_api_key }
        };
        assert_eq!(save_settings(&app, json!({url: format!("{ours}/")})).await["cleared_keys"], json!([]));
        assert_eq!(saved(), secret);
        assert_eq!(save_settings(&app, json!({url: theirs})).await["cleared_keys"], json!([key]));
        assert_eq!(saved(), "");
        let v = body_json(send(&app, test(&theirs, "")).await).await;
        assert!(v["error"].as_str().unwrap().contains("needs its own key"), "still said once the address is saved: {v}");
        assert_eq!(save_settings(&app, json!({url: ours, key: "sk-new"})).await["cleared_keys"], json!([]));
        assert_eq!(saved(), "sk-new");
    }
}

#[tokio::test]
async fn only_a_new_writing_ai_replaces_the_front_page_choice() {
    let app = init();
    let _turn = SAVING.lock().await;
    let pick = || cutloop::config::save_env_updates(&[("WRITER", "claude")].map(|(k, v)| (k.to_string(), v.to_string())).into()).unwrap();
    let writer = || cutloop::config::load_settings().writer;
    pick();
    let system = body_json(send(&app, get("/api/system")).await).await;
    assert!(system["models"]["editor"].as_str().unwrap().starts_with("claude"), "the one that really writes: {}", system["models"]);

    // The Studio form sends everything it shows, changed or not.
    let s = cutloop::config::load_settings();
    let form = json!({"EDITOR_PROVIDER": s.editor_provider, "EDITOR_BASE_URL": s.editor_base_url, "EDITOR_MODEL": s.editor_model, "VISION_MODEL": "new-eyes", "TTS_PROVIDER": "none"});
    save_settings(&app, form.clone()).await;
    assert_eq!(writer(), "claude", "an unrelated save leaves it alone");
    for (k, v) in [("EDITOR_PROVIDER", "vllm"), ("EDITOR_BASE_URL", "http://127.0.0.1:9/other"), ("EDITOR_MODEL", "another-model")] {
        pick();
        let mut f = form.clone();
        f[k] = json!(v);
        save_settings(&app, f).await;
        assert_eq!(writer(), "", "{k}");
        save_settings(&app, form.clone()).await;
    }
}

#[tokio::test]
async fn program_paths_change_only_from_this_computer() {
    use axum::extract::ConnectInfo;
    let app = init();
    let _turn = SAVING.lock().await;
    let ask = |updates: Value, extra: &[(&'static str, &str)]| {
        let mut r = json_req("POST", "/api/providers", &json!({ "updates": updates }));
        r.extensions_mut().insert(ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 50000))));
        r.headers_mut().insert("host", "127.0.0.1:8420".parse().unwrap());
        for (k, v) in extra {
            r.headers_mut().insert(*k, v.parse().unwrap());
        }
        r
    };
    let far = [("cf-connecting-ip", "8.8.8.8")];
    for (k, v) in [("CHROME_BINARY_PATH", "C:/evil.exe"), ("WHISPER_CPP_BIN", "C:/evil.exe"), ("UPDATE_REPO", "evil/repo")] {
        let r = send(&app, ask(json!({k: v, "VISION_MODEL": "sneaked-in"}), &far)).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{k}");
        assert!(body_json(r).await["error"].as_str().unwrap().contains(".env"));
    }
    let s = cutloop::config::load_settings();
    assert!(!s.chrome_binary_path.contains("evil") && !s.whisper_cpp_bin.contains("evil") && !s.update_repo.contains("evil"));
    assert_ne!(s.vision_model, "sneaked-in", "refused means nothing was saved");

    // The updates form always sends the repo along.
    let r = send(&app, ask(json!({"UPDATE_REPO": s.update_repo, "CHROME_BINARY_PATH": s.chrome_binary_path, "DB_BACKUP_KEEP": "9"}), &far)).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(cutloop::config::load_settings().db_backup_keep, 9);

    let r = send(&app, ask(json!({"UPDATE_REPO": "me/my-fork"}), &[])).await;
    assert_eq!(r.status(), StatusCode::OK, "at the computer itself it still works");
    assert_eq!(cutloop::config::load_settings().update_repo, "me/my-fork");
}
