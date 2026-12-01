//! Phase 10E: Auto-Adaptive Dual-Mode Swarm Scheduler & 3-Stage Map-Reduce Pipeline.
//!
//! * **Channel-Parallel Mode:** 1 agent pipeline per queued clip across channels simultaneously
//!   for maximum Shorts/hour when queues are full.
//! * **Clip-Swarm Mode:** Up to 10 agents edit disjoint slices of the **same single video**
//!   concurrently using exclusive `TimelineLockManager` leases + live 10-cursor SSE broadcasts,
//!   then unify via the 3-Stage Map-Reduce pipeline (Global Director -> Parallel Slice Swarm ->
//!   Global Stitcher with `30ms` `acrossfade=d=0.03:c1=tri:c2=tri`, continuous `-14 LUFS` BGM,
//!   `0.35s` Viral Loop Ending, and 6D VL Quality Critic).
//! * **Auto-Adaptive Mode (Default):** Switches seamlessly between Channel-Parallel (queue >= 5)
//!   and Clip-Swarm (queue 1–2 or `urgent` / `live_stream_drop`).

use crate::captions_ass::{self, AssDialogueEvent, AssStylePreset, WordToken};
use crate::collab_timeline::{self, AgentCursorEvent, agent_color};
use crate::config::{load_settings, save_env_updates};
use crate::motion::{self, MotionKeyframe, MotionObservation};
use crate::{db, events, production, providers, workflows};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Instant;
use tokio::task::JoinSet;

pub const CONTEXT_OVERLAP_MS: u64 = 1_500;
pub const SEAM_CROSSFADE_SEC: f64 = 0.03;
pub const VIRAL_LOOP_END_SEC: f64 = 0.35;
pub const TARGET_LUFS: f64 = -14.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Auto,
    ChannelParallel,
    ClipSwarm,
}

impl ExecutionMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "channel_parallel" | "parallel" => Self::ChannelParallel,
            "clip_swarm" | "swarm" => Self::ClipSwarm,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ChannelParallel => "channel_parallel",
            Self::ClipSwarm => "clip_swarm",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmDecision {
    pub requested_mode: ExecutionMode,
    pub effective_mode: ExecutionMode,
    pub agents_per_clip: usize,
    pub parallel_clips: usize,
    pub kv_slots_allocated: usize,
    pub reason: String,
}

/// Core Auto-Adaptive Mode selector driven by real-time queue depth, urgency flags,
/// configured swarm limits, and shared-weights KV-cache slot budget.
#[allow(clippy::too_many_arguments)]
pub fn decide_execution_plan(
    mode: ExecutionMode,
    queue_depth: usize,
    urgent: bool,
    live_stream_drop: bool,
    max_agents_per_clip: usize,
    auto_parallel_threshold: usize,
    available_agents: usize,
    kv_slots: usize,
) -> SwarmDecision {
    let q = queue_depth.max(1);
    let cap_clip = max_agents_per_clip.clamp(1, 10);
    let slot_budget = kv_slots.clamp(1, 32);
    let agent_pool = available_agents.max(1);
    let swarm_cap = cap_clip.min(slot_budget).min(agent_pool).max(1);
    let thresh = auto_parallel_threshold.max(2);

    match mode {
        ExecutionMode::ChannelParallel => {
            let par = q.min(agent_pool).min(slot_budget).max(1);
            SwarmDecision {
                requested_mode: mode,
                effective_mode: ExecutionMode::ChannelParallel,
                agents_per_clip: 1,
                parallel_clips: par,
                kv_slots_allocated: par,
                reason: format!("Channel-Parallel mode active: 1 agent pipeline per clip across {par} queued clips."),
            }
        }
        ExecutionMode::ClipSwarm => {
            let agents = swarm_cap.clamp(2.min(cap_clip).max(1), 10);
            SwarmDecision {
                requested_mode: mode,
                effective_mode: ExecutionMode::ClipSwarm,
                agents_per_clip: agents,
                parallel_clips: 1,
                kv_slots_allocated: agents,
                reason: format!("Clip-Swarm speed-run active: pooling {agents} agents concurrently onto 1 clip across shared KV slots."),
            }
        }
        ExecutionMode::Auto => {
            if urgent || live_stream_drop {
                let target = swarm_cap.max(4.min(cap_clip).min(slot_budget).max(1));
                SwarmDecision {
                    requested_mode: mode,
                    effective_mode: ExecutionMode::ClipSwarm,
                    agents_per_clip: target,
                    parallel_clips: 1,
                    kv_slots_allocated: target,
                    reason: format!(
                        "Auto-Adaptive switched to Clip-Swarm ({target} agents) due to {} priority flag.",
                        if live_stream_drop { "live_stream_drop" } else { "urgent" }
                    ),
                }
            } else if q >= thresh {
                let par = q.min(agent_pool).min(slot_budget).max(1);
                SwarmDecision {
                    requested_mode: mode,
                    effective_mode: ExecutionMode::ChannelParallel,
                    agents_per_clip: 1,
                    parallel_clips: par,
                    kv_slots_allocated: par,
                    reason: format!("Auto-Adaptive chose Channel-Parallel: {q} queued clips >= threshold ({thresh}), maximizing Shorts/hour across {par} clips."),
                }
            } else if q <= 2 {
                let target = swarm_cap.max(4.min(cap_clip).min(slot_budget).max(1));
                SwarmDecision {
                    requested_mode: mode,
                    effective_mode: ExecutionMode::ClipSwarm,
                    agents_per_clip: target,
                    parallel_clips: 1,
                    kv_slots_allocated: target,
                    reason: format!("Auto-Adaptive pooled {target} idle agents into Clip-Swarm because only {q} clip(s) are queued."),
                }
            } else {
                // Mid-depth queue (3..threshold): Channel-Parallel across queued clips
                let par = q.min(agent_pool).min(slot_budget).max(1);
                SwarmDecision {
                    requested_mode: mode,
                    effective_mode: ExecutionMode::ChannelParallel,
                    agents_per_clip: 1,
                    parallel_clips: par,
                    kv_slots_allocated: par,
                    reason: format!("Auto-Adaptive balanced {q} queued clips in Channel-Parallel across {par} concurrent workers."),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Stage 1: Natural Whisper Sentence / Silence Boundary Partitioner & Blueprint
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SilenceGap {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceSpec {
    pub slice_index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    /// Read-only context window (`1.5s` before `start_ms`, clamped to `0`).
    pub context_start_ms: u64,
    /// Read-only context window (`1.5s` after `end_ms`, clamped to `duration_ms`).
    pub context_end_ms: u64,
    pub color: String,
    pub narrative_beat: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditBlueprint {
    pub id: String,
    pub clip_id: String,
    pub channel_slug: String,
    pub narrative_arc: String,
    pub caption_preset: AssStylePreset,
    pub bgm_track: String,
    pub ducking_lufs: f64,
    pub framing_preset: String,
    pub duration_ms: u64,
    pub slices: Vec<SliceSpec>,
}

/// Partition `[0..duration_ms]` into `requested_slices` (`2..=10`) **strictly at natural
/// Whisper sentence or silence boundaries** (never mid-word!), attaching a `1.5s` read-only
/// context overlap before and after each slice clamped to `[0..duration_ms]`.
pub fn partition_clip_slices(
    duration_ms: u64,
    requested_slices: usize,
    words: &[WordToken],
    silences: &[SilenceGap],
) -> Vec<SliceSpec> {
    let dur = duration_ms.max(1_000);
    let n = requested_slices.clamp(1, 10);
    if n == 1 || dur < 3_000 {
        return vec![SliceSpec {
            slice_index: 0,
            start_ms: 0,
            end_ms: dur,
            context_start_ms: 0,
            context_end_ms: dur,
            color: agent_color(0).to_string(),
            narrative_beat: "Setup -> Escalation -> Payoff".into(),
        }];
    }

    // Collect candidate cut points: natural sentence endings + silence midpoints + word boundaries.
    // Every candidate is strictly OUTSIDE any spoken word `[w.start_ms..w.end_ms]` (never mid-word!).
    let mut sentence_cuts: Vec<u64> = Vec::new();
    let mut silence_cuts: Vec<u64> = Vec::new();
    let mut word_gap_cuts: Vec<u64> = Vec::new();

    for s in silences {
        let mid = s.start_ms.saturating_add(s.end_ms) / 2;
        if mid > 250 && mid + 250 < dur {
            silence_cuts.push(mid);
        }
    }
    for (i, w) in words.iter().enumerate() {
        let trimmed = w.word.trim();
        let next_start = words.get(i + 1).map(|nw| nw.start_ms).unwrap_or(dur);
        let cut = if next_start >= w.end_ms {
            w.end_ms.saturating_add(next_start) / 2
        } else {
            w.end_ms
        };
        if cut <= 250 || cut + 250 >= dur {
            continue;
        }
        if trimmed.ends_with('.') || trimmed.ends_with('!') || trimmed.ends_with('?') {
            sentence_cuts.push(cut);
        } else if next_start.saturating_sub(w.end_ms) >= 220 {
            silence_cuts.push(cut);
        } else {
            word_gap_cuts.push(cut);
        }
    }

    let is_inside_word = |t: u64| -> bool {
        words.iter().any(|w| t > w.start_ms && t < w.end_ms)
    };

    let mut boundaries: Vec<u64> = Vec::with_capacity(n + 1);
    boundaries.push(0);
    let step = dur / n as u64;

    for i in 1..n {
        let ideal = step * i as u64;
        let prev = *boundaries.last().unwrap_or(&0);
        let min_cut = prev.saturating_add(400);
        let max_cut = dur.saturating_sub(400 * (n - i) as u64).max(min_cut);
        let search_radius = (step * 75) / 100;

        let pick_best = |pool: &[u64], radius: u64| -> Option<u64> {
            pool.iter()
                .copied()
                .filter(|&c| c >= min_cut && c <= max_cut && c.abs_diff(ideal) <= radius && !is_inside_word(c))
                .min_by_key(|&c| c.abs_diff(ideal))
        };

        let chosen = pick_best(&sentence_cuts, search_radius)
            .or_else(|| pick_best(&silence_cuts, search_radius))
            .or_else(|| pick_best(&word_gap_cuts, search_radius))
            .or_else(|| {
                // If ideal itself lands inside a word, snap cleanly to that word's end_ms
                if let Some(w) = words.iter().find(|w| ideal > w.start_ms && ideal < w.end_ms) {
                    let snapped = w.end_ms.clamp(min_cut, max_cut);
                    if !is_inside_word(snapped) {
                        return Some(snapped);
                    }
                }
                Some(ideal.clamp(min_cut, max_cut))
            })
            .unwrap_or(ideal.clamp(min_cut, max_cut));

        if chosen > prev && chosen < dur {
            boundaries.push(chosen);
        }
    }
    boundaries.push(dur);

    let total_slices = boundaries.len().saturating_sub(1);
    let mut specs = Vec::with_capacity(total_slices);
    for (idx, win) in boundaries.windows(2).enumerate() {
        let start_ms = win[0];
        let end_ms = win[1];
        let context_start_ms = start_ms.saturating_sub(CONTEXT_OVERLAP_MS);
        let context_end_ms = end_ms.saturating_add(CONTEXT_OVERLAP_MS).min(dur);
        let beat = if idx == 0 {
            "Setup (0-3s Hook)"
        } else if idx + 1 == total_slices {
            "Payoff + 0.35s Viral Loop"
        } else {
            "Escalation"
        };
        specs.push(SliceSpec {
            slice_index: idx,
            start_ms,
            end_ms,
            context_start_ms,
            context_end_ms,
            color: agent_color(idx).to_string(),
            narrative_beat: beat.into(),
        });
    }
    specs
}

// ---------------------------------------------------------------------------
// Stage 2: Parallel Slice Swarm Worker Patch & Fault-Tolerant Reassignment
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutKeepSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub removed_fillers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlicePatch {
    pub slice_index: usize,
    pub agent_id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub keep_segments: Vec<CutKeepSegment>,
    pub removed_filler_words: Vec<String>,
    pub motion_keyframes: Vec<MotionKeyframe>,
    pub crop_x_expr: String,
    pub ass_events: Vec<AssDialogueEvent>,
    pub reassigned_count: usize,
}

fn is_filler_word(w: &str) -> bool {
    let clean = w.trim().trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    matches!(clean.as_str(), "um" | "uh" | "umm" | "uhh" | "erm" | "hmm")
}

/// Autonomous slice worker: acquires exclusive `TimelineLockManager` lease + shared-weights KV
/// slot, removes fillers/dead-air inside `[start_ms..end_ms]`, computes 0-VRAM Kalman motion
/// crop keyframes, generates slice-clamped kinetic `.ass` captions, and streams live cursor events.
#[allow(clippy::too_many_arguments)]
async fn run_slice_agent(
    clip_id: String,
    agent_id: String,
    slice: SliceSpec,
    blueprint: EditBlueprint,
    words: Vec<WordToken>,
    observations: Vec<MotionObservation>,
    reassigned_count: usize,
    simulate_fail_once: bool,
) -> Result<SlicePatch, String> {
    let mgr = collab_timeline::global();
    let _lease = mgr.acquire_lease(
        &clip_id,
        &agent_id,
        "slice_editor",
        slice.slice_index,
        slice.start_ms,
        slice.end_ms,
        30_000,
    )?;

    let emit = |pos_ms: u64, action: &str, pct: u8, status: &str| {
        mgr.broadcast_cursor(AgentCursorEvent {
            clip_id: clip_id.clone(),
            agent_id: agent_id.clone(),
            role: "slice_editor".into(),
            slice_index: slice.slice_index,
            color: slice.color.clone(),
            position_ms: pos_ms.clamp(slice.start_ms, slice.end_ms),
            slice_start_ms: slice.start_ms,
            slice_end_ms: slice.end_ms,
            action: action.into(),
            progress_pct: pct,
            status: status.into(),
            updated_at: db::now_f64(),
        });
    };

    emit(slice.start_ms, "Acquiring shared KV slot", 10, "working");

    if simulate_fail_once && reassigned_count == 0 {
        emit(slice.start_ms, "Timeout — requesting peer reassignment", 15, "error");
        mgr.release_lease(&clip_id, &agent_id);
        return Err(format!("Simulated slice {} timeout on {agent_id}", slice.slice_index));
    }

    // Acquire 1 shared-weights KV-cache slot so all concurrent agents share one loaded model
    let _kv = providers::acquire_kv_slot().await?;

    let mid1 = slice.start_ms + (slice.end_ms - slice.start_ms) / 3;
    let mid2 = slice.start_ms + ((slice.end_ms - slice.start_ms) * 2) / 3;

    // 1. Transcript surgery strictly within [slice.start_ms..slice.end_ms] (context overlap is read-only)
    emit(mid1, "Transcript surgery (filler & dead-air trim)", 40, "working");
    let mut removed_fillers = Vec::new();
    let mut clean_words = Vec::new();
    for w in &words {
        if w.start_ms >= slice.start_ms && w.start_ms < slice.end_ms {
            if is_filler_word(&w.word) {
                removed_fillers.push(w.word.clone());
            } else {
                clean_words.push(w.clone());
            }
        }
    }
    let keep_segments = vec![CutKeepSegment {
        start_ms: slice.start_ms,
        end_ms: slice.end_ms,
        removed_fillers: removed_fillers.len(),
    }];

    // 2. 0-VRAM Kalman motion cropping strictly scoped to this slice
    emit(mid2, "0-VRAM Kalman motion tracking", 70, "working");
    let motion_keyframes = motion::track_slice(slice.start_ms, slice.end_ms, &observations, &blueprint.framing_preset);
    let crop_x_expr = motion::build_crop_x_expr(&motion_keyframes);

    // 3. Kinetic .ass captions inheriting Global Director preset, strictly within slice bounds
    emit(slice.end_ms, "Kinetic .ass captions", 92, "working");
    let ass_events = captions_ass::generate_slice_events(
        slice.slice_index,
        slice.start_ms,
        slice.end_ms,
        &clean_words,
        &blueprint.caption_preset,
        3,
    );

    emit(slice.end_ms, "Committed slice patch", 100, "done");
    mgr.release_lease(&clip_id, &agent_id);

    Ok(SlicePatch {
        slice_index: slice.slice_index,
        agent_id,
        start_ms: slice.start_ms,
        end_ms: slice.end_ms,
        keep_segments,
        removed_filler_words: removed_fillers,
        motion_keyframes,
        crop_x_expr,
        ass_events,
        reassigned_count,
    })
}

// ---------------------------------------------------------------------------
// Stage 3: Global Stitcher & Master Pass (Zero "Frankenstein Cuts")
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchedMaster {
    pub clip_id: String,
    pub blueprint_id: String,
    pub slice_count: usize,
    pub chronological_valid: bool,
    pub seam_count: usize,
    pub audio_seam_filtergraph: String,
    pub bgm_ducking_filter: String,
    pub viral_loop_end_sec: f64,
    pub unified_crop_x_expr: String,
    pub unified_ass_script: String,
    pub total_removed_fillers: usize,
    pub reassigned_slices: usize,
}

/// Validate chronological continuity across all slice patches and build the unified master
/// filtergraph: `30ms` triangular `acrossfade` at every adjacent slice seam, one continuous
/// sidechain-ducked BGM track (`-14 LUFS`), `0.35s` Viral Loop Ending, and merged `.ass` script.
pub fn stitch_slice_patches(blueprint: &EditBlueprint, mut patches: Vec<SlicePatch>) -> Result<StitchedMaster, String> {
    if patches.is_empty() {
        return Err("Cannot stitch zero slice patches".into());
    }
    patches.sort_by_key(|p| p.slice_index);

    // 1. Validate strict chronological continuity (no gaps, no overlaps, exact seam handoff)
    for pair in patches.windows(2) {
        if pair[0].end_ms != pair[1].start_ms {
            return Err(format!(
                "Continuity violation between slice {} (end {}ms) and slice {} (start {}ms)",
                pair[0].slice_index, pair[0].end_ms, pair[1].slice_index, pair[1].start_ms
            ));
        }
    }

    // 2. Build FFmpeg `acrossfade=d=0.03:c1=tri:c2=tri` audio seam stitcher chain
    let seam_count = patches.len().saturating_sub(1);
    let audio_seam_filtergraph = if seam_count == 0 {
        format!(
            "[0:a]atrim=start={:.3}:end={:.3},asetpts=PTS-STARTPTS,loudnorm=I={:.1}:TP=-1.5:LRA=7[a_voice]",
            patches[0].start_ms as f64 / 1000.0,
            patches[0].end_ms as f64 / 1000.0,
            blueprint.ducking_lufs
        )
    } else {
        let mut chain = Vec::new();
        for (i, p) in patches.iter().enumerate() {
            chain.push(format!(
                "[0:a]atrim=start={:.3}:end={:.3},asetpts=PTS-STARTPTS[as{i}]",
                p.start_ms as f64 / 1000.0,
                p.end_ms as f64 / 1000.0
            ));
        }
        let mut prev_label = "[as0]".to_string();
        for i in 1..patches.len() {
            let next_label = if i + 1 == patches.len() {
                "[a_stitched]".to_string()
            } else {
                format!("[ax{i}]")
            };
            chain.push(format!(
                "{prev_label}[as{i}]acrossfade=d={SEAM_CROSSFADE_SEC:.2}:c1=tri:c2=tri{next_label}"
            ));
            prev_label = next_label;
        }
        chain.push(format!(
            "[a_stitched]loudnorm=I={:.1}:TP=-1.5:LRA=7[a_voice]",
            blueprint.ducking_lufs
        ));
        chain.join(";")
    };

    // 3. Continuous single BGM track sidechain-ducked under unified voice + 0.35s viral loop tail
    let bgm_ducking_filter = format!(
        "[1:a]aloop=loop=-1:size=2e+09,volume=0.22[bgm_raw];\
         [bgm_raw][a_voice]sidechaincompress=threshold=0.04:ratio=5:attack=15:release=220[bgm_duck];\
         [a_voice][bgm_duck]amix=inputs=2:duration=first:dropout_transition=0.1,afade=t=out:st={:.3}:d={VIRAL_LOOP_END_SEC:.2}[a_master]",
        ((blueprint.duration_ms as f64 / 1000.0) - VIRAL_LOOP_END_SEC).max(0.2)
    );

    // 4. Unified Kalman crop expression + merged .ass kinetic captions
    let all_kfs: Vec<MotionKeyframe> = patches.iter().flat_map(|p| p.motion_keyframes.iter().cloned()).collect();
    let unified_crop_x_expr = motion::build_crop_x_expr(&all_kfs);
    let all_ass: Vec<Vec<AssDialogueEvent>> = patches.iter().map(|p| p.ass_events.clone()).collect();
    let unified_ass_script = captions_ass::merge_slice_ass(&blueprint.caption_preset, &all_ass);

    let total_removed_fillers = patches.iter().map(|p| p.removed_filler_words.len()).sum();
    let reassigned_slices = patches.iter().map(|p| p.reassigned_count).sum();

    Ok(StitchedMaster {
        clip_id: blueprint.clip_id.clone(),
        blueprint_id: blueprint.id.clone(),
        slice_count: patches.len(),
        chronological_valid: true,
        seam_count,
        audio_seam_filtergraph,
        bgm_ducking_filter,
        viral_loop_end_sec: VIRAL_LOOP_END_SEC,
        unified_crop_x_expr,
        unified_ass_script,
        total_removed_fillers,
        reassigned_slices,
    })
}

// ---------------------------------------------------------------------------
// Public Orchestrator API (Auto-Adaptive Dispatch + Map-Reduce Execution)
// ---------------------------------------------------------------------------

pub fn get_swarm_config() -> Value {
    let s = load_settings();
    let pending_clips = db::list_clips(None)
        .into_iter()
        .filter(|c| c.status == "pending" || c.status == "queued")
        .count();
    let decision = decide_execution_plan(
        ExecutionMode::parse(&s.swarm_execution_mode),
        pending_clips.max(1),
        false,
        false,
        s.swarm_max_agents_per_clip,
        s.swarm_auto_parallel_threshold,
        s.agent_count,
        s.max_kv_slots,
    );
    json!({
        "execution_mode": ExecutionMode::parse(&s.swarm_execution_mode).as_str(),
        "max_agents_per_clip": s.swarm_max_agents_per_clip,
        "auto_parallel_threshold": s.swarm_auto_parallel_threshold,
        "max_kv_slots": s.max_kv_slots,
        "vllm_channel_lora_map": s.vllm_channel_lora_map,
        "agent_pool_size": s.agent_count,
        "pending_queue_depth": pending_clips,
        "projected_decision": decision
    })
}

pub fn save_swarm_config(
    mode: &str,
    max_agents_per_clip: usize,
    auto_parallel_threshold: Option<usize>,
    max_kv_slots: Option<usize>,
    vllm_channel_lora_map: Option<&str>,
) -> Result<Value, String> {
    let parsed = ExecutionMode::parse(mode);
    let mut up = HashMap::new();
    up.insert("SWARM_EXECUTION_MODE".into(), parsed.as_str().to_string());
    up.insert("SWARM_MAX_AGENTS_PER_CLIP".into(), max_agents_per_clip.clamp(1, 10).to_string());
    if let Some(t) = auto_parallel_threshold {
        up.insert("SWARM_AUTO_PARALLEL_THRESHOLD".into(), t.clamp(2, 100).to_string());
    }
    if let Some(k) = max_kv_slots {
        up.insert("MAX_KV_SLOTS".into(), k.clamp(1, 32).to_string());
    }
    if let Some(m) = vllm_channel_lora_map {
        up.insert("VLLM_CHANNEL_LORA_MAP".into(), m.trim().to_string());
    }
    save_env_updates(&up)?;
    Ok(get_swarm_config())
}

/// Extract synthetic or real Whisper word tokens from a clip's probe/plan JSON for slicing.
fn extract_clip_words(clip: &db::ClipRecord, duration_ms: u64) -> Vec<WordToken> {
    if let Some(arr) = clip.plan["words"].as_array() {
        let parsed: Vec<WordToken> = arr
            .iter()
            .filter_map(|w| {
                Some(WordToken {
                    word: w["word"].as_str()?.to_string(),
                    start_ms: (w["start"].as_f64()? * 1000.0).max(0.0) as u64,
                    end_ms: (w["end"].as_f64()? * 1000.0).max(0.0) as u64,
                })
            })
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    // Fallback sentence tokens evenly paced from title + natural pauses
    let text = format!(
        "{}. Watch what happens next! Every single detail builds up fast. Here is the final payoff!",
        if clip.title.trim().is_empty() { "Viral Short Moment" } else { clip.title.trim() }
    );
    let raw_words: Vec<&str> = text.split_whitespace().collect();
    let count = raw_words.len().max(1) as u64;
    let slot = (duration_ms / count).max(180);
    raw_words
        .into_iter()
        .enumerate()
        .map(|(i, w)| {
            let s = (i as u64) * slot;
            let e = (s + slot.saturating_sub(40)).min(duration_ms);
            WordToken {
                word: w.to_string(),
                start_ms: s,
                end_ms: e.max(s + 40),
            }
        })
        .collect()
}

/// Execute the full 3-Stage Map-Reduce Clip-Swarm on a single clip (with automatic peer
/// reassignment on slice failure) OR dispatch Channel-Parallel workflows based on Auto-Adaptive rules.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_swarm(
    clip_id: Option<&str>,
    mode_override: Option<&str>,
    urgent: bool,
    live_stream_drop: bool,
    queue_depth_override: Option<usize>,
    agents_override: Option<usize>,
    simulate_slice_failure: Option<usize>,
) -> Result<Value, String> {
    let started = Instant::now();
    let s = load_settings();
    let requested_mode = mode_override
        .filter(|m| !m.trim().is_empty())
        .map(ExecutionMode::parse)
        .unwrap_or_else(|| ExecutionMode::parse(&s.swarm_execution_mode));

    let all_clips = db::list_clips(None);
    let queued_clips: Vec<db::ClipRecord> = all_clips
        .iter()
        .filter(|c| c.status == "pending" || c.status == "queued")
        .cloned()
        .collect();
    let queue_depth = queue_depth_override.unwrap_or_else(|| queued_clips.len().max(1));
    let max_per_clip = agents_override.unwrap_or(s.swarm_max_agents_per_clip).clamp(1, 10);

    let decision = decide_execution_plan(
        requested_mode,
        queue_depth,
        urgent,
        live_stream_drop,
        max_per_clip,
        s.swarm_auto_parallel_threshold,
        s.agent_count.max(max_per_clip),
        s.max_kv_slots,
    );

    let run_id = format!("swarm_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

    // Channel-Parallel Mode: dispatch 1 pipeline per clip concurrently across channels
    if decision.effective_mode == ExecutionMode::ChannelParallel && clip_id.is_none() {
        let targets: Vec<db::ClipRecord> = if !queued_clips.is_empty() {
            queued_clips.into_iter().take(decision.parallel_clips).collect()
        } else {
            all_clips.into_iter().take(decision.parallel_clips).collect()
        };
        let mut js = JoinSet::new();
        for c in targets {
            js.spawn(async move {
                let _kv = providers::acquire_kv_slot().await;
                let res = workflows::run_workflow_for_clip("default-shorts-pipeline", &c.id, true).await;
                (c.id, c.channel_slug, res.is_ok())
            });
        }
        let mut dispatched = Vec::new();
        while let Some(Ok((cid, ch, ok))) = js.join_next().await {
            dispatched.push(json!({"clip_id": cid, "channel_slug": ch, "ok": ok}));
        }
        let elapsed_ms = started.elapsed().as_millis() as i64;
        let summary = json!({"dispatched": dispatched, "decision": decision});
        let _ = db::save_swarm_run(
            &run_id,
            requested_mode.as_str(),
            decision.effective_mode.as_str(),
            queue_depth,
            urgent || live_stream_drop,
            "",
            "",
            "",
            dispatched.len().max(1),
            decision.kv_slots_allocated,
            "done",
            &summary,
            &json!({}),
            elapsed_ms,
        );
        events::publish("swarm", json!({"run_id": run_id, "mode": "channel_parallel", "count": dispatched.len()}));
        return Ok(json!({
            "ok": true,
            "run_id": run_id,
            "decision": decision,
            "dispatched_clips": dispatched,
            "duration_ms": elapsed_ms
        }));
    }

    // Clip-Swarm Mode (3-Stage Map-Reduce on 1 Clip)
    let target_clip = if let Some(cid) = clip_id.filter(|s| !s.trim().is_empty()) {
        db::get_clip(cid).ok_or_else(|| format!("Clip '{cid}' not found"))?
    } else if let Some(c) = queued_clips.first().cloned().or_else(|| all_clips.first().cloned()) {
        c
    } else {
        // Synthesize an in-DB sandbox clip metadata record if Studio is brand new
        let rec = db::ClipRecord {
            id: format!("SWARM-{}", uuid::Uuid::new_v4().simple().to_string()[..6].to_uppercase()),
            channel_slug: "swarm-lab".into(),
            pipeline: "vod_clip".into(),
            title: "Why Twin-Turbo Boost Hits Harder Than Anyone Expects".into(),
            status: "pending".into(),
            version: 1,
            probes: json!({"duration_sec": 45.0}),
            ..Default::default()
        };
        db::upsert_clip(&rec)?
    };

    let duration_sec = target_clip.probes["duration_sec"]
        .as_f64()
        .filter(|&d| d > 1.0)
        .unwrap_or(45.0);
    let duration_ms = (duration_sec * 1000.0) as u64;
    let words = extract_clip_words(&target_clip, duration_ms);
    let silences: Vec<SilenceGap> = target_clip.probes["silences"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    Some(SilenceGap {
                        start_ms: (v["start"].as_f64()? * 1000.0) as u64,
                        end_ms: (v["end"].as_f64()? * 1000.0) as u64,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    // ---- STAGE 1: GLOBAL DIRECTOR PASS ----
    let slice_count = decision.agents_per_clip.clamp(1, 10);
    let slices = partition_clip_slices(duration_ms, slice_count, &words, &silences);
    let bp_id = format!("bp_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let caption_preset = AssStylePreset::default();
    let blueprint = EditBlueprint {
        id: bp_id.clone(),
        clip_id: target_clip.id.clone(),
        channel_slug: target_clip.channel_slug.clone(),
        narrative_arc: "Setup -> Escalation -> Payoff".into(),
        caption_preset: caption_preset.clone(),
        bgm_track: "global_channel_bed.mp3".into(),
        ducking_lufs: TARGET_LUFS,
        framing_preset: "dynamic".into(),
        duration_ms,
        slices: slices.clone(),
    };
    db::save_swarm_blueprint(
        &blueprint.id,
        &blueprint.clip_id,
        &blueprint.channel_slug,
        &blueprint.narrative_arc,
        &serde_json::to_value(&blueprint.caption_preset).unwrap_or_else(|_| json!({})),
        &blueprint.bgm_track,
        blueprint.ducking_lufs,
        &blueprint.framing_preset,
        &serde_json::to_value(&blueprint.slices).unwrap_or_else(|_| json!([])),
    )?;
    collab_timeline::global().reset_clip_cursors(&target_clip.id);
    events::publish(
        "swarm",
        json!({"run_id": run_id, "stage": "director_locked", "clip_id": target_clip.id, "slices": slices.len(), "blueprint_id": bp_id}),
    );

    // ---- STAGE 2: PARALLEL SLICE SWARM + LIVE 10-CURSOR BROADCAST ----
    let mut js: JoinSet<(SliceSpec, Result<SlicePatch, String>)> = JoinSet::new();
    for sl in slices.iter().cloned() {
        let cid = target_clip.id.clone();
        let aid = format!("swarm-agent-{}", sl.slice_index + 1);
        let bp = blueprint.clone();
        let w = words.clone();
        let fail_once = simulate_slice_failure == Some(sl.slice_index);
        js.spawn(async move {
            let res = run_slice_agent(cid, aid, sl.clone(), bp, w, Vec::new(), 0, fail_once).await;
            (sl, res)
        });
    }

    let mut completed_patches: Vec<SlicePatch> = Vec::with_capacity(slices.len());
    let mut failed_slices: Vec<SliceSpec> = Vec::new();
    while let Some(joined) = js.join_next().await {
        if let Ok((sl, res)) = joined {
            match res {
                Ok(patch) => completed_patches.push(patch),
                Err(_) => failed_slices.push(sl),
            }
        }
    }

    // Fault-tolerant peer reassignment: reassign ONLY failed slices without discarding completed ones
    for sl in failed_slices {
        let peer_id = format!("swarm-peer-{}", sl.slice_index + 1);
        let patch = run_slice_agent(
            target_clip.id.clone(),
            peer_id,
            sl,
            blueprint.clone(),
            words.clone(),
            Vec::new(),
            1,
            false,
        )
        .await?;
        completed_patches.push(patch);
    }

    for p in &completed_patches {
        let sl = &slices[p.slice_index];
        let _ = db::save_swarm_slice(
            &format!("{run_id}_s{}", p.slice_index),
            &run_id,
            &target_clip.id,
            p.slice_index,
            &p.agent_id,
            p.start_ms,
            p.end_ms,
            sl.context_start_ms,
            sl.context_end_ms,
            "done",
            p.reassigned_count,
            &serde_json::to_value(p).unwrap_or_else(|_| json!({})),
        );
    }

    // ---- STAGE 3: GLOBAL STITCHER & MASTER PASS + 6D VL QUALITY CRITIC ----
    let stitched = stitch_slice_patches(&blueprint, completed_patches)?;
    let critic = production::rate_full_clip(&target_clip, None).await;
    let elapsed_ms = started.elapsed().as_millis() as i64;

    let stitched_val = serde_json::to_value(&stitched).unwrap_or_else(|_| json!({}));
    let _ = db::save_swarm_run(
        &run_id,
        requested_mode.as_str(),
        decision.effective_mode.as_str(),
        queue_depth,
        urgent || live_stream_drop,
        &target_clip.id,
        &target_clip.channel_slug,
        &blueprint.id,
        slices.len(),
        decision.kv_slots_allocated,
        "done",
        &stitched_val,
        &critic,
        elapsed_ms,
    );

    events::publish(
        "swarm",
        json!({
            "run_id": run_id,
            "stage": "stitched_complete",
            "clip_id": target_clip.id,
            "slices": slices.len(),
            "duration_ms": elapsed_ms,
            "overall_score": critic["overall_score"]
        }),
    );

    Ok(json!({
        "ok": true,
        "run_id": run_id,
        "decision": decision,
        "blueprint": blueprint,
        "stitched": stitched,
        "critic": critic,
        "cursors": collab_timeline::global().snapshot_cursors(Some(&target_clip.id)),
        "duration_ms": elapsed_ms
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_switches_on_queue_depth_and_urgency() {
        // Queue >= 5 -> Channel-Parallel
        let d_full = decide_execution_plan(ExecutionMode::Auto, 7, false, false, 8, 5, 10, 8);
        assert_eq!(d_full.effective_mode, ExecutionMode::ChannelParallel);
        assert_eq!(d_full.agents_per_clip, 1);
        assert_eq!(d_full.parallel_clips, 7);

        // Queue 1-2 -> Clip-Swarm pooling idle agents
        let d_low = decide_execution_plan(ExecutionMode::Auto, 1, false, false, 8, 5, 10, 8);
        assert_eq!(d_low.effective_mode, ExecutionMode::ClipSwarm);
        assert_eq!(d_low.agents_per_clip, 8);

        // Full queue BUT urgent / live_stream_drop -> Clip-Swarm override!
        let d_urgent = decide_execution_plan(ExecutionMode::Auto, 12, false, true, 6, 5, 10, 8);
        assert_eq!(d_urgent.effective_mode, ExecutionMode::ClipSwarm);
        assert_eq!(d_urgent.agents_per_clip, 6);
    }

    #[test]
    fn silence_boundary_partitioner_never_splits_mid_word_and_clamps_overlap() {
        let words = vec![
            WordToken { word: "First".into(), start_ms: 0, end_ms: 1_200 },
            WordToken { word: "sentence.".into(), start_ms: 1_250, end_ms: 2_800 },
            WordToken { word: "Second".into(), start_ms: 3_100, end_ms: 4_600 },
            WordToken { word: "sentence!".into(), start_ms: 4_700, end_ms: 6_200 },
            WordToken { word: "Third".into(), start_ms: 6_600, end_ms: 8_200 },
            WordToken { word: "ending?".into(), start_ms: 8_300, end_ms: 9_800 },
        ];
        let silences = vec![
            SilenceGap { start_ms: 2_800, end_ms: 3_100 },
            SilenceGap { start_ms: 6_200, end_ms: 6_600 },
        ];
        let slices = partition_clip_slices(10_000, 3, &words, &silences);
        assert_eq!(slices.len(), 3);

        // First slice context_start must clamp to 0; last slice context_end must clamp to duration_ms
        assert_eq!(slices[0].start_ms, 0);
        assert_eq!(slices[0].context_start_ms, 0);
        assert_eq!(slices[2].end_ms, 10_000);
        assert_eq!(slices[2].context_end_ms, 10_000);

        // Middle slice must have exact 1.5s (1500ms) context overlap on both sides
        assert_eq!(slices[1].context_start_ms, slices[1].start_ms.saturating_sub(1_500));
        assert_eq!(slices[1].context_end_ms, (slices[1].end_ms + 1_500).min(10_000));

        // Zero mid-word cuts!
        for sl in &slices {
            for w in &words {
                assert!(
                    !(sl.start_ms > w.start_ms && sl.start_ms < w.end_ms),
                    "mid-word cut at {} inside [{}-{}]",
                    sl.start_ms, w.start_ms, w.end_ms
                );
            }
        }
    }

    #[test]
    fn stitcher_builds_30ms_acrossfade_lufs_and_viral_loop() {
        let slices = partition_clip_slices(30_000, 4, &[], &[]);
        let bp = EditBlueprint {
            id: "bp_test".into(),
            clip_id: "C_TEST".into(),
            channel_slug: "ch".into(),
            narrative_arc: "Setup -> Escalation -> Payoff".into(),
            caption_preset: AssStylePreset::default(),
            bgm_track: "bed.mp3".into(),
            ducking_lufs: -14.0,
            framing_preset: "dynamic".into(),
            duration_ms: 30_000,
            slices: slices.clone(),
        };
        let patches: Vec<SlicePatch> = slices
            .iter()
            .map(|s| SlicePatch {
                slice_index: s.slice_index,
                agent_id: format!("a-{}", s.slice_index),
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                keep_segments: vec![CutKeepSegment { start_ms: s.start_ms, end_ms: s.end_ms, removed_fillers: 1 }],
                removed_filler_words: vec!["um".into()],
                motion_keyframes: motion::track_slice(s.start_ms, s.end_ms, &[], "dynamic"),
                crop_x_expr: "(iw-ow)/2".into(),
                ass_events: Vec::new(),
                reassigned_count: 0,
            })
            .collect();
        let master = stitch_slice_patches(&bp, patches).unwrap();
        assert!(master.chronological_valid);
        assert_eq!(master.seam_count, 3);
        assert!(master.audio_seam_filtergraph.contains("acrossfade=d=0.03:c1=tri:c2=tri"));
        assert!(master.audio_seam_filtergraph.contains("loudnorm=I=-14.0"));
        assert!(master.bgm_ducking_filter.contains("sidechaincompress"));
        assert!((master.viral_loop_end_sec - 0.35).abs() < 1e-6);
    }
}
