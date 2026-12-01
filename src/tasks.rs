//! Long-running background tasks: live telemetry broadcast, daily SQLite backups, job pruning.

use crate::config::{backups_dir, load_settings};
use crate::{db, events, server, telemetry};
use std::time::Duration;

/// Push a telemetry sample to connected Studio tabs every `TELEMETRY_INTERVAL_SEC` (only while
/// someone is watching, so idle servers stay idle).
pub fn spawn_telemetry_broadcaster() {
    tokio::spawn(async {
        let mut shutdown = crate::jobs::shutdown_signal();
        loop {
            let secs = load_settings().telemetry_interval_sec;
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
            }
            if events::subscriber_count() == 0 {
                continue;
            }
            if let Ok(snap) = tokio::task::spawn_blocking(telemetry::snapshot).await {
                events::publish("system", snap);
            }
        }
    });
}

fn todays_backup_exists() -> bool {
    backups_dir().join(format!("cutloop-{}.db", chrono::Utc::now().format("%Y%m%d"))).exists()
}

/// Daily `VACUUM INTO` backup with rotation (`DB_BACKUP_KEEP`, default 7) + old job pruning.
pub fn spawn_backup_scheduler() {
    tokio::spawn(async {
        let mut shutdown = crate::jobs::shutdown_signal();
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
        loop {
            if !todays_backup_exists() {
                match tokio::task::spawn_blocking(server::run_backup_now).await {
                    Ok(Ok(p)) => tracing::info!(path = %p.display(), "daily SQLite backup written"),
                    Ok(Err(e)) => tracing::warn!(error = %e, "daily SQLite backup failed"),
                    Err(e) => tracing::warn!(error = %e, "backup task panicked"),
                }
                let pruned = db::prune_jobs(30.0);
                if pruned > 0 {
                    tracing::info!(pruned, "pruned finished jobs older than 30 days");
                }
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
            }
        }
    });
}
