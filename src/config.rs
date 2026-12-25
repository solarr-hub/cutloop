use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub password_salt: String,
    pub password_hash: String,
    pub session_secret: String,
    /// Trust `X-Forwarded-For` / `CF-Connecting-IP` headers (only behind a reverse proxy / tunnel).
    pub trust_proxy: bool,
    /// Extra hostnames allowed in passwordless mode (comma list). Domain names are refused by
    /// default without a password to block DNS-rebinding attacks on the local Studio.
    pub allowed_hosts: Vec<String>,
    pub editor_provider: String,
    pub editor_base_url: String,
    pub editor_api_key: String,
    pub editor_model: String,
    /// Which AI does the writing. Empty or `local` is the editor above; see `brain`.
    pub writer: String,
    pub openrouter_api_key: String,
    pub openrouter_model: String,
    pub openrouter_base_url: String,
    pub vision_provider: String,
    pub vision_base_url: String,
    pub vision_api_key: String,
    pub vision_model: String,
    /// Send one 2x2 contact sheet instead of 4 individual frames (cheaper for small-context VL models).
    pub vision_contact_sheet: bool,
    /// Also send a short WAV excerpt to Omni models (`input_audio` content part).
    pub vision_send_audio: bool,
    pub teacher_enabled: bool,
    pub teacher_base_url: String,
    pub teacher_api_key: String,
    pub teacher_model: String,
    pub openpipe_enabled: bool,
    pub openpipe_api_key: String,
    pub openpipe_base_url: String,
    pub tts_provider: String,
    pub elevenlabs_api_key: String,
    pub elevenlabs_voice_id: String,
    pub elevenlabs_base_url: String,
    pub fish_api_key: String,
    pub fish_voice_id: String,
    pub fish_paid: bool,
    pub fish_base_url: String,
    pub azure_speech_key: String,
    pub azure_speech_region: String,
    pub azure_speech_voice: String,
    pub azure_speech_base_url: String,
    /// Send every posting service to this address instead. Only for tests.
    pub posting_base_url: String,
    pub system_voice: String,
    /// The service picked on the clip wall; empty until someone picks one.
    pub voice_pick: String,
    /// Speech-to-text backend: `auto` | `openai` | `whisper_cpp` | `none`.
    pub stt_provider: String,
    pub stt_base_url: String,
    pub stt_api_key: String,
    pub stt_model: String,
    pub whisper_cpp_bin: String,
    pub whisper_cpp_model: String,
    pub queue_backend: String,
    pub redis_url: String,
    pub max_concurrent_workers: usize,
    pub worker_node_id: String,
    pub video_encoder: String,
    pub max_upload_mb: u64,
    pub update_check_enabled: bool,
    pub auto_update: bool,
    pub update_check_interval_min: u64,
    pub update_repo: String,
    pub db_backup_keep: usize,
    pub telemetry_interval_sec: u64,
    /// Public URL of this Studio (needed so webhooks / Buffer can fetch rendered media).
    pub public_base_url: String,
    pub publish_webhook_url: String,
    pub publish_webhook_secret: String,
    pub buffer_access_token: String,
    pub youtube_client_id: String,
    pub youtube_client_secret: String,
    pub youtube_refresh_token: String,
    pub youtube_privacy: String,
    // v1.0 Studio: Onboarding, Multi-Agent Teams, Remote Access, TTS/B-Roll, Auto-Post & Cluster
    pub onboarding_completed: bool,
    pub agent_team_preset: String,
    pub agent_count: usize,
    pub target_channels: usize,
    pub agent_role_models_json: String,
    pub discord_webhook_url: String,
    pub telegram_bot_token: String,
    pub telegram_chat_id: String,
    pub tts_base_url: String,
    pub tts_api_key: String,
    pub tts_voice: String,
    pub pexels_api_key: String,
    pub pixabay_api_key: String,
    pub worker_hub_token: String,
    pub auto_lora_enabled: bool,
    pub auto_lora_min_pairs: usize,
    pub backup_sync_dir: String,
    pub remote_tunnel_mode: String,
    pub cloudflare_tunnel_token: String,
    pub auto_post_approved: bool,
    pub posts_per_day_default: u32,
    // Cloud storage linking (Google Drive / OneDrive / Dropbox / S3 / R2 / Local Sync Folder)
    pub cloud_storage_provider: String,
    pub cloud_storage_remote: String,
    // Advanced llama.cpp / GGUF tuning (ideal for Tesla P40 24GB, lower-end GPUs, and CPU+RAM)
    pub llamacpp_ctx_size: u32,
    pub llamacpp_max_tokens: u32,
    /// Context window requested from local Ollama (its default 4096 is too small for VL Eyes).
    pub ollama_num_ctx: u32,
    pub llamacpp_gpu_layers: i32,
    // Phase 8: Durable Workflows, Chrome CDP Browser Auto-Scheduler & Zernio Fallback
    pub zernio_api_key: String,
    pub zernio_base_url: String,
    pub publish_driver_chain: String,
    pub chrome_binary_path: String,
    pub chrome_dry_run: bool,
    // ComfyUI Realistic AI Image & Video Generation
    pub comfyui_base_url: String,
    pub comfyui_image_model: String,
    pub comfyui_video_model: String,
    pub image_gen_base_url: String,
    pub image_gen_api_key: String,
    // Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler & Shared-Weights KV Concurrency
    /// `auto` | `channel_parallel` | `clip_swarm`
    pub swarm_execution_mode: String,
    /// Maximum agents swarming a single clip in Clip-Swarm mode (1..=10).
    pub swarm_max_agents_per_clip: usize,
    /// Queue depth threshold where Auto mode switches to Channel-Parallel (default 5).
    pub swarm_auto_parallel_threshold: usize,
    /// Shared-weights parallel KV-cache slot cap (`--parallel` / `OLLAMA_NUM_PARALLEL` / `vLLM --max-num-seqs`).
    pub max_kv_slots: usize,
    /// Optional per-channel vLLM LoRA adapter mapping (`{"slug":"adapter"}` or `slug=adapter`).
    pub vllm_channel_lora_map: String,
}

static ROOT_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Pin the CutLoop home directory for this process (used by tests & embedders).
pub fn set_root_override(path: impl Into<PathBuf>) {
    let p: PathBuf = path.into();
    let _ = fs::create_dir_all(&p);
    let abs = fs::canonicalize(&p).unwrap_or(p);
    if let Ok(mut g) = ROOT_OVERRIDE.write() {
        *g = Some(strip_verbatim(abs));
    }
}

/// `fs::canonicalize` on Windows returns `\\?\C:\...` paths, which FFmpeg and many tools reject.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\") {
            return PathBuf::from(rest.to_string());
        }
    p
}

pub fn root_dir() -> PathBuf {
    if let Ok(g) = ROOT_OVERRIDE.read()
        && let Some(p) = g.as_ref() {
            return p.clone();
        }
    if let Ok(custom) = std::env::var("CUTLOOP_HOME") {
        let p = PathBuf::from(custom);
        if !p.as_os_str().is_empty() && (p.exists() || fs::create_dir_all(&p).is_ok()) {
            return strip_verbatim(fs::canonicalize(&p).unwrap_or(p));
        }
    }
    static USUAL: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
        pick_home(&here, exe.as_deref(), user_home())
    });
    USUAL.clone()
}

/// Has CutLoop already been living here?
fn lived_in(p: &std::path::Path) -> bool {
    p.join("vault").join("_global").is_dir() || p.join("data").join("cutloop.db").is_file()
}

/// One place for everything, so `cutloop status` shows the same channels from any folder. Older
/// versions used the folder they were started from, so a folder with their data in it still wins.
fn pick_home(here: &std::path::Path, exe: Option<&std::path::Path>, user: Option<PathBuf>) -> PathBuf {
    if lived_in(here) {
        return here.into();
    }
    if let Some(e) = exe.filter(|e| lived_in(e)) {
        return e.into();
    }
    match user {
        Some(u) if fs::create_dir_all(&u).is_ok() => u,
        _ => here.into(),
    }
}

fn user_home() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        var("LOCALAPPDATA").map(|p| p.join("CutLoop"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|p| p.join("Library/Application Support/CutLoop"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|p| p.join(".local/share"))).map(|p| p.join("cutloop"))
    }
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn old_folders_still_win_and_new_ones_go_to_one_place() {
        let t = tempfile::tempdir().unwrap();
        let d = |n: &str| {
            let p = t.path().join(n);
            fs::create_dir_all(&p).unwrap();
            p
        };
        let (here, exe, user) = (d("here"), d("exe"), t.path().join("user"));
        assert_eq!(pick_home(&here, Some(&exe), Some(user.clone())), user);
        fs::create_dir_all(exe.join("vault/_global")).unwrap();
        assert_eq!(pick_home(&here, Some(&exe), Some(user.clone())), exe);
        fs::create_dir_all(here.join("data")).unwrap();
        fs::write(here.join("data/cutloop.db"), "x").unwrap();
        assert_eq!(pick_home(&here, Some(&exe), Some(user)), here);
        assert_eq!(pick_home(&d("bare"), None, None), t.path().join("bare"));
    }
}

pub fn env_path() -> PathBuf {
    root_dir().join(".env")
}

pub fn vault_dir() -> PathBuf {
    root_dir().join("vault")
}

pub fn data_dir() -> PathBuf {
    root_dir().join("data")
}

pub fn backups_dir() -> PathBuf {
    data_dir().join("backups")
}

pub fn exports_dir() -> PathBuf {
    root_dir().join("exports")
}

pub fn uploads_dir() -> PathBuf {
    root_dir().join("uploads")
}

pub fn assets_library_dir() -> PathBuf {
    root_dir().join("assets_library")
}

pub fn ensure_runtime_dirs() {
    for d in [
        vault_dir(),
        vault_dir().join("agents"),
        vault_dir().join("skills"),
        vault_dir().join("packs"),
        data_dir(),
        exports_dir(),
        uploads_dir(),
        assets_library_dir().join("bgm"),
        assets_library_dir().join("sfx"),
        assets_library_dir().join("broll"),
    ] {
        let _ = fs::create_dir_all(d);
    }
}

pub fn parse_dotenv(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        if let Some((k, v)) = trimmed.split_once('=') {
            let mut val = v.trim();
            // Strip a trailing inline comment only for unquoted values
            if !(val.starts_with('"') || val.starts_with('\''))
                && let Some(idx) = val.find(" #") {
                    val = val[..idx].trim();
                }
            let clean_v = val.trim_matches('"').trim_matches('\'').to_string();
            map.insert(k.trim().to_string(), clean_v);
        }
    }
    map
}

pub fn read_dotenv_map(path: &Path) -> HashMap<String, String> {
    fs::read_to_string(path).map(|raw| parse_dotenv(&raw)).unwrap_or_default()
}

/// Rewrite `.env` in place: keep comments & ordering, update existing keys, append new keys sorted.
pub fn merge_env_updates(existing: &str, updates: &HashMap<String, String>) -> String {
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();
    for raw in existing.lines() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#')
            && let Some((k, _)) = trimmed.split_once('=') {
                let key = k.trim().trim_start_matches("export ").trim();
                if let Some(val) = remaining.remove(key) {
                    out_lines.push(format!("{key}={}", sanitize_env_value(&val)));
                    continue;
                }
            }
        out_lines.push(raw.to_string());
    }
    let mut extra_keys: Vec<String> = remaining.keys().cloned().collect();
    extra_keys.sort();
    for k in extra_keys {
        if let Some(v) = remaining.get(&k) {
            out_lines.push(format!("{k}={}", sanitize_env_value(v)));
        }
    }
    if out_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", out_lines.join("\n"))
    }
}

/// Values may never inject extra lines into `.env`.
fn sanitize_env_value(v: &str) -> String {
    v.replace(['\r', '\n'], "").trim().to_string()
}

pub fn save_env_updates(updates: &HashMap<String, String>) -> Result<(), String> {
    let path = env_path();
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let content = merge_env_updates(&existing, updates);
    fs::write(&path, content).map_err(|e| format!("Failed writing .env: {e}"))?;
    invalidate_settings_cache();
    Ok(())
}

type CacheKey = (PathBuf, Option<SystemTime>, u64);
static SETTINGS_CACHE: LazyLock<Mutex<Option<(CacheKey, Settings)>>> = LazyLock::new(|| Mutex::new(None));

pub fn invalidate_settings_cache() {
    if let Ok(mut g) = SETTINGS_CACHE.lock() {
        *g = None;
    }
}

/// Settings are re-read only when `.env` changes (mtime/len), so per-request auth checks stay cheap.
pub fn load_settings() -> Settings {
    let path = env_path();
    let meta = fs::metadata(&path).ok();
    let key: CacheKey = (
        path.clone(),
        meta.as_ref().and_then(|m| m.modified().ok()),
        meta.as_ref().map(|m| m.len()).unwrap_or(0),
    );
    if let Ok(g) = SETTINGS_CACHE.lock()
        && let Some((k, s)) = g.as_ref()
            && *k == key {
                return s.clone();
            }
    let s = settings_from_map(&read_dotenv_map(&path));
    if let Ok(mut g) = SETTINGS_CACHE.lock() {
        *g = Some((key, s.clone()));
    }
    s
}

pub fn settings_from_map(env_map: &HashMap<String, String>) -> Settings {
    let get = |key: &str, default: &str| -> String {
        if let Some(v) = env_map.get(key) {
            return v.trim().to_string();
        }
        std::env::var(key).unwrap_or_else(|_| default.to_string()).trim().to_string()
    };
    let get_bool = |key: &str, default: bool| -> bool {
        let v = get(key, if default { "true" } else { "false" }).to_lowercase();
        matches!(v.as_str(), "1" | "true" | "yes" | "on")
    };

    Settings {
        host: get("CUTLOOP_HOST", "127.0.0.1"),
        port: get("CUTLOOP_PORT", "8420").parse().unwrap_or(8420),
        password_salt: get("CUTLOOP_PASSWORD_SALT", ""),
        password_hash: get("CUTLOOP_PASSWORD_HASH", ""),
        session_secret: get("CUTLOOP_SESSION_SECRET", ""),
        trust_proxy: get_bool("CUTLOOP_TRUST_PROXY", false),
        allowed_hosts: get("CUTLOOP_ALLOWED_HOSTS", "").split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect(),
        editor_provider: get("EDITOR_PROVIDER", "ollama"),
        editor_base_url: get("EDITOR_BASE_URL", "http://127.0.0.1:11434/v1"),
        editor_api_key: get("EDITOR_API_KEY", "ollama"),
        editor_model: get("EDITOR_MODEL", "qwen3:14b"),
        writer: get("WRITER", ""),
        openrouter_api_key: get("OPENROUTER_API_KEY", ""),
        openrouter_model: get("OPENROUTER_MODEL", ""),
        openrouter_base_url: get("OPENROUTER_BASE_URL", "https://openrouter.ai/api/v1"),
        vision_provider: get("VISION_PROVIDER", "ollama"),
        vision_base_url: get("VISION_BASE_URL", "http://127.0.0.1:11434/v1"),
        vision_api_key: get("VISION_API_KEY", "ollama"),
        vision_model: get("VISION_MODEL", "qwen2.5vl:7b"),
        vision_contact_sheet: get_bool("VISION_CONTACT_SHEET", false),
        vision_send_audio: get_bool("VISION_SEND_AUDIO", false),
        teacher_enabled: get_bool("TEACHER_ENABLED", false),
        teacher_base_url: get("TEACHER_BASE_URL", "https://api.openai.com/v1"),
        teacher_api_key: get("TEACHER_API_KEY", ""),
        teacher_model: get("TEACHER_MODEL", ""),
        openpipe_enabled: get_bool("OPENPIPE_ENABLED", false),
        openpipe_api_key: get("OPENPIPE_API_KEY", ""),
        openpipe_base_url: get("OPENPIPE_BASE_URL", "https://app.openpipe.ai/api/v1"),
        tts_provider: get("TTS_PROVIDER", "kokoro"),
        elevenlabs_api_key: get("ELEVENLABS_API_KEY", ""),
        elevenlabs_voice_id: get("ELEVENLABS_VOICE_ID", ""),
        elevenlabs_base_url: get("ELEVENLABS_BASE_URL", "https://api.elevenlabs.io"),
        fish_api_key: get("FISH_API_KEY", ""),
        fish_voice_id: get("FISH_VOICE_ID", ""),
        fish_paid: get("FISH_PAID", "false") == "true",
        fish_base_url: get("FISH_BASE_URL", "https://api.fish.audio"),
        azure_speech_key: get("AZURE_SPEECH_KEY", ""),
        azure_speech_region: get("AZURE_SPEECH_REGION", ""),
        azure_speech_voice: get("AZURE_SPEECH_VOICE", ""),
        azure_speech_base_url: get("AZURE_SPEECH_BASE_URL", ""),
        posting_base_url: get("POSTING_BASE_URL", ""),
        system_voice: get("SYSTEM_VOICE", ""),
        voice_pick: get("VOICE_PICK", ""),
        stt_provider: get("STT_PROVIDER", "auto").to_lowercase(),
        stt_base_url: get("STT_BASE_URL", "http://127.0.0.1:8080/v1"),
        stt_api_key: get("STT_API_KEY", ""),
        stt_model: get("STT_MODEL", "whisper-1"),
        whisper_cpp_bin: get("WHISPER_CPP_BIN", "whisper-cli"),
        whisper_cpp_model: get("WHISPER_CPP_MODEL", ""),
        queue_backend: get("QUEUE_BACKEND", "sqlite").to_lowercase(),
        redis_url: get("REDIS_URL", "redis://127.0.0.1:6379/0"),
        max_concurrent_workers: get("MAX_CONCURRENT_WORKERS", "1").parse::<usize>().unwrap_or(1).clamp(1, 256),
        worker_node_id: get("WORKER_NODE_ID", ""),
        video_encoder: get("VIDEO_ENCODER", "auto"),
        max_upload_mb: get("MAX_UPLOAD_MB", "8192").parse::<u64>().unwrap_or(8192).max(16),
        update_check_enabled: get_bool("UPDATE_CHECK_ENABLED", true),
        auto_update: get_bool("AUTO_UPDATE", false),
        update_check_interval_min: get("UPDATE_CHECK_INTERVAL_MIN", "360").parse().unwrap_or(360),
        update_repo: get("UPDATE_REPO", "solarr-hub/cutloop"),
        db_backup_keep: get("DB_BACKUP_KEEP", "7").parse().unwrap_or(7),
        telemetry_interval_sec: get("TELEMETRY_INTERVAL_SEC", "3").parse::<u64>().unwrap_or(3).clamp(1, 60),
        public_base_url: get("PUBLIC_BASE_URL", "").trim_end_matches('/').to_string(),
        publish_webhook_url: get("PUBLISH_WEBHOOK_URL", ""),
        publish_webhook_secret: get("PUBLISH_WEBHOOK_SECRET", ""),
        buffer_access_token: get("BUFFER_ACCESS_TOKEN", ""),
        youtube_client_id: get("YOUTUBE_CLIENT_ID", ""),
        youtube_client_secret: get("YOUTUBE_CLIENT_SECRET", ""),
        youtube_refresh_token: get("YOUTUBE_REFRESH_TOKEN", ""),
        youtube_privacy: get("YOUTUBE_PRIVACY", "private"),
        onboarding_completed: get_bool("ONBOARDING_COMPLETED", false),
        agent_team_preset: get("AGENT_TEAM_PRESET", "growth_squad").to_lowercase(),
        agent_count: get("AGENT_COUNT", "5").parse::<usize>().unwrap_or(5).clamp(1, 256),
        target_channels: get("TARGET_CHANNELS", "5").parse::<usize>().unwrap_or(5).clamp(1, 500),
        agent_role_models_json: get("AGENT_ROLE_MODELS_JSON", "{}"),
        discord_webhook_url: get("DISCORD_WEBHOOK_URL", ""),
        telegram_bot_token: get("TELEGRAM_BOT_TOKEN", ""),
        telegram_chat_id: get("TELEGRAM_CHAT_ID", ""),
        tts_base_url: get("TTS_BASE_URL", "http://127.0.0.1:8880/v1"),
        tts_api_key: get("TTS_API_KEY", ""),
        tts_voice: get("TTS_VOICE", "af_heart"),
        pexels_api_key: get("PEXELS_API_KEY", ""),
        pixabay_api_key: get("PIXABAY_API_KEY", ""),
        worker_hub_token: get("WORKER_HUB_TOKEN", ""),
        auto_lora_enabled: get_bool("AUTO_LORA_ENABLED", false),
        auto_lora_min_pairs: get("AUTO_LORA_MIN_PAIRS", "25").parse::<usize>().unwrap_or(25).max(5),
        backup_sync_dir: get("BACKUP_SYNC_DIR", ""),
        remote_tunnel_mode: get("REMOTE_TUNNEL_MODE", "off").to_lowercase(),
        cloudflare_tunnel_token: get("CLOUDFLARE_TUNNEL_TOKEN", ""),
        auto_post_approved: get_bool("AUTO_POST_APPROVED", false),
        posts_per_day_default: get("POSTS_PER_DAY_DEFAULT", "2").parse::<u32>().unwrap_or(2).clamp(1, 24),
        cloud_storage_provider: get("CLOUD_STORAGE_PROVIDER", "none").to_lowercase(),
        cloud_storage_remote: get("CLOUD_STORAGE_REMOTE", ""),
        llamacpp_ctx_size: get("LLAMACPP_CTX_SIZE", "16384").parse::<u32>().unwrap_or(16384).clamp(2048, 262144),
        llamacpp_max_tokens: get("LLAMACPP_MAX_TOKENS", "4096").parse::<u32>().unwrap_or(4096).clamp(256, 65536),
        ollama_num_ctx: get("OLLAMA_NUM_CTX", "8192").parse::<u32>().unwrap_or(8192).clamp(2048, 131_072),
        llamacpp_gpu_layers: get("LLAMACPP_GPU_LAYERS", "99").parse::<i32>().unwrap_or(99).clamp(-1, 999),
        zernio_api_key: get("ZERNIO_API_KEY", ""),
        zernio_base_url: get("ZERNIO_BASE_URL", "https://api.zernio.com/v1"),
        publish_driver_chain: get("PUBLISH_DRIVER_CHAIN", "chrome_cdp,buffer,zernio,official_api,mobile_pack"),
        chrome_binary_path: get("CHROME_BINARY_PATH", ""),
        chrome_dry_run: get_bool("CHROME_DRY_RUN", false),
        comfyui_base_url: get("COMFYUI_BASE_URL", "http://127.0.0.1:8188"),
        comfyui_image_model: get("COMFYUI_IMAGE_MODEL", "flux1-schnell-fp8.safetensors"),
        comfyui_video_model: get("COMFYUI_VIDEO_MODEL", "wan2.1_t2v_1.3B_fp16.safetensors"),
        image_gen_base_url: get("IMAGE_GEN_BASE_URL", ""),
        image_gen_api_key: get("IMAGE_GEN_API_KEY", ""),
        swarm_execution_mode: get("SWARM_EXECUTION_MODE", "auto").to_lowercase(),
        swarm_max_agents_per_clip: get("SWARM_MAX_AGENTS_PER_CLIP", "6").parse::<usize>().unwrap_or(6).clamp(1, 10),
        swarm_auto_parallel_threshold: get("SWARM_AUTO_PARALLEL_THRESHOLD", "5").parse::<usize>().unwrap_or(5).clamp(2, 100),
        max_kv_slots: get("MAX_KV_SLOTS", "4").parse::<usize>().unwrap_or(4).clamp(1, 32),
        vllm_channel_lora_map: get("VLLM_CHANNEL_LORA_MAP", ""),
    }
}

/// Stable node identifier for multi-worker clusters.
pub fn node_id() -> String {
    let s = load_settings();
    if !s.worker_node_id.trim().is_empty() {
        return s.worker_node_id.trim().to_string();
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "cutloop-node".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotenv_with_quotes_comments_and_export() {
        let raw = "# comment\nA=1\nexport B=\"two words\"\nC='x' \nD=val # trailing\nE=\"keep # hash\"\n\nBAD_LINE\n";
        let m = parse_dotenv(raw);
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two words");
        assert_eq!(m["C"], "x");
        assert_eq!(m["D"], "val");
        assert_eq!(m["E"], "keep # hash");
        assert!(!m.contains_key("BAD_LINE"));
    }

    #[test]
    fn merge_updates_preserves_comments_and_appends_sorted() {
        let existing = "# header\nA=1\nB=2\n";
        let mut up = HashMap::new();
        up.insert("B".to_string(), "20".to_string());
        up.insert("Z".to_string(), "26".to_string());
        up.insert("C".to_string(), "line\ninjection".to_string());
        let out = merge_env_updates(existing, &up);
        assert_eq!(out, "# header\nA=1\nB=20\nC=lineinjection\nZ=26\n");
    }

    #[test]
    fn settings_defaults_are_free_local() {
        let s = settings_from_map(&HashMap::from([("MAX_CONCURRENT_WORKERS".to_string(), "0".to_string())]));
        assert_eq!(s.max_concurrent_workers, 1, "workers clamp to >= 1");
        assert!(!s.teacher_enabled);
        assert_eq!(s.youtube_privacy, "private");
        assert!(s.max_upload_mb >= 16);
    }

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\C:\x\y")), PathBuf::from(r"C:\x\y"));
        assert_eq!(strip_verbatim(PathBuf::from("/tmp/a")), PathBuf::from("/tmp/a"));
    }
}
