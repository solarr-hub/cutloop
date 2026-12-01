//! Integration tests for Phase 10E:
//! * Auto-Adaptive Dual-Mode Swarm Scheduler (Auto / Channel-Parallel / Clip-Swarm)
//! * 3-Stage Map-Reduce Pipeline (Director Blueprint -> Parallel 10-Agent Slice Swarm -> Global Stitcher)
//! * Fault-tolerant peer reassignment on slice failure
//! * Live 10-cursor timeline snapshots + Shared-Weights KV slot concurrency API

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
async fn phase10e_dual_mode_swarm_mapreduce_and_shared_kv_slots() {
    let _g = LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    cutloop::config::set_root_override(dir.path());
    cutloop::config::ensure_runtime_dirs();
    let app = cutloop::server::build_router();

    // 1. Hardware onboarding endpoint must include safe KV-slot recommendation
    let (st, hw) = req_json(&app, "GET", "/api/onboarding/hardware", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(hw["kv_slots"]["safe_parallel_slots"].as_u64().unwrap_or(0) >= 2);
    assert!(!hw["kv_slots"]["launch_command"].as_str().unwrap_or("").is_empty());

    // 2. Shared-Weights KV slots endpoint
    let (st, kv) = req_json(&app, "GET", "/api/providers/kv-slots", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(kv["shared_weights_enabled"], true);
    assert_eq!(kv["profiles"].as_array().unwrap().len(), 3);

    // 3. Configure Swarm Scheduler (Auto mode, 8 max agents per clip, 8 KV slots)
    let (st, cfg) = req_json(
        &app,
        "POST",
        "/api/swarm/config",
        Some(json!({
            "execution_mode": "auto",
            "max_agents_per_clip": 8,
            "auto_parallel_threshold": 5,
            "max_kv_slots": 8,
            "vllm_channel_lora_map": "{\"car-engineering\":\"car-eng-lora-v2\"}"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cfg["config"]["execution_mode"], "auto");
    assert_eq!(cfg["config"]["max_agents_per_clip"], 8);
    assert_eq!(cfg["config"]["max_kv_slots"], 8);

    // 4. Execute a 6-agent Clip-Swarm Map-Reduce with simulated failure on slice 2 -> must peer-reassign cleanly!
    let (st, run) = req_json(
        &app,
        "POST",
        "/api/swarm/dispatch",
        Some(json!({
            "mode": "clip_swarm",
            "agents_per_clip": 6,
            "simulate_slice_failure": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(run["ok"], true);
    assert_eq!(run["decision"]["effective_mode"], "clip_swarm");
    assert_eq!(run["stitched"]["chronological_valid"], true);
    assert_eq!(run["stitched"]["slice_count"], 6);
    assert_eq!(run["stitched"]["seam_count"], 5);
    assert_eq!(run["stitched"]["reassigned_slices"], 1, "Failed slice 2 must be cleanly reassigned to peer without losing other slices");
    assert!(run["stitched"]["audio_seam_filtergraph"].as_str().unwrap().contains("acrossfade=d=0.03:c1=tri:c2=tri"));
    assert!(run["stitched"]["bgm_ducking_filter"].as_str().unwrap().contains("sidechaincompress"));
    assert!((run["stitched"]["viral_loop_end_sec"].as_f64().unwrap() - 0.35).abs() < 1e-6);

    // 5. Verify live 10-cursor timeline snapshot & persisted swarm runs/slices
    let clip_id = run["blueprint"]["clip_id"].as_str().unwrap().to_string();
    let (st, curs) = req_json(&app, "GET", &format!("/api/swarm/cursors?clip_id={clip_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(curs["cursors"].as_array().unwrap().len() >= 6);
    assert_eq!(curs["active_leases"].as_array().unwrap().len(), 0, "All leases released after completion");

    let (st, runs) = req_json(&app, "GET", "/api/swarm/runs", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!runs["runs"].as_array().unwrap().is_empty());
    assert_eq!(runs["latest_slices"].as_array().unwrap().len(), 6);

    // 6. Verify Auto-Adaptive switches to Channel-Parallel when queue_depth >= 5 (without urgent flag)
    let (st, par) = req_json(
        &app,
        "POST",
        "/api/swarm/dispatch",
        Some(json!({
            "mode": "auto",
            "queue_depth": 6,
            "urgent": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(par["decision"]["effective_mode"], "channel_parallel");

    // 7. Verify Buffer account creation + dry-run durable workflow dispatch through Buffer driver
    let (st, acc) = req_json(
        &app,
        "POST",
        "/api/social/accounts",
        Some(json!({
            "channel_slug": "swarm-lab",
            "platform": "buffer",
            "account_name": "Buffer Test YT",
            "external_id": "buf_ch_999",
            "credentials": {"access_token": "tok_test_buffer", "service": "youtube"}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(acc["ok"], true);

    let (st, wf) = req_json(
        &app,
        "POST",
        "/api/workflows/run",
        Some(json!({
            "workflow_id": "default-shorts-pipeline",
            "clip_id": clip_id,
            "dry_run": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let outcomes = wf["context"]["publish_outcomes"].as_array().unwrap();
    assert!(
        outcomes.iter().any(|o| o["result"]["driver"] == "buffer" && o["result"]["dry_run"] == true),
        "Buffer account should route through Buffer GraphQL driver in dry-run: {outcomes:?}"
    );
}
