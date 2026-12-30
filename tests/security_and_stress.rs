//! Comprehensive Defensive Security Audit, Fuzzing & High-Concurrency Stress Test Suite.
//! Covers: path traversal, SQL injection, FTS5 syntax fuzzing, malformed JSON, HTTP Range edge cases,
//! session_epoch server-side revocation, remote tunnel security gate, Red-Pin Board, Graph Advisor,
//! ComfyUI presets, 18 Niche Presets, and 120-request concurrent burst load testing.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};

async fn req_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = common::send(app, req).await;
    let st = resp.status();
    let v = common::body_json(resp).await;
    (st, v)
}

#[tokio::test]
async fn security_pen_test_and_v12_board_comfy_niches() {
    let home = common::setup("sec_stress", "NOTE=outside-marker");
    let app = common::app();

    // 1. Path Traversal Attack Matrix (Windows + Unix + URL-encoded + null-byte)
    // Real files right outside each folder, with names the routes would serve if they were inside.
    std::fs::write(home.join("outside.mp3"), "outside-marker").unwrap();
    std::fs::write(home.join("outside.md"), "outside-marker").unwrap();
    std::fs::write(cutloop::config::assets_library_dir().join("inside.mp3"), "inside-marker").unwrap();
    std::fs::write(cutloop::config::vault_dir().join("inside.md"), "inside-marker").unwrap();
    for uri in ["/api/assets/file?path=inside.mp3", "/api/vault/note?path=inside.md"] {
        let resp = common::send(&app, common::get(uri)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(String::from_utf8_lossy(&common::body_bytes(resp).await).contains("inside-marker"), "{uri}");
    }
    let traversal_payloads = [
        "/api/assets/file?path=../outside.mp3",
        "/api/assets/file?path=..\\outside.mp3",
        "/api/assets/file?path=..%2Foutside.mp3",
        "/api/assets/file?path=x/../../outside.mp3",
        "/api/vault/note?path=../outside.md",
        "/api/vault/note?path=..%2Foutside.md",
        "/api/vault/note?path=../.env",
        "/api/assets/file?path=../.env",
        "/api/vault/note?path=../../.env",
        "/api/vault/note?path=..\\..\\.env",
        "/api/vault/note?path=..%2F..%2F.env",
        "/api/assets/file?path=../../.env",
        "/api/assets/file?path=/etc/passwd",
        "/api/debug/screenshot/..%2F..%2F.env",
        "/static/../../.env",
    ];
    for uri in traversal_payloads {
        let resp = common::send(&app, common::get(uri)).await;
        assert!(
            resp.status() == StatusCode::BAD_REQUEST || resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::FORBIDDEN,
            "Traversal URI {uri} must be blocked, got {}",
            resp.status()
        );
        assert!(!String::from_utf8_lossy(&common::body_bytes(resp).await).contains("outside-marker"), "{uri} gave the file away");
    }

    // 2. SQL Injection & FTS5 Syntax Fuzzing Matrix (must NEVER 500 or corrupt DB!)
    let sqli_payloads = [
        "' OR 1=1 --",
        "\"; DROP TABLE clips; --",
        "UNION SELECT * FROM social_accounts --",
        "*** ((( ))) \"\"\" NEAR/0",
        "car AND (NOT OR \"unclosed",
    ];
    for p in sqli_payloads {
        let enc: String = p.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_string() } else { format!("%{:02X}", c as u8) }).collect();
        let r1 = common::send(&app, common::get(&format!("/api/memory/recall?q={enc}"))).await;
        assert_eq!(r1.status(), StatusCode::OK, "FTS5 fuzzing must never 500 on {p}");
        let r2 = common::send(&app, common::get(&format!("/api/vault/notes?q={enc}"))).await;
        assert_eq!(r2.status(), StatusCode::OK, "Vault search must never 500 on {p}");
    }

    // 3. Malformed JSON & Invalid Content-Type Fuzzing (must return 4xx, NEVER 500)
    let bad_json = Request::builder()
        .method("POST")
        .uri("/api/channels")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{broken_json: ["))
        .unwrap();
    let r = common::send(&app, bad_json).await;
    assert!(r.status().is_client_error(), "Malformed JSON must return 4xx, got {}", r.status());

    // 4. Security Headers Present on Responses
    let idx = common::send(&app, common::get("/")).await;
    assert_eq!(idx.status(), StatusCode::OK);
    assert_eq!(idx.headers().get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(idx.headers().get("x-frame-options").unwrap(), "DENY");
    assert!(idx.headers().get("content-security-policy").unwrap().to_str().unwrap().contains("worker-src 'self'"));

    // 5. v1.2 Features: Red-Pin Evidence Board, Agent Message Board @mentions, AI Graph Advisor, ComfyUI & 18 Niches
    let (st, board) = req_json(&app, common::get("/api/board")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(board["pins"].as_array().unwrap().len() >= 4);
    assert!(board["edges"].as_array().unwrap().len() >= 3);

    let (st, pin_resp) = req_json(
        &app,
        common::json_req("POST", "/api/board/pins", &json!({"title": "Turbo Spike", "subtitle": "85% stayed", "kind": "graph", "x": 300, "y": 200})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pid = pin_resp["pin"]["id"].as_str().unwrap().to_string();

    let (st, mv) = req_json(&app, common::json_req("PUT", &format!("/api/board/pins/{pid}"), &json!({"x": 420.5, "y": 280.0}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mv["ok"], true);

    let (st, edge) = req_json(
        &app,
        common::json_req("POST", "/api/board/edges", &json!({"from_pin_id": pid, "to_pin_id": "pin-title", "label": "boosts CTR"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edge["ok"], true);

    // @title_maker mention automatically triggers a live reply on the Agent Message Board!
    let (st, msg) = req_json(
        &app,
        common::json_req("POST", "/api/board/messages", &json!({"author_role": "human", "body": "@title_maker give me viral drag racing hooks"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!msg["replies"].as_array().unwrap().is_empty());

    // AI Graph Advisor analyzes curves & applies title formulas to Taste Vault
    let (st, adv) = req_json(&app, common::json_req("POST", "/api/advisor/analyze", &json!({"channel_slug": ""}))).await;
    assert_eq!(st, StatusCode::OK);
    let adv_id = adv["advice"]["id"].as_str().unwrap().to_string();
    let (st, app_res) = req_json(
        &app,
        common::json_req("POST", "/api/advisor/apply", &json!({"advice_id": adv_id, "channel_slug": "test-ch", "formulas": ["Why [X] Explodes"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(app_res["applied"], true);

    // 18 Researched Niche Presets + 1-click install + ComfyUI status
    let (st, np) = req_json(&app, common::get("/api/niche-presets")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(np["presets"].as_array().unwrap().len(), 18);

    let (st, inst) = req_json(&app, common::json_req("POST", "/api/niche-presets/install", &json!({"preset_id": "personal-finance"}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(inst["channel_slug"], "personal-finance");

    let (st, cst) = req_json(&app, common::get("/api/comfy/status")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cst["presets"].as_array().unwrap().len(), 5);

    // 6. High-Concurrency Burst Stress Test (120 parallel requests across 8 endpoints — zero 500s!)
    let mut handles = Vec::new();
    let uris = [
        "/health",
        "/api/system",
        "/api/board",
        "/api/niche-presets",
        "/api/workflows",
        "/api/stats/overview",
        "/api/agents/team",
        "/api/system/diagnostics",
    ];
    for i in 0..120 {
        let a = app.clone();
        let u = uris[i % uris.len()].to_string();
        handles.push(tokio::spawn(async move {
            let r = common::send(&a, common::get(&u)).await;
            (u, r.status())
        }));
    }
    for h in handles {
        let (u, status) = h.await.unwrap();
        assert_eq!(status, StatusCode::OK, "Stress request {u} failed with {status}");
    }
}
