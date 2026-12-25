//! Universal OpenAI-compatible model router + multimodal "VL Eyes v2".
//!
//! VL Eyes v2 extracts labelled keyframes (hook @0.5s, mid-clip, caption-heavy frame, end
//! frame), builds a 2×2 contact sheet, optionally attaches a WAV excerpt for Omni models, and
//! sends them with the 0-VRAM probe JSON to any OpenAI-compatible multimodal endpoint
//! (Qwen2.5-VL, Qwen3-VL, Qwen2.5-Omni, MiniCPM-o, cloud VL). The reply is normalized into a
//! per-category scorecard shown in Clip Review next to the inspected thumbnails.

use crate::captions::{Word, chunk_words};
use crate::config::load_settings;
use crate::jobs::JobCtx;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use reqwest::Client;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

static THINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<think>.*?</think>").unwrap());

pub const SCORE_CATEGORIES: &[&str] = &["hook", "framing", "captions", "pacing", "audio", "visual_quality"];

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

pub fn editor_endpoint(channel_profile: Option<&Value>) -> Endpoint {
    let s = load_settings();
    if let Some(ep) = crate::brain::endpoint(&s) {
        return ep;
    }
    let custom_model = channel_profile.and_then(|p| p["models"]["editor_model"].as_str()).unwrap_or("").trim();
    let custom_lora = channel_profile.and_then(|p| p["models"]["editor_lora"].as_str()).unwrap_or("").trim();
    let slug = channel_profile.and_then(|p| p["slug"].as_str()).unwrap_or("").trim();
    let base = if !custom_model.is_empty() { custom_model } else { s.editor_model.as_str() };
    let model = if !custom_lora.is_empty() && s.editor_provider == "vllm" {
        custom_lora.to_string()
    } else {
        crate::providers::resolve_channel_model(base, &s.editor_provider, slug)
    };
    Endpoint {
        name: s.editor_provider,
        base_url: s.editor_base_url.trim_end_matches('/').to_string(),
        api_key: if s.editor_api_key.is_empty() { "local".into() } else { s.editor_api_key },
        model,
    }
}

pub fn vision_endpoint(channel_profile: Option<&Value>) -> Endpoint {
    let s = load_settings();
    let custom = channel_profile.and_then(|p| p["models"]["vision_model"].as_str()).unwrap_or("").trim();
    Endpoint {
        name: s.vision_provider,
        base_url: s.vision_base_url.trim_end_matches('/').to_string(),
        api_key: if s.vision_api_key.is_empty() { "local".into() } else { s.vision_api_key },
        model: if !custom.is_empty() { custom.to_string() } else { s.vision_model },
    }
}

pub fn teacher_endpoint() -> Option<Endpoint> {
    let s = load_settings();
    if !s.teacher_enabled || s.teacher_model.is_empty() || s.teacher_base_url.is_empty() {
        return None;
    }
    Some(Endpoint {
        name: "teacher".into(),
        base_url: s.teacher_base_url.trim_end_matches('/').to_string(),
        api_key: if s.teacher_api_key.is_empty() { "teacher".into() } else { s.teacher_api_key },
        model: s.teacher_model,
    })
}

fn client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())
}

pub fn is_antigravity(provider: &str, base_url: &str) -> bool {
    let p = provider.trim().to_lowercase();
    let u = base_url.trim().to_lowercase();
    p == "antigravity" || p == "agy" || u.starts_with("antigravity://") || u.starts_with("agy://")
}

/// Normalize short Antigravity model aliases (`opus-5.5`, `gemini-4-neon`, etc.) into exact `agy models` IDs.
pub fn normalize_agy_model(model: &str) -> String {
    let m = model.trim();
    match m.to_lowercase().as_str() {
        "" | "opus-5.5" | "claude-opus-5.5" | "claude-opus-5-5" => "claude-opus-5-5-medium".into(),
        "opus-5.5-low" | "claude-opus-5.5-low" => "claude-opus-5-5-low".into(),
        "opus-5.5-medium" | "claude-opus-5.5-medium" => "claude-opus-5-5-medium".into(),
        "opus-5.5-high" | "claude-opus-5.5-high" => "claude-opus-5-5-high".into(),
        "sonnet-5.5" | "claude-sonnet-5.5" | "claude-sonnet-5-5" => "claude-sonnet-5-5-medium".into(),
        "sonnet-5.5-low" | "claude-sonnet-5.5-low" => "claude-sonnet-5-5-low".into(),
        "sonnet-5.5-high" | "claude-sonnet-5.5-high" => "claude-sonnet-5-5-high".into(),
        "gemini-4-neon" | "gemini-4-neon-default" => "gemini-4-neon-medium".into(),
        "gemini-4-carbon" => "gemini-4-carbon-medium".into(),
        "gemini-4-hydrogen" => "gemini-4-hydrogen-medium".into(),
        _ => m.to_string(),
    }
}

/// Locate the `agy` Antigravity CLI binary (`AGY_EXECUTABLE`, custom `antigravity:///path`, `~/.local/bin/agy`, or `PATH`).
pub fn resolve_agy_binary(base_url: &str) -> Option<PathBuf> {
    let custom = base_url
        .trim()
        .strip_prefix("antigravity://")
        .or_else(|| base_url.trim().strip_prefix("agy://"))
        .unwrap_or("")
        .trim();
    if !custom.is_empty() && !matches!(custom.to_lowercase().as_str(), "local" | "cli" | "default") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    for var in ["AGY_EXECUTABLE", "AGY_BIN"] {
        if let Ok(v) = std::env::var(var) {
            let p = PathBuf::from(v.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !home.is_empty() {
        let h = PathBuf::from(&home);
        candidates.push(h.join(".local/bin/agy"));
        candidates.push(h.join(".local/bin/agy.exe"));
        candidates.push(h.join("bin/agy"));
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&local_app).join("Programs/antigravity/agy.exe"));
        candidates.push(PathBuf::from(&local_app).join("antigravity/agy.exe"));
    }
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    let bin_name = if cfg!(windows) { "agy.exe" } else { "agy" };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(bin_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn parse_agy_models_output(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.to_lowercase().starts_with("fetching ") {
            continue;
        }
        if let Some(id) = trimmed.split('\t').next().map(str::trim)
            && !id.is_empty()
            && !id.contains(' ')
        {
            out.push(id.to_string());
        }
    }
    out
}

async fn probe_antigravity(base_url: &str) -> Value {
    let started = std::time::Instant::now();
    let Some(bin) = resolve_agy_binary(base_url) else {
        return json!({
            "ok": false,
            "status": 0,
            "models": [],
            "error": "Antigravity CLI (agy) not found in ~/.local/bin or PATH. Install Antigravity CLI and sign in, or switch to Direct API / Local Ollama."
        });
    };
    let bin_str = bin.to_string_lossy().to_string();
    let res = tokio::time::timeout(
        Duration::from_secs(12),
        crate::util::tokio_cmd(&bin_str).arg("models").kill_on_drop(true).output(),
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(Ok(out)) if out.status.success() => {
            let txt = String::from_utf8_lossy(&out.stdout);
            let models = parse_agy_models_output(&txt);
            json!({"ok": !models.is_empty(), "status": 200, "latency_ms": latency_ms, "models": models, "binary": bin_str})
        }
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            json!({"ok": false, "status": 500, "latency_ms": latency_ms, "models": [], "binary": bin_str, "error": err.chars().take(200).collect::<String>()})
        }
        Ok(Err(e)) => json!({"ok": false, "status": 0, "latency_ms": latency_ms, "models": [], "error": e.to_string()}),
        Err(_) => json!({"ok": false, "status": 504, "latency_ms": latency_ms, "models": [], "error": "Timed out running `agy models`"}),
    }
}

pub async fn probe_endpoint(base_url: &str, api_key: &str) -> Value {
    let base = base_url.trim_end_matches('/');
    if is_antigravity("", base) {
        return probe_antigravity(base).await;
    }
    let is_anthropic = base.to_lowercase().contains("anthropic.com") || api_key.starts_with("sk-ant-");
    let url = if is_anthropic && !base.ends_with("/v1") {
        format!("{base}/v1/models")
    } else {
        format!("{base}/models")
    };
    let Ok(c) = Client::builder()
        .connect_timeout(Duration::from_millis(1200))
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return json!({"ok": false, "status": 0, "models": [], "error": "HTTP client init failed"});
    };
    let started = std::time::Instant::now();
    let mut req = c.get(&url);
    if is_anthropic {
        req = req.header("anthropic-version", "2023-06-01");
        if !api_key.is_empty() {
            req = req.header("x-api-key", api_key);
        }
    } else if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let latency_ms = started.elapsed().as_millis() as u64;
            if status >= 400 {
                let err = resp.text().await.unwrap_or_default();
                return json!({"ok": false, "status": status, "latency_ms": latency_ms, "models": [], "error": err.chars().take(200).collect::<String>()});
            }
            let body: Value = resp.json().await.unwrap_or(json!({}));
            let models: Vec<String> = body["data"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|m| m["id"].as_str().map(String::from)).take(50).collect())
                .unwrap_or_default();
            json!({"ok": true, "status": status, "latency_ms": latency_ms, "models": models})
        }
        Err(e) => json!({"ok": false, "status": 0, "models": [], "error": e.to_string()}),
    }
}

async fn log_openpipe(messages: &Value, completion: &str, tags: Value) {
    let s = load_settings();
    if !s.openpipe_enabled || s.openpipe_api_key.is_empty() {
        return;
    }
    let url = format!("{}/report", s.openpipe_base_url.trim_end_matches('/'));
    let Ok(c) = client(8) else { return };
    let payload = json!({
        "reqPayload": {"messages": messages, "model": s.editor_model},
        "respPayload": {"choices": [{"message": {"role": "assistant", "content": completion}}]},
        "statusCode": 200,
        "tags": tags
    });
    let _ = c.post(url).bearer_auth(&s.openpipe_api_key).json(&payload).send().await;
}

/// Convert OpenAI-style chat messages (string or content-part arrays) into Ollama's native
/// `/api/chat` shape: text joined into `content`, `data:` image URLs moved to `images` (base64).
pub fn to_ollama_messages(messages: &Value) -> Value {
    let msgs = messages.as_array().cloned().unwrap_or_default();
    Value::Array(
        msgs.iter()
            .map(|m| {
                let role = m["role"].as_str().unwrap_or("user");
                match &m["content"] {
                    Value::Array(parts) => {
                        let mut text = Vec::new();
                        let mut images = Vec::new();
                        for p in parts {
                            match p["type"].as_str() {
                                Some("text") => text.push(p["text"].as_str().unwrap_or("").to_string()),
                                Some("image_url") => {
                                    let url = p["image_url"]["url"].as_str().or(p["image_url"].as_str()).unwrap_or("");
                                    if let Some((_, b64)) = url.split_once(";base64,") {
                                        images.push(Value::String(b64.to_string()));
                                    }
                                }
                                _ => {} // input_audio etc. are not supported by Ollama's chat API
                            }
                        }
                        let mut o = json!({"role": role, "content": text.join("
")});
                        if !images.is_empty() {
                            o["images"] = Value::Array(images);
                        }
                        o
                    }
                    other => json!({"role": role, "content": other.as_str().unwrap_or("")}),
                }
            })
            .collect(),
    )
}

/// Ollama's native API: lets CutLoop set the context window per request (the OpenAI-compatible
/// endpoint is stuck at Ollama's 4096-token default, which VL Eyes' 4 frames + probes exceed).
async fn ollama_native_chat(messages: &Value, ep: &Endpoint, temperature: f32, json_mode: bool, max_toks: u32) -> Result<String, String> {
    let root = ep.base_url.trim_end_matches('/').trim_end_matches("/v1").to_string();
    let s = load_settings();
    let num_ctx = s.ollama_num_ctx;
    let mut body = json!({
        "model": ep.model,
        "messages": to_ollama_messages(messages),
        "stream": false,
        // Structured JSON tasks: skip long hidden "thinking" so replies are fast and never truncated.
        "think": false,
        // Give the graphics memory back soon after the last question instead of holding it for five minutes.
        "keep_alive": "45s",
        "options": {"temperature": temperature, "num_ctx": num_ctx, "num_predict": max_toks.min(num_ctx / 2)}
    });
    if json_mode {
        body["format"] = json!("json");
    }
    let c = client(600)?;
    let mut resp = c.post(format!("{root}/api/chat")).json(&body).send().await.map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 400 {
        // Older Ollama / non-thinking models may reject the `think` flag: retry without it.
        if let Some(o) = body.as_object_mut() {
            o.remove("think");
        }
        resp = c.post(format!("{root}/api/chat")).json(&body).send().await.map_err(|e| e.to_string())?;
    }
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("HTTP {code}: {}", txt.chars().take(240).collect::<String>()));
    }
    let data: Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(data["message"]["content"].as_str().unwrap_or("").trim().to_string())
}

/// One digit, read finer than a digit: a model torn between 6 and 7 counts as 6.5. That's what
/// makes the marks of a small model worth sorting by.
pub async fn rate(messages: Value, ep: &Endpoint) -> Result<f64, String> {
    let root = ep.base_url.trim_end_matches('/').trim_end_matches("/v1");
    let mut body = json!({
        "model": ep.model, "messages": to_ollama_messages(&messages), "stream": false, "think": false, "keep_alive": "45s",
        "logprobs": true, "top_logprobs": 20,
        "options": {"temperature": 0, "num_ctx": 4096, "num_predict": 1}
    });
    let c = client(120)?;
    let mut r = c.post(format!("{root}/api/chat")).json(&body).send().await.map_err(|e| e.to_string())?;
    if r.status().as_u16() == 400 {
        // Models that never think refuse to be told not to.
        body.as_object_mut().map(|o| o.remove("think"));
        r = c.post(format!("{root}/api/chat")).json(&body).send().await.map_err(|e| e.to_string())?;
    }
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    expected_digit(&r.json().await.map_err(|e| e.to_string())?).ok_or("it didn't give a mark".into())
}

fn expected_digit(v: &Value) -> Option<f64> {
    let digit = |t: &str| t.trim().parse::<u32>().ok().filter(|d| *d < 10 && t.trim().len() == 1).map(f64::from);
    let (mut sum, mut all) = (0.0, 0.0);
    for t in v["logprobs"][0]["top_logprobs"].as_array().into_iter().flatten() {
        if let (Some(d), Some(p)) = (t["token"].as_str().and_then(digit), t["logprob"].as_f64()) {
            sum += d * p.exp();
            all += p.exp();
        }
    }
    // Older versions of Ollama don't say how sure it was.
    if all > 0.0 { Some(sum / all) } else { v["message"]["content"].as_str().and_then(digit) }
}

/// Convert OpenAI-style chat messages (including base64 `image_url` parts) into Anthropic's
/// native `/v1/messages` format: returns `(system_prompt, messages_array)`.
pub fn to_anthropic_messages(messages: &Value) -> (String, Value) {
    let msgs = messages.as_array().cloned().unwrap_or_default();
    let mut sys_parts: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();

    for m in &msgs {
        let role = m["role"].as_str().unwrap_or("user");
        if role == "system" {
            if let Some(s) = m["content"].as_str()
                && !s.trim().is_empty()
            {
                sys_parts.push(s.trim().to_string());
            }
            continue;
        }
        let target_role = if role == "assistant" { "assistant" } else { "user" };
        let content_blocks: Vec<Value> = match &m["content"] {
            Value::Array(parts) => {
                let mut blocks = Vec::new();
                for p in parts {
                    match p["type"].as_str() {
                        Some("text") => {
                            let t = p["text"].as_str().unwrap_or("");
                            if !t.is_empty() {
                                blocks.push(json!({"type": "text", "text": t}));
                            }
                        }
                        Some("image_url") => {
                            let url = p["image_url"]["url"].as_str().or(p["image_url"].as_str()).unwrap_or("");
                            if let Some((prefix, b64)) = url.split_once(";base64,") {
                                let mime = prefix.strip_prefix("data:").unwrap_or("image/jpeg");
                                blocks.push(json!({
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": mime,
                                        "data": b64
                                    }
                                }));
                            }
                        }
                        _ => {}
                    }
                }
                blocks
            }
            other => {
                let t = other.as_str().unwrap_or("");
                vec![json!({"type": "text", "text": t})]
            }
        };
        if content_blocks.is_empty() {
            continue;
        }
        // Anthropic requires strictly alternating user/assistant turns; merge consecutive same-role messages.
        if let Some(last) = out.last_mut()
            && last["role"].as_str() == Some(target_role)
            && let Some(arr) = last["content"].as_array_mut()
        {
            arr.extend(content_blocks);
            continue;
        }
        out.push(json!({"role": target_role, "content": content_blocks}));
    }
    if out.is_empty() {
        out.push(json!({"role": "user", "content": [{"type": "text", "text": "Proceed."}]}));
    } else if out[0]["role"].as_str() != Some("user") {
        out.insert(0, json!({"role": "user", "content": [{"type": "text", "text": "Proceed."}]}));
    }
    (sys_parts.join("\n\n"), Value::Array(out))
}

/// Anthropic Claude native Messages API (`POST https://api.anthropic.com/v1/messages`).
async fn anthropic_native_chat(messages: &Value, ep: &Endpoint, temperature: f32, json_mode: bool, max_toks: u32) -> Result<String, String> {
    let base = ep.base_url.trim_end_matches('/');
    let url = if base.ends_with("/messages") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    };
    let (mut system_prompt, anth_msgs) = to_anthropic_messages(messages);
    if json_mode && !system_prompt.to_lowercase().contains("json") {
        if !system_prompt.is_empty() {
            system_prompt.push_str("\n\n");
        }
        system_prompt.push_str("Return ONLY a valid JSON object with no markdown fences or extra commentary.");
    }
    let mut body = json!({
        "model": ep.model,
        "max_tokens": max_toks.clamp(256, 8192),
        "temperature": temperature.clamp(0.0, 1.0),
        "messages": anth_msgs
    });
    if !system_prompt.is_empty() {
        body["system"] = json!(system_prompt);
    }
    let c = client(300)?;
    let resp = c
        .post(&url)
        .header("x-api-key", &ep.api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("Anthropic HTTP {code}: {}", txt.chars().take(240).collect::<String>()));
    }
    let data: Value = resp.json().await.map_err(|e| e.to_string())?;
    let text = data["content"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|b| if b["type"].as_str() == Some("text") { b["text"].as_str() } else { None })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Ok(text.trim().to_string())
}

/// Antigravity CLI (`agy`) native runner: executes `claude-opus-5-5-*`, `gemini-4-neon-*`, etc.
/// directly through the authenticated local `agy` CLI with zero API keys required.
/// Any attached base64 images/audio or video paths are staged for multimodal `read_file` inspection.
async fn antigravity_native_chat(messages: &Value, ep: &Endpoint, json_mode: bool) -> Result<String, String> {
    let bin = resolve_agy_binary(&ep.base_url).ok_or_else(|| {
        "Antigravity CLI (agy) not found in ~/.local/bin or PATH. Install Antigravity CLI or switch provider.".to_string()
    })?;
    let model = normalize_agy_model(&ep.model);
    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let mut sections: Vec<String> = Vec::new();
    let mut media_paths: Vec<PathBuf> = Vec::new();
    let mut extra_dirs: Vec<PathBuf> = Vec::new();
    let mut img_idx = 0usize;

    for m in messages.as_array().cloned().unwrap_or_default() {
        let role = m["role"].as_str().unwrap_or("user").to_uppercase();
        match &m["content"] {
            Value::Array(parts) => {
                let mut text_parts = Vec::new();
                for p in parts {
                    match p["type"].as_str() {
                        Some("text") => {
                            let t = p["text"].as_str().unwrap_or("").trim();
                            if !t.is_empty() {
                                text_parts.push(t.to_string());
                            }
                        }
                        Some("image_url") => {
                            let url = p["image_url"]["url"].as_str().or(p["image_url"].as_str()).unwrap_or("");
                            if let Some((prefix, b64)) = url.split_once(";base64,")
                                && let Ok(bytes) = STANDARD.decode(b64)
                            {
                                let ext = if prefix.contains("png") { "png" } else if prefix.contains("webp") { "webp" } else { "jpg" };
                                img_idx += 1;
                                let path = tmp.path().join(format!("frame_{img_idx}.{ext}"));
                                if std::fs::write(&path, bytes).is_ok() {
                                    media_paths.push(path);
                                }
                            }
                        }
                        Some("input_audio") => {
                            if let Some(b64) = p["input_audio"]["data"].as_str()
                                && let Ok(bytes) = STANDARD.decode(b64)
                            {
                                let path = tmp.path().join("audio_excerpt.wav");
                                if std::fs::write(&path, bytes).is_ok() {
                                    media_paths.push(path);
                                }
                            }
                        }
                        Some("video_path") => {
                            if let Some(vp) = p["path"].as_str() {
                                let pb = PathBuf::from(vp);
                                if pb.is_file() {
                                    if let Some(parent) = pb.parent() {
                                        extra_dirs.push(parent.to_path_buf());
                                    }
                                    media_paths.push(pb);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    sections.push(format!("[{role}]\n{}", text_parts.join("\n")));
                }
            }
            other => {
                let t = other.as_str().unwrap_or("").trim();
                if !t.is_empty() {
                    sections.push(format!("[{role}]\n{t}"));
                }
            }
        }
    }

    if !media_paths.is_empty() {
        let list = media_paths
            .iter()
            .map(|p| format!("- {}", p.to_string_lossy()))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!(
            "[ATTACHED MEDIA — USE YOUR read_file TOOL TO INSPECT THESE FILES BEFORE REPLYING]\n{list}"
        ));
    }
    if json_mode {
        sections.push("OUTPUT RULE: Return ONLY a single valid raw JSON object with no markdown fences, preamble, or extra commentary.".into());
    }

    let full_prompt = sections.join("\n\n");
    let mut needs_tools = !media_paths.is_empty();
    let cli_prompt = if full_prompt.len() > 20_000 {
        let pfile = tmp.path().join("cutloop_prompt.txt");
        std::fs::write(&pfile, &full_prompt).map_err(|e| format!("write prompt file: {e}"))?;
        needs_tools = true;
        format!(
            "Use your read_file tool to read {} completely and follow every instruction inside it. Return ONLY the requested final answer.",
            pfile.to_string_lossy()
        )
    } else {
        full_prompt
    };

    let bin_str = bin.to_string_lossy().to_string();
    let mut cmd = crate::util::tokio_cmd(&bin_str);
    cmd.args([
        "--model",
        &model,
        "--output-format",
        "text",
        "--disable-slash-commands",
        "--print-timeout",
        "240s",
    ]);
    if needs_tools {
        cmd.arg("--dangerously-skip-permissions");
        cmd.arg("--add-dir").arg(tmp.path());
        for d in &extra_dirs {
            cmd.arg("--add-dir").arg(d);
        }
    }
    cmd.arg(format!("-p={cli_prompt}")).kill_on_drop(true);

    let out = tokio::time::timeout(Duration::from_secs(260), cmd.output())
        .await
        .map_err(|_| "Antigravity CLI timed out after 260s".to_string())?
        .map_err(|e| format!("Failed to spawn agy: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = if !stderr.trim().is_empty() { stderr } else { stdout };
        return Err(format!("Antigravity CLI ({model}) failed: {}", detail.trim().chars().take(260).collect::<String>()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn chat_completion(messages: Value, ep: &Endpoint, temperature: f32, json_mode: bool, openpipe_tags: Option<Value>) -> Result<String, String> {
    let max_toks = load_settings().llamacpp_max_tokens.clamp(256, 65536);
    if ep.name.starts_with("cli-") {
        let content = crate::brain::ask(&ep.name, &messages, json_mode).await?;
        if let Some(tags) = openpipe_tags {
            log_openpipe(&messages, &content, tags).await;
        }
        return Ok(content);
    }
    if is_antigravity(&ep.name, &ep.base_url) {
        let content = antigravity_native_chat(&messages, ep, json_mode).await?;
        if let Some(tags) = openpipe_tags {
            log_openpipe(&messages, &content, tags).await;
        }
        return Ok(content);
    }
    if ep.name == "ollama" {
        let content = ollama_native_chat(&messages, ep, temperature, json_mode, max_toks).await?;
        if let Some(tags) = openpipe_tags {
            log_openpipe(&messages, &content, tags).await;
        }
        return Ok(content);
    }
    if ep.name == "anthropic" || ep.base_url.to_lowercase().contains("anthropic.com") {
        let content = anthropic_native_chat(&messages, ep, temperature, json_mode, max_toks).await?;
        if let Some(tags) = openpipe_tags {
            log_openpipe(&messages, &content, tags).await;
        }
        return Ok(content);
    }
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let c = client(300)?;
    let mut body = json!({"model": ep.model, "messages": messages, "temperature": temperature, "max_tokens": max_toks});
    if json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }
    let mut resp = c
        .post(&url)
        .bearer_auth(&ep.api_key)
        .header("HTTP-Referer", "https://github.com/solarr-hub/cutloop")
        .header("X-Title", "CutLoop AI Video Studio")
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    // OpenRouter says 404 when no model behind a name can promise JSON.
    if matches!(resp.status().as_u16(), 400 | 404) && json_mode {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("response_format");
        }
        resp = c.post(&url).bearer_auth(&ep.api_key).json(&body).send().await.map_err(|e| e.to_string())?;
    }
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("HTTP {code}: {}", txt.chars().take(240).collect::<String>()));
    }
    let data: Value = resp.json().await.map_err(|e| e.to_string())?;
    let content = data["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string();
    if let Some(tags) = openpipe_tags {
        log_openpipe(&body["messages"], &content, tags).await;
    }
    Ok(content)
}

/// Pull the first JSON object out of a model reply (handles `<think>` blocks and ``` fences).
pub fn extract_json_object(raw: &str) -> Result<Value, String> {
    let cleaned = THINK_RE.replace_all(raw, "").trim().to_string();
    let slice = match (cleaned.find('{'), cleaned.rfind('}')) {
        (Some(s), Some(e)) if e > s => &cleaned[s..=e],
        _ => cleaned.as_str(),
    };
    serde_json::from_str::<Value>(slice).map_err(|e| format!("Invalid JSON from model: {e}"))
}

pub async fn chat_json(messages: Value, ep: &Endpoint, temperature: f32, openpipe_tags: Option<Value>) -> Result<(Value, String), String> {
    let raw = chat_completion(messages, ep, temperature, true, openpipe_tags).await?;
    let parsed = extract_json_object(&raw)?;
    Ok((parsed, raw))
}

// ---------------------------------------------------------------------------
// VL Eyes v2
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct InspectFrame {
    pub label: String,
    pub t: f64,
    pub path: PathBuf,
}

/// Midpoint of the on-screen caption chunk with the most characters.
pub fn caption_heavy_time(words: &[Word]) -> Option<f64> {
    chunk_words(words, 4, 0.65)
        .into_iter()
        .max_by_key(|c| c.iter().map(|w| w.text.chars().count()).sum::<usize>())
        .map(|c| (c[0].start + c.last().map(|w| w.end).unwrap_or(c[0].start)) / 2.0)
}

/// Labelled timestamps to inspect: hook @0.5s, mid-clip, caption-heavy, end frame.
pub fn plan_inspection_times(dur: f64, caption_peak: Option<f64>) -> Vec<(String, f64)> {
    let d = dur.max(0.6);
    let clamp = |t: f64| t.clamp(0.0, (d - 0.15).max(0.0));
    vec![
        ("hook".into(), clamp(0.5)),
        ("mid".into(), clamp(d / 2.0)),
        ("captions".into(), clamp(caption_peak.unwrap_or(d * 0.3))),
        ("end".into(), clamp(d - 0.3)),
    ]
}

async fn extract_frame(video: &Path, t: f64, dest: &Path) -> bool {
    crate::util::tokio_cmd("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.3}"), "-i"])
        .arg(video)
        .args(["-frames:v", "1", "-vf", "scale=-2:640", "-q:v", "4"])
        .arg(dest)
        .kill_on_drop(true)
        .output()
        .await
        .map(|o| o.status.success() && dest.exists())
        .unwrap_or(false)
}

/// Compose up to 4 frames into a 2×2 contact sheet (pure Rust, `image` crate).
pub fn build_contact_sheet(frames: &[PathBuf], out: &Path) -> Option<PathBuf> {
    let (cw, ch) = (270u32, 480u32);
    let mut sheet = image::RgbImage::from_pixel(cw * 2, ch * 2, image::Rgb([8, 12, 20]));
    let mut placed = 0;
    for (i, p) in frames.iter().take(4).enumerate() {
        let Ok(img) = image::open(p) else { continue };
        let thumb = img.resize_to_fill(cw, ch, image::imageops::FilterType::Triangle).to_rgb8();
        let (x, y) = ((i as u32 % 2) * cw, (i as u32 / 2) * ch);
        image::imageops::overlay(&mut sheet, &thumb, x as i64, y as i64);
        placed += 1;
    }
    if placed == 0 {
        return None;
    }
    sheet.save(out).ok().map(|_| out.to_path_buf())
}

async fn audio_excerpt_b64(video: &Path) -> Option<String> {
    let tmp = tempfile::tempdir().ok()?;
    let wav = tmp.path().join("eyes.wav");
    let ok = crate::util::tokio_cmd("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-t", "20", "-i"])
        .arg(video)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&wav)
        .kill_on_drop(true)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return None;
    }
    tokio::fs::read(&wav).await.ok().map(|b| STANDARD.encode(b))
}

/// Deterministic probe-based scorecard (used when the VL endpoint is offline and to fill gaps).
pub fn deterministic_scorecard(probes: &Value) -> (Value, Vec<Value>, i64) {
    let mut defects = Vec::new();
    let mut card = serde_json::Map::new();
    let peak = probes["audio"]["true_peak_db"].as_f64().or(probes["audio"]["max_volume_db"].as_f64()).unwrap_or(-3.0);
    let lufs = probes["audio"]["integrated_lufs"].as_f64();
    let sharp = probes["video"]["sharpness_score"].as_f64().unwrap_or(60.0);
    let silence = probes["pacing"]["silence_ratio"].as_f64().unwrap_or(0.0);
    let (w, h) = (probes["video"]["width"].as_i64().unwrap_or(1080), probes["video"]["height"].as_i64().unwrap_or(1920));

    let mut audio = 8.0;
    if peak > -0.4 {
        audio -= 4.0;
        defects.push(json!({"category": "audio", "timestamp": "0:00", "issue": "Audio peak clipping detected", "suggested_patch": {"audio.target_lufs": -14.5}}));
    }
    if let Some(l) = lufs
        && !(-17.5..=-10.5).contains(&l) {
            audio -= 2.0;
            defects.push(json!({"category": "audio", "timestamp": "0:00", "issue": format!("Integrated loudness {l:.1} LUFS is off the -14 LUFS target"), "suggested_patch": {"audio.target_lufs": -14.0}}));
        }
    card.insert("audio".into(), json!(audio));
    let mut visual = (sharp / 10.0).clamp(2.0, 9.0);
    if sharp < 35.0 {
        visual = visual.min(4.0);
        defects.push(json!({"category": "visual", "timestamp": "0:00", "issue": "Low sharpness / blurry footage", "suggested_patch": {"visual.min_height": 1080}}));
    }
    card.insert("visual_quality".into(), json!((visual * 10.0).round() / 10.0));
    let mut pacing = 8.0;
    if silence > 0.22 {
        pacing = 4.0;
        defects.push(json!({"category": "pacing", "timestamp": "0:00", "issue": "Excessive dead air", "suggested_patch": {"silence_trim.min_silence_sec": 0.25}}));
    }
    card.insert("pacing".into(), json!(pacing));
    let vertical = h > w;
    card.insert("framing".into(), json!(if vertical { 7.0 } else { 3.0 }));
    if !vertical {
        defects.push(json!({"category": "visual", "timestamp": "0:00", "issue": "Output is not vertical 9:16", "suggested_patch": {}}));
    }
    card.insert("hook".into(), json!(7.0));
    card.insert("captions".into(), json!(6.0));
    let avg: f64 = card.values().filter_map(|v| v.as_f64()).sum::<f64>() / card.len() as f64;
    let score = (avg * 10.0).round() as i64 - 4 * defects.len() as i64;
    (Value::Object(card), defects, score.clamp(0, 100))
}

/// Normalize a VL model reply into a stable report shape.
pub fn normalize_vl_report(parsed: &Value, probes: &Value) -> Value {
    let (fallback_card, fallback_defects, fallback_score) = deterministic_scorecard(probes);
    let mut card = serde_json::Map::new();
    for cat in SCORE_CATEGORIES {
        let v = parsed["scorecard"][*cat]
            .as_f64()
            .or_else(|| parsed["scorecard"][*cat]["score"].as_f64())
            .map(|v| if v > 10.0 { v / 10.0 } else { v })
            .unwrap_or_else(|| fallback_card[*cat].as_f64().unwrap_or(6.0));
        card.insert((*cat).into(), json!((v.clamp(0.0, 10.0) * 10.0).round() / 10.0));
    }
    let score = parsed["score"].as_f64().map(|s| if s <= 10.0 { s * 10.0 } else { s }).map(|s| s.round() as i64).unwrap_or(fallback_score).clamp(0, 100);
    let verdict = match parsed["verdict"].as_str().map(|s| s.to_uppercase()) {
        Some(v) if ["APPROVE", "RE_EDIT", "TRASH"].contains(&v.as_str()) => v,
        _ => if score >= 80 { "APPROVE".into() } else { "RE_EDIT".into() },
    };
    let mut defects: Vec<Value> = parsed["defects"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    let issue = d["issue"].as_str().or_else(|| d.as_str())?.trim().to_string();
                    (!issue.is_empty()).then(|| {
                        json!({
                            "category": d["category"].as_str().unwrap_or("visual"),
                            "timestamp": d["timestamp"].as_str().unwrap_or(""),
                            "issue": issue,
                            "suggested_patch": if d["suggested_patch"].is_object() { d["suggested_patch"].clone() } else { json!({}) }
                        })
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // Ground-truth probe defects (e.g. clipping) are always surfaced even if the model missed them.
    for fd in fallback_defects {
        if fd["category"] == "audio" && !defects.iter().any(|d| d["issue"] == fd["issue"]) {
            defects.push(fd);
        }
    }
    let frame_notes = parsed["frames"].as_array().cloned().unwrap_or_default();
    json!({
        "verdict": verdict,
        "score": score,
        "summary": parsed["summary"].as_str().unwrap_or("").chars().take(800).collect::<String>(),
        "scorecard": card,
        "defects": defects,
        "frame_notes": frame_notes
    })
}

/// Options for one VL Eyes inspection.
pub struct EyesOptions<'a> {
    /// Folder that keeps the inspected thumbnails (served to Clip Review).
    pub frames_dir: Option<PathBuf>,
    /// Output-timeline words (to find the caption-heavy frame).
    pub words: &'a [Word],
    pub ctx: &'a JobCtx,
}

/// Evaluate a rendered MP4 using Local VL/Omni Eyes + deterministic 0-VRAM Signal Probes.
pub async fn evaluate_video_with_eyes(video_path: &Path, probes: &Value, channel_rules: &str, channel_profile: Option<&Value>, custom_focus: &str, opts: EyesOptions<'_>) -> Value {
    let s = load_settings();
    let ep = vision_endpoint(channel_profile);
    let dur = probes["video"]["duration_sec"].as_f64().unwrap_or(10.0);
    let tmp = tempfile::tempdir().ok();
    let dir = match (&opts.frames_dir, &tmp) {
        (Some(d), _) => {
            let _ = std::fs::create_dir_all(d);
            d.clone()
        }
        (None, Some(t)) => t.path().to_path_buf(),
        (None, None) => std::env::temp_dir(),
    };

    opts.ctx.vl_step("frames", "VL Eyes: extracting hook / mid / caption / end keyframes...");
    let mut frames = Vec::new();
    for (label, t) in plan_inspection_times(dur, caption_heavy_time(opts.words)) {
        let p = dir.join(format!("{label}.jpg"));
        if extract_frame(video_path, t, &p).await {
            frames.push(InspectFrame { label, t, path: p });
        }
    }
    let sheet_path = dir.join("contact_sheet.jpg");
    let frame_paths: Vec<PathBuf> = frames.iter().map(|f| f.path.clone()).collect();
    let sheet = tokio::task::spawn_blocking(move || build_contact_sheet(&frame_paths, &sheet_path)).await.ok().flatten();

    let sys = "You are CutLoop's Multimodal Video Critic ('The Eyes'). You see labelled keyframes from a vertical 9:16 Short plus ground-truth FFmpeg probes. Judge the 0-3s hook, subject framing/crop, caption legibility & safe-zone placement, pacing, audio balance and visual quality. Return STRICT JSON: {\"verdict\":\"APPROVE\"|\"RE_EDIT\"|\"TRASH\",\"score\":0-100,\"summary\":\"...\",\"scorecard\":{\"hook\":0-10,\"framing\":0-10,\"captions\":0-10,\"pacing\":0-10,\"audio\":0-10,\"visual_quality\":0-10},\"frames\":[{\"label\":\"hook|mid|captions|end\",\"notes\":\"...\"}],\"defects\":[{\"category\":\"audio|pacing|visual|captions|hook|framing\",\"timestamp\":\"0:xx\",\"issue\":\"...\",\"suggested_patch\":{\"dotted.plan.key\":value}}]}";
    let text_block = format!(
        "CHANNEL RULES:\n{}\n\nGROUND-TRUTH PROBES:\n{}\n\nFOCUS: {}\n\nFRAMES (in order): {}",
        channel_rules.chars().take(2400).collect::<String>(),
        serde_json::to_string(probes).unwrap_or_default(),
        if custom_focus.is_empty() { "Full QA: 0-3s hook, framing, captions, pacing/dead air, audio loudness, sharpness." } else { custom_focus },
        if s.vision_contact_sheet && sheet.is_some() {
            "one 2x2 contact sheet — top-left HOOK @0.5s, top-right MID, bottom-left CAPTIONS, bottom-right END".to_string()
        } else {
            frames.iter().map(|f| format!("{} @{:.2}s", f.label.to_uppercase(), f.t)).collect::<Vec<_>>().join(", ")
        }
    );
    let mut content = vec![json!({"type": "text", "text": text_block})];
    let encode = |p: &Path| std::fs::read(p).ok().map(|b| format!("data:image/jpeg;base64,{}", STANDARD.encode(b)));
    if s.vision_contact_sheet {
        if let Some(url) = sheet.as_deref().and_then(encode) {
            content.push(json!({"type": "image_url", "image_url": {"url": url}}));
        }
    } else {
        for f in &frames {
            if let Some(url) = encode(&f.path) {
                content.push(json!({"type": "text", "text": format!("Frame {} @{:.2}s:", f.label.to_uppercase(), f.t)}));
                content.push(json!({"type": "image_url", "image_url": {"url": url}}));
            }
        }
    }
    let mut sent_audio = false;
    let mut agy_video_preview: Option<PathBuf> = None;
    if is_antigravity(&ep.name, &ep.base_url) && video_path.is_file() {
        // Antigravity (Gemini 4 Neon) natively watches + listens to MP4 videos via read_file!
        let size = std::fs::metadata(video_path).map(|m| m.len()).unwrap_or(0);
        let watch_target = if size > 18 * 1024 * 1024 {
            let preview = dir.join("agy_preview_540p.mp4");
            let ok = crate::util::tokio_cmd("ffmpeg")
                .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
                .arg(video_path)
                .args(["-vf", "scale=540:-2,fps=30", "-c:v", "libx264", "-preset", "veryfast", "-crf", "26", "-c:a", "aac", "-b:a", "128k"])
                .arg(&preview)
                .kill_on_drop(true)
                .output()
                .await
                .map(|o| o.status.success() && preview.is_file())
                .unwrap_or(false);
            if ok {
                agy_video_preview = Some(preview.clone());
                preview
            } else {
                video_path.to_path_buf()
            }
        } else {
            video_path.to_path_buf()
        };
        content.push(json!({"type": "video_path", "path": watch_target.to_string_lossy()}));
        sent_audio = true;
    } else if s.vision_send_audio
        && let Some(b64) = audio_excerpt_b64(video_path).await
    {
        content.push(json!({"type": "input_audio", "input_audio": {"data": b64, "format": "wav"}}));
        sent_audio = true;
    }
    let msgs = json!([{"role": "system", "content": sys}, {"role": "user", "content": content}]);

    opts.ctx.vl_step("model", &format!("VL Eyes: {} inspecting {} frame(s){}...", ep.model, frames.len(), if sent_audio { " + audio" } else { "" }));
    let frames_meta: Vec<Value> = frames
        .iter()
        .map(|f| json!({"label": f.label, "t": (f.t * 100.0).round() / 100.0, "file": f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()}))
        .collect();
    let mut report = match chat_json(msgs, &ep, 0.2, None).await {
        Ok((parsed, _)) => {
            let mut r = normalize_vl_report(&parsed, probes);
            r["engine"] = json!(format!("{}:{}", ep.name, ep.model));
            r
        }
        Err(err) => {
            let (card, defects, score) = deterministic_scorecard(probes);
            json!({
                "verdict": if score >= 80 && defects.is_empty() { "APPROVE" } else { "RE_EDIT" },
                "score": score,
                "summary": format!("Deterministic probe QA completed (VL endpoint offline: {}).", err.chars().take(160).collect::<String>()),
                "scorecard": card,
                "defects": defects,
                "frame_notes": [],
                "engine": "deterministic-probes-fallback"
            })
        }
    };
    report["frames"] = json!(frames_meta);
    report["frames_inspected"] = json!(frames.len());
    report["contact_sheet"] = json!(sheet.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()));
    report["audio_inspected"] = json!(sent_audio);
    if let Some(p) = agy_video_preview {
        let _ = std::fs::remove_file(p);
    }
    opts.ctx.vl_step("done", &format!("VL Eyes verdict: {} ({}/100)", report["verdict"].as_str().unwrap_or("?"), report["score"]));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_openai_messages_to_ollama_native() {
        let msgs = json!([
            {"role": "system", "content": "be strict"},
            {"role": "user", "content": [
                {"type": "text", "text": "Frame HOOK:"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,QUJD"}},
                {"type": "text", "text": "score it"},
                {"type": "input_audio", "input_audio": {"data": "xx", "format": "wav"}}
            ]}
        ]);
        let o = to_ollama_messages(&msgs);
        assert_eq!(o[0], json!({"role": "system", "content": "be strict"}));
        assert_eq!(o[1]["content"], "Frame HOOK:
score it");
        assert_eq!(o[1]["images"], json!(["QUJD"]));
        assert!(o[1].get("input_audio").is_none());
    }

    #[test]
    fn extracts_json_from_noisy_replies() {
        assert_eq!(extract_json_object("<think>hmm {no}</think>```json\n{\"a\":1}\n```").unwrap()["a"], 1);
        assert!(extract_json_object("no json here").is_err());
    }

    #[test]
    fn inspection_times_are_labelled_and_clamped() {
        let t = plan_inspection_times(20.0, Some(7.5));
        assert_eq!(t.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(), vec!["hook", "mid", "captions", "end"]);
        assert_eq!(t[0].1, 0.5);
        assert_eq!(t[1].1, 10.0);
        assert_eq!(t[2].1, 7.5);
        assert!((t[3].1 - 19.7).abs() < 1e-9);
        let short = plan_inspection_times(0.4, None);
        assert!(short.iter().all(|(_, s)| *s <= 0.45 && *s >= 0.0));
    }

    #[test]
    fn caption_heavy_picks_longest_chunk() {
        let w = |s: f64, e: f64, t: &str| Word { start: s, end: e, text: t.into() };
        let words = vec![w(0.0, 0.2, "hi."), w(2.0, 2.4, "extraordinarily"), w(2.4, 2.8, "complicated"), w(2.8, 3.0, "sentence")];
        assert_eq!(caption_heavy_time(&words), Some(2.5));
        assert_eq!(caption_heavy_time(&[]), None);
    }

    #[test]
    fn normalizes_partial_model_reply() {
        let probes = json!({"audio": {"true_peak_db": 0.0}, "video": {"sharpness_score": 70.0, "width": 1080, "height": 1920}, "pacing": {"silence_ratio": 0.05}});
        let r = normalize_vl_report(&json!({"verdict": "approve", "score": 9.1, "scorecard": {"hook": 9, "captions": 85}, "defects": ["crop cuts off face", {"issue": ""}]}), &probes);
        assert_eq!(r["verdict"], "APPROVE");
        assert_eq!(r["score"], 91);
        assert_eq!(r["scorecard"]["hook"], 9.0);
        assert_eq!(r["scorecard"]["captions"], 8.5, "0-100 scale auto-converted");
        assert!(r["scorecard"]["framing"].as_f64().is_some(), "missing categories filled from probes");
        let issues: Vec<&str> = r["defects"].as_array().unwrap().iter().map(|d| d["issue"].as_str().unwrap()).collect();
        assert!(issues.contains(&"crop cuts off face"));
        assert!(issues.contains(&"Audio peak clipping detected"), "probe clipping always surfaced");
        let bad = normalize_vl_report(&json!({"verdict": "maybe"}), &probes);
        assert!(["APPROVE", "RE_EDIT"].contains(&bad["verdict"].as_str().unwrap()));
    }

    #[test]
    fn deterministic_scorecard_flags_problems() {
        let (card, defects, score) = deterministic_scorecard(&json!({"audio": {"max_volume_db": 0.0, "integrated_lufs": -24.0}, "video": {"sharpness_score": 10.0, "width": 1920, "height": 1080}, "pacing": {"silence_ratio": 0.5}}));
        assert_eq!(defects.len(), 5);
        assert!(card["framing"].as_f64().unwrap() < 5.0);
        assert!(score < 60);
        let (_, clean, good) = deterministic_scorecard(&json!({"audio": {"true_peak_db": -1.5, "integrated_lufs": -14.0}, "video": {"sharpness_score": 80.0, "width": 1080, "height": 1920}, "pacing": {"silence_ratio": 0.02}}));
        assert!(clean.is_empty());
        assert!(good >= 70);
    }

    #[test]
    fn contact_sheet_from_generated_frames() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..3u8 {
            let p = dir.path().join(format!("f{i}.png"));
            image::RgbImage::from_pixel(90, 160, image::Rgb([i * 80, 10, 10])).save(&p).unwrap();
            paths.push(p);
        }
        let out = dir.path().join("sheet.png");
        assert!(build_contact_sheet(&paths, &out).is_some());
        let img = image::open(&out).unwrap();
        assert_eq!((img.width(), img.height()), (540, 960));
        assert!(build_contact_sheet(&[], &dir.path().join("none.png")).is_none());
    }

    #[test]
    fn anthropic_message_conversion_extracts_system_and_base64_images() {
        let msgs = json!([
            {"role": "system", "content": "You are a Shorts editor."},
            {"role": "user", "content": [
                {"type": "text", "text": "Inspect this frame"},
                {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}}
            ]},
            {"role": "user", "content": "Also check audio."}
        ]);
        let (sys, out) = to_anthropic_messages(&msgs);
        assert_eq!(sys, "You are a Shorts editor.");
        let arr = out.as_array().unwrap();
        // Consecutive user turns must be merged into one user turn for Anthropic /v1/messages.
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["role"], "user");
        assert_eq!(arr[0]["content"].as_array().unwrap().len(), 3);
        assert_eq!(arr[0]["content"][0]["type"], "text");
        assert_eq!(arr[0]["content"][1]["type"], "image");
        assert_eq!(arr[0]["content"][1]["source"]["media_type"], "image/jpeg");
        assert_eq!(arr[0]["content"][1]["source"]["data"], "AAAA");
        assert_eq!(arr[0]["content"][2]["text"], "Also check audio.");
    }

    #[test]
    fn antigravity_model_aliases_and_models_list_parser() {
        assert!(is_antigravity("antigravity", "antigravity://local"));
        assert!(is_antigravity("agy", ""));
        assert!(is_antigravity("", "antigravity://local"));
        assert!(!is_antigravity("ollama", "http://127.0.0.1:11434/v1"));

        assert_eq!(normalize_agy_model("opus-5.5"), "claude-opus-5-5-medium");
        assert_eq!(normalize_agy_model("opus-5.5-high"), "claude-opus-5-5-high");
        assert_eq!(normalize_agy_model("claude-opus-5-5-high"), "claude-opus-5-5-high");
        assert_eq!(normalize_agy_model("gemini-4-neon"), "gemini-4-neon-medium");
        assert_eq!(normalize_agy_model("gemini-4-neon-xhigh"), "gemini-4-neon-xhigh");

        let parsed = parse_agy_models_output(
            "Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\nclaude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n",
        );
        assert_eq!(parsed, vec!["gemini-4-neon-high", "claude-opus-5-5-medium"]);
    }
}
