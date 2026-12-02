//! Integration tests for CutLoop v1.8.0 Beginner Studio:
//! * Video Style Presets ("Studio Packs") catalog, custom GitHub repo import & validation, uninstall
//! * Rich Channel Profile creation & inline update (name, handle, niche, purpose, bio, tone, default_pack_id)
//! * Full VOD Auto-Clipper configuration, watchlist persistence & URL validation

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tower::ServiceExt;

static LOCK: Mutex<()> = Mutex::const_new(());

async fn req_json(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body_bytes = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(builder.body(body_bytes).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, val)
}

#[tokio::test]
async fn v18_studio_packs_channels_and_autopilot() {
    let _g = LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    cutloop::config::set_root_override(dir.path());
    cutloop::config::ensure_runtime_dirs();
    let app = cutloop::server::build_router();

    // 1. Curated Video Style Presets catalog loads cleanly with built-in + GitHub packs
    let (st, catalog) = req_json(&app, "GET", "/api/studio/packs", None).await;
    assert_eq!(st, StatusCode::OK);
    let packs = catalog["packs"].as_array().unwrap();
    assert!(packs.len() >= 8);
    assert!(packs.iter().any(|p| p["id"] == "builtin-vod-clipper" && p["installed"] == true));
    assert!(packs.iter().any(|p| p["id"] == "stickman-director" && p["license"] == "MIT"));
    assert!(packs.iter().any(|p| p["id"] == "what-if-science"));

    // 2. Reject invalid / non-GitHub custom repo URLs
    let (st, _) = req_json(
        &app,
        "POST",
        "/api/studio/packs/custom",
        Some(json!({"repo_url": "https://evil.example.com/foo/bar"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Add and remove a valid custom GitHub style preset
    let (st, added) = req_json(
        &app,
        "POST",
        "/api/studio/packs/custom",
        Some(json!({
            "repo_url": "https://github.com/example-org/cool-shorts-template",
            "name": "Cool Template",
            "tagline": "Custom 3D Shorts"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let custom_id = added["pack"]["id"].as_str().unwrap().to_string();
    assert_eq!(added["pack"]["name"], "Cool Template");

    let (st, del) = req_json(&app, "DELETE", &format!("/api/studio/packs/{custom_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["removed_custom"], true);

    // 4. Create & update rich channel profile (name, handle, niche, purpose, bio, tone, default_pack_id)
    let (st, created) = req_json(
        &app,
        "POST",
        "/api/channels",
        Some(json!({
            "display_name": "Zero Gravity Lab",
            "handle": "@zerogravlab",
            "niche": "What-If science scenarios",
            "purpose": "Makes 45-second animated physics and zero-gravity Shorts",
            "bio": "Daily mind-bending science stories.",
            "tone": "Smart & Curious",
            "default_pack_id": "what-if-science",
            "platforms": ["youtube_shorts", "tiktok"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let slug = created["slug"].as_str().unwrap().to_string();
    assert_eq!(slug, "zero-gravity-lab");

    let (st, updated) = req_json(
        &app,
        "PUT",
        &format!("/api/channels/{slug}"),
        Some(json!({
            "display_name": "Zero Gravity Lab",
            "handle": "@zerogravhq",
            "niche": "Space & gravity What-Ifs",
            "purpose": "Animated 3D physics Shorts",
            "bio": "Updated bio.",
            "tone": "Dramatic Storytelling",
            "default_pack_id": "stickman-director",
            "platforms": ["youtube_shorts", "tiktok", "instagram_reels"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["profile"]["handle"], "@zerogravhq");
    assert_eq!(updated["profile"]["default_pack_id"], "stickman-director");

    // 5. Save & reload Clips Auto-Clipper config & creator watchlist
    let (st, saved_ap) = req_json(
        &app,
        "POST",
        "/api/clips/autopilot/config",
        Some(json!({
            "channel_slug": slug,
            "enabled": true,
            "auto_download": true,
            "auto_clip": true,
            "auto_upload": true,
            "watch_urls": ["https://www.youtube.com/@examplecreator/streams"],
            "clip_count": 5,
            "min_sec": 25,
            "max_sec": 60,
            "layout_mode": "split_facecam",
            "check_every_hours": 12
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_ap["config"]["clip_count"], 5);
    assert_eq!(saved_ap["config"]["auto_upload"], true);

    let (st, fetched_ap) = req_json(&app, "GET", &format!("/api/clips/autopilot?channel={slug}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched_ap["config"]["enabled"], true);
    assert_eq!(fetched_ap["config"]["layout_mode"], "split_facecam");
    assert_eq!(fetched_ap["config"]["watch_urls"].as_array().unwrap().len(), 1);
}
