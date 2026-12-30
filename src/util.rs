//! Shared path-safety helpers.

use std::path::{Component, Path, PathBuf};

/// Join a user-supplied relative path onto `base`, rejecting absolute paths, drive prefixes,
/// `..` traversal and NUL bytes. Never touches the filesystem.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err("Invalid path".into());
    }
    let normalized = rel.replace('\\', "/");
    let rel_path = Path::new(&normalized);
    let mut out = base.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            // ':' would be a drive letter / alternate data stream on Windows — reject on every OS.
            Component::Normal(c) if c.to_string_lossy().contains(':') => {
                return Err("Path must stay inside its folder".into());
            }
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Path must stay inside its folder".into());
            }
        }
    }
    if out == base {
        return Err("Invalid path".into());
    }
    Ok(out)
}

/// Keep only a safe file name (no directories, no control characters, bounded length).
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').to_string();
    let trimmed: String = trimmed.chars().take(120).collect();
    if trimmed.is_empty() { "file".into() } else { trimmed }
}

pub fn has_extension(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| allowed.iter().any(|a| a.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// Total size of all files under `dir` (0 if missing).
pub fn dir_size(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Absolute version of a path without resolving symlinks (and without `\\?\` prefixes).
pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Windows `CREATE_NO_WINDOW`: the double-click desktop build is a GUI-subsystem app, so every
/// console child (ffmpeg, ffprobe, nvidia-smi, yt-dlp, ollama…) would otherwise flash a black window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Video work gives way to whatever the person is doing. Their game comes first.
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;

#[cfg(unix)]
fn step_back() -> std::io::Result<()> {
    unsafe extern "C" {
        fn nice(by: i32) -> i32;
    }
    // SAFETY: `nice` only changes this new process's own priority.
    unsafe { nice(5) };
    Ok(())
}

/// A `std::process::Command` that never pops up a console window on Windows.
pub fn cmd(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the hook makes one system call and touches no memory.
        unsafe { c.pre_exec(step_back) };
    }
    c
}

/// A `tokio::process::Command` that never pops up a console window on Windows.
pub fn tokio_cmd(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut c = tokio::process::Command::new(program);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    #[cfg(unix)]
    // SAFETY: the hook makes one system call and touches no memory.
    unsafe {
        c.pre_exec(step_back)
    };
    c
}

/// A running program that takes everything it started with it. Some programs, like yt-dlp on Windows,
/// start through a small launcher, and `kill_on_drop` only stops that. Dropping this before the
/// program was waited for ends the whole family.
///
/// Read its output from the pipes and then `wait()`. Use it like the [`tokio::process::Child`] it holds.
pub struct ProcTree(tokio::process::Child);

impl ProcTree {
    pub fn new(child: tokio::process::Child) -> Self {
        ProcTree(child)
    }
}

impl std::ops::Deref for ProcTree {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ProcTree {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ProcTree {
    fn drop(&mut self) {
        // No number any more once it has ended and been waited for.
        let Some(pid) = self.0.id() else { return };
        // The launcher has to be alive for this, so its family goes first.
        #[cfg(windows)]
        let _ = cmd("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).stdin(std::process::Stdio::null()).output();
        #[cfg(not(windows))]
        {
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
            let mut family = vec![sysinfo::Pid::from_u32(pid)];
            let mut at = 0;
            while at < family.len() {
                let of = family[at];
                family.extend(sys.processes().iter().filter(|(_, p)| p.parent() == Some(of) && p.thread_kind().is_none()).map(|(id, _)| *id));
                at += 1;
            }
            for p in family.iter().skip(1).filter_map(|id| sys.process(*id)) {
                p.kill();
            }
        }
        let _ = self.0.start_kill();
    }
}

/// Validate a user-supplied remote media URL before it reaches `yt-dlp` (or any CLI tool).
/// Rejects option injection (`--exec=...`), non-http(s) schemes, whitespace and control chars.
pub fn validate_remote_media_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("Paste a full http(s):// URL".into());
    }
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL contains invalid characters".into());
    }
    let rest = &url[url.find("://").map(|i| i + 3).unwrap_or(0)..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('-') {
        return Err("URL is missing a valid host".into());
    }
    Ok(url.to_string())
}

/// `host:port` / `[v6]:port` → bare host (lowercased).
pub fn host_without_port(host: &str) -> String {
    let h = host.trim();
    if let Some(rest) = h.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_ascii_lowercase();
    }
    match h.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => name.to_ascii_lowercase(),
        _ => h.to_ascii_lowercase(),
    }
}

/// Hosts that can never be a DNS-rebinding vector: `localhost`, `*.localhost` and IP literals.
pub fn is_local_or_ip_host(host: &str) -> bool {
    let h = host_without_port(host);
    h == "localhost" || h.ends_with(".localhost") || h.parse::<std::net::IpAddr>().is_ok()
}

/// Authority (`host[:port]`) of an `Origin` header or URL, lowercased. `None` for `null` / junk.
pub fn url_authority(url: &str) -> Option<String> {
    let rest = url.trim().split_once("://")?.1;
    let auth = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    (!auth.is_empty()).then_some(auth)
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn remote_media_urls_block_option_injection() {
        assert!(validate_remote_media_url("https://www.youtube.com/watch?v=abc").is_ok());
        assert!(validate_remote_media_url("  http://twitch.tv/videos/1  ").is_ok());
        for bad in ["--exec=calc.exe", "-o /tmp/x", "file:///etc/passwd", "https://", "https://-x.com", "https://a.com/x y", "https://a.com/\n--exec", "ftp://a.com"] {
            assert!(validate_remote_media_url(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn host_classification_for_rebinding_guard() {
        assert_eq!(host_without_port("LocalHost:8420"), "localhost");
        assert_eq!(host_without_port("[::1]:8420"), "::1");
        assert_eq!(host_without_port("example.com"), "example.com");
        for ok in ["127.0.0.1:8420", "localhost", "[::1]:8420", "192.0.2.10:8420", "studio.localhost:8420"] {
            assert!(is_local_or_ip_host(ok), "{ok}");
        }
        for bad in ["evil.example:8420", "localhost.evil.example", "127.0.0.1.nip.io"] {
            assert!(!is_local_or_ip_host(bad), "{bad}");
        }
        assert_eq!(url_authority("https://Evil.Example:8443/x").as_deref(), Some("evil.example:8443"));
        assert_eq!(url_authority("null"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_dropped_program_takes_what_it_started_along() {
        let family = |of: u32| -> Vec<sysinfo::Pid> {
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
            sys.processes().iter().filter(|(_, p)| p.parent() == Some(sysinfo::Pid::from_u32(of)) && p.name().to_string_lossy().to_lowercase().starts_with(if cfg!(windows) { "ping" } else { "sleep" })).map(|(id, _)| *id).collect()
        };
        let alive = |id: sysinfo::Pid| {
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[id]), true);
            sys.process(id).is_some_and(|p| !matches!(p.status(), sysinfo::ProcessStatus::Zombie))
        };
        // A shell that starts the program that does the work, like a launcher does.
        let (shell, args) = if cfg!(windows) { ("cmd", ["/C", "ping -n 60 127.0.0.1 & echo over"]) } else { ("sh", ["-c", "sleep 60; echo over"]) };
        let start = || tokio_cmd(shell).args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).kill_on_drop(true).spawn().unwrap();
        let tree = ProcTree::new(start());
        let mut worker = None;
        for _ in 0..200 {
            worker = family(tree.id().unwrap()).first().copied();
            if worker.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let worker = worker.expect("the shell started its program");
        drop(tree);
        for _ in 0..100 {
            if !alive(worker) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("it went on without its launcher");
    }

    #[tokio::test]
    async fn a_program_that_ended_by_itself_is_left_alone() {
        let (shell, args) = if cfg!(windows) { ("cmd", ["/C", "exit 3"]) } else { ("sh", ["-c", "exit 3"]) };
        let mut tree = ProcTree::new(tokio_cmd(shell).args(args).spawn().unwrap());
        assert_eq!(tree.wait().await.unwrap().code(), Some(3));
        assert!(tree.id().is_none(), "so there's nothing to end when it's dropped");
    }

    #[test]
    fn safe_join_blocks_traversal_and_absolute_paths() {
        let base = Path::new("/srv/vault");
        assert_eq!(safe_join(base, "channels/a/note.md").unwrap(), PathBuf::from("/srv/vault/channels/a/note.md"));
        assert_eq!(safe_join(base, "./x.md").unwrap(), PathBuf::from("/srv/vault/x.md"));
        for bad in ["../etc/passwd", "a/../../b", "/etc/passwd", "\\windows\\x", "C:\\x", "", "a\0b", "."] {
            assert!(safe_join(base, bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(sanitize_filename("../../evil.mp3"), "evil.mp3");
        assert_eq!(sanitize_filename("C:\\x\\my track (1).wav"), "my track _1_.wav");
        assert_eq!(sanitize_filename(".hidden"), "hidden");
        assert_eq!(sanitize_filename("///"), "file");
    }

    #[test]
    fn extension_check() {
        assert!(has_extension(Path::new("a/b.MP3"), &["mp3", "wav"]));
        assert!(!has_extension(Path::new("a/b.exe"), &["mp3"]));
        assert!(!has_extension(Path::new("noext"), &["mp3"]));
    }
}
