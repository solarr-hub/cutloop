use crate::config::load_settings;
use crate::db;
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

static UPDATE_STATE: LazyLock<Mutex<UpdateStatus>> = LazyLock::new(|| {
    Mutex::new(UpdateStatus {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: None,
        update_available: false,
        release_url: None,
        release_notes: None,
        asset_name: target_asset_name().map(|s| s.to_string()),
        asset_url: None,
        last_checked_at: None,
        status: "idle".to_string(),
        message: "Ready to check for updates.".to_string(),
        auto_update: false,
        check_enabled: true,
        repo: "solarr-hub/cutloop".to_string(),
    })
});

static RESTART_FLAG: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_NOTIFY: LazyLock<Arc<Notify>> = LazyLock::new(|| Arc::new(Notify::new()));

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub last_checked_at: Option<String>,
    pub status: String,
    pub message: String,
    pub auto_update: bool,
    pub check_enabled: bool,
    pub repo: String,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

pub fn shutdown_notifier() -> Arc<Notify> {
    SHUTDOWN_NOTIFY.clone()
}

pub fn restart_requested() -> bool {
    RESTART_FLAG.load(Ordering::SeqCst)
}

pub fn trigger_restart() {
    RESTART_FLAG.store(true, Ordering::SeqCst);
    SHUTDOWN_NOTIFY.notify_waiters();
}

pub fn target_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("cutloop-windows-x86_64.exe"),
        ("linux", "x86_64") => Some("cutloop-linux-x86_64"),
        ("macos", "aarch64") => Some("cutloop-macos-arm64"),
        _ => None,
    }
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let main = clean.split('-').next().unwrap_or(clean);
    let parts: Vec<&str> = main.split('.').collect();
    if parts.is_empty() {
        return None;
    }
    let major = parts.first()?.parse::<u64>().ok()?;
    let minor = parts.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = PathBuf::from(format!("{}.old", exe.display()));
        if old.exists() {
            let _ = fs::remove_file(&old);
        }
        let tmp = PathBuf::from(format!("{}.new", exe.display()));
        if tmp.exists() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

pub fn get_status() -> UpdateStatus {
    let s = load_settings();
    let mut st = UPDATE_STATE.lock().unwrap().clone();
    st.auto_update = s.auto_update;
    st.check_enabled = s.update_check_enabled;
    st.repo = s.update_repo;
    st
}

fn http_client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("CutLoop/{CURRENT_VERSION}"))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

pub async fn check_for_updates() -> UpdateStatus {
    let s = load_settings();
    let repo = s.update_repo.trim().trim_matches('/').to_string();
    let now = Utc::now().to_rfc3339();
    let wanted_asset = target_asset_name();

    {
        let mut st = UPDATE_STATE.lock().unwrap();
        st.status = "checking".to_string();
        st.repo = repo.clone();
        st.auto_update = s.auto_update;
        st.check_enabled = s.update_check_enabled;
    }

    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let client = match http_client(20) {
        Ok(c) => c,
        Err(e) => {
            let mut st = UPDATE_STATE.lock().unwrap();
            st.status = "error".to_string();
            st.last_checked_at = Some(now);
            st.message = e;
            return st.clone();
        }
    };

    match client.get(&url).header("Accept", "application/vnd.github+json").send().await {
        Ok(resp) => {
            let code = resp.status();
            if code.as_u16() == 404 {
                let mut st = UPDATE_STATE.lock().unwrap();
                st.status = "up_to_date".to_string();
                st.last_checked_at = Some(now);
                st.update_available = false;
                st.message = format!("No published GitHub release found yet for {repo} (running v{CURRENT_VERSION}).");
                return st.clone();
            }
            if !code.is_success() {
                let mut st = UPDATE_STATE.lock().unwrap();
                st.status = "error".to_string();
                st.last_checked_at = Some(now);
                st.message = format!("GitHub API returned HTTP {code}");
                return st.clone();
            }
            match resp.json::<GhRelease>().await {
                Ok(rel) => {
                    let latest = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
                    let newer = is_newer(&latest, CURRENT_VERSION);
                    let matched_asset = wanted_asset.and_then(|name| {
                        rel.assets
                            .iter()
                            .find(|a| a.name == name)
                            .map(|a| a.browser_download_url.clone())
                    });

                    let mut st = UPDATE_STATE.lock().unwrap();
                    st.latest_version = Some(latest.clone());
                    st.update_available = newer;
                    st.release_url = rel.html_url;
                    st.release_notes = rel.body.map(|b| b.chars().take(1200).collect());
                    st.asset_name = wanted_asset.map(|s| s.to_string());
                    st.asset_url = matched_asset.clone();
                    st.last_checked_at = Some(now);
                    if newer {
                        if matched_asset.is_some() {
                            st.status = "update_available".to_string();
                            st.message = format!("CutLoop v{latest} is available (running v{CURRENT_VERSION}).");
                        } else {
                            st.status = "update_building".to_string();
                            st.message = format!(
                                "Release v{latest} found, but binary for {}/{} is still building or unavailable.",
                                std::env::consts::OS,
                                std::env::consts::ARCH
                            );
                        }
                    } else {
                        st.status = "up_to_date".to_string();
                        st.message = format!("You are up to date (v{CURRENT_VERSION}).");
                    }
                    st.clone()
                }
                Err(e) => {
                    let mut st = UPDATE_STATE.lock().unwrap();
                    st.status = "error".to_string();
                    st.last_checked_at = Some(now);
                    st.message = format!("Invalid GitHub release payload: {e}");
                    st.clone()
                }
            }
        }
        Err(e) => {
            let mut st = UPDATE_STATE.lock().unwrap();
            st.status = "error".to_string();
            st.last_checked_at = Some(now);
            st.message = format!("Update check failed (offline?): {e}");
            st.clone()
        }
    }
}

fn verify_binary_magic(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 1024 * 100 {
        return Err(format!("Downloaded file too small ({} bytes) — aborting update.", bytes.len()));
    }
    match std::env::consts::OS {
        "windows" => {
            if &bytes[0..2] != b"MZ" {
                return Err("Downloaded file is not a valid Windows executable (missing MZ header).".to_string());
            }
        }
        "linux" => {
            if &bytes[0..4] != b"\x7fELF" {
                return Err("Downloaded file is not a valid Linux ELF binary.".to_string());
            }
        }
        "macos" => {
            let magic = &bytes[0..4];
            let valid = magic == [0xCF, 0xFA, 0xED, 0xFE]
                || magic == [0xCE, 0xFA, 0xED, 0xFE]
                || magic == [0xCA, 0xFE, 0xBA, 0xBE];
            if !valid {
                return Err("Downloaded file is not a valid macOS Mach-O binary.".to_string());
            }
        }
        _ => {}
    }
    Ok(())
}

async fn fetch_expected_sha256(client: &Client, repo: &str, tag: &str, asset_name: &str) -> Option<String> {
    let url = format!("https://github.com/{repo}/releases/download/{tag}/SHA256SUMS.txt");
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim().to_lowercase();
            let file = parts[1].trim().trim_start_matches('*');
            if file == asset_name && hash.len() == 64 {
                return Some(hash);
            }
        }
    }
    None
}

pub async fn apply_update(force: bool) -> Result<UpdateStatus, String> {
    let status = check_for_updates().await;
    if !status.update_available && !force {
        return Ok(status);
    }
    let asset_name = status
        .asset_name
        .clone()
        .ok_or_else(|| format!("No prebuilt binary target for {}/{}", std::env::consts::OS, std::env::consts::ARCH))?;
    let asset_url = status
        .asset_url
        .clone()
        .ok_or_else(|| "Release binary asset is not available yet — GitHub Actions may still be building it.".to_string())?;
    let latest_ver = status
        .latest_version
        .clone()
        .unwrap_or_else(|| "latest".to_string());

    {
        let mut st = UPDATE_STATE.lock().unwrap();
        st.status = "downloading".to_string();
        st.message = format!("Downloading CutLoop v{latest_ver} ({asset_name})...");
    }

    let client = http_client(180)?;
    let resp = client
        .get(&asset_url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download failed with HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading update bytes: {e}"))?;

    verify_binary_magic(&bytes)?;

    // Verify SHA-256 checksum if SHA256SUMS.txt is published in the release
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    let tag_v = format!("v{}", latest_ver.trim_start_matches(['v', 'V']));
    if let Some(expected_sha) = fetch_expected_sha256(&client, &status.repo, &tag_v, &asset_name).await {
        if actual_sha != expected_sha {
            let err = format!("SHA-256 mismatch! Expected {expected_sha}, got {actual_sha}");
            let mut st = UPDATE_STATE.lock().unwrap();
            st.status = "error".to_string();
            st.message = err.clone();
            return Err(err);
        }
    }

    // Atomic binary swap (works on both Windows and Linux/macOS!)
    let current_exe = std::env::current_exe().map_err(|e| format!("Cannot locate current executable: {e}"))?;
    let new_path = PathBuf::from(format!("{}.new", current_exe.display()));
    let backup_path = PathBuf::from(format!("{}.old", current_exe.display()));

    fs::write(&new_path, &bytes).map_err(|e| format!("Failed writing staged binary (check folder permissions): {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&new_path, fs::Permissions::from_mode(0o755));
    }

    let _ = fs::remove_file(&backup_path);
    // Keep previous binary as .old backup before swapping new binary in place
    if let Err(e) = fs::rename(&current_exe, &backup_path) {
        let _ = fs::remove_file(&new_path);
        return Err(format!("Failed moving active binary to backup: {e}"));
    }
    if let Err(e) = fs::rename(&new_path, &current_exe) {
        // Rollback immediately on failure
        let _ = fs::rename(&backup_path, &current_exe);
        return Err(format!("Failed activating updated binary (rolled back safely): {e}"));
    }

    let mut st = UPDATE_STATE.lock().unwrap();
    st.status = "updated_pending_restart".to_string();
    st.update_available = false;
    st.message = format!(
        "Updated cleanly to v{latest_ver} (SHA-256: {}...). Restarting CutLoop...",
        &actual_sha[..12]
    );
    Ok(st.clone())
}

pub fn spawn_background_watcher() {
    tokio::spawn(async move {
        // Initial delayed check (8s after startup so server boots instantaneously)
        tokio::time::sleep(Duration::from_secs(8)).await;
        loop {
            let s = load_settings();
            let interval_min = s.update_check_interval_min.max(15);
            if s.update_check_enabled {
                let st = check_for_updates().await;
                if st.update_available && st.asset_url.is_some() && s.auto_update {
                    // Never interrupt an active render or critique job!
                    let active_jobs = db::list_jobs(30)
                        .into_iter()
                        .filter(|j| j.status == "running")
                        .count();
                    if active_jobs == 0 {
                        println!(
                            "[Auto-Updater] New release v{} found — downloading and installing automatically...",
                            st.latest_version.clone().unwrap_or_default()
                        );
                        match apply_update(false).await {
                            Ok(done) if done.status == "updated_pending_restart" => {
                                println!("[Auto-Updater] {} Triggering clean restart.", done.message);
                                tokio::time::sleep(Duration::from_millis(500)).await;
                                trigger_restart();
                                return;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                eprintln!("[Auto-Updater] Auto-update failed (will retry later): {e}");
                            }
                        }
                    } else {
                        let mut guard = UPDATE_STATE.lock().unwrap();
                        guard.message = format!(
                            "v{} ready for auto-update — waiting for {} active job(s) to finish.",
                            st.latest_version.unwrap_or_default(),
                            active_jobs
                        );
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(interval_min * 60)).await;
        }
    });
}
