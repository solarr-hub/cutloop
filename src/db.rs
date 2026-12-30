//! Bundled SQLite WAL store with versioned migrations (`PRAGMA user_version`).

use crate::config::data_dir;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub fn db_path() -> PathBuf {
    match std::env::var("CUTLOOP_DB_PATH") {
        Ok(p) if !p.trim().is_empty() && !crate::config::root_is_pinned() => PathBuf::from(p),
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
const MIGRATIONS: &[Migration] = &[
    m1_base_schema,
    m2_jobs_versions_indexes,
    m3_vods_publishing,
    m4_v1_agents_social_studio,
    m5_workflows_browser_v11,
    m6_board_comfy_advisor,
    m7_swarm_scheduler_kv,
    m8_taste_and_watchlist,
    m9_posting,
    m10_numbers,
    m11_choosing_accounts,
];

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

fn m4_v1_agents_social_studio(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS social_accounts (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             platform TEXT NOT NULL,
             account_name TEXT NOT NULL DEFAULT '',
             external_id TEXT NOT NULL DEFAULT '',
             credentials_enc TEXT NOT NULL DEFAULT '',
             refresh_token_enc TEXT NOT NULL DEFAULT '',
             expires_at REAL NOT NULL DEFAULT 0,
             rate_limit_per_day INTEGER NOT NULL DEFAULT 6,
             posts_today INTEGER NOT NULL DEFAULT 0,
             posts_day_key TEXT NOT NULL DEFAULT '',
             last_post_at REAL NOT NULL DEFAULT 0,
             enabled INTEGER NOT NULL DEFAULT 1,
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_social_channel ON social_accounts(channel_slug, platform);

         CREATE TABLE IF NOT EXISTS publish_schedule (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             channel_slug TEXT NOT NULL,
             account_id TEXT NOT NULL,
             platform TEXT NOT NULL,
             scheduled_for REAL NOT NULL,
             status TEXT NOT NULL DEFAULT 'scheduled',
             attempts INTEGER NOT NULL DEFAULT 0,
             last_error TEXT NOT NULL DEFAULT '',
             remote_post_id TEXT NOT NULL DEFAULT '',
             remote_url TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_pubsched_due ON publish_schedule(status, scheduled_for);

         CREATE TABLE IF NOT EXISTS clip_metrics (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             channel_slug TEXT NOT NULL,
             platform TEXT NOT NULL,
             views INTEGER NOT NULL DEFAULT 0,
             stayed_pct REAL NOT NULL DEFAULT 0,
             avg_view_sec REAL NOT NULL DEFAULT 0,
             likes INTEGER NOT NULL DEFAULT 0,
             shares INTEGER NOT NULL DEFAULT 0,
             comments INTEGER NOT NULL DEFAULT 0,
             variant TEXT NOT NULL DEFAULT 'default',
             source TEXT NOT NULL DEFAULT 'manual',
             recorded_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_metrics_clip ON clip_metrics(clip_id, recorded_at);

         CREATE TABLE IF NOT EXISTS agent_runs (
             id TEXT PRIMARY KEY,
             role TEXT NOT NULL,
             channel_slug TEXT NOT NULL DEFAULT '',
             clip_id TEXT NOT NULL DEFAULT '',
             prompt_summary TEXT NOT NULL DEFAULT '',
             output_json TEXT NOT NULL DEFAULT '{}',
             model TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'done',
             created_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_agent_runs_role ON agent_runs(role, created_at);

         CREATE TABLE IF NOT EXISTS schedules (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL DEFAULT '',
             kind TEXT NOT NULL,
             interval_min INTEGER NOT NULL DEFAULT 1440,
             enabled INTEGER NOT NULL DEFAULT 1,
             last_run_at REAL NOT NULL DEFAULT 0,
             next_run_at REAL NOT NULL DEFAULT 0,
             config_json TEXT NOT NULL DEFAULT '{}',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS remote_workers (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             capabilities_json TEXT NOT NULL DEFAULT '{}',
             last_seen_at REAL NOT NULL,
             status TEXT NOT NULL DEFAULT 'online'
         );

         CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
             kind,
             channel_slug,
             ref_id,
             title,
             body
         );",
    )
}

fn m5_workflows_browser_v11(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS studio_meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         INSERT OR IGNORE INTO studio_meta (key, value) VALUES ('session_epoch', '1');

         CREATE TABLE IF NOT EXISTS one_time_tokens (
             token TEXT PRIMARY KEY,
             file_path TEXT NOT NULL,
             expires_at REAL NOT NULL,
             used INTEGER NOT NULL DEFAULT 0
         );

         CREATE TABLE IF NOT EXISTS clip_ratings (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             channel_slug TEXT NOT NULL,
             version INTEGER NOT NULL DEFAULT 1,
             overall_score REAL NOT NULL,
             grade TEXT NOT NULL,
             dimensions_json TEXT NOT NULL DEFAULT '{}',
             created_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_ratings_clip ON clip_ratings(clip_id, created_at);

         CREATE TABLE IF NOT EXISTS workflow_definitions (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             channel_slug TEXT NOT NULL DEFAULT '',
             trigger_kind TEXT NOT NULL DEFAULT 'ClipApproved',
             cron_expr TEXT NOT NULL DEFAULT '',
             steps_json TEXT NOT NULL DEFAULT '[]',
             driver_chain_json TEXT NOT NULL DEFAULT '[\"chrome_cdp\",\"zernio\",\"official_api\",\"mobile_pack\"]',
             enabled INTEGER NOT NULL DEFAULT 1,
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS workflow_runs (
             id TEXT PRIMARY KEY,
             workflow_id TEXT NOT NULL,
             clip_id TEXT NOT NULL DEFAULT '',
             channel_slug TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'running',
             current_step_idx INTEGER NOT NULL DEFAULT 0,
             context_json TEXT NOT NULL DEFAULT '{}',
             last_error TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_wfrun_status ON workflow_runs(status, updated_at);

         CREATE TABLE IF NOT EXISTS workflow_steps (
             id TEXT PRIMARY KEY,
             run_id TEXT NOT NULL,
             step_idx INTEGER NOT NULL,
             step_kind TEXT NOT NULL,
             status TEXT NOT NULL DEFAULT 'pending',
             input_json TEXT NOT NULL DEFAULT '{}',
             output_json TEXT NOT NULL DEFAULT '{}',
             error TEXT NOT NULL DEFAULT '',
             started_at REAL NOT NULL DEFAULT 0,
             finished_at REAL NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_wfsteps_run ON workflow_steps(run_id, step_idx);

         CREATE TABLE IF NOT EXISTS account_rate_limits (
             account_id TEXT PRIMARY KEY,
             min_spacing_sec INTEGER NOT NULL DEFAULT 1200,
             jitter_sec INTEGER NOT NULL DEFAULT 420,
             daily_cap INTEGER NOT NULL DEFAULT 6,
             posts_today INTEGER NOT NULL DEFAULT 0,
             day_key TEXT NOT NULL DEFAULT '',
             next_allowed_at REAL NOT NULL DEFAULT 0,
             consecutive_cdp_failures INTEGER NOT NULL DEFAULT 0,
             paused_reason TEXT NOT NULL DEFAULT ''
         );

         CREATE TABLE IF NOT EXISTS published_hashes (
             content_hash TEXT NOT NULL,
             account_id TEXT NOT NULL,
             clip_id TEXT NOT NULL,
             platform TEXT NOT NULL,
             published_at REAL NOT NULL,
             PRIMARY KEY (content_hash, account_id)
         );

         CREATE TABLE IF NOT EXISTS clip_fingerprints (
             clip_id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             phash_hex TEXT NOT NULL,
             audio_hash TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS cta_library (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             kind TEXT NOT NULL DEFAULT 'cta',
             text TEXT NOT NULL,
             url TEXT NOT NULL DEFAULT '',
             affiliate_code TEXT NOT NULL DEFAULT '',
             last_used_at REAL NOT NULL DEFAULT 0,
             uses INTEGER NOT NULL DEFAULT 0,
             revenue_est REAL NOT NULL DEFAULT 0,
             enabled INTEGER NOT NULL DEFAULT 1
         );

         CREATE TABLE IF NOT EXISTS competitors (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             handle TEXT NOT NULL,
             platform TEXT NOT NULL DEFAULT 'youtube_shorts',
             avg_views INTEGER NOT NULL DEFAULT 0,
             outlier_threshold REAL NOT NULL DEFAULT 3.0,
             last_scanned_at REAL NOT NULL DEFAULT 0,
             notes_json TEXT NOT NULL DEFAULT '{}'
         );

         CREATE TABLE IF NOT EXISTS voice_avatars (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             name TEXT NOT NULL,
             voice_id TEXT NOT NULL DEFAULT 'af_heart',
             tts_provider TEXT NOT NULL DEFAULT 'kokoro',
             avatar_path TEXT NOT NULL DEFAULT '',
             style_prompt TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS model_benchmarks (
             id TEXT PRIMARY KEY,
             model TEXT NOT NULL,
             base_url TEXT NOT NULL,
             tok_per_sec REAL NOT NULL DEFAULT 0,
             json_valid_pct REAL NOT NULL DEFAULT 0,
             avg_6d_score REAL NOT NULL DEFAULT 0,
             latency_ms REAL NOT NULL DEFAULT 0,
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS stream_monitors (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL,
             platform TEXT NOT NULL DEFAULT 'twitch',
             stream_url TEXT NOT NULL,
             chat_threshold INTEGER NOT NULL DEFAULT 15,
             status TEXT NOT NULL DEFAULT 'idle',
             last_clip_at REAL NOT NULL DEFAULT 0,
             created_at REAL NOT NULL
         );",
    )
}

fn m6_board_comfy_advisor(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS board_messages (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL DEFAULT '',
             author_role TEXT NOT NULL,
             mentions_json TEXT NOT NULL DEFAULT '[]',
             body TEXT NOT NULL,
             pin_id TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_board_msg_time ON board_messages(created_at DESC);

         CREATE TABLE IF NOT EXISTS board_pins (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL DEFAULT '',
             kind TEXT NOT NULL DEFAULT 'note',
             title TEXT NOT NULL,
             subtitle TEXT NOT NULL DEFAULT '',
             x REAL NOT NULL DEFAULT 180,
             y REAL NOT NULL DEFAULT 140,
             color TEXT NOT NULL DEFAULT '#ef4444',
             ref_id TEXT NOT NULL DEFAULT '',
             metadata_json TEXT NOT NULL DEFAULT '{}',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS board_edges (
             id TEXT PRIMARY KEY,
             from_pin_id TEXT NOT NULL,
             to_pin_id TEXT NOT NULL,
             label TEXT NOT NULL DEFAULT '',
             color TEXT NOT NULL DEFAULT '#ef4444',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS generated_media (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL DEFAULT '',
             kind TEXT NOT NULL,
             engine TEXT NOT NULL,
             model TEXT NOT NULL,
             prompt TEXT NOT NULL,
             negative_prompt TEXT NOT NULL DEFAULT '',
             file_path TEXT NOT NULL DEFAULT '',
             width INTEGER NOT NULL DEFAULT 1080,
             height INTEGER NOT NULL DEFAULT 1920,
             duration_sec REAL NOT NULL DEFAULT 0,
             status TEXT NOT NULL DEFAULT 'done',
             workflow_id TEXT NOT NULL DEFAULT '',
             created_at REAL NOT NULL
         );

         CREATE TABLE IF NOT EXISTS graph_advice_runs (
             id TEXT PRIMARY KEY,
             channel_slug TEXT NOT NULL DEFAULT '',
             diagnosis_json TEXT NOT NULL DEFAULT '{}',
             title_changes_json TEXT NOT NULL DEFAULT '[]',
             applied INTEGER NOT NULL DEFAULT 0,
             created_at REAL NOT NULL
         );",
    )
}

fn m7_swarm_scheduler_kv(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS swarm_blueprints (
             id TEXT PRIMARY KEY,
             clip_id TEXT NOT NULL,
             channel_slug TEXT NOT NULL DEFAULT '',
             narrative_arc TEXT NOT NULL DEFAULT 'Setup -> Escalation -> Payoff',
             caption_preset_json TEXT NOT NULL DEFAULT '{}',
             bgm_track TEXT NOT NULL DEFAULT '',
             ducking_lufs REAL NOT NULL DEFAULT -14.0,
             framing_preset TEXT NOT NULL DEFAULT 'dynamic',
             slices_json TEXT NOT NULL DEFAULT '[]',
             created_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_swarm_bp_clip ON swarm_blueprints(clip_id, created_at DESC);

         CREATE TABLE IF NOT EXISTS swarm_runs (
             id TEXT PRIMARY KEY,
             mode TEXT NOT NULL,
             effective_mode TEXT NOT NULL,
             queue_depth INTEGER NOT NULL DEFAULT 1,
             urgent INTEGER NOT NULL DEFAULT 0,
             clip_id TEXT NOT NULL DEFAULT '',
             channel_slug TEXT NOT NULL DEFAULT '',
             blueprint_id TEXT NOT NULL DEFAULT '',
             agent_count INTEGER NOT NULL DEFAULT 1,
             kv_slots_used INTEGER NOT NULL DEFAULT 1,
             status TEXT NOT NULL DEFAULT 'running',
             stitched_json TEXT NOT NULL DEFAULT '{}',
             critic_json TEXT NOT NULL DEFAULT '{}',
             duration_ms INTEGER NOT NULL DEFAULT 0,
             created_at REAL NOT NULL,
             updated_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_swarm_runs_time ON swarm_runs(created_at DESC);

         CREATE TABLE IF NOT EXISTS swarm_slices (
             id TEXT PRIMARY KEY,
             run_id TEXT NOT NULL,
             clip_id TEXT NOT NULL,
             slice_index INTEGER NOT NULL,
             agent_id TEXT NOT NULL,
             start_ms INTEGER NOT NULL,
             end_ms INTEGER NOT NULL,
             context_start_ms INTEGER NOT NULL,
             context_end_ms INTEGER NOT NULL,
             status TEXT NOT NULL DEFAULT 'pending',
             reassigned_count INTEGER NOT NULL DEFAULT 0,
             patch_json TEXT NOT NULL DEFAULT '{}',
             updated_at REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_swarm_slices_run ON swarm_slices(run_id, slice_index);",
    )
}

fn m9_posting(c: &Connection) -> rusqlite::Result<()> {
    add_column(c, "publish_schedule", "options_json", "TEXT NOT NULL DEFAULT '{}'")?;
    add_column(c, "publish_schedule", "next_try", "REAL NOT NULL DEFAULT 0")?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS post_services (id TEXT PRIMARY KEY, secret_enc TEXT NOT NULL, updated_at REAL NOT NULL);")
}

fn m10_numbers(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS tracked (id TEXT PRIMARY KEY, slug TEXT NOT NULL, data_json TEXT NOT NULL, created REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS tracked_videos (
             of TEXT NOT NULL, id TEXT NOT NULL, title TEXT NOT NULL, url TEXT NOT NULL, seconds REAL NOT NULL,
             posted REAL NOT NULL, exact INTEGER NOT NULL, views INTEGER NOT NULL, seen REAL NOT NULL, PRIMARY KEY (of, id)
         );
         CREATE TABLE IF NOT EXISTS tracked_days (of TEXT NOT NULL, day TEXT NOT NULL, views INTEGER NOT NULL, PRIMARY KEY (of, day));
         CREATE TABLE IF NOT EXISTS talk (n INTEGER PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL, who TEXT NOT NULL, words TEXT NOT NULL, at REAL NOT NULL);",
    )
}

/// `auto_post` stays empty until somebody chooses, and then `posting` goes by how many accounts the
/// channel has for that place. Telling the place takes the account's sign-in, which isn't read here.
fn m11_choosing_accounts(c: &Connection) -> rusqlite::Result<()> {
    add_column(c, "social_accounts", "auto_post", "INTEGER")?;
    add_column(c, "social_accounts", "needs_signin", "INTEGER NOT NULL DEFAULT 0")?;
    c.execute_batch("CREATE INDEX IF NOT EXISTS idx_vods_channel ON vods(channel_slug, created_at);")
}

fn m8_taste_and_watchlist(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS moment_judgements (
             vod_id TEXT NOT NULL,
             start_ds INTEGER NOT NULL,
             end_ds INTEGER NOT NULL,
             channel_slug TEXT NOT NULL,
             data_json TEXT NOT NULL,
             created_at REAL NOT NULL,
             PRIMARY KEY (vod_id, start_ds, end_ds)
         );
         CREATE INDEX IF NOT EXISTS idx_judgements_channel ON moment_judgements(channel_slug, created_at);

         CREATE TABLE IF NOT EXISTS watch_state (
             channel_slug TEXT NOT NULL,
             url TEXT NOT NULL,
             last_checked REAL NOT NULL DEFAULT 0,
             last_note TEXT NOT NULL DEFAULT '',
             ok INTEGER NOT NULL DEFAULT 1,
             seen_json TEXT NOT NULL DEFAULT '[]',
             PRIMARY KEY (channel_slug, url)
         );",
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

/// Save a clip. A change that was still rendering when its clip was thrown away saves a newer version,
/// and that doesn't bring the clip back.
pub fn upsert_clip_on(conn: &Connection, rec: &ClipRecord) -> Result<ClipRecord, String> {
    let now = now_f64();
    let created: f64 = conn
        .query_row("SELECT created_at FROM clips WHERE id=?1", params![rec.id], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or(now);
    let status = conn.query_row(
        &format!(
            "INSERT INTO clips ({CLIP_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
             ON CONFLICT(id) DO UPDATE SET
                title=excluded.title, version=excluded.version,
                status=CASE WHEN clips.status='trashed' AND excluded.version > clips.version THEN clips.status ELSE excluded.status END,
                source_path=excluded.source_path, export_path=excluded.export_path,
                plan_json=excluded.plan_json, probe_json=excluded.probe_json,
                vl_report_json=excluded.vl_report_json, reject_count=excluded.reject_count,
                updated_at=excluded.updated_at
             RETURNING status"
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
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())?;
    let mut out = rec.clone();
    out.status = status;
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

/// Jobs that make a new version of a clip.
pub const CLIP_KINDS: &[&str] = &["import_render", "critique", "manual_edit"];
/// What somebody hears when they change a clip that's still being changed.
pub const CLIP_BUSY: &str = "This clip is already being changed. Try again when that's done.";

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

/// Put a job in line, unless it's there already or its clip is still being changed. The look and the
/// insert share one lock, so two requests at once can't both get in.
pub fn queue_job(job: &JobRecord) -> Result<(), String> {
    let c = conn();
    if get_job_on(&c, &job.id).is_some_and(|j| matches!(j.status.as_str(), "queued" | "running")) {
        return Err("Job is already queued or running".into());
    }
    if CLIP_KINDS.contains(&job.kind.as_str()) && clip_job_on(&c, &job.clip_id).is_some() {
        return Err(CLIP_BUSY.into());
    }
    insert_job_on(&c, job)
}

fn clip_job_on(conn: &Connection, clip_id: &str) -> Option<JobRecord> {
    if clip_id.is_empty() {
        return None;
    }
    unfinished_jobs_on(conn).into_iter().find(|j| j.clip_id == clip_id && CLIP_KINDS.contains(&j.kind.as_str()))
}

/// The job that's changing this clip, or waiting to.
pub fn clip_job(clip_id: &str) -> Option<JobRecord> {
    clip_job_on(&conn(), clip_id)
}

fn unfinished_jobs_on(conn: &Connection) -> Vec<JobRecord> {
    conn.prepare(&format!("SELECT {JOB_COLS} FROM agent_jobs WHERE status IN ('queued','running') ORDER BY created_at"))
        .and_then(|mut s| s.query_map([], map_job).map(|rows| rows.flatten().collect()))
        .unwrap_or_default()
}

/// Everything waiting or running, oldest first. Unlike [`list_jobs`] it never leaves one out.
pub fn unfinished_jobs() -> Vec<JobRecord> {
    unfinished_jobs_on(&conn())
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

/// False when the job isn't waiting any more, because it was stopped or somebody else has it.
pub fn mark_job_started(id: &str, worker: &str) -> bool {
    let now = now_f64();
    conn()
        .execute(
            "UPDATE agent_jobs SET status='running', worker=?1, attempts=attempts+1, started_at=?2, updated_at=?2, error='' WHERE id=?3 AND status='queued'",
            params![worker, now, id],
        )
        .is_ok_and(|n| n > 0)
}

/// False when there was nothing left to stop.
pub fn cancel_job(id: &str) -> bool {
    conn()
        .execute(
            "UPDATE agent_jobs SET status='cancelled', progress_text='Stopped', finished_at=?1, updated_at=?1 WHERE id=?2 AND status IN ('queued','running')",
            params![now_f64(), id],
        )
        .is_ok_and(|n| n > 0)
}

/// Let go of the stream a scan didn't finish, saying why. Returns its id, unless another scan has it.
pub fn release_stream(job_id: &str, why: &str) -> Option<String> {
    let c = conn();
    let id: String = c
        .query_row(
            "SELECT v.id FROM vods v WHERE v.status IN ('queued','analyzing')
               AND EXISTS (SELECT 1 FROM agent_jobs j WHERE j.id=?1 AND j.kind IN ('vod_harvest','vod_autopilot') AND instr(j.payload_json, v.id) > 0)
               AND NOT EXISTS (SELECT 1 FROM agent_jobs j WHERE j.id<>?1 AND j.kind IN ('vod_harvest','vod_autopilot') AND j.status IN ('queued','running') AND instr(j.payload_json, v.id) > 0)",
            params![job_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    c.execute(&format!("UPDATE vods SET {SCAN_CUT_SHORT} WHERE id=?3"), params![now_f64(), why, id]).ok()?;
    Some(id)
}

/// Write down which stream a running job is scanning, when it only found out after it started.
/// Not as `vod_id`: a retry would take that for a stream that's already scanned.
pub fn note_job_scanning(id: &str, vod_id: &str) {
    let _ = conn().execute(
        "UPDATE agent_jobs SET payload_json=json_set(CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END, '$.scanning', ?1) WHERE id=?2",
        params![vod_id, id],
    );
}

pub fn update_job_progress(id: &str, pct: f64, text: &str) {
    let _ = conn().execute(
        "UPDATE agent_jobs SET progress_pct=?1, progress_text=?2, updated_at=?3 WHERE id=?4 AND status<>'cancelled'",
        params![pct.clamp(0.0, 100.0), text, now_f64(), id],
    );
}

/// False when the job was stopped first: it stays stopped.
pub fn finish_job(id: &str, status: &str, engine: &str, text: &str, result: &Value, error: &str) -> bool {
    let now = now_f64();
    let pct = if status == "done" { 100.0 } else { -1.0 };
    conn()
        .execute(
            "UPDATE agent_jobs SET status=?1, engine=?2, progress_text=?3, result_json=?4, error=?5,
                 progress_pct=CASE WHEN ?6 >= 0 THEN ?6 ELSE progress_pct END, finished_at=?7, updated_at=?7 WHERE id=?8 AND status<>'cancelled'",
            params![status, engine, text, js(result), error, pct, now, id],
        )
        .is_ok_and(|n| n > 0)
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

/// What a stream becomes when its scan stops halfway (?1 is now, ?2 says why). One with picks from
/// an earlier scan keeps them.
const SCAN_CUT_SHORT: &str = "updated_at=?1,
    signals_json=CASE WHEN candidates_json IN ('[]','null','') THEN json_set(CASE WHEN json_valid(signals_json) THEN signals_json ELSE '{}' END, '$.error', ?2) ELSE signals_json END,
    status=CASE WHEN candidates_json IN ('[]','null','') THEN 'failed' ELSE 'ready' END";

/// Jobs left `running` by a crash / restart can never finish: mark them interrupted.
pub fn mark_interrupted_jobs_on(conn: &Connection) -> usize {
    let now = now_f64();
    // Nor can the streams they were scanning.
    let streams = conn.execute(
        &format!("UPDATE vods SET {SCAN_CUT_SHORT} WHERE status='analyzing' AND EXISTS (SELECT 1 FROM agent_jobs j WHERE j.status='running' AND instr(j.payload_json, vods.id) > 0)"),
        params![now, "CutLoop was closed before this finished."],
    );
    if let Err(e) = streams {
        tracing::warn!("couldn't tidy up unfinished streams: {e}");
    }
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
        .execute("DELETE FROM agent_jobs WHERE status IN ('done','failed','interrupted','cancelled') AND updated_at < ?1", params![cutoff])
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

pub fn delete_vod(id: &str) -> Result<(), String> {
    conn().execute("DELETE FROM vods WHERE id=?1", params![id]).map(|_| ()).map_err(|e| e.to_string())
}

/// A channel's newest streams, or everybody's. Capped, because each row carries its whole scan: ask
/// [`stream_files`] or [`stream_urls`] when none may be missing.
pub fn list_vods(channel: Option<&str>) -> Vec<VodRecord> {
    let c = conn();
    let channel = channel.unwrap_or("");
    let which = if channel.is_empty() { "?1=''" } else { "channel_slug=?1" };
    c.prepare(&format!("SELECT {VOD_COLS} FROM vods WHERE {which} ORDER BY created_at DESC LIMIT 200"))
        .and_then(|mut s| s.query_map(params![channel], map_vod).map(|r| r.flatten().collect()))
        .unwrap_or_default()
}

pub struct StreamFile {
    pub id: String,
    pub channel_slug: String,
    pub title: String,
    pub path: String,
}

/// The video file of every stream in every channel.
pub fn stream_files() -> Vec<StreamFile> {
    conn()
        .prepare("SELECT id,channel_slug,title,source_path FROM vods WHERE source_path<>''")
        .and_then(|mut s| s.query_map([], |r| Ok(StreamFile { id: r.get(0)?, channel_slug: r.get(1)?, title: r.get(2)?, path: r.get(3)? })).map(|r| r.flatten().collect()))
        .unwrap_or_default()
}

/// The link of every stream this channel has.
pub fn stream_urls(channel: &str) -> Vec<String> {
    conn()
        .prepare("SELECT source_url FROM vods WHERE channel_slug=?1 AND source_url<>''")
        .and_then(|mut s| s.query_map(params![channel], |r| r.get(0)).map(|r| r.flatten().collect()))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Taste judgements & watchlist state
// ---------------------------------------------------------------------------

fn deciseconds(t: f64) -> i64 {
    (t * 10.0).round() as i64
}

pub fn save_judgement(j: &crate::taste::Judgement) -> Result<(), String> {
    let data = serde_json::to_string(j).map_err(|e| e.to_string())?;
    conn()
        .execute(
            "INSERT INTO moment_judgements (vod_id,start_ds,end_ds,channel_slug,data_json,created_at) VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(vod_id,start_ds,end_ds) DO UPDATE SET data_json=excluded.data_json, channel_slug=excluded.channel_slug",
            params![j.vod_id, deciseconds(j.start), deciseconds(j.end), j.channel_slug, data, now_f64()],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn delete_judgement(vod_id: &str, start: f64, end: f64) -> Result<bool, String> {
    conn()
        .execute("DELETE FROM moment_judgements WHERE vod_id=?1 AND start_ds=?2 AND end_ds=?3", params![vod_id, deciseconds(start), deciseconds(end)])
        .map(|n| n > 0)
        .map_err(|e| e.to_string())
}

pub fn clear_judgements(channel: &str) -> Result<usize, String> {
    conn().execute("DELETE FROM moment_judgements WHERE channel_slug=?1", params![channel]).map_err(|e| e.to_string())
}

/// Every judgement of a channel, oldest first.
pub fn list_judgements(channel: &str) -> Vec<crate::taste::Judgement> {
    conn()
        .prepare("SELECT data_json,created_at FROM moment_judgements WHERE channel_slug=?1 ORDER BY created_at")
        .and_then(|mut s| s.query_map(params![channel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).map(|rows| rows.flatten().collect::<Vec<_>>()))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(d, t)| serde_json::from_str::<crate::taste::Judgement>(&d).ok().map(|j| crate::taste::Judgement { created_at: t, ..j }))
        .collect()
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WatchState {
    pub channel_slug: String,
    pub url: String,
    pub last_checked: f64,
    pub last_note: String,
    pub ok: bool,
    /// Video URLs already picked up from this creator.
    pub seen: Vec<String>,
}

pub fn get_watch_state(channel: &str, url: &str) -> Option<WatchState> {
    conn()
        .query_row("SELECT last_checked,last_note,ok,seen_json FROM watch_state WHERE channel_slug=?1 AND url=?2", params![channel, url], |r| {
            Ok(WatchState {
                channel_slug: channel.into(),
                url: url.into(),
                last_checked: r.get(0)?,
                last_note: r.get(1)?,
                ok: r.get::<_, i64>(2)? != 0,
                seen: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
            })
        })
        .optional()
        .ok()
        .flatten()
}

pub fn save_watch_state(w: &WatchState) -> Result<(), String> {
    conn()
        .execute(
            "INSERT INTO watch_state (channel_slug,url,last_checked,last_note,ok,seen_json) VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(channel_slug,url) DO UPDATE SET last_checked=excluded.last_checked, last_note=excluded.last_note, ok=excluded.ok, seen_json=excluded.seen_json",
            params![w.channel_slug, w.url, w.last_checked, w.last_note, w.ok as i64, serde_json::to_string(&w.seen).unwrap_or_else(|_| "[]".into())],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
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

// ---------------------------------------------------------------------------
// v1.0 Tables: Social Accounts, Auto-Post Schedule, Clip Metrics, Agents, FTS5, Schedules, Workers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SocialAccount {
    pub id: String,
    pub channel_slug: String,
    pub platform: String,
    pub account_name: String,
    pub external_id: String,
    #[serde(skip_serializing)]
    pub credentials_enc: String,
    #[serde(skip_serializing)]
    pub refresh_token_enc: String,
    pub expires_at: f64,
    pub rate_limit_per_day: i64,
    pub posts_today: i64,
    pub posts_day_key: String,
    pub last_post_at: f64,
    pub enabled: bool,
    pub created_at: f64,
    pub updated_at: f64,
}

pub fn upsert_social_account(acc: &SocialAccount) -> Result<SocialAccount, String> {
    let c = conn();
    let now = now_f64();
    let id = if acc.id.is_empty() { short_id() } else { acc.id.clone() };
    let created = if acc.created_at > 0.0 { acc.created_at } else { now };
    c.execute(
        "INSERT INTO social_accounts
         (id,channel_slug,platform,account_name,external_id,credentials_enc,refresh_token_enc,expires_at,rate_limit_per_day,posts_today,posts_day_key,last_post_at,enabled,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
         ON CONFLICT(id) DO UPDATE SET
           channel_slug=excluded.channel_slug, platform=excluded.platform, account_name=excluded.account_name,
           external_id=excluded.external_id, credentials_enc=excluded.credentials_enc, refresh_token_enc=excluded.refresh_token_enc,
           expires_at=excluded.expires_at, rate_limit_per_day=excluded.rate_limit_per_day, posts_today=excluded.posts_today,
           posts_day_key=excluded.posts_day_key, last_post_at=excluded.last_post_at, enabled=excluded.enabled, updated_at=excluded.updated_at,
           auto_post=CASE WHEN channel_slug=excluded.channel_slug THEN auto_post END",
        params![
            id, acc.channel_slug, acc.platform, acc.account_name, acc.external_id,
            acc.credentials_enc, acc.refresh_token_enc, acc.expires_at, acc.rate_limit_per_day,
            acc.posts_today, acc.posts_day_key, acc.last_post_at, i64::from(acc.enabled), created, now
        ],
    )
    .map_err(|e| e.to_string())?;
    signed_in_on(&c, "id", &id);
    let mut out = acc.clone();
    out.id = id;
    out.created_at = created;
    out.updated_at = now;
    Ok(out)
}

fn row_to_social(r: &rusqlite::Row<'_>) -> rusqlite::Result<SocialAccount> {
    Ok(SocialAccount {
        id: r.get(0)?,
        channel_slug: r.get(1)?,
        platform: r.get(2)?,
        account_name: r.get(3)?,
        external_id: r.get(4)?,
        credentials_enc: r.get(5)?,
        refresh_token_enc: r.get(6)?,
        expires_at: r.get(7)?,
        rate_limit_per_day: r.get(8)?,
        posts_today: r.get(9)?,
        posts_day_key: r.get(10)?,
        last_post_at: r.get(11)?,
        enabled: r.get::<_, i64>(12)? != 0,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

pub fn list_social_accounts(channel: Option<&str>) -> Vec<SocialAccount> {
    let c = conn();
    let cols = "id,channel_slug,platform,account_name,external_id,credentials_enc,refresh_token_enc,expires_at,rate_limit_per_day,posts_today,posts_day_key,last_post_at,enabled,created_at,updated_at";
    match channel {
        Some(ch) if !ch.is_empty() => c
            .prepare(&format!("SELECT {cols} FROM social_accounts WHERE channel_slug=?1 ORDER BY created_at DESC"))
            .and_then(|mut s| s.query_map(params![ch], row_to_social).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare(&format!("SELECT {cols} FROM social_accounts ORDER BY created_at DESC"))
            .and_then(|mut s| s.query_map([], row_to_social).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn get_social_account(id: &str) -> Option<SocialAccount> {
    let c = conn();
    let cols = "id,channel_slug,platform,account_name,external_id,credentials_enc,refresh_token_enc,expires_at,rate_limit_per_day,posts_today,posts_day_key,last_post_at,enabled,created_at,updated_at";
    c.query_row(&format!("SELECT {cols} FROM social_accounts WHERE id=?1"), params![id], row_to_social).optional().ok().flatten()
}

/// What CutLoop keeps about an account next to its sign-in. Saving the account again leaves
/// `auto_post` as it was.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AccountFlags {
    /// Do clips go there by themselves? `None` until somebody chooses.
    pub auto_post: Option<bool>,
    /// The service turned the sign-in down, so everything for this account waits.
    pub needs_signin: bool,
}

/// By account id, for every channel.
pub fn account_flags() -> HashMap<String, AccountFlags> {
    let c = conn();
    c.prepare("SELECT id,auto_post,needs_signin FROM social_accounts")
        .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, AccountFlags { auto_post: r.get(1)?, needs_signin: r.get(2)? }))).map(|rows| rows.flatten().collect()))
        .unwrap_or_default()
}

pub fn set_auto_post(id: &str, on: bool) -> Result<(), String> {
    conn().execute("UPDATE social_accounts SET auto_post=?2 WHERE id=?1", params![id, on]).map(|_| ()).map_err(|e| e.to_string())
}

pub fn set_needs_signin(id: &str) {
    let _ = conn().execute("UPDATE social_accounts SET needs_signin=1 WHERE id=?1", params![id]);
}

/// Signed in to a service again: what waited for that carries on, on every channel.
pub fn signed_in(platform: &str) {
    signed_in_on(&conn(), "platform", platform);
}

fn signed_in_on(c: &Connection, column: &str, value: &str) {
    let held = format!("account_id IN (SELECT id FROM social_accounts WHERE needs_signin=1 AND {column}=?1)");
    // Now, not 0: a post that was waiting for a spot past its time would look late otherwise.
    let _ = c.execute(&format!("UPDATE publish_schedule SET next_try=MIN(next_try,?2), last_error='' WHERE status='scheduled' AND {held}"), params![value, now_f64()]);
    let _ = c.execute(&format!("UPDATE social_accounts SET needs_signin=0 WHERE needs_signin=1 AND {column}=?1"), params![value]);
}

pub fn delete_social_account(id: &str) -> bool {
    conn().execute("DELETE FROM social_accounts WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
}

pub fn record_social_post(id: &str, day_key: &str) {
    let c = conn();
    let now = now_f64();
    let _ = c.execute(
        "UPDATE social_accounts SET posts_today = CASE WHEN posts_day_key=?2 THEN posts_today + 1 ELSE 1 END, posts_day_key=?2, last_post_at=?3, updated_at=?3 WHERE id=?1",
        params![id, day_key, now],
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledPost {
    pub id: String,
    pub clip_id: String,
    pub channel_slug: String,
    pub account_id: String,
    pub platform: String,
    pub scheduled_for: f64,
    pub status: String,
    pub attempts: i64,
    pub last_error: String,
    pub remote_post_id: String,
    pub remote_url: String,
    pub created_at: f64,
    pub updated_at: f64,
    /// Words and choices for this one post (title, caption, who can see it).
    #[serde(default)]
    pub options: Value,
    /// Don't try again before this time. The time the person picked stays in `scheduled_for`.
    #[serde(default)]
    pub next_try: f64,
}

pub fn create_scheduled_post(clip_id: &str, channel_slug: &str, account_id: &str, platform: &str, scheduled_for: f64) -> Result<ScheduledPost, String> {
    create_scheduled_post_with(clip_id, channel_slug, account_id, platform, scheduled_for, &serde_json::json!({}))
}

/// Saves the choices together with the post, so the queue never sees one without the other.
pub fn create_scheduled_post_with(clip_id: &str, channel_slug: &str, account_id: &str, platform: &str, scheduled_for: f64, options: &Value) -> Result<ScheduledPost, String> {
    let c = conn();
    let id = short_id();
    let now = now_f64();
    c.execute(
        "INSERT INTO publish_schedule (id,clip_id,channel_slug,account_id,platform,scheduled_for,status,attempts,last_error,remote_post_id,remote_url,created_at,updated_at,options_json)
         VALUES (?1,?2,?3,?4,?5,?6,'scheduled',0,'','','',?7,?7,?8)",
        params![id, clip_id, channel_slug, account_id, platform, scheduled_for, now, options.to_string()],
    )
    .map_err(|e| e.to_string())?;
    Ok(ScheduledPost {
        id,
        clip_id: clip_id.into(),
        channel_slug: channel_slug.into(),
        account_id: account_id.into(),
        platform: platform.into(),
        scheduled_for,
        status: "scheduled".into(),
        attempts: 0,
        last_error: String::new(),
        remote_post_id: String::new(),
        remote_url: String::new(),
        created_at: now,
        updated_at: now,
        options: options.clone(),
        next_try: 0.0,
    })
}

fn row_to_sched_post(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduledPost> {
    Ok(ScheduledPost {
        id: r.get(0)?,
        clip_id: r.get(1)?,
        channel_slug: r.get(2)?,
        account_id: r.get(3)?,
        platform: r.get(4)?,
        scheduled_for: r.get(5)?,
        status: r.get(6)?,
        attempts: r.get(7)?,
        last_error: r.get(8)?,
        remote_post_id: r.get(9)?,
        remote_url: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        options: serde_json::from_str(&r.get::<_, String>(13)?).unwrap_or(Value::Null),
        next_try: r.get(14)?,
    })
}

pub fn list_scheduled_posts(channel: Option<&str>, limit: usize) -> Vec<ScheduledPost> {
    let c = conn();
    let cols = "id,clip_id,channel_slug,account_id,platform,scheduled_for,status,attempts,last_error,remote_post_id,remote_url,created_at,updated_at,options_json,next_try";
    match channel {
        Some(ch) if !ch.is_empty() => c
            .prepare(&format!("SELECT {cols} FROM publish_schedule WHERE channel_slug=?1 ORDER BY scheduled_for ASC LIMIT ?2"))
            .and_then(|mut s| s.query_map(params![ch, limit as i64], row_to_sched_post).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare(&format!("SELECT {cols} FROM publish_schedule ORDER BY scheduled_for ASC LIMIT ?1"))
            .and_then(|mut s| s.query_map(params![limit as i64], row_to_sched_post).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

// ---------------------------------------------------------------------------
// The Numbers page
// ---------------------------------------------------------------------------

use crate::stats::{Row as StatRow, Tracked};

pub fn save_tracked(t: &Tracked) -> Result<(), String> {
    let j = serde_json::to_string(t).map_err(|e| e.to_string())?;
    conn()
        .execute("INSERT INTO tracked (id, slug, data_json, created) VALUES (?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET slug=?2, data_json=?3", params![t.id, t.slug, j, t.created])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn list_tracked(slug: Option<&str>) -> Vec<Tracked> {
    let c = conn();
    c.prepare("SELECT data_json FROM tracked WHERE ?1 IS NULL OR slug=?1 ORDER BY created")
        .and_then(|mut s| s.query_map(params![slug], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect()))
        .unwrap_or_default()
}

pub fn get_tracked(id: &str) -> Option<Tracked> {
    list_tracked(None).into_iter().find(|t| t.id == id)
}

pub fn drop_tracked(id: &str) -> bool {
    let c = conn();
    let _ = c.execute("DELETE FROM tracked_videos WHERE of=?1", params![id]);
    let _ = c.execute("DELETE FROM tracked_days WHERE of=?1", params![id]);
    c.execute("DELETE FROM tracked WHERE id=?1", params![id]).is_ok_and(|n| n > 0)
}

/// An exact date, once known, is never replaced by a rough one.
pub fn save_tracked_rows(of: &str, rows: &[StatRow], now: f64) -> Result<(), String> {
    let mut c = conn();
    let tx = c.transaction().map_err(|e| e.to_string())?;
    for r in rows {
        tx.execute(
            "INSERT INTO tracked_videos (of,id,title,url,seconds,posted,exact,views,seen) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(of,id) DO UPDATE SET title=?3, url=?4, seconds=?5, views=?8, seen=?9,
                 posted=CASE WHEN exact=1 AND ?7=0 THEN posted ELSE ?6 END, exact=MAX(exact, ?7)",
            params![of, r.id, r.title, r.url, r.seconds, r.posted, r.exact as i64, r.views, now],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

/// Newest first.
pub fn tracked_rows(of: &str) -> Vec<StatRow> {
    let c = conn();
    c.prepare("SELECT id,title,url,seconds,posted,exact,views FROM tracked_videos WHERE of=?1 ORDER BY posted DESC")
        .and_then(|mut s| {
            s.query_map(params![of], |r| Ok(StatRow { id: r.get(0)?, title: r.get(1)?, url: r.get(2)?, seconds: r.get(3)?, posted: r.get(4)?, exact: r.get::<_, i64>(5)? != 0, views: r.get(6)? })).map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

pub fn keep_day(of: &str, day: &str) -> Result<(), String> {
    conn()
        .execute("INSERT INTO tracked_days (of,day,views) SELECT ?1,?2,COALESCE(SUM(views),0) FROM tracked_videos WHERE of=?1 ON CONFLICT(of,day) DO UPDATE SET views=excluded.views", params![of, day])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn tracked_days(of: &str) -> Vec<(String, i64)> {
    let c = conn();
    c.prepare("SELECT day,views FROM tracked_days WHERE of=?1 ORDER BY day").and_then(|mut s| s.query_map(params![of], |r| Ok((r.get(0)?, r.get(1)?))).map(|rows| rows.flatten().collect())).unwrap_or_default()
}

pub fn add_talk(slug: &str, who: &str, words: &str) -> Result<(), String> {
    conn().execute("INSERT INTO talk (slug,who,words,at) VALUES (?1,?2,?3,?4)", params![slug, who, words, now_f64()]).map(|_| ()).map_err(|e| e.to_string())
}

/// The latest lines, oldest first.
pub fn list_talk(slug: &str, most: usize) -> Vec<Value> {
    let c = conn();
    let mut v: Vec<Value> = c
        .prepare("SELECT who,words,at FROM talk WHERE slug=?1 ORDER BY n DESC LIMIT ?2")
        .and_then(|mut s| s.query_map(params![slug, most as i64], |r| Ok(serde_json::json!({"who": r.get::<_, String>(0)?, "words": r.get::<_, String>(1)?, "at": r.get::<_, f64>(2)?}))).map(|rows| rows.flatten().collect()))
        .unwrap_or_default();
    v.reverse();
    v
}

/// Posts in one of these states, soonest first.
pub fn scheduled_posts_in(states: &[&str]) -> Vec<ScheduledPost> {
    list_scheduled_posts(None, i64::MAX as usize).into_iter().filter(|p| states.contains(&p.status.as_str())).collect()
}

pub fn get_scheduled_post(id: &str) -> Option<ScheduledPost> {
    let c = conn();
    let cols = "id,clip_id,channel_slug,account_id,platform,scheduled_for,status,attempts,last_error,remote_post_id,remote_url,created_at,updated_at,options_json,next_try";
    c.query_row(&format!("SELECT {cols} FROM publish_schedule WHERE id=?1"), params![id], row_to_sched_post).optional().ok().flatten()
}

pub fn set_post_options(id: &str, options: &Value) {
    let _ = conn().execute("UPDATE publish_schedule SET options_json=?2 WHERE id=?1", params![id, options.to_string()]);
}

pub fn set_post_url(id: &str, url: &str) {
    let _ = conn().execute("UPDATE publish_schedule SET remote_url=?2 WHERE id=?1", params![id, url]);
}

pub fn set_post_next_try(id: &str, at: f64) {
    let _ = conn().execute("UPDATE publish_schedule SET next_try=?2 WHERE id=?1", params![id, at]);
}

/// Sign-in details of a posting service, stored encrypted.
pub fn post_service(id: &str) -> Option<Value> {
    let enc: String = conn().query_row("SELECT secret_enc FROM post_services WHERE id=?1", params![id], |r| r.get(0)).optional().ok().flatten()?;
    serde_json::from_str(&crate::auth::decrypt_secret(&enc).ok()?).ok()
}

pub fn set_post_service(id: &str, v: Option<&Value>) -> Result<(), String> {
    let c = conn();
    match v {
        Some(v) => c.execute("INSERT INTO post_services (id,secret_enc,updated_at) VALUES (?1,?2,?3) ON CONFLICT(id) DO UPDATE SET secret_enc=?2, updated_at=?3", params![id, crate::auth::encrypt_secret(&v.to_string()), now_f64()]),
        None => c.execute("DELETE FROM post_services WHERE id=?1", params![id]),
    }
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn update_scheduled_post(id: &str, status: &str, attempts: i64, last_error: &str, remote_post_id: &str, remote_url: &str, next_scheduled_for: Option<f64>) {
    let c = conn();
    let now = now_f64();
    if let Some(next_at) = next_scheduled_for {
        let _ = c.execute(
            "UPDATE publish_schedule SET status=?2, attempts=?3, last_error=?4, remote_post_id=?5, remote_url=?6, scheduled_for=?7, updated_at=?8 WHERE id=?1",
            params![id, status, attempts, last_error, remote_post_id, remote_url, next_at, now],
        );
    } else {
        let _ = c.execute(
            "UPDATE publish_schedule SET status=?2, attempts=?3, last_error=?4, remote_post_id=?5, remote_url=?6, updated_at=?7 WHERE id=?1",
            params![id, status, attempts, last_error, remote_post_id, remote_url, now],
        );
    }
}

/// Move a waiting post on to `status`. False when it isn't waiting any more or that couldn't be saved,
/// and then it must not be sent.
pub fn claim_post(id: &str, status: &str, attempts: i64) -> bool {
    conn()
        .execute(
            "UPDATE publish_schedule SET status=?2, attempts=?3, last_error='', remote_post_id='', remote_url='', updated_at=?4 WHERE id=?1 AND status='scheduled'",
            params![id, status, attempts, now_f64()],
        )
        .is_ok_and(|n| n == 1)
}

/// Does this account already have this clip, lined up, out, or maybe out? A failed post counts when
/// its note says to look before trying again, because that one may be out too.
pub fn has_live_post(clip_id: &str, account_id: &str) -> bool {
    has_live_post_on(&conn(), clip_id, account_id)
}

fn has_live_post_on(c: &Connection, clip_id: &str, account_id: &str) -> bool {
    c.query_row(
        "SELECT 1 FROM publish_schedule WHERE clip_id=?1 AND account_id=?2 AND (status IN ('scheduled','posting','handed','ready','posted','unknown') OR (status='failed' AND last_error LIKE '%before you try again%')) LIMIT 1",
        params![clip_id, account_id],
        |_| Ok(()),
    )
    .is_ok()
}

pub fn delete_scheduled_post(id: &str) -> bool {
    conn().execute("DELETE FROM publish_schedule WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
}

/// Delete a post only if it's still in the state it was last seen in.
pub fn delete_post_if(id: &str, status: &str) -> bool {
    conn().execute("DELETE FROM publish_schedule WHERE id=?1 AND status=?2", params![id, status]).is_ok_and(|n| n > 0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipMetric {
    pub id: String,
    pub clip_id: String,
    pub channel_slug: String,
    pub platform: String,
    pub views: i64,
    pub stayed_pct: f64,
    pub avg_view_sec: f64,
    pub likes: i64,
    pub shares: i64,
    pub comments: i64,
    pub variant: String,
    pub source: String,
    pub recorded_at: f64,
}

pub fn record_clip_metric(m: &ClipMetric) -> Result<ClipMetric, String> {
    let c = conn();
    let id = if m.id.is_empty() { short_id() } else { m.id.clone() };
    let now = if m.recorded_at > 0.0 { m.recorded_at } else { now_f64() };
    c.execute(
        "INSERT INTO clip_metrics (id,clip_id,channel_slug,platform,views,stayed_pct,avg_view_sec,likes,shares,comments,variant,source,recorded_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![id, m.clip_id, m.channel_slug, m.platform, m.views, m.stayed_pct, m.avg_view_sec, m.likes, m.shares, m.comments, m.variant, m.source, now],
    )
    .map_err(|e| e.to_string())?;
    let mut out = m.clone();
    out.id = id;
    out.recorded_at = now;
    Ok(out)
}

pub fn list_clip_metrics(clip_id: Option<&str>, channel_slug: Option<&str>, limit: usize) -> Vec<ClipMetric> {
    let c = conn();
    let cols = "id,clip_id,channel_slug,platform,views,stayed_pct,avg_view_sec,likes,shares,comments,variant,source,recorded_at";
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ClipMetric> {
        Ok(ClipMetric {
            id: r.get(0)?,
            clip_id: r.get(1)?,
            channel_slug: r.get(2)?,
            platform: r.get(3)?,
            views: r.get(4)?,
            stayed_pct: r.get(5)?,
            avg_view_sec: r.get(6)?,
            likes: r.get(7)?,
            shares: r.get(8)?,
            comments: r.get(9)?,
            variant: r.get(10)?,
            source: r.get(11)?,
            recorded_at: r.get(12)?,
        })
    };
    if let Some(cid) = clip_id {
        c.prepare(&format!("SELECT {cols} FROM clip_metrics WHERE clip_id=?1 ORDER BY recorded_at DESC LIMIT ?2"))
            .and_then(|mut s| s.query_map(params![cid, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default()
    } else if let Some(ch) = channel_slug {
        c.prepare(&format!("SELECT {cols} FROM clip_metrics WHERE channel_slug=?1 ORDER BY recorded_at DESC LIMIT ?2"))
            .and_then(|mut s| s.query_map(params![ch, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default()
    } else {
        c.prepare(&format!("SELECT {cols} FROM clip_metrics ORDER BY recorded_at DESC LIMIT ?1"))
            .and_then(|mut s| s.query_map(params![limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default()
    }
}

pub fn log_agent_run(role: &str, channel_slug: &str, clip_id: &str, prompt_summary: &str, output: &Value, model: &str, status: &str) -> String {
    let c = conn();
    let id = short_id();
    let now = now_f64();
    let _ = c.execute(
        "INSERT INTO agent_runs (id,role,channel_slug,clip_id,prompt_summary,output_json,model,status,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![id, role, channel_slug, clip_id, prompt_summary, output.to_string(), model, status, now],
    );
    let _ = c.execute(
        "INSERT INTO memory_fts (kind,channel_slug,ref_id,title,body) VALUES (?1,?2,?3,?4,?5)",
        params![format!("agent:{role}"), channel_slug, id, prompt_summary, output.to_string()],
    );
    id
}

pub fn list_agent_runs(role: Option<&str>, limit: usize) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "role": r.get::<_, String>(1)?,
            "channel_slug": r.get::<_, String>(2)?,
            "clip_id": r.get::<_, String>(3)?,
            "prompt_summary": r.get::<_, String>(4)?,
            "output": pj(&r.get::<_, String>(5)?),
            "model": r.get::<_, String>(6)?,
            "status": r.get::<_, String>(7)?,
            "created_at": r.get::<_, f64>(8)?
        }))
    };
    match role {
        Some(r) if !r.is_empty() => c
            .prepare("SELECT id,role,channel_slug,clip_id,prompt_summary,output_json,model,status,created_at FROM agent_runs WHERE role=?1 ORDER BY created_at DESC LIMIT ?2")
            .and_then(|mut s| s.query_map(params![r, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,role,channel_slug,clip_id,prompt_summary,output_json,model,status,created_at FROM agent_runs ORDER BY created_at DESC LIMIT ?1")
            .and_then(|mut s| s.query_map(params![limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

/// Index arbitrary note/critique/skill into SQLite FTS5 cross-session memory recall.
pub fn index_memory_fts(kind: &str, channel_slug: &str, ref_id: &str, title: &str, body: &str) {
    let c = conn();
    let _ = c.execute(
        "INSERT INTO memory_fts (kind,channel_slug,ref_id,title,body) VALUES (?1,?2,?3,?4,?5)",
        params![kind, channel_slug, ref_id, title, body],
    );
}

/// Full-text search across past agent runs, critiques, titles, scripts, and skills.
pub fn search_memory_fts(query: &str, channel_slug: Option<&str>, limit: usize) -> Vec<Value> {
    let clean: String = query
        .split_whitespace()
        .map(|t| t.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect::<String>())
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" OR ");
    if clean.is_empty() {
        return Vec::new();
    }
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "kind": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "ref_id": r.get::<_, String>(2)?,
            "title": r.get::<_, String>(3)?,
            "snippet": r.get::<_, String>(4)?
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT kind,channel_slug,ref_id,title,substr(body,1,240) FROM memory_fts WHERE memory_fts MATCH ?1 AND channel_slug=?2 ORDER BY rank LIMIT ?3")
            .and_then(|mut s| s.query_map(params![clean, ch, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT kind,channel_slug,ref_id,title,substr(body,1,240) FROM memory_fts WHERE memory_fts MATCH ?1 ORDER BY rank LIMIT ?2")
            .and_then(|mut s| s.query_map(params![clean, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleItem {
    pub id: String,
    pub channel_slug: String,
    pub kind: String,
    pub interval_min: i64,
    pub enabled: bool,
    pub last_run_at: f64,
    pub next_run_at: f64,
    pub config: Value,
    pub created_at: f64,
}

pub fn upsert_schedule(item: &ScheduleItem) -> Result<ScheduleItem, String> {
    let c = conn();
    let now = now_f64();
    let id = if item.id.is_empty() { short_id() } else { item.id.clone() };
    let created = if item.created_at > 0.0 { item.created_at } else { now };
    let next = if item.next_run_at > 0.0 { item.next_run_at } else { now + (item.interval_min.max(5) as f64) * 60.0 };
    c.execute(
        "INSERT INTO schedules (id,channel_slug,kind,interval_min,enabled,last_run_at,next_run_at,config_json,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(id) DO UPDATE SET
           channel_slug=excluded.channel_slug, kind=excluded.kind, interval_min=excluded.interval_min,
           enabled=excluded.enabled, last_run_at=excluded.last_run_at, next_run_at=excluded.next_run_at, config_json=excluded.config_json",
        params![id, item.channel_slug, item.kind, item.interval_min.max(5), i64::from(item.enabled), item.last_run_at, next, item.config.to_string(), created],
    )
    .map_err(|e| e.to_string())?;
    let mut out = item.clone();
    out.id = id;
    out.created_at = created;
    out.next_run_at = next;
    Ok(out)
}

pub fn list_schedules() -> Vec<ScheduleItem> {
    let c = conn();
    c.prepare("SELECT id,channel_slug,kind,interval_min,enabled,last_run_at,next_run_at,config_json,created_at FROM schedules ORDER BY created_at DESC")
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(ScheduleItem {
                    id: r.get(0)?,
                    channel_slug: r.get(1)?,
                    kind: r.get(2)?,
                    interval_min: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                    last_run_at: r.get(5)?,
                    next_run_at: r.get(6)?,
                    config: pj(&r.get::<_, String>(7)?),
                    created_at: r.get(8)?,
                })
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

pub fn delete_schedule(id: &str) -> bool {
    conn().execute("DELETE FROM schedules WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
}

pub fn upsert_remote_worker(id: &str, name: &str, capabilities: &Value, status: &str) {
    let c = conn();
    let now = now_f64();
    let _ = c.execute(
        "INSERT INTO remote_workers (id,name,capabilities_json,last_seen_at,status) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, capabilities_json=excluded.capabilities_json, last_seen_at=excluded.last_seen_at, status=excluded.status",
        params![id, name, capabilities.to_string(), now, status],
    );
}

pub fn list_remote_workers() -> Vec<Value> {
    let c = conn();
    let now = now_f64();
    c.prepare("SELECT id,name,capabilities_json,last_seen_at,status FROM remote_workers ORDER BY last_seen_at DESC")
        .and_then(|mut s| {
            s.query_map([], |r| {
                let last: f64 = r.get(3)?;
                let st: String = r.get(4)?;
                let live = if now - last < 90.0 { st } else { "offline".into() };
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "capabilities": pj(&r.get::<_, String>(2)?),
                    "last_seen_at": last,
                    "status": live
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Phase 8 & v1.1 Helpers: Session Epoch, One-Time Tokens, Ratings, Workflows, Rate Limits, Next-10
// ---------------------------------------------------------------------------

pub fn get_session_epoch() -> u64 {
    conn()
        .query_row("SELECT value FROM studio_meta WHERE key='session_epoch'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1)
}

pub fn bump_session_epoch() -> u64 {
    let next = get_session_epoch().saturating_add(1);
    let _ = conn().execute(
        "INSERT INTO studio_meta (key,value) VALUES ('session_epoch', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![next.to_string()],
    );
    next
}

pub fn mint_one_time_token(file_path: &str, ttl_sec: f64) -> String {
    let tok = format!("{}{}", short_id(), short_id());
    let exp = now_f64() + ttl_sec.max(60.0);
    let _ = conn().execute(
        "INSERT INTO one_time_tokens (token,file_path,expires_at,used) VALUES (?1,?2,?3,0)",
        params![tok, file_path, exp],
    );
    tok
}

/// Seconds a claimed one-time link keeps working (platform fetchers retry / send HEAD first).
pub const ONE_TIME_GRACE_SEC: i64 = 120;

/// Atomically claim a single-use media token. The first fetch stamps `used` with the claim time;
/// re-fetches are allowed only inside a short grace window, then the link is dead for good.
/// `revoke_one_time_token` sets `used=1` (a 1970 timestamp), so revoked links never pass.
pub fn consume_one_time_token_on(conn: &Connection, token: &str, now: f64) -> Option<String> {
    let now_i = now as i64;
    conn.query_row(
        "UPDATE one_time_tokens SET used = CASE WHEN used = 0 THEN ?2 ELSE used END
         WHERE token = ?1 AND expires_at > ?3 AND (used = 0 OR used > ?2 - ?4)
         RETURNING file_path",
        params![token, now_i, now, ONE_TIME_GRACE_SEC],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn consume_one_time_token(token: &str) -> Option<String> {
    consume_one_time_token_on(&conn(), token, now_f64())
}

pub fn revoke_one_time_token(token: &str) {
    let _ = conn().execute("UPDATE one_time_tokens SET used=1 WHERE token=?1", params![token]);
}

pub fn save_clip_rating(clip_id: &str, channel_slug: &str, version: i64, overall_score: f64, grade: &str, dims: &Value) {
    let id = short_id();
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO clip_ratings (id,clip_id,channel_slug,version,overall_score,grade,dimensions_json,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, clip_id, channel_slug, version, overall_score, grade, dims.to_string(), now],
    );
}

pub fn list_clip_ratings(clip_id: &str) -> Vec<Value> {
    let c = conn();
    c.prepare("SELECT id,version,overall_score,grade,dimensions_json,created_at FROM clip_ratings WHERE clip_id=?1 ORDER BY created_at DESC LIMIT 20")
        .and_then(|mut s| {
            s.query_map(params![clip_id], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "version": r.get::<_, i64>(1)?,
                    "overall_score": r.get::<_, f64>(2)?,
                    "grade": r.get::<_, String>(3)?,
                    "dimensions": pj(&r.get::<_, String>(4)?),
                    "created_at": r.get::<_, f64>(5)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

/// Is this same video already lined up or out on this account, from any clip? One that was cancelled
/// or clearly didn't go out doesn't count. With `record`, note that this clip is the one there now.
pub fn check_and_record_published_hash(content_hash: &str, account_id: &str, clip_id: &str, platform: &str, record: bool) -> bool {
    let c = conn();
    let before: Option<String> = c
        .query_row("SELECT clip_id FROM published_hashes WHERE content_hash=?1 AND account_id=?2", params![content_hash, account_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    if before.is_some_and(|b| has_live_post_on(&c, &b, account_id)) {
        return true;
    }
    if record {
        let _ = c.execute(
            "INSERT INTO published_hashes (content_hash,account_id,clip_id,platform,published_at) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(content_hash,account_id) DO UPDATE SET clip_id=excluded.clip_id, platform=excluded.platform, published_at=excluded.published_at",
            params![content_hash, account_id, clip_id, platform, now_f64()],
        );
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub fn save_workflow_def(id: &str, name: &str, channel_slug: &str, trigger_kind: &str, cron_expr: &str, steps: &Value, drivers: &Value, enabled: bool) -> Result<Value, String> {
    let c = conn();
    let now = now_f64();
    let id = if id.is_empty() { short_id() } else { id.to_string() };
    c.execute(
        "INSERT INTO workflow_definitions (id,name,channel_slug,trigger_kind,cron_expr,steps_json,driver_chain_json,enabled,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, channel_slug=excluded.channel_slug, trigger_kind=excluded.trigger_kind,
           cron_expr=excluded.cron_expr, steps_json=excluded.steps_json, driver_chain_json=excluded.driver_chain_json, enabled=excluded.enabled, updated_at=excluded.updated_at",
        params![id, name, channel_slug, trigger_kind, cron_expr, steps.to_string(), drivers.to_string(), i64::from(enabled), now],
    )
    .map_err(|e| e.to_string())?;
    Ok(json!({"id": id, "name": name, "channel_slug": channel_slug, "trigger_kind": trigger_kind, "cron_expr": cron_expr, "steps": steps, "driver_chain": drivers, "enabled": enabled}))
}

pub fn list_workflow_defs() -> Vec<Value> {
    let c = conn();
    c.prepare("SELECT id,name,channel_slug,trigger_kind,cron_expr,steps_json,driver_chain_json,enabled,created_at,updated_at FROM workflow_definitions ORDER BY created_at DESC")
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "channel_slug": r.get::<_, String>(2)?,
                    "trigger_kind": r.get::<_, String>(3)?,
                    "cron_expr": r.get::<_, String>(4)?,
                    "steps": pj(&r.get::<_, String>(5)?),
                    "driver_chain": pj(&r.get::<_, String>(6)?),
                    "enabled": r.get::<_, i64>(7)? != 0,
                    "created_at": r.get::<_, f64>(8)?,
                    "updated_at": r.get::<_, f64>(9)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

pub fn create_workflow_run(workflow_id: &str, clip_id: &str, channel_slug: &str, context: &Value) -> Result<String, String> {
    let id = short_id();
    let now = now_f64();
    conn()
        .execute(
            "INSERT INTO workflow_runs (id,workflow_id,clip_id,channel_slug,status,current_step_idx,context_json,last_error,created_at,updated_at)
             VALUES (?1,?2,?3,?4,'running',0,?5,'',?6,?6)",
            params![id, workflow_id, clip_id, channel_slug, context.to_string(), now],
        )
        .map_err(|e| e.to_string())?;
    Ok(id)
}

pub fn update_workflow_run(run_id: &str, status: &str, step_idx: i64, context: &Value, last_error: &str) {
    let _ = conn().execute(
        "UPDATE workflow_runs SET status=?2, current_step_idx=?3, context_json=?4, last_error=?5, updated_at=?6 WHERE id=?1",
        params![run_id, status, step_idx, context.to_string(), last_error, now_f64()],
    );
}

pub fn log_workflow_step(run_id: &str, step_idx: i64, step_kind: &str, status: &str, input: &Value, output: &Value, error: &str) {
    let now = now_f64();
    let id = format!("{run_id}_{step_idx}");
    let _ = conn().execute(
        "INSERT INTO workflow_steps (id,run_id,step_idx,step_kind,status,input_json,output_json,error,started_at,finished_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
         ON CONFLICT(id) DO UPDATE SET status=excluded.status, output_json=excluded.output_json, error=excluded.error, finished_at=excluded.finished_at",
        params![id, run_id, step_idx, step_kind, status, input.to_string(), output.to_string(), error, now],
    );
}

pub fn list_workflow_runs(limit: usize) -> Vec<Value> {
    let c = conn();
    let runs: Vec<Value> = c
        .prepare("SELECT id,workflow_id,clip_id,channel_slug,status,current_step_idx,context_json,last_error,created_at,updated_at FROM workflow_runs ORDER BY updated_at DESC LIMIT ?1")
        .and_then(|mut s| {
            s.query_map(params![limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "workflow_id": r.get::<_, String>(1)?,
                    "clip_id": r.get::<_, String>(2)?,
                    "channel_slug": r.get::<_, String>(3)?,
                    "status": r.get::<_, String>(4)?,
                    "current_step_idx": r.get::<_, i64>(5)?,
                    "context": pj(&r.get::<_, String>(6)?),
                    "last_error": r.get::<_, String>(7)?,
                    "created_at": r.get::<_, f64>(8)?,
                    "updated_at": r.get::<_, f64>(9)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    let mut out = Vec::with_capacity(runs.len());
    for mut run in runs {
        let rid = run["id"].as_str().unwrap_or("").to_string();
        let steps: Vec<Value> = c
            .prepare("SELECT step_idx,step_kind,status,output_json,error,finished_at FROM workflow_steps WHERE run_id=?1 ORDER BY step_idx ASC")
            .and_then(|mut s| {
                s.query_map(params![rid], |r| {
                    Ok(json!({
                        "step_idx": r.get::<_, i64>(0)?,
                        "step_kind": r.get::<_, String>(1)?,
                        "status": r.get::<_, String>(2)?,
                        "output": pj(&r.get::<_, String>(3)?),
                        "error": r.get::<_, String>(4)?,
                        "finished_at": r.get::<_, f64>(5)?
                    }))
                })
                .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        run["steps"] = json!(steps);
        out.push(run);
    }
    out
}

pub fn get_or_init_rate_limit(account_id: &str) -> Value {
    let c = conn();
    let _ = c.execute("INSERT OR IGNORE INTO account_rate_limits (account_id) VALUES (?1)", params![account_id]);
    c.query_row(
        "SELECT account_id,min_spacing_sec,jitter_sec,daily_cap,posts_today,day_key,next_allowed_at,consecutive_cdp_failures,paused_reason FROM account_rate_limits WHERE account_id=?1",
        params![account_id],
        |r| {
            Ok(json!({
                "account_id": r.get::<_, String>(0)?,
                "min_spacing_sec": r.get::<_, i64>(1)?,
                "jitter_sec": r.get::<_, i64>(2)?,
                "daily_cap": r.get::<_, i64>(3)?,
                "posts_today": r.get::<_, i64>(4)?,
                "day_key": r.get::<_, String>(5)?,
                "next_allowed_at": r.get::<_, f64>(6)?,
                "consecutive_cdp_failures": r.get::<_, i64>(7)?,
                "paused_reason": r.get::<_, String>(8)?
            }))
        },
    )
    .unwrap_or_else(|_| json!({"account_id": account_id, "min_spacing_sec": 1200, "jitter_sec": 420, "daily_cap": 6}))
}

pub fn update_rate_limit_after_post(account_id: &str, day_key: &str, next_allowed_at: f64) {
    let c = conn();
    let _ = c.execute("INSERT OR IGNORE INTO account_rate_limits (account_id) VALUES (?1)", params![account_id]);
    let _ = c.execute(
        "UPDATE account_rate_limits SET posts_today = CASE WHEN day_key=?2 THEN posts_today + 1 ELSE 1 END, day_key=?2, next_allowed_at=?3, consecutive_cdp_failures=0, paused_reason='' WHERE account_id=?1",
        params![account_id, day_key, next_allowed_at],
    );
}

pub fn unpause_account_cdp(account_id: &str) {
    let _ = conn().execute(
        "UPDATE account_rate_limits SET consecutive_cdp_failures=0, paused_reason='' WHERE account_id=?1",
        params![account_id],
    );
}

pub fn save_clip_fingerprint(clip_id: &str, channel_slug: &str, phash_hex: &str, audio_hash: &str) {
    let _ = conn().execute(
        "INSERT OR REPLACE INTO clip_fingerprints (clip_id,channel_slug,phash_hex,audio_hash,created_at) VALUES (?1,?2,?3,?4,?5)",
        params![clip_id, channel_slug, phash_hex, audio_hash, now_f64()],
    );
}

pub fn list_clip_fingerprints() -> Vec<(String, String, String, String)> {
    conn()
        .prepare("SELECT clip_id,channel_slug,phash_hex,audio_hash FROM clip_fingerprints")
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub fn upsert_cta(id: &str, channel_slug: &str, kind: &str, text: &str, url: &str, affiliate_code: &str, revenue_est: f64, enabled: bool) -> Result<Value, String> {
    let id = if id.is_empty() { short_id() } else { id.to_string() };
    conn()
        .execute(
            "INSERT INTO cta_library (id,channel_slug,kind,text,url,affiliate_code,revenue_est,enabled) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, text=excluded.text, url=excluded.url, affiliate_code=excluded.affiliate_code, revenue_est=excluded.revenue_est, enabled=excluded.enabled",
            params![id, channel_slug, kind, text, url, affiliate_code, revenue_est, i64::from(enabled)],
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({"id": id, "channel_slug": channel_slug, "kind": kind, "text": text, "url": url, "affiliate_code": affiliate_code, "revenue_est": revenue_est, "enabled": enabled}))
}

pub fn list_ctas(channel_slug: Option<&str>) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "text": r.get::<_, String>(3)?,
            "url": r.get::<_, String>(4)?,
            "affiliate_code": r.get::<_, String>(5)?,
            "last_used_at": r.get::<_, f64>(6)?,
            "uses": r.get::<_, i64>(7)?,
            "revenue_est": r.get::<_, f64>(8)?,
            "enabled": r.get::<_, i64>(9)? != 0
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,kind,text,url,affiliate_code,last_used_at,uses,revenue_est,enabled FROM cta_library WHERE channel_slug=?1 ORDER BY last_used_at ASC")
            .and_then(|mut s| s.query_map(params![ch], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,kind,text,url,affiliate_code,last_used_at,uses,revenue_est,enabled FROM cta_library ORDER BY last_used_at ASC")
            .and_then(|mut s| s.query_map([], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn mark_cta_used(id: &str) {
    let _ = conn().execute("UPDATE cta_library SET uses = uses + 1, last_used_at = ?2 WHERE id=?1", params![id, now_f64()]);
}

pub fn upsert_competitor(channel_slug: &str, handle: &str, platform: &str, avg_views: i64, threshold: f64, notes: &Value) -> Result<Value, String> {
    let id = short_id();
    let now = now_f64();
    conn()
        .execute(
            "INSERT INTO competitors (id,channel_slug,handle,platform,avg_views,outlier_threshold,last_scanned_at,notes_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, channel_slug, handle, platform, avg_views, threshold, now, notes.to_string()],
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({"id": id, "channel_slug": channel_slug, "handle": handle, "platform": platform, "avg_views": avg_views, "outlier_threshold": threshold, "notes": notes}))
}

pub fn list_competitors(channel_slug: Option<&str>) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "handle": r.get::<_, String>(2)?,
            "platform": r.get::<_, String>(3)?,
            "avg_views": r.get::<_, i64>(4)?,
            "outlier_threshold": r.get::<_, f64>(5)?,
            "last_scanned_at": r.get::<_, f64>(6)?,
            "notes": pj(&r.get::<_, String>(7)?)
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,handle,platform,avg_views,outlier_threshold,last_scanned_at,notes_json FROM competitors WHERE channel_slug=?1 ORDER BY last_scanned_at DESC")
            .and_then(|mut s| s.query_map(params![ch], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,handle,platform,avg_views,outlier_threshold,last_scanned_at,notes_json FROM competitors ORDER BY last_scanned_at DESC")
            .and_then(|mut s| s.query_map([], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn upsert_voice_avatar(channel_slug: &str, name: &str, voice_id: &str, tts_provider: &str, avatar_path: &str, style_prompt: &str) -> Result<Value, String> {
    let id = short_id();
    let now = now_f64();
    conn()
        .execute(
            "INSERT INTO voice_avatars (id,channel_slug,name,voice_id,tts_provider,avatar_path,style_prompt,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, channel_slug, name, voice_id, tts_provider, avatar_path, style_prompt, now],
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({"id": id, "channel_slug": channel_slug, "name": name, "voice_id": voice_id, "tts_provider": tts_provider, "avatar_path": avatar_path, "style_prompt": style_prompt}))
}

pub fn list_voice_avatars(channel_slug: Option<&str>) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "name": r.get::<_, String>(2)?,
            "voice_id": r.get::<_, String>(3)?,
            "tts_provider": r.get::<_, String>(4)?,
            "avatar_path": r.get::<_, String>(5)?,
            "style_prompt": r.get::<_, String>(6)?,
            "created_at": r.get::<_, f64>(7)?
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,name,voice_id,tts_provider,avatar_path,style_prompt,created_at FROM voice_avatars WHERE channel_slug=?1 ORDER BY created_at DESC")
            .and_then(|mut s| s.query_map(params![ch], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,name,voice_id,tts_provider,avatar_path,style_prompt,created_at FROM voice_avatars ORDER BY created_at DESC")
            .and_then(|mut s| s.query_map([], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn save_model_benchmark(model: &str, base_url: &str, tok_per_sec: f64, json_valid_pct: f64, avg_6d_score: f64, latency_ms: f64) -> Value {
    let id = short_id();
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO model_benchmarks (id,model,base_url,tok_per_sec,json_valid_pct,avg_6d_score,latency_ms,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id, model, base_url, tok_per_sec, json_valid_pct, avg_6d_score, latency_ms, now],
    );
    json!({"id": id, "model": model, "base_url": base_url, "tok_per_sec": tok_per_sec, "json_valid_pct": json_valid_pct, "avg_6d_score": avg_6d_score, "latency_ms": latency_ms, "created_at": now})
}

pub fn list_model_benchmarks() -> Vec<Value> {
    conn()
        .prepare("SELECT id,model,base_url,tok_per_sec,json_valid_pct,avg_6d_score,latency_ms,created_at FROM model_benchmarks ORDER BY created_at DESC LIMIT 30")
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "model": r.get::<_, String>(1)?,
                    "base_url": r.get::<_, String>(2)?,
                    "tok_per_sec": r.get::<_, f64>(3)?,
                    "json_valid_pct": r.get::<_, f64>(4)?,
                    "avg_6d_score": r.get::<_, f64>(5)?,
                    "latency_ms": r.get::<_, f64>(6)?,
                    "created_at": r.get::<_, f64>(7)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

pub fn upsert_stream_monitor(channel_slug: &str, platform: &str, stream_url: &str, chat_threshold: i64, status: &str) -> Result<Value, String> {
    let id = short_id();
    let now = now_f64();
    let c = conn();
    // One row per creator: saving the watchlist again must not pile up copies.
    let _ = c.execute("DELETE FROM stream_monitors WHERE channel_slug=?1 AND stream_url=?2", params![channel_slug, stream_url]);
    c
        .execute(
            "INSERT INTO stream_monitors (id,channel_slug,platform,stream_url,chat_threshold,status,last_clip_at,created_at) VALUES (?1,?2,?3,?4,?5,?6,0,?7)",
            params![id, channel_slug, platform, stream_url, chat_threshold.max(3), status, now],
        )
        .map_err(|e| e.to_string())?;
    Ok(json!({"id": id, "channel_slug": channel_slug, "platform": platform, "stream_url": stream_url, "chat_threshold": chat_threshold, "status": status}))
}

pub fn list_stream_monitors() -> Vec<Value> {
    conn()
        .prepare("SELECT id,channel_slug,platform,stream_url,chat_threshold,status,last_clip_at,created_at FROM stream_monitors ORDER BY created_at DESC")
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "channel_slug": r.get::<_, String>(1)?,
                    "platform": r.get::<_, String>(2)?,
                    "stream_url": r.get::<_, String>(3)?,
                    "chat_threshold": r.get::<_, i64>(4)?,
                    "status": r.get::<_, String>(5)?,
                    "last_clip_at": r.get::<_, f64>(6)?,
                    "created_at": r.get::<_, f64>(7)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// v1.2 Helpers: Agent Message Board, Red-Pin Board, ComfyUI Media & Graph Advisor
// ---------------------------------------------------------------------------

pub fn post_board_message(channel_slug: &str, author_role: &str, mentions: &[String], body: &str, pin_id: &str) -> Value {
    let id = short_id();
    let now = now_f64();
    let m_json = serde_json::to_string(mentions).unwrap_or_else(|_| "[]".into());
    let _ = conn().execute(
        "INSERT INTO board_messages (id,channel_slug,author_role,mentions_json,body,pin_id,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![id, channel_slug, author_role, m_json, body, pin_id, now],
    );
    index_memory_fts("board_msg", channel_slug, &id, author_role, body);
    json!({"id": id, "channel_slug": channel_slug, "author_role": author_role, "mentions": mentions, "body": body, "pin_id": pin_id, "created_at": now})
}

pub fn list_board_messages(channel_slug: Option<&str>, limit: usize) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "author_role": r.get::<_, String>(2)?,
            "mentions": pj(&r.get::<_, String>(3)?),
            "body": r.get::<_, String>(4)?,
            "pin_id": r.get::<_, String>(5)?,
            "created_at": r.get::<_, f64>(6)?
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,author_role,mentions_json,body,pin_id,created_at FROM board_messages WHERE channel_slug=?1 OR channel_slug='' ORDER BY created_at DESC LIMIT ?2")
            .and_then(|mut s| s.query_map(params![ch, limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,author_role,mentions_json,body,pin_id,created_at FROM board_messages ORDER BY created_at DESC LIMIT ?1")
            .and_then(|mut s| s.query_map(params![limit as i64], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn upsert_board_pin(id: &str, channel_slug: &str, kind: &str, title: &str, subtitle: &str, x: f64, y: f64, color: &str, ref_id: &str, metadata: &Value) -> Value {
    let id = if id.is_empty() { short_id() } else { id.to_string() };
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO board_pins (id,channel_slug,kind,title,subtitle,x,y,color,ref_id,metadata_json,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET title=excluded.title, subtitle=excluded.subtitle, x=excluded.x, y=excluded.y, color=excluded.color, metadata_json=excluded.metadata_json",
        params![id, channel_slug, kind, title, subtitle, x, y, color, ref_id, metadata.to_string(), now],
    );
    json!({"id": id, "channel_slug": channel_slug, "kind": kind, "title": title, "subtitle": subtitle, "x": x, "y": y, "color": color, "ref_id": ref_id, "metadata": metadata, "created_at": now})
}

pub fn move_board_pin(id: &str, x: f64, y: f64) -> bool {
    conn().execute("UPDATE board_pins SET x=?2, y=?3 WHERE id=?1", params![id, x, y]).map(|n| n > 0).unwrap_or(false)
}

pub fn delete_board_pin(id: &str) -> bool {
    let c = conn();
    let _ = c.execute("DELETE FROM board_edges WHERE from_pin_id=?1 OR to_pin_id=?1", params![id]);
    c.execute("DELETE FROM board_pins WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
}

pub fn list_board_pins(channel_slug: Option<&str>) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "title": r.get::<_, String>(3)?,
            "subtitle": r.get::<_, String>(4)?,
            "x": r.get::<_, f64>(5)?,
            "y": r.get::<_, f64>(6)?,
            "color": r.get::<_, String>(7)?,
            "ref_id": r.get::<_, String>(8)?,
            "metadata": pj(&r.get::<_, String>(9)?),
            "created_at": r.get::<_, f64>(10)?
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,kind,title,subtitle,x,y,color,ref_id,metadata_json,created_at FROM board_pins WHERE channel_slug=?1 OR channel_slug='' ORDER BY created_at ASC")
            .and_then(|mut s| s.query_map(params![ch], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,kind,title,subtitle,x,y,color,ref_id,metadata_json,created_at FROM board_pins ORDER BY created_at ASC")
            .and_then(|mut s| s.query_map([], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn add_board_edge(from_pin_id: &str, to_pin_id: &str, label: &str, color: &str) -> Value {
    let id = short_id();
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO board_edges (id,from_pin_id,to_pin_id,label,color,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![id, from_pin_id, to_pin_id, label, color, now],
    );
    json!({"id": id, "from_pin_id": from_pin_id, "to_pin_id": to_pin_id, "label": label, "color": color, "created_at": now})
}

pub fn delete_board_edge(id: &str) -> bool {
    conn().execute("DELETE FROM board_edges WHERE id=?1", params![id]).map(|n| n > 0).unwrap_or(false)
}

pub fn list_board_edges() -> Vec<Value> {
    conn()
        .prepare("SELECT id,from_pin_id,to_pin_id,label,color,created_at FROM board_edges ORDER BY created_at ASC")
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "from_pin_id": r.get::<_, String>(1)?,
                    "to_pin_id": r.get::<_, String>(2)?,
                    "label": r.get::<_, String>(3)?,
                    "color": r.get::<_, String>(4)?,
                    "created_at": r.get::<_, f64>(5)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub fn save_generated_media(channel_slug: &str, kind: &str, engine: &str, model: &str, prompt: &str, negative_prompt: &str, file_path: &str, width: i64, height: i64, duration_sec: f64, status: &str, workflow_id: &str) -> Value {
    let id = short_id();
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO generated_media (id,channel_slug,kind,engine,model,prompt,negative_prompt,file_path,width,height,duration_sec,status,workflow_id,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![id, channel_slug, kind, engine, model, prompt, negative_prompt, file_path, width, height, duration_sec, status, workflow_id, now],
    );
    json!({"id": id, "channel_slug": channel_slug, "kind": kind, "engine": engine, "model": model, "prompt": prompt, "file_path": file_path, "width": width, "height": height, "duration_sec": duration_sec, "status": status, "created_at": now})
}

pub fn list_generated_media(limit: usize) -> Vec<Value> {
    conn()
        .prepare("SELECT id,channel_slug,kind,engine,model,prompt,file_path,width,height,duration_sec,status,created_at FROM generated_media ORDER BY created_at DESC LIMIT ?1")
        .and_then(|mut s| {
            s.query_map(params![limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "channel_slug": r.get::<_, String>(1)?,
                    "kind": r.get::<_, String>(2)?,
                    "engine": r.get::<_, String>(3)?,
                    "model": r.get::<_, String>(4)?,
                    "prompt": r.get::<_, String>(5)?,
                    "file_path": r.get::<_, String>(6)?,
                    "width": r.get::<_, i64>(7)?,
                    "height": r.get::<_, i64>(8)?,
                    "duration_sec": r.get::<_, f64>(9)?,
                    "status": r.get::<_, String>(10)?,
                    "created_at": r.get::<_, f64>(11)?
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

pub fn save_graph_advice(channel_slug: &str, diagnosis: &Value, title_changes: &Value) -> Value {
    let id = short_id();
    let now = now_f64();
    let _ = conn().execute(
        "INSERT INTO graph_advice_runs (id,channel_slug,diagnosis_json,title_changes_json,applied,created_at) VALUES (?1,?2,?3,?4,0,?5)",
        params![id, channel_slug, diagnosis.to_string(), title_changes.to_string(), now],
    );
    json!({"id": id, "channel_slug": channel_slug, "diagnosis": diagnosis, "title_changes": title_changes, "applied": false, "created_at": now})
}

pub fn list_graph_advice(channel_slug: Option<&str>) -> Vec<Value> {
    let c = conn();
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "channel_slug": r.get::<_, String>(1)?,
            "diagnosis": pj(&r.get::<_, String>(2)?),
            "title_changes": pj(&r.get::<_, String>(3)?),
            "applied": r.get::<_, i64>(4)? != 0,
            "created_at": r.get::<_, f64>(5)?
        }))
    };
    match channel_slug {
        Some(ch) if !ch.is_empty() => c
            .prepare("SELECT id,channel_slug,diagnosis_json,title_changes_json,applied,created_at FROM graph_advice_runs WHERE channel_slug=?1 ORDER BY created_at DESC LIMIT 15")
            .and_then(|mut s| s.query_map(params![ch], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
        _ => c
            .prepare("SELECT id,channel_slug,diagnosis_json,title_changes_json,applied,created_at FROM graph_advice_runs ORDER BY created_at DESC LIMIT 15")
            .and_then(|mut s| s.query_map([], map).map(|rows| rows.flatten().collect()))
            .unwrap_or_default(),
    }
}

pub fn mark_graph_advice_applied(id: &str) {
    let _ = conn().execute("UPDATE graph_advice_runs SET applied=1 WHERE id=?1", params![id]);
}

// ---------------------------------------------------------------------------
// Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler & Blueprints
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn save_swarm_blueprint(
    id: &str,
    clip_id: &str,
    channel_slug: &str,
    narrative_arc: &str,
    caption_preset: &Value,
    bgm_track: &str,
    ducking_lufs: f64,
    framing_preset: &str,
    slices: &Value,
) -> Result<(), String> {
    let now = now_f64();
    conn()
        .execute(
            "INSERT OR REPLACE INTO swarm_blueprints (id,clip_id,channel_slug,narrative_arc,caption_preset_json,bgm_track,ducking_lufs,framing_preset,slices_json,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                id,
                clip_id,
                channel_slug,
                narrative_arc,
                serde_json::to_string(caption_preset).unwrap_or_else(|_| "{}".into()),
                bgm_track,
                ducking_lufs,
                framing_preset,
                serde_json::to_string(slices).unwrap_or_else(|_| "[]".into()),
                now
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_swarm_blueprint(id: &str) -> Option<Value> {
    conn()
        .query_row(
            "SELECT id,clip_id,channel_slug,narrative_arc,caption_preset_json,bgm_track,ducking_lufs,framing_preset,slices_json,created_at
             FROM swarm_blueprints WHERE id=?1",
            params![id],
            |r| {
                let cap_s: String = r.get(4)?;
                let sl_s: String = r.get(8)?;
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "clip_id": r.get::<_, String>(1)?,
                    "channel_slug": r.get::<_, String>(2)?,
                    "narrative_arc": r.get::<_, String>(3)?,
                    "caption_preset": serde_json::from_str::<Value>(&cap_s).unwrap_or_else(|_| json!({})),
                    "bgm_track": r.get::<_, String>(5)?,
                    "ducking_lufs": r.get::<_, f64>(6)?,
                    "framing_preset": r.get::<_, String>(7)?,
                    "slices": serde_json::from_str::<Value>(&sl_s).unwrap_or_else(|_| json!([])),
                    "created_at": r.get::<_, f64>(9)?
                }))
            },
        )
        .optional()
        .ok()
        .flatten()
}

#[allow(clippy::too_many_arguments)]
pub fn save_swarm_run(
    id: &str,
    mode: &str,
    effective_mode: &str,
    queue_depth: usize,
    urgent: bool,
    clip_id: &str,
    channel_slug: &str,
    blueprint_id: &str,
    agent_count: usize,
    kv_slots_used: usize,
    status: &str,
    stitched: &Value,
    critic: &Value,
    duration_ms: i64,
) -> Result<(), String> {
    let now = now_f64();
    conn()
        .execute(
            "INSERT OR REPLACE INTO swarm_runs
             (id,mode,effective_mode,queue_depth,urgent,clip_id,channel_slug,blueprint_id,agent_count,kv_slots_used,status,stitched_json,critic_json,duration_ms,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,COALESCE((SELECT created_at FROM swarm_runs WHERE id=?1),?15),?15)",
            params![
                id,
                mode,
                effective_mode,
                queue_depth as i64,
                if urgent { 1 } else { 0 },
                clip_id,
                channel_slug,
                blueprint_id,
                agent_count as i64,
                kv_slots_used as i64,
                status,
                serde_json::to_string(stitched).unwrap_or_else(|_| "{}".into()),
                serde_json::to_string(critic).unwrap_or_else(|_| "{}".into()),
                duration_ms,
                now
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn save_swarm_slice(
    id: &str,
    run_id: &str,
    clip_id: &str,
    slice_index: usize,
    agent_id: &str,
    start_ms: u64,
    end_ms: u64,
    context_start_ms: u64,
    context_end_ms: u64,
    status: &str,
    reassigned_count: usize,
    patch: &Value,
) -> Result<(), String> {
    let now = now_f64();
    conn()
        .execute(
            "INSERT OR REPLACE INTO swarm_slices
             (id,run_id,clip_id,slice_index,agent_id,start_ms,end_ms,context_start_ms,context_end_ms,status,reassigned_count,patch_json,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                id,
                run_id,
                clip_id,
                slice_index as i64,
                agent_id,
                start_ms as i64,
                end_ms as i64,
                context_start_ms as i64,
                context_end_ms as i64,
                status,
                reassigned_count as i64,
                serde_json::to_string(patch).unwrap_or_else(|_| "{}".into()),
                now
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn list_swarm_runs(limit: usize) -> Vec<Value> {
    let c = conn();
    let mut st = match c.prepare(
        "SELECT id,mode,effective_mode,queue_depth,urgent,clip_id,channel_slug,blueprint_id,agent_count,kv_slots_used,status,stitched_json,critic_json,duration_ms,created_at,updated_at
         FROM swarm_runs ORDER BY created_at DESC LIMIT ?1",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    st.query_map(params![limit.clamp(1, 100) as i64], |r| {
        let stitch_s: String = r.get(11)?;
        let critic_s: String = r.get(12)?;
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "mode": r.get::<_, String>(1)?,
            "effective_mode": r.get::<_, String>(2)?,
            "queue_depth": r.get::<_, i64>(3)?,
            "urgent": r.get::<_, i64>(4)? != 0,
            "clip_id": r.get::<_, String>(5)?,
            "channel_slug": r.get::<_, String>(6)?,
            "blueprint_id": r.get::<_, String>(7)?,
            "agent_count": r.get::<_, i64>(8)?,
            "kv_slots_used": r.get::<_, i64>(9)?,
            "status": r.get::<_, String>(10)?,
            "stitched": serde_json::from_str::<Value>(&stitch_s).unwrap_or_else(|_| json!({})),
            "critic": serde_json::from_str::<Value>(&critic_s).unwrap_or_else(|_| json!({})),
            "duration_ms": r.get::<_, i64>(13)?,
            "created_at": r.get::<_, f64>(14)?,
            "updated_at": r.get::<_, f64>(15)?
        }))
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

pub fn list_swarm_slices(run_id: &str) -> Vec<Value> {
    let c = conn();
    let mut st = match c.prepare(
        "SELECT id,run_id,clip_id,slice_index,agent_id,start_ms,end_ms,context_start_ms,context_end_ms,status,reassigned_count,patch_json,updated_at
         FROM swarm_slices WHERE run_id=?1 ORDER BY slice_index ASC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    st.query_map(params![run_id], |r| {
        let patch_s: String = r.get(11)?;
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "run_id": r.get::<_, String>(1)?,
            "clip_id": r.get::<_, String>(2)?,
            "slice_index": r.get::<_, i64>(3)?,
            "agent_id": r.get::<_, String>(4)?,
            "start_ms": r.get::<_, i64>(5)?,
            "end_ms": r.get::<_, i64>(6)?,
            "context_start_ms": r.get::<_, i64>(7)?,
            "context_end_ms": r.get::<_, i64>(8)?,
            "status": r.get::<_, String>(9)?,
            "reassigned_count": r.get::<_, i64>(10)?,
            "patch": serde_json::from_str::<Value>(&patch_s).unwrap_or_else(|_| json!({})),
            "updated_at": r.get::<_, f64>(12)?
        }))
    })
    .map(|rows| rows.flatten().collect())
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
    fn one_time_tokens_are_single_use_with_short_grace() {
        let c = mem();
        let ins = |tok: &str, exp: f64| {
            c.execute("INSERT INTO one_time_tokens (token,file_path,expires_at,used) VALUES (?1,'/v.mp4',?2,0)", params![tok, exp]).unwrap();
        };
        ins("live", 10_000.0);
        assert_eq!(consume_one_time_token_on(&c, "live", 1_000.0).as_deref(), Some("/v.mp4"), "first fetch claims");
        assert!(consume_one_time_token_on(&c, "live", 1_000.0 + 60.0).is_some(), "retry inside grace window");
        assert!(consume_one_time_token_on(&c, "live", 1_000.0 + ONE_TIME_GRACE_SEC as f64 + 1.0).is_none(), "replay after grace is refused");
        ins("old", 500.0);
        assert!(consume_one_time_token_on(&c, "old", 1_000.0).is_none(), "expired token refused");
        ins("rev", 10_000.0);
        c.execute("UPDATE one_time_tokens SET used=1 WHERE token='rev'", []).unwrap();
        assert!(consume_one_time_token_on(&c, "rev", 1_000.0).is_none(), "revoked token refused");
        assert!(consume_one_time_token_on(&c, "missing' OR 1=1 --", 1_000.0).is_none(), "SQLi string is just a miss");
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
        c.execute_batch(
            "INSERT INTO vods (id, channel_slug, status, candidates_json, created_at, updated_at) VALUES ('VOD-A','ch','analyzing','[]',1,1), ('VOD-B','ch','analyzing','[{}]',1,1), ('VOD-C','ch','analyzing','[]',1,1);
             UPDATE agent_jobs SET payload_json='{\"vod_id\":\"VOD-A\",\"also\":\"VOD-B\"}';",
        )
        .unwrap();
        assert_eq!(mark_interrupted_jobs_on(&c), 1);
        assert_eq!(get_job_on(&c, "J1").unwrap().status, "interrupted");
        let v = |id: &str| c.query_row("SELECT status, signals_json FROM vods WHERE id=?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
        assert!(v("VOD-A").0 == "failed" && v("VOD-A").1.contains("closed before"));
        assert_eq!(v("VOD-B").0, "ready", "keeps the picks it had");
        assert_eq!(v("VOD-C").0, "analyzing", "someone else's scan is left alone");
    }

    #[test]
    fn accounts_from_before_choosing_keep_everything_and_start_unchosen() {
        let c = Connection::open_in_memory().unwrap();
        for m in &MIGRATIONS[..10] {
            m(&c).unwrap();
        }
        c.execute_batch(
            "PRAGMA user_version = 10;
             INSERT INTO social_accounts (id,channel_slug,platform,account_name,enabled,created_at,updated_at) VALUES ('a','ch','youtube','Mine',1,1,1);",
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(migrate(&c).unwrap(), SCHEMA_VERSION);
            // Even run by hand on a database that has it.
            m11_choosing_accounts(&c).unwrap();
            let got = c.query_row("SELECT account_name,enabled,auto_post,needs_signin FROM social_accounts", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<bool>>(2)?, r.get::<_, bool>(3)?))).unwrap();
            assert_eq!(got, ("Mine".into(), true, None, false));
        }
        let plan: String = c.query_row("EXPLAIN QUERY PLAN SELECT id FROM vods WHERE channel_slug='ch' ORDER BY created_at DESC", [], |r| r.get(3)).unwrap();
        assert!(plan.contains("idx_vods_channel"), "{plan}");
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
