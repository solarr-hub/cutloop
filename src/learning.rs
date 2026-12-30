//! Closed-loop self-learning: Student edit → render → 0-VRAM probes → VL Eyes v2 (with free
//! local auto-retries) → human critique / manual gold edits → DPO / SFT / OpenPipe datasets +
//! Taste Vault rules (with contradiction resolution).

use crate::audio_lib::resolve_asset;
use crate::captions::Segment;
use crate::config::{exports_dir, uploads_dir};
use crate::db::{self, ClipRecord, FeedbackEvent};
use crate::harvester::parse_ytdlp_progress;
use crate::jobs::JobCtx;
use crate::probes::run_signal_probes;
use crate::renderer::{RenderReport, default_plan, render_plan};
use crate::router::{EyesOptions, chat_json, editor_endpoint, evaluate_video_with_eyes, teacher_endpoint};
use crate::vault::{
    NewRule, RuleSignal, channel_dir, classify_critique, consolidate_channel_rules, ensure_channel_vault, forget_rule, get_compiled_context, load_channel_profile, record_learned_rule,
    save_channel_profile, slugify, write_note,
};
use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use tokio::io::{AsyncBufReadExt, BufReader};
use uuid::Uuid;

fn append_jsonl(path: &Path, obj: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", serde_json::to_string(obj).unwrap_or_default());
    }
}

pub fn log_dpo_pair(channel_slug: &str, prompt: &str, chosen: &Value, rejected: &Value, critique: &str, distilled_by: &str) {
    let ds = channel_dir(channel_slug).join("datasets");
    append_jsonl(
        &ds.join("editor_dpo.jsonl"),
        &json!({
            "timestamp": Utc::now().to_rfc3339(),
            "channel": channel_slug,
            "critique": critique,
            "distilled_by": distilled_by,
            "prompt": prompt,
            "chosen": serde_json::to_string(chosen).unwrap_or_default(),
            "rejected": serde_json::to_string(rejected).unwrap_or_default()
        }),
    );
    append_jsonl(
        &ds.join("openpipe_sft.jsonl"),
        &json!({
            "messages": [
                {"role": "system", "content": format!("CutLoop Video Editor for channel {channel_slug}")},
                {"role": "user", "content": prompt},
                {"role": "assistant", "content": serde_json::to_string(chosen).unwrap_or_default()}
            ],
            "metadata": {"critique": critique, "distilled_by": distilled_by}
        }),
    );
}

pub fn log_critic_label(channel_slug: &str, clip_id: &str, probes: &Value, verdict: &str, critique: &str) {
    append_jsonl(
        &channel_dir(channel_slug).join("datasets").join("critic_sft.jsonl"),
        &json!({
            "timestamp": Utc::now().to_rfc3339(),
            "channel": channel_slug,
            "clip_id": clip_id,
            "probes": probes,
            "human_verdict": verdict,
            "critique": critique
        }),
    );
}

pub fn dataset_summary(channel_slug: &str) -> Value {
    let cslug = slugify(channel_slug);
    let ds = channel_dir(&cslug).join("datasets");
    let mut files = Map::new();
    let mut recent_dpo: Vec<Value> = Vec::new();
    let mut gold = 0usize;
    for name in ["editor_dpo.jsonl", "critic_sft.jsonl", "openpipe_sft.jsonl"] {
        let p = ds.join(name);
        let lines: Vec<String> = fs::read_to_string(&p).map(|s| s.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect()).unwrap_or_default();
        if name == "editor_dpo.jsonl" {
            gold = lines.iter().filter(|l| l.contains("\"distilled_by\":\"human-gold\"")).count();
            recent_dpo = lines.iter().rev().take(10).filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect();
        }
        files.insert(name.into(), json!({"count": lines.len(), "path": p.to_string_lossy()}));
    }
    json!({
        "channel": cslug,
        "files": files,
        "gold_pairs": gold,
        "recent_dpo": recent_dpo,
        "train_command": format!("python training/unsloth_dpo.py --channel {cslug} --base-model unsloth/Qwen3-14B-unsloth-bnb-4bit --export-gguf")
    })
}

/// Apply a patch (`{"bgm.volume": 0.2}` dotted keys or nested objects) onto a plan.
pub fn deep_merge_patch(plan: &Value, patch: &Value) -> Value {
    let mut out = if plan.is_object() { plan.clone() } else { json!({}) };
    let Some(map) = patch.as_object() else {
        return out;
    };
    for (k, v) in map {
        if k.contains('.') {
            let parts: Vec<&str> = k.split('.').filter(|p| !p.is_empty()).collect();
            let Some((last, parents)) = parts.split_last() else { continue };
            let mut cur = &mut out;
            for p in parents {
                if !cur.get(*p).map(|x| x.is_object()).unwrap_or(false) {
                    cur[*p] = json!({});
                }
                cur = &mut cur[*p];
            }
            cur[*last] = v.clone();
        } else if v.is_object() && out.get(k).map(|x| x.is_object()).unwrap_or(false) {
            out[k] = deep_merge_patch(&out[k], v);
        } else {
            out[k] = v.clone();
        }
    }
    out
}

fn get_path<'a>(v: &'a Value, dotted: &str) -> &'a Value {
    dotted.split('.').fold(v, |acc, k| &acc[k])
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Where each learnable plan setting lives in the channel profile that new clips start from:
/// `(rule key, plan path, profile path)`.
const CARRY: &[(&str, &str, &str)] = &[
    ("bgm.volume", "bgm.volume", "audio.bgm.volume"),
    ("bgm.ducking", "bgm.ducking.ratio", "audio.bgm.ducking.ratio"),
    ("bgm.ducking", "bgm.ducking.threshold", "audio.bgm.ducking.threshold"),
    ("pacing.silence_trim", "silence_trim.min_silence_sec", "pacing.min_silence_sec"),
    ("captions.size", "captions.font_size", "captions.font_size"),
    ("captions.words_per_chunk", "captions.words_per_chunk", "captions.words_per_chunk"),
    ("captions.position", "captions.safe_y_px", "captions.safe_y_px"),
    ("captions.enabled", "captions.enabled", "captions.enabled"),
    ("captions.censor", "captions.censor", "captions.censor"),
    ("sfx.hook", "sfx.hook.enabled", "audio.sfx.hook_enabled"),
    ("audio.loudness", "audio.target_lufs", "audio.target_lufs"),
];

/// Human name of a learned edit setting.
pub fn edit_label(rule_key: &str) -> &'static str {
    match rule_key {
        "bgm.volume" => "Music volume",
        "bgm.ducking" => "Music dips under voices",
        "pacing.silence_trim" => "Cut pauses longer than",
        "captions.size" => "Caption size",
        "captions.words_per_chunk" => "Words per caption",
        "captions.position" => "Caption height",
        "captions.enabled" => "Captions",
        "captions.censor" => "Bleep swearing",
        "sfx.hook" => "Opening sound",
        "audio.loudness" => "Overall loudness",
        _ => "Edit",
    }
}

/// Make an accepted fix the channel's new starting point, so the *next* clip already has it.
/// Remembers the previous value, so it can be forgotten again. Returns the rule keys carried over.
pub fn carry_to_profile(channel_slug: &str, old_plan: &Value, new_plan: &Value, signals: &[RuleSignal]) -> Vec<String> {
    let mut prof = load_channel_profile(channel_slug);
    let mut carried: Vec<String> = Vec::new();
    for (key, plan_path, prof_path) in CARRY {
        let (was, now) = (get_path(old_plan, plan_path), get_path(new_plan, plan_path));
        if now.is_null() || was == now || !signals.iter().any(|s| s.key == *key) {
            continue;
        }
        let first_was = match prof["learned_edits"].get(*prof_path) {
            Some(e) => e["was"].clone(), // keep the original, not the last step
            None => get_path(&prof, prof_path).clone(),
        };
        prof = deep_merge_patch(&prof, &json!({ (*prof_path): now }));
        if !prof["learned_edits"].is_object() {
            prof["learned_edits"] = json!({});
        }
        prof["learned_edits"][*prof_path] = json!({"key": key, "value": now, "was": first_was, "at": Utc::now().to_rfc3339()});
        if !carried.iter().any(|k| k == key) {
            carried.push(key.to_string());
        }
    }
    if !carried.is_empty() && save_channel_profile(channel_slug, &prof).is_err() {
        return Vec::new();
    }
    carried
}

/// Settings new clips start with because of past feedback.
pub fn learned_edits(channel_slug: &str) -> Vec<Value> {
    let prof = load_channel_profile(channel_slug);
    let mut out: Vec<Value> = Vec::new();
    for (path, e) in prof["learned_edits"].as_object().into_iter().flatten() {
        let key = e["key"].as_str().unwrap_or("");
        if out.iter().any(|o| o["key"] == key) {
            continue;
        }
        let shown = match (key, &e["value"]) {
            ("bgm.ducking", _) => "on".to_string(),
            ("bgm.volume", v) => format!("{:.0}%", v.as_f64().unwrap_or(0.0) * 100.0),
            ("pacing.silence_trim", v) => format!("{}s", v.as_f64().unwrap_or(0.0)),
            ("audio.loudness", v) => format!("{} LUFS", v.as_f64().unwrap_or(0.0)),
            (_, Value::Bool(b)) => if *b { "on" } else { "off" }.to_string(),
            (_, v) => v.to_string(),
        };
        out.push(json!({"key": key, "path": path, "label": edit_label(key), "value": shown}));
    }
    out
}

/// Forget one learned edit: restore what the setting was before any feedback, and stop telling the
/// AI about it.
pub fn forget_edit(channel_slug: &str, rule_key: &str) -> Result<bool, String> {
    let mut prof = load_channel_profile(channel_slug);
    let hits: Vec<(String, Value)> = prof["learned_edits"].as_object().into_iter().flatten().filter(|(_, e)| e["key"] == rule_key).map(|(p, e)| (p.clone(), e["was"].clone())).collect();
    if hits.is_empty() {
        return Ok(false);
    }
    for (path, was) in &hits {
        prof = deep_merge_patch(&prof, &json!({ (path.as_str()): was }));
        if let Some(m) = prof["learned_edits"].as_object_mut() {
            m.remove(path);
        }
    }
    save_channel_profile(channel_slug, &prof)?;
    forget_rule(channel_slug, rule_key)?;
    let _ = consolidate_channel_rules(channel_slug);
    Ok(true)
}

/// Concrete plan changes for one structured rule signal.
pub fn patch_for_signal(plan: &Value, sig: &RuleSignal) -> (Map<String, Value>, String) {
    let mut p = Map::new();
    let inc = sig.direction == "increase" || sig.direction == "enable";
    let note = match sig.key.as_str() {
        "bgm.volume" => {
            let cur = get_path(plan, "bgm.volume").as_f64().unwrap_or(0.30);
            let nv = if inc { r2((cur * 1.35).max(cur + 0.04).min(1.0)) } else { r2((cur * 0.6).max(0.03)) };
            p.insert("bgm.volume".into(), json!(nv));
            format!("BGM volume {cur} → {nv}")
        }
        "bgm.ducking" => {
            let ratio = get_path(plan, "bgm.ducking.ratio").as_f64().unwrap_or(8.0);
            let th = get_path(plan, "bgm.ducking.threshold").as_f64().unwrap_or(0.04);
            let (nr, nt) = if inc { (r2((ratio * 1.5).min(20.0)), (th * 0.7).max(0.005)) } else { (r2((ratio * 0.7).max(2.0)), (th * 1.4).min(0.5)) };
            p.insert("bgm.ducking.enabled".into(), json!(true));
            p.insert("bgm.ducking.ratio".into(), json!(nr));
            p.insert("bgm.ducking.threshold".into(), json!((nt * 1000.0).round() / 1000.0));
            format!("Sidechain ducking ratio {ratio} → {nr}")
        }
        "pacing.silence_trim" => {
            let cur = get_path(plan, "silence_trim.min_silence_sec").as_f64().unwrap_or(0.40);
            let nv = if inc { r2((cur - 0.12).max(0.18)) } else { r2((cur + 0.15).min(1.5)) };
            p.insert("silence_trim.enabled".into(), json!(true));
            p.insert("silence_trim.min_silence_sec".into(), json!(nv));
            format!("{} silence trim {cur}s → {nv}s", if inc { "Tightened" } else { "Loosened" })
        }
        "visual.quality_gate" => {
            p.insert("visual.min_height".into(), json!(1080));
            p.insert("visual.min_sharpness".into(), json!(60));
            "Raised visual quality gate to 1080p + sharpness ≥ 60".into()
        }
        "captions.size" => {
            let cur = get_path(plan, "captions.font_size").as_f64().unwrap_or(92.0);
            let nv = if inc { (cur + 16.0).min(200.0) } else { (cur - 16.0).max(48.0) };
            p.insert("captions.font_size".into(), json!(nv as i64));
            p.insert("captions.enabled".into(), json!(true));
            format!("Caption size {cur} → {nv}")
        }
        "captions.words_per_chunk" => {
            let cur = get_path(plan, "captions.words_per_chunk").as_i64().unwrap_or(3);
            let nv = if inc { (cur + 1).min(6) } else { (cur - 1).max(1) };
            p.insert("captions.words_per_chunk".into(), json!(nv));
            format!("Caption chunk {cur} → {nv} words")
        }
        "captions.position" => {
            let cur = get_path(plan, "captions.safe_y_px").as_i64().unwrap_or(1320);
            let nv = if inc { (cur + 80).min(1760) } else { (cur - 80).max(160) };
            p.insert("captions.safe_y_px".into(), json!(nv));
            format!("Caption Y {cur}px → {nv}px")
        }
        "captions.enabled" => {
            p.insert("captions.enabled".into(), json!(inc));
            format!("Captions {}", if inc { "on" } else { "off" })
        }
        "captions.censor" => {
            p.insert("captions.censor".into(), json!(inc));
            format!("Profanity censoring {}", if inc { "on" } else { "off" })
        }
        "sfx.hook" => {
            p.insert("sfx.hook.enabled".into(), json!(inc));
            format!("Hook SFX {}", if inc { "on" } else { "off" })
        }
        "audio.loudness" => {
            let cur = get_path(plan, "audio.target_lufs").as_f64().unwrap_or(-14.0);
            let nv = if inc { (cur + 1.5).min(-9.0) } else { (cur - 1.5).max(-20.0) };
            p.insert("audio.target_lufs".into(), json!(nv));
            format!("Target loudness {cur} → {nv} LUFS")
        }
        "cut.start" | "cut.end" | "cut.length" => {
            let mut cuts = plan["cuts"].as_array().cloned().unwrap_or_default();
            let note = shift_cuts(&mut cuts, &sig.key, inc);
            if !note.is_empty() {
                p.insert("cuts".into(), json!(cuts));
            }
            note
        }
        _ => String::new(),
    };
    (p, note)
}

/// Re-trim a clip. `cut.start`/`cut.end` *increase* = show more on that side; `cut.length`
/// *decrease* = shorter overall.
fn shift_cuts(cuts: &mut [Value], key: &str, more: bool) -> String {
    let (Some(s), Some(e)) = (cuts.first().and_then(|c| c["start"].as_f64()), cuts.last().and_then(|c| c["end"].as_f64())) else {
        return String::new();
    };
    let len = e - s;
    let (ns, ne) = match (key, more) {
        ("cut.start", true) => ((s - 5.0).max(0.0), e),
        ("cut.start", false) => (s + (len * 0.2).min(4.0), e),
        ("cut.end", true) => (s, e + 5.0),
        ("cut.end", false) => (s, e - (len * 0.2).min(4.0)),
        (_, true) => ((s - len * 0.2).max(0.0), e + len * 0.3),
        (_, false) => (s + len * 0.12, e - len * 0.23),
    };
    let last = cuts.len() - 1;
    // Never let a trim invert one of several cuts.
    if cuts[0]["end"].as_f64().is_some_and(|x| ns >= x - 0.5) || cuts[last]["start"].as_f64().is_some_and(|x| ne <= x + 0.5) {
        return String::new();
    }
    cuts[0]["start"] = json!(r2(ns));
    cuts[last]["end"] = json!(r2(ne));
    format!("Re-trimmed the clip {len:.0}s → {:.0}s", ne - ns)
}

static CLAUSE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[,.;!?\n]+|\b(?:and|but)\b").unwrap());
/// Only "the beat", because games are full of people who beat something.
static EDIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:captions?|subtitles?|text|fonts?|pauses?|silences?|music|bgm|songs?|sound|sfx|(?:the|this|that) beats?)\b").unwrap());

/// A critique of a finished clip without the parts about how it was edited. "The pauses are too
/// long" doesn't mean the clip is, and "the music is boring" says nothing about the moment.
fn about_the_moment(critique: &str) -> String {
    if !EDIT_RE.is_match(critique) {
        return critique.to_string();
    }
    CLAUSE_RE.split(critique).map(str::trim).filter(|c| !c.is_empty() && !EDIT_RE.is_match(c)).collect::<Vec<_>>().join(", ")
}

/// Trimming signals in a typed critique ("you cut off the punchline").
pub fn trim_signals(critique: &str) -> Vec<RuleSignal> {
    crate::taste::reasons_from_note(&about_the_moment(critique))
        .iter()
        .filter_map(|r| {
            Some(match r.as_str() {
                "too_long" => RuleSignal::new("cut.length", "decrease"),
                "too_short" => RuleSignal::new("cut.length", "increase"),
                "started_late" | "no_context" => RuleSignal::new("cut.start", "increase"),
                "started_early" => RuleSignal::new("cut.start", "decrease"),
                "cut_off" => RuleSignal::new("cut.end", "increase"),
                "ends_late" => RuleSignal::new("cut.end", "decrease"),
                _ => return None,
            })
        })
        .collect()
}

/// Every signal in a critique: how it's edited plus how it's trimmed.
fn all_signals(critique: &str) -> Vec<RuleSignal> {
    let mut s = classify_critique(critique);
    s.extend(trim_signals(critique));
    s
}

/// Patch for several signals, each one building on the last (two trims must both count).
fn patch_for_signals(plan: &Value, signals: &[RuleSignal]) -> (Map<String, Value>, Vec<String>) {
    let (mut cur, mut patch, mut notes) = (plan.clone(), Map::new(), Vec::new());
    for sig in signals {
        let (p, n) = patch_for_signal(&cur, sig);
        cur = deep_merge_patch(&cur, &Value::Object(p.clone()));
        patch.extend(p);
        if !n.is_empty() {
            notes.push(n);
        }
    }
    (patch, notes)
}

/// How far the one cut of a finished clip reaches past the suggested window: seconds more before
/// and after. `None` when that can't be said, because there are several cuts or they're elsewhere.
fn trim_of(plan: &Value, s: f64, e: f64) -> Option<(f64, f64)> {
    let [cut] = plan["cuts"].as_array()?.as_slice() else { return None };
    let (a, b) = (cut["start"].as_f64()?, cut["end"].as_f64()?);
    crate::taste::same_moment((s, e), (a, b)).then(|| (r2(s - a), r2(b - e)))
}

/// Pass feedback on a finished clip back to the taste brain, when the clip came from a stream.
fn teach_taste(clip: &ClipRecord, approved: bool, note: &str) {
    let src = &clip.plan["source_vod"];
    let (Some(vod_id), Some(s), Some(e)) = (src["vod_id"].as_str(), src["start"].as_f64(), src["end"].as_f64()) else {
        return;
    };
    let about = about_the_moment(note);
    let mut reasons = crate::taste::reasons_from_note(&about);
    let known = db::list_judgements(&clip.channel_slug).into_iter().find(|j| j.vod_id == vod_id && (j.start - s).abs() < 0.051 && (j.end - e).abs() < 0.051);
    let trashed = clip.status == "trashed";
    let good = if approved {
        true
    } else if reasons.is_empty() {
        // "Music too loud" is about the edit, and throwing away without a word can be tidying up.
        if !trashed || about.trim().is_empty() || !classify_critique(note).is_empty() {
            return;
        }
        false
    } else if reasons.iter().all(|r| crate::taste::is_trim_reason(r)) {
        // Asking for another cut of it means they want the moment.
        known.as_ref().map_or(!trashed, |k| k.good)
    } else {
        false
    };
    // The cut they said yes to shows exactly how they wanted it. When that can't be read off it,
    // what they asked for on the way there still counts. A length is about the clip as a whole: as
    // new edges it would cut the ending off clips that were never too long.
    let asked: Vec<String> = known.iter().flat_map(|k| k.reasons.iter().filter(|r| crate::taste::is_trim_reason(r)).cloned()).collect();
    let by_length = asked.iter().any(|r| r == "too_long" || r == "too_short");
    let shown = if approved && !by_length { trim_of(&clip.plan, s, e) } else { None };
    if approved {
        // Edges don't say that it has to make sense on its own.
        reasons.extend(asked.into_iter().filter(|r| shown.is_none() || r == "no_context"));
    }
    // Judging again replaces what was stored, and a trim made by hand has to outlive that.
    let by_hand = known.and_then(|j| j.fix);
    if let Ok(mut j) = crate::wall::judge(vod_id, s, e, good, &reasons, &about) {
        let fix = match shown {
            Some((lead, tail)) => (lead.abs() >= 1.0 || tail.abs() >= 1.0).then_some((lead, tail)),
            None => j.fix.or_else(|| crate::taste::keep_fix(by_hand, &j.reasons)),
        };
        if fix != j.fix {
            j.fix = fix;
            let _ = db::save_judgement(&j);
        }
    }
}

/// Deterministic local fallback editor: natural-language critique → plan patch.
pub fn heuristic_patch(plan: &Value, critique: &str) -> (Value, String) {
    let (patch, mut notes) = patch_for_signals(plan, &all_signals(critique));
    if notes.is_empty() {
        notes.push("Logged critique into channel Taste Vault".into());
    }
    (Value::Object(patch), notes.join("; "))
}

/// Structured signals implied by a plan change (so LLM patches also become vault rules).
pub fn signals_from_plan_diff(old: &Value, new: &Value) -> Vec<RuleSignal> {
    let mut out = Vec::new();
    let num_dir = |k: &str, invert: bool| -> Option<&'static str> {
        let (a, b) = (get_path(old, k).as_f64()?, get_path(new, k).as_f64()?);
        if (a - b).abs() < 1e-9 {
            return None;
        }
        Some(if (b > a) ^ invert { "increase" } else { "decrease" })
    };
    for (path, key, invert) in [
        ("bgm.volume", "bgm.volume", false),
        ("bgm.ducking.ratio", "bgm.ducking", false),
        ("silence_trim.min_silence_sec", "pacing.silence_trim", true),
        ("captions.font_size", "captions.size", false),
        ("captions.words_per_chunk", "captions.words_per_chunk", false),
        ("captions.safe_y_px", "captions.position", false),
        ("audio.target_lufs", "audio.loudness", false),
    ] {
        if let Some(d) = num_dir(path, invert) {
            out.push(RuleSignal::new(key, d));
        }
    }
    for (path, key) in [("sfx.hook.enabled", "sfx.hook"), ("captions.censor", "captions.censor"), ("captions.enabled", "captions.enabled")] {
        if let (Some(a), Some(b)) = (get_path(old, path).as_bool(), get_path(new, path).as_bool())
            && a != b {
                out.push(RuleSignal::new(key, if b { "enable" } else { "disable" }));
            }
    }
    if old["cuts"] != new["cuts"] && new["cuts"].is_array() {
        out.push(RuleSignal::new("edit.cuts", "set"));
    }
    if old["composition"] != new["composition"] && new["composition"].is_object() {
        out.push(RuleSignal::new("edit.crop", "set"));
    }
    out
}

/// Whether every part of a critique is something CutLoop can change by itself, so nothing is left for the
/// AI to read into it.
fn all_understood(critique: &str) -> bool {
    let mut parts = CLAUSE_RE.split(critique).map(str::trim).filter(|c| !c.is_empty()).peekable();
    parts.peek().is_some() && parts.all(|c| !all_signals(c).is_empty())
}

/// A patch without the entries that change nothing, or change a setting nobody named.
fn named_part(plan: &Value, patch: &Value, named: &[RuleSignal]) -> Value {
    let mut p = patch.as_object().cloned().unwrap_or_default();
    p.retain(|k, v| {
        let new = deep_merge_patch(plan, &json!({ k.as_str(): v }));
        let changed = signals_from_plan_diff(plan, &new);
        new != *plan && changed.iter().all(|s| s.key.starts_with("edit.") || named.iter().any(|n| n.key == s.key))
    });
    Value::Object(p)
}

/// Make sure a model patch actually moves in the direction the human asked for.
pub fn enforce_direction(plan: &Value, patch: &Value, signals: &[RuleSignal]) -> (Value, Vec<String>) {
    let merged = deep_merge_patch(plan, patch);
    let applied = signals_from_plan_diff(plan, &merged);
    let mut out = patch.as_object().cloned().unwrap_or_default();
    let mut fixes = Vec::new();
    for sig in signals {
        if applied.iter().any(|a| a == sig) {
            continue;
        }
        let (p, note) = patch_for_signal(plan, sig);
        if !p.is_empty() {
            for (k, v) in p {
                out.insert(k, v);
            }
            fixes.push(format!("direction guard: {note}"));
        }
    }
    (Value::Object(out), fixes)
}

async fn propose_patch(channel_slug: &str, plan: &Value, probes: &Value, critique: &str, use_teacher: bool) -> (Value, String, String, String) {
    let prof = load_channel_profile(channel_slug);
    let vault_ctx = get_compiled_context(channel_slug, critique);
    let (ep, is_teacher) = match (use_teacher, teacher_endpoint()) {
        (true, Some(t)) => (t, true),
        _ => (editor_endpoint(Some(&prof)), false),
    };
    let sys = "You are CutLoop's Video Edit Patch Director. Return STRICT JSON: {\"patch\":{\"dotted.plan.key\":new_value},\"reasoning\":\"...\"}. Use dotted plan keys. Change only what the critique asks for. Make decisive numeric adjustments matching the critique's direction exactly.";
    let user_msg = format!(
        "TASTE VAULT (active rules only):\n{vault_ctx}\n\nCURRENT PLAN:\n{}\n\nPROBES:\n{}\n\nCRITIQUE:\n{critique}",
        serde_json::to_string_pretty(plan).unwrap_or_default(),
        serde_json::to_string_pretty(probes).unwrap_or_default()
    );
    let msgs = json!([{"role": "system", "content": sys}, {"role": "user", "content": user_msg}]);
    let tags = json!({"channel": channel_slug, "role": if is_teacher { "teacher" } else { "student" }});
    let signals = classify_critique(critique);
    let trims = trim_signals(critique);
    match chat_json(msgs, &ep, 0.25, Some(tags)).await {
        Ok((mut parsed, _)) => {
            let mut patch = if parsed["patch"].is_object() { parsed["patch"].clone() } else { json!({}) };
            if all_understood(critique) {
                // A small model likes to throw in the music or the caption size as well.
                let asked = named_part(plan, &patch, &signals);
                if asked != patch {
                    parsed["reasoning"] = json!("Changed what was asked for");
                    patch = asked;
                }
            }
            let (mut patch, mut fixes) = enforce_direction(plan, &patch, &signals);
            if !trims.is_empty() {
                // Small local models invent timestamps; trims are always computed, never guessed.
                let (cut, notes) = patch_for_signals(plan, &trims);
                for (k, v) in cut {
                    patch[k] = v;
                }
                fixes.extend(notes);
            } else if let Some(m) = patch.as_object_mut() {
                // Only touch the cut itself when the person named a time.
                let timed = critique.chars().any(|c| c.is_ascii_digit());
                m.retain(|k, _| timed || (k != "cuts" && !k.starts_with("cuts.")));
            }
            if let Some(m) = patch.as_object_mut() {
                m.retain(|k, _| !k.starts_with("source_") && !k.starts_with("voice_line") && !k.starts_with("opener"));
            }
            let mut reason = parsed["reasoning"].as_str().unwrap_or("Applied model patch").to_string();
            if !fixes.is_empty() {
                reason.push_str(&format!(" ({})", fixes.join("; ")));
            }
            let lbl = format!("{}:{}:{}", if is_teacher { "teacher" } else { "student" }, ep.name, ep.model);
            (patch, reason, lbl, user_msg)
        }
        Err(err) => {
            let (patch, reason) = heuristic_patch(plan, critique);
            (patch, format!("{reason} (local heuristic fallback — {})", err.chars().take(120).collect::<String>()), "heuristic-fallback".into(), user_msg)
        }
    }
}

pub fn new_clip_id(channel_slug: &str) -> String {
    let prefix: String = slugify(channel_slug).chars().filter(|c| c.is_ascii_alphanumeric()).take(4).collect::<String>().to_uppercase();
    let prefix = if prefix.is_empty() { "CLIP".to_string() } else { prefix };
    format!("{prefix}-{}", Uuid::new_v4().simple().to_string()[..6].to_uppercase())
}

pub fn export_path(channel_slug: &str, clip_id: &str, version: i64) -> PathBuf {
    exports_dir().join(slugify(channel_slug)).join(format!("{clip_id}_v{version}.mp4"))
}

/// Folder holding the VL Eyes thumbnails of one rendered version.
pub fn eyes_dir(export: &Path) -> PathBuf {
    let stem = export.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "clip".into());
    export.with_file_name(format!("{stem}_eyes"))
}

/// Whether someone threw a clip away (or deleted it) while a change to it was waiting or running.
fn thrown_away(clip_id: &str) -> bool {
    db::get_clip(clip_id).is_none_or(|c| c.status == "trashed")
}

/// The end of a change that made no new version. Without a `clip`, nothing is saved over the old one.
fn left_alone(why: &str) -> Value {
    json!({"ok": true, "engine": "", "version_note": "", "summary": why})
}

const GONE: &str = "This clip was thrown away, so it wasn't changed";

/// Remove a render that nobody will see.
fn discard(out: &Path) {
    let _ = fs::remove_file(out);
    let _ = fs::remove_file(out.with_extension("ass"));
    let _ = fs::remove_dir_all(eyes_dir(out));
}

struct Inspected {
    report: RenderReport,
    probes: Value,
    vl: Value,
}

async fn render_probe_inspect(ctx: &JobCtx, plan: &Value, out: &Path, prof: &Value, rules: &str, focus: &str, eyes: bool) -> Result<Inspected, String> {
    let report = render_plan(plan, out, ctx).await?;
    ctx.progress(86.0, "Running 0-VRAM signal probes...");
    let o = out.to_path_buf();
    let probes = tokio::task::spawn_blocking(move || run_signal_probes(&o)).await.map_err(|e| e.to_string())?;
    ctx.progress(90.0, "Signal probes complete");
    let mut vl = if eyes {
        evaluate_video_with_eyes(out, &probes, rules, Some(prof), focus, EyesOptions { frames_dir: Some(eyes_dir(out)), words: &report.words, ctx }).await
    } else {
        json!({})
    };
    vl["render"] = report.to_json();
    // Which parts of the stream are in the clip, so a voice can follow its moment when they change.
    vl["render"]["kept"] = json!(report.segments);
    Ok(Inspected { report, probes, vl })
}

/// Which second of the stream plays `at` seconds into a clip made of these pieces.
fn in_stream(pieces: &[Segment], at: f64) -> Option<f64> {
    let mut before = 0.0;
    for p in pieces {
        if at < before + p.out_len() {
            return Some(p.src_start + (at - before).max(0.0) * p.speed);
        }
        before += p.out_len();
    }
    pieces.last().map(|p| p.src_end)
}

/// Where a second of the stream ends up in a clip made of these pieces. When it was cut out, that's
/// where the clip goes on after it. When it plays more than once, it's the time closest to `was`.
fn in_clip(pieces: &[Segment], t: f64, was: f64) -> f64 {
    let (mut before, mut next) = (0.0, (f64::MAX, f64::MAX));
    let mut hits: Vec<f64> = Vec::new();
    for p in pieces {
        if t >= p.src_start && t < p.src_end {
            hits.push(before + (t - p.src_start) / p.speed.max(0.01));
        }
        if p.src_start > t && p.src_start < next.0 {
            next = (p.src_start, before);
        }
        before += p.out_len();
    }
    hits.into_iter().min_by(|a, b| (a - was).abs().total_cmp(&(b - was).abs())).unwrap_or(next.1.min(before))
}

/// When the voice line starts in a clip made of these pieces. It stays on its moment, or as close to
/// it as there's still room for.
pub fn voice_start(plan: &Value, pieces: &[Segment]) -> Result<f64, String> {
    let v = &plan["voice_line"];
    let sec = v["duration_sec"].as_f64().unwrap_or(0.0);
    let total: f64 = pieces.iter().map(Segment::out_len).sum();
    // The same bit of slack as when a voice is added.
    if sec > total + 0.25 {
        return Err(format!("The voice takes {sec:.0} seconds to say, and the clip would be only {total:.0} long. Take the voice off or keep more of the clip."));
    }
    let was = v["at_sec"].as_f64().unwrap_or(0.0);
    let at = v["stream_sec"].as_f64().map_or(was, |t| in_clip(pieces, t, was)).max(0.0);
    Ok(if at + sec > total + 0.25 { (total - sec).max(0.0) } else { at })
}

/// Before a new version is made: note which moment of the stream the voice is on. Versions made
/// before the kept parts were saved leave it where it was in the clip.
fn hold_voice(plan: &mut Value, last: &Value) {
    let kept: Vec<Segment> = serde_json::from_value(last["render"]["kept"].clone()).unwrap_or_default();
    if let Some(t) = plan["voice_line"]["at_sec"].as_f64().and_then(|at| in_stream(&kept, at)) {
        plan["voice_line"]["stream_sec"] = json!(t);
    }
}

/// After it's made: save where the voice is in this version.
fn settle_voice(plan: &mut Value, pieces: &[Segment]) {
    if !plan["voice_line"].is_object() {
        return;
    }
    if let Ok(at) = voice_start(plan, pieces) {
        plan["voice_line"]["at_sec"] = json!(r2(at));
    }
    if let Some(v) = plan["voice_line"].as_object_mut() {
        v.remove("stream_sec");
    }
}

// ---------------------------------------------------------------------------
// Job: import + render v1
// ---------------------------------------------------------------------------

pub async fn job_import_render(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let cslug = slugify(payload["channel_slug"].as_str().unwrap_or("starter"));
    let clip_id = payload["clip_id"].as_str().map(String::from).unwrap_or_else(|| new_clip_id(&cslug));
    let title = payload["title"].as_str().unwrap_or("Imported Short").to_string();
    let pipeline = payload["pipeline"].as_str().unwrap_or("vod_clip").to_string();
    let layout = payload["layout_mode"].as_str().unwrap_or("full_action").to_string();
    let src = payload["source_path"].as_str().ok_or("source_path missing")?.to_string();
    if !Path::new(&src).is_file() {
        return Err(format!("Source file not found: {src}"));
    }
    ensure_channel_vault(&cslug, &cslug, "General", &pipeline, &[], &layout);
    let prof = load_channel_profile(&cslug);
    let mut plan = default_plan(&pipeline, &prof, &src, &title, &layout);
    let from_stream = payload["vod"]["vod_id"].as_str().and_then(db::get_vod);

    ctx.progress(3.0, "Probing source media...");
    let s2 = src.clone();
    let src_dur = tokio::task::spawn_blocking(move || crate::probes::media_duration(Path::new(&s2))).await.unwrap_or(0.0);
    if pipeline == "vod_clip" {
        if let Some(cuts) = payload["cuts"].as_array().filter(|c| !c.is_empty()) {
            plan["cuts"] = json!(cuts);
        } else {
            let dur = if src_dur > 0.0 { src_dur.clamp(1.0, 60.0) } else { 15.0 };
            plan["cuts"] = json!([{"start": 0.0, "end": dur, "speed": 1.0}]);
        }
    } else if src_dur > 0.0 {
        plan["beats"][0]["duration_sec"] = json!(src_dur.clamp(1.0, 180.0));
    }
    if pipeline == "vod_clip" && (from_stream.is_some() || matches!(layout.as_str(), "auto" | "fit")) {
        ctx.progress(5.0, "Looking for the streamer's face...");
        let cuts = plan["cuts"].as_array().cloned().unwrap_or_default();
        let start = cuts.iter().filter_map(|c| c["start"].as_f64()).fold(f64::MAX, f64::min);
        let end = cuts.iter().filter_map(|c| c["end"].as_f64()).fold(0.0, f64::max);
        let cam = serde_json::from_value(payload["cam"].clone()).ok();
        plan["composition"] = crate::facecam::shape_clip(Path::new(&src), start.min(end), end, &layout, cam, from_stream.as_ref()).await;
    }
    if let Some(src_info) = payload["vod"].as_object() {
        plan["source_vod"] = Value::Object(src_info.clone());
    }

    let out = export_path(&cslug, &clip_id, 1);
    let rules = get_compiled_context(&cslug, "");
    let eyes = payload["eyes"].as_bool().unwrap_or(true);
    let ins = render_probe_inspect(ctx, &plan, &out, &prof, &rules, "", eyes).await?;

    let saved = db::upsert_clip(&ClipRecord {
        id: clip_id.clone(),
        channel_slug: cslug.clone(),
        pipeline,
        title,
        status: "pending".into(),
        version: 1,
        source_path: src,
        export_path: out.to_string_lossy().to_string(),
        plan,
        probes: ins.probes,
        vl_report: ins.vl,
        reject_count: 0,
        created_at: 0.0,
        updated_at: 0.0,
    })?;
    db::record_version(&saved, "v1 import", "render")?;
    crate::events::publish("clip", json!({"clip_id": clip_id, "channel_slug": cslug, "version": 1, "action": "rendered"}));
    Ok(json!({
        "clip": saved,
        "version_note": "v1 import",
        "engine": "render",
        "summary": format!("Rendered {clip_id} v1 ({:.1}s, {} segment(s))", ins.report.duration_sec, ins.report.segments.len())
    }))
}

// ---------------------------------------------------------------------------
// Inline verdicts (fast) + critique job (slow)
// ---------------------------------------------------------------------------

pub fn apply_verdict(clip_id: &str, verdict: &str, critique: &str) -> Result<Value, String> {
    let clip = db::get_clip(clip_id).ok_or_else(|| format!("Clip {clip_id} not found"))?;
    let cslug = clip.channel_slug.clone();
    log_critic_label(&cslug, clip_id, &clip.probes, verdict, critique);
    let mut updated = clip.clone();
    match verdict {
        "APPROVE" => updated.status = "approved".into(),
        "TRASH" => {
            updated.status = "trashed".into();
            updated.reject_count += 1;
            // Without a reason there's nothing to learn from.
            if !critique.trim().is_empty() {
                let _ = write_note(
                    &cslug,
                    "mistakes",
                    &format!("trashed-{clip_id}"),
                    &format!("Trashed Clip — {clip_id}"),
                    &format!("- **Why trashed:** {critique}\n- Linked to [[RULES_COMPILED]] so future scouts avoid similar clips."),
                    &["trashed".into(), "mistake".into(), cslug.clone()],
                );
                let _ = consolidate_channel_rules(&cslug);
            }
        }
        other => return Err(format!("Verdict {other} must go through the critique job")),
    }
    let saved = db::upsert_clip(&updated)?;
    teach_taste(&saved, verdict == "APPROVE", critique);
    db::log_feedback(&FeedbackEvent {
        clip_id,
        channel_slug: &cslug,
        verdict,
        critique: if critique.is_empty() && verdict == "APPROVE" { "Approved" } else { critique },
        actor: "human",
        prev_plan: &clip.plan,
        new_plan: &clip.plan,
        distilled_by: "",
    });
    crate::events::publish("clip", json!({"clip_id": clip_id, "channel_slug": cslug, "action": verdict.to_lowercase()}));
    Ok(json!({"ok": true, "clip": saved, "learned": verdict == "APPROVE" || !critique.trim().is_empty()}))
}

pub async fn job_critique(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let clip_id = payload["clip_id"].as_str().ok_or("clip_id missing")?;
    let critique = payload["critique"].as_str().unwrap_or("").trim().to_string();
    let verdict = payload["verdict"].as_str().unwrap_or("RE_EDIT").to_string();
    let force_teacher = payload["force_teacher"].as_bool().unwrap_or(false);
    let clip = db::get_clip(clip_id).ok_or_else(|| format!("Clip {clip_id} not found"))?;
    if clip.status == "trashed" {
        return Ok(left_alone(GONE));
    }
    let cslug = clip.channel_slug.clone();
    let prof = load_channel_profile(&cslug);
    log_critic_label(&cslug, clip_id, &clip.probes, &verdict, &critique);

    let next_reject = clip.reject_count + 1;
    let escalate = prof["learning"]["escalate_to_teacher_on_reject"].as_bool().unwrap_or(true);
    let use_teacher = force_teacher || (next_reject >= 2 && escalate && teacher_endpoint().is_some());

    ctx.progress(4.0, if use_teacher { "Frontier Teacher drafting a patch..." } else { "Local Student drafting a patch..." });
    let (patch, mut reasoning, engine_lbl, prompt_used) = propose_patch(&cslug, &clip.plan, &clip.probes, &critique, use_teacher).await;
    let mut new_plan = deep_merge_patch(&clip.plan, &patch);
    // What the person asked for, before any automatic retries change things they never mentioned.
    let asked_plan = new_plan.clone();
    hold_voice(&mut new_plan, &clip.vl_report);
    ctx.progress(10.0, &format!("Patch: {}", reasoning.chars().take(120).collect::<String>()));

    if clip.source_path.is_empty() || !Path::new(&clip.source_path).exists() {
        return Err("Clip source media is missing — cannot re-render".into());
    }
    let new_ver = clip.version + 1;
    let out = export_path(&cslug, clip_id, new_ver);
    let rules = get_compiled_context(&cslug, &critique);
    let mut ins = render_probe_inspect(ctx, &new_plan, &out, &prof, &rules, &critique, true).await?;

    // Free local auto-retry loop driven by VL Eyes defects
    let max_auto = prof["learning"]["auto_retry_limit"].as_u64().unwrap_or(2).min(5) as usize;
    for attempt in 0..max_auto {
        if ins.vl["verdict"] == "APPROVE" || thrown_away(clip_id) {
            break;
        }
        let defects = ins.vl["defects"].as_array().cloned().unwrap_or_default();
        if defects.is_empty() {
            break;
        }
        let dtext: String = defects.iter().filter_map(|d| d["issue"].as_str()).collect::<Vec<_>>().join("; ");
        ctx.step(&format!("VL Eyes auto-retry {}: {}", attempt + 1, dtext.chars().take(100).collect::<String>()));
        let (ap, ar, _, _) = propose_patch(&cslug, &new_plan, &ins.probes, &dtext, false).await;
        if ap.as_object().map(|m| m.is_empty()).unwrap_or(true) {
            break;
        }
        new_plan = deep_merge_patch(&new_plan, &ap);
        ins = render_probe_inspect(ctx, &new_plan, &out, &prof, &rules, &critique, true).await?;
        reasoning.push_str(&format!(" | Auto-retry {}: {ar}", attempt + 1));
    }
    if thrown_away(clip_id) {
        discard(&out);
        return Ok(left_alone(GONE));
    }
    settle_voice(&mut new_plan, &ins.report.segments);

    log_dpo_pair(&cslug, &prompt_used, &new_plan, &clip.plan, &critique, &engine_lbl);

    // Structured Taste Vault rule with contradiction resolution. Only what the person's own words
    // named goes on to other clips; the AI's extras and the retries stay with this one.
    let signals = classify_critique(&critique);
    let named = named_part(&clip.plan, &patch, &signals);
    let fix = if named == patch { format!("- **Winning Fix ({engine_lbl}):** {reasoning}\n") } else { String::new() };
    let carried = carry_to_profile(&cslug, &clip.plan, &asked_plan, &signals);
    teach_taste(&clip, false, &critique);
    let actor = if engine_lbl.starts_with("teacher") { "teacher" } else { "human" };
    let ts_slug = Utc::now().format("%Y%m%d-%H%M%S");
    let rule = record_learned_rule(
        &cslug,
        &NewRule {
            subfolder: "mistakes",
            note_slug: &format!("fix-{clip_id}-{ts_slug}"),
            title: &format!("Learned Fix — {clip_id}"),
            body: &format!(
                "- **Critique:** {critique}\n{fix}- **Patch:** `{}`\n- Linked to [[RULES_COMPILED]] and [[core_rules]].",
                serde_json::to_string(&named).unwrap_or_default()
            ),
            tags: &["mistake".into(), "learned-fix".into(), cslug.clone()],
            signals: &signals,
            actor,
        },
    )
    .ok();
    let _ = consolidate_channel_rules(&cslug);

    db::log_feedback(&FeedbackEvent {
        clip_id,
        channel_slug: &cslug,
        verdict: &verdict,
        critique: &critique,
        actor: "human",
        prev_plan: &clip.plan,
        new_plan: &new_plan,
        distilled_by: &engine_lbl,
    });
    let saved = db::upsert_clip(&ClipRecord {
        status: "pending".into(),
        version: new_ver,
        export_path: out.to_string_lossy().to_string(),
        plan: new_plan,
        probes: ins.probes,
        vl_report: ins.vl,
        reject_count: next_reject,
        updated_at: 0.0,
        ..clip.clone()
    })?;
    let note = format!("critique: {}", critique.chars().take(80).collect::<String>());
    db::record_version(&saved, &note, &engine_lbl)?;
    crate::events::publish("clip", json!({"clip_id": clip_id, "channel_slug": cslug, "version": new_ver, "action": "rendered"}));
    Ok(json!({
        "ok": true,
        "clip": saved,
        "patch": patch,
        "reasoning": reasoning,
        "engine": engine_lbl,
        "escalated_to_teacher": use_teacher,
        "carried_over": carried,
        "rule": rule,
        "version_note": note,
        "summary": format!("v{new_ver}: {}", reasoning.chars().take(140).collect::<String>())
    }))
}

// ---------------------------------------------------------------------------
// Job: manual gold-standard edit from the timeline / crop editor
// ---------------------------------------------------------------------------

/// Overlay only safe, editable keys from a UI-submitted plan (never arbitrary file paths).
pub fn sanitize_manual_plan(old: &Value, submitted: &Value, channel: &str) -> Value {
    let mut plan = old.clone();
    for key in ["cuts", "composition", "silence_trim", "captions"] {
        if submitted[key].is_array() || submitted[key].is_object() {
            plan[key] = submitted[key].clone();
        }
    }
    if let Some(cuts) = plan["cuts"].as_array_mut() {
        for c in cuts.iter_mut() {
            let s = c["start"].as_f64().unwrap_or(0.0).max(0.0);
            let e = c["end"].as_f64().unwrap_or(s + 1.0).max(s + 0.1);
            c["start"] = json!(r2(s));
            c["end"] = json!(r2(e));
            c["speed"] = json!(c["speed"].as_f64().unwrap_or(1.0).clamp(0.5, 2.0));
        }
    }
    if let Some(v) = submitted["audio"]["target_lufs"].as_f64() {
        plan["audio"]["target_lufs"] = json!(v.clamp(-24.0, -8.0));
    }
    if submitted["bgm"].is_object() {
        let b = &submitted["bgm"];
        if let Some(v) = b["volume"].as_f64() {
            plan["bgm"]["volume"] = json!(v.clamp(0.0, 1.5));
        }
        if b["ducking"].is_object() {
            plan["bgm"]["ducking"] = b["ducking"].clone();
        }
        if let Some(track) = b["track"].as_str() {
            match resolve_asset(Some(channel), "bgm", track) {
                Some(p) => {
                    plan["bgm"]["track"] = json!(track);
                    plan["bgm"]["path"] = json!(p.to_string_lossy());
                }
                None if track.is_empty() => {
                    plan["bgm"]["track"] = json!("");
                    plan["bgm"]["path"] = json!("");
                }
                None => {}
            }
        }
        if let Some(en) = b["enabled"].as_bool() {
            plan["bgm"]["enabled"] = json!(en && !plan["bgm"]["path"].as_str().unwrap_or("").is_empty());
        }
    }
    for slot in ["hook", "transitions"] {
        let s = &submitted["sfx"][slot];
        if !s.is_object() {
            continue;
        }
        if let Some(file) = s["file"].as_str() {
            let resolved = resolve_asset(Some(channel), "sfx", file).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            plan["sfx"][slot]["file"] = json!(file);
            plan["sfx"][slot]["path"] = json!(resolved);
        }
        if let Some(g) = s["gain_db"].as_f64() {
            plan["sfx"][slot]["gain_db"] = json!(g.clamp(-30.0, 12.0));
        }
        if let Some(en) = s["enabled"].as_bool() {
            plan["sfx"][slot]["enabled"] = json!(en && !plan["sfx"][slot]["path"].as_str().unwrap_or("").is_empty());
        }
    }
    plan
}

pub async fn job_manual_edit(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let clip_id = payload["clip_id"].as_str().ok_or("clip_id missing")?;
    // The same clip made again, for when something outside the plan went wrong the first time.
    let redo = payload["redo"].as_bool().unwrap_or(false);
    let note_txt = payload["note"].as_str().unwrap_or(if redo { "Made again" } else { "Manual edit" }).trim().to_string();
    let clip = db::get_clip(clip_id).ok_or_else(|| format!("Clip {clip_id} not found"))?;
    if clip.status == "trashed" {
        return Ok(left_alone(GONE));
    }
    let cslug = clip.channel_slug.clone();
    let prof = load_channel_profile(&cslug);
    // A voice line, opening words or a look belong to this one clip; there's no editing taste to learn.
    let extra = ["voice_line", "opener", "captions", "composition", "words", "extras"].into_iter().find_map(|k| payload.get(k).map(|v| (k, v)));
    let mut new_plan = if let Some((k, line)) = extra {
        let mut p = clip.plan.clone();
        p[k] = line.clone();
        // A new shape is for the whole clip, so what the Studio set on single cuts goes.
        if k == "composition"
            && let Some(cuts) = p.get_mut("cuts").and_then(Value::as_array_mut)
        {
            for c in cuts.iter_mut().filter_map(Value::as_object_mut) {
                for own in ["layout_mode", "facecam_crop", "gameplay_crop", "fit_crop", "focus_x"] {
                    c.remove(own);
                }
            }
        }
        p
    } else if redo {
        clip.plan.clone()
    } else {
        sanitize_manual_plan(&clip.plan, &payload["plan"], &cslug)
    };
    if new_plan == clip.plan && !redo {
        return Ok(left_alone("Nothing needed changing"));
    }
    let light = extra.is_some() || redo;
    hold_voice(&mut new_plan, &clip.vl_report);
    let new_ver = clip.version + 1;
    let out = export_path(&cslug, clip_id, new_ver);
    let rules = get_compiled_context(&cslug, &note_txt);
    // New words or a new look don't need a second opinion from the vision model, which is slow and fills the graphics card.
    let mut ins = render_probe_inspect(ctx, &new_plan, &out, &prof, &rules, &note_txt, !light).await?;
    if thrown_away(clip_id) {
        discard(&out);
        return Ok(left_alone(GONE));
    }
    settle_voice(&mut new_plan, &ins.report.segments);
    if light {
        let render = ins.vl["render"].take();
        ins.vl = clip.vl_report.clone();
        ins.vl["render"] = render;
    }

    let prompt = format!(
        "TASTE VAULT:\n{}\n\nCURRENT PLAN:\n{}\n\nCRITIQUE:\n{note_txt}",
        get_compiled_context(&cslug, &note_txt),
        serde_json::to_string_pretty(&clip.plan).unwrap_or_default()
    );
    let mut rule = None;
    if !light {
    log_dpo_pair(&cslug, &prompt, &new_plan, &clip.plan, &note_txt, "human-gold");
    log_critic_label(&cslug, clip_id, &clip.probes, "MANUAL_EDIT", &note_txt);
    let signals = signals_from_plan_diff(&clip.plan, &new_plan);
    carry_to_profile(&cslug, &clip.plan, &new_plan, &signals);
    rule = record_learned_rule(
        &cslug,
        &NewRule {
            subfolder: "patterns",
            note_slug: &format!("gold-{clip_id}-{}", Utc::now().format("%Y%m%d-%H%M%S")),
            title: &format!("Gold Manual Edit — {clip_id}"),
            body: &format!(
                "- **Human gold-standard edit:** {note_txt}\n- **Changed:** {}\n- Logged as a `chosen` DPO example. Linked to [[RULES_COMPILED]].",
                signals.iter().map(|s| format!("{} {}", s.key, s.arrow())).collect::<Vec<_>>().join(", ")
            ),
            tags: &["gold".into(), "manual-edit".into(), cslug.clone()],
            signals: &signals,
            actor: "human-gold",
        },
    )
    .ok();
    let _ = consolidate_channel_rules(&cslug);
    db::log_feedback(&FeedbackEvent {
        clip_id,
        channel_slug: &cslug,
        verdict: "MANUAL_EDIT",
        critique: &note_txt,
        actor: "human",
        prev_plan: &clip.plan,
        new_plan: &new_plan,
        distilled_by: "human-gold",
    });
    }
    let saved = db::upsert_clip(&ClipRecord {
        status: "pending".into(),
        version: new_ver,
        export_path: out.to_string_lossy().to_string(),
        plan: new_plan,
        probes: ins.probes,
        vl_report: ins.vl,
        updated_at: 0.0,
        ..clip.clone()
    })?;
    db::record_version(&saved, &format!("manual: {note_txt}"), "human-gold")?;
    crate::events::publish("clip", json!({"clip_id": clip_id, "channel_slug": cslug, "version": new_ver, "action": "rendered"}));
    Ok(json!({"ok": true, "clip": saved, "rule": rule, "engine": "human-gold", "version_note": format!("manual: {note_txt}"), "summary": format!("Gold manual edit rendered as v{new_ver}")}))
}

// ---------------------------------------------------------------------------
// Job: reference Short style cloner
// ---------------------------------------------------------------------------

async fn ytdlp_download(ctx: &JobCtx, url: &str, out_mp4: &Path, pct_from: f64, pct_to: f64) -> Result<(), String> {
    let mut child = crate::util::tokio_cmd("yt-dlp")
        .args(["--newline", "--no-playlist", "-f", "bestvideo[height<=1080][ext=mp4]+bestaudio[ext=m4a]/best[ext=mp4]/best", "--merge-output-format", "mp4", "-o"])
        .arg(out_mp4)
        .arg("--")
        .arg(crate::util::validate_remote_media_url(url)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("yt-dlp not found on PATH: {e}"))?;
    let stdout = child.stdout.take().ok_or("no yt-dlp stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(p) = parse_ytdlp_progress(&line) {
            ctx.progress(pct_from + (pct_to - pct_from) * p / 100.0, &format!("Downloading {p:.0}%"));
        }
    }
    let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
    if !out.status.success() || !out_mp4.exists() {
        return Err(format!("yt-dlp download failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(400).collect::<String>()));
    }
    Ok(())
}

pub async fn job_reference_clone(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let cslug = slugify(payload["channel_slug"].as_str().unwrap_or(""));
    let url = payload["url"].as_str().unwrap_or("").trim().to_string();
    let label = payload["label"].as_str().unwrap_or("").trim().to_string();
    let apply = payload["apply_to_profile"].as_bool().unwrap_or(true);
    ensure_channel_vault(&cslug, &cslug, "General", "vod_clip", &[], "full_action");

    let target = match payload["path"].as_str().filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            if url.is_empty() {
                return Err("Provide either a video file or a Short URL.".into());
            }
            let rdir = uploads_dir().join("references").join(&cslug);
            fs::create_dir_all(&rdir).map_err(|e| e.to_string())?;
            let out = rdir.join(format!("ref_{}.mp4", &Uuid::new_v4().simple().to_string()[..8]));
            crate::installer::ready_for_link(ctx, &url).await;
            ytdlp_download(ctx, &url, &out, 2.0, 40.0).await?;
            out
        }
    };
    if !target.is_file() {
        return Err(format!("Reference video not found: {}", target.display()));
    }
    ctx.progress(45.0, "Probing reference Short...");
    let t2 = target.clone();
    let probes = tokio::task::spawn_blocking(move || run_signal_probes(&t2)).await.map_err(|e| e.to_string())?;
    let mut prof = load_channel_profile(&cslug);
    let vl_style = evaluate_video_with_eyes(
        &target,
        &probes,
        "Reverse-engineer this Reference Short's editing style, layout, hook, captions, and pacing.",
        Some(&prof),
        "Identify layout mode, 0-3s hook style, caption speed/style, and pacing rhythm.",
        EyesOptions { frames_dir: Some(eyes_dir(&target)), words: &[], ctx },
    )
    .await;

    if apply {
        let dur = probes["video"]["duration_sec"].as_f64().unwrap_or(40.0);
        let cuts_pm = probes["pacing"]["cuts_per_min"].as_f64().unwrap_or(18.0);
        let loud = probes["audio"]["integrated_lufs"].as_f64().or(probes["audio"]["mean_volume_db"].as_f64()).unwrap_or(-14.0);
        for k in ["audio", "pacing"] {
            if !prof[k].is_object() {
                prof[k] = json!({});
            }
        }
        prof["audio"]["target_lufs"] = json!((loud.clamp(-18.0, -11.0) * 10.0).round() / 10.0);
        prof["pacing"]["target_cuts_per_min"] = json!((cuts_pm.clamp(6.0, 45.0) * 10.0).round() / 10.0);
        prof["pacing"]["target_runtime_sec"] = json!([(dur * 0.75).max(15.0) as i64, (dur * 1.25).min(180.0) as i64]);
        save_channel_profile(&cslug, &prof)?;
    }
    let ref_name = if label.is_empty() { target.file_stem().unwrap_or_default().to_string_lossy().to_string() } else { label };
    let body = format!(
        "- **Style DNA:** Runtime `{}s` · Cut cadence `{} cuts/min` · Loudness `{} LUFS` · Sharpness `{}`\n\
         - **Source:** `{}`\n\
         - **VL Visual Analysis:** {}\n\
         - Linked to [[RULES_COMPILED]] and [[core_rules]].\n\n\
         ## Extracted Probe Telemetry\n```json\n{}\n```",
        probes["video"]["duration_sec"],
        probes["pacing"]["cuts_per_min"],
        probes["audio"]["integrated_lufs"],
        probes["video"]["sharpness_score"],
        if url.is_empty() { target.file_name().unwrap_or_default().to_string_lossy().to_string() } else { url.clone() },
        vl_style["summary"].as_str().unwrap_or("Analyzed via Signal Probes"),
        serde_json::to_string_pretty(&probes).unwrap_or_default()
    );
    let note = write_note(&cslug, "references", &format!("ref-{ref_name}"), &format!("Reference Short — {ref_name}"), &body, &["reference-short".into(), "style-dna".into(), cslug.clone()])?;
    let _ = consolidate_channel_rules(&cslug);
    Ok(json!({
        "ok": true,
        "note_path": note.to_string_lossy(),
        "probes": probes,
        "vl_style": vl_style,
        "updated_profile": prof,
        "engine": vl_style["engine"],
        "summary": format!("Reference Short '{ref_name}' cloned into the {cslug} Taste Vault")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_patch_dotted_and_nested() {
        let plan = json!({"bgm": {"volume": 0.3, "enabled": true}, "cuts": [1]});
        let out = deep_merge_patch(&plan, &json!({"bgm.volume": 0.1, "audio": {"target_lufs": -13}, "new.deep.key": 1, "cuts": [2]}));
        assert_eq!(out["bgm"]["volume"], 0.1);
        assert_eq!(out["bgm"]["enabled"], true);
        assert_eq!(out["audio"]["target_lufs"], -13);
        assert_eq!(out["new"]["deep"]["key"], 1);
        assert_eq!(out["cuts"], json!([2]));
        assert_eq!(deep_merge_patch(&json!([1, 2]), &json!({"a": 1}))["a"], 1, "non-object plan never panics");
        assert_eq!(deep_merge_patch(&plan, &json!({"..": 5})), plan, "empty dotted segments ignored");
    }

    #[test]
    fn heuristic_patch_respects_direction() {
        let plan = json!({"bgm": {"volume": 0.30}, "silence_trim": {"min_silence_sec": 0.40}});
        let (down, _) = heuristic_patch(&plan, "music is too loud");
        assert!(down["bgm.volume"].as_f64().unwrap() < 0.30);
        let (up, note) = heuristic_patch(&plan, "actually make the music slightly louder");
        assert!(up["bgm.volume"].as_f64().unwrap() > 0.30, "louder must raise volume: {note}");
        let (tight, _) = heuristic_patch(&plan, "pacing is too slow");
        assert_eq!(tight["silence_trim.min_silence_sec"], 0.28);
        let (none, note) = heuristic_patch(&plan, "love it");
        assert!(none.as_object().unwrap().is_empty());
        assert!(note.contains("Logged"));
    }

    #[test]
    fn plan_diff_signals() {
        let old = json!({"bgm": {"volume": 0.3}, "silence_trim": {"min_silence_sec": 0.4}, "sfx": {"hook": {"enabled": false}}, "cuts": [{"start": 0}]});
        let new = json!({"bgm": {"volume": 0.2}, "silence_trim": {"min_silence_sec": 0.25}, "sfx": {"hook": {"enabled": true}}, "cuts": [{"start": 1}]});
        let s = signals_from_plan_diff(&old, &new);
        assert!(s.contains(&RuleSignal::new("bgm.volume", "decrease")));
        assert!(s.contains(&RuleSignal::new("pacing.silence_trim", "increase")), "smaller min silence = tighter pacing");
        assert!(s.contains(&RuleSignal::new("sfx.hook", "enable")));
        assert!(s.contains(&RuleSignal::new("edit.cuts", "set")));
    }

    #[test]
    fn direction_guard_overrides_wrong_model_patch() {
        let plan = json!({"bgm": {"volume": 0.3}});
        let wrong = json!({"bgm.volume": 0.1});
        let (fixed, fixes) = enforce_direction(&plan, &wrong, &[RuleSignal::new("bgm.volume", "increase")]);
        assert!(fixed["bgm.volume"].as_f64().unwrap() > 0.3);
        assert_eq!(fixes.len(), 1);
        let right = json!({"bgm.volume": 0.5});
        let (kept, none) = enforce_direction(&plan, &right, &[RuleSignal::new("bgm.volume", "increase")]);
        assert_eq!(kept["bgm.volume"], 0.5);
        assert!(none.is_empty());
    }

    #[test]
    fn extras_nobody_named_are_spotted() {
        let plan = json!({"bgm": {"volume": 0.3}, "captions": {"font_size": 90, "color": "white"}});
        let ai = json!({"bgm.volume": 0.1, "captions.font_size": 120, "captions.color": "white", "cuts": [{"start": 1.0, "end": 2.0}]});
        assert_eq!(named_part(&plan, &ai, &[RuleSignal::new("captions.size", "increase")]), json!({"captions.font_size": 120, "cuts": [{"start": 1.0, "end": 2.0}]}));
        assert!(all_understood("the music is too loud and you cut off the ending"));
        for more in ["", "make it pop", "the captions are too small and make them yellow", "the captions stay up too long", "the music starts too late", "it isn't funny"] {
            assert!(!all_understood(more), "{more:?} still needs the AI");
        }
    }

    #[test]
    fn manual_plan_sanitizer_blocks_paths() {
        let old = json!({"source_path": "/safe/src.mp4", "bgm": {"path": "", "volume": 0.3}, "cuts": [{"start": 0, "end": 5}]});
        let sub = json!({"source_path": "/etc/passwd", "cuts": [{"start": -3, "end": 2, "speed": 9}], "bgm": {"volume": 7.0, "path": "/etc/shadow"}, "audio": {"target_lufs": 0}});
        let p = sanitize_manual_plan(&old, &sub, "ch");
        assert_eq!(p["source_path"], "/safe/src.mp4");
        assert_eq!(p["bgm"]["path"], "");
        assert_eq!(p["bgm"]["volume"], 1.5);
        assert_eq!(p["cuts"][0]["start"], 0.0);
        assert_eq!(p["cuts"][0]["speed"], 2.0);
        assert_eq!(p["audio"]["target_lufs"], -8.0);
    }

    #[test]
    fn complaints_about_the_edit_leave_the_moment_alone() {
        for say in ["the pauses are too long", "captions stay on screen too long", "The music is boring", "the beat is lame"] {
            assert!(trim_signals(say).is_empty(), "{say}");
            assert!(crate::taste::reasons_from_note(&about_the_moment(say)).is_empty(), "{say}");
        }
        // Only that part of what was said is skipped.
        assert_eq!(trim_signals("the music is boring and it started too late"), vec![RuleSignal::new("cut.start", "increase")]);
        assert_eq!(trim_signals("Too long. Captions are fine"), vec![RuleSignal::new("cut.length", "decrease")]);
        assert_eq!(trim_signals("you cut off before he beat the boss"), vec![RuleSignal::new("cut.end", "increase")]);
        let plan = json!({"cuts": [{"start": 10.0, "end": 40.0}], "silence_trim": {"min_silence_sec": 0.4}});
        let (p, _) = heuristic_patch(&plan, "the pauses are too long");
        assert!(p["cuts"].is_null() && p["silence_trim.min_silence_sec"].as_f64().unwrap() < 0.4, "{p}");
    }

    #[test]
    fn a_voice_follows_its_moment() {
        let s = |a: f64, b: f64| Segment { src_start: a, src_end: b, speed: 1.0 };
        let (old, new) = (json!({"render": {"kept": [s(100.0, 130.0)]}}), [s(100.0, 110.0), s(116.0, 130.0)]);
        let moved = |at: f64, last: &Value, pieces: &[Segment]| {
            let mut p = json!({"voice_line": {"at_sec": at, "duration_sec": 3.0}});
            hold_voice(&mut p, last);
            settle_voice(&mut p, pieces);
            assert!(p["voice_line"]["stream_sec"].is_null());
            p["voice_line"]["at_sec"].as_f64().unwrap()
        };
        assert_eq!(moved(26.0, &old, &new), 20.0);
        assert_eq!(moved(5.0, &old, &new), 5.0);
        assert_eq!(moved(12.0, &old, &new), 10.0, "its moment was cut, so it goes where the clip carries on");
        assert_eq!(moved(26.0, &old, &[s(100.0, 128.0)]), 25.0, "no room for all of it any more");
        assert_eq!(moved(26.0, &json!({}), &new), 21.0, "a version from before this still keeps its voice");
        assert_eq!(moved(7.5, &old, &[s(100.0, 130.0)]), 7.5);
        assert!(voice_start(&json!({"voice_line": {"at_sec": 0.0, "duration_sec": 3.0}}), &[s(0.0, 2.0)]).unwrap_err().contains("Take the voice off"));
        let mut none = json!({"cuts": []});
        hold_voice(&mut none, &old);
        settle_voice(&mut none, &new);
        assert_eq!(none, json!({"cuts": []}));
    }

    #[test]
    fn ids_and_paths() {
        let id = new_clip_id("How Cars Work");
        assert!(id.starts_with("HOWC-") && id.len() == 11);
        assert!(new_clip_id("!!!").starts_with("CHAN-"), "slugify fallback 'channel'");
        let e = PathBuf::from("/x/AB-1_v2.mp4");
        assert_eq!(eyes_dir(&e), PathBuf::from("/x/AB-1_v2_eyes"));
    }
}
