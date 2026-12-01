use crate::config::load_settings;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use reqwest::Client;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

pub fn editor_endpoint(channel_profile: Option<&Value>) -> Endpoint {
    let s = load_settings();
    let custom_model = channel_profile
        .and_then(|p| p["models"]["editor_model"].as_str())
        .unwrap_or("")
        .trim();
    let custom_lora = channel_profile
        .and_then(|p| p["models"]["editor_lora"].as_str())
        .unwrap_or("")
        .trim();
    let model = if !custom_lora.is_empty() && s.editor_provider == "vllm" {
        custom_lora.to_string()
    } else if !custom_model.is_empty() {
        custom_model.to_string()
    } else {
        s.editor_model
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
    let custom = channel_profile
        .and_then(|p| p["models"]["vision_model"].as_str())
        .unwrap_or("")
        .trim();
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

pub async fn probe_endpoint(base_url: &str, api_key: &str) -> Value {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = Client::builder().timeout(Duration::from_secs(6)).build().unwrap();
    let mut req = client.get(&url);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if status >= 400 {
                let err = resp.text().await.unwrap_or_default();
                return json!({"ok": false, "status": status, "models": [], "error": err.chars().take(200).collect::<String>()});
            }
            let body: Value = resp.json().await.unwrap_or(json!({}));
            let models: Vec<String> = body["data"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["id"].as_str().map(String::from))
                        .take(50)
                        .collect()
                })
                .unwrap_or_default();
            json!({"ok": true, "status": status, "models": models})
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
    let client = Client::builder().timeout(Duration::from_secs(8)).build().unwrap();
    let payload = json!({
        "reqPayload": {"messages": messages, "model": s.editor_model},
        "respPayload": {"choices": [{"message": {"role": "assistant", "content": completion}}]},
        "statusCode": 200,
        "tags": tags
    });
    let _ = client.post(url).bearer_auth(&s.openpipe_api_key).json(&payload).send().await;
}

pub async fn chat_completion(
    messages: Value,
    ep: &Endpoint,
    temperature: f32,
    json_mode: bool,
    openpipe_tags: Option<Value>,
) -> Result<String, String> {
    let url = format!("{}/chat/completions", ep.base_url.trim_end_matches('/'));
    let client = Client::builder().timeout(Duration::from_secs(180)).build().map_err(|e| e.to_string())?;
    let mut body = json!({
        "model": ep.model,
        "messages": messages,
        "temperature": temperature,
        "max_tokens": 2048
    });
    if json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }

    let mut resp = client
        .post(&url)
        .bearer_auth(&ep.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if resp.status().as_u16() == 400 && json_mode {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("response_format");
        }
        resp = client
            .post(&url)
            .bearer_auth(&ep.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
    }

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("HTTP {code}: {}", txt.chars().take(240).collect::<String>()));
    }

    let data: Value = resp.json().await.map_err(|e| e.to_string())?;
    let content = data["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();

    if let Some(tags) = openpipe_tags {
        log_openpipe(&body["messages"], &content, tags).await;
    }
    Ok(content)
}

pub fn extract_json_object(raw: &str) -> Result<Value, String> {
    let think_re = Regex::new(r"(?is)<think>.*?</think>").unwrap();
    let cleaned = think_re.replace_all(raw, "").trim().to_string();
    let slice = if let (Some(s), Some(e)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if e > s { &cleaned[s..=e] } else { &cleaned }
    } else {
        &cleaned
    };
    serde_json::from_str::<Value>(slice).map_err(|e| format!("Invalid JSON from model: {e}"))
}

pub async fn chat_json(
    messages: Value,
    ep: &Endpoint,
    temperature: f32,
    openpipe_tags: Option<Value>,
) -> Result<(Value, String), String> {
    let raw = chat_completion(messages, ep, temperature, true, openpipe_tags).await?;
    let parsed = extract_json_object(&raw)?;
    Ok((parsed, raw))
}

/// Sample evenly spaced keyframes as base64 JPEGs for OpenAI-compatible VL/Omni Eyes.
fn sample_frames_b64(video_path: &Path, count: usize) -> Vec<String> {
    let mut frames = Vec::new();
    let Ok(tmp) = tempfile::tempdir() else {
        return frames;
    };
    let path_str = video_path.to_string_lossy().to_string();
    let dur: f64 = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1", &path_str])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok())
        .unwrap_or(10.0_f64)
        .max(1.0);
    let fps = (count as f64 / dur).max(0.05);
    let out_pat = tmp.path().join("f_%02d.jpg");
    let _ = Command::new("ffmpeg")
        .args([
            "-y", "-hide_banner", "-loglevel", "error",
            "-i", &path_str,
            "-vf", &format!("fps={fps:.4},scale=-2:512"),
            "-frames:v", &count.to_string(),
            "-q:v", "4",
            &out_pat.to_string_lossy(),
        ])
        .output();

    if let Ok(rd) = std::fs::read_dir(tmp.path()) {
        let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jpg")).collect();
        paths.sort();
        for p in paths {
            if let Ok(bytes) = std::fs::read(&p) {
                frames.push(STANDARD.encode(bytes));
            }
        }
    }
    frames
}

/// Evaluate a rendered MP4 using Local VL/Omni Eyes + deterministic 0-VRAM Signal Probes.
pub async fn evaluate_video_with_eyes(
    video_path: &Path,
    probes: &Value,
    channel_rules: &str,
    channel_profile: Option<&Value>,
    custom_focus: &str,
) -> Value {
    let ep = vision_endpoint(channel_profile);
    let frames = sample_frames_b64(video_path, 6);

    let sys = "You are CutLoop's Multimodal Video Critic ('The Eyes'). Inspect video frames alongside ground-truth FFmpeg/sharpness probes. Return STRICT JSON: {\"verdict\":\"APPROVE\"|\"RE_EDIT\"|\"TRASH\",\"score\":0-100,\"summary\":\"...\",\"defects\":[{\"category\":\"audio|pacing|visual|captions|hook\",\"timestamp\":\"0:xx\",\"issue\":\"...\",\"suggested_patch\":{}}]}";
    let text_block = format!(
        "CHANNEL RULES:\n{}\n\nGROUND-TRUTH PROBES:\n{}\n\nFOCUS: {}",
        channel_rules.chars().take(2400).collect::<String>(),
        serde_json::to_string_pretty(probes).unwrap_or_default(),
        if custom_focus.is_empty() { "Full QA: 0-3s hook, sharpness, pacing/dead air, audio loudness, captions." } else { custom_focus }
    );

    let mut content = vec![json!({"type": "text", "text": text_block})];
    for b64 in &frames {
        content.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}));
    }

    let msgs = json!([
        {"role": "system", "content": sys},
        {"role": "user", "content": content}
    ]);

    match chat_json(msgs, &ep, 0.2, None).await {
        Ok((mut parsed, _)) => {
            parsed["engine"] = json!(format!("{}:{}", ep.name, ep.model));
            parsed["frames_inspected"] = json!(frames.len());
            parsed
        }
        Err(err) => {
            // Deterministic probe fallback when local VL server isn't running
            let mut defects = Vec::new();
            let mut score = 86i64;
            if probes["audio"]["max_volume_db"].as_f64().unwrap_or(-2.0) > -0.4 {
                defects.push(json!({"category": "audio", "timestamp": "0:00", "issue": "Audio peak clipping detected", "suggested_patch": {"audio.target_lufs": -14.5}}));
                score -= 20;
            }
            if probes["video"]["sharpness_score"].as_f64().unwrap_or(100.0) < 35.0 {
                defects.push(json!({"category": "visual", "timestamp": "0:00", "issue": "Low sharpness / blurry footage", "suggested_patch": {"visual.min_height": 1080}}));
                score -= 25;
            }
            if probes["pacing"]["silence_ratio"].as_f64().unwrap_or(0.0) > 0.22 {
                defects.push(json!({"category": "pacing", "timestamp": "0:00", "issue": "Excessive dead air", "suggested_patch": {"silence_trim.min_silence_sec": 0.25}}));
                score -= 15;
            }
            let verdict = if score >= 80 && defects.is_empty() { "APPROVE" } else { "RE_EDIT" };
            json!({
                "verdict": verdict,
                "score": score.max(0),
                "summary": format!("Deterministic probe QA completed (VL endpoint offline: {err})."),
                "defects": defects,
                "engine": "deterministic-probes-fallback",
                "frames_inspected": frames.len()
            })
        }
    }
}
