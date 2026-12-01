use crate::config::{exports_dir, uploads_dir};
use crate::db::{self, ClipRecord};
use crate::probes::run_signal_probes;
use crate::renderer::render_plan;
use crate::router::{chat_json, editor_endpoint, evaluate_video_with_eyes, teacher_endpoint};
use crate::vault::{
    channel_dir, consolidate_channel_rules, ensure_channel_vault, get_compiled_context,
    load_channel_profile, save_channel_profile, slugify, write_note,
};
use chrono::Utc;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

fn append_jsonl(path: &Path, obj: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", serde_json::to_string(obj).unwrap_or_default());
    }
}

pub fn log_dpo_pair(
    channel_slug: &str,
    prompt: &str,
    chosen: &Value,
    rejected: &Value,
    critique: &str,
    distilled_by: &str,
) {
    let ds = channel_dir(channel_slug).join("datasets");
    let now = Utc::now().to_rfc3339();
    append_jsonl(
        &ds.join("editor_dpo.jsonl"),
        &json!({
            "timestamp": now,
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
    let ds = channel_dir(channel_slug).join("datasets");
    append_jsonl(
        &ds.join("critic_sft.jsonl"),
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
    let mut files = serde_json::Map::new();
    let mut recent_dpo: Vec<Value> = Vec::new();

    for name in ["editor_dpo.jsonl", "critic_sft.jsonl", "openpipe_sft.jsonl"] {
        let p = ds.join(name);
        let lines: Vec<String> = fs::read_to_string(&p)
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect())
            .unwrap_or_default();
        if name == "editor_dpo.jsonl" {
            recent_dpo = lines
                .iter()
                .rev()
                .take(10)
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .collect();
        }
        files.insert(name.into(), json!({"count": lines.len(), "path": p.to_string_lossy()}));
    }

    json!({
        "channel": cslug,
        "files": files,
        "recent_dpo": recent_dpo,
        "train_command": format!("python training/unsloth_dpo.py --channel {cslug} --base-model unsloth/Qwen3-14B-unsloth-bnb-4bit --export-gguf")
    })
}

pub fn deep_merge_patch(plan: &Value, patch: &Value) -> Value {
    let mut out = plan.clone();
    let Some(map) = patch.as_object() else {
        return out;
    };
    for (k, v) in map {
        if k.contains('.') {
            let parts: Vec<&str> = k.split('.').collect();
            let mut cur = &mut out;
            for p in &parts[..parts.len() - 1] {
                if !cur.get(*p).map(|x| x.is_object()).unwrap_or(false) {
                    cur[*p] = json!({});
                }
                cur = &mut cur[*p];
            }
            cur[*parts.last().unwrap()] = v.clone();
        } else if v.is_object() && out.get(k).map(|x| x.is_object()).unwrap_or(false) {
            out[k] = deep_merge_patch(&out[k], v);
        } else {
            out[k] = v.clone();
        }
    }
    out
}

fn heuristic_patch(plan: &Value, critique: &str) -> (Value, String) {
    let low = critique.to_lowercase();
    let mut patch = serde_json::Map::new();
    let mut notes = Vec::new();
    let cur_bgm = plan["bgm"]["volume"].as_f64().unwrap_or(0.30);
    let cur_sil = plan["silence_trim"]["min_silence_sec"].as_f64().unwrap_or(0.40);

    if ["music", "bgm", "loud", "quieter", "quiet"].iter().any(|w| low.contains(w)) {
        let nb = ((cur_bgm * 0.55).max(0.05) * 100.0).round() / 100.0;
        patch.insert("bgm.volume".into(), json!(nb));
        notes.push(format!("Lowered BGM volume {cur_bgm} -> {nb}"));
    }
    if ["slow", "pacing", "empty", "dead air", "boring", "faster"].iter().any(|w| low.contains(w)) {
        let ns = ((cur_sil - 0.12).max(0.18) * 100.0).round() / 100.0;
        patch.insert("silence_trim.min_silence_sec".into(), json!(ns));
        notes.push(format!("Tightened silence trim {cur_sil}s -> {ns}s"));
    }
    if ["blurry", "quality", "low res", "clips look bad"].iter().any(|w| low.contains(w)) {
        patch.insert("visual.min_height".into(), json!(1080));
        patch.insert("visual.min_sharpness".into(), json!(60));
        notes.push("Raised visual quality gate to 1080p + sharpness >= 60".into());
    }
    if notes.is_empty() {
        notes.push("Logged critique into channel Taste Vault".into());
    }
    (Value::Object(patch), notes.join("; "))
}

async fn propose_patch(
    channel_slug: &str,
    plan: &Value,
    probes: &Value,
    critique: &str,
    use_teacher: bool,
) -> (Value, String, String, String) {
    let prof = load_channel_profile(channel_slug);
    let vault_ctx = get_compiled_context(channel_slug, critique);
    let (ep, is_teacher) = if use_teacher {
        match teacher_endpoint() {
            Some(t) => (t, true),
            None => (editor_endpoint(Some(&prof)), false),
        }
    } else {
        (editor_endpoint(Some(&prof)), false)
    };

    let sys = "You are CutLoop's Video Edit Patch Director. Return STRICT JSON: {\"patch\":{\"bgm.volume\":0.18},\"reasoning\":\"...\"}. Make decisive numeric adjustments matching the critique.";
    let user_msg = format!(
        "TASTE VAULT:\n{vault_ctx}\n\nCURRENT PLAN:\n{}\n\nPROBES:\n{}\n\nCRITIQUE:\n{critique}",
        serde_json::to_string_pretty(plan).unwrap_or_default(),
        serde_json::to_string_pretty(probes).unwrap_or_default()
    );
    let msgs = json!([
        {"role": "system", "content": sys},
        {"role": "user", "content": user_msg}
    ]);
    let tags = json!({"channel": channel_slug, "role": if is_teacher { "teacher" } else { "student" }});

    match chat_json(msgs, &ep, 0.25, Some(tags)).await {
        Ok((parsed, _)) => {
            let patch = if parsed["patch"].is_object() { parsed["patch"].clone() } else { json!({}) };
            let reason = parsed["reasoning"].as_str().unwrap_or("Applied model patch").to_string();
            let lbl = format!("{}:{}:{}", if is_teacher { "teacher" } else { "student" }, ep.name, ep.model);
            (patch, reason, lbl, user_msg)
        }
        Err(err) => {
            let (patch, reason) = heuristic_patch(plan, critique);
            (patch, format!("{reason} (local heuristic fallback — {err})"), "heuristic-fallback".into(), user_msg)
        }
    }
}

pub async fn learn_from_reference_short(
    channel_slug: &str,
    video_path: Option<PathBuf>,
    url: &str,
    label: &str,
    apply_to_profile: bool,
) -> Result<Value, String> {
    let cslug = slugify(channel_slug);
    ensure_channel_vault(&cslug, &cslug, "General", "vod_clip", &[], "full_action");

    let target_mp4 = match video_path {
        Some(p) => p,
        None => {
            if url.trim().is_empty() {
                return Err("Provide either a video file or a Short URL.".into());
            }
            let rdir = uploads_dir().join("references").join(&cslug);
            let _ = fs::create_dir_all(&rdir);
            let out_mp4 = rdir.join(format!("ref_{}.mp4", &Uuid::new_v4().simple().to_string()[..8]));
            let res = Command::new("yt-dlp")
                .args([
                    "-f", "bestvideo[height<=1080][ext=mp4]+bestaudio[ext=m4a]/best[ext=mp4]/best",
                    "--merge-output-format", "mp4",
                    "-o", &out_mp4.to_string_lossy(),
                    url,
                ])
                .output()
                .map_err(|e| format!("yt-dlp not found or failed: {e}"))?;
            if !res.status.success() || !out_mp4.exists() {
                return Err(format!("yt-dlp download failed: {}", String::from_utf8_lossy(&res.stderr)));
            }
            out_mp4
        }
    };

    let probes = run_signal_probes(&target_mp4);
    let mut prof = load_channel_profile(&cslug);
    let vl_style = evaluate_video_with_eyes(
        &target_mp4,
        &probes,
        "Reverse-engineer this Reference Short's editing style, layout, hook, captions, and pacing.",
        Some(&prof),
        "Identify layout mode, 0-3s hook style, caption speed, and pacing rhythm.",
    )
    .await;

    if apply_to_profile {
        let dur = probes["video"]["duration_sec"].as_f64().unwrap_or(40.0);
        let cuts_pm = probes["pacing"]["cuts_per_min"].as_f64().unwrap_or(18.0);
        let mean_db = probes["audio"]["mean_volume_db"].as_f64().unwrap_or(-14.0);
        if !prof["audio"].is_object() { prof["audio"] = json!({}); }
        if !prof["pacing"].is_object() { prof["pacing"] = json!({}); }
        prof["audio"]["target_lufs"] = json!((mean_db.clamp(-18.0, -11.0) * 10.0).round() / 10.0);
        prof["pacing"]["target_cuts_per_min"] = json!((cuts_pm.clamp(6.0, 45.0) * 10.0).round() / 10.0);
        prof["pacing"]["target_runtime_sec"] = json!([(dur * 0.75).max(15.0) as i64, (dur * 1.25).min(180.0) as i64]);
        let _ = save_channel_profile(&cslug, &prof);
    }

    let ref_name = if label.trim().is_empty() {
        target_mp4.file_stem().unwrap_or_default().to_string_lossy().to_string()
    } else {
        label.trim().to_string()
    };

    let body = format!(
        "- **Style DNA:** Runtime `{}s` · Cut cadence `{} cuts/min` · Mean audio `{} dB` · Sharpness `{}`\n\
         - **Source:** `{}`\n\
         - **VL Visual Analysis:** {}\n\
         - Linked to [[RULES_COMPILED]] and [[core_rules]].\n\n\
         ## Extracted Probe Telemetry\n```json\n{}\n```",
        probes["video"]["duration_sec"],
        probes["pacing"]["cuts_per_min"],
        probes["audio"]["mean_volume_db"],
        probes["video"]["sharpness_score"],
        if url.is_empty() { target_mp4.file_name().unwrap_or_default().to_string_lossy().to_string() } else { url.to_string() },
        vl_style["summary"].as_str().unwrap_or("Analyzed via Signal Probes"),
        serde_json::to_string_pretty(&probes).unwrap_or_default()
    );

    let note = write_note(
        &cslug,
        "references",
        &format!("ref-{ref_name}"),
        &format!("Reference Short — {ref_name}"),
        &body,
        &["reference-short".into(), "style-dna".into(), cslug.clone()],
    )?;
    let _ = consolidate_channel_rules(&cslug);

    Ok(json!({
        "ok": true,
        "note_path": note.to_string_lossy(),
        "probes": probes,
        "vl_style": vl_style,
        "updated_profile": prof
    }))
}

pub async fn handle_critique(
    clip_id: &str,
    verdict: &str,
    critique: &str,
    force_teacher: bool,
) -> Result<Value, String> {
    let clip = db::get_clip(clip_id).ok_or_else(|| format!("Clip {clip_id} not found"))?;
    let cslug = clip.channel_slug.clone();
    let prof = load_channel_profile(&cslug);

    log_critic_label(&cslug, clip_id, &clip.probes, verdict, critique);

    if verdict == "APPROVE" {
        let mut updated = clip.clone();
        updated.status = "approved".into();
        let saved = db::upsert_clip(&updated)?;
        db::log_feedback(clip_id, &cslug, "APPROVE", if critique.is_empty() { "Approved" } else { critique }, "human", &clip.plan, &clip.plan, "");
        return Ok(json!({"ok": true, "clip": saved, "learned": true}));
    }

    if verdict == "TRASH" {
        let mut updated = clip.clone();
        updated.status = "trashed".into();
        updated.reject_count += 1;
        let saved = db::upsert_clip(&updated)?;
        let _ = write_note(
            &cslug,
            "mistakes",
            &format!("trashed-{clip_id}"),
            &format!("Trashed Clip — {clip_id}"),
            &format!("- **Why trashed:** {critique}\n- Linked to [[RULES_COMPILED]] so future scouts avoid similar clips."),
            &["trashed".into(), "mistake".into(), cslug.clone()],
        );
        let _ = consolidate_channel_rules(&cslug);
        db::log_feedback(clip_id, &cslug, "TRASH", critique, "human", &clip.plan, &clip.plan, "");
        return Ok(json!({"ok": true, "clip": saved, "learned": true}));
    }

    let next_reject = clip.reject_count + 1;
    let escalate = prof["learning"]["escalate_to_teacher_on_reject"].as_bool().unwrap_or(true);
    let use_teacher = force_teacher || (next_reject >= 2 && escalate && teacher_endpoint().is_some());

    let (patch, mut reasoning, engine_lbl, prompt_used) =
        propose_patch(&cslug, &clip.plan, &clip.probes, critique, use_teacher).await;
    let mut new_plan = deep_merge_patch(&clip.plan, &patch);
    let new_ver = clip.version + 1;

    let out_mp4 = exports_dir().join(&cslug).join(format!("{clip_id}_v{new_ver}.mp4"));
    let mut new_export = clip.export_path.clone();
    let mut new_probes = clip.probes.clone();
    let mut vl_report = clip.vl_report.clone();

    if !clip.source_path.is_empty() && Path::new(&clip.source_path).exists() {
        render_plan(&new_plan, &out_mp4)?;
        new_export = out_mp4.to_string_lossy().to_string();
        new_probes = run_signal_probes(&out_mp4);

        // Local VL Eyes auto-check + up to 2x free local auto-retry loop
        let max_auto = prof["learning"]["auto_retry_limit"].as_u64().unwrap_or(2) as usize;
        let rules_txt = get_compiled_context(&cslug, critique);
        vl_report = evaluate_video_with_eyes(&out_mp4, &new_probes, &rules_txt, Some(&prof), critique).await;
        for attempt in 0..max_auto {
            if vl_report["verdict"] == "APPROVE" {
                break;
            }
            let defects = vl_report["defects"].as_array().cloned().unwrap_or_default();
            if defects.is_empty() {
                break;
            }
            let dtext: String = defects
                .iter()
                .filter_map(|d| d["issue"].as_str())
                .collect::<Vec<_>>()
                .join("; ");
            let (ap, ar, _, _) = propose_patch(&cslug, &new_plan, &new_probes, &dtext, false).await;
            if ap.as_object().map(|m| m.is_empty()).unwrap_or(true) {
                break;
            }
            new_plan = deep_merge_patch(&new_plan, &ap);
            render_plan(&new_plan, &out_mp4)?;
            new_probes = run_signal_probes(&out_mp4);
            vl_report = evaluate_video_with_eyes(&out_mp4, &new_probes, &rules_txt, Some(&prof), critique).await;
            reasoning.push_str(&format!(" | Auto-retry {}: {ar}", attempt + 1));
        }
    }

    log_dpo_pair(&cslug, &prompt_used, &new_plan, &clip.plan, critique, &engine_lbl);

    let ts_slug = Utc::now().format("%Y%m%d-%H%M%S");
    let _ = write_note(
        &cslug,
        "mistakes",
        &format!("fix-{clip_id}-{ts_slug}"),
        &format!("Learned Fix — {clip_id}"),
        &format!(
            "- **Critique:** {critique}\n- **Winning Fix ({engine_lbl}):** {reasoning}\n- **Patch:** `{}`\n- Linked to [[RULES_COMPILED]] and [[core_rules]].",
            serde_json::to_string(&patch).unwrap_or_default()
        ),
        &["mistake".into(), "learned-fix".into(), cslug.clone()],
    );
    let _ = consolidate_channel_rules(&cslug);

    db::log_feedback(clip_id, &cslug, verdict, critique, "human", &clip.plan, &new_plan, &engine_lbl);
    let saved = db::upsert_clip(&ClipRecord {
        id: clip.id.clone(),
        channel_slug: cslug,
        pipeline: clip.pipeline.clone(),
        title: clip.title.clone(),
        status: "pending".into(),
        version: new_ver,
        source_path: clip.source_path.clone(),
        export_path: new_export,
        plan: new_plan,
        probes: new_probes,
        vl_report,
        reject_count: next_reject,
        created_at: clip.created_at,
        updated_at: 0.0,
    })?;

    Ok(json!({
        "ok": true,
        "clip": saved,
        "patch": patch,
        "reasoning": reasoning,
        "engine": engine_lbl,
        "escalated_to_teacher": use_teacher
    }))
}
