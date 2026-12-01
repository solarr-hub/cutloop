use crate::config::data_dir;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static DB: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let conn = Connection::open(dir.join("cutloop.db")).expect("open sqlite db");
    let _ = conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS clips (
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
    );
    Mutex::new(conn)
});

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub channel_slug: String,
    pub clip_id: String,
    pub status: String,
    pub engine: String,
    pub progress_text: String,
    pub created_at: f64,
    pub updated_at: f64,
}

pub fn init() {
    drop(DB.lock().unwrap());
}

pub fn upsert_clip(rec: &ClipRecord) -> Result<ClipRecord, String> {
    let conn = DB.lock().unwrap();
    let now = now_f64();
    let created: f64 = conn
        .query_row("SELECT created_at FROM clips WHERE id=?1", params![rec.id], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or(now);

    conn.execute(
        "INSERT INTO clips (id, channel_slug, pipeline, title, status, version, source_path,
                            export_path, plan_json, probe_json, vl_report_json, reject_count,
                            created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
         ON CONFLICT(id) DO UPDATE SET
            title=excluded.title,
            status=excluded.status,
            version=excluded.version,
            source_path=excluded.source_path,
            export_path=excluded.export_path,
            plan_json=excluded.plan_json,
            probe_json=excluded.probe_json,
            vl_report_json=excluded.vl_report_json,
            reject_count=excluded.reject_count,
            updated_at=excluded.updated_at",
        params![
            rec.id,
            rec.channel_slug,
            rec.pipeline,
            rec.title,
            rec.status,
            rec.version,
            rec.source_path,
            rec.export_path,
            serde_json::to_string(&rec.plan).unwrap_or_else(|_| "{}".into()),
            serde_json::to_string(&rec.probes).unwrap_or_else(|_| "{}".into()),
            serde_json::to_string(&rec.vl_report).unwrap_or_else(|_| "{}".into()),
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

fn map_clip(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClipRecord> {
    let plan_s: String = row.get(8)?;
    let probe_s: String = row.get(9)?;
    let vl_s: String = row.get(10)?;
    Ok(ClipRecord {
        id: row.get(0)?,
        channel_slug: row.get(1)?,
        pipeline: row.get(2)?,
        title: row.get(3)?,
        status: row.get(4)?,
        version: row.get(5)?,
        source_path: row.get(6)?,
        export_path: row.get(7)?,
        plan: serde_json::from_str(&plan_s).unwrap_or(Value::Object(Default::default())),
        probes: serde_json::from_str(&probe_s).unwrap_or(Value::Object(Default::default())),
        vl_report: serde_json::from_str(&vl_s).unwrap_or(Value::Object(Default::default())),
        reject_count: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

pub fn get_clip(id: &str) -> Option<ClipRecord> {
    let conn = DB.lock().unwrap();
    conn.query_row(
        "SELECT id,channel_slug,pipeline,title,status,version,source_path,export_path,plan_json,probe_json,vl_report_json,reject_count,created_at,updated_at FROM clips WHERE id=?1",
        params![id],
        map_clip,
    )
    .optional()
    .ok()
    .flatten()
}

pub fn list_clips(channel: Option<&str>) -> Vec<ClipRecord> {
    let conn = DB.lock().unwrap();
    let mut out = Vec::new();
    if let Some(ch) = channel.filter(|s| !s.is_empty()) {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id,channel_slug,pipeline,title,status,version,source_path,export_path,plan_json,probe_json,vl_report_json,reject_count,created_at,updated_at FROM clips WHERE channel_slug=?1 ORDER BY updated_at DESC",
        ) {
            if let Ok(rows) = stmt.query_map(params![ch], map_clip) {
                for r in rows.flatten() {
                    out.push(r);
                }
            }
        }
    } else if let Ok(mut stmt) = conn.prepare(
        "SELECT id,channel_slug,pipeline,title,status,version,source_path,export_path,plan_json,probe_json,vl_report_json,reject_count,created_at,updated_at FROM clips ORDER BY updated_at DESC",
    ) {
        if let Ok(rows) = stmt.query_map([], map_clip) {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    }
    out
}

pub fn log_feedback(
    clip_id: &str,
    channel_slug: &str,
    verdict: &str,
    critique: &str,
    actor: &str,
    prev_plan: &Value,
    new_plan: &Value,
    distilled_by: &str,
) {
    let conn = DB.lock().unwrap();
    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let _ = conn.execute(
        "INSERT INTO feedback_events (id,clip_id,channel_slug,verdict,critique,actor,prev_plan_json,new_plan_json,distilled_by,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            id,
            clip_id,
            channel_slug,
            verdict,
            critique,
            actor,
            serde_json::to_string(prev_plan).unwrap_or_else(|_| "{}".into()),
            serde_json::to_string(new_plan).unwrap_or_else(|_| "{}".into()),
            distilled_by,
            now_f64()
        ],
    );
}

pub fn list_feedback(clip_id: &str) -> Vec<FeedbackRecord> {
    let conn = DB.lock().unwrap();
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id,clip_id,channel_slug,verdict,critique,actor,distilled_by,created_at FROM feedback_events WHERE clip_id=?1 ORDER BY created_at DESC LIMIT 30",
    ) {
        if let Ok(rows) = stmt.query_map(params![clip_id], |r| {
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
        }) {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    }
    out
}

pub fn create_job(kind: &str, channel_slug: &str, clip_id: &str, progress: &str) -> String {
    let conn = DB.lock().unwrap();
    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let now = now_f64();
    let _ = conn.execute(
        "INSERT INTO agent_jobs (id,kind,channel_slug,clip_id,status,engine,progress_text,created_at,updated_at)
         VALUES (?1,?2,?3,?4,'running','',?5,?6,?7)",
        params![id, kind, channel_slug, clip_id, progress, now, now],
    );
    id
}

pub fn update_job(id: &str, status: &str, engine: &str, progress: &str) {
    let conn = DB.lock().unwrap();
    let _ = conn.execute(
        "UPDATE agent_jobs SET status=?1, engine=?2, progress_text=?3, updated_at=?4 WHERE id=?5",
        params![status, engine, progress, now_f64(), id],
    );
}

pub fn list_jobs(limit: usize) -> Vec<JobRecord> {
    let conn = DB.lock().unwrap();
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id,kind,channel_slug,clip_id,status,engine,progress_text,created_at,updated_at FROM agent_jobs ORDER BY updated_at DESC LIMIT ?1",
    ) {
        if let Ok(rows) = stmt.query_map(params![limit as i64], |r| {
            Ok(JobRecord {
                id: r.get(0)?,
                kind: r.get(1)?,
                channel_slug: r.get(2)?,
                clip_id: r.get(3)?,
                status: r.get(4)?,
                engine: r.get(5)?,
                progress_text: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        }) {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    }
    out
}
