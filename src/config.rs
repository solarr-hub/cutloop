use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub password_salt: String,
    pub password_hash: String,
    pub session_secret: String,
    pub editor_provider: String,
    pub editor_base_url: String,
    pub editor_api_key: String,
    pub editor_model: String,
    pub vision_provider: String,
    pub vision_base_url: String,
    pub vision_api_key: String,
    pub vision_model: String,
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
    pub queue_backend: String,
    pub redis_url: String,
    pub max_concurrent_workers: usize,
    pub video_encoder: String,
    pub update_check_enabled: bool,
    pub auto_update: bool,
    pub update_check_interval_min: u64,
    pub update_repo: String,
}

pub fn root_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("CUTLOOP_HOME") {
        let p = PathBuf::from(custom);
        if p.exists() {
            return p;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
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

pub fn exports_dir() -> PathBuf {
    root_dir().join("exports")
}

pub fn uploads_dir() -> PathBuf {
    root_dir().join("uploads")
}

pub fn ensure_runtime_dirs() {
    for d in [vault_dir(), data_dir(), exports_dir(), uploads_dir()] {
        let _ = fs::create_dir_all(d);
    }
}

pub fn read_dotenv_map(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return map;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let clean_v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            map.insert(k.trim().to_string(), clean_v);
        }
    }
    map
}

pub fn save_env_updates(updates: &HashMap<String, String>) -> Result<(), String> {
    let path = env_path();
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();

    for raw in existing.lines() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((k, _)) = trimmed.split_once('=') {
                let key = k.trim();
                if let Some(val) = remaining.remove(key) {
                    out_lines.push(format!("{key}={val}"));
                    continue;
                }
            }
        }
        out_lines.push(raw.to_string());
    }
    let mut extra_keys: Vec<String> = remaining.keys().cloned().collect();
    extra_keys.sort();
    for k in extra_keys {
        if let Some(v) = remaining.get(&k) {
            out_lines.push(format!("{k}={v}"));
        }
    }
    let content = if out_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", out_lines.join("\n"))
    };
    fs::write(&path, content).map_err(|e| format!("Failed writing .env: {e}"))
}

pub fn load_settings() -> Settings {
    let env_map = read_dotenv_map(&env_path());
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
        editor_provider: get("EDITOR_PROVIDER", "ollama"),
        editor_base_url: get("EDITOR_BASE_URL", "http://127.0.0.1:11434/v1"),
        editor_api_key: get("EDITOR_API_KEY", "ollama"),
        editor_model: get("EDITOR_MODEL", "qwen3:14b"),
        vision_provider: get("VISION_PROVIDER", "ollama"),
        vision_base_url: get("VISION_BASE_URL", "http://127.0.0.1:11434/v1"),
        vision_api_key: get("VISION_API_KEY", "ollama"),
        vision_model: get("VISION_MODEL", "qwen2.5vl:7b"),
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
        queue_backend: get("QUEUE_BACKEND", "sqlite"),
        redis_url: get("REDIS_URL", "redis://127.0.0.1:6379/0"),
        max_concurrent_workers: get("MAX_CONCURRENT_WORKERS", "1").parse().unwrap_or(1),
        video_encoder: get("VIDEO_ENCODER", "auto"),
        update_check_enabled: get_bool("UPDATE_CHECK_ENABLED", true),
        auto_update: get_bool("AUTO_UPDATE", false),
        update_check_interval_min: get("UPDATE_CHECK_INTERVAL_MIN", "360").parse().unwrap_or(360),
        update_repo: get("UPDATE_REPO", "solarr-hub/cutloop"),
    }
}
