//! Integration tests covering Phase 8 & Next-10 v1.1.0:
//! * Server-side `session_epoch` revocation & single-use IG Reels media token
//! * Durable SQLite-checkpointed workflow runs & the Mobile Ready-to-Post Pack
//! * Persistent 6D rating history, Multi-Language Auto-Dubbing, Competitor Outlier Radar,
//!   Smart CTA Rotation (no consecutive repeats), Comment Reply Agent, Voice/Avatar & Stream Monitors.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};

async fn req_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = common::send(app, req).await;
    let st = resp.status();
    let v = common::body_json(resp).await;
    (st, v)
}

#[tokio::test]
async fn phase8_workflows_revocation_and_next10_end_to_end() {
    common::setup("api_phase8", "");
    let app = common::app();

    // 1. Server-side session_epoch increments on revoke-sessions
    let e0 = cutloop::db::get_session_epoch();
    let (st, rev) = req_json(&app, common::json_req("POST", "/api/auth/revoke-sessions", &json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev["ok"], true);
    assert!(cutloop::db::get_session_epoch() > e0);

    // 2. Single-use revocable media token for IG Reels Graph API
    let tmp_vid = cutloop::config::uploads_dir().join("ig_test_once.mp4");
    std::fs::write(&tmp_vid, b"FAKE-MP4-BYTES").unwrap();
    let tok = cutloop::db::mint_one_time_token(&tmp_vid.to_string_lossy(), 300.0);
    let r1 = common::send(&app, common::get(&format!("/public/once/{tok}"))).await;
    assert_eq!(r1.status(), StatusCode::OK);
    cutloop::db::revoke_one_time_token(&tok);
    let r2 = common::send(&app, common::get(&format!("/public/once/{tok}"))).await;
    assert_eq!(r2.status(), StatusCode::NOT_FOUND);

    // 3. Seed channel + clip -> Run full durable checkpointed workflow (a dry run with no accounts gives the mobile pack)
    let (st, _) = req_json(
        &app,
        common::json_req("POST", "/api/channels", &json!({"display_name": "Drift Lab", "niche": "Cars / Drift", "pipeline": "vod_clip", "layout_mode": "full_action"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let clip = cutloop::db::upsert_clip(&cutloop::db::ClipRecord {
        id: "DRIFT-01".into(),
        channel_slug: "drift-lab".into(),
        pipeline: "vod_clip".into(),
        title: "Why Drift Cars Run 70 Degrees of Steering Angle".into(),
        status: "approved".into(),
        version: 1,
        probes: json!({"duration_sec": 34.0, "audio": {"lufs": -14.0, "max_volume_db": -1.2, "silence_ratio": 0.05}, "video": {"sharpness": 170.0}}),
        plan: json!({"captions": {"margin_bottom_pct": 25.0}}),
        ..Default::default()
    })
    .unwrap();

    let (st, wf_list) = req_json(&app, common::get("/api/workflows")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!wf_list["definitions"].as_array().unwrap().is_empty());

    let (st, wf_run) = req_json(
        &app,
        common::json_req("POST", "/api/workflows/run", &json!({"workflow_id": "default-shorts-pipeline", "clip_id": clip.id, "dry_run": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wf_run["status"], "done");
    assert_eq!(wf_run["steps_completed"], cutloop::workflows::DEFAULT_STEPS.len());
    assert_eq!((&wf_run["queued"], &wf_run["skipped"]), (&json!(0), &json!([])));
    assert_eq!(wf_run["context"]["publish_outcomes"][0]["title"], clip.title);
    assert!(cutloop::db::get_package(&clip.id).is_none(), "a dry run writes no words");

    // 4. Persistent 6D rating history + Mobile Ready-to-Post Export Pack
    let (st, hist) = req_json(&app, common::get(&format!("/api/clips/{}/ratings", clip.id))).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!hist["ratings"].as_array().unwrap().is_empty());

    let (st, mpack) = req_json(&app, common::get(&format!("/api/publish/{}/mobile-pack?platform=tiktok", clip.id))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mpack["driver"], "mobile_pack");
    assert!(mpack["copy_text"].is_string());

    // 5. Next-10: Multi-language auto-dubbing (Spanish)
    let (st, dub) = req_json(&app, common::json_req("POST", &format!("/api/clips/{}/dub", clip.id), &json!({"lang": "es"}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dub["language"], "Spanish");

    // 6. Next-10: Competitor Outlier Radar (3x+ detection)
    let (st, comp) = req_json(
        &app,
        common::json_req(
            "POST",
            "/api/competitors",
            &json!({
                "channel_slug": "drift-lab",
                "handle": "@TurboOutlier",
                "platform": "youtube_shorts",
                "avg_views": 10000,
                "sample_videos": [
                    {"title": "Normal clip", "views": 12000, "url": "https://youtube.com/shorts/a"},
                    {"title": "Insane 8x Outlier", "views": 82000, "url": "https://youtube.com/shorts/b"}
                ]
            }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(comp["outliers"].as_array().unwrap().len(), 1);
    assert_eq!(comp["outliers"][0]["outlier_multiplier"], 8.2);

    // 7. Next-10: Smart CTA Rotator (never repeats twice in a row)
    let (st, _) = req_json(&app, common::json_req("POST", "/api/ctas", &json!({"channel_slug": "drift-lab", "kind": "cta", "text": "CTA Alpha"}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = req_json(&app, common::json_req("POST", "/api/ctas", &json!({"channel_slug": "drift-lab", "kind": "sponsor", "text": "CTA Beta"}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, c1) = req_json(&app, common::json_req("POST", "/api/ctas/next/drift-lab", &json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, c2) = req_json(&app, common::json_req("POST", "/api/ctas/next/drift-lab", &json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_ne!(c1["cta"]["id"], c2["cta"]["id"], "CTA rotator must never repeat twice in a row");

    // 8. Next-10: Comment Reply Agent + Voice/Avatar Studio + Live Stream Monitor
    let (st, comm) = req_json(
        &app,
        common::json_req("POST", "/api/comments/draft", &json!({"channel_slug": "drift-lab", "comments": ["How much boost does that run?"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!comm["result"]["replies"].as_array().unwrap().is_empty());

    let (st, v) = req_json(
        &app,
        common::json_req("POST", "/api/voices", &json!({"channel_slug": "drift-lab", "name": "Turbo Host", "voice_id": "am_adam", "tts_provider": "kokoro"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["voice"]["name"], "Turbo Host");

    let (st, sm) = req_json(
        &app,
        common::json_req("POST", "/api/streams", &json!({"channel_slug": "drift-lab", "platform": "twitch", "stream_url": "https://twitch.tv/example", "chat_threshold": 12})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sm["stream"]["status"], "monitoring");
}
