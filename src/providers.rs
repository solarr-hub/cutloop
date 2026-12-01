//! Shared-Weights Multi-Slot KV Concurrency Manager (`llama.cpp` server, `vLLM`, `Ollama`).
//!
//! Ensures up to 10 concurrent swarm agents share **one single loaded model** (e.g. Qwen3-30B-A3B
//! Q4_K_M) through parallel KV-cache slots (`--parallel`, continuous batching, `OLLAMA_NUM_PARALLEL`,
//! plus optional per-channel LoRA adapter routing on `vLLM`) instead of loading 10 duplicate copies
//! of model weights into VRAM/RAM.

use crate::config::{load_settings, save_env_updates};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvSlotRecommendation {
    pub safe_parallel_slots: usize,
    pub max_recommended_agents_per_clip: usize,
    pub recommended_backend: String,
    pub shared_model: String,
    pub total_ctx_tokens: u32,
    pub per_slot_ctx_tokens: u32,
    pub estimated_vram_per_slot_gb: f64,
    pub supports_vllm_channel_lora: bool,
    pub launch_command: String,
    pub reason: String,
}

/// Auto-calculate safe parallel KV-cache slot counts from detected VRAM/RAM/GPU.
///
/// * 8–12 GB GPUs (e.g. RTX 4070 / 3060 12GB): capped at 2–4 slots to avoid KV OOM.
/// * 24 GB Single GPU (RTX 3090 / 4090 / single Tesla P40): 4–6 slots on 14B–30B Q4.
/// * 48 GB Dual Tesla P40 (`2×24 GB`) or 128 GB+ RAM Server: unlocks **8–10 parallel 30B slots**.
/// * 80–500 GB vLLM Cluster: unlocks **10+ slots** + dynamic per-channel LoRA adapters.
pub fn calculate_safe_kv_slots(vram_gb: f64, ram_gb: f64, gpu_name: &str) -> KvSlotRecommendation {
    let gpu_lower = gpu_name.to_lowercase();
    let is_pascal = gpu_lower.contains("p40") || gpu_lower.contains("p100") || gpu_lower.contains("1080");

    if vram_gb >= 80.0 && !is_pascal {
        let slots = 10;
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: 10,
            recommended_backend: "vllm".into(),
            shared_model: "Qwen/Qwen3-30B-A3B-Instruct".into(),
            total_ctx_tokens: 65_536,
            per_slot_ctx_tokens: 8_192,
            estimated_vram_per_slot_gb: 1.2,
            supports_vllm_channel_lora: true,
            launch_command: format!(
                "vllm serve Qwen/Qwen3-30B-A3B-Instruct --max-num-seqs {slots} --enable-prefix-caching --enable-lora --max-loras 8 --port 8000"
            ),
            reason: format!("Detected {vram_gb:.0} GB high-bandwidth VRAM — vLLM continuous batching + per-channel LoRA unlocks all 10 parallel 30B slots on 1 shared weight copy."),
        };
    }

    if vram_gb >= 44.0 {
        // Dual Tesla P40 (48 GB) or Dual 3090/4090 (48 GB)
        let slots = if is_pascal { 8 } else { 10 };
        let backend = if is_pascal { "llamacpp" } else { "vllm" };
        let cmd = if is_pascal {
            format!(
                "llama-server -m qwen3-30b-a3b-q4_k_m.gguf --ngl 99 --parallel {slots} --ctx-size 32768 --cont-batching --cache-type-k q8_0 --cache-type-v q8_0 --port 8081"
            )
        } else {
            format!(
                "vllm serve Qwen/Qwen3-30B-A3B-Instruct --quantization fp8 --max-num-seqs {slots} --enable-prefix-caching --enable-lora --max-loras 6 --port 8000"
            )
        };
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: slots,
            recommended_backend: backend.into(),
            shared_model: "qwen3-30b-a3b-q4_k_m.gguf".into(),
            total_ctx_tokens: 32_768,
            per_slot_ctx_tokens: 32_768 / slots as u32,
            estimated_vram_per_slot_gb: 0.9,
            supports_vllm_channel_lora: !is_pascal,
            launch_command: cmd,
            reason: format!(
                "Detected {vram_gb:.0} GB multi-GPU VRAM ({gpu_name}) — 1 shared 30B weight copy (~18 GB) leaves ~28 GB headroom for {slots} parallel KV-cache slots."
            ),
        };
    }

    if vram_gb >= 20.0 {
        let slots = 5;
        let cmd = if is_pascal {
            format!(
                "llama-server -m qwen3-30b-a3b-q4_k_m.gguf --ngl 99 --parallel {slots} --ctx-size 20480 --cont-batching --cache-type-k q8_0 --port 8081"
            )
        } else {
            format!(
                "llama-server -m qwen3-30b-a3b-q4_k_m.gguf --ngl 99 --parallel {slots} --ctx-size 20480 --cont-batching --flash-attn --cache-type-k q8_0 --port 8081"
            )
        };
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: slots,
            recommended_backend: "llamacpp".into(),
            shared_model: "qwen3-30b-a3b-q4_k_m.gguf".into(),
            total_ctx_tokens: 20_480,
            per_slot_ctx_tokens: 4_096,
            estimated_vram_per_slot_gb: 0.85,
            supports_vllm_channel_lora: !is_pascal,
            launch_command: cmd,
            reason: format!("Detected {vram_gb:.0} GB VRAM — 1 shared weight copy safely runs {slots} parallel KV slots with q8_0 KV quantization."),
        };
    }

    if vram_gb >= 8.0 {
        // 8–12 GB GPUs (RTX 4070 / 3060 12GB) — strictly capped to prevent VRAM OOM
        let slots = if vram_gb >= 11.5 { 3 } else { 2 };
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: slots,
            recommended_backend: "ollama".into(),
            shared_model: if vram_gb >= 11.5 { "qwen3:14b".into() } else { "qwen3:8b".into() },
            total_ctx_tokens: (slots as u32) * 4_096,
            per_slot_ctx_tokens: 4_096,
            estimated_vram_per_slot_gb: 0.7,
            supports_vllm_channel_lora: false,
            launch_command: format!(
                "OLLAMA_NUM_PARALLEL={slots} OLLAMA_MAX_LOADED_MODELS=1 OLLAMA_KV_CACHE_TYPE=q8_0 ollama serve"
            ),
            reason: format!(
                "Detected {vram_gb:.0} GB VRAM — capped at {slots} shared KV slots so 1 model stays 100% resident in VRAM with zero OOM thrashing."
            ),
        };
    }

    if ram_gb >= 96.0 {
        // 128 GB+ RAM CPU Server
        let slots = 8;
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: slots,
            recommended_backend: "llamacpp".into(),
            shared_model: "qwen3-30b-a3b-q4_k_m.gguf".into(),
            total_ctx_tokens: 32_768,
            per_slot_ctx_tokens: 4_096,
            estimated_vram_per_slot_gb: 0.9,
            supports_vllm_channel_lora: false,
            launch_command: format!(
                "llama-server -m qwen3-30b-a3b-q4_k_m.gguf --parallel {slots} --ctx-size 32768 --cont-batching --cache-type-k q8_0 --port 8081"
            ),
            reason: format!(
                "Detected {ram_gb:.0} GB system RAM — 1 shared 30B MoE weight copy (~18 GB) unlocks {slots} parallel KV slots simultaneously in RAM."
            ),
        };
    }

    if ram_gb >= 28.0 {
        let slots = 4;
        return KvSlotRecommendation {
            safe_parallel_slots: slots,
            max_recommended_agents_per_clip: slots,
            recommended_backend: "ollama".into(),
            shared_model: "qwen3:30b-a3b".into(),
            total_ctx_tokens: 16_384,
            per_slot_ctx_tokens: 4_096,
            estimated_vram_per_slot_gb: 0.75,
            supports_vllm_channel_lora: false,
            launch_command: format!(
                "OLLAMA_NUM_PARALLEL={slots} OLLAMA_MAX_LOADED_MODELS=1 ollama serve"
            ),
            reason: format!("Detected {ram_gb:.0} GB RAM — safely serves {slots} shared KV slots on Qwen3-30B-A3B MoE."),
        };
    }

    KvSlotRecommendation {
        safe_parallel_slots: 2,
        max_recommended_agents_per_clip: 2,
        recommended_backend: "openrouter".into(),
        shared_model: "qwen/qwen3-30b-a3b:free".into(),
        total_ctx_tokens: 8_192,
        per_slot_ctx_tokens: 4_096,
        estimated_vram_per_slot_gb: 0.0,
        supports_vllm_channel_lora: false,
        launch_command: "EDITOR_PROVIDER=openrouter EDITOR_BASE_URL=https://openrouter.ai/api/v1".into(),
        reason: format!("Modest local RAM ({ram_gb:.0} GB, no GPU) — capped at 2 local slots or switch to OpenRouter cloud for 0-VRAM concurrency."),
    }
}

/// Resolve an optional per-channel vLLM LoRA adapter model name from `VLLM_CHANNEL_LORA_MAP`
/// (JSON map `{"car-engineering": "car-eng-lora-v2"}` or `slug=adapter,slug2=adapter2`).
pub fn resolve_channel_model(base_model: &str, provider: &str, channel_slug: &str) -> String {
    if channel_slug.trim().is_empty() || provider.to_lowercase() != "vllm" {
        return base_model.to_string();
    }
    let raw = load_settings().vllm_channel_lora_map;
    if raw.trim().is_empty() {
        return base_model.to_string();
    }
    if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw)
        && let Some(adapter) = map.get(channel_slug)
        && !adapter.trim().is_empty()
    {
        return adapter.trim().to_string();
    }
    for pair in raw.split(',') {
        if let Some((k, v)) = pair.split_once('=')
            && k.trim() == channel_slug
            && !v.trim().is_empty()
        {
            return v.trim().to_string();
        }
    }
    base_model.to_string()
}

/// Runtime Tokio semaphore enforcing `max_kv_slots` across concurrent swarm agents
/// so all agents share one loaded model without overflowing KV cache.
struct KvPoolState {
    capacity: usize,
    sem: Arc<Semaphore>,
}

static KV_POOL: LazyLock<Mutex<KvPoolState>> = LazyLock::new(|| {
    let cap = load_settings().max_kv_slots.clamp(1, 32);
    Mutex::new(KvPoolState {
        capacity: cap,
        sem: Arc::new(Semaphore::new(cap)),
    })
});
static KV_IN_USE: AtomicUsize = AtomicUsize::new(0);

pub struct KvSlotLease {
    _permit: OwnedSemaphorePermit,
    pub slot_capacity: usize,
}

impl Drop for KvSlotLease {
    fn drop(&mut self) {
        KV_IN_USE.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn configured_kv_slots() -> usize {
    load_settings().max_kv_slots.clamp(1, 32)
}

fn current_semaphore() -> (Arc<Semaphore>, usize) {
    let desired = configured_kv_slots();
    let mut g = KV_POOL.lock().unwrap_or_else(|p| p.into_inner());
    if g.capacity != desired {
        g.capacity = desired;
        g.sem = Arc::new(Semaphore::new(desired));
    }
    (Arc::clone(&g.sem), g.capacity)
}

/// Acquire one shared-weights KV-cache slot permit before invoking the local inference server.
pub async fn acquire_kv_slot() -> Result<KvSlotLease, String> {
    let (sem, cap) = current_semaphore();
    let permit = sem
        .acquire_owned()
        .await
        .map_err(|_| "KV slot pool closed".to_string())?;
    KV_IN_USE.fetch_add(1, Ordering::Relaxed);
    Ok(KvSlotLease {
        _permit: permit,
        slot_capacity: cap,
    })
}

/// Return ready-to-use provider profiles + live KV slot telemetry for the Studio UI.
pub fn provider_kv_status(vram_gb: f64, ram_gb: f64, gpu_name: &str) -> Value {
    let s = load_settings();
    let rec = calculate_safe_kv_slots(vram_gb, ram_gb, gpu_name);
    let max_slots = configured_kv_slots();
    let in_use = KV_IN_USE.load(Ordering::Relaxed);
    let ctx_total = s.llamacpp_ctx_size.max(4096);
    let per_slot_ctx = (ctx_total / max_slots.max(1) as u32).max(1024);

    json!({
        "shared_weights_enabled": true,
        "provider": s.editor_provider,
        "base_url": s.editor_base_url,
        "shared_model": s.editor_model,
        "max_kv_slots": max_slots,
        "in_use_slots": in_use,
        "available_slots": max_slots.saturating_sub(in_use),
        "per_slot_ctx_tokens": per_slot_ctx,
        "vllm_channel_lora_map": s.vllm_channel_lora_map,
        "hardware_recommendation": rec,
        "profiles": [
            {
                "id": "llamacpp_parallel",
                "name": "llama.cpp Server (Single-Weight Parallel KV Slots)",
                "flags": format!("llama-server -m {} --ngl {} --parallel {} --ctx-size {} --cont-batching --cache-type-k q8_0 --port 8081", s.editor_model, s.llamacpp_gpu_layers, max_slots, ctx_total),
                "best_for": "Dual Tesla P40 (48 GB), single 24 GB GPU, or 128 GB RAM CPU servers"
            },
            {
                "id": "vllm_continuous",
                "name": "vLLM Continuous Batching + Per-Channel LoRA",
                "flags": format!("vllm serve {} --max-num-seqs {} --enable-prefix-caching --enable-lora --max-loras 8 --port 8000", s.editor_model, max_slots),
                "best_for": "RTX 3090/4090/5090 & 80–500 GB multi-GPU rigs with per-channel LoRA adapters"
            },
            {
                "id": "ollama_parallel",
                "name": "Ollama Shared-Model Parallel Slots",
                "flags": format!("OLLAMA_NUM_PARALLEL={} OLLAMA_MAX_LOADED_MODELS=1 OLLAMA_KV_CACHE_TYPE=q8_0 ollama serve", max_slots),
                "best_for": "1-click local setup on 8–24 GB GPUs or 32–128 GB RAM machines"
            }
        ]
    })
}

pub fn save_kv_config(max_kv_slots: usize, vllm_lora_map: Option<&str>) -> Result<(), String> {
    let mut up = HashMap::new();
    up.insert("MAX_KV_SLOTS".into(), max_kv_slots.clamp(1, 32).to_string());
    if let Some(m) = vllm_lora_map {
        up.insert("VLLM_CHANNEL_LORA_MAP".into(), m.trim().to_string());
    }
    save_env_updates(&up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_kv_slots_caps_12gb_and_unlocks_dual_p40_and_128gb_ram() {
        let r12 = calculate_safe_kv_slots(12.0, 32.0, "NVIDIA GeForce RTX 4070");
        assert!(r12.safe_parallel_slots <= 4, "12GB GPU must cap slots safely: {}", r12.safe_parallel_slots);

        let dual_p40 = calculate_safe_kv_slots(48.0, 64.0, "Tesla P40 (x2)");
        assert!(dual_p40.safe_parallel_slots >= 8, "Dual P40 48GB must unlock 8+ slots: {}", dual_p40.safe_parallel_slots);
        assert_eq!(dual_p40.recommended_backend, "llamacpp");

        let ram128 = calculate_safe_kv_slots(0.0, 128.0, "");
        assert!(ram128.safe_parallel_slots >= 8, "128GB RAM server must unlock 8+ slots: {}", ram128.safe_parallel_slots);

        let h100 = calculate_safe_kv_slots(160.0, 256.0, "NVIDIA H100");
        assert_eq!(h100.safe_parallel_slots, 10);
        assert!(h100.supports_vllm_channel_lora);
    }
}
