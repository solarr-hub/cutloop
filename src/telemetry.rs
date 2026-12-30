//! Live system telemetry & cluster dashboard: per-core CPU, system RAM (critical on 64–128 GB
//! CPU-only servers), multi-GPU VRAM / temperature / power, loaded Ollama / vLLM models, disk
//! usage for `uploads/` + `exports/` with safe one-click cleanup, and per-channel learning curves.

use crate::config::{data_dir, exports_dir, load_settings, root_dir, uploads_dir};
use crate::db::{self, FeedbackRecord};
use crate::router::probe_endpoint;
use crate::util::dir_size;
use chrono::{Datelike, TimeZone, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Disks, ProcessesToUpdate, System};

static SYS: LazyLock<Mutex<System>> = LazyLock::new(|| {
    let mut s = System::new_all();
    s.refresh_cpu_all();
    s.refresh_memory();
    Mutex::new(s)
});
type Timed<T> = Option<(Instant, T)>;
static GPU_CACHE: LazyLock<Mutex<Timed<Vec<Value>>>> = LazyLock::new(|| Mutex::new(None));
static SNAPSHOT_CACHE: LazyLock<Mutex<Timed<Value>>> = LazyLock::new(|| Mutex::new(None));
static STORAGE_CACHE: LazyLock<Mutex<Timed<Value>>> = LazyLock::new(|| Mutex::new(None));
static MODEL_CACHE: LazyLock<tokio::sync::Mutex<Timed<Value>>> = LazyLock::new(|| tokio::sync::Mutex::new(None));

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Parse `nvidia-smi --query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits`.
pub fn parse_nvidia_smi(csv: &str) -> Vec<Value> {
    csv.lines()
        .filter_map(|line| {
            let p: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
            if p.len() < 6 {
                return None;
            }
            let f = |i: usize| p.get(i).and_then(|s| s.parse::<f64>().ok());
            let used = f(3).unwrap_or(0.0);
            let total = f(4).unwrap_or(0.0);
            Some(json!({
                "index": f(0).unwrap_or(0.0) as i64,
                "name": p[1],
                "util_pct": f(2).unwrap_or(0.0),
                "mem_used_mb": used,
                "mem_total_mb": total,
                "mem_pct": if total > 0.0 { r1(used / total * 100.0) } else { 0.0 },
                "temp_c": f(5).unwrap_or(0.0),
                "power_w": f(6)
            }))
        })
        .collect()
}

pub fn gpus() -> Vec<Value> {
    if let Ok(g) = GPU_CACHE.lock()
        && let Some((t, v)) = g.as_ref()
            && t.elapsed() < Duration::from_secs(3) {
                return v.clone();
            }
    let v = crate::util::cmd("nvidia-smi")
        .args(["--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_nvidia_smi(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    if let Ok(mut g) = GPU_CACHE.lock() {
        *g = Some((Instant::now(), v.clone()));
    }
    v
}

pub fn disk_for(path: &Path) -> Value {
    let disks = Disks::new_with_refreshed_list();
    let best = disks
        .list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len());
    match best {
        Some(d) => {
            let total = d.total_space() as f64;
            let avail = d.available_space() as f64;
            json!({
                "mount": d.mount_point().to_string_lossy(),
                "total_gb": r1(total / GIB),
                "free_gb": r1(avail / GIB),
                "used_pct": if total > 0.0 { r1((total - avail) / total * 100.0) } else { 0.0 }
            })
        }
        None => Value::Null,
    }
}

pub fn storage() -> Value {
    if let Ok(g) = STORAGE_CACHE.lock()
        && let Some((t, v)) = g.as_ref()
            && t.elapsed() < Duration::from_secs(30) {
                return v.clone();
            }
    let gb = |b: u64| ((b as f64 / GIB) * 100.0).round() / 100.0;
    let (u, e, d) = (dir_size(&uploads_dir()), dir_size(&exports_dir()), dir_size(&data_dir()));
    let v = json!({
        "uploads_gb": gb(u),
        "exports_gb": gb(e),
        "data_gb": gb(d),
        "uploads_bytes": u,
        "exports_bytes": e,
        "disk": disk_for(&root_dir())
    });
    if let Ok(mut g) = STORAGE_CACHE.lock() {
        *g = Some((Instant::now(), v.clone()));
    }
    v
}

pub fn invalidate_storage_cache() {
    if let Ok(mut g) = STORAGE_CACHE.lock() {
        *g = None;
    }
}

/// Fast, blocking snapshot (call from `spawn_blocking`). Cached 1 s to eliminate
/// mutex contention when multiple dashboard tabs or API clients poll simultaneously.
pub fn snapshot() -> Value {
    if let Ok(g) = SNAPSHOT_CACHE.lock()
        && let Some((t, v)) = g.as_ref()
        && t.elapsed() < Duration::from_secs(1)
    {
        return v.clone();
    }
    let mut sys = SYS.lock().unwrap_or_else(|p| p.into_inner());
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let pid = sysinfo::get_current_pid().ok();
    if let Some(pid) = pid {
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    }
    let cores: Vec<f64> = sys.cpus().iter().map(|c| r1(c.cpu_usage() as f64)).collect();
    let total = sys.total_memory() as f64;
    let used = sys.used_memory() as f64;
    let la = System::load_average();
    let rss = pid.and_then(|p| sys.process(p)).map(|p| p.memory()).unwrap_or(0);
    let snap = json!({
        "cpu": {
            "global_pct": r1(sys.global_cpu_usage() as f64),
            "cores": cores,
            "logical_cores": sys.cpus().len(),
            "physical_cores": sys.physical_core_count(),
            "brand": sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default()
        },
        "memory": {
            "total_gb": r1(total / GIB),
            "used_gb": r1(used / GIB),
            "used_pct": if total > 0.0 { r1(used / total * 100.0) } else { 0.0 },
            "swap_total_gb": r1(sys.total_swap() as f64 / GIB),
            "swap_used_gb": r1(sys.used_swap() as f64 / GIB),
            "process_rss_mb": r1(rss as f64 / 1024.0 / 1024.0)
        },
        "load_avg": [r1(la.one), r1(la.five), r1(la.fifteen)],
        "uptime_sec": System::uptime(),
        "gpus": gpus(),
        "workers": {
            "capacity": crate::jobs::worker_capacity(),
            "busy": crate::jobs::busy_workers(),
            "active_jobs": db::count_active_jobs(),
            "backend": load_settings().queue_backend
        },
        "sse_clients": crate::events::subscriber_count()
    });
    if let Ok(mut g) = SNAPSHOT_CACHE.lock() {
        *g = Some((Instant::now(), snap.clone()));
    }
    snap
}

fn ollama_root(base_url: &str) -> Option<String> {
    let b = base_url.trim_end_matches('/');
    b.strip_suffix("/v1").map(String::from)
}

pub async fn invalidate_model_cache() {
    let mut g = MODEL_CACHE.lock().await;
    *g = None;
}

/// Endpoint health + loaded models (Ollama `/api/ps`, OpenAI `/models`).
/// Single-flight cached for 15 s (holding the async mutex across refresh eliminates thundering herds),
/// deduplicates identical `(url, key)` pairs, and skips `/api/ps` when the base endpoint is unreachable.
pub async fn model_health() -> Value {
    let mut g = MODEL_CACHE.lock().await;
    if let Some((t, v)) = g.as_ref()
        && t.elapsed() < Duration::from_secs(15)
    {
        return v.clone();
    }
    let s = load_settings();
    let mut endpoints = Vec::new();
    let mut seen_ps = HashSet::new();
    let mut probed_urls: HashMap<(String, String), Value> = HashMap::new();
    for (role, provider, url, key, model) in [
        ("editor", s.editor_provider.clone(), s.editor_base_url.clone(), s.editor_api_key.clone(), s.editor_model.clone()),
        ("vision", s.vision_provider.clone(), s.vision_base_url.clone(), s.vision_api_key.clone(), s.vision_model.clone()),
        ("stt", "openai-compatible".to_string(), s.stt_base_url.clone(), s.stt_api_key.clone(), s.stt_model.clone()),
    ] {
        if url.is_empty() || (role == "stt" && matches!(s.stt_provider.as_str(), "none" | "whisper_cpp")) {
            continue;
        }
        let cache_key = (url.clone(), key.clone());
        let probe = if let Some(cached) = probed_urls.get(&cache_key) {
            cached.clone()
        } else {
            let p = probe_endpoint(&url, &key).await;
            probed_urls.insert(cache_key, p.clone());
            p
        };
        let is_ok = probe["ok"].as_bool().unwrap_or(false);
        let mut loaded = Vec::new();
        if is_ok
            && let Some(root) = ollama_root(&url).filter(|_| provider == "ollama" && seen_ps.insert(url.clone()))
            && let Ok(c) = reqwest::Client::builder().connect_timeout(Duration::from_millis(800)).timeout(Duration::from_secs(2)).build()
            && let Ok(r) = c.get(format!("{root}/api/ps")).send().await
        {
            let v: Value = r.json().await.unwrap_or(json!({}));
            for m in v["models"].as_array().cloned().unwrap_or_default() {
                loaded.push(json!({
                    "name": m["name"],
                    "size_gb": r1(m["size"].as_f64().unwrap_or(0.0) / GIB),
                    "vram_gb": r1(m["size_vram"].as_f64().unwrap_or(0.0) / GIB),
                    "expires_at": m["expires_at"]
                }));
            }
        }
        endpoints.push(json!({
            "role": role,
            "provider": provider,
            "model": model,
            "ok": probe["ok"],
            "latency_ms": probe["latency_ms"],
            "error": probe["error"],
            "available_models": probe["models"].as_array().map(|a| a.len()).unwrap_or(0),
            "model_listed": probe["models"]
                .as_array()
                .map(|a| {
                    let norm_agy = crate::router::normalize_agy_model(&model);
                    a.iter().any(|m| {
                        let s = m.as_str().unwrap_or("");
                        s == model.as_str()
                            || s == norm_agy.as_str()
                            || s.strip_prefix("models/") == Some(model.as_str())
                    })
                })
                .unwrap_or(false),
            "loaded": loaded
        }));
    }
    let v = json!({"endpoints": endpoints, "checked_at": Utc::now().to_rfc3339()});
    *g = Some((Instant::now(), v.clone()));
    v
}

fn week_key(ts: f64) -> String {
    let dt = Utc.timestamp_opt(ts as i64, 0).single().unwrap_or_else(Utc::now);
    let w = dt.iso_week();
    format!("{}-W{:02}", w.year(), w.week())
}

/// First-pass approval rate per channel per ISO week (did the clip's FIRST human verdict approve it?).
pub fn compute_learning_curves(feedback: &[FeedbackRecord]) -> Value {
    let mut first: HashMap<&str, &FeedbackRecord> = HashMap::new();
    for f in feedback {
        if matches!(f.verdict.as_str(), "APPROVE" | "RE_EDIT" | "TRASH" | "MANUAL_EDIT") {
            first.entry(f.clip_id.as_str()).or_insert(f);
        }
    }
    let mut per: BTreeMap<String, BTreeMap<String, (u64, u64)>> = BTreeMap::new();
    for f in first.values() {
        let e = per.entry(f.channel_slug.clone()).or_default().entry(week_key(f.created_at)).or_insert((0, 0));
        e.0 += 1;
        if f.verdict == "APPROVE" {
            e.1 += 1;
        }
    }
    let mut out = serde_json::Map::new();
    for (ch, weeks) in per {
        let (mut cum_n, mut cum_ok) = (0u64, 0u64);
        let series: Vec<Value> = weeks
            .into_iter()
            .map(|(wk, (n, ok))| {
                cum_n += n;
                cum_ok += ok;
                json!({
                    "week": wk,
                    "reviewed": n,
                    "first_pass": ok,
                    "rate_pct": r1(ok as f64 / n.max(1) as f64 * 100.0),
                    "cumulative_pct": r1(cum_ok as f64 / cum_n.max(1) as f64 * 100.0)
                })
            })
            .collect();
        out.insert(ch, json!(series));
    }
    Value::Object(out)
}

pub fn learning_curves() -> Value {
    compute_learning_curves(&db::all_feedback())
}

// ---------------------------------------------------------------------------
// Disk cleanup
// ---------------------------------------------------------------------------

fn file_bytes(p: &Path) -> u64 {
    if p.is_dir() { dir_size(p) } else { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) }
}

fn inside(p: &Path, base: &Path) -> bool {
    let canon = |x: &Path| std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
    canon(p).starts_with(canon(base))
}

/// Everything that can be safely reclaimed. Never touches pending clips' versions (needed for
/// side-by-side comparison) or any source referenced by another clip / VOD.
pub fn cleanup_candidates() -> Vec<Value> {
    let mut items: Vec<(PathBuf, String)> = Vec::new();
    // A clip that's being changed isn't finished with, whatever it was before.
    let changing: HashSet<String> = db::unfinished_jobs().into_iter().map(|j| j.clip_id).collect();
    let clips = db::list_clips(None);
    let gone = |c: &db::ClipRecord| c.status == "trashed" && !changing.contains(&c.id);
    let current: HashMap<String, (i64, String)> = clips.iter().map(|c| (c.id.clone(), (c.version, c.status.clone()))).collect();
    for v in db::all_versions() {
        let Some((cur_ver, status)) = current.get(&v.clip_id) else { continue };
        let finished = (status == "approved" || status == "trashed") && !changing.contains(&v.clip_id);
        if !finished || (v.version == *cur_ver && status == "approved") || v.export_path.is_empty() {
            continue;
        }
        let e = PathBuf::from(&v.export_path);
        let reason = if status == "trashed" { "trashed clip export" } else { "superseded version of an approved clip" };
        for p in [e.clone(), crate::learning::eyes_dir(&e), e.with_extension("ass")] {
            if p.exists() {
                items.push((p, reason.to_string()));
            }
        }
    }
    // Trashed-clip sources nobody else references.
    let vod_sources: HashSet<String> = db::stream_files().into_iter().map(|v| v.path).collect();
    for c in clips.iter().filter(|c| gone(c) && !c.source_path.is_empty()) {
        let shared = vod_sources.contains(&c.source_path) || clips.iter().any(|o| o.source_path == c.source_path && !gone(o));
        let p = PathBuf::from(&c.source_path);
        if !shared && p.exists() && inside(&p, &uploads_dir()) {
            items.push((p, "unused source of trashed clip".into()));
        }
    }
    // Regenerable publish bundles older than 7 days.
    if let Ok(rd) = std::fs::read_dir(exports_dir()) {
        for ch in rd.flatten() {
            let b = ch.path().join("bundles");
            let Ok(brd) = std::fs::read_dir(&b) else { continue };
            for e in brd.flatten() {
                let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|d| d > Duration::from_secs(7 * 86_400)).unwrap_or(false);
                if old {
                    items.push((e.path(), "publish bundle older than 7 days (regenerable)".into()));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|(p, _)| seen.insert(p.clone()) && (inside(p, &exports_dir()) || inside(p, &uploads_dir())))
        .map(|(p, reason)| json!({"path": p.to_string_lossy(), "bytes": file_bytes(&p), "reason": reason}))
        .collect()
}

pub fn run_cleanup(dry_run: bool) -> Value {
    let items = cleanup_candidates();
    let total: u64 = items.iter().filter_map(|i| i["bytes"].as_u64()).sum();
    let mut freed = 0u64;
    let mut errors = Vec::new();
    if !dry_run {
        for it in &items {
            let p = PathBuf::from(it["path"].as_str().unwrap_or(""));
            let res = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            match res {
                Ok(()) => freed += it["bytes"].as_u64().unwrap_or(0),
                Err(e) => errors.push(format!("{}: {e}", p.display())),
            }
        }
        invalidate_storage_cache();
    }
    json!({"dry_run": dry_run, "items": items, "reclaimable_bytes": total, "freed_bytes": freed, "errors": errors})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_gpu_csv() {
        let g = parse_nvidia_smi("0, NVIDIA GeForce RTX 4070, 37, 4096, 12282, 54, 120.5\n1, NVIDIA H200, 99, 140000, 143771, 71, [N/A]\nbad line\n");
        assert_eq!(g.len(), 2);
        assert_eq!(g[0]["name"], "NVIDIA GeForce RTX 4070");
        assert_eq!(g[0]["mem_pct"], 33.3);
        assert_eq!(g[0]["power_w"], 120.5);
        assert_eq!(g[1]["index"], 1);
        assert!(g[1]["power_w"].is_null());
    }

    fn fb(clip: &str, ch: &str, verdict: &str, ts: f64) -> FeedbackRecord {
        FeedbackRecord { id: format!("{clip}{verdict}{ts}"), clip_id: clip.into(), channel_slug: ch.into(), verdict: verdict.into(), critique: String::new(), actor: "human".into(), distilled_by: String::new(), created_at: ts }
    }

    #[test]
    fn learning_curve_counts_first_verdict_only() {
        let wk1 = 1_764_547_200.0; // Mon 2025-12-01 UTC
        let wk2 = wk1 + 7.0 * 86_400.0;
        let feedback = vec![
            fb("a", "cars", "RE_EDIT", wk1),
            fb("a", "cars", "APPROVE", wk1 + 10.0), // approved after a re-edit → not first-pass
            fb("b", "cars", "APPROVE", wk1 + 20.0),
            fb("c", "cars", "APPROVE", wk2),
            fb("d", "cars", "APPROVE", wk2 + 5.0),
            fb("e", "gaming", "TRASH", wk2),
        ];
        let curves = compute_learning_curves(&feedback);
        let cars = curves["cars"].as_array().unwrap();
        assert_eq!(cars.len(), 2);
        assert_eq!(cars[0]["reviewed"], 2);
        assert_eq!(cars[0]["rate_pct"], 50.0);
        assert_eq!(cars[1]["rate_pct"], 100.0);
        assert_eq!(cars[1]["cumulative_pct"], 75.0);
        assert_eq!(curves["gaming"][0]["rate_pct"], 0.0);
    }

    #[test]
    fn ollama_root_strip() {
        assert_eq!(ollama_root("http://127.0.0.1:11434/v1").as_deref(), Some("http://127.0.0.1:11434"));
        assert_eq!(ollama_root("http://x:8000/api"), None);
    }
}
