//! Bundled SQLite WAL store with versioned migrations (`PRAGMA user_version`).

use crate::config::data_dir;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub fn db_path() -> PathBuf {
    match std::env::var("CUTLOOP_DB_PATH") {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => data_dir().join("cutloop.db"),
    }
}

static DB: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
    let path = db_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(&path).expect("open sqlite db");
    configure(&conn);
    if let Err(e) = migrate(&conn) {
        tracing::error!(error = %e, "SQLite migration failed");
    }
    Mutex::new(conn)
});

fn configure(conn: &Connection) {
    let _ = conn.busy_timeout(Duration::from_secs(5));
    let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
}

fn conn() -> MutexGuard<'static, Connection> {
    DB.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn short_id() -> String {
    Uuid::new_v4().simple().to_string()[..12].to_string()
}

// ---------------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------------

type Migration = fn(&Connection) -> rusqlite::Result<()>;

/// Ordered schema migrations. Index + 1 == schema version. Never edit a shipped migration.
const MIGRATIONS: &[Migration] = &[m1_base_schema, m2_jobs_versions_indexes, m3_vods_publishing];

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

fn m1_base_schema(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS clips (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             pipeline TEXT NOT NULL,
             title TEXT NOT NULL,
             status TEXT NOT NULL DEFAULT 'pending',
             version INTEGER NOT NULL DEFAULT 1,
             source_path TEXT DEFAULT '',
             export_path TEXT DEFAULT '',
             plan_json TEXT NOT NULL DEFAULT '{}',
             probe_json TEXT NOT NULL DEFAULT '{}',
             vl_report_json TEXT NOT NULL DEFAULT '{}',
             reject_count INTEGER NOT NULL DEFAULT 0,
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE TABLE IF NOT EXISTS feedback_events (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             channel_slug TEXT NOT NULL,
             verdict TEXT NOT NULL,
             critique TEXT NOT NULL,
             actor TEXT NOT NULL DEFAULT 'human',
             prev_plan_json TEXT DEFAULT '{}',
             new_plan_json TEXT DEFAULT '{}',
             distilled_by TEXT DEFAULT '',
             created_at REAL NOT NULL
         );
         CREATE TABLE IF NOT EXISTS agent_jobs (
             id TEXT PRIMARY KEY,
             kind TEXT NOT NULL,
             channel_slug TEXT DEFAULT '',
             clip_id TEXT DEFAULT '',
             status TEXT NOT NULL DEFAULT 'running',
             engine TEXT DEFAULT '',
             progress_text TEXT DEFAULT '',
             payload_json TEXT NOT NULL DEFAULT '{}',
             result_json TEXT NOT NULL DEFAULT '{}',
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );",
    )
}

fn has_column(c: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
    let names: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(1))?.flatten().collect();
    Ok(names.iter().any(|n| n == col))
}

fn add_column(c: &Connection, table: &str, col: &str, decl: &str) -> rusqlite::Result<()> {
    if !has_column(c, table, col)? {
        c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"))?;
    }
    Ok(())
}

fn m2_jobs_versions_indexes(c: &Connection) -> rusqlite::Result<()> {
    add_column(c, "agent_jobs", "progress_pct", "REAL NOT NULL DEFAULT 0")?;
    add_column(c, "agent_jobs", "error", "TEXT NOT NULL DEFAULT ''")?;
    add_column(c, "agent_jobs", "attempts", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(c, "agent_jobs", "worker", "TEXT NOT NULL DEFAULT ''")?;
    add_column(c, "agent_jobs", "started_at", "REAL NOT NULL DEFAULT 0")?;
    add_column(c, "agent_jobs", "finished_at", "REAL NOT NULL DEFAULT 0")?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS clip_versions (
             clip_id TEXT NOT NULL,
             version INTEGER NOT NULL,
             export_path TEXT NOT NULL DEFAULT '',
             plan_json TEXT NOT NULL DEFAULT '{}',
             probe_json TEXT NOT NULL DEFAULT '{}',
             vl_report_json TEXT NOT NULL DEFAULT '{}',
             note TEXT NOT NULL DEFAULT '',
             engine TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL,
             PRIMARY KEY (clip_id, version)
         );
         CREATE INDEX IF NOT EXISTS idx_clips_channel ON clips(channel_slug);
         CREATE INDEX IF NOT EXISTS idx_feedback_clip ON feedback_events(clip_id);
         CREATE INDEX IF NOT EXISTS idx_feedback_channel ON feedback_events(channel_slug, created_at);
         CREATE INDEX IF NOT EXISTS idx_jobs_status ON agent_jobs(status, updated_at);
         INSERT OR IGNORE INTO clip_versions (clip_id, version, export_path, plan_json, probe_json, vl_report_json, note, engine, created_at)
             SELECT id, version, export_path, plan_json, probe_json, vl_report_json, 'backfilled', '', updated_at FROM clips;",
    )
}

fn m3_vods_publishing(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS vods (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             title TEXT NOT NULL DEFAULT '',
             source_url TEXT NOT NULL DEFAULT '',
             source_path TEXT NOT NULL DEFAULT '',
             duration_sec REAL NOT NULL DEFAULT 0,
             status TEXT NOT NULL DEFAULT 'queued',
             signals_json TEXT NOT NULL DEFAULT '{}',
             candidates_json TEXT NOT NULL DEFAULT '[]',
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE TABLE IF NOT EXISTS publish_packages (
             clip_id TEXT PRIMARY KEY,
             package_json TEXT NOT NULL DEFAULT '{}',
             updated_at REAL NOT NULL
         );
         CREATE TABLE IF NOT EXISTS publications (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             platform TEXT NOT NULL,
             target TEXT NOT NULL,
             status TEXT NOT NULL,
             response_json TEXT NOT NULL DEFAULT '{}',
             created_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_publications_clip ON publications(clip_id);",
    )
}

/// Apply pending migrations transactionally. Returns the resulting schema version.
pub fn migrate(c: &Connection) -> Result<i64, String> {
    let current: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if current > SCHEMA_VERSION {
        return Err(format!(
            "Database schema v{current} is newer than this binary supports (v{SCHEMA_VERSION}). Update CutLoop."
        ));
    }
    for (idx, m) in MIGRATIONS.iter().enumerate() {
        let v = idx as i64 + 1;
        if v <= current {
            continue;
        }
        c.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
        let res = m(c).and_then(|_| c.execute_batch(&format!("PRAGMA user_version = {v}")));
        match res {
            Ok(()) => c.execute_batch("COMMIT").map_err(|e| e.to_string())?,
            Err(e) => {
                let _ = c.execute_batch("ROLLBACK");
                return Err(format!("Migration v{v} failed: {e}"));
            }
        }
    }
    Ok(SCHEMA_VERSION)
}

pub fn init() {
    drop(conn());
}

pub fn schema_version() -> i64 {
    conn().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0)
}

/// Hot online backup via `VACUUM INTO` (consistent even while the WAL is active).
pub fn backup_to(dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if dest.exists() {
        std::fs::remove_file(dest).map_err(|e| e.to_string())?;
    }
    let dest_s = dest.to_string_lossy().replace('\'', "''");
    conn().execute_batch(&format!("VACUUM INTO '{dest_s}'")).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Clips & versions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ClipRecord {
    pub id: String,
    pub channel_slug: String,
    pub pipeline: String,
    pub title: String,
    pub status: String,
    pub version: i64,
    pub source_path: String,
    pub export_path: String,
    pub plan: Value,
    pub probes: Value,
    pub vl_report: Value,
    pub reject_count: i64,
    pub created_at: f64,
    pub updated_at: f64,
}

const CLIP_COLS: &str = "id,channel_slug,pipeline,title,status,version,source_path,export_path,plan_json,probe_json,vl_report_json,reject_count,created_at,updated_at";

fn js(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".into())
}

fn pj(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Object(Default::default()))
}

pub fn upsert_clip_on(conn: &Connection, rec: &ClipRecord) -> Result<ClipRecord, String> {
    let now = now_f64();
    let created: f64 = conn
        .query_row("SELECT created_at FROM clips WHERE id=?1", params![rec.id], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or(now);
    conn.execute(
        &format!(
            "INSERT INTO clips ({CLIP_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
             ON CONFLICT(id) DO UPDATE SET
                title=excluded.title, status=excluded.status, version=excluded.version,
                source_path=excluded.source_path, export_path=excluded.export_path,
                plan_json=excluded.plan_json, probe_json=excluded.probe_json,
                vl_report_json=excluded.vl_report_json, reject_count=excluded.reject_count,
                updated_at=excluded.updated_at"
        ),
        params![
            rec.id,
            rec.channel_slug,
            rec.pipeline,
            rec.title,
            rec.status,
            rec.version,
            rec.source_path,
            rec.export_path,
            js(&rec.plan),
            js(&rec.probes),
            js(&rec.vl_report),
            rec.reject_count,
            created,
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    let mut out = rec.clone();
    out.created_at = created;
    out.updated_at = now;
    Ok(out)
}

pub fn upsert_clip(rec: &ClipRecord) -> Result<ClipRecord, String> {
    upsert_clip_on(&conn(), rec)
}

fn map_clip(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClipRecord> {
    Ok(ClipRecord {
        id: row.get(0)?,
        channel_slug: row.get(1)?,
        pipeline: row.get(2)?,
        title: row.get(3)?,
        status: row.get(4)?,
        version: row.get(5)?,
        source_path: row.get(6)?,
        export_path: row.get(7)?,
        plan: pj(&row.get::<_, String>(8)?),
        probes: pj(&row.get::<_, String>(9)?),
        vl_report: pj(&row.get::<_, String>(10)?),
        reject_count: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

pub fn get_clip_on(conn: &Connection, id: &str) -> Option<ClipRecord> {
    conn.query_row(&format!("SELECT {CLIP_COLS} FROM clips WHERE id=?1"), params![id], map_clip)
        .optional()
        .ok()
        .flatten()
}

pub fn get_clip(id: &str) -> Option<ClipRecord> {
    get_clip_on(&conn(), id)
}

pub fn list_clips(channel: Option<&str>) -> Vec<ClipRecord> {
    let c = conn();
    let ch = channel.filter(|s| !s.is_empty());
    let sql = if ch.is_some() {
        format!("SELECT {CLIP_COLS} FROM clips WHERE channel_slug=?1 ORDER BY updated_at DESC")
    } else {
        format!("SELECT {CLIP_COLS} FROM clips ORDER BY updated_at DESC")
    };
    let Ok(mut stmt) = c.prepare(&sql) else {
        return Vec::new();
    };
    let rows = match ch {
        Some(ch) => stmt.query_map(params![ch], map_clip).map(|r| r.flatten().collect()),
        None => stmt.query_map([], map_clip).map(|r| r.flatten().collect()),
    };
    rows.unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipVersion {
    pub clip_id: String,
    pub version: i64,
    pub export_path: String,
    pub plan: Value,
    pub probes: Value,
    pub vl_report: Value,
    pub note: String,
    pub engine: String,
    pub created_at: f64,
}

pub fn record_version_on(conn: &Connection, clip: &ClipRecord, note: &str, engine: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO clip_versions (clip_id, version, export_path, plan_json, probe_json, vl_report_json, note, engine, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(clip_id, version) DO UPDATE SET export_path=excluded.export_path, plan_json=excluded.plan_json,
            probe_json=excluded.probe_json, vl_report_json=excluded.vl_report_json, note=excluded.note, engine=excluded.engine",
        params![clip.id, clip.version, clip.export_path, js(&clip.plan), js(&clip.probes), js(&clip.vl_report), note, engine, now_f64()],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn record_version(clip: &ClipRecord, note: &str, engine: &str) -> Result<(), String> {
    record_version_on(&conn(), clip, note, engine)
}

fn map_version(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipVersion> {
    Ok(ClipVersion {
        clip_id: r.get(0)?,
        version: r.get(1)?,
        export_path: r.get(2)?,
        plan: pj(&r.get::<_, String>(3)?),
        probes: pj(&r.get::<_, String>(4)?),
        vl_report: pj(&r.get::<_, String>(5)?),
        note: r.get(6)?,
        engine: r.get(7)?,
        created_at: r.get(8)?,
    })
}

const VERSION_COLS: &str = "clip_id, version, export_path, plan_json, probe_json, vl_report_json, note, engine, created_at";

pub fn list_versions_on(conn: &Connection, clip_id: &str) -> Vec<ClipVersion> {
    let Ok(mut stmt) = conn.prepare(&format!("SELECT {VERSION_COLS} FROM clip_versions WHERE clip_id=?1 ORDER BY version ASC")) else {
        return Vec::new();
    };
    stmt.query_map(params![clip_id], map_version).map(|r| r.flatten().collect()).unwrap_or_default()
}

pub fn list_versions(clip_id: &str) -> Vec<ClipVersion> {
    list_versions_on(&conn(), clip_id)
}

pub fn get_version(clip_id: &str, version: i64) -> Option<ClipVersion> {
    conn()
        .query_row(
            &format!("SELECT {VERSION_COLS} FROM clip_versions WHERE clip_id=?1 AND version=?2"),
            params![clip_id, version],
            map_version,
        )
        .optional()
        .ok()
        .flatten()
}

pub fn all_versions() -> Vec<ClipVersion> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(&format!("SELECT {VERSION_COLS} FROM clip_versions")) else {
        return Vec::new();
    };
    stmt.query_map([], map_version).map(|r| r.flatten().collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Feedback
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackRecord {
    pub id: String,
    pub clip_id: String,
    pub channel_slug: String,
    pub verdict: String,
    pub critique: String,
    pub actor: String,
    pub distilled_by: String,
    pub created_at: f64,
}

/// One feedback event (human critique, manual gold edit, approval…).
pub struct FeedbackEvent<'a> {
    pub clip_id: &'a str,
    pub channel_slug: &'a str,
    pub verdict: &'a str,
    pub critique: &'a str,
    pub actor: &'a str,
    pub prev_plan: &'a Value,
    pub new_plan: &'a Value,
    pub distilled_by: &'a str,
}

pub fn log_feedback_on(conn: &Connection, ev: &FeedbackEvent<'_>) {
    let _ = conn.execute(
        "INSERT INTO feedback_events (id,clip_id,channel_slug,verdict,critique,actor,prev_plan_json,new_plan_json,distilled_by,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            short_id(),
            ev.clip_id,
            ev.channel_slug,
            ev.verdict,
            ev.critique,
            ev.actor,
            js(ev.prev_plan),
            js(ev.new_plan),
            ev.distilled_by,
            now_f64()
        ],
    );
}

pub fn log_feedback(ev: &FeedbackEvent<'_>) {
    log_feedback_on(&conn(), ev)
}

fn map_feedback(r: &rusqlite::Row<'_>) -> rusqlite::Result<FeedbackRecord> {
    Ok(FeedbackRecord {
        id: r.get(0)?,
        clip_id: r.get(1)?,
        channel_slug: r.get(2)?,
        verdict: r.get(3)?,
        critique: r.get(4)?,
        actor: r.get(5)?,
        distilled_by: r.get(6)?,
        created_at: r.get(7)?,
    })
}

pub fn list_feedback(clip_id: &str) -> Vec<FeedbackRecord> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(
        "SELECT id,clip_id,channel_slug,verdict,critique,actor,distilled_by,created_at FROM feedback_events WHERE clip_id=?1 ORDER BY created_at DESC LIMIT 30",
    ) else {
        return Vec::new();
    };
    stmt.query_map(params![clip_id], map_feedback).map(|r| r.flatten().collect()).unwrap_or_default()
}

/// Every feedback event, oldest first (learning curves & telemetry).
pub fn all_feedback_on(conn: &Connection) -> Vec<FeedbackRecord> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id,clip_id,channel_slug,verdict,critique,actor,distilled_by,created_at FROM feedback_events ORDER BY created_at ASC",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], map_feedback).map(|r| r.flatten().collect()).unwrap_or_default()
}

pub fn all_feedback() -> Vec<FeedbackRecord> {
    all_feedback_on(&conn())
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub channel_slug: String,
    pub clip_id: String,
    pub status: String,
    pub engine: String,
    pub progress_text: String,
    pub progress_pct: f64,
    pub payload: Value,
    pub result: Value,
    pub error: String,
    pub attempts: i64,
    pub worker: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub started_at: f64,
    pub finished_at: f64,
}

const JOB_COLS: &str = "id,kind,channel_slug,clip_id,status,engine,progress_text,progress_pct,payload_json,result_json,error,attempts,worker,created_at,updated_at,started_at,finished_at";

fn map_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        id: r.get(0)?,
        kind: r.get(1)?,
        channel_slug: r.get(2)?,
        clip_id: r.get(3)?,
        status: r.get(4)?,
        engine: r.get(5)?,
        progress_text: r.get(6)?,
        progress_pct: r.get(7)?,
        payload: pj(&r.get::<_, String>(8)?),
        result: pj(&r.get::<_, String>(9)?),
        error: r.get(10)?,
        attempts: r.get(11)?,
        worker: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        started_at: r.get(15)?,
        finished_at: r.get(16)?,
    })
}

pub fn insert_job_on(conn: &Connection, job: &JobRecord) -> Result<(), String> {
    let now = now_f64();
    conn.execute(
        &format!("INSERT OR REPLACE INTO agent_jobs ({JOB_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)"),
        params![
            job.id,
            job.kind,
            job.channel_slug,
            job.clip_id,
            job.status,
            job.engine,
            job.progress_text,
            job.progress_pct,
            js(&job.payload),
            js(&job.result),
            job.error,
            job.attempts,
            job.worker,
            if job.created_at > 0.0 { job.created_at } else { now },
            now,
            job.started_at,
            job.finished_at
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn insert_job(job: &JobRecord) -> Result<(), String> {
    insert_job_on(&conn(), job)
}

pub fn new_job_id() -> String {
    short_id()
}

/// Synchronous bookkeeping job (used for fast inline actions that still show up in the jobs feed).
pub fn create_job(kind: &str, channel_slug: &str, clip_id: &str, progress: &str) -> String {
    let id = short_id();
    let _ = insert_job(&JobRecord {
        id: id.clone(),
        kind: kind.into(),
        channel_slug: channel_slug.into(),
        clip_id: clip_id.into(),
        status: "running".into(),
        progress_text: progress.into(),
        started_at: now_f64(),
        ..Default::default()
    });
    id
}

pub fn get_job_on(conn: &Connection, id: &str) -> Option<JobRecord> {
    conn.query_row(&format!("SELECT {JOB_COLS} FROM agent_jobs WHERE id=?1"), params![id], map_job)
        .optional()
        .ok()
        .flatten()
}

pub fn get_job(id: &str) -> Option<JobRecord> {
    get_job_on(&conn(), id)
}

pub fn mark_job_started(id: &str, worker: &str) {
    let now = now_f64();
    let _ = conn().execute(
        "UPDATE agent_jobs SET status='running', worker=?1, attempts=attempts+1, started_at=?2, updated_at=?2, error='' WHERE id=?3",
        params![worker, now, id],
    );
}

pub fn update_job_progress(id: &str, pct: f64, text: &str) {
    let _ = conn().execute(
        "UPDATE agent_jobs SET progress_pct=?1, progress_text=?2, updated_at=?3 WHERE id=?4",
        params![pct.clamp(0.0, 100.0), text, now_f64(), id],
    );
}

pub fn finish_job(id: &str, status: &str, engine: &str, text: &str, result: &Value, error: &str) {
    let now = now_f64();
    let pct = if status == "done" { 100.0 } else { -1.0 };
    let _ = conn().execute(
        "UPDATE agent_jobs SET status=?1, engine=?2, progress_text=?3, result_json=?4, error=?5,
             progress_pct=CASE WHEN ?6 >= 0 THEN ?6 ELSE progress_pct END, finished_at=?7, updated_at=?7 WHERE id=?8",
        params![status, engine, text, js(result), error, pct, now, id],
    );
}

/// Legacy helper kept for inline jobs: status + engine + text.
pub fn update_job(id: &str, status: &str, engine: &str, progress: &str) {
    if matches!(status, "done" | "failed" | "interrupted") {
        finish_job(id, status, engine, progress, &json!({}), if status == "failed" { progress } else { "" });
    } else {
        let _ = conn().execute(
            "UPDATE agent_jobs SET status=?1, engine=?2, progress_text=?3, updated_at=?4 WHERE id=?5",
            params![status, engine, progress, now_f64(), id],
        );
    }
}

pub fn list_jobs(limit: usize) -> Vec<JobRecord> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(&format!("SELECT {JOB_COLS} FROM agent_jobs ORDER BY updated_at DESC LIMIT ?1")) else {
        return Vec::new();
    };
    stmt.query_map(params![limit as i64], map_job).map(|r| r.flatten().collect()).unwrap_or_default()
}

pub fn jobs_with_status(status: &str) -> Vec<JobRecord> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(&format!("SELECT {JOB_COLS} FROM agent_jobs WHERE status=?1 ORDER BY created_at ASC")) else {
        return Vec::new();
    };
    stmt.query_map(params![status], map_job).map(|r| r.flatten().collect()).unwrap_or_default()
}

/// Queued + running jobs (the auto-updater never restarts while this is > 0).
pub fn count_active_jobs() -> usize {
    conn()
        .query_row("SELECT COUNT(*) FROM agent_jobs WHERE status IN ('queued','running')", [], |r| r.get::<_, i64>(0))
        .map(|n| n as usize)
        .unwrap_or(0)
}

/// Jobs left `running` by a crash / restart can never finish: mark them interrupted.
pub fn mark_interrupted_jobs_on(conn: &Connection) -> usize {
    let now = now_f64();
    conn.execute(
        "UPDATE agent_jobs SET status='interrupted', error='Interrupted by shutdown/restart — click Retry', finished_at=?1, updated_at=?1 WHERE status='running'",
        params![now],
    )
    .unwrap_or(0)
}

pub fn mark_interrupted_jobs() -> usize {
    mark_interrupted_jobs_on(&conn())
}

pub fn prune_jobs(keep_days: f64) -> usize {
    let cutoff = now_f64() - keep_days * 86_400.0;
    conn()
        .execute("DELETE FROM agent_jobs WHERE status IN ('done','failed','interrupted') AND updated_at < ?1", params![cutoff])
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// VOD Harvester
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VodRecord {
    pub id: String,
    pub channel_slug: String,
    pub title: String,
    pub source_url: String,
    pub source_path: String,
    pub duration_sec: f64,
    pub status: String,
    pub signals: Value,
    pub candidates: Value,
    pub created_at: f64,
    pub updated_at: f64,
}

const VOD_COLS: &str = "id,channel_slug,title,source_url,source_path,duration_sec,status,signals_json,candidates_json,created_at,updated_at";

fn map_vod(r: &rusqlite::Row<'_>) -> rusqlite::Result<VodRecord> {
    Ok(VodRecord {
        id: r.get(0)?,
        channel_slug: r.get(1)?,
        title: r.get(2)?,
        source_url: r.get(3)?,
        source_path: r.get(4)?,
        duration_sec: r.get(5)?,
        status: r.get(6)?,
        signals: pj(&r.get::<_, String>(7)?),
        candidates: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or(json!([])),
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

pub fn upsert_vod(v: &VodRecord) -> Result<(), String> {
    let now = now_f64();
    conn()
        .execute(
            &format!(
                "INSERT INTO vods ({VOD_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                 ON CONFLICT(id) DO UPDATE SET title=excluded.title, source_url=excluded.source_url, source_path=excluded.source_path,
                    duration_sec=excluded.duration_sec, status=excluded.status, signals_json=excluded.signals_json,
                    candidates_json=excluded.candidates_json, updated_at=excluded.updated_at"
            ),
            params![
                v.id,
                v.channel_slug,
                v.title,
                v.source_url,
                v.source_path,
                v.duration_sec,
                v.status,
                js(&v.signals),
                serde_json::to_string(&v.candidates).unwrap_or_else(|_| "[]".into()),
                if v.created_at > 0.0 { v.created_at } else { now },
                now
            ],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn get_vod(id: &str) -> Option<VodRecord> {
    conn()
        .query_row(&format!("SELECT {VOD_COLS} FROM vods WHERE id=?1"), params![id], map_vod)
        .optional()
        .ok()
        .flatten()
}

pub fn list_vods(channel: Option<&str>) -> Vec<VodRecord> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(&format!("SELECT {VOD_COLS} FROM vods ORDER BY created_at DESC LIMIT 200")) else {
        return Vec::new();
    };
    let all: Vec<VodRecord> = stmt.query_map([], map_vod).map(|r| r.flatten().collect()).unwrap_or_default();
    match channel.filter(|c| !c.is_empty()) {
        Some(ch) => all.into_iter().filter(|v| v.channel_slug == ch).collect(),
        None => all,
    }
}

// ---------------------------------------------------------------------------
// Publishing
// ---------------------------------------------------------------------------

pub fn save_package(clip_id: &str, pkg: &Value) -> Result<(), String> {
    conn()
        .execute(
            "INSERT INTO publish_packages (clip_id, package_json, updated_at) VALUES (?1,?2,?3)
             ON CONFLICT(clip_id) DO UPDATE SET package_json=excluded.package_json, updated_at=excluded.updated_at",
            params![clip_id, js(pkg), now_f64()],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn get_package(clip_id: &str) -> Option<Value> {
    conn()
        .query_row("SELECT package_json FROM publish_packages WHERE clip_id=?1", params![clip_id], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .map(|s| pj(&s))
}

pub fn log_publication(clip_id: &str, platform: &str, target: &str, status: &str, response: &Value) {
    let _ = conn().execute(
        "INSERT INTO publications (id, clip_id, platform, target, status, response_json, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![short_id(), clip_id, platform, target, status, js(response), now_f64()],
    );
}

pub fn list_publications(clip_id: &str) -> Vec<Value> {
    let c = conn();
    let Ok(mut stmt) = c.prepare(
        "SELECT id, platform, target, status, response_json, created_at FROM publications WHERE clip_id=?1 ORDER BY created_at DESC LIMIT 50",
    ) else {
        return Vec::new();
    };
    stmt.query_map(params![clip_id], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "platform": r.get::<_, String>(1)?,
            "target": r.get::<_, String>(2)?,
            "status": r.get::<_, String>(3)?,
            "response": pj(&r.get::<_, String>(4)?),
            "created_at": r.get::<_, f64>(5)?
        }))
    })
    .map(|r| r.flatten().collect())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        c
    }

    #[test]
    fn fresh_db_migrates_to_latest() {
        let c = mem();
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        assert!(has_column(&c, "agent_jobs", "progress_pct").unwrap());
        // Re-running is a no-op
        assert_eq!(migrate(&c).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn legacy_v020_db_upgrades_and_backfills_versions() {
        let c = Connection::open_in_memory().unwrap();
        m1_base_schema(&c).unwrap(); // what v0.2.0 created (user_version stays 0)
        c.execute(
            "INSERT INTO clips (id, channel_slug, pipeline, title, created_at, updated_at, version, export_path) VALUES ('C1','ch','vod_clip','t',1,1,3,'/x/C1_v3.mp4')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agent_jobs (id, kind, created_at, updated_at) VALUES ('J1','critique_loop',1,1)",
            [],
        )
        .unwrap();
        assert_eq!(migrate(&c).unwrap(), SCHEMA_VERSION);
        let vers = list_versions_on(&c, "C1");
        assert_eq!(vers.len(), 1);
        assert_eq!(vers[0].version, 3);
        let j = get_job_on(&c, "J1").unwrap();
        assert_eq!(j.status, "running");
        assert_eq!(mark_interrupted_jobs_on(&c), 1);
        assert_eq!(get_job_on(&c, "J1").unwrap().status, "interrupted");
    }

    #[test]
    fn refuses_newer_schema() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA user_version = 999").unwrap();
        assert!(migrate(&c).unwrap_err().contains("newer"));
    }

    #[test]
    fn clip_upsert_roundtrip_and_versions() {
        let c = mem();
        let mut rec = ClipRecord {
            id: "AB-1".into(),
            channel_slug: "ch".into(),
            pipeline: "vod_clip".into(),
            title: "Hello".into(),
            status: "pending".into(),
            version: 1,
            plan: json!({"cuts": [{"start": 0, "end": 5}]}),
            ..Default::default()
        };
        let saved = upsert_clip_on(&c, &rec).unwrap();
        assert!(saved.created_at > 0.0);
        record_version_on(&c, &saved, "initial", "import").unwrap();
        rec.version = 2;
        rec.status = "approved".into();
        let saved2 = upsert_clip_on(&c, &rec).unwrap();
        assert_eq!(saved2.created_at, saved.created_at, "created_at preserved");
        record_version_on(&c, &saved2, "fix", "student").unwrap();
        let got = get_clip_on(&c, "AB-1").unwrap();
        assert_eq!(got.version, 2);
        assert_eq!(got.plan["cuts"][0]["end"], 5);
        let vers = list_versions_on(&c, "AB-1");
        assert_eq!(vers.iter().map(|v| v.version).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn feedback_and_jobs_on_connection() {
        let c = mem();
        let p = json!({});
        log_feedback_on(
            &c,
            &FeedbackEvent {
                clip_id: "X",
                channel_slug: "ch",
                verdict: "APPROVE",
                critique: "ok",
                actor: "human",
                prev_plan: &p,
                new_plan: &p,
                distilled_by: "",
            },
        );
        assert_eq!(all_feedback_on(&c).len(), 1);
        insert_job_on(
            &c,
            &JobRecord { id: "J".into(), kind: "import_render".into(), status: "queued".into(), payload: json!({"a": 1}), ..Default::default() },
        )
        .unwrap();
        let j = get_job_on(&c, "J").unwrap();
        assert_eq!(j.payload["a"], 1);
        assert_eq!(j.status, "queued");
    }
}
