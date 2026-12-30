//! One-click dependency auto-installer used by the Setup Wizard and `cutloop setup`.
//!
//! Installs everything CutLoop needs to run fully local AI: FFmpeg, yt-dlp, Ollama, Whisper
//! speech-to-text (whisper.cpp + model) and hardware-matched Ollama models — plus optional
//! `cloudflared` for phone access.
//!
//! Safety rules:
//! * Only fixed official HTTPS sources (GitHub releases of each project, Hugging Face, Ollama).
//! * Every download is SHA-256 verified against the project's published checksum file or the
//!   GitHub release-asset digest. Anything without a published checksum is refused.
//! * Portable tools go into `CUTLOOP_HOME/tools/` (no admin rights, nothing system-wide).
//!   On Windows, Ollama uses the official `winget` package when `winget` is available.
//! * Archives are extracted with zip-slip protection.

use crate::config::{Settings, load_settings, root_dir, save_env_updates};
use crate::jobs::JobCtx;
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::AsyncWriteExt;

pub const OLLAMA_URL: &str = "http://127.0.0.1:11434";
const WHISPER_MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin";

/// Nothing new for this long and a download has stopped. There's no limit on how long one may take, as
/// long as it moves: some people wait hours for a big model.
const STALL: Duration = Duration::from_secs(180);
/// Between tries.
const PAUSE: Duration = Duration::from_secs(5);

static MANAGED_OLLAMA: LazyLock<Mutex<Option<Child>>> = LazyLock::new(|| Mutex::new(None));

// ---------------------------------------------------------------------------
// What went wrong, in words
// ---------------------------------------------------------------------------

/// Why a part didn't install. `Say` is already in words for the person. `Raw` came from a program or
/// the system: it goes in the log, and [`Trouble::plain`] finds words for it.
#[derive(Debug, PartialEq)]
enum Trouble {
    Say(String),
    Raw(String),
}

impl From<String> for Trouble {
    fn from(e: String) -> Self {
        Trouble::Raw(e)
    }
}

impl From<&str> for Trouble {
    fn from(e: &str) -> Self {
        Trouble::Raw(e.into())
    }
}

impl From<std::io::Error> for Trouble {
    fn from(e: std::io::Error) -> Self {
        Trouble::Raw(e.to_string())
    }
}

const OFFLINE: &str = "The internet didn't answer. Check that you're online, then try again.";
const DROPPED: &str = "The download stopped partway. Check your internet, then try again.";
const WAIT: &str = "The site it comes from is asking your connection to wait. Try again in an hour.";
const NOT_THERE: &str = "The site it comes from didn't have it just now. Try again later.";
const NO_ROOM: &str = "There isn't enough room on the disk. Make some space, then try again.";
const NO_PROOF: &str = "Its makers haven't published a way to check this file, so CutLoop won't use it. Try again later.";
const NOT_REAL: &str = "What arrived wasn't the file its makers published, so CutLoop threw it away. Try again.";
const NO_BUILD: &str = "There's no version of it for this kind of computer right now. Try again another day.";

/// `raw` for the log, `say` for the person.
fn told(raw: impl std::fmt::Display, say: &str) -> Trouble {
    tracing::warn!("{raw}");
    Trouble::Say(say.into())
}

impl Trouble {
    fn plain(self) -> String {
        let e = match self {
            Trouble::Say(s) => return s,
            Trouble::Raw(e) => e,
        };
        tracing::warn!("install: {e}");
        let l = e.to_lowercase();
        let has = |w: &[&str]| w.iter().any(|x| l.contains(x));
        // The system's own words can be in any language, but the numbers are always there.
        if has(&["(os error 112)", "(os error 39)", "(os error 28)", "no space left", "not enough space"]) {
            NO_ROOM.into()
        } else if has(&["(os error 5)", "(os error 13)", "(os error 32)", "(os error 225)", "access is denied", "permission denied"]) {
            "Something on this computer stopped CutLoop from saving it. That's often the antivirus. Try again, and if it keeps happening, allow CutLoop's folder there.".into()
        } else {
            "It didn't work this time. Try again.".into()
        }
    }
}

/// What each part is called on the page.
pub fn part_name(id: &str) -> &'static str {
    match id {
        "ffmpeg" => "Video engine",
        "yt_dlp" => "Link downloader",
        "whisper" => "Listener",
        "ollama" => "AI engine",
        "models" => "AI models",
        "cloudflared" => "Cloudflare's program",
        "obsidian" => "Obsidian",
        _ => "Something else",
    }
}

// ---------------------------------------------------------------------------
// Tool locations
// ---------------------------------------------------------------------------

pub fn tools_dir() -> PathBuf {
    root_dir().join("tools")
}

pub fn tools_bin() -> PathBuf {
    tools_dir().join("bin")
}

pub fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

/// Folders CutLoop searches for tools in addition to `PATH` (where installers put them).
pub fn extra_tool_dirs() -> Vec<PathBuf> {
    let t = tools_dir();
    let mut v = vec![tools_bin(), t.join("ollama"), t.join("ollama").join("bin")];
    if cfg!(windows) {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            v.push(local.join("Microsoft").join("WinGet").join("Links"));
            v.push(local.join("Programs").join("Ollama"));
        }
    } else if cfg!(target_os = "macos") {
        // Homebrew keeps the FFmpeg that can draw captions out of its usual folder, so it goes first.
        for brew in ["/opt/homebrew", "/usr/local"] {
            v.push(PathBuf::from(brew).join("opt/ffmpeg-full/bin"));
        }
        for brew in ["/opt/homebrew", "/usr/local"] {
            v.push(PathBuf::from(brew).join("bin"));
        }
    } else if let Ok(home) = std::env::var("HOME") {
        v.push(PathBuf::from(home).join(".local").join("bin"));
    }
    v
}

/// When a program lacks a part it needs, Windows puts a box on the screen and keeps the program waiting
/// until somebody closes it. Without the box it ends right away and says why, so CutLoop can tell the
/// person itself. Every program CutLoop starts takes this over from it.
fn fail_quietly() {
    #[cfg(windows)]
    {
        const NO_BOX: u32 = 1; // SEM_FAILCRITICALERRORS
        // SAFETY: both only read or set a number that belongs to this process.
        unsafe { SetErrorMode(GetErrorMode() | NO_BOX) };
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetErrorMode() -> u32;
    fn SetErrorMode(mode: u32) -> u32;
}

/// Prepend the tool folders to `PATH` so tools installed later (while CutLoop runs) are found
/// by every subprocess without a restart.
///
/// Must be called once from `main()` before any other thread exists.
pub fn prepare_tool_path() {
    fail_quietly();
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = extra_tool_dirs();
    for p in std::env::split_paths(&current) {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    if let Ok(joined) = std::env::join_paths(dirs) {
        // SAFETY: called at the very start of `main()`, before the Tokio runtime or any other
        // thread is created, so no concurrent environment access is possible.
        unsafe { std::env::set_var("PATH", joined) };
    }
}

/// Locate an executable on `PATH` or in CutLoop's tool folders.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let file = exe_name(name);
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(extra_tool_dirs())
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

/// Does this FFmpeg have a filter? Some builds leave out `ass`, which draws the captions.
/// Homebrew's plain `ffmpeg` is one of them.
fn has_filter(ffmpeg: &Path, name: &str) -> bool {
    crate::util::cmd(ffmpeg)
        .args(["-hide_banner", "-h", &format!("filter={name}")])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim() == format!("Filter {name}")))
}

/// FFmpeg is here, and it can do everything CutLoop asks of it.
pub fn ffmpeg_ready() -> bool {
    // Only a yes is remembered, so installing a better one is noticed.
    static GOOD: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let (Some(ffmpeg), Some(_)) = (find_tool("ffmpeg"), find_tool("ffprobe")) else { return false };
    let mut good = GOOD.lock().unwrap_or_else(|p| p.into_inner());
    if good.as_ref() != Some(&ffmpeg) && has_filter(&ffmpeg, "ass") {
        *good = Some(ffmpeg.clone());
    }
    good.as_ref() == Some(&ffmpeg)
}

fn whisper_dir() -> PathBuf {
    tools_dir().join("whisper")
}

fn whisper_model_path() -> PathBuf {
    whisper_dir().join("ggml-base.bin")
}

/// Find the whisper.cpp CLI inside `dir`. Prefers `whisper-cli`: in current builds `main` is a
/// deprecated stub that only prints "use whisper-cli instead" and transcribes nothing.
pub fn find_whisper_cli(dir: &Path) -> Option<PathBuf> {
    let files: Vec<PathBuf> = walkdir::WalkDir::new(dir).max_depth(4).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.into_path()).collect();
    let named = |n: &str| files.iter().find(|p| p.file_name().map(|f| f.to_string_lossy() == n).unwrap_or(false)).cloned();
    named(&exe_name("whisper-cli")).or_else(|| named(&exe_name("main")))
}

/// The listener is installed: both the program and its speech model are where the settings say, and
/// the program starts.
pub fn whisper_ready() -> bool {
    let s = load_settings();
    // A config pointing at the deprecated `main` stub (with `whisper-cli` next to it) needs repair.
    let stub = Path::new(&s.whisper_cpp_bin).file_stem().is_some_and(|n| n == "main")
        && Path::new(&s.whisper_cpp_bin).with_file_name(exe_name("whisper-cli")).is_file();
    let model_ok = !s.whisper_cpp_model.is_empty() && Path::new(&s.whisper_cpp_model).is_file();
    !stub && model_ok && listener_file(&s.whisper_cpp_bin).is_some_and(|b| listener_starts(&b))
}

/// The program a setting means: a file, or a name to look up.
fn listener_file(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() {
        return None;
    }
    Some(PathBuf::from(bin)).filter(|p| p.is_file()).or_else(|| find_tool(bin))
}

/// Listener programs that were tried, and whether they start on this computer. Remembered until
/// CutLoop closes, so a page doesn't start one every time it's opened. A changed file is a new program.
type Tried = HashMap<(PathBuf, u64, Option<SystemTime>), bool>;
static TRIED: LazyLock<Mutex<Tried>> = LazyLock::new(Default::default);

fn tried_key(bin: &Path) -> (PathBuf, u64, Option<SystemTime>) {
    let m = std::fs::metadata(bin).ok();
    (bin.to_path_buf(), m.as_ref().map_or(0, |m| m.len()), m.and_then(|m| m.modified().ok()))
}

fn remember_listener(bin: &Path, starts: bool) {
    TRIED.lock().unwrap_or_else(|p| p.into_inner()).insert(tried_key(bin), starts);
}

/// Only CutLoop's own copy is started to find out. One the person set up is believed until a listen
/// shows it can't start.
fn listener_starts(bin: &Path) -> bool {
    let mut tried = TRIED.lock().unwrap_or_else(|p| p.into_inner());
    let key = tried_key(bin);
    if let Some(known) = tried.get(&key) {
        return *known;
    }
    if !bin.starts_with(tools_dir()) {
        return true;
    }
    let why = match crate::util::cmd(bin).arg("--help").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Err(e) => cannot_start(Err(&e)),
        Ok(mut child) => {
            let from = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => break cannot_start(Ok(status)),
                    Ok(None) if from.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(20)),
                    // Slow isn't broken. The first listen will tell.
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                }
            }
        }
    };
    if let Some(why) = why {
        tracing::warn!(program = %bin.display(), "the listener can't start: {why}");
    }
    tried.insert(key, why.is_none());
    why.is_none()
}

/// A listen just ran. If the program couldn't even start, say why, and stop calling it installed so
/// it's offered again.
pub fn listener_trouble(bin: &str, run: Result<std::process::ExitStatus, &std::io::Error>) -> Option<&'static str> {
    let why = cannot_start(run)?;
    if let Some(file) = listener_file(bin) {
        remember_listener(&file, false);
    }
    Some(why)
}

/// Why a program can't start here, if that's what happened. It won't start next time either.
/// Anything else that goes wrong says nothing about the program, like running out of memory.
fn cannot_start(run: Result<std::process::ExitStatus, &std::io::Error>) -> Option<&'static str> {
    const BLOCKED: &str = "Something on this computer won't let the listener start. That's often the antivirus. Allow CutLoop's folder there, then try again.";
    const WRONG: &str = "This copy of the listener doesn't fit this computer. Try again to get a new one.";
    const OLD: &str = "This computer's processor is too old for the listener.";
    const LACKS: &str = if cfg!(windows) {
        "Windows is missing a free part from Microsoft that the listener needs, called Visual C++ Redistributable. Get it from https://aka.ms/vs/17/release/vc_redist.x64.exe and install it, then try again."
    } else {
        "This computer is missing a system library that the listener needs."
    };
    match run {
        Err(e) => match (cfg!(windows), e.raw_os_error()?) {
            (true, 5 | 225 | 1260 | 4551) | (false, 13) => Some(BLOCKED),
            (true, 193 | 216) | (false, 8) => Some(WRONG),
            _ => None,
        },
        #[cfg(windows)]
        Ok(s) => match s.code()? as u32 {
            0xC000_0135 | 0xC000_0139 => Some(LACKS),
            0xC000_007B => Some(WRONG),
            0xC000_001D => Some(OLD),
            0xC000_0022 => Some(BLOCKED),
            _ => None,
        },
        #[cfg(not(windows))]
        Ok(s) => {
            use std::os::unix::process::ExitStatusExt;
            match (s.signal(), s.code()) {
                // SIGILL
                (Some(4), _) => Some(OLD),
                (_, Some(127)) => Some(LACKS),
                _ => None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// `qwen3` → `qwen3:latest` (how Ollama lists untagged models).
pub fn normalize_model(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    if n.contains(':') { n } else { format!("{n}:latest") }
}

/// Download size in GB, from Ollama's own registry (for disk checks and the setup page).
pub fn approx_model_gb(name: &str) -> f64 {
    let n = normalize_model(name);
    let table: &[(&str, f64)] = &[
        ("qwen3-vl:2b-instruct", 1.93),
        ("qwen3-vl:4b-instruct", 3.34),
        ("qwen3-vl:8b-instruct", 6.19),
        ("qwen3.5:2b", 2.68),
        ("qwen3.5:4b", 3.32),
        ("qwen3.5:9b", 6.55),
        ("qwen3.6:27b", 17.77),
        ("qwen3.6:35b-a3b", 22.62),
        ("gemma4:12b-it-qat", 7.15),
        ("gemma4:26b-a4b-it-qat", 15.63),
        ("ministral-3:3b", 2.95),
        ("ministral-3:8b", 6.02),
        ("qwen2.5vl:3b", 3.2),
        ("qwen2.5vl:7b", 6.0),
        ("qwen3:4b", 2.5),
        ("qwen3:8b", 5.2),
        ("qwen3:14b", 9.3),
        ("qwen3:30b-a3b", 18.56),
        ("qwen3:32b", 20.0),
    ];
    table.iter().find(|(k, _)| *k == n).map(|(_, v)| *v).unwrap_or(8.0)
}

/// Pick the editor + vision models for this machine (Ollama names), from the hardware tier.
pub fn recommended_models(tier_id: &str) -> (String, String) {
    let tiers = crate::onboarding::model_tiers();
    let tier = tiers.iter().find(|t| t["id"] == tier_id);
    match tier {
        Some(t) if t["provider"] == "ollama" => (
            t["editor_model"].as_str().unwrap_or("qwen3.5:4b").to_string(),
            t["vision_model"].as_str().unwrap_or("qwen3.5:4b").to_string(),
        ),
        // Non-Ollama tiers (llama.cpp / vLLM / cloud) still get a solid local Ollama fallback.
        _ if tier_id.starts_with("cluster") => ("qwen3.6:27b".into(), "qwen3.6:27b".into()),
        _ => ("qwen3-vl:2b-instruct".into(), "qwen3-vl:2b-instruct".into()),
    }
}

/// Is this role set to Ollama? Anything else is an AI the person set up themselves.
pub fn uses_ollama(provider: &str) -> bool {
    provider.is_empty() || provider.eq_ignore_ascii_case("ollama")
}

/// The Ollama here. An empty address was never anybody's choice.
fn local_ollama(url: &str) -> bool {
    url.is_empty() || url.contains("127.0.0.1:11434") || url.contains("localhost:11434")
}

/// Has the person set up an AI of their own to write with? Installing one here leaves it in charge.
pub fn own_ai(s: &Settings) -> bool {
    !uses_ollama(&s.editor_provider) || !local_ollama(&s.editor_base_url)
}

/// Does the Ollama here have the models CutLoop is set to ask for? With any other AI there's
/// nothing to check.
fn saved_models_here(s: &Settings, have: &[String]) -> bool {
    let ok = |provider: &str, url: &str, model: &str| !uses_ollama(provider) || !local_ollama(url) || have.contains(&normalize_model(model));
    !uses_ollama(&s.editor_provider) || (ok(&s.editor_provider, &s.editor_base_url, &s.editor_model) && ok(&s.vision_provider, &s.vision_base_url, &s.vision_model))
}

/// What to save once the models are here. An AI the person set up themselves keeps its address and
/// key, unless they asked for these models by name.
fn model_settings(s: &Settings, editor: (&str, bool), vision: (&str, bool)) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for (role, provider, url, (model, named)) in [("EDITOR", &s.editor_provider, &s.editor_base_url, editor), ("VISION", &s.vision_provider, &s.vision_base_url, vision)] {
        if named || (uses_ollama(provider) && local_ollama(url)) {
            env.insert(format!("{role}_PROVIDER"), "ollama".to_string());
            env.insert(format!("{role}_BASE_URL"), format!("{OLLAMA_URL}/v1"));
            env.insert(format!("{role}_API_KEY"), "ollama".to_string());
            env.insert(format!("{role}_MODEL"), model.to_string());
        }
    }
    env
}

/// Fallback chain if a model name is not in the Ollama library (e.g. renamed upstream).
fn model_fallbacks(primary: &str, vision: bool) -> Vec<String> {
    let mut v = vec![primary.to_string()];
    let extra: &[&str] = if vision { &["qwen3-vl:4b-instruct", "qwen2.5vl:3b", "qwen3-vl:2b-instruct"] } else { &["qwen3-vl:4b-instruct", "qwen3:4b", "qwen3-vl:2b-instruct"] };
    for e in extra {
        if !v.iter().any(|x| normalize_model(x) == normalize_model(e)) {
            v.push((*e).to_string());
        }
    }
    v
}

fn client() -> reqwest::ClientBuilder {
    Client::builder().connect_timeout(Duration::from_secs(10)).user_agent(format!("CutLoop/{} installer", crate::updater::CURRENT_VERSION))
}

async fn http(timeout_s: u64) -> Result<Client, String> {
    client().timeout(Duration::from_secs(timeout_s)).build().map_err(|e| e.to_string())
}

/// Ask a site something small. A hiccup gets two more tries. Being told to wait doesn't, because
/// asking again only makes the wait longer.
async fn look_up(req: reqwest::RequestBuilder, pause: Duration) -> Result<reqwest::Response, Trouble> {
    let mut tries = 0;
    loop {
        tries += 1;
        let why = match req.try_clone().ok_or("this request can't be repeated")?.send().await {
            Ok(r) if r.status().is_success() || r.status().is_redirection() => return Ok(r),
            Ok(r) => {
                let why = format!("{} answered {}", r.url(), r.status());
                match r.status().as_u16() {
                    403 | 429 => return Err(told(why, WAIT)),
                    500..=599 => told(why, NOT_THERE),
                    _ => return Err(told(why, NOT_THERE)),
                }
            }
            Err(e) => told(e, OFFLINE),
        };
        if tries == 3 {
            return Err(why);
        }
        tokio::time::sleep(pause).await;
    }
}

pub async fn ollama_alive() -> bool {
    // Windows takes two seconds to say nobody's there. Somebody who is answers at once.
    match Client::builder().connect_timeout(Duration::from_millis(300)).timeout(Duration::from_millis(1500)).build() {
        Ok(c) => c.get(format!("{OLLAMA_URL}/api/tags")).send().await.map(|r| r.status().is_success()).unwrap_or(false),
        Err(_) => false,
    }
}

pub async fn ollama_models() -> Vec<String> {
    models_at(OLLAMA_URL).await
}

async fn models_at(ollama: &str) -> Vec<String> {
    let Ok(c) = http(5).await else { return Vec::new() };
    let Ok(r) = c.get(format!("{ollama}/api/tags")).send().await else { return Vec::new() };
    let v: Value = r.json().await.unwrap_or(json!({}));
    v["models"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str().map(normalize_model)).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Checksums, downloads, extraction
// ---------------------------------------------------------------------------

/// Find `file`'s SHA-256 in a checksum listing (`<hex>  <name>`, `<hex> *<name>`, `<hex>  ./<name>`).
pub fn checksum_for(listing: &str, file: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?.to_ascii_lowercase();
        let name = it.next()?.trim_start_matches('*').trim_start_matches("./");
        let base = name.rsplit('/').next().unwrap_or(name);
        ((name == file || base == file) && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// `sha256:<hex>` digest published by GitHub for the asset, when available.
    pub sha256: Option<String>,
}

pub fn parse_release_assets(release: &Value) -> Vec<Asset> {
    release["assets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Asset {
                        name: x["name"].as_str()?.to_string(),
                        url: x["browser_download_url"].as_str()?.to_string(),
                        size: x["size"].as_u64().unwrap_or(0),
                        sha256: x["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|h| h.to_ascii_lowercase()).filter(|h| h.len() == 64),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn github(path: &str) -> Result<Value, Trouble> {
    let url = format!("https://api.github.com/repos/{path}");
    let r = look_up(http(30).await?.get(&url).header("Accept", "application/vnd.github+json"), PAUSE).await?;
    r.json().await.map_err(|e| told(e, OFFLINE))
}

async fn github_release(repo: &str, tag: Option<&str>) -> Result<Vec<Asset>, Trouble> {
    let which = tag.map_or("latest".to_string(), |t| format!("tags/{t}"));
    Ok(parse_release_assets(&github(&format!("{repo}/releases/{which}")).await?))
}

/// Newest release (among the last 15) that actually ships `name`. Some projects (whisper.cpp)
/// publish binaries on separate build releases while their tagged releases carry no assets.
async fn github_recent_asset(repo: &str, name: &str) -> Result<(Vec<Asset>, Asset), Trouble> {
    let releases = github(&format!("{repo}/releases?per_page=15")).await?;
    find_asset_in_releases(releases.as_array().map_or(&[], Vec::as_slice), name).ok_or_else(|| told(format!("no recent {repo} release ships {name}"), NO_BUILD))
}

/// The file with this name, or words for when it's not there.
fn asset_named<'a>(assets: &'a [Asset], name: &str) -> Result<&'a Asset, Trouble> {
    assets.iter().find(|a| a.name == name).ok_or_else(|| told(format!("{name} isn't in the release"), NO_BUILD))
}

/// Pick the first (newest) release containing `name`.
pub fn find_asset_in_releases(releases: &[Value], name: &str) -> Option<(Vec<Asset>, Asset)> {
    releases.iter().find_map(|rel| {
        let assets = parse_release_assets(rel);
        let hit = assets.iter().find(|a| a.name == name).cloned()?;
        Some((assets, hit))
    })
}

/// whisper.cpp prebuilt archive for this platform, if one exists.
pub fn whisper_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("whisper-bin-x64.zip"),
        ("linux", "x86_64") => Some("whisper-bin-ubuntu-x64.tar.gz"),
        _ => None,
    }
}

/// Expected SHA-256 for `asset`: the release's checksum file first, then GitHub's asset digest.
/// Not being able to ask is an error. `None` means there really isn't one.
async fn expected_sha(assets: &[Asset], asset: &Asset, checksum_file: Option<&str>) -> Result<Option<String>, Trouble> {
    if let Some(cf) = checksum_file.and_then(|n| assets.iter().find(|a| a.name == n)) {
        let listing = match look_up(http(30).await?.get(&cf.url), PAUSE).await {
            Ok(r) => r.text().await.map_err(|e| told(e, OFFLINE)),
            Err(e) => Err(e),
        };
        match listing {
            Ok(txt) => {
                if let Some(h) = checksum_for(&txt, &asset.name) {
                    return Ok(Some(h));
                }
            }
            Err(e) if asset.sha256.is_none() => return Err(e),
            Err(_) => {}
        }
    }
    Ok(asset.sha256.clone())
}

/// Stream `url` to `dest`, verifying SHA-256. Progress is mapped into `[from, to]`.
async fn download(ctx: &JobCtx, label: &str, url: &str, dest: &Path, expected: Option<&str>, from: f64, to: f64) -> Result<(), Trouble> {
    download_within(ctx, label, url, dest, expected, (from, to), STALL).await
}

async fn download_within(ctx: &JobCtx, label: &str, url: &str, dest: &Path, expected: Option<&str>, (from, to): (f64, f64), stall: Duration) -> Result<(), Trouble> {
    let Some(expected) = expected else {
        return Err(told(format!("{label}: no published SHA-256 checksum, refusing an unverifiable download"), NO_PROOF));
    };
    if let Some(p) = dest.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let part = dest.with_extension("part");
    let mut resp = client().read_timeout(stall).build().map_err(|e| e.to_string())?.get(url).send().await.map_err(|e| told(format!("{label}: {e}"), OFFLINE))?;
    if !resp.status().is_success() {
        let say = if matches!(resp.status().as_u16(), 403 | 429) { WAIT } else { NOT_THERE };
        return Err(told(format!("{label}: download returned HTTP {}", resp.status()), say));
    }
    let total = resp.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| told(format!("{label}: download interrupted at {done} bytes: {e}"), DROPPED))? {
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if total > 0 {
            let frac = done as f64 / total as f64;
            ctx.progress(from + (to - from) * frac, &format!("{label}: {:.0} of {:.0} MB", done as f64 / 1e6, total as f64 / 1e6));
        }
    }
    file.flush().await?;
    drop(file);
    let actual = hex::encode(hasher.finalize());
    if actual != expected.to_ascii_lowercase() {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(told(format!("{label}: SHA-256 mismatch (expected {expected}, got {actual}), download discarded"), NOT_REAL));
    }
    if dest.exists() {
        let _ = tokio::fs::remove_file(dest).await;
    }
    tokio::fs::rename(&part, dest).await?;
    tracing::info!(file = %dest.display(), "verified download (sha256 {})", &actual[..12]);
    Ok(())
}

/// Extract a `.zip` into `dest` (zip-slip safe: entries escaping `dest` are skipped).
pub fn extract_zip(archive: &Path, dest: &Path) -> Result<usize, String> {
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("Bad zip: {e}"))?;
    let mut count = 0;
    for i in 0..z.len() {
        let mut entry = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = entry.enclosed_name() else { continue };
        let out = dest.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut w = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut w).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode));
        }
        count += 1;
    }
    Ok(count)
}

async fn extract_any(archive: &Path, dest: &Path) -> Result<(), String> {
    tokio::fs::create_dir_all(dest).await.map_err(|e| e.to_string())?;
    let name = archive.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.ends_with(".zip") {
        let (a, d) = (archive.to_path_buf(), dest.to_path_buf());
        tokio::task::spawn_blocking(move || extract_zip(&a, &d)).await.map_err(|e| e.to_string())??;
        return Ok(());
    }
    // .tar.xz / .tgz / .tar.zst — system `tar` auto-detects compression on extract.
    let out = crate::util::tokio_cmd("tar")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .output()
        .await
        .map_err(|e| format!("tar not available: {e}"))?;
    if !out.status.success() {
        return Err(format!("Extracting {name} failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()));
    }
    Ok(())
}

fn find_file(dir: &Path, file: &str) -> Option<PathBuf> {
    walkdir::WalkDir::new(dir).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.into_path()).find(|p| p.file_name().map(|n| n == file).unwrap_or(false))
}

#[cfg(unix)]
fn make_executable(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
}
#[cfg(not(unix))]
fn make_executable(_p: &Path) {}

fn arch_is_arm() -> bool {
    std::env::consts::ARCH == "aarch64"
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// In the order they're installed: first what a captioned clip needs, then the big AI downloads.
/// The models need Ollama.
pub const COMPONENTS: &[&str] = &["ffmpeg", "yt_dlp", "whisper", "ollama", "models", "cloudflared", "obsidian"];
/// What a scan or a clip can't do without. The rest can arrive while they work.
const ESSENTIALS: &[&str] = &["ffmpeg", "yt_dlp", "whisper"];
/// The install that's running has done its essentials and is on the big parts.
static PAST_ESSENTIALS: AtomicBool = AtomicBool::new(false);

/// What an install that names no parts is for.
fn basics() -> Vec<&'static str> {
    COMPONENTS.iter().copied().filter(|c| !matches!(*c, "cloudflared" | "obsidian") && (*c != "whisper" || whisper_supported())).collect()
}

fn whisper_supported() -> bool {
    whisper_asset_name().is_some() || (cfg!(target_os = "macos") && brew_available())
}

/// The parts an install job is for.
fn parts_of(payload: &Value) -> Vec<String> {
    let named: Vec<String> = payload["components"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    if named.is_empty() { basics().into_iter().map(String::from).collect() } else { named }
}

/// Whether something a scan or a clip needs is still on its way in. Not once it's there, or didn't
/// make it: then there's nothing left to wait for.
pub fn essentials_pending() -> bool {
    !PAST_ESSENTIALS.load(Ordering::Relaxed)
        && crate::db::unfinished_jobs().iter().any(|j| j.kind == "install_deps" && parts_of(&j.payload).iter().any(|p| ESSENTIALS.contains(&p.as_str())))
}

/// Does this install job bring that part? A model somebody picked by name only counts if it's the same one.
pub fn brings(job: &Value, part: &str, wanted: &Value) -> bool {
    let same = |k: &str| {
        let want = wanted[k].as_str().unwrap_or("");
        want.is_empty() || normalize_model(want) == normalize_model(job[k].as_str().unwrap_or(""))
    };
    parts_of(job).iter().any(|p| p == part) && (part != "models" || (same("editor_model") && same("vision_model")))
}

/// The parts a new install is for, and which of those no waiting or running install will bring.
pub fn still_needed(active: &[Value], wanted: &Value) -> (Vec<String>, Vec<String>) {
    let all = parts_of(wanted);
    let missing = all.iter().filter(|p| !active.iter().any(|j| brings(j, p, wanted))).cloned().collect();
    (all, missing)
}

fn winget_available() -> bool {
    crate::util::cmd("winget").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn brew_available() -> bool {
    find_tool("brew").is_some()
}

async fn brew_install(formula: &str) -> Result<(), Trouble> {
    let brew = find_tool("brew").ok_or_else(|| Trouble::Say("This needs Homebrew on a Mac. Get it from https://brew.sh, then try again.".into()))?;
    let out = crate::util::tokio_cmd(brew).args(["install", formula]).output().await?;
    if out.status.success() {
        return Ok(());
    }
    Err(told(format!("brew install {formula} failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(600).collect::<String>()), "Homebrew couldn't install it this time. Try again."))
}

const NO_LISTENER: &str = "There's no ready-made listener for this kind of computer. If you run a speech server, put its address in Studio, under Settings.";

/// Status of every component (fast; no network except Ollama on localhost).
pub async fn component_report() -> Value {
    let hw = crate::onboarding::scan_hardware().await;
    let tier = hw["recommended_tier"].as_str().unwrap_or("cpu_16gb").to_string();
    let (editor, vision) = recommended_models(&tier);
    let alive = ollama_alive().await;
    let installed_models = if alive { ollama_models().await } else { Vec::new() };
    let has = |m: &str| installed_models.contains(&normalize_model(m));
    let s = load_settings();
    // What's in use counts. Somebody who picked another model, or got the next best one, is done.
    let models_here = if own_ai(&s) { has(&editor) && has(&vision) } else { saved_models_here(&s, &installed_models) };
    let ffmpeg = ffmpeg_ready();
    let ollama_bin = find_tool("ollama").is_some();
    let os = std::env::consts::OS;
    let whisper_supported = whisper_supported();
    let models_gb = (if has(&editor) { 0.0 } else { approx_model_gb(&editor) }) + (if vision == editor || has(&vision) { 0.0 } else { approx_model_gb(&vision) });
    let free_gb = free_disk_gb(&home_dir());
    let comps = vec![
        json!({"id": "ffmpeg", "name": "FFmpeg (video engine)", "required": true, "installed": ffmpeg, "approx_mb": 140, "supported": true}),
        json!({"id": "yt_dlp", "name": "yt-dlp (downloads VODs & reference Shorts)", "required": true, "installed": find_tool("yt-dlp").is_some() && find_tool("deno").is_some(), "approx_mb": 62, "supported": true}),
        json!({"id": "ollama", "name": "Ollama (free local AI engine)", "required": true, "installed": ollama_bin || alive, "running": alive, "approx_mb": if cfg!(windows) { 1200 } else { 1600 }, "supported": true}),
        json!({"id": "whisper", "name": "Whisper speech-to-text (word captions)", "required": false, "installed": whisper_ready(), "approx_mb": 160, "supported": whisper_supported,
               "note": if whisper_supported { "" } else if cfg!(target_os = "macos") { "The listener needs Homebrew on a Mac. Get it from https://brew.sh, then try again." } else { NO_LISTENER }}),
        json!({"id": "models", "name": if editor == vision { format!("Local AI ({editor}), writes and looks") } else { format!("Local AI ({editor} writes, {vision} looks)") }, "required": true, "installed": models_here,
               "editor_model": editor, "vision_model": vision, "approx_mb": (models_gb * 1000.0) as u64, "supported": true}),
        json!({"id": "cloudflared", "name": "Cloudflare Tunnel (optional — phone access outside Wi-Fi)", "required": false, "optional": true, "installed": find_tool("cloudflared").is_some(), "approx_mb": 40, "supported": true}),
        json!({"id": "obsidian", "name": "Obsidian (optional — a nice way to read CutLoop's notes)", "required": false, "optional": true, "installed": crate::library::obsidian_app().is_some(), "approx_mb": 340,
               "supported": (cfg!(windows) && winget_available()) || (cfg!(target_os = "macos") && brew_available()) || (cfg!(target_os = "linux") && find_tool("flatpak").is_some()),
               "note": "From Obsidian's own site: https://obsidian.md/download"}),
    ];
    let missing_mb: u64 = comps
        .iter()
        .filter(|c| !c["installed"].as_bool().unwrap_or(false) && c["supported"].as_bool().unwrap_or(false) && !c["optional"].as_bool().unwrap_or(false))
        .filter_map(|c| c["approx_mb"].as_u64())
        .sum();
    json!({
        "os": os,
        "arch": std::env::consts::ARCH,
        "tier": tier,
        "components": comps,
        "missing_download_gb": (missing_mb as f64 / 100.0).round() / 10.0,
        "free_disk_gb": (free_gb * 10.0).round() / 10.0,
        "winget": cfg!(windows) && winget_available(),
        "brew": cfg!(target_os = "macos") && brew_available(),
        "tools_dir": tools_dir().to_string_lossy()
    })
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(root_dir)
}

pub fn free_disk_gb(path: &Path) -> f64 {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let canon = crate::util::absolute(path);
    disks
        .list()
        .iter()
        .filter(|d| canon.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space() as f64 / 1e9)
        .unwrap_or(f64::MAX)
}

async fn install_ffmpeg(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    if ffmpeg_ready() {
        return Ok("already installed".into());
    }
    if cfg!(target_os = "macos") {
        brew_install("ffmpeg-full").await?;
        return if ffmpeg_ready() { Ok("installed with Homebrew".into()) } else { Err(Trouble::Say("Homebrew installed one, but it can't draw captions.".into())) };
    }
    let name = if cfg!(windows) {
        "ffmpeg-master-latest-win64-gpl.zip"
    } else if arch_is_arm() {
        "ffmpeg-master-latest-linuxarm64-gpl.tar.xz"
    } else {
        "ffmpeg-master-latest-linux64-gpl.tar.xz"
    };
    ctx.step("Video engine: looking for the newest one");
    let assets = github_release("BtbN/FFmpeg-Builds", Some("latest")).await?;
    let asset = asset_named(&assets, name)?;
    let sha = expected_sha(&assets, asset, Some("checksums.sha256")).await?;
    let dl = tools_dir().join("downloads").join(name);
    download(ctx, part_name("ffmpeg"), &asset.url, &dl, sha.as_deref(), from, to - 3.0).await?;
    let ex = tools_dir().join("downloads").join("ffmpeg-extract");
    let _ = tokio::fs::remove_dir_all(&ex).await;
    extract_any(&dl, &ex).await?;
    tokio::fs::create_dir_all(tools_bin()).await?;
    for b in ["ffmpeg", "ffprobe"] {
        let src = find_file(&ex, &exe_name(b)).ok_or(format!("{b} missing from the FFmpeg archive"))?;
        let dst = tools_bin().join(exe_name(b));
        tokio::fs::copy(&src, &dst).await?;
        make_executable(&dst);
    }
    let _ = tokio::fs::remove_dir_all(&ex).await;
    let _ = tokio::fs::remove_file(&dl).await;
    Ok(format!("installed to {}", tools_bin().display()))
}

async fn install_ytdlp(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    let mid = from + (to - from) * 0.3;
    let said = fetch_ytdlp(ctx, from, mid).await?;
    // The downloader stays, but it counts as missing until the helper is here, so say why.
    match install_deno(ctx, mid, to).await {
        Ok(()) => Ok(said),
        Err(e) => Err(Trouble::Say(format!("The downloader is here, but YouTube links need a small helper that didn't arrive. {}", e.plain()))),
    }
}

/// The official build of Deno for this computer.
fn deno_asset_name() -> Option<&'static str> {
    Some(match (std::env::consts::OS, arch_is_arm()) {
        ("windows", false) => "deno-x86_64-pc-windows-msvc.zip",
        ("windows", true) => "deno-aarch64-pc-windows-msvc.zip",
        ("macos", false) => "deno-x86_64-apple-darwin.zip",
        ("macos", true) => "deno-aarch64-apple-darwin.zip",
        ("linux", false) => "deno-x86_64-unknown-linux-gnu.zip",
        ("linux", true) => "deno-aarch64-unknown-linux-gnu.zip",
        _ => return None,
    })
}

/// YouTube makes downloaders run its own script before it hands over a video. yt-dlp uses Deno for
/// that and finds it by itself once it sits in the tools folder.
async fn install_deno(ctx: &JobCtx, from: f64, to: f64) -> Result<(), Trouble> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    if find_tool("deno").is_some() {
        return Ok(());
    }
    let name = deno_asset_name().ok_or("no Deno build for this computer")?;
    ctx.step("Getting a small helper YouTube links need...");
    let assets = github_release("denoland/deno", None).await?;
    let asset = asset_named(&assets, name)?;
    let dl = tools_dir().join("downloads").join(name);
    download(ctx, "YouTube helper", &asset.url, &dl, asset.sha256.as_deref(), from, to).await?;
    let ex = tools_dir().join("downloads").join("deno-extract");
    let _ = tokio::fs::remove_dir_all(&ex).await;
    extract_any(&dl, &ex).await?;
    let src = find_file(&ex, &exe_name("deno")).ok_or("deno missing from its archive")?;
    tokio::fs::create_dir_all(tools_bin()).await?;
    let dst = tools_bin().join(exe_name("deno"));
    tokio::fs::copy(&src, &dst).await?;
    make_executable(&dst);
    let _ = tokio::fs::remove_dir_all(&ex).await;
    let _ = tokio::fs::remove_file(&dl).await;
    Ok(())
}

fn is_youtube(url: &str) -> bool {
    let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default();
    ["youtube.com", "youtu.be", "youtube-nocookie.com"].iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// Make sure this link can be downloaded. People who set CutLoop up before YouTube changed get the
/// missing piece here, without having to know about it.
pub async fn ready_for_link(ctx: &JobCtx, url: &str) {
    if is_youtube(url) && find_tool("yt-dlp").is_some()
        && let Err(e) = install_deno(ctx, 1.0, 2.0).await {
            tracing::warn!("couldn't install the YouTube helper: {}", e.plain());
        }
}

/// Sites change and old downloaders stop working. Bring CutLoop's own copy up to date (never one
/// the person installed themselves). True when there's a newer one to try again with.
pub async fn update_ytdlp() -> bool {
    let Some(bin) = find_tool("yt-dlp").filter(|p| p.starts_with(tools_bin())) else { return false };
    let version = || async {
        let out = crate::util::tokio_cmd(&bin).arg("--version").stdin(Stdio::null()).kill_on_drop(true).output().await.ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let before = version().await;
    let run = crate::util::tokio_cmd(&bin).args(["--ignore-config", "-U"]).stdin(Stdio::null()).kill_on_drop(true).output();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(120), run).await;
    let after = version().await;
    after.is_some() && after != before
}

async fn fetch_ytdlp(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    if find_tool("yt-dlp").is_some() {
        return Ok("already installed".into());
    }
    let name = if cfg!(windows) {
        "yt-dlp.exe"
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if arch_is_arm() {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    };
    ctx.step("Link downloader: looking for the newest one");
    let assets = github_release("yt-dlp/yt-dlp", None).await?;
    let asset = asset_named(&assets, name)?;
    let sha = expected_sha(&assets, asset, Some("SHA2-256SUMS")).await?;
    let dst = tools_bin().join(exe_name("yt-dlp"));
    download(ctx, part_name("yt_dlp"), &asset.url, &dst, sha.as_deref(), from, to).await?;
    make_executable(&dst);
    Ok(format!("installed to {}", dst.display()))
}

/// Obsidian through the system's own package manager, so it comes from its maker and updates itself.
async fn install_obsidian(ctx: &JobCtx) -> Result<String, Trouble> {
    ctx.step("Obsidian: installing. This can take a few minutes.");
    let (bin, args): (&str, &[&str]) = if cfg!(windows) {
        ("winget", &["install", "--id", "Obsidian.Obsidian", "-e", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"])
    } else if cfg!(target_os = "macos") {
        ("brew", &["install", "--cask", "obsidian"])
    } else {
        ("flatpak", &["install", "--user", "--noninteractive", "flathub", "md.obsidian.Obsidian"])
    };
    if cfg!(target_os = "linux") {
        let _ = crate::util::tokio_cmd("flatpak").args(["remote-add", "--user", "--if-not-exists", "flathub", "https://dl.flathub.org/repo/flathub.flatpakrepo"]).output().await;
    }
    let run = crate::util::tokio_cmd(bin).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(1200), run).await.map_err(|_| Trouble::Say("It took too long. Try again, or get it from https://obsidian.md/download".into()))??;
    if crate::library::obsidian_app().is_some() {
        return Ok("installed".into());
    }
    tracing::warn!(code = ?out.status.code(), "Obsidian didn't install");
    Err(Trouble::Say("That didn't work. Get it from https://obsidian.md/download instead.".into()))
}

async fn install_cloudflared(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    if find_tool("cloudflared").is_some() {
        return Ok("already installed".into());
    }
    if cfg!(target_os = "macos") {
        brew_install("cloudflared").await?;
        return Ok("installed with Homebrew".into());
    }
    let name = if cfg!(windows) {
        "cloudflared-windows-amd64.exe"
    } else if arch_is_arm() {
        "cloudflared-linux-arm64"
    } else {
        "cloudflared-linux-amd64"
    };
    let assets = github_release("cloudflare/cloudflared", None).await?;
    let asset = asset_named(&assets, name)?;
    let sha = expected_sha(&assets, asset, None).await?;
    let dst = tools_bin().join(exe_name("cloudflared"));
    download(ctx, part_name("cloudflared"), &asset.url, &dst, sha.as_deref(), from, to).await?;
    make_executable(&dst);
    Ok(format!("installed to {}", dst.display()))
}

/// Choose the portable Ollama archive for this OS/arch from a release's assets.
pub fn pick_ollama_asset(assets: &[Asset]) -> Option<&Asset> {
    ollama_asset_for(assets, std::env::consts::OS, arch_is_arm())
}

fn ollama_asset_for<'a>(assets: &'a [Asset], os: &str, arm: bool) -> Option<&'a Asset> {
    let prefix = match (os, arm) {
        ("windows", true) => "ollama-windows-arm64",
        ("windows", false) => "ollama-windows-amd64",
        ("macos", _) => "ollama-darwin",
        (_, true) => "ollama-linux-arm64",
        (_, false) => "ollama-linux-amd64",
    };
    let ok_ext = |n: &str| n.ends_with(".zip") || n.ends_with(".tgz") || n.ends_with(".tar.zst") || n.ends_with(".tar.gz");
    // Prefer the plain build (not -rocm / -jetpack variants).
    assets
        .iter()
        .filter(|a| a.name.starts_with(prefix) && ok_ext(&a.name))
        .min_by_key(|a| a.name.len())
}

async fn install_ollama(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    if find_tool("ollama").is_some() || ollama_alive().await {
        return Ok("already installed".into());
    }
    if cfg!(windows) && winget_available() {
        ctx.step("AI engine: installing. This can take a few minutes.");
        let mut child = crate::util::tokio_cmd("winget")
            .args(["install", "--id", "Ollama.Ollama", "-e", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        // winget reports no progress to us: show a live elapsed-time heartbeat with slowly creeping
        // progress so the wizard never looks frozen during the ~2 GB download + install.
        let started = std::time::Instant::now();
        let status = loop {
            tokio::select! {
                s = child.wait() => break s?,
                _ = tokio::time::sleep(Duration::from_secs(3)) => {
                    let secs = started.elapsed().as_secs();
                    let creep = 1.0 - (-(secs as f64) / 240.0).exp();
                    ctx.progress(from + (to - from) * 0.9 * creep, &format!("AI engine: installing, {}:{:02} so far", secs / 60, secs % 60));
                }
            }
        };
        if find_tool("ollama").is_some() {
            ctx.progress(to, "AI engine: installed");
            return Ok("installed with winget (official package)".into());
        }
        tracing::warn!(code = ?status.code(), "winget Ollama install did not produce ollama.exe — falling back to the portable build");
    }
    if cfg!(target_os = "macos") && brew_available() {
        brew_install("ollama").await?;
        return Ok("installed with Homebrew".into());
    }
    ctx.step("AI engine: looking for the newest one");
    let assets = github_release("ollama/ollama", None).await?;
    let asset = pick_ollama_asset(&assets).ok_or_else(|| Trouble::Say(NO_BUILD.into()))?.clone();
    // `tar` needs a separate program for these. Say so before a big download, not after.
    if asset.name.ends_with(".tar.zst") && find_tool("zstd").is_none() {
        return Err(Trouble::Say("Unpacking it needs zstd, which isn't on this computer. Install it (on Debian or Ubuntu: sudo apt install zstd), then try again.".into()));
    }
    let sha = expected_sha(&assets, &asset, Some("sha256sum.txt")).await?;
    let dl = tools_dir().join("downloads").join(&asset.name);
    download(ctx, part_name("ollama"), &asset.url, &dl, sha.as_deref(), from, to - 3.0).await?;
    let dest = tools_dir().join("ollama");
    let _ = tokio::fs::remove_dir_all(&dest).await;
    ctx.step("AI engine: unpacking");
    extract_any(&dl, &dest).await?;
    let _ = tokio::fs::remove_file(&dl).await;
    let bin = find_file(&dest, &exe_name("ollama")).ok_or("ollama binary missing from the archive")?;
    make_executable(&bin);
    Ok(format!("installed portable build to {}", dest.display()))
}

/// Start `ollama serve` (hidden, managed by CutLoop) if Ollama is installed but not running.
pub async fn ensure_ollama_running() -> Result<(), String> {
    if ollama_alive().await {
        return Ok(());
    }
    let bin = find_tool("ollama").ok_or("Ollama is not installed")?;
    {
        let mut g = MANAGED_OLLAMA.lock().unwrap_or_else(|p| p.into_inner());
        let running = g.as_mut().map(|c| matches!(c.try_wait(), Ok(None))).unwrap_or(false);
        if !running {
            let child = crate::util::cmd(&bin)
                .arg("serve")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Could not start Ollama: {e}"))?;
            tracing::info!(pid = child.id(), "started managed `ollama serve`");
            *g = Some(child);
        }
    }
    for _ in 0..60 {
        if ollama_alive().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err("Ollama did not come up on 127.0.0.1:11434 within 30 s".into())
}

/// Stop the `ollama serve` process CutLoop started (never touches a user-started Ollama).
pub fn stop_managed_ollama() {
    let mut g = MANAGED_OLLAMA.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(mut c) = g.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// On boot: if the Studio is configured for local Ollama and it is installed but not running,
/// start it so a reboot never leaves the AI offline.
pub async fn autostart_ollama_if_configured() {
    let s = load_settings();
    if (local_ollama(&s.editor_base_url) || local_ollama(&s.vision_base_url)) && find_tool("ollama").is_some() && !ollama_alive().await {
        match ensure_ollama_running().await {
            Ok(()) => tracing::info!("local Ollama auto-started"),
            Err(e) => tracing::warn!(error = %e, "could not auto-start Ollama"),
        }
    }
}

/// Why a model didn't come.
#[derive(Debug, PartialEq)]
enum Pull {
    /// Ollama's library doesn't have that name.
    Missing,
    Stopped(String),
}

impl Pull {
    fn of(e: String) -> Pull {
        let l = e.to_lowercase();
        // A bad connection can also say something wasn't found, like the site's address.
        if l.contains("file does not exist") || l.contains("manifest unknown") || (l.starts_with("model") && l.contains("not found")) { Pull::Missing } else { Pull::Stopped(e) }
    }
}

/// How long to wait: for something to move, and between tries.
#[derive(Clone, Copy)]
struct Patience {
    stall: Duration,
    pause: Duration,
}
const PATIENT: Patience = Patience { stall: STALL, pause: PAUSE };

/// Pull one model with live progress (streams Ollama's NDJSON pull status).
async fn pull_once(ctx: &JobCtx, ollama: &str, model: &str, from: f64, to: f64, stall: Duration) -> Result<(), Pull> {
    let stopped = |e: reqwest::Error| Pull::Stopped(e.to_string());
    let nothing = |wait: Duration| Pull::Stopped(format!("nothing moved for {} s", wait.as_secs()));
    let ask = client().build().map_err(stopped)?.post(format!("{ollama}/api/pull")).json(&json!({"model": model, "stream": true})).send();
    let mut resp = tokio::time::timeout(stall, ask).await.map_err(|_| nothing(stall))?.map_err(stopped)?;
    if !resp.status().is_success() {
        let status = resp.status();
        let said = resp.text().await.unwrap_or_default();
        return Err(if status.as_u16() == 404 { Pull::Missing } else { Pull::of(format!("HTTP {status}: {said}")) });
    }
    let mut buf = String::new();
    // Ollama keeps talking while its own download stands still, so what counts is whether the
    // numbers change.
    let (mut last, mut moved) = ((String::new(), 0.0), Instant::now());
    loop {
        // Checking a big model afterwards is silent, and takes minutes on a slow disk.
        let wait = if last.0.starts_with("verifying") { stall * 5 } else { stall };
        let chunk = match tokio::time::timeout(wait.saturating_sub(moved.elapsed()), resp.chunk()).await {
            Err(_) => return Err(nothing(wait)),
            Ok(c) => c.map_err(stopped)?,
        };
        let Some(chunk) = chunk else { return Err(Pull::Stopped("it ended early".into())) };
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(i) = buf.find('\n') {
            let line: String = buf.drain(..=i).collect();
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
            if let Some(e) = v["error"].as_str() {
                return Err(Pull::of(e.to_string()));
            }
            let status = v["status"].as_str().unwrap_or("");
            if status == "success" {
                return Ok(());
            }
            let (total, done) = (v["total"].as_f64().unwrap_or(0.0), v["completed"].as_f64().unwrap_or(0.0));
            if last != (status.to_string(), done) {
                (last, moved) = ((status.to_string(), done), Instant::now());
            }
            // The other pieces are tiny, and would only make the bar jump.
            if total > 5e7 {
                ctx.progress(from + (to - from) * (done / total), &format!("AI models: {:.1} of {:.1} GB", done / 1e9, total / 1e9));
            } else if status.starts_with("verifying") {
                ctx.progress(to, "AI models: checking that it all arrived");
            }
        }
    }
}

/// Get one model. Ollama carries on where it stopped, so a dropped connection is worth trying again.
async fn pull_model(ctx: &JobCtx, ollama: &str, model: &str, from: f64, to: f64, p: Patience) -> Result<(), Pull> {
    let mut tries = 0;
    loop {
        tries += 1;
        match pull_once(ctx, ollama, model, from, to, p.stall).await {
            Err(Pull::Stopped(e)) => {
                tracing::warn!(model, tries, "the model stopped downloading: {e}");
                if tries == 3 {
                    return Err(Pull::Stopped(e));
                }
            }
            r => return r,
        }
        tokio::time::sleep(p.pause).await;
    }
}

fn pull_trouble(e: String) -> Trouble {
    let l = e.to_lowercase();
    if l.contains("newer version of ollama") {
        return Trouble::Say("The AI engine on this computer is too old for this model. Update Ollama from https://ollama.com/download, then try again.".into());
    }
    if l.contains("no space left") || l.contains("not enough space") {
        return Trouble::Say(NO_ROOM.into());
    }
    Trouble::Say("The download stopped. Try again, and it carries on from there.".into())
}

/// Get one model by name, for the Studio's own button.
pub async fn pull_named(model: &str) -> Result<(), String> {
    if !ollama_alive().await {
        return Err("Ollama isn't running on this computer. Open it, then try again.".into());
    }
    match pull_model(&JobCtx::detached(), OLLAMA_URL, model, 0.0, 100.0, PATIENT).await {
        Ok(()) => Ok(()),
        Err(Pull::Missing) => Err(format!("Ollama doesn't have a model called {model}. Check the name.")),
        Err(Pull::Stopped(e)) => Err(pull_trouble(e).plain()),
    }
}

/// The first of these that's here or can be had. Only a name Ollama doesn't know moves on to the
/// next one: a bad connection is no reason to start a different big download.
async fn first_there_is(ctx: &JobCtx, ollama: &str, names: Vec<String>, from: f64, to: f64, p: Patience) -> Result<String, Trouble> {
    let have = models_at(ollama).await;
    for name in names {
        if have.contains(&normalize_model(&name)) {
            return Ok(name);
        }
        ctx.step(&format!("AI models: getting {name}"));
        match pull_model(ctx, ollama, &name, from, to, p).await {
            Ok(()) => return Ok(name),
            Err(Pull::Missing) => tracing::warn!(model = %name, "Ollama doesn't have this one, trying the next"),
            Err(Pull::Stopped(e)) => return Err(pull_trouble(e)),
        }
    }
    Err(Trouble::Say("Ollama doesn't have any of the models CutLoop knows. Update CutLoop, then try again.".into()))
}

/// Get the model that writes and the one that looks. When that's the same one, it's fetched once and
/// does both.
async fn get_models(ctx: &JobCtx, ollama: &str, editor: &str, vision: &str, from: f64, to: f64, p: Patience) -> Result<(String, String), Trouble> {
    if normalize_model(editor) == normalize_model(vision) {
        let both = first_there_is(ctx, ollama, model_fallbacks(vision, true), from, to, p).await?;
        return Ok((both.clone(), both));
    }
    let mid = from + (to - from) * 0.6;
    let writes = first_there_is(ctx, ollama, model_fallbacks(editor, false), from, mid, p).await?;
    let looks = first_there_is(ctx, ollama, model_fallbacks(vision, true), mid, to, p).await?;
    Ok((writes, looks))
}

async fn install_models(ctx: &JobCtx, editor: &str, vision: &str, from: f64, to: f64) -> Result<(String, String), Trouble> {
    if let Err(e) = ensure_ollama_running().await {
        let say = if find_tool("ollama").is_none() { "They need the AI engine, and that isn't here yet." } else { "The AI engine didn't start. Restart this computer, then try again." };
        return Err(told(e, say));
    }
    let have = ollama_models().await;
    let mut need: Vec<String> = [editor, vision].map(normalize_model).into_iter().filter(|m| !have.contains(m)).collect();
    need.dedup();
    let need_gb: f64 = need.iter().map(|m| approx_model_gb(m)).sum();
    let free = free_disk_gb(&home_dir());
    if need_gb > 0.0 && free < need_gb + 3.0 {
        return Err(Trouble::Say(format!("They need about {need_gb:.0} GB, with 3 GB to spare, and this disk has {free:.0} GB free. Make some space, then try again.")));
    }
    get_models(ctx, OLLAMA_URL, editor, vision, from, to, PATIENT).await
}

async fn install_whisper(ctx: &JobCtx, from: f64, to: f64) -> Result<String, Trouble> {
    if whisper_ready() {
        return Ok("already installed".into());
    }
    let dir = whisper_dir();
    tokio::fs::create_dir_all(&dir).await?;
    let third = from + (to - from) * 0.3;
    // One that's already here may be the one that doesn't work, so it gets one replacement.
    let mut old = false;
    let mut bin = if let Some(name) = whisper_asset_name() {
        match find_whisper_cli(&dir) {
            Some(b) => {
                old = true;
                b
            }
            None => fetch_listener(ctx, name, from, third).await?,
        }
    } else if cfg!(target_os = "macos") {
        if find_tool("whisper-cli").is_none() {
            brew_install("whisper-cpp").await?;
        }
        find_tool("whisper-cli").ok_or("whisper-cli not found after brew install")?
    } else {
        return Err(Trouble::Say(NO_LISTENER.into()));
    };
    let model = whisper_model_path();
    if !model.is_file() {
        let sha = huggingface_lfs_sha(WHISPER_MODEL_URL, PAUSE).await?;
        download(ctx, part_name("whisper"), WHISPER_MODEL_URL, &model, sha.as_deref(), third, to).await?;
    }
    ctx.step("Listener: trying it out");
    let mut tried = try_listener(&bin, &model).await;
    if let (true, Err(e), Some(name)) = (old, &tried, whisper_asset_name()) {
        tracing::warn!("the listener that was here doesn't work, getting a new one: {e}");
        bin = fetch_listener(ctx, name, third, to).await?;
        ctx.step("Listener: trying it out");
        tried = try_listener(&bin, &model).await;
    }
    tried.map_err(Trouble::Say)?;
    let mut env = HashMap::new();
    env.insert("STT_PROVIDER".to_string(), "whisper_cpp".to_string());
    env.insert("WHISPER_CPP_BIN".to_string(), bin.to_string_lossy().to_string());
    env.insert("WHISPER_CPP_MODEL".to_string(), model.to_string_lossy().to_string());
    save_env_updates(&env)?;
    Ok(format!("whisper.cpp ready ({})", bin.display()))
}

/// Get the listener program into its folder.
async fn fetch_listener(ctx: &JobCtx, name: &str, from: f64, to: f64) -> Result<PathBuf, Trouble> {
    ctx.step("Listener: looking for the newest one");
    let (assets, asset) = github_recent_asset("ggml-org/whisper.cpp", name).await?;
    let sha = expected_sha(&assets, &asset, None).await?;
    let dl = tools_dir().join("downloads").join(name);
    download(ctx, part_name("whisper"), &asset.url, &dl, sha.as_deref(), from, to).await?;
    let dir = whisper_dir();
    extract_any(&dl, &dir).await?;
    let _ = tokio::fs::remove_file(&dl).await;
    let b = find_whisper_cli(&dir).ok_or("whisper-cli missing from the whisper.cpp archive")?;
    make_executable(&b);
    Ok(b)
}

/// Let the listener hear two seconds of silence, to know it works before anybody counts on it. If it
/// doesn't, CutLoop's own copy of the program goes, so the next try starts with a new one. The speech
/// model stays: it's the big part, and it was checked when it came. The error is for the person.
#[doc(hidden)]
pub async fn try_listener(bin: &Path, model: &Path) -> Result<(), String> {
    let heard = hear_silence(bin, model).await;
    // Remembered either way, in case the file can't be deleted.
    remember_listener(bin, heard.is_ok());
    let Err(e) = heard else { return Ok(()) };
    let dir = whisper_dir();
    if bin.starts_with(&dir) {
        for f in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.path()) {
            if f.is_dir() {
                let _ = std::fs::remove_dir_all(&f);
            } else if f.extension().is_none_or(|x| x != "bin") {
                let _ = std::fs::remove_file(&f);
            }
        }
    }
    Err(e.plain())
}

async fn hear_silence(bin: &Path, model: &Path) -> Result<(), Trouble> {
    let dir = tempfile::tempdir()?;
    let (wav, out) = (dir.path().join("silence.wav"), dir.path().join("heard"));
    std::fs::write(&wav, silence(2))?;
    let run = crate::util::tokio_cmd(bin)
        .arg("-m")
        .arg(model)
        .arg("-f")
        .arg(&wav)
        .args(["-l", "en", "-ml", "1", "-sow", "-oj", "-of"])
        .arg(&out)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    // It has to read the whole speech model first, and that's slow on an old disk.
    let ran = tokio::time::timeout(Duration::from_secs(300), run).await.map_err(|_| Trouble::Say("The listener was too slow to answer. Close what you're not using, then try again.".into()))?;
    if let Some(why) = cannot_start(ran.as_ref().map(|o| o.status)) {
        return Err(told(format!("the listener can't start: {:?}", ran.map(|o| o.status)), why));
    }
    const DEAF: &str = "The listener arrived, but it doesn't work on this computer. Try again to get a new copy.";
    let o = ran.map_err(|e| told(e, DEAF))?;
    let heard = std::fs::read(out.with_extension("json")).ok().and_then(|b| serde_json::from_str::<Value>(&String::from_utf8_lossy(&b)).ok());
    if o.status.success() && heard.is_some_and(|v| v["transcription"].is_array()) {
        return Ok(());
    }
    Err(told(format!("the listener ended with {}: {}", o.status, String::from_utf8_lossy(&o.stderr).chars().take(600).collect::<String>()), DEAF))
}

/// A sound file with nothing in it, the way the listener wants them: 16 bits, 16 kHz, one channel.
fn silence(seconds: u32) -> Vec<u8> {
    let data = seconds * 32_000;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend(b"RIFF");
    w.extend((36 + data).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(16_000u32.to_le_bytes());
    w.extend(32_000u32.to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(data.to_le_bytes());
    w.resize(44 + data as usize, 0);
    w
}

/// Hugging Face publishes an LFS file's SHA-256 as `X-Linked-Etag` on the resolve URL. `None` when it
/// answered without one, which is not the same as not answering.
async fn huggingface_lfs_sha(url: &str, pause: Duration) -> Result<Option<String>, Trouble> {
    let c = client().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let r = look_up(c.head(url), pause).await?;
    let tag = r.headers().get("x-linked-etag").or_else(|| r.headers().get("etag")).and_then(|t| t.to_str().ok()).unwrap_or("");
    let h = tag.trim_matches('"').trim_start_matches("W/").trim_matches('"').to_ascii_lowercase();
    Ok((h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).then_some(h))
}

/// Parts somebody asked for that can't be installed on this computer, each with the reason.
fn cannot_install(report: &Value, requested: &[String]) -> Vec<(String, String)> {
    report["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["installed"] != true && c["supported"] != true && requested.iter().any(|r| c["id"] == r.as_str()))
        .map(|c| {
            let why = c["note"].as_str().filter(|n| !n.is_empty()).unwrap_or("That can't be installed on this computer.");
            (c["id"].as_str().unwrap_or("").to_string(), why.to_string())
        })
        .collect()
}

/// Install parts one after another, going on when one fails: what worked, and what didn't.
#[doc(hidden)]
pub async fn in_turn<F: Future<Output = Result<String, String>>>(ctx: &JobCtx, order: &[&'static str], put_in: impl Fn(&'static str, f64, f64) -> F) -> (Vec<Value>, Vec<Value>) {
    /// However this ends, the next install starts with a clean slate.
    struct Over;
    impl Drop for Over {
        fn drop(&mut self) {
            PAST_ESSENTIALS.store(false, Ordering::Relaxed);
        }
    }
    let _over = Over;
    let weight = |c: &str| match c {
        "ffmpeg" => 10.0,
        "ollama" => 20.0,
        "whisper" => 7.0,
        "models" => 55.0,
        "obsidian" => 8.0,
        _ => 3.0,
    };
    let total: f64 = order.iter().map(|c| weight(c)).sum();
    let mut at = 0.0;
    let (mut installed, mut failed) = (Vec::new(), Vec::new());
    for (i, c) in order.iter().enumerate() {
        PAST_ESSENTIALS.store(!order[i..].iter().any(|c| ESSENTIALS.contains(c)), Ordering::Relaxed);
        let from = at / total * 100.0;
        at += weight(c);
        let name = part_name(c);
        ctx.progress(from, &format!("{name}: starting"));
        match put_in(c, from, at / total * 100.0).await {
            Ok(msg) => {
                tracing::info!(component = c, "{msg}");
                ctx.step(&format!("{name}: installed"));
                installed.push(json!({"id": c, "detail": msg}));
            }
            Err(e) => {
                tracing::warn!(component = c, error = %e, "install failed");
                ctx.step(&format!("{name}: {e}"));
                failed.push(json!({"id": c, "name": name, "error": e}));
            }
        }
    }
    (installed, failed)
}

/// Install the requested components (default: everything required that is missing).
/// Continues past individual failures and reports each one.
pub async fn install(ctx: &JobCtx, requested: &[String], editor: Option<&str>, vision: Option<&str>) -> Result<Value, String> {
    let report = component_report().await;
    let mut missing: Vec<String> = report["components"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|c| !c["installed"].as_bool().unwrap_or(false) && c["supported"].as_bool().unwrap_or(false))
        .filter(|c| (requested.is_empty() && !c["optional"].as_bool().unwrap_or(false)) || requested.iter().any(|r| c["id"] == r.as_str()))
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    let comp = |id: &str| report["components"].as_array().and_then(|a| a.iter().find(|c| c["id"] == id).cloned()).unwrap_or(json!({}));
    let (editor_named, vision_named) = (editor.is_some(), vision.is_some());
    // Having a model doesn't mean having the one that was asked for by name.
    if (editor_named || vision_named) && requested.iter().any(|r| r == "models") && !missing.iter().any(|m| m == "models") {
        missing.push("models".into());
    }
    let editor = editor.map(String::from).unwrap_or_else(|| comp("models")["editor_model"].as_str().unwrap_or("qwen3:8b").to_string());
    let vision = vision.map(String::from).unwrap_or_else(|| comp("models")["vision_model"].as_str().unwrap_or("qwen2.5vl:7b").to_string());

    let order: Vec<&'static str> = COMPONENTS.iter().copied().filter(|c| missing.iter().any(|m| m == c)).collect();
    let cannot = cannot_install(&report, requested);
    if order.is_empty() {
        let why = cannot.iter().map(|(_, why)| why.as_str()).collect::<Vec<_>>().join(" ");
        // Nothing they asked for can be installed here, so say why.
        if !cannot.is_empty() && cannot.len() == requested.len() {
            return Err(why);
        }
        let summary = if why.is_empty() { "Everything is already installed".to_string() } else { format!("The rest is already installed. {why}") };
        ctx.progress(100.0, &summary);
        return Ok(json!({"installed": [], "failed": [], "skipped": [], "summary": summary}));
    }
    let named = (editor_named, vision_named);
    let (editor, vision) = (editor.as_str(), vision.as_str());
    let (installed, mut failed) = in_turn(ctx, &order, |c, from, to| async move {
        let done: Result<String, Trouble> = match c {
            "ffmpeg" => install_ffmpeg(ctx, from, to).await,
            "yt_dlp" => install_ytdlp(ctx, from, to).await,
            "ollama" => install_ollama(ctx, from, to).await,
            "whisper" => install_whisper(ctx, from, to).await,
            "cloudflared" => install_cloudflared(ctx, from, to).await,
            "obsidian" => install_obsidian(ctx).await,
            "models" => match install_models(ctx, editor, vision, from, to).await {
                Ok((e, v)) => {
                    let env = model_settings(&load_settings(), (e.as_str(), named.0), (v.as_str(), named.1));
                    save_env_updates(&env).map(|_| format!("{e} writes, {v} looks")).map_err(Trouble::Raw)
                }
                Err(e) => Err(e),
            },
            _ => Ok("skipped".into()),
        };
        done.map_err(Trouble::plain)
    })
    .await;
    failed.splice(0..0, cannot.into_iter().map(|(id, why)| json!({"id": id, "name": part_name(&id), "error": why})));
    let names = |l: &[Value]| l.iter().map(|x| part_name(x["id"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(", ");
    let summary = match (installed.is_empty(), failed.is_empty()) {
        (_, true) => format!("Installed: {}.", names(&installed)),
        (true, false) => format!("These didn't install: {}.", names(&failed)),
        _ => format!("Installed: {}. These didn't install: {}.", names(&installed), names(&failed)),
    };
    Ok(json!({"installed": installed, "failed": failed, "summary": summary, "engine": "installer"}))
}

/// Each reason once, after the parts it's about. Without internet it's the same one for all of them.
fn why_failed(failed: &[Value]) -> String {
    let mut whys: Vec<(&str, Vec<&str>)> = Vec::new();
    for f in failed {
        let (name, why) = (f["name"].as_str().unwrap_or(""), f["error"].as_str().unwrap_or(""));
        match whys.iter_mut().find(|w| w.0 == why) {
            Some(w) => w.1.push(name),
            None => whys.push((why, vec![name])),
        }
    }
    whys.iter().map(|(why, names)| format!("{}: {why}", names.join(", "))).collect::<Vec<_>>().join(" ")
}

/// Job handler for `install_deps`.
pub async fn job_install(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let requested: Vec<String> = payload["components"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    let res = install(ctx, &requested, payload["editor_model"].as_str().filter(|s| !s.is_empty()), payload["vision_model"].as_str().filter(|s| !s.is_empty())).await?;
    if res["failed"].as_array().is_some_and(|f| !f.is_empty()) && res["installed"].as_array().is_some_and(|i| i.is_empty()) {
        // Nothing worked, so say why, not only which ones.
        return Err(why_failed(res["failed"].as_array().map_or(&[], Vec::as_slice)));
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_install_only_adds_what_is_missing() {
        let ask = |parts: &[&str], editor: &str| json!({"components": parts, "editor_model": editor, "vision_model": ""});
        let left = |active: &[Value], w: Value| still_needed(active, &w).1;
        let listener = ask(&["whisper"], "");
        assert_eq!(left(&[], listener.clone()), ["whisper"]);
        assert_eq!(left(&[ask(&["yt_dlp"], "")], listener.clone()), ["whisper"]);
        assert!(left(&[ask(&["yt_dlp"], ""), listener.clone()], ask(&["whisper", "yt_dlp"], "")).is_empty());
        // Naming nothing means everything a new computer needs.
        let rest: Vec<&str> = basics().into_iter().filter(|p| *p != "yt_dlp").collect();
        assert_eq!(left(&[ask(&["yt_dlp"], "")], ask(&[], "")), rest);
        assert!(left(&[ask(&[], "")], ask(&["ffmpeg", "models"], "")).is_empty());
        assert_eq!(left(&[ask(&[], "")], ask(&["obsidian"], "")), ["obsidian"]);
        // Another model isn't the one that's coming.
        assert_eq!(left(&[ask(&[], "")], ask(&["models"], "qwen3:14b")), ["models"]);
        assert!(left(&[ask(&["models"], "qwen3")], ask(&["models"], "qwen3:latest")).is_empty());
    }

    #[test]
    fn what_clips_need_is_installed_before_the_big_downloads() {
        let at = |c: &str| COMPONENTS.iter().position(|x| *x == c).unwrap();
        assert!(ESSENTIALS.iter().all(|e| at(e) < at("ollama")) && at("ollama") < at("models"));
    }

    #[test]
    fn youtube_links_are_known() {
        for u in ["https://www.youtube.com/watch?v=a", "https://youtu.be/a", "https://m.YouTube.com/live/a"] {
            assert!(is_youtube(u), "{u}");
        }
        for u in ["https://www.twitch.tv/videos/1", "https://notyoutube.com/a", "https://youtube.com.example.org/a", "nope"] {
            assert!(!is_youtube(u), "{u}");
        }
    }

    #[test]
    fn an_ffmpeg_without_captions_is_not_ready() {
        assert!(ffmpeg_ready(), "these tests need an FFmpeg with libass; on a Mac that's Homebrew's ffmpeg-full");
        assert!(!has_filter(&find_tool("ffmpeg").unwrap(), "left_out_of_this_build"));
        assert!(!has_filter(Path::new("no-such-ffmpeg"), "ass"));
        let dirs = extra_tool_dirs();
        let at = |end: &str| dirs.iter().position(|d| d.ends_with(end)).unwrap();
        if cfg!(target_os = "macos") {
            assert!(at("opt/ffmpeg-full/bin") < at("homebrew/bin"), "the full one has to win over the plain one");
        }
    }

    #[test]
    fn checksum_listing_formats() {
        let h = "ab".repeat(32);
        let txt = format!("{h}  ffmpeg-master-latest-win64-gpl.zip\n{h} *yt-dlp.exe\n{h}  ./ollama-linux-amd64.tgz\nbad  x\n");
        assert_eq!(checksum_for(&txt, "ffmpeg-master-latest-win64-gpl.zip").as_deref(), Some(h.as_str()));
        assert_eq!(checksum_for(&txt, "yt-dlp.exe").as_deref(), Some(h.as_str()));
        assert_eq!(checksum_for(&txt, "ollama-linux-amd64.tgz").as_deref(), Some(h.as_str()));
        assert_eq!(checksum_for(&txt, "x"), None, "malformed hash rejected");
        assert_eq!(checksum_for(&txt, "missing"), None);
    }

    #[test]
    fn release_assets_and_digests() {
        let d = "cd".repeat(32);
        let rel = json!({"assets": [
            {"name": "ollama-windows-amd64.zip", "browser_download_url": "https://github.com/x/a.zip", "size": 10, "digest": format!("sha256:{d}")},
            {"name": "ollama-windows-amd64-rocm.zip", "browser_download_url": "https://github.com/x/b.zip", "size": 20},
            {"name": "ollama-windows-arm64.zip", "browser_download_url": "https://github.com/x/c.zip", "size": 30},
            {"name": "ollama-linux-amd64-rocm.tar.zst", "browser_download_url": "https://github.com/x/d.tar.zst", "size": 40},
            {"name": "ollama-linux-amd64.tar.zst", "browser_download_url": "https://github.com/x/e.tar.zst", "size": 50},
            {"name": "ollama-linux-arm64-jetpack6.tar.zst", "browser_download_url": "https://github.com/x/f.tar.zst", "size": 60},
            {"name": "ollama-linux-arm64.tar.zst", "browser_download_url": "https://github.com/x/g.tar.zst", "size": 70},
            {"name": "ollama-darwin.tgz", "browser_download_url": "https://github.com/x/h.tgz", "size": 80},
            {"name": "Ollama.dmg", "browser_download_url": "https://github.com/x/i.dmg", "size": 90},
            {"name": "sha256sum.txt", "browser_download_url": "https://github.com/x/s.txt", "size": 1}
        ]});
        let assets = parse_release_assets(&rel);
        assert_eq!(assets.len(), 10);
        assert_eq!(assets[0].sha256.as_deref(), Some(d.as_str()));
        assert_eq!(assets[1].sha256, None);
        // Every computer CutLoop runs on, whichever one runs the test. The plain build wins over -rocm and -jetpack.
        for (os, arm, want) in [
            ("windows", false, "ollama-windows-amd64.zip"),
            ("windows", true, "ollama-windows-arm64.zip"),
            ("linux", false, "ollama-linux-amd64.tar.zst"),
            ("linux", true, "ollama-linux-arm64.tar.zst"),
            ("macos", false, "ollama-darwin.tgz"),
            ("macos", true, "ollama-darwin.tgz"),
        ] {
            assert_eq!(ollama_asset_for(&assets, os, arm).map(|a| a.name.as_str()), Some(want), "{os}, arm: {arm}");
        }
        assert!(pick_ollama_asset(&assets).is_some(), "this computer has a build");
    }

    #[test]
    fn finds_binaries_on_build_releases_when_tags_are_empty() {
        let d = "ef".repeat(32);
        let releases = vec![
            json!({"tag_name": "v1.9.6", "assets": []}),
            json!({"tag_name": "b5907", "assets": [
                {"name": "whisper-bin-x64.zip", "browser_download_url": "https://github.com/w/x.zip", "size": 9, "digest": format!("sha256:{d}")},
                {"name": "whisper-bin-ubuntu-x64.tar.gz", "browser_download_url": "https://github.com/w/u.tgz", "size": 10}
            ]}),
            json!({"tag_name": "b5454", "assets": [{"name": "whisper-bin-x64.zip", "browser_download_url": "https://github.com/w/old.zip", "size": 8}]}),
        ];
        let (assets, hit) = find_asset_in_releases(&releases, "whisper-bin-x64.zip").unwrap();
        assert_eq!(hit.url, "https://github.com/w/x.zip", "newest release that has the asset wins");
        assert_eq!(hit.sha256.as_deref(), Some(d.as_str()));
        assert_eq!(assets.len(), 2);
        assert!(find_asset_in_releases(&releases, "nope.zip").is_none());
    }

    #[test]
    fn model_names_sizes_and_fallbacks() {
        assert_eq!(normalize_model("Qwen3"), "qwen3:latest");
        assert_eq!(normalize_model("qwen3:14b"), "qwen3:14b");
        assert_eq!(approx_model_gb("qwen3:14b"), 9.3);
        assert_eq!(approx_model_gb("unknown-model:1b"), 8.0);
        let f = model_fallbacks("qwen3.5:9b", true);
        assert_eq!(f[0], "qwen3.5:9b");
        assert!(f.contains(&"qwen2.5vl:3b".to_string()));
        assert_eq!(model_fallbacks("qwen3:4b", false).iter().filter(|m| *m == "qwen3:4b").count(), 1, "no duplicate fallback");
        let (e, v) = recommended_models("gpu_8gb");
        assert_eq!((e.as_str(), v.as_str()), ("qwen3.5:4b", "qwen3.5:4b"));
        assert_eq!(recommended_models("cluster_48_500gb").0, "qwen3.6:27b", "non-Ollama tiers get a local Ollama fallback");
        assert_eq!(recommended_models("openrouter_cloud").0, "qwen3-vl:2b-instruct");
    }

    fn settings(pairs: &[(&str, &str)]) -> Settings {
        crate::config::settings_from_map(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    #[test]
    fn a_saved_ai_and_its_key_are_kept() {
        let s = settings(&[("EDITOR_PROVIDER", "anthropic"), ("EDITOR_API_KEY", "theirs"), ("VISION_PROVIDER", "ollama")]);
        let env = model_settings(&s, ("qwen3.5:4b", false), ("qwen3.5:4b", false));
        assert!(!env.keys().any(|k| k.starts_with("EDITOR_")), "{env:?}");
        assert_eq!(env["VISION_MODEL"], "qwen3.5:4b");
        // Picking a model by name in the Studio's setup is a choice to switch.
        let env = model_settings(&s, ("qwen3:4b", true), ("qwen3.5:4b", false));
        assert_eq!((env["EDITOR_PROVIDER"].as_str(), env["EDITOR_MODEL"].as_str()), ("ollama", "qwen3:4b"));
        assert_eq!(model_settings(&settings(&[("EDITOR_PROVIDER", "ollama"), ("VISION_PROVIDER", "ollama")]), ("a", false), ("b", false)).len(), 8);
    }

    #[test]
    fn models_count_only_when_the_saved_names_are_there() {
        let have = vec!["qwen3.5:4b".to_string()];
        let here = ("EDITOR_BASE_URL", "http://127.0.0.1:11434/v1");
        let eyes = ("VISION_BASE_URL", "http://127.0.0.1:11434/v1");
        let with = |provider, editor, vision| settings(&[here, eyes, ("EDITOR_PROVIDER", provider), ("VISION_PROVIDER", "ollama"), ("EDITOR_MODEL", editor), ("VISION_MODEL", vision)]);
        assert!(!saved_models_here(&with("ollama", "qwen3:14b", "qwen2.5vl:7b"), &have), "what a new install asks for isn't there");
        assert!(!saved_models_here(&with("ollama", "qwen3.5:4b", "qwen2.5vl:7b"), &have));
        assert!(saved_models_here(&with("ollama", "qwen3.5:4b", "qwen3.5:4b"), &have));
        assert!(saved_models_here(&with("anthropic", "claude", "qwen2.5vl:7b"), &have), "someone else's AI isn't Ollama's to have");
    }

    /// One line of what Ollama says, and how long after the one before.
    type Said = (u64, Value);

    /// Stands in for Ollama. `says` gets the model and how often it was asked for. Whatever it says,
    /// the connection just ends after the last line.
    async fn ollama(says: impl Fn(&str, usize) -> Vec<Said> + Send + Sync + 'static) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use axum::{Json, Router, body::Body, routing::{get, post}};
        let asked: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
        let (log, says) = (asked.clone(), std::sync::Arc::new(says));
        let pull = move |Json(b): Json<Value>| {
            let (log, says) = (log.clone(), says.clone());
            async move {
                let model = b["model"].as_str().unwrap().to_string();
                let nth = { let mut l = log.lock().unwrap(); l.push(model.clone()); l.iter().filter(|m| **m == model).count() };
                let lines = futures_util::stream::iter(says(&model, nth));
                Body::from_stream(futures_util::StreamExt::then(lines, |(ms, v)| async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    Ok::<_, std::io::Error>(format!("{v}\n"))
                }))
            }
        };
        let app = Router::new().route("/api/tags", get(async || Json(json!({"models": []})))).route("/api/pull", post(pull));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (at, asked)
    }

    fn part_way(mb: u64) -> Value {
        json!({"status": "pulling abc", "total": 6_550_000_000u64, "completed": mb * 1_000_000})
    }

    const QUICK: Patience = Patience { stall: Duration::from_secs(1), pause: Duration::from_millis(1) };

    async fn models(at: &str, editor: &str, vision: &str) -> Result<(String, String), Trouble> {
        get_models(&JobCtx::detached(), at, editor, vision, 0.0, 100.0, QUICK).await
    }

    #[tokio::test]
    async fn a_dropped_model_carries_on_with_the_same_one() {
        let (at, asked) = ollama(|_, nth| if nth == 1 { vec![(0, part_way(5000))] } else { vec![(0, part_way(6000)), (0, json!({"status": "success"}))] }).await;
        assert_eq!(models(&at, "qwen3.5:9b", "qwen3.5:9b").await, Ok(("qwen3.5:9b".into(), "qwen3.5:9b".into())));
        assert_eq!(*asked.lock().unwrap(), ["qwen3.5:9b", "qwen3.5:9b"], "once more, and once for both jobs");

        // It never gets through. That's no reason to start a different big download.
        let (at, asked) = ollama(|_, _| vec![(0, json!({"error": "max retries exceeded: read tcp 10.0.0.2:5511: connection reset"}))]).await;
        let why = models(&at, "qwen3.5:9b", "qwen3.5:9b").await.unwrap_err().plain();
        assert!(why.contains("carries on from there") && !why.contains("tcp"), "{why}");
        assert_eq!(*asked.lock().unwrap(), ["qwen3.5:9b"; 3]);
    }

    #[tokio::test]
    async fn only_a_model_that_does_not_exist_is_replaced() {
        let (at, asked) = ollama(|m, _| vec![(0, if m == "gone:9b" { json!({"error": "pull model manifest: file does not exist"}) } else { json!({"status": "success"}) })]).await;
        assert_eq!(models(&at, "gone:9b", "gone:9b").await, Ok(("qwen3-vl:4b-instruct".into(), "qwen3-vl:4b-instruct".into())));
        assert_eq!(*asked.lock().unwrap(), ["gone:9b", "qwen3-vl:4b-instruct"]);
        // Two different ones are still two downloads.
        asked.lock().unwrap().clear();
        assert_eq!(models(&at, "writes:1b", "looks:1b").await, Ok(("writes:1b".into(), "looks:1b".into())));
        assert_eq!(*asked.lock().unwrap(), ["writes:1b", "looks:1b"]);
    }

    #[tokio::test]
    async fn slow_is_fine_and_stuck_is_not() {
        // Longer than the wait, but always moving.
        let (at, asked) = ollama(|_, _| (1..=10).map(|i| (150, part_way(i * 100))).chain([(0, json!({"status": "success"}))]).collect()).await;
        assert!(models(&at, "a:1b", "a:1b").await.is_ok());
        assert_eq!(asked.lock().unwrap().len(), 1);
        // Ollama keeps talking, but nothing arrives.
        let (at, asked) = ollama(|_, nth| if nth == 1 { (0..200).map(|_| (50, part_way(7))).collect() } else { vec![(0, json!({"status": "success"}))] }).await;
        let from = Instant::now();
        assert!(models(&at, "a:1b", "a:1b").await.is_ok());
        assert!(asked.lock().unwrap().len() == 2 && from.elapsed() < Duration::from_secs(9));
        // It can also get stuck before the first piece. Only checking a whole model gets longer.
        let quiet = |first: &'static str| ollama(move |_, nth| vec![(0, json!({"status": first})), (if nth == 1 { 2500 } else { 0 }, json!({"status": "success"}))]);
        for (first, times) in [("pulling manifest", 2), ("verifying sha256 digest", 1)] {
            let (at, asked) = quiet(first).await;
            assert!(models(&at, "a:1b", "a:1b").await.is_ok());
            assert_eq!(asked.lock().unwrap().len(), times, "{first}");
        }
    }

    #[test]
    fn a_bad_connection_is_not_a_missing_model() {
        for e in ["pull model manifest: file does not exist", "model 'x:1b' not found"] {
            assert_eq!(Pull::of(e.into()), Pull::Missing, "{e}");
        }
        for e in ["pull model manifest: Get \"https://registry.ollama.ai/v2/\": dial tcp: lookup registry.ollama.ai: host not found", "max retries exceeded: EOF"] {
            assert_eq!(Pull::of(e.into()), Pull::Stopped(e.into()), "{e}");
        }
    }

    /// Windows' own box would keep a listener that can't start waiting for somebody to press OK.
    #[cfg(windows)]
    #[test]
    fn a_program_that_cannot_start_ends_by_itself() {
        // Some terminals have this on already, so start from what a double-click gives.
        // SAFETY: a number that belongs to this process.
        unsafe { SetErrorMode(0) };
        fail_quietly();
        assert_eq!(unsafe { GetErrorMode() } & 1, 1);
    }

    /// Stands in for a download site. `/slow` takes its time, `/cut` breaks off, `/stuck` stops,
    /// `/busy` works the third time, `/wait` says to wait, and `/plain` has no checksum.
    async fn site() -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use axum::{Router, body::Body, http::{StatusCode, Uri}, response::IntoResponse};
        let asked: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
        let log = asked.clone();
        let app = Router::new().fallback(move |u: Uri| {
            let log = log.clone();
            async move {
                let path = u.path().to_string();
                let nth = { let mut l = log.lock().unwrap(); l.push(path.clone()); l.iter().filter(|p| **p == path).count() };
                let drip = |n: usize, ms: u64, end: bool| {
                    Body::from_stream(futures_util::StreamExt::then(futures_util::stream::iter(0..=n), move |i| async move {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        if i < n { Ok("x") } else if end { Ok("") } else { Err(std::io::Error::other("cut")) }
                    }))
                    .into_response()
                };
                match path.as_str() {
                    "/slow" => drip(10, 150, true),
                    "/cut" => drip(3, 1, false),
                    "/stuck" => drip(2, 5000, true),
                    "/busy" if nth < 3 => StatusCode::BAD_GATEWAY.into_response(),
                    "/busy" => [("x-linked-etag", format!("\"{}\"", "ab".repeat(32)))].into_response(),
                    "/wait" => StatusCode::FORBIDDEN.into_response(),
                    _ => "fine".into_response(),
                }
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (at, asked)
    }

    #[tokio::test]
    async fn downloads_may_take_long_but_have_to_be_the_real_thing() {
        let (at, _) = site().await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("tool.exe");
        let real = hex::encode(Sha256::digest(b"xxxxxxxxxx"));
        let get = async |path: &str, sha: Option<&str>| download_within(&JobCtx::detached(), "Video engine", &format!("{at}{path}"), &dest, sha, (0.0, 1.0), Duration::from_secs(1)).await.map_err(Trouble::plain);
        assert_eq!(get("/slow", Some(&real)).await, Ok(()), "longer than the wait, but always moving");
        assert_eq!(std::fs::read(&dest).unwrap(), b"xxxxxxxxxx");
        std::fs::remove_file(&dest).unwrap();
        assert_eq!(get("/cut", Some(&real)).await, Err(DROPPED.into()));
        assert_eq!(get("/stuck", Some(&real)).await, Err(DROPPED.into()));
        assert_eq!(get("/wait", Some(&real)).await, Err(WAIT.into()));
        assert_eq!(get("/plain", Some(&real)).await, Err(NOT_REAL.into()));
        assert_eq!(get("/plain", None).await, Err(NO_PROOF.into()));
        assert!(!dest.exists(), "nothing unchecked is ever kept");
    }

    #[tokio::test]
    async fn a_hiccup_is_asked_again_and_being_told_to_wait_is_not() {
        let (at, asked) = site().await;
        let sha = async |path: &str| huggingface_lfs_sha(&format!("{at}{path}"), Duration::from_millis(1)).await.map_err(Trouble::plain);
        assert_eq!(sha("/busy").await, Ok(Some("ab".repeat(32))));
        assert_eq!(asked.lock().unwrap().len(), 3);
        assert_eq!(sha("/wait").await, Err(WAIT.into()));
        assert_eq!(asked.lock().unwrap().len(), 4);
        // Having no checksum isn't the same as not getting an answer.
        assert_eq!(sha("/plain").await, Ok(None));
        assert_eq!(huggingface_lfs_sha("http://127.0.0.1:9/x", Duration::from_millis(1)).await.map_err(Trouble::plain), Err(OFFLINE.into()));
        // The same goes for a release's list of checksums.
        let file = |name: &str, path: &str, sha256: Option<String>| Asset { name: name.into(), url: format!("{at}{path}"), size: 1, sha256 };
        let list = file("sums", "/wait", None);
        assert_eq!(expected_sha(&[list.clone()], &file("a", "/", None), Some("sums")).await, Err(Trouble::Say(WAIT.into())));
        assert_eq!(expected_sha(&[list], &file("a", "/", Some("cd".repeat(32))), Some("sums")).await, Ok(Some("cd".repeat(32))));
    }

    #[test]
    fn nobody_is_shown_what_the_computer_said() {
        let say = |e: &str| Trouble::Raw(e.into()).plain();
        assert_eq!(say("Es steht nicht genug Speicherplatz auf dem Datenträger zur Verfügung. (os error 112)"), NO_ROOM);
        assert!(say("Zugriff verweigert (os error 5)").contains("antivirus"));
        for e in ["ffprobe missing from the FFmpeg archive", "Bad zip: invalid Zip archive", "C:\\Users\\someone\\x: (os error 3)"] {
            assert_eq!(say(e), "It didn't work this time. Try again.");
        }
        for c in COMPONENTS {
            assert_ne!(part_name(c), part_name("?"), "{c} has a name for the page");
        }
    }

    #[test]
    fn one_reason_is_said_once() {
        let f = |id: &str, why: &str| json!({"id": id, "name": part_name(id), "error": why});
        assert_eq!(why_failed(&[f("ffmpeg", OFFLINE), f("ollama", "Too old."), f("whisper", OFFLINE)]), format!("Video engine, Listener: {OFFLINE} AI engine: Too old."));
    }

    #[test]
    fn an_ai_at_another_address_is_left_alone() {
        let s = settings(&[("EDITOR_PROVIDER", "ollama"), ("EDITOR_BASE_URL", "http://192.168.1.20:11434/v1"), ("VISION_PROVIDER", "ollama")]);
        assert!(own_ai(&s) && own_ai(&settings(&[("EDITOR_PROVIDER", "anthropic")])) && !own_ai(&settings(&[])) && !own_ai(&settings(&[("EDITOR_BASE_URL", "")])));
        let env = model_settings(&s, ("qwen3.5:4b", false), ("qwen3.5:4b", false));
        assert!(!env.contains_key("EDITOR_BASE_URL") && env["VISION_MODEL"] == "qwen3.5:4b", "{env:?}");
    }

    #[test]
    fn a_part_that_cannot_be_installed_says_why() {
        let report = json!({"components": [
            {"id": "ffmpeg", "installed": false, "supported": true},
            {"id": "whisper", "installed": false, "supported": false, "note": "It needs Homebrew."},
            {"id": "obsidian", "installed": true, "supported": false, "note": "x"}
        ]});
        let ask = |ids: &[&str]| cannot_install(&report, &ids.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(ask(&["ffmpeg", "whisper", "obsidian"]), [("whisper".to_string(), "It needs Homebrew.".to_string())]);
        assert!(ask(&[]).is_empty(), "nobody asked for it");
    }

    #[test]
    fn zip_extraction_blocks_zip_slip() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zpath = dir.path().join("t.zip");
        {
            let f = std::fs::File::create(&zpath).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("bin/tool.exe", o).unwrap();
            w.write_all(b"ok").unwrap();
            w.start_file("../evil.txt", o).unwrap();
            w.write_all(b"pwned").unwrap();
            w.finish().unwrap();
        }
        let out = dir.path().join("out");
        let n = extract_zip(&zpath, &out).unwrap();
        assert_eq!(n, 1, "only the safe entry is extracted");
        assert!(out.join("bin").join("tool.exe").is_file());
        assert!(!dir.path().join("evil.txt").exists(), "zip-slip entry skipped");
    }

    #[test]
    fn whisper_cli_discovery() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find_whisper_cli(dir.path()).is_none());
        let rel = dir.path().join("Release");
        std::fs::create_dir_all(&rel).unwrap();
        std::fs::write(rel.join(exe_name("main")), b"stub").unwrap();
        assert_eq!(find_whisper_cli(dir.path()).unwrap(), rel.join(exe_name("main")), "old builds only ship main");
        std::fs::write(rel.join(exe_name("whisper-cli")), b"x").unwrap();
        assert_eq!(find_whisper_cli(dir.path()).unwrap(), rel.join(exe_name("whisper-cli")), "whisper-cli wins over the deprecated main stub");
    }

    #[test]
    fn tool_dirs_include_cutloop_tools() {
        let dirs = extra_tool_dirs();
        assert!(dirs.contains(&tools_bin()));
        assert!(dirs.iter().any(|d| d.ends_with("ollama")));
    }
}
