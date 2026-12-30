//! Built-in GitHub Releases auto-updater: SemVer comparison, streamed download with live SSE
//! progress, mandatory `SHA256SUMS.txt` verification, executable-header checks, atomic binary
//! swap with rollback, and graceful restart once no jobs are queued or running.

use crate::config::load_settings;
use crate::db;
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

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
        progress_pct: None,
        auto_update: false,
        check_enabled: true,
        repo: "solarr-hub/cutloop".to_string(),
    })
});

static EXE: OnceLock<PathBuf> = OnceLock::new();
static RESTART_FLAG: AtomicBool = AtomicBool::new(false);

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
    pub progress_pct: Option<f64>,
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

pub fn restart_requested() -> bool {
    RESTART_FLAG.load(Ordering::SeqCst)
}

/// Graceful shutdown without restart (SIGINT / SIGTERM / Ctrl+C).
pub fn trigger_shutdown() {
    crate::jobs::request_shutdown();
}

pub fn trigger_restart() {
    RESTART_FLAG.store(true, Ordering::SeqCst);
    update_state(|st| st.message = format!("{} Restarting CutLoop...", st.message));
    trigger_shutdown();
}

/// What CutLoop runs to get its own work done. A browser or Obsidian it opened for the person isn't
/// here, and neither is anything it doesn't know. (On Windows the AI programs start through `cmd`.)
const HELPERS: &[&str] = &["ffmpeg", "ffprobe", "yt-dlp", "whisper", "ollama", "cloudflared", "claude", "codex", "agy", "cmd"];

/// A helper that's running, and when it started, because Windows uses the numbers again.
pub type Helper = (Pid, u64);

/// The helpers this CutLoop started that are still running, and everything they started in turn.
/// Another CutLoop's, or the person's own, are never among them.
pub fn helpers() -> Vec<Helper> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let Some(us) = sysinfo::get_current_pid().ok().and_then(|p| sys.process(p)) else { return Vec::new() };
    // Something older than its parent only has a parent whose number was used before.
    let started_by = |p: &sysinfo::Process| {
        let (id, since) = (p.pid(), p.start_time());
        sys.processes().values().filter(move |c| c.parent() == Some(id) && c.start_time() >= since && c.thread_kind().is_none())
    };
    let ours = |p: &&sysinfo::Process| {
        let name = p.name().to_string_lossy().to_lowercase();
        HELPERS.iter().any(|h| name.starts_with(h))
    };
    let mut found: Vec<&sysinfo::Process> = started_by(us).filter(ours).collect();
    let mut at = 0;
    while at < found.len() {
        let more: Vec<_> = started_by(found[at]).filter(|c| found.iter().all(|f| f.pid() != c.pid())).collect();
        found.extend(more);
        at += 1;
    }
    found.iter().map(|p| (p.pid(), p.start_time())).collect()
}

/// End the helpers that are still running, and the ones in `seen` that lost the program that started
/// them in the meantime.
pub fn stop_helpers(seen: &[Helper]) {
    let mut left = seen.to_vec();
    // Work that was under way may start the next one just as this one is stopped.
    for _ in 0..3 {
        left.extend(helpers());
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        left.retain(|(id, since)| sys.process(*id).is_some_and(|p| p.start_time() == *since));
        if left.is_empty() {
            return;
        }
        for p in left.iter().filter_map(|(id, _)| sys.process(*id)) {
            p.kill();
        }
    }
}

/// Where this program is saved. `main` asks first thing, because after an update has swapped the
/// file, Linux answers with the old copy's new name.
pub fn exe() -> Option<PathBuf> {
    if EXE.get().is_none()
        && let Ok(p) = std::env::current_exe()
    {
        let _ = EXE.set(p);
    }
    EXE.get().cloned()
}

/// Start the copy that's saved now, with the words this one was started with.
pub fn start_again(args: &[String]) {
    let Some(exe) = exe() else { return };
    let mut next = std::process::Command::new(exe);
    next.args(args);
    // Become it, instead of starting a second one: the terminal closes when this one ends, and
    // would take the new one with it.
    #[cfg(target_os = "linux")]
    let failed = {
        use std::os::unix::process::CommandExt;
        Some(next.exec())
    };
    #[cfg(not(target_os = "linux"))]
    let failed = next.spawn().err();
    if let Some(e) = failed {
        tracing::error!(error = %e, "couldn't start CutLoop again. Open it yourself");
    }
}

pub fn target_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("cutloop-windows-x86_64.exe"),
        ("linux", "x86_64") => Some("cutloop-linux-x86_64"),
        ("linux", "aarch64") => Some("cutloop-linux-arm64"),
        ("macos", "aarch64") => Some("cutloop-macos-arm64"),
        ("macos", "x86_64") => Some("cutloop-macos-x86_64"),
        _ => None,
    }
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let main = clean.split(['-', '+']).next().unwrap_or(clean);
    let parts: Vec<&str> = main.split('.').collect();
    let major = parts.first()?.parse::<u64>().ok()?;
    let minor = parts.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// Pre-releases (`-rc1`) sort below the same final version.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) if l != c => l > c,
        (Some(_), Some(_)) => {
            let pre = |s: &str| s.trim().trim_start_matches(['v', 'V']).contains('-');
            pre(current) && !pre(latest)
        }
        _ => false,
    }
}

/// Find `asset`'s hash in a `sha256sum` style listing (`<hash>  <file>` or `<hash> *<file>`).
pub fn parse_sha256sums(text: &str, asset: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?.trim().to_lowercase();
        let file = it.next()?.trim().trim_start_matches('*');
        (file == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
    })
}

pub fn cleanup_old_binary() {
    if let Some(exe) = exe() {
        for suffix in ["old", "new"] {
            let p = PathBuf::from(format!("{}.{suffix}", exe.display()));
            if p.exists() {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

pub fn get_status() -> UpdateStatus {
    let s = load_settings();
    let mut st = UPDATE_STATE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    st.auto_update = s.auto_update;
    st.check_enabled = s.update_check_enabled;
    st.repo = s.update_repo;
    st
}

/// Mutate the shared status and broadcast it to every Studio tab.
fn update_state(f: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
    let snapshot = {
        let mut st = UPDATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut st);
        st.clone()
    };
    crate::events::publish("update", serde_json::to_value(&snapshot).unwrap_or(json!({})));
    snapshot
}

fn http_client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10))
        .user_agent(format!("CutLoop/{CURRENT_VERSION}"))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

fn fail(now: Option<String>, msg: String) -> UpdateStatus {
    update_state(|st| {
        st.status = "error".into();
        st.progress_pct = None;
        if now.is_some() {
            st.last_checked_at = now;
        }
        st.message = msg;
    })
}

pub async fn check_for_updates() -> UpdateStatus {
    let s = load_settings();
    let repo = s.update_repo.trim().trim_matches('/').to_string();
    let now = Utc::now().to_rfc3339();
    let wanted_asset = target_asset_name();
    update_state(|st| {
        st.status = "checking".into();
        st.repo = repo.clone();
        st.auto_update = s.auto_update;
        st.check_enabled = s.update_check_enabled;
    });
    let client = match http_client(20) {
        Ok(c) => c,
        Err(e) => return fail(Some(now), e),
    };
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let resp = match client.get(&url).header("Accept", "application/vnd.github+json").send().await {
        Ok(r) => r,
        Err(e) => return fail(Some(now), format!("Update check failed (offline?): {e}")),
    };
    let code = resp.status();
    if code.as_u16() == 404 {
        return update_state(|st| {
            st.status = "up_to_date".into();
            st.last_checked_at = Some(now.clone());
            st.update_available = false;
            st.message = format!("No published GitHub release found yet for {repo} (running v{CURRENT_VERSION}).");
        });
    }
    if !code.is_success() {
        return fail(Some(now), format!("GitHub API returned HTTP {code}"));
    }
    let rel = match resp.json::<GhRelease>().await {
        Ok(r) => r,
        Err(e) => return fail(Some(now), format!("Invalid GitHub release payload: {e}")),
    };
    let latest = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
    let newer = is_newer(&latest, CURRENT_VERSION);
    let matched_asset = wanted_asset.and_then(|name| rel.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone()));
    update_state(|st| {
        st.latest_version = Some(latest.clone());
        st.update_available = newer;
        st.release_url = rel.html_url.clone();
        st.release_notes = rel.body.as_ref().map(|b| b.chars().take(1200).collect());
        st.asset_name = wanted_asset.map(|s| s.to_string());
        st.asset_url = matched_asset.clone();
        st.last_checked_at = Some(now.clone());
        st.progress_pct = None;
        if newer && matched_asset.is_some() {
            st.status = "update_available".into();
            st.message = format!("CutLoop v{latest} is available (running v{CURRENT_VERSION}).");
        } else if newer {
            st.status = "update_building".into();
            st.message = format!("Release v{latest} found, but the {}/{} binary is still building or unavailable.", std::env::consts::OS, std::env::consts::ARCH);
        } else {
            st.status = "up_to_date".into();
            st.message = format!("You are up to date (v{CURRENT_VERSION}).");
        }
    })
}

pub fn verify_binary_magic(bytes: &[u8]) -> Result<(), String> {
    verify_binary_magic_for(std::env::consts::OS, bytes)
}

pub fn verify_binary_magic_for(os: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 1024 * 100 {
        return Err(format!("Downloaded file too small ({} bytes) — aborting update.", bytes.len()));
    }
    let ok = match os {
        "windows" => &bytes[0..2] == b"MZ",
        "linux" => &bytes[0..4] == b"\x7fELF",
        "macos" => matches!(bytes[0..4], [0xCF, 0xFA, 0xED, 0xFE] | [0xCE, 0xFA, 0xED, 0xFE] | [0xCA, 0xFE, 0xBA, 0xBE]),
        _ => true,
    };
    if ok { Ok(()) } else { Err(format!("Downloaded file is not a valid {os} executable — aborting update.")) }
}

async fn fetch_expected_sha256(client: &Client, repo: &str, tag: &str, asset_name: &str) -> Option<String> {
    let url = format!("https://github.com/{repo}/releases/download/{tag}/SHA256SUMS.txt");
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    parse_sha256sums(&resp.text().await.ok()?, asset_name)
}

pub async fn apply_update(force: bool) -> Result<UpdateStatus, String> {
    let status = check_for_updates().await;
    if !status.update_available && !force {
        return Ok(status);
    }
    let asset_name = status.asset_name.clone().ok_or_else(|| format!("No prebuilt binary target for {}/{}", std::env::consts::OS, std::env::consts::ARCH))?;
    let asset_url = status.asset_url.clone().ok_or_else(|| "Release binary asset is not available yet — GitHub Actions may still be building it.".to_string())?;
    let latest_ver = status.latest_version.clone().unwrap_or_else(|| "latest".to_string());
    update_state(|st| {
        st.status = "downloading".into();
        st.progress_pct = Some(0.0);
        st.message = format!("Downloading CutLoop v{latest_ver} ({asset_name})...");
    });

    let client = http_client(600)?;
    // Verify the checksum listing exists *before* downloading tens of MB.
    let tag_v = format!("v{}", latest_ver.trim_start_matches(['v', 'V']));
    let expected_sha = fetch_expected_sha256(&client, &status.repo, &tag_v, &asset_name).await.ok_or_else(|| {
        let e = format!("SHA256SUMS.txt for {asset_name} is missing from release {tag_v} — refusing an unverifiable update.");
        fail(None, e.clone());
        e
    })?;

    let mut resp = client.get(&asset_url).send().await.map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(fail(None, format!("Download failed with HTTP {}", resp.status())).message);
    }
    let total = resp.content_length().unwrap_or(0);
    let mut bytes: Vec<u8> = Vec::with_capacity(total as usize);
    let mut last_pct = -10.0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("Failed reading update bytes: {e}"))? {
        bytes.extend_from_slice(&chunk);
        if total > 0 {
            let pct = (bytes.len() as f64 / total as f64 * 100.0).min(100.0);
            if pct - last_pct >= 5.0 {
                last_pct = pct;
                update_state(|st| st.progress_pct = Some((pct * 10.0).round() / 10.0));
            }
        }
    }

    verify_binary_magic(&bytes).map_err(|e| fail(None, e).message)?;
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if actual_sha != expected_sha {
        return Err(fail(None, format!("SHA-256 mismatch! Expected {expected_sha}, got {actual_sha}")).message);
    }

    // Atomic binary swap (works on Windows and Linux/macOS) with rollback.
    let current_exe = exe().ok_or("I can't tell where CutLoop is saved, so I can't replace it.")?;
    let new_path = PathBuf::from(format!("{}.new", current_exe.display()));
    let backup_path = PathBuf::from(format!("{}.old", current_exe.display()));
    fs::write(&new_path, &bytes).map_err(|e| format!("Failed writing staged binary (check folder permissions): {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&new_path, fs::Permissions::from_mode(0o755));
    }
    let _ = fs::remove_file(&backup_path);
    if let Err(e) = fs::rename(&current_exe, &backup_path) {
        let _ = fs::remove_file(&new_path);
        return Err(fail(None, format!("Failed moving active binary to backup: {e}")).message);
    }
    if let Err(e) = fs::rename(&new_path, &current_exe) {
        let _ = fs::rename(&backup_path, &current_exe);
        return Err(fail(None, format!("Failed activating updated binary (rolled back safely): {e}")).message);
    }
    Ok(update_state(|st| {
        st.status = "updated_pending_restart".into();
        st.update_available = false;
        st.progress_pct = Some(100.0);
        st.message = format!("CutLoop v{latest_ver} is installed.");
    }))
}

/// What `cutloop update` says at the end, and whether it went well. Nothing restarts by itself there.
pub fn outcome(st: &UpdateStatus) -> Result<String, String> {
    match st.status.as_str() {
        "error" => Err(st.message.clone()),
        // As a Linux service there's no window to close.
        "updated_pending_restart" if std::path::Path::new("/etc/systemd/system/cutloop.service").exists() => Ok(format!("{} To start using it: sudo systemctl restart cutloop", st.message)),
        "updated_pending_restart" => Ok(format!("{} If CutLoop is open, close it and open it again.", st.message)),
        _ => Ok(st.message.clone()),
    }
}

pub fn spawn_background_watcher() {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        loop {
            let s = load_settings();
            let interval_min = s.update_check_interval_min.max(15);
            if s.update_check_enabled {
                let st = check_for_updates().await;
                if st.update_available && st.asset_url.is_some() && s.auto_update {
                    // Never interrupt an active render, critique or harvest job.
                    let active = db::count_active_jobs();
                    if active == 0 {
                        tracing::info!(version = ?st.latest_version, "auto-updater installing new release");
                        match apply_update(false).await {
                            Ok(done) if done.status == "updated_pending_restart" => {
                                tracing::info!("{} Restarting CutLoop.", done.message);
                                tokio::time::sleep(Duration::from_millis(500)).await;
                                trigger_restart();
                                return;
                            }
                            Ok(_) => {}
                            Err(e) => tracing::warn!(error = %e, "auto-update failed (will retry later)"),
                        }
                    } else {
                        update_state(|g| {
                            g.message = format!("v{} ready for auto-update — waiting for {active} active job(s) to finish.", st.latest_version.clone().unwrap_or_default());
                        });
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(interval_min * 60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering() {
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("0.3"), Some((0, 3, 0)));
        assert_eq!(parse_semver("2.0.0-rc.1+build5"), Some((2, 0, 0)));
        assert_eq!(parse_semver("garbage"), None);
        assert!(is_newer("0.3.0", "0.2.0"));
        assert!(is_newer("v0.10.0", "0.9.9"), "numeric, not lexicographic");
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(is_newer("1.0.0", "1.0.0-rc1"), "final beats its pre-release");
        assert!(!is_newer("1.0.0-rc2", "1.0.0"));
        assert!(!is_newer("bad", "0.1.0"));
    }

    #[test]
    fn sha256sums_parsing() {
        let h = "a".repeat(64);
        let txt = format!("{h}  cutloop-linux-x86_64\n{}  *cutloop-windows-x86_64.exe\nshort  cutloop-macos-arm64\n", "B".repeat(64));
        assert_eq!(parse_sha256sums(&txt, "cutloop-linux-x86_64"), Some(h));
        assert_eq!(parse_sha256sums(&txt, "cutloop-windows-x86_64.exe"), Some("b".repeat(64)));
        assert_eq!(parse_sha256sums(&txt, "cutloop-macos-arm64"), None, "malformed hash rejected");
        assert_eq!(parse_sha256sums(&txt, "missing"), None);
    }

    #[test]
    fn binary_magic_checks() {
        let mut pe = vec![0u8; 200 * 1024];
        pe[0] = b'M';
        pe[1] = b'Z';
        assert!(verify_binary_magic_for("windows", &pe).is_ok());
        assert!(verify_binary_magic_for("linux", &pe).is_err());
        let mut elf = vec![0u8; 200 * 1024];
        elf[..4].copy_from_slice(b"\x7fELF");
        assert!(verify_binary_magic_for("linux", &elf).is_ok());
        let mut macho = vec![0u8; 200 * 1024];
        macho[..4].copy_from_slice(&[0xCF, 0xFA, 0xED, 0xFE]);
        assert!(verify_binary_magic_for("macos", &macho).is_ok());
        assert!(verify_binary_magic_for("windows", b"MZ").unwrap_err().contains("too small"));
    }

    /// An update moves the running program aside. Run by `the_saved_path_survives_an_update` in a
    /// copy of this test program, so the real one stays where it is.
    #[test]
    fn swapped_while_running() {
        if std::env::var_os("CUTLOOP_SWAP_ME").is_none() {
            return;
        }
        let real = exe().unwrap();
        let old = PathBuf::from(format!("{}.old", real.display()));
        fs::rename(&real, &old).unwrap();
        fs::copy(&old, &real).unwrap();
        assert_eq!(exe().unwrap(), real);
        cleanup_old_binary();
        assert!(real.is_file(), "the new one stays");
        println!("swapped");
    }

    #[test]
    fn the_saved_path_survives_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join(if cfg!(windows) { "cutloop.exe" } else { "cutloop" });
        fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let out = std::process::Command::new(&copy).args(["--exact", "updater::tests::swapped_while_running", "--nocapture"]).env("CUTLOOP_SWAP_ME", "1").output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("swapped"), "{said}");
    }

    /// The helper in `closing_stops_what_we_started_and_nothing_else`: this test program under
    /// another name, which starts one more of itself and then does nothing.
    #[test]
    fn pretend_helper() {
        let Some(more) = std::env::var_os("CUTLOOP_HELPER") else { return };
        if more == "2" {
            let mut next = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "updater::tests::pretend_helper", "--nocapture"]).env("CUTLOOP_HELPER", "1").spawn().unwrap();
            println!("next {}", next.id());
            let _ = next.wait();
        }
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn closing_stops_what_we_started_and_nothing_else() {
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};
        struct Stop(Child);
        impl Drop for Stop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let start = |name: &str, more: &str| {
            let copy = dir.path().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
            Stop(Command::new(copy).args(["--exact", "updater::tests::pretend_helper", "--nocapture"]).env("CUTLOOP_HELPER", more).stdout(Stdio::piped()).spawn().unwrap())
        };
        let (mut tool, mut browser) = (start("yt-dlp", "2"), start("msedge", "1"));
        let lines = BufReader::new(tool.0.stdout.take().unwrap()).lines().map_while(Result::ok);
        let next: u32 = lines.into_iter().find_map(|l| l.rsplit_once("next ")?.1.trim().parse().ok()).unwrap();

        let seen = helpers();
        let ids: Vec<u32> = seen.iter().map(|(p, _)| p.as_u32()).collect();
        assert!(ids.contains(&tool.0.id()) && ids.contains(&next), "the launcher and what it launched: {ids:?}");
        assert!(!ids.contains(&browser.0.id()), "a browser is the person's");

        // The launcher goes first, as it does when its job is dropped. The rest is still found.
        tool.0.kill().unwrap();
        tool.0.wait().unwrap();
        let mine: Vec<Helper> = seen.into_iter().filter(|(p, _)| [tool.0.id(), next].contains(&p.as_u32())).collect();
        stop_helpers(&mine);
        let mut sys = System::new();
        for _ in 0..50 {
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
            if sys.process(Pid::from_u32(next)).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(sys.process(Pid::from_u32(next)).is_none(), "nothing is left behind");
        assert!(browser.0.try_wait().unwrap().is_none(), "the browser stays open");
    }

    #[test]
    fn the_update_command_tells_the_truth() {
        let st = |status: &str, message: &str| UpdateStatus { status: status.into(), message: message.into(), ..UPDATE_STATE.lock().unwrap().clone() };
        assert_eq!(outcome(&st("error", "I couldn't look.")), Err("I couldn't look.".into()));
        assert_eq!(outcome(&st("up_to_date", "You are up to date.")), Ok("You are up to date.".into()));
        let done = outcome(&st("updated_pending_restart", "CutLoop v9 is installed.")).unwrap();
        assert!((done.contains("open it again") || done.contains("systemctl restart")) && !done.contains("Restarting"), "{done}");
    }

    #[test]
    fn asset_names_match_release_workflow() {
        let wf = include_str!("../.github/workflows/release.yml");
        for name in ["cutloop-windows-x86_64.exe", "cutloop-linux-x86_64", "cutloop-linux-arm64", "cutloop-macos-arm64", "cutloop-macos-x86_64"] {
            assert!(wf.contains(name), "release.yml must publish {name}");
        }
        assert!(wf.contains("SHA256SUMS.txt"));
    }
}
