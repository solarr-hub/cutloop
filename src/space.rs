//! What's filling the disk, and what can go.

use crate::{db, telemetry};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

fn look() -> Value {
    let clips = db::list_clips(None);
    let mut streams: Vec<Value> = db::list_vods(None)
        .into_iter()
        .filter_map(|v| {
            let bytes = std::fs::metadata(&v.source_path).ok()?.len();
            let used = clips.iter().filter(|c| c.status != "trashed" && c.source_path == v.source_path).count();
            Some(json!({"id": v.id, "title": v.title, "bytes": bytes, "clips": used, "channel": v.channel_slug}))
        })
        .collect();
    streams.sort_by_key(|s| std::cmp::Reverse(s["bytes"].as_u64().unwrap_or(0)));
    let left: u64 = telemetry::cleanup_candidates().iter().filter_map(|i| i["bytes"].as_u64()).sum();
    json!({"free_gb": telemetry::disk_for(&crate::config::data_dir())["free_gb"], "streams": streams, "leftovers": left})
}

async fn run(f: fn() -> Value) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// Clear videos nobody can see any more: thrown-away clips, and old versions of finished ones.
fn tidy() -> Value {
    let done = telemetry::run_cleanup(false);
    let mut v = look();
    v["freed"] = done["freed_bytes"].clone();
    v
}

pub fn routes() -> Router {
    Router::new().route("/api/wall/space", get(|| run(look)).post(|| run(tidy)))
}
