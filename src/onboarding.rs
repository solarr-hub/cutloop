//! Guided First-Run Onboarding Wizard + Hardware-Aware Model Recommender + 30s Demo Mode.
//!
//! Covers every hardware tier from 16 GB CPU-only laptops, 64-128 GB RAM CPU servers,
//! budget high-VRAM GPUs (NVIDIA Tesla P40 24 GB / GTX 1080 / RTX 3060), mid-range GPUs
//! (RTX 4070 12 GB), high-end GPUs (RTX 3090/4090/5090), up to 500 GB VRAM vLLM clusters —
//! PLUS OpenRouter cloud fallback for users with no local GPU/RAM, and advanced `llama.cpp`
//! token/context tuning options!

use crate::config::{load_settings, save_env_updates, uploads_dir};
use crate::db::{self, ClipRecord};
use crate::renderer::{default_plan, encoder_name, render_plan};
use crate::telemetry;
use crate::vault::ensure_channel_vault;
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

fn cmd_exists(bin: &str) -> bool {
    let checker = if cfg!(windows) { "where" } else { "which" };
    crate::util::cmd(checker).arg(bin).output().map(|o| o.status.success()).unwrap_or(false)
}

async fn http_alive(url: &str) -> bool {
    Client::builder()
        .timeout(Duration::from_millis(900))
        .build()
        .ok()
        .map(|c| c.get(url))
        .is_some_and(|_| true)
        && Client::builder()
            .timeout(Duration::from_millis(900))
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .map(|r| r.status().as_u16() < 500)
            .unwrap_or(false)
}

async fn list_ollama_installed() -> Vec<String> {
    let Ok(c) = Client::builder().timeout(Duration::from_secs(2)).build() else {
        return Vec::new();
    };
    let Ok(r) = c.get("http://127.0.0.1:11434/api/tags").send().await else {
        return Vec::new();
    };
    let Ok(v) = r.json::<Value>().await else {
        return Vec::new();
    };
    v["models"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect())
        .unwrap_or_default()
}

pub fn model_tiers() -> Vec<Value> {
    vec![
        json!({
            "id": "antigravity_native",
            "name": "Antigravity Native · Opus 5.5 + Gemini 4 Neon (Main · Zero API Key)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "antigravity",
            "base_url": "antigravity://local",
            "editor_model": "claude-opus-5-5-medium",
            "vision_provider": "antigravity",
            "vision_base_url": "antigravity://local",
            "vision_model": "gemini-4-neon-medium",
            "packaging_model": "claude-opus-5-5-medium",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 5,
            "notes": "Runs natively through your signed-in Antigravity CLI (agy): Claude Opus 5.5 edits/scripts/titles + Gemini 4 Neon natively watches & listens to rendered MP4 Shorts. Zero API keys or GPU VRAM required!"
        }),
        json!({
            "id": "antigravity_max",
            "name": "Antigravity Native Max · Opus 5.5 High + Gemini 4 Neon High",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "antigravity",
            "base_url": "antigravity://local",
            "editor_model": "claude-opus-5-5-high",
            "vision_provider": "antigravity",
            "vision_base_url": "antigravity://local",
            "vision_model": "gemini-4-neon-high",
            "packaging_model": "claude-opus-5-5-high",
            "recommended_preset": "growth_squad",
            "recommended_agents": 6,
            "recommended_channels": 5,
            "notes": "Maximum-reasoning Antigravity CLI mode: Claude Opus 5.5 (High) + Gemini 4 Neon (High) full video+audio QA."
        }),
        json!({
            "id": "claude_gemini_direct",
            "name": "Claude + Gemini Direct API (API Keys)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "anthropic",
            "base_url": "https://api.anthropic.com/v1",
            "editor_model": "claude-sonnet-4-5",
            "vision_provider": "gemini",
            "vision_base_url": "https://generativelanguage.googleapis.com/v1beta/openai",
            "vision_model": "gemini-2.5-flash",
            "packaging_model": "claude-sonnet-4-5",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 5,
            "notes": "Main dual-brain flagship: Claude Sonnet 4.5 edits/scripts/titles + Gemini 2.5 Flash inspects video frames & audio at near-instant speed. Zero GPU VRAM required!"
        }),
        json!({
            "id": "claude_gemini_openrouter",
            "name": "Claude + Gemini via OpenRouter (1 API Key)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "editor_model": "anthropic/claude-sonnet-4",
            "vision_provider": "openrouter",
            "vision_base_url": "https://openrouter.ai/api/v1",
            "vision_model": "google/gemini-2.5-flash",
            "packaging_model": "google/gemini-2.5-flash",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 5,
            "notes": "Run both Claude Sonnet 4 (Editor) + Gemini 2.5 Flash (VL Eyes) using a single OpenRouter API key — zero GPU needed."
        }),
        json!({
            "id": "gemini_direct",
            "name": "Google Gemini Direct (1 API Key — Editor + Vision)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "gemini",
            "base_url": "https://generativelanguage.googleapis.com/v1beta/openai",
            "editor_model": "gemini-2.5-pro",
            "vision_provider": "gemini",
            "vision_base_url": "https://generativelanguage.googleapis.com/v1beta/openai",
            "vision_model": "gemini-2.5-flash",
            "packaging_model": "gemini-2.5-flash",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 5,
            "notes": "Google AI Studio direct OpenAI-compatible API: Gemini 2.5 Pro editing + Gemini 2.5 Flash multimodal vision with huge context window."
        }),
        json!({
            "id": "openrouter_cloud",
            "name": "Free Cloud Tier (OpenRouter Free Models · $0)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "editor_model": "qwen/qwen3-30b-a3b:free",
            "vision_provider": "openrouter",
            "vision_base_url": "https://openrouter.ai/api/v1",
            "vision_model": "qwen/qwen2.5-vl-72b-instruct:free",
            "packaging_model": "google/gemini-2.0-flash-exp:free",
            "recommended_preset": "solo_creator",
            "recommended_agents": 3,
            "recommended_channels": 3,
            "notes": "Runs on ANY laptop or weak PC using $0 free-tier OpenRouter models with zero GPU required."
        }),
        json!({
            "id": "cpu_16gb",
            "name": "CPU + 16 GB RAM (No GPU)",
            "min_ram_gb": 12,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3:8b",
            "alt_editor_models": ["qwen3:4b", "gemma3:4b", "phi4-mini", "llama3.2:3b"],
            "vision_model": "qwen2.5vl:3b",
            "alt_vision_models": ["gemma3:4b"],
            "packaging_model": "qwen3:4b",
            "recommended_preset": "solo_creator",
            "recommended_agents": 2,
            "recommended_channels": 2,
            "notes": "100% free local CPU+RAM mode using Q4_K_M GGUF + CPU libx264 rendering."
        }),
        json!({
            "id": "cpu_32_64gb",
            "name": "CPU + 32-64 GB RAM (No GPU)",
            "min_ram_gb": 28,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3:30b-a3b",
            "alt_editor_models": ["qwen3:14b", "gemma3:27b", "deepseek-r1:14b"],
            "vision_model": "qwen2.5vl:7b",
            "alt_vision_models": ["minicpm-v"],
            "packaging_model": "qwen3:8b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 4,
            "recommended_channels": 5,
            "notes": "Qwen3-30B-A3B MoE only activates 3B params per token — super fast even on pure CPU!"
        }),
        json!({
            "id": "cpu_128gb_server",
            "name": "CPU + 128 GB+ RAM Headless Server (No GPU)",
            "min_ram_gb": 96,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3:30b-a3b",
            "alt_editor_models": ["qwen3:32b", "llama3.3:70b", "qwen2.5:72b", "deepseek-r1:70b"],
            "vision_model": "qwen2.5vl:7b",
            "alt_vision_models": ["qwen2.5vl:32b"],
            "packaging_model": "qwen3:14b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 8,
            "recommended_channels": 12,
            "notes": "Keeps Editor + VL Eyes loaded simultaneously in RAM with zero model swapping. Pair with AUTO_UPDATE=true!"
        }),
        json!({
            "id": "gpu_budget_p40",
            "name": "Budget / Legacy High-VRAM GPU (Tesla P40 24GB / P100 / GTX 1080 / RTX 3060 12GB)",
            "min_ram_gb": 16,
            "min_vram_gb": 8,
            "provider": "llamacpp",
            "base_url": "http://127.0.0.1:8081/v1",
            "editor_model": "qwen3-30b-a3b-q4_k_m.gguf",
            "alt_editor_models": ["qwen3:14b", "gemma3:12b", "qwen2.5-coder:14b", "mistral-nemo:12b"],
            "vision_model": "qwen2.5vl:7b",
            "alt_vision_models": ["minicpm-v"],
            "packaging_model": "qwen3:8b",
            "llamacpp_flags": "--ngl 99 --ctx-size 32768 --flash-attn --cache-type-k q8_0 --max-tokens 4096",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 8,
            "notes": "Tesla P40 (24GB Pascal) shines with llama.cpp GGUF Q4_K_M (--ngl 99) & supports NVENC H.264! Use llama.cpp/Ollama instead of FP16 vLLM."
        }),
        json!({
            "id": "gpu_8_12gb",
            "name": "8-12 GB VRAM Consumer GPU (e.g. RTX 4070 / 3060 12GB)",
            "min_ram_gb": 16,
            "min_vram_gb": 8,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3:14b",
            "alt_editor_models": ["qwen3:8b", "gemma3:12b", "deepseek-r1:8b"],
            "vision_model": "qwen2.5vl:7b",
            "alt_vision_models": ["qwen3-vl:8b"],
            "packaging_model": "qwen3:8b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 6,
            "notes": "Fast NVENC 60fps rendering + crisp 14B Q4 editing + 7B VL Eyes locally at $0 API cost."
        }),
        json!({
            "id": "gpu_16_24gb",
            "name": "16-24 GB VRAM GPU (RTX 3090 / 4090 / 5090)",
            "min_ram_gb": 32,
            "min_vram_gb": 16,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3-coder:30b-a3b",
            "alt_editor_models": ["qwen3:32b", "gemma3:27b", "mistral-small-3.1"],
            "vision_model": "qwen2.5-omni:7b",
            "alt_vision_models": ["qwen3-vl:8b", "minicpm-o-2.6"],
            "packaging_model": "qwen3:14b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 8,
            "recommended_channels": 12,
            "notes": "Runs 30B MoE / 32B dense + Omni audio-video eyes + fast Unsloth LoRA fine-tuning."
        }),
        json!({
            "id": "cluster_48_500gb",
            "name": "48-500 GB+ VRAM Multi-GPU / Mac Studio Cluster (vLLM Multi-LoRA)",
            "min_ram_gb": 64,
            "min_vram_gb": 48,
            "provider": "vllm",
            "base_url": "http://127.0.0.1:8000/v1",
            "editor_model": "glm-5.2",
            "alt_editor_models": ["glm-5.3", "Qwen/Qwen3-235B-A22B", "Qwen/Qwen3-Coder-30B-A3B", "deepseek-ai/DeepSeek-V3", "meta-llama/Llama-4-Maverick"],
            "vision_model": "Qwen/Qwen3-VL-32B-Instruct",
            "alt_vision_models": ["Qwen/Qwen3-VL-72B-Instruct", "Qwen/Qwen2.5-Omni-7B"],
            "packaging_model": "Qwen/Qwen3-30B-A3B",
            "recommended_preset": "media_factory",
            "recommended_agents": 32,
            "recommended_channels": 40,
            "notes": "Hot-swapped per-channel LoRA adapters across 20-40+ channels with Redis distributed workers."
        }),
    ]
}

pub fn recommend_tier_id(total_ram_gb: f64, total_vram_gb: f64, gpu_names: &[String]) -> &'static str {
    let has_legacy_p40 = gpu_names.iter().any(|g| {
        let l = g.to_lowercase();
        l.contains("p40") || l.contains("p100") || l.contains("m40") || l.contains("1080") || l.contains("1070") || l.contains("1060")
    });
    if total_vram_gb >= 44.0 {
        "cluster_48_500gb"
    } else if has_legacy_p40 && total_vram_gb >= 7.0 {
        "gpu_budget_p40"
    } else if total_vram_gb >= 15.0 {
        "gpu_16_24gb"
    } else if total_vram_gb >= 7.5 {
        "gpu_8_12gb"
    } else if total_ram_gb >= 96.0 {
        "cpu_128gb_server"
    } else if total_ram_gb >= 28.0 {
        "cpu_32_64gb"
    } else if total_ram_gb >= 12.0 {
        "cpu_16gb"
    } else {
        "openrouter_cloud"
    }
}

pub async fn scan_hardware_and_deps() -> Value {
    let snap = tokio::task::spawn_blocking(telemetry::snapshot).await.unwrap_or_else(|_| json!({}));
    let total_ram_gb = snap["memory"]["total_gb"].as_f64().unwrap_or(0.0);
    let gpus = snap["gpus"].as_array().cloned().unwrap_or_default();
    let total_vram_gb: f64 = gpus.iter().map(|g| g["mem_total_mb"].as_f64().unwrap_or(0.0) / 1024.0).sum();
    let gpu_names: Vec<String> = gpus.iter().filter_map(|g| g["name"].as_str().map(String::from)).collect();
    let recommended_id = recommend_tier_id(total_ram_gb, total_vram_gb, &gpu_names);
    let legacy_pascal_gpu = gpu_names.iter().any(|g| {
        let l = g.to_lowercase();
        l.contains("p40") || l.contains("p100") || l.contains("m40") || l.contains("1080") || l.contains("1070") || l.contains("1060")
    });
    let cuda_arch_hint = if legacy_pascal_gpu {
        "Pascal/Legacy GPU (sm_61, no FP16 Tensor Cores) — routed to llama.cpp/Ollama GGUF Q4_K_M/Q8_0; vLLM FP16 & Unsloth FP16 disabled."
    } else if total_vram_gb >= 8.0 {
        "Modern NVIDIA RTX / Tensor Core GPU — supports NVENC, Ollama/llama.cpp, vLLM & Unsloth LoRA."
    } else {
        "No discrete NVIDIA GPU — CPU+RAM GGUF + libx264 (or OpenRouter Cloud) ready."
    };

    let (ollama_up, lmstudio_up, vllm_up, llamacpp_up, ollama_models) = tokio::join!(
        http_alive("http://127.0.0.1:11434/api/tags"),
        http_alive("http://127.0.0.1:1234/v1/models"),
        http_alive("http://127.0.0.1:8000/v1/models"),
        http_alive("http://127.0.0.1:8081/health"),
        list_ollama_installed()
    );
    let s = load_settings();
    let primary_gpu = gpu_names.first().map(|s| s.as_str()).unwrap_or("");
    let kv_slots = crate::providers::calculate_safe_kv_slots(total_vram_gb, total_ram_gb, primary_gpu);
    json!({
        "onboarding_completed": s.onboarding_completed,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "encoder": encoder_name(),
        "cpu": snap["cpu"],
        "memory": snap["memory"],
        "gpus": gpus,
        "total_vram_gb": (total_vram_gb * 10.0).round() / 10.0,
        "legacy_pascal_gpu": legacy_pascal_gpu,
        "cuda_arch_hint": cuda_arch_hint,
        "recommended_tier": recommended_id,
        "kv_slots": kv_slots,
        "tiers": model_tiers(),
        "dependencies": {
            "agy_installed": crate::router::resolve_agy_binary("antigravity://local").is_some(),
            "ffmpeg": cmd_exists("ffmpeg"),
            "ffprobe": cmd_exists("ffprobe"),
            "yt_dlp": cmd_exists("yt-dlp"),
            "whisper_cli": cmd_exists(&s.whisper_cpp_bin),
            "cloudflared": cmd_exists("cloudflared"),
            "tailscale": cmd_exists("tailscale"),
            "rclone": cmd_exists("rclone"),
            "ollama_running": ollama_up,
            "lmstudio_running": lmstudio_up,
            "vllm_running": vllm_up,
            "llamacpp_running": llamacpp_up
        },
        "ollama_installed_models": ollama_models
    })
}

/// Trigger a 1-click Ollama model pull (`POST http://127.0.0.1:11434/api/pull`) and stream progress via SSE.
pub async fn pull_ollama_model(model: &str) -> Result<Value, String> {
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err("Model name cannot be empty".into());
    }
    let client = Client::builder().timeout(Duration::from_secs(600)).build().map_err(|e| e.to_string())?;
    let resp = client
        .post("http://127.0.0.1:11434/api/pull")
        .json(&json!({"name": model, "stream": false}))
        .send()
        .await
        .map_err(|e| format!("Ollama not reachable at 127.0.0.1:11434: {e}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        return Err(format!("Ollama pull failed ({status}): {}", body["error"].as_str().unwrap_or("")));
    }
    crate::events::publish("onboarding", json!({"kind": "ollama_pull", "model": model, "status": "done"}));
    Ok(json!({"ok": true, "model": model, "response": body}))
}

pub fn complete_onboarding(updates: &HashMap<String, String>) -> Result<(), String> {
    let mut all = updates.clone();
    all.insert("ONBOARDING_COMPLETED".into(), "true".into());
    save_env_updates(&all)
}

/// 30-Second Interactive Demo / Sandbox Mode: synthesizes a crisp 6-second test clip with FFmpeg,
/// creates a `demo-studio` channel, renders it, runs Probes + 6D AI Rating, and drops it in Clip Review!
pub async fn run_interactive_demo() -> Result<Value, String> {
    let plats = vec!["youtube_shorts".into(), "tiktok".into(), "instagram_reels".into()];
    let _ = ensure_channel_vault("demo-studio", "Demo Studio (Sandbox)", "Car Engineering / Demo", "vod_clip", &plats, "full_action");
    let prof = crate::vault::load_channel_profile("demo-studio");

    let demo_src = uploads_dir().join("demo_sample_source.mp4");
    if !demo_src.is_file() {
        let out = crate::util::cmd("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=6",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
                &demo_src.to_string_lossy(),
            ])
            .output()
            .map_err(|e| format!("FFmpeg needed for demo clip: {e}"))?;
        if !out.status.success() {
            return Err("Failed generating synthetic demo clip via FFmpeg".into());
        }
    }

    let clip_id = format!("DEMO-{}", uuid::Uuid::new_v4().simple().to_string()[..6].to_uppercase());
    let title = "Why 1000HP Turbos Scream at Launch";
    let plan = default_plan("vod_clip", &prof, &demo_src.to_string_lossy(), title, "full_action");
    let out_dir = crate::config::exports_dir().join("demo-studio");
    let _ = std::fs::create_dir_all(&out_dir);
    let out_mp4 = out_dir.join(format!("{clip_id}_v1.mp4"));
    let _report = render_plan(&plan, &out_mp4, &crate::jobs::JobCtx::detached()).await?;
    let probes = crate::probes::run_signal_probes(&out_mp4);
    let rec = ClipRecord {
        id: clip_id.clone(),
        channel_slug: "demo-studio".into(),
        pipeline: "vod_clip".into(),
        title: title.into(),
        status: "pending".into(),
        version: 1,
        source_path: demo_src.to_string_lossy().to_string(),
        export_path: out_mp4.to_string_lossy().to_string(),
        plan,
        probes,
        ..Default::default()
    };
    let saved = db::upsert_clip(&rec)?;
    let _ = db::record_version(&saved, "30-second interactive demo render", "demo");
    let rating = crate::production::rate_full_clip(&saved, None).await;
    Ok(json!({"ok": true, "clip": saved, "rating": rating}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_recommender_handles_p40_128gb_and_potato() {
        assert_eq!(recommend_tier_id(64.0, 24.0, &["Tesla P40".into()]), "gpu_budget_p40");
        assert_eq!(recommend_tier_id(128.0, 0.0, &[]), "cpu_128gb_server");
        assert_eq!(recommend_tier_id(64.0, 12.0, &["NVIDIA GeForce RTX 4070".into()]), "gpu_8_12gb");
        assert_eq!(recommend_tier_id(256.0, 500.0, &["H200".into()]), "cluster_48_500gb");
        assert_eq!(recommend_tier_id(8.0, 0.0, &[]), "openrouter_cloud");
    }
}
