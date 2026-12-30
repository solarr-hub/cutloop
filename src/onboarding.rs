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
            "name": "Claude + Gemini Direct API (2 API Keys)",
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
            "notes": "Main dual-brain flagship: Claude Sonnet 4.5 edits/scripts/titles + Gemini 2.5 Flash inspects video frames & audio at near-instant speed. Zero GPU VRAM required! Needs a key from each company."
        }),
        json!({
            "id": "claude_direct",
            "name": "Claude Direct (1 API Key — Editor + Vision)",
            "min_ram_gb": 4,
            "min_vram_gb": 0,
            "provider": "anthropic",
            "base_url": "https://api.anthropic.com/v1",
            "editor_model": "claude-sonnet-4-5",
            "vision_provider": "anthropic",
            "vision_base_url": "https://api.anthropic.com/v1",
            "vision_model": "claude-sonnet-4-5",
            "packaging_model": "claude-sonnet-4-5",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 5,
            "notes": "One Claude key does both jobs: it writes, and it looks at pictures from your clips. Each use costs money on that key."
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
            "notes": "Run both Claude Sonnet 4 (Editor) + Gemini 2.5 Flash (VL Eyes) using a single OpenRouter API key — zero GPU needed. These models spend your OpenRouter credit."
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
        // One model does both jobs, writing and looking, so there is one download and nothing to swap.
        // Each pick leaves about 2 GB of the card free for the desktop, the pictures and the conversation.
        // Sizes come from Ollama's own registry (checked December 2026).
        json!({
            "id": "small_8gb",
            "name": "Small computer, 8 GB of memory",
            "min_ram_gb": 6,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3-vl:2b-instruct",
            "alt_editor_models": ["qwen3.5:2b"],
            "vision_model": "qwen3-vl:2b-instruct",
            "alt_vision_models": ["qwen3.5:2b"],
            "packaging_model": "qwen3-vl:2b-instruct",
            "recommended_preset": "solo_creator",
            "recommended_agents": 2,
            "recommended_channels": 2,
            "notes": "1.9 GB. Slow but it works, and nothing leaves your computer."
        }),
        json!({
            "id": "cpu_16gb",
            "name": "No NVIDIA card, 16 GB of memory",
            "min_ram_gb": 12,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.5:4b",
            "alt_editor_models": ["qwen3-vl:4b-instruct", "ministral-3:3b"],
            "vision_model": "qwen3.5:4b",
            "alt_vision_models": ["qwen3-vl:4b-instruct", "ministral-3:3b"],
            "packaging_model": "qwen3.5:4b",
            "recommended_preset": "solo_creator",
            "recommended_agents": 2,
            "recommended_channels": 2,
            "notes": "3.3 GB. Runs on the processor."
        }),
        json!({
            "id": "cpu_32_64gb",
            "name": "No NVIDIA card, 32 GB of memory or more",
            "min_ram_gb": 28,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.5:4b",
            "alt_editor_models": ["qwen3.5:9b", "gemma4:26b-a4b-it-qat"],
            "vision_model": "qwen3.5:4b",
            "alt_vision_models": ["qwen3.5:9b", "gemma4:26b-a4b-it-qat"],
            "packaging_model": "qwen3.5:4b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 4,
            "recommended_channels": 5,
            "notes": "3.3 GB. Runs on the processor and leaves the computer room to breathe. The bigger ones write better and take longer."
        }),
        json!({
            "id": "mac_32gb",
            "name": "Apple Mac, 32 GB of memory or more",
            "min_ram_gb": 28,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "gemma4:26b-a4b-it-qat",
            "alt_editor_models": ["qwen3.5:9b", "qwen3.5:4b"],
            "vision_model": "gemma4:26b-a4b-it-qat",
            "alt_vision_models": ["qwen3.5:9b", "qwen3.5:4b"],
            "packaging_model": "gemma4:26b-a4b-it-qat",
            "recommended_preset": "growth_squad",
            "recommended_agents": 4,
            "recommended_channels": 5,
            "notes": "15.6 GB. A big model that only uses a small part of itself for each word, so a Mac can keep up."
        }),
        json!({
            "id": "cpu_128gb_server",
            "name": "Big server, 128 GB of memory, no NVIDIA card",
            "min_ram_gb": 96,
            "min_vram_gb": 0,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.6:35b-a3b",
            "alt_editor_models": ["gemma4:26b-a4b-it-qat", "qwen3.5:122b"],
            "vision_model": "qwen3.6:35b-a3b",
            "alt_vision_models": ["gemma4:26b-a4b-it-qat", "qwen3.5:122b"],
            "packaging_model": "qwen3.6:35b-a3b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 8,
            "recommended_channels": 12,
            "notes": "22.6 GB. Same trick, larger model."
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
            "id": "gpu_4gb",
            "name": "Graphics card with 4 GB",
            "min_ram_gb": 8,
            "min_vram_gb": 3.5,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3-vl:2b-instruct",
            "alt_editor_models": ["qwen3.5:2b"],
            "vision_model": "qwen3-vl:2b-instruct",
            "alt_vision_models": ["qwen3.5:2b"],
            "packaging_model": "qwen3-vl:2b-instruct",
            "recommended_preset": "solo_creator",
            "recommended_agents": 3,
            "recommended_channels": 3,
            "notes": "1.9 GB. Fits next to everything else on a small card."
        }),
        json!({
            "id": "gpu_8gb",
            "name": "Graphics card with 6 to 8 GB",
            "min_ram_gb": 8,
            "min_vram_gb": 5.5,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.5:4b",
            "alt_editor_models": ["qwen3-vl:4b-instruct", "qwen3.5:9b"],
            "vision_model": "qwen3.5:4b",
            "alt_vision_models": ["qwen3-vl:4b-instruct", "qwen3.5:9b"],
            "packaging_model": "qwen3.5:4b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 6,
            "notes": "3.3 GB. A 9B model does not quite fit an 8 GB card once Windows has taken its share, and half on the card is much slower."
        }),
        json!({
            "id": "gpu_12_16gb",
            "name": "Graphics card with 10 to 16 GB",
            "min_ram_gb": 16,
            "min_vram_gb": 9.5,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.5:9b",
            "alt_editor_models": ["qwen3-vl:8b-instruct", "gemma4:12b-it-qat"],
            "vision_model": "qwen3.5:9b",
            "alt_vision_models": ["qwen3-vl:8b-instruct", "gemma4:12b-it-qat"],
            "packaging_model": "qwen3.5:9b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 5,
            "recommended_channels": 6,
            "notes": "6.6 GB. Fits whole, with room for the listener."
        }),
        json!({
            "id": "gpu_24gb",
            "name": "Graphics card with 20 GB or more",
            "min_ram_gb": 16,
            "min_vram_gb": 19,
            "provider": "ollama",
            "base_url": "http://127.0.0.1:11434/v1",
            "editor_model": "qwen3.6:27b",
            "alt_editor_models": ["gemma4:26b-a4b-it-qat", "qwen3.5:9b"],
            "vision_model": "qwen3.6:27b",
            "alt_vision_models": ["gemma4:26b-a4b-it-qat", "qwen3.5:9b"],
            "packaging_model": "qwen3.6:27b",
            "recommended_preset": "growth_squad",
            "recommended_agents": 8,
            "recommended_channels": 12,
            "notes": "17.8 GB. The strongest pick that fits one card."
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

/// Apple's own chips lend the graphics side all of the memory, so big models run well on them even
/// though no card is found.
pub fn shares_memory() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// What fits this computer. Anything local comes first: CutLoop is free and runs at home.
pub fn recommend_tier_id(total_ram_gb: f64, total_vram_gb: f64) -> &'static str {
    tier_for(total_ram_gb, total_vram_gb, shares_memory())
}

fn tier_for(total_ram_gb: f64, total_vram_gb: f64, shares_memory: bool) -> &'static str {
    match (total_vram_gb, total_ram_gb) {
        (v, _) if v >= 44.0 => "cluster_48_500gb",
        (v, _) if v >= 19.0 => "gpu_24gb",
        (v, _) if v >= 9.5 => "gpu_12_16gb",
        (_, r) if r >= 96.0 => "cpu_128gb_server",
        (v, _) if v >= 5.5 => "gpu_8gb",
        (v, _) if v >= 3.5 => "gpu_4gb",
        (_, r) if r >= 28.0 && shares_memory => "mac_32gb",
        (_, r) if r >= 28.0 => "cpu_32_64gb",
        (_, r) if r >= 12.0 => "cpu_16gb",
        (_, r) if r >= 6.0 => "small_8gb",
        // Under 6 GB nothing local is any good.
        _ => "openrouter_cloud",
    }
}

/// What's read off the computer, its memory, and the memory of its cards.
async fn machine() -> (Value, f64, f64) {
    let snap = tokio::task::spawn_blocking(telemetry::snapshot).await.unwrap_or_else(|_| json!({}));
    let ram = snap["memory"]["total_gb"].as_f64().unwrap_or(0.0);
    let vram = snap["gpus"].as_array().into_iter().flatten().map(|g| g["mem_total_mb"].as_f64().unwrap_or(0.0) / 1024.0).sum();
    (snap, ram, vram)
}

/// Only the computer itself. Looking for AI servers too takes seconds on Windows when there are none,
/// and the start page shouldn't wait for that.
pub async fn scan_hardware() -> Value {
    let (snap, ram, vram) = machine().await;
    json!({"os": std::env::consts::OS, "cpu": snap["cpu"], "memory": snap["memory"], "gpus": snap["gpus"], "total_vram_gb": (vram * 10.0).round() / 10.0, "recommended_tier": recommend_tier_id(ram, vram)})
}

pub async fn scan_hardware_and_deps() -> Value {
    let (snap, total_ram_gb, total_vram_gb) = machine().await;
    let gpus = snap["gpus"].as_array().cloned().unwrap_or_default();
    let gpu_names: Vec<String> = gpus.iter().filter_map(|g| g["name"].as_str().map(String::from)).collect();
    let recommended_id = recommend_tier_id(total_ram_gb, total_vram_gb);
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
            "ffmpeg": crate::installer::ffmpeg_ready(),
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

/// Get one Ollama model by name. It answers when the model is here, however long that takes.
pub async fn pull_ollama_model(model: &str) -> Result<Value, String> {
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err("Model name cannot be empty".into());
    }
    crate::installer::pull_named(&model).await?;
    crate::events::publish("onboarding", json!({"kind": "ollama_pull", "model": model, "status": "done"}));
    Ok(json!({"ok": true, "model": model, "response": {"status": "success"}}))
}

/// These name a program to run or where updates come from. The wizard never sends them.
const NOT_FROM_SETUP: &[&str] = &["WHISPER_CPP_BIN", "CHROME_BINARY_PATH", "UPDATE_REPO"];

/// Save what the wizard sent. Only names the settings page may write count, so this can't blank the
/// password or point CutLoop at another program.
pub fn complete_onboarding(updates: &HashMap<String, String>) -> Result<(), String> {
    let mut all: HashMap<String, String> = updates
        .iter()
        .filter(|(k, _)| crate::server::PROVIDER_KEYS.contains(&k.as_str()) && !NOT_FROM_SETUP.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    crate::server::settle_ai_choice(&load_settings(), &mut all);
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

    /// Setup asks for one key, so one key has to be enough.
    #[test]
    fn one_key_does_both_jobs() {
        let tiers = model_tiers();
        for (provider, id) in [("anthropic", "claude_direct"), ("gemini", "gemini_direct"), ("openrouter", "openrouter_cloud")] {
            let t = tiers.iter().find(|t| t["id"] == id).unwrap();
            assert_eq!((&t["provider"], &t["vision_provider"]), (&json!(provider), &json!(provider)), "{id}");
            assert_eq!(t["base_url"], t["vision_base_url"], "{id}");
        }
        for t in tiers.iter().filter(|t| t["name"].as_str().unwrap().contains("1 API Key")) {
            assert_eq!(t["provider"], t["vision_provider"], "{}", t["name"]);
        }
    }

    #[test]
    fn every_computer_gets_a_model_that_fits_it() {
        for (ram, vram, want) in [
            // No card CutLoop knows how to use, which can also be a big one from AMD.
            (4.0, 0.0, "openrouter_cloud"),
            (7.8, 0.0, "small_8gb"),
            (15.8, 0.0, "cpu_16gb"),
            (31.7, 0.0, "cpu_32_64gb"),
            (128.0, 0.0, "cpu_128gb_server"),
            (15.8, 4.0, "gpu_4gb"),
            (31.7, 4.0, "gpu_4gb"),
            (15.3, 7.96, "gpu_8gb"),
            (64.0, 8.0, "gpu_8gb"),
            (32.0, 12.0, "gpu_12_16gb"),
            (32.0, 15.99, "gpu_12_16gb"),
            (64.0, 24.0, "gpu_24gb"),
            (256.0, 500.0, "cluster_48_500gb"),
        ] {
            assert_eq!(tier_for(ram, vram, false), want, "{ram} GB, {vram} GB card");
            let tier = model_tiers().into_iter().find(|t| t["id"] == want).unwrap();
            if tier["provider"] != "ollama" {
                continue;
            }
            // One model for both jobs, of a known size, that leaves room to breathe.
            let (write, look) = crate::installer::recommended_models(want);
            assert_eq!(write, look);
            let gb = crate::installer::approx_model_gb(&write);
            assert_ne!(gb, crate::installer::approx_model_gb("never heard of it"), "{write} has no size");
            let room = if want.starts_with("gpu") { vram - 1.9 } else { ram * 0.55 };
            assert!(gb <= room, "{write} ({gb} GB) on {ram} GB, {vram} GB card");
            // An ordinary PC isn't asked to run a huge model on its processor.
            assert!(want.starts_with("gpu") || ram >= 96.0 || gb < 7.0, "{write} ({gb} GB) with no card");
        }
        // A Mac has no card either, but runs the big one well.
        for (ram, want) in [(7.8, "small_8gb"), (16.0, "cpu_16gb"), (32.0, "mac_32gb"), (64.0, "mac_32gb")] {
            assert_eq!(tier_for(ram, 0.0, true), want, "Mac with {ram} GB");
        }
        assert_eq!(crate::installer::recommended_models("mac_32gb").0, "gemma4:26b-a4b-it-qat");
    }
}
