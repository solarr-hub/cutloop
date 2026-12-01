//! Integration tests covering CutLoop v1.0 subsystems:
//! Multi-Agent Teams, Hermes/OpenClaw Personas & Skills, FTS5 Recall, Schedules,
//! Unlimited Encrypted Social Accounts, Auto-Post Queue, Max Video Stat Tracking,
//! 6D AI Rating, Pre-Flight, Hardware-Aware Onboarding, Niche Packs, Diagnostics, Remote QR & PWA SW.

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
async fn v1_agents_social_rating_onboarding_and_remote_flow() {
    common::setup("api_v1", "");
    let app = common::app();

    // 1. Service Worker served at root /sw.js
    let resp = common::send(&app, common::get("/sw.js")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let sw = String::from_utf8(common::body_bytes(resp).await).unwrap();
    assert!(sw.contains("cutloop-shell-v1"));

    // 2. Onboarding hardware scan & 8-tier recommender (incl. Tesla P40, 128 GB server, OpenRouter)
    let (st, hw) = req_json(&app, common::get("/api/onboarding/hardware")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(hw["tiers"].as_array().unwrap().len() >= 8);
    assert!(hw["recommended_tier"].is_string());

    // 3. Agent Team Presets + Specialized Content Agents (Niche / Title / Description / Script)
    let (st, team) = req_json(&app, common::get("/api/agents/team")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(team["roles"].as_array().unwrap().len() >= 8);

    let (st, saved_team) = req_json(
        &app,
        common::json_req(
            "POST",
            "/api/agents/team",
            &json!({"preset": "media_factory", "agent_count": 16, "target_channels": 20, "max_concurrent_workers": 4, "role_models": {"title_maker": "qwen3:8b"}}),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_team["team"]["agent_count"], 16);

    let (st, niches) = req_json(
        &app,
        common::json_req("POST", "/api/agents/niche-finder", &json!({"interests": "drag racing cars", "platform": "youtube_shorts", "target_channels": 3})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!niches["result"]["niches"].as_array().unwrap().is_empty());

    let (st, titles) = req_json(
        &app,
        common::json_req("POST", "/api/agents/title-maker", &json!({"topic": "1000HP sleeper launch", "count": 5})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(titles["result"]["titles"].as_array().unwrap().len(), 5);

    let (st, desc) = req_json(
        &app,
        common::json_req("POST", "/api/agents/description-maker", &json!({"title": "1000HP Sleeper Launch", "transcript": "watch this turbo spool"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(desc["result"]["youtube_shorts"]["description"].is_string());

    let (st, script) = req_json(
        &app,
        common::json_req("POST", "/api/agents/scriptwriter", &json!({"topic": "how anti-lag works", "duration_sec": 45})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!script["result"]["beats"].as_array().unwrap().is_empty());

    // 4. Hermes procedural SKILL.md + FTS5 cross-session recall + Heartbeat schedule
    let (st, sk) = req_json(
        &app,
        common::json_req("POST", "/api/skills", &json!({"slug": "turbo-hook", "name": "Turbo Hook", "triggers": ["turbo", "car"], "enabled": true, "body": "Start on boost audio."})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sk["skill"]["slug"], "turbo-hook");

    let (st, recall) = req_json(&app, common::get("/api/memory/recall?q=turbo")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!recall["hits"].as_array().unwrap().is_empty());

    let (st, sched) = req_json(
        &app,
        common::json_req("POST", "/api/schedules", &json!({"kind": "niche_scout", "interval_min": 720, "enabled": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sid = sched["schedule"]["id"].as_str().unwrap().to_string();
    let del_req = Request::builder().method("DELETE").uri(format!("/api/schedules/{sid}")).body(Body::empty()).unwrap();
    let (st, _) = req_json(&app, del_req).await;
    assert_eq!(st, StatusCode::OK);

    // 5. Unlimited multi-account social posting (YouTube Shorts + TikTok + Instagram Reels)
    let (st, _) = req_json(
        &app,
        common::json_req("POST", "/api/channels", &json!({"display_name": "Car Lab", "niche": "Car Engineering", "pipeline": "vod_clip", "layout_mode": "full_action"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    for (plat, name) in [("youtube_shorts", "@CarLabYT"), ("tiktok", "@CarLabTT"), ("instagram_reels", "@CarLabIG")] {
        let (st, acc) = req_json(
            &app,
            common::json_req(
                "POST",
                "/api/social/accounts",
                &json!({"channel_slug": "car-lab", "platform": plat, "account_name": name, "credentials": {"access_token": "tok-demo"}, "rate_limit_per_day": 8}),
            ),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(acc["account"].get("credentials_enc").is_none());
    }
    let (st, list) = req_json(&app, common::get("/api/social/accounts?channel=car-lab")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["accounts"].as_array().unwrap().len(), 3);

    // 6. Seed clip -> Auto-schedule -> Log Max Stats -> 6D AI Rating -> Pre-Flight
    let clip = cutloop::db::upsert_clip(&cutloop::db::ClipRecord {
        id: "CAR-001".into(),
        channel_slug: "car-lab".into(),
        pipeline: "vod_clip".into(),
        title: "Why 1000HP Turbos Scream at Launch".into(),
        status: "approved".into(),
        version: 1,
        probes: json!({"duration_sec": 38.0, "audio": {"lufs": -14.2, "max_volume_db": -1.5, "silence_ratio": 0.06}, "video": {"sharpness": 165.0}}),
        plan: json!({"captions": {"margin_bottom_pct": 26.0}}),
        ..Default::default()
    })
    .unwrap();

    let (st, auto_s) = req_json(
        &app,
        common::json_req("POST", &format!("/api/publish/auto-schedule/{}", clip.id), &json!({"posts_per_day": 2})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(auto_s["scheduled"].as_array().unwrap().len(), 3);

    let (st, met) = req_json(
        &app,
        common::json_req(
            "POST",
            &format!("/api/clips/{}/metrics", clip.id),
            &json!({"platform": "youtube_shorts", "views": 25000, "stayed_pct": 78.5, "avg_view_sec": 34.0, "likes": 1900, "shares": 410}),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(met["tier"], "WINNER");

    let (st, stats) = req_json(&app, common::get("/api/stats/overview")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stats["total_views"], 25000);

    let (st, rating) = req_json(&app, common::json_req("POST", &format!("/api/clips/{}/rate", clip.id), &json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    assert!(rating["overall_score"].as_f64().unwrap() > 60.0);
    assert!(rating["dimensions"]["hooks_3s"]["score"].is_number());
    assert!(rating["dimensions"]["playlist_fit"]["score"].is_number());

    let (st, pf) = req_json(&app, common::get(&format!("/api/clips/{}/preflight?platform=youtube_shorts", clip.id))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pf["ok"], true);

    // 7. Niche Packs, Sanitized Diagnostics & Remote Phone Security Gate
    let (st, packs) = req_json(&app, common::get("/api/packs")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(packs["packs"].as_array().unwrap().len(), 3);

    let (st, diag) = req_json(&app, common::get("/api/system/diagnostics")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(diag["secrets_included"], false);

    // Public Cloudflare tunnel must refuse when no password is set!
    let (st, err_body) = req_json(&app, common::json_req("POST", "/api/remote/start", &json!({"mode": "cloudflare_quick"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err_body["error"].as_str().unwrap().contains("Password"));
}
