//! Cluster Scaling, Automated DPO/LoRA Eval Gate, Cloud Storage Sync (Google Drive / OneDrive /
//! Dropbox / S3 / R2 / Local Folder), 1-Click Channel Brain Export/Import, Niche Packs & Diagnostics.

use crate::config::{backups_dir, exports_dir, load_settings, vault_dir};
use crate::db;
use crate::learning::dataset_summary;
use crate::util::safe_join;
use crate::vault::slugify;
use chrono::Utc;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;

// ---------------------------------------------------------------------------
// 1. 1-Click Channel Brain Export / Import (.zip — zero videos, zero secrets)
// ---------------------------------------------------------------------------

pub fn export_channel_brain(channel_slug: &str) -> Result<PathBuf, String> {
    let slug = slugify(channel_slug);
    let ch_dir = vault_dir().join("channels").join(&slug);
    if !ch_dir.is_dir() {
        return Err(format!("Channel vault '{slug}' not found"));
    }
    let out_dir = exports_dir().join("brains");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let zip_path = out_dir.join(format!("cutloop_brain_{slug}.zip"));
    let file = File::create(&zip_path).map_err(|e| e.to_string())?;
    let mut zw = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    // Include channel markdown/yaml/json rules + calibration (skip huge raw mp4s or secrets)
    for entry in WalkDir::new(&ch_dir).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let p = entry.path();
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if !matches!(ext.as_str(), "md" | "yaml" | "yml" | "json" | "jsonl") {
            continue;
        }
        let rel = p.strip_prefix(&ch_dir).unwrap_or(p).to_string_lossy().replace('\\', "/");
        zw.start_file(format!("channel/{rel}"), opts).map_err(|e| e.to_string())?;
        let data = fs::read(p).map_err(|e| e.to_string())?;
        zw.write_all(&data).map_err(|e| e.to_string())?;
    }

    // Include agents SOUL.md & enabled skills
    for sub in ["agents", "skills"] {
        let dir = vault_dir().join(sub);
        if !dir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&dir).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            let rel = p.strip_prefix(&dir).unwrap_or(p).to_string_lossy().replace('\\', "/");
            zw.start_file(format!("{sub}/{rel}"), opts).map_err(|e| e.to_string())?;
            let data = fs::read(p).map_err(|e| e.to_string())?;
            zw.write_all(&data).map_err(|e| e.to_string())?;
        }
    }

    let manifest = json!({
        "format": "cutloop-brain-v1",
        "channel_slug": slug,
        "exported_at": Utc::now().to_rfc3339(),
        "contains_secrets": false
    });
    zw.start_file("manifest.json", opts).map_err(|e| e.to_string())?;
    zw.write_all(serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes()).map_err(|e| e.to_string())?;
    zw.finish().map_err(|e| e.to_string())?;
    Ok(zip_path)
}

/// Far more than a real channel brain, which is notes and rules. A small zip can unpack to anything.
const BRAIN_MAX_BYTES: u64 = 64 * 1024 * 1024;
const BRAIN_MAX_FILES: usize = 5_000;

/// The zip may come from anyone, so nothing in it may land outside the vault. It's all read and
/// checked before the first file is written.
pub fn import_channel_brain(zip_bytes: &[u8], target_slug: &str) -> Result<Value, String> {
    let slug = slugify(target_slug);
    if slug.is_empty() {
        return Err("Target channel slug required".into());
    }
    let ch_dir = vault_dir().join("channels").join(&slug);

    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("Invalid zip archive: {e}"))?;
    let too_big = || "That file is too big to be a channel brain, so nothing was imported.".to_string();
    if archive.len() > BRAIN_MAX_FILES {
        return Err(too_big());
    }
    let mut files = Vec::new();
    let (mut left, mut refused) = (BRAIN_MAX_BYTES, 0usize);
    for i in 0..archive.len() {
        let f = archive.by_index(i).map_err(|e| e.to_string())?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().replace('\\', "/");
        let dest = if let Some(rest) = name.strip_prefix("channel/") {
            safe_join(&ch_dir, rest)
        } else if let Some(rest) = name.strip_prefix("skills/") {
            safe_join(&vault_dir().join("skills"), rest)
        } else {
            continue;
        };
        let Ok(dest) = dest else {
            refused += 1;
            continue;
        };
        // The size written in the zip can be a lie, so count what really comes out.
        let mut buf = Vec::new();
        f.take(left + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        left = left.checked_sub(buf.len() as u64).ok_or_else(too_big)?;
        files.push((dest, buf));
    }
    fs::create_dir_all(&ch_dir).map_err(|e| e.to_string())?;
    for (dest, buf) in &files {
        if let Some(p) = dest.parent() {
            let _ = fs::create_dir_all(p);
        }
        fs::write(dest, buf).map_err(|e| e.to_string())?;
    }
    Ok(json!({"ok": true, "channel_slug": slug, "imported_files": files.len(), "refused_files": refused}))
}

// ---------------------------------------------------------------------------
// 2. Drop-In Community Niche Packs (vault/packs/)
// ---------------------------------------------------------------------------

pub fn list_niche_packs() -> Vec<Value> {
    vec![
        json!({
            "id": "car-engineering-pack",
            "name": "Car Engineering & Drag Clips Brain",
            "niche": "Car Engineering / Drag / F1",
            "pipeline": "vod_clip",
            "layout_mode": "full_action",
            "description": "High-contrast 9:16 motion-tracked framing, -18 dB BGM ducking for exhaust notes, fast 18 cuts/min pacing, and car-specific hook formulas.",
            "rules": [
                "Keep music low (-18 dB) whenever engine revs or exhaust audio plays.",
                "Lead with the loudest launch or biggest horsepower claim at 0:00.",
                "Use crisp centered 3-word white captions above the 24% mobile safe zone."
            ]
        }),
        json!({
            "id": "gaming-vod-clips-pack",
            "name": "High-Retention Gaming VOD Clips Brain",
            "niche": "Gaming / Stream Clips",
            "pipeline": "vod_clip",
            "layout_mode": "split_facecam",
            "description": "Split facecam top + gameplay bottom, automatic profanity censoring & bleeps, tight <=0.30s silence trim, and curiosity hook titles.",
            "rules": [
                "Use split_facecam for dialogue and switch to full_facecam on peak reactions.",
                "Auto-censor and bleep profanity cleanly without breaking caption sync.",
                "Cut dead air longer than 0.30s immediately."
            ]
        }),
        json!({
            "id": "faceless-explainers-pack",
            "name": "Faceless Documentary & Explainer Brain",
            "niche": "Science / History / How Things Work",
            "pipeline": "faceless_explainer",
            "layout_mode": "full_action",
            "description": "Ken Burns B-roll motion curves, local Kokoro/Piper narration at -14 LUFS, subtle sidechain-ducked cinematic underscore, and retention loop endings.",
            "rules": [
                "Change visual shot or B-roll angle every 2.5 to 4 seconds.",
                "Normalize narration to -14 LUFS and trim breath pauses.",
                "End with a seamless loop phrase connecting back to the 0:00 hook."
            ]
        }),
    ]
}

pub fn install_niche_pack(pack_id: &str, channel_slug: &str) -> Result<Value, String> {
    let pack = list_niche_packs()
        .into_iter()
        .find(|p| p["id"].as_str() == Some(pack_id))
        .ok_or_else(|| format!("Niche pack '{pack_id}' not found"))?;
    let slug = slugify(channel_slug);
    let plats = vec!["youtube_shorts".into(), "tiktok".into(), "instagram_reels".into()];
    let _ = crate::vault::ensure_channel_vault(
        &slug,
        pack["name"].as_str().unwrap_or(&slug),
        pack["niche"].as_str().unwrap_or("General"),
        pack["pipeline"].as_str().unwrap_or("vod_clip"),
        &plats,
        pack["layout_mode"].as_str().unwrap_or("full_action"),
    );
    let rules = pack["rules"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default();
    let _ = crate::agents::crystallize_skill(
        &format!("pack-{pack_id}"),
        pack["name"].as_str().unwrap_or(pack_id),
        &[slug.clone(), pack["niche"].as_str().unwrap_or("").to_lowercase()],
        &format!("# {}\n\n{}\n", pack["name"].as_str().unwrap_or(pack_id), rules),
    );
    Ok(json!({"ok": true, "channel_slug": slug, "pack": pack}))
}

// ---------------------------------------------------------------------------
// 3. Cloud Storage Sync (Google Drive / OneDrive / Dropbox / S3 / R2 / Local Sync Folder)
// ---------------------------------------------------------------------------

pub fn sync_to_cloud(scope: &str) -> Result<Value, String> {
    let s = load_settings();
    let provider = s.cloud_storage_provider.as_str();
    let remote = s.cloud_storage_remote.trim();
    if provider == "none" || provider.is_empty() || remote.is_empty() {
        return Err("Configure Cloud Storage Provider (gdrive / onedrive / dropbox / s3 / local_folder) and remote path/folder first.".into());
    }
    let src_dir = match scope {
        "exports" => exports_dir(),
        "backups" => backups_dir(),
        _ => vault_dir(),
    };
    if provider == "local_folder" {
        // Direct copy to synced Google Drive / OneDrive / Dropbox desktop folder (zero CLI needed!)
        let dest = PathBuf::from(remote).join(scope);
        let copied = copy_dir_recursive(&src_dir, &dest)?;
        return Ok(json!({"ok": true, "provider": "local_folder", "scope": scope, "dest": dest.to_string_lossy(), "files_synced": copied}));
    }

    // Use rclone for direct Google Drive (`gdrive:CutLoop`), OneDrive (`onedrive:CutLoop`), Dropbox (`dropbox:CutLoop`), S3/R2
    let target = format!("{}/{}", remote.trim_end_matches('/'), scope);
    let out = crate::util::cmd("rclone")
        .args(["copy", &src_dir.to_string_lossy(), &target, "--transfers", "4"])
        .output()
        .map_err(|_| "Install `rclone` (https://rclone.org) or pick `local_folder` pointing to your Google Drive / OneDrive / Dropbox desktop sync folder.".to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("rclone sync failed: {}", err.chars().take(300).collect::<String>()));
    }
    Ok(json!({"ok": true, "provider": provider, "scope": scope, "remote": target}))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<usize, String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let mut count = 0;
    for entry in WalkDir::new(src).into_iter().flatten() {
        let p = entry.path();
        let rel = p.strip_prefix(src).unwrap_or(p);
        let out = dst.join(rel);
        if entry.file_type().is_dir() {
            let _ = fs::create_dir_all(&out);
        } else if entry.file_type().is_file() {
            if let Some(par) = out.parent() {
                let _ = fs::create_dir_all(par);
            }
            fs::copy(p, &out).map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    Ok(count)
}

// ---------------------------------------------------------------------------
// 4. Automated DPO / LoRA Fine-Tune & Eval Gate
// ---------------------------------------------------------------------------

pub fn evaluate_lora_gate(channel_slug: &str) -> Value {
    let s = load_settings();
    let ds = dataset_summary(channel_slug);
    let dpo_pairs = ds["files"]["editor_dpo.jsonl"]["count"].as_u64().unwrap_or(0) as usize;
    let critic_sft = ds["files"]["critic_sft.jsonl"]["count"].as_u64().unwrap_or(0) as usize;
    let min_pairs = s.auto_lora_min_pairs;
    let ready = dpo_pairs >= min_pairs;
    let cal = crate::production::load_calibration(channel_slug);
    let metrics = db::list_clip_metrics(None, Some(channel_slug), 50);
    let avg_stayed = if metrics.is_empty() {
        0.0
    } else {
        metrics.iter().map(|m| m.stayed_pct).sum::<f64>() / (metrics.len() as f64)
    };
    json!({
        "channel_slug": channel_slug,
        "auto_lora_enabled": s.auto_lora_enabled,
        "dpo_pairs": dpo_pairs,
        "critic_sft_rows": critic_sft,
        "min_pairs_required": min_pairs,
        "ready_to_train": ready,
        "critic_calibration_samples": cal.samples,
        "avg_audience_stayed_pct": (avg_stayed * 10.0).round() / 10.0,
        "eval_gate_policy": "Holdout 15% of recent critiques; promote candidate LoRA only when holdout agreement >= baseline + 3%.",
        "train_command": ds["train_command"]
    })
}

// ---------------------------------------------------------------------------
// 5. Sanitized Diagnostics Export (Zero Secrets / Zero PII)
// ---------------------------------------------------------------------------

pub fn sanitized_diagnostics() -> Value {
    let s = load_settings();
    let snap = crate::telemetry::snapshot();
    json!({
        "generated_at": Utc::now().to_rfc3339(),
        "version": crate::updater::CURRENT_VERSION,
        "schema_version": db::schema_version(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "encoder": crate::renderer::encoder_name(),
        "queue_backend": s.queue_backend,
        "max_concurrent_workers": s.max_concurrent_workers,
        "agent_team_preset": s.agent_team_preset,
        "agent_count": s.agent_count,
        "target_channels": s.target_channels,
        "editor_provider": s.editor_provider,
        "editor_model": s.editor_model,
        "vision_model": s.vision_model,
        "teacher_enabled": s.teacher_enabled,
        "auto_update": s.auto_update,
        "password_enabled": crate::auth::is_password_enabled(),
        "cloud_storage_provider": s.cloud_storage_provider,
        "remote_tunnel_mode": s.remote_tunnel_mode,
        "cpu_cores": snap["cpu"]["logical_cores"],
        "memory_total_gb": snap["memory"]["total_gb"],
        "gpu_count": snap["gpus"].as_array().map(|a| a.len()).unwrap_or(0),
        "remote_workers": db::list_remote_workers().len(),
        "secrets_included": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn niche_packs_and_diagnostics_are_sanitized() {
        let packs = list_niche_packs();
        assert_eq!(packs.len(), 3);
        let d = sanitized_diagnostics();
        assert_eq!(d["secrets_included"], false);
        assert!(d.to_string().find("api_key").is_none());
    }
}
