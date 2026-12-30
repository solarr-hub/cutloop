//! Multi-worker async job queue.
//!
//! * `QUEUE_BACKEND=sqlite` (default): jobs persist in SQLite and are dispatched in-process.
//! * `QUEUE_BACKEND=redis`: jobs are `LPUSH`ed to `cutloop:jobs`; every node (`cutloop` HQ and
//!   headless `cutloop worker` nodes) `BRPOP`s from the same list. Progress events are
//!   `PUBLISH`ed on `cutloop:events` and mirrored into the HQ's SQLite + SSE feed.
//!
//! On one computer jobs wait in four lines (see [`Lane`]), so a clip or an install never waits for a
//! whole stream to be scanned. With redis every node takes `MAX_CONCURRENT_WORKERS` jobs of any kind.

use crate::config::{load_settings, node_id};
use crate::db::{self, JobRecord};
use crate::events::{self, StudioEvent};
use crate::resp::RedisConn;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::AbortHandle;

pub const REDIS_QUEUE_KEY: &str = "cutloop:jobs";
pub const REDIS_EVENTS_CHANNEL: &str = "cutloop:events";

pub const KNOWN_KINDS: &[&str] = &[
    "install_deps",
    "import_render",
    "critique",
    "manual_edit",
    "reference_clone",
    "vod_harvest",
    "like_clip",
    "publish_package",
    "pack_install",
    "pack_generate",
    "vod_autopilot",
];

/// The line a job waits in. A clip is never changed by two jobs at once, because
/// [`db::queue_job`] lets only one in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lane {
    /// Streams, and anything else that takes a while: `MAX_CONCURRENT_WORKERS` at a time.
    Scans,
    /// Making and changing clips, one at a time.
    Clips,
    /// Installing, one at a time.
    Installs,
    /// Getting a clip ready to post, one at a time.
    Posts,
}

const LANES: [Lane; 4] = [Lane::Scans, Lane::Clips, Lane::Installs, Lane::Posts];

fn lane(kind: &str) -> Lane {
    match kind {
        k if db::CLIP_KINDS.contains(&k) => Lane::Clips,
        "install_deps" => Lane::Installs,
        "publish_package" => Lane::Posts,
        _ => Lane::Scans,
    }
}

/// One sender per lane, in the order of [`LANES`].
static LOCAL_TX: OnceLock<Vec<mpsc::UnboundedSender<String>>> = OnceLock::new();
static CAPACITY: OnceLock<usize> = OnceLock::new();
/// What's being worked on right now, and how to stop it.
static RUNNING: LazyLock<Mutex<HashMap<String, AbortHandle>>> = LazyLock::new(Default::default);
static SHUTDOWN: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);
static REDIS_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Outgoing event forwarder for redis mode (events published by this node's jobs).
static REDIS_EVENT_TX: OnceLock<mpsc::UnboundedSender<StudioEvent>> = OnceLock::new();

pub fn shutdown_signal() -> watch::Receiver<bool> {
    SHUTDOWN.subscribe()
}

pub fn request_shutdown() {
    let _ = SHUTDOWN.send(true);
}

pub fn is_redis_backend() -> bool {
    REDIS_ACTIVE.load(Ordering::Relaxed)
}

pub fn worker_capacity() -> usize {
    CAPACITY.get().copied().unwrap_or(0)
}

pub fn busy_workers() -> usize {
    running().len()
}

fn running() -> MutexGuard<'static, HashMap<String, AbortHandle>> {
    RUNNING.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// Job context (progress reporting)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct JobCtx {
    pub id: String,
    pub kind: String,
    pub channel_slug: String,
    pub clip_id: String,
    throttle: Arc<Mutex<(Instant, Instant, f64)>>,
}

impl JobCtx {
    pub fn new(job: &JobRecord) -> Self {
        let past = Instant::now().checked_sub(Duration::from_secs(10)).unwrap_or_else(Instant::now);
        JobCtx {
            id: job.id.clone(),
            kind: job.kind.clone(),
            channel_slug: job.channel_slug.clone(),
            clip_id: job.clip_id.clone(),
            throttle: Arc::new(Mutex::new((past, past, -1.0))),
        }
    }

    /// A context that reports nowhere (CLI tools, tests).
    pub fn detached() -> Self {
        JobCtx::new(&JobRecord::default())
    }

    fn is_detached(&self) -> bool {
        self.id.is_empty()
    }

    fn emit(&self, status: &str, pct: Option<f64>, text: &str, extra: Value) {
        let mut data = json!({
            "job_id": self.id,
            "kind": self.kind,
            "channel_slug": self.channel_slug,
            "clip_id": self.clip_id,
            "status": status,
            "pct": pct,
            "text": text,
            "node": node_id()
        });
        if let (Some(obj), Some(ex)) = (data.as_object_mut(), extra.as_object()) {
            for (k, v) in ex {
                obj.insert(k.clone(), v.clone());
            }
        }
        let ev = events::publish("job", data);
        if let Some(tx) = REDIS_EVENT_TX.get() {
            let _ = tx.send(ev);
        }
    }

    /// Report fractional progress (0-100). Events ≤ 4/s, DB writes ≤ 1/s per job.
    pub fn progress(&self, pct: f64, text: &str) {
        if self.is_detached() {
            return;
        }
        let now = Instant::now();
        let (send_ev, write_db) = {
            let mut g = self.throttle.lock().unwrap_or_else(|p| p.into_inner());
            let big_jump = (pct - g.2).abs() >= 5.0;
            let ev = big_jump || now.duration_since(g.0) >= Duration::from_millis(250);
            let dbw = big_jump || now.duration_since(g.1) >= Duration::from_secs(1);
            if ev {
                g.0 = now;
                g.2 = pct;
            }
            if dbw {
                g.1 = now;
            }
            (ev, dbw)
        };
        if write_db {
            db::update_job_progress(&self.id, pct, text);
        }
        if send_ev {
            self.emit("running", Some((pct * 10.0).round() / 10.0), text, json!({}));
        }
    }

    /// Report a discrete pipeline step (always delivered).
    pub fn step(&self, text: &str) {
        if self.is_detached() {
            tracing::debug!(step = text, "detached job step");
            return;
        }
        let pct = db::get_job(&self.id).map(|j| j.progress_pct);
        db::update_job_progress(&self.id, pct.unwrap_or(0.0), text);
        self.emit("running", pct, text, json!({}));
    }

    /// Step tagged as a VL Eyes stage (rendered specially in the Studio).
    pub fn vl_step(&self, stage: &str, text: &str) {
        self.step(text);
        if !self.is_detached() {
            events::publish("vl", json!({"job_id": self.id, "clip_id": self.clip_id, "stage": stage, "text": text}));
        }
    }
}

// ---------------------------------------------------------------------------
// Enqueue / dispatch
// ---------------------------------------------------------------------------

/// Create a queued job and dispatch it to the configured backend.
pub async fn enqueue(kind: &str, channel_slug: &str, clip_id: &str, payload: Value) -> Result<JobRecord, String> {
    if !KNOWN_KINDS.contains(&kind) {
        return Err(format!("Unknown job kind: {kind}"));
    }
    let job = JobRecord {
        id: db::new_job_id(),
        kind: kind.into(),
        channel_slug: channel_slug.into(),
        clip_id: clip_id.into(),
        status: "queued".into(),
        progress_text: "Queued".into(),
        payload,
        ..Default::default()
    };
    queue(job).await
}

async fn queue(job: JobRecord) -> Result<JobRecord, String> {
    db::queue_job(&job)?;
    let ctx = JobCtx::new(&job);
    ctx.emit("queued", Some(0.0), &job.progress_text, json!({}));
    if let Err(e) = dispatch(&job).await {
        // Left waiting, it would keep its clip from being changed for good.
        db::finish_job(&job.id, "failed", "", &e, &json!({}), &e);
        ctx.emit("failed", None, &e, json!({"error": e}));
        return Err(e);
    }
    Ok(job)
}

/// Re-dispatch a failed / interrupted / stopped job with its original payload.
pub async fn retry(job_id: &str) -> Result<JobRecord, String> {
    let mut job = db::get_job(job_id).ok_or("Job not found")?;
    if running().contains_key(job_id) {
        return Err("This is still stopping. Try again in a moment.".into());
    }
    job.status = "queued".into();
    job.error.clear();
    job.progress_pct = 0.0;
    job.progress_text = "Queued (retry)".into();
    queue(job).await
}

/// Stop a job, whether it's waiting or running. It counts as cancelled right away. Work that's going
/// on ends a moment later, at its next pause.
pub fn cancel(job_id: &str) -> Result<(), String> {
    let job = db::get_job(job_id).ok_or("That job is gone.")?;
    if is_redis_backend() && !running().contains_key(job_id) {
        return Err("This job is shared with your other computers, so it can't be stopped from here.".into());
    }
    if !db::cancel_job(job_id) {
        return Err("That's already finished.".into());
    }
    JobCtx::new(&job).emit("cancelled", None, "Stopped", json!({}));
    // Looked up after that, because a job is on the list before it's marked as running.
    let work = running().get(job_id).cloned();
    match work {
        Some(w) => w.abort(),
        None => release_stream(job_id, STOPPED),
    }
    Ok(())
}

const STOPPED: &str = "You stopped this before it finished.";

/// The stream a scan was on shouldn't say it's being scanned for ever.
fn release_stream(job_id: &str, why: &str) {
    if let Some(id) = db::release_stream(job_id, why) {
        let status = db::get_vod(&id).map(|v| v.status);
        events::publish("vod", json!({"vod_id": id, "status": status}));
    }
}

/// Snapshot rows a remote worker needs (it has its own local SQLite).
fn snapshot_for(job: &JobRecord) -> Value {
    let clip = (!job.clip_id.is_empty()).then(|| db::get_clip(&job.clip_id)).flatten();
    let vod = job.payload["vod_id"].as_str().and_then(db::get_vod);
    json!({"clip": clip, "vod": vod})
}

async fn dispatch(job: &JobRecord) -> Result<(), String> {
    if is_redis_backend() {
        let msg = json!({"job": job, "snapshot": snapshot_for(job)}).to_string();
        let url = load_settings().redis_url;
        let mut c = RedisConn::connect(&url).await?;
        c.lpush(REDIS_QUEUE_KEY, &msg).await
    } else {
        match LOCAL_TX.get() {
            Some(tx) => tx[lane(&job.kind) as usize].send(job.id.clone()).map_err(|_| "Worker pool is shut down".to_string()),
            // Workers not started (CLI / tests): job stays queued and runs on next start.
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub type StandIn = fn(JobCtx, JobRecord) -> Option<Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>>;
static STAND_IN: OnceLock<StandIn> = OnceLock::new();

/// Do this in place of the real work, for the jobs it answers for. Only for tests.
#[doc(hidden)]
pub fn pretend(work: StandIn) {
    let _ = STAND_IN.set(work);
}

async fn run_handler(ctx: &JobCtx, job: &JobRecord) -> Result<Value, String> {
    if let Some(work) = STAND_IN.get().and_then(|f| f(ctx.clone(), job.clone())) {
        return work.await;
    }
    match job.kind.as_str() {
        "import_render" => crate::learning::job_import_render(ctx, &job.payload).await,
        "critique" => crate::learning::job_critique(ctx, &job.payload).await,
        "manual_edit" => crate::learning::job_manual_edit(ctx, &job.payload).await,
        "reference_clone" => crate::learning::job_reference_clone(ctx, &job.payload).await,
        "vod_harvest" => crate::harvester::job_harvest(ctx, &job.payload).await,
        "like_clip" => crate::judge::job_like(ctx, &job.payload).await,
        "install_deps" => crate::installer::job_install(ctx, &job.payload).await,
        "publish_package" => crate::publisher::job_package(ctx, &job.payload).await,
        "pack_install" => crate::packs::job_pack_install(ctx, &job.payload).await,
        "pack_generate" => crate::packs::job_pack_generate(ctx, &job.payload).await,
        "vod_autopilot" => crate::harvester::job_vod_autopilot(ctx, &job.payload).await,
        other => Err(format!("Unknown job kind: {other}")),
    }
}

/// Execute one job end-to-end (status bookkeeping + events). Does nothing when it was stopped first.
pub async fn execute(job: JobRecord) {
    let ctx = JobCtx::new(&job);
    let started = Instant::now();
    let work = {
        // Held until the job is on the list, so a stop that comes in right now still finds it.
        let mut list = running();
        if list.contains_key(&job.id) {
            // Stopped and tried again while it waited, so it's in line twice.
            return;
        }
        let (ctx, job) = (ctx.clone(), job.clone());
        let id = job.id.clone();
        let work = tokio::spawn(async move {
            if !db::mark_job_started(&job.id, &node_id()) {
                return None;
            }
            ctx.emit("running", Some(0.0), "Started", json!({}));
            tracing::info!(job = %job.id, kind = %job.kind, "job started");
            Some(run_handler(&ctx, &job).await)
        });
        list.insert(id, work.abort_handle());
        work
    };
    // When it's stopped, this comes back once everything it was holding is let go.
    let outcome = work.await;
    running().remove(&job.id);
    let outcome = match outcome {
        Ok(None) => {
            if db::get_job(&job.id).is_some_and(|j| j.status == "cancelled") {
                release_stream(&job.id, STOPPED);
            }
            return;
        }
        Ok(Some(r)) => r,
        Err(_) => Err("This stopped because of a mistake in CutLoop. Try again.".to_string()),
    };
    let secs = started.elapsed().as_secs_f64();
    let kept = match outcome {
        Ok(result) => {
            let engine = result["engine"].as_str().unwrap_or("").to_string();
            let text = result["summary"].as_str().map(String::from).unwrap_or_else(|| format!("Done in {secs:.1}s"));
            let kept = db::finish_job(&job.id, "done", &engine, &text, &result, "");
            if kept {
                let mirror = json!({"clip": result.get("clip").cloned(), "vod": result.get("vod").cloned(), "version_note": result.get("version_note").cloned()});
                ctx.emit("done", Some(100.0), &text, json!({"engine": engine, "result": result, "mirror": mirror}));
                tracing::info!(job = %job.id, secs, "job done");
            }
            kept
        }
        Err(e) => {
            let kept = db::finish_job(&job.id, "failed", "", &e, &json!({}), &e);
            if kept {
                ctx.emit("failed", None, &e, json!({"error": e}));
                tracing::warn!(job = %job.id, error = %e, "job failed");
                release_stream(&job.id, &e);
            }
            kept
        }
    };
    if !kept {
        tracing::info!(job = %job.id, secs, "job stopped");
        release_stream(&job.id, STOPPED);
    }
}

/// Wait until nobody is gaming and the parts a video needs aren't on their way in.
async fn good_time() {
    loop {
        crate::calm::wait().await;
        if !crate::installer::essentials_pending() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Take the jobs of one lane in the order they came.
async fn run_lane(lane: Lane, size: usize, mut line: mpsc::UnboundedReceiver<String>) {
    let sem = Arc::new(Semaphore::new(size));
    let mut shutdown = shutdown_signal();
    loop {
        let id = tokio::select! {
            _ = shutdown.changed() => break,
            next = line.recv() => match next { Some(id) => id, None => break },
        };
        let Ok(permit) = sem.clone().acquire_owned().await else { break };
        // Installing something was asked for just now, and posting has a time to keep.
        if matches!(lane, Lane::Scans | Lane::Clips) {
            good_time().await;
        }
        if *shutdown.borrow() {
            break;
        }
        // Its turn can be hours after it got in line, so look at it only now.
        let Some(job) = db::get_job(&id).filter(|j| j.status == "queued") else { continue };
        tokio::spawn(async move {
            execute(job).await;
            drop(permit);
        });
    }
}

/// Start the worker pool. Call once per process (HQ server or `cutloop worker`).
pub fn start_workers() {
    let s = load_settings();
    db::mark_interrupted_jobs();

    if s.queue_backend == "redis" {
        REDIS_ACTIVE.store(true, Ordering::Relaxed);
        let _ = CAPACITY.set(s.max_concurrent_workers);
        start_redis_loops(s.redis_url.clone(), Arc::new(Semaphore::new(s.max_concurrent_workers)));
        tracing::info!(workers = s.max_concurrent_workers, node = %node_id(), "Redis job queue active");
        return;
    }

    let size = |l: Lane| if l == Lane::Scans { s.max_concurrent_workers } else { 1 };
    let mut lines = Vec::new();
    for l in LANES {
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        lines.push(tx);
        tokio::spawn(run_lane(l, size(l), rx));
    }
    let _ = CAPACITY.set(LANES.into_iter().map(size).sum());
    // Open before looking for older ones, so a job that comes in right now can't be missed.
    let lines = LOCAL_TX.get_or_init(|| lines);
    // Re-dispatch anything still queued from a previous run.
    for j in db::jobs_with_status("queued") {
        let _ = lines[lane(&j.kind) as usize].send(j.id);
    }
    tracing::info!(scans = s.max_concurrent_workers, "SQLite job queue active");
}

/// Mirror a remote node's terminal job event into the local SQLite (HQ side).
pub fn mirror_remote_event(ev: &StudioEvent) {
    let d = &ev.data;
    let Some(job_id) = d["job_id"].as_str() else { return };
    let status = d["status"].as_str().unwrap_or("");
    let text = d["text"].as_str().unwrap_or("");
    if db::get_job(job_id).is_none() {
        let _ = db::insert_job(&JobRecord {
            id: job_id.into(),
            kind: d["kind"].as_str().unwrap_or("").into(),
            channel_slug: d["channel_slug"].as_str().unwrap_or("").into(),
            clip_id: d["clip_id"].as_str().unwrap_or("").into(),
            status: "running".into(),
            ..Default::default()
        });
    }
    match status {
        "done" => {
            if let Ok(clip) = serde_json::from_value::<db::ClipRecord>(d["mirror"]["clip"].clone())
                && !clip.id.is_empty() {
                    let _ = db::upsert_clip(&clip);
                    let note = d["mirror"]["version_note"].as_str().unwrap_or("remote worker");
                    let _ = db::record_version(&clip, note, d["engine"].as_str().unwrap_or(""));
                }
            if let Ok(vod) = serde_json::from_value::<db::VodRecord>(d["mirror"]["vod"].clone())
                && !vod.id.is_empty() {
                    let _ = db::upsert_vod(&vod);
                }
            db::finish_job(job_id, "done", d["engine"].as_str().unwrap_or(""), text, &d["result"], "");
        }
        "failed" => {
            db::finish_job(job_id, "failed", "", text, &json!({}), d["error"].as_str().unwrap_or(text));
        }
        _ => {
            if let Some(p) = d["pct"].as_f64() {
                db::update_job_progress(job_id, p, text);
            }
        }
    }
}

fn start_redis_loops(url: String, sem: Arc<Semaphore>) {
    // 1. Outgoing event publisher (this node's job events → cutloop:events)
    let (etx, mut erx) = mpsc::unbounded_channel::<StudioEvent>();
    let _ = REDIS_EVENT_TX.set(etx);
    let url_pub = url.clone();
    tokio::spawn(async move {
        let mut conn: Option<RedisConn> = None;
        while let Some(ev) = erx.recv().await {
            let payload = match serde_json::to_string(&ev) {
                Ok(p) => p,
                Err(_) => continue,
            };
            for _ in 0..2 {
                if conn.is_none() {
                    conn = RedisConn::connect(&url_pub).await.ok();
                }
                let Some(c) = conn.as_mut() else { break };
                if c.publish(REDIS_EVENTS_CHANNEL, &payload).await.is_ok() {
                    break;
                }
                conn = None;
            }
        }
    });

    // 2. Incoming events from other nodes → local SSE + SQLite mirror
    let url_sub = url.clone();
    let me = node_id();
    tokio::spawn(async move {
        loop {
            match RedisConn::connect(&url_sub).await {
                Ok(mut c) => {
                    if c.subscribe(REDIS_EVENTS_CHANNEL).await.is_ok() {
                        while let Ok(raw) = c.next_message().await {
                            if let Ok(ev) = serde_json::from_str::<StudioEvent>(&raw) {
                                if ev.data["node"].as_str() == Some(me.as_str()) {
                                    continue;
                                }
                                if ev.kind == "job" {
                                    mirror_remote_event(&ev);
                                }
                                events::republish(ev);
                            }
                        }
                    }
                }
                Err(e) => tracing::warn!(error = %e, "Redis subscribe failed; retrying in 5s"),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // 3. Job puller (BRPOP) bounded by the semaphore
    let mut shutdown = shutdown_signal();
    tokio::spawn(async move {
        let mut conn: Option<RedisConn> = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            // Wait for a free worker slot before taking a job off the shared queue.
            let Ok(permit) = sem.clone().acquire_owned().await else { break };
            if conn.is_none() {
                match RedisConn::connect(&url).await {
                    Ok(c) => conn = Some(c),
                    Err(e) => {
                        tracing::warn!(error = %e, "Redis unavailable; retrying in 5s");
                        drop(permit);
                        tokio::select! {
                            _ = shutdown.changed() => break,
                            _ = tokio::time::sleep(Duration::from_secs(5)) => continue,
                        }
                    }
                }
            }
            let Some(c) = conn.as_mut() else { continue };
            let popped = tokio::select! {
                _ = shutdown.changed() => break,
                r = c.brpop(REDIS_QUEUE_KEY, 5) => r,
            };
            match popped {
                Ok(Some(raw)) => {
                    let Ok(msg) = serde_json::from_str::<Value>(&raw) else {
                        drop(permit);
                        continue;
                    };
                    let Ok(job) = serde_json::from_value::<JobRecord>(msg["job"].clone()) else {
                        drop(permit);
                        continue;
                    };
                    // Apply snapshots so this node's local SQLite knows the clip / VOD.
                    if let Ok(clip) = serde_json::from_value::<db::ClipRecord>(msg["snapshot"]["clip"].clone())
                        && !clip.id.is_empty() && db::get_clip(&clip.id).is_none() {
                            let _ = db::upsert_clip(&clip);
                        }
                    if let Ok(vod) = serde_json::from_value::<db::VodRecord>(msg["snapshot"]["vod"].clone())
                        && !vod.id.is_empty() && db::get_vod(&vod.id).is_none() {
                            let _ = db::upsert_vod(&vod);
                        }
                    // This node may still have it from an earlier try.
                    if !db::get_job(&job.id).is_some_and(|j| matches!(j.status.as_str(), "queued" | "cancelled")) {
                        let _ = db::insert_job(&job);
                    }
                    tokio::spawn(async move {
                        execute(job).await;
                        drop(permit);
                    });
                }
                Ok(None) => drop(permit),
                Err(e) => {
                    tracing::warn!(error = %e, "Redis BRPOP failed; reconnecting");
                    conn = None;
                    drop(permit);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_ctx_is_silent() {
        let ctx = JobCtx::detached();
        ctx.progress(50.0, "x");
        ctx.step("y");
        assert!(ctx.is_detached());
    }

    #[test]
    fn a_short_job_never_shares_a_line_with_a_long_one() {
        for k in KNOWN_KINDS {
            let want = match *k {
                "import_render" | "critique" | "manual_edit" => Lane::Clips,
                "install_deps" => Lane::Installs,
                "publish_package" => Lane::Posts,
                _ => Lane::Scans,
            };
            assert_eq!(lane(k), want, "{k}");
        }
        assert_eq!(lane("something new"), Lane::Scans);
        assert!(LANES.iter().enumerate().all(|(i, l)| *l as usize == i), "the senders are looked up by this number");
    }

    #[test]
    fn known_kinds_cover_handlers() {
        for k in ["import_render", "critique", "manual_edit", "reference_clone", "vod_harvest", "publish_package"] {
            assert!(KNOWN_KINDS.contains(&k));
        }
    }
}
