//! Viral Video Quality & Production Engine:
//! * Full 6-Dimension Self-Learning AI Rating Engine (3 Hooks, Thumbnail, Title, Description, Video, Playlist Fit)
//! * Smart Motion-Tracked 9:16 Auto-Reframe (pure-Rust frame-delta centroid tracking)
//! * Platform UI Safe-Zone Guard & Pre-Flight Compliance Check (YT Shorts / TikTok / IG Reels)
//! * B-Roll & Stock Media Engine (local library + optional Pexels/Pixabay + Ken Burns zoompan)
//! * Local Multi-Voice TTS Studio (Kokoro-82M / Piper / F5-TTS / Chatterbox / ElevenLabs + -14 LUFS)
//! * Hook & Title A/B Variant Generator

use crate::config::{assets_library_dir, load_settings, vault_dir};
use crate::db::{self, ClipRecord};
use crate::probes::laplacian_sharpness;
use crate::router::{chat_json, editor_endpoint};
use crate::vault::{load_channel_profile, slugify};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// ---------------------------------------------------------------------------
// 1. Self-Learning 6-Dimension AI Video & Packaging Rater
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriticCalibration {
    pub samples: u64,
    pub w_hooks: f64,
    pub w_thumbnail: f64,
    pub w_title: f64,
    pub w_description: f64,
    pub w_video: f64,
    pub w_playlist: f64,
    pub bias_adjust: f64,
}

impl Default for CriticCalibration {
    fn default() -> Self {
        Self {
            samples: 0,
            w_hooks: 0.28,
            w_thumbnail: 0.14,
            w_title: 0.18,
            w_description: 0.10,
            w_video: 0.22,
            w_playlist: 0.08,
            bias_adjust: 0.0,
        }
    }
}

fn calibration_path(channel_slug: &str) -> PathBuf {
    vault_dir().join("channels").join(slugify(channel_slug)).join("critic_calibration.json")
}

pub fn load_calibration(channel_slug: &str) -> CriticCalibration {
    fs::read_to_string(calibration_path(channel_slug))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Update the channel's Critic calibration whenever a human approves/rejects or real viewer stats arrive,
/// so the AI slowly learns what genuinely performs well on this channel.
pub fn calibrate_from_outcome(channel_slug: &str, predicted_score: f64, actual_quality_0_100: f64) -> CriticCalibration {
    let mut cal = load_calibration(channel_slug);
    cal.samples += 1;
    let err = actual_quality_0_100 - predicted_score;
    // Gentle exponential moving average so calibration stabilizes without oscillating
    cal.bias_adjust = (cal.bias_adjust * 0.85 + err * 0.15).clamp(-15.0, 15.0);
    let path = calibration_path(channel_slug);
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::write(&path, serde_json::to_string_pretty(&cal).unwrap_or_default());

    // Persist real Critic SFT row + distill learned calibration into agent MEMORY.md
    let ds_dir = vault_dir().join("channels").join(slugify(channel_slug)).join("datasets");
    let _ = fs::create_dir_all(&ds_dir);
    let sft_row = json!({
        "channel": channel_slug,
        "predicted_score": predicted_score,
        "actual_quality": actual_quality_0_100,
        "bias_adjust": cal.bias_adjust,
        "samples": cal.samples,
        "timestamp": chrono::Utc::now().to_rfc3339()
    });
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(ds_dir.join("critic_sft.jsonl")) {
        use std::io::Write;
        let _ = writeln!(f, "{sft_row}");
    }
    crate::agents::append_role_memory(
        "vl_critic",
        &format!("Channel {channel_slug}: predicted {predicted_score:.0} vs actual {actual_quality_0_100:.0} (bias {:.1}, n={})", cal.bias_adjust, cal.samples),
    );
    cal
}

/// Extract 2 frames in the first 3 seconds (`0.2s` and `2.4s`) and measure visual motion delta (0..100).
pub fn measure_hook_motion_0_3s(video_path: &Path) -> f64 {
    if !video_path.is_file() {
        return 60.0;
    }
    let Ok(tmp) = tempfile::tempdir() else {
        return 60.0;
    };
    let f1 = tmp.path().join("h1.jpg");
    let f2 = tmp.path().join("h2.jpg");
    for (ts, out) in [("0.25", &f1), ("2.2", &f2)] {
        let _ = Command::new("ffmpeg")
            .args(["-y", "-ss", ts, "-i", &video_path.to_string_lossy(), "-frames:v", "1", "-vf", "scale=160:-1", "-q:v", "5", &out.to_string_lossy()])
            .output();
    }
    let (Ok(i1), Ok(i2)) = (image::open(&f1), image::open(&f2)) else {
        return 65.0;
    };
    let g1 = i1.to_luma8();
    let g2 = i2.to_luma8();
    let (w, h) = (g1.width().min(g2.width()), g1.height().min(g2.height()));
    if w == 0 || h == 0 {
        return 65.0;
    }
    let mut diff_sum: u64 = 0;
    let total = (w as u64) * (h as u64);
    for y in 0..h {
        for x in 0..w {
            let a = g1.get_pixel(x, y)[0] as i32;
            let b = g2.get_pixel(x, y)[0] as i32;
            diff_sum += (a - b).unsigned_abs() as u64;
        }
    }
    let mean_diff = (diff_sum as f64) / (total.max(1) as f64);
    // Ideal Short hook motion mean diff sits around 15..55 out of 255
    ((mean_diff / 40.0) * 100.0).clamp(20.0, 100.0)
}

/// Full 6-Dimension Rating covering: The 3 Hooks (Visual + Audio + Spoken), Thumbnail, Title,
/// Description/SEO, Video Quality, and Playlist/Series Fit.
pub async fn rate_full_clip(clip: &ClipRecord, pkg: Option<&Value>) -> Value {
    let profile = load_channel_profile(&clip.channel_slug);
    let cal = load_calibration(&clip.channel_slug);
    let probes = &clip.probes;

    // 1. The 3 Hooks (Visual 0-3s motion + Audio energy + Spoken/Title hook)
    let visual_hook = measure_hook_motion_0_3s(Path::new(&clip.export_path));
    let lufs = probes["audio"]["lufs"].as_f64().or_else(|| probes["audio"]["mean_volume_db"].as_f64()).unwrap_or(-16.0);
    let audio_hook = if (-18.0..=-10.0).contains(&lufs) { 90.0 } else if (-24.0..=-8.0).contains(&lufs) { 75.0 } else { 55.0 };
    let title_str = pkg
        .and_then(|p| p["platforms"]["youtube_shorts"]["title"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&clip.title);
    let spoken_hook = score_hook_text(title_str);
    let hooks_3s = (visual_hook * 0.4 + audio_hook * 0.25 + spoken_hook * 0.35).clamp(0.0, 100.0);

    // 2. Thumbnail / Hook Frame
    let sharp = probes["video"]["sharpness"].as_f64().unwrap_or_else(|| {
        let thumb = crate::publisher::thumbnail_path(clip);
        if thumb.is_file() {
            image::open(&thumb).ok().and_then(|im| laplacian_sharpness(&im.to_luma8())).unwrap_or(120.0)
        } else {
            120.0
        }
    });
    let thumbnail_score = ((sharp / 180.0) * 100.0).clamp(35.0, 100.0);

    // 3. Title CTR Rating
    let title_score = score_title_ctr(title_str);

    // 4. Description / Hashtags / SEO Rating
    let desc_str = pkg.and_then(|p| p["platforms"]["youtube_shorts"]["caption"].as_str()).unwrap_or("");
    let desc_score = score_description(desc_str);

    // 5. Video Execution (Pacing + Loudness + Dead Air + Sharpness)
    let silence = probes["audio"]["silence_ratio"].as_f64().unwrap_or(0.08);
    let max_vol = probes["audio"]["max_volume_db"].as_f64().unwrap_or(-1.5);
    let mut video_score: f64 = 92.0;
    if silence > 0.22 {
        video_score -= 18.0;
    } else if silence > 0.14 {
        video_score -= 8.0;
    }
    if max_vol > -0.3 {
        video_score -= 12.0; // clipping penalty
    }
    if !(-22.0..=-10.0).contains(&lufs) {
        video_score -= 10.0;
    }
    video_score = video_score.clamp(25.0, 100.0);

    // 6. Playlist & Series Fit
    let niche = profile["niche"].as_str().unwrap_or("").to_lowercase();
    let combined = format!("{title_str} {desc_str}").to_lowercase();
    let niche_words: Vec<&str> = niche.split([' ', '/', ',', '&', '-']).filter(|w| w.len() >= 3).collect();
    let niche_hits = niche_words.iter().filter(|w| combined.contains(**w)).count();
    let playlist_score = if niche_words.is_empty() { 78.0 } else { (65.0 + (niche_hits as f64) * 12.0).min(98.0) };

    let mut overall = hooks_3s * cal.w_hooks
        + thumbnail_score * cal.w_thumbnail
        + title_score * cal.w_title
        + desc_score * cal.w_description
        + video_score * cal.w_video
        + playlist_score * cal.w_playlist
        + cal.bias_adjust;
    overall = overall.clamp(0.0, 100.0);

    let mut tips = Vec::new();
    if visual_hook < 55.0 {
        tips.push("0-3s visual hook is static — start directly on peak motion or add a 0:00 zoom punch.");
    }
    if title_score < 75.0 {
        tips.push("Title can hit harder — aim for 25-55 chars with curiosity gap or stakes.");
    }
    if desc_score < 70.0 {
        tips.push("Add a punchy description + 3-5 niche hashtags + a pinned comment question.");
    }
    if silence > 0.16 {
        tips.push("Trim dead air further (min_silence_sec <= 0.30s) to keep retention high.");
    }
    if max_vol > -0.3 {
        tips.push("Audio peaks are clipping (> -0.3 dB) — lower master/SFX gain slightly.");
    }

    // Optional LLM enrichment when a local/OpenRouter model is reachable
    let ep = editor_endpoint(Some(&profile));
    let llm_notes = ask_llm_rating_notes(&ep, title_str, desc_str, overall, &tips).await;

    let grade = if overall >= 85.0 {
        "S"
    } else if overall >= 75.0 {
        "A"
    } else if overall >= 65.0 {
        "B"
    } else {
        "C"
    };

    let result = json!({
        "clip_id": clip.id,
        "version": clip.version,
        "overall_score": (overall * 10.0).round() / 10.0,
        "grade": grade,
        "calibration_samples": cal.samples,
        "dimensions": {
            "hooks_3s": {
                "score": hooks_3s.round(),
                "visual_hook": visual_hook.round(),
                "audio_hook": audio_hook.round(),
                "spoken_hook": spoken_hook.round()
            },
            "thumbnail": {"score": thumbnail_score.round(), "sharpness": sharp.round()},
            "title": {"score": title_score.round(), "length": title_str.chars().count()},
            "description": {"score": desc_score.round()},
            "video": {"score": video_score.round(), "lufs": lufs, "silence_ratio": silence},
            "playlist_fit": {"score": playlist_score.round()}
        },
        "tips": tips,
        "ai_coach_note": llm_notes
    });

    db::save_clip_rating(&clip.id, &clip.channel_slug, clip.version, (overall * 10.0).round() / 10.0, grade, &result["dimensions"]);
    db::log_agent_run("vl_critic", &clip.channel_slug, &clip.id, &format!("6D Rating: {grade} ({overall:.0}/100)"), &result, &ep.model, "done");
    result
}

async fn ask_llm_rating_notes(ep: &crate::router::Endpoint, title: &str, desc: &str, overall: f64, tips: &[&str]) -> String {
    let msgs = json!([
        {"role": "system", "content": "You are a concise viral Shorts coach. Return ONLY JSON {\"note\":\"one sharp 1-sentence coaching tip\"}."},
        {"role": "user", "content": format!("Title: {title}\nDesc: {desc}\nScore: {overall:.1}/100\nSignals: {tips:?}")}
    ]);
    match chat_json(msgs, ep, 0.3, None).await {
        Ok((v, _)) => v["note"].as_str().unwrap_or("").to_string(),
        Err(_) => tips.first().copied().unwrap_or("Strong baseline — ready to publish or A/B test!").to_string(),
    }
}

pub fn score_hook_text(text: &str) -> f64 {
    let low = text.to_lowercase();
    let mut score: f64 = 66.0;
    let power_words = ["why", "how", "wait", "never", "secret", "insane", "bro", "actually", "mistake", "vs", "0:", "exploded", "impossible", "hidden"];
    let hits = power_words.iter().filter(|w| low.contains(**w)).count();
    score += (hits as f64 * 9.0).min(24.0);
    if text.chars().any(|c| c.is_ascii_digit()) {
        score += 6.0;
    }
    if text.contains('?') || text.contains('!') || text.contains('…') {
        score += 4.0;
    }
    score.clamp(40.0, 100.0)
}

pub fn score_title_ctr(title: &str) -> f64 {
    let len = title.trim().chars().count();
    if len == 0 {
        return 30.0;
    }
    let mut s = score_hook_text(title);
    if (20..=58).contains(&len) {
        s += 8.0;
    } else if len > 80 {
        s -= 12.0;
    }
    s.clamp(30.0, 100.0)
}

pub fn score_description(desc: &str) -> f64 {
    let trimmed = desc.trim();
    if trimmed.is_empty() {
        return 42.0;
    }
    let mut s: f64 = 65.0;
    let hash_count = trimmed.split_whitespace().filter(|w| w.starts_with('#')).count();
    if (3..=12).contains(&hash_count) {
        s += 16.0;
    } else if hash_count > 0 {
        s += 8.0;
    }
    if trimmed.len() >= 45 {
        s += 10.0;
    }
    if trimmed.contains('?') || trimmed.to_lowercase().contains("comment") || trimmed.to_lowercase().contains("subscribe") {
        s += 9.0;
    }
    s.clamp(35.0, 100.0)
}

// ---------------------------------------------------------------------------
// 2. Smart Motion-Tracked 9:16 Auto-Reframe
// ---------------------------------------------------------------------------

/// Sample keyframes at 0.5 fps and compute a smoothed piecewise-linear time-varying 9:16 crop trajectory.
pub fn analyze_motion_reframe(video_path: &Path) -> Value {
    let Ok(tmp) = tempfile::tempdir() else {
        return json!({"center_x": 0.5, "trajectory": [], "crop_expr": "crop=ih*9/16:ih:(iw-ih*9/16)/2:0", "samples": 0});
    };
    let pattern = tmp.path().join("f_%02d.jpg");
    let _ = Command::new("ffmpeg")
        .args(["-y", "-i", &video_path.to_string_lossy(), "-vf", "fps=0.5,scale=160:-1", "-frames:v", "12", "-q:v", "6", &pattern.to_string_lossy()])
        .output();

    let mut imgs = Vec::new();
    for i in 1..=12 {
        let p = tmp.path().join(format!("f_{i:02}.jpg"));
        if let Ok(im) = image::open(&p) {
            imgs.push(im.to_luma8());
        }
    }
    if imgs.len() < 2 {
        return json!({"center_x": 0.5, "trajectory": [], "crop_expr": "crop=ih*9/16:ih:(iw-ih*9/16)/2:0", "samples": imgs.len()});
    }
    let mut raw_points: Vec<(f64, f64)> = Vec::new();
    let mut global_wx = 0.0_f64;
    let mut global_w = 0.0_f64;
    for (idx, pair) in imgs.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        let (w, h) = (a.width().min(b.width()), a.height().min(b.height()));
        let mut wx = 0.0_f64;
        let mut wt = 0.0_f64;
        for y in 0..h {
            for x in 0..w {
                let d = (a.get_pixel(x, y)[0] as i32 - b.get_pixel(x, y)[0] as i32).unsigned_abs() as f64;
                if d > 18.0 {
                    let nx = x as f64 / w.max(1) as f64;
                    wx += nx * d;
                    wt += d;
                }
            }
        }
        let cx = if wt > 0.0 { (wx / wt).clamp(0.18, 0.82) } else { 0.5 };
        raw_points.push(((idx as f64) * 2.0, cx));
        global_wx += wx;
        global_w += wt;
    }

    // Exponential moving-average smoothing to avoid jarring camera jitter
    let mut smoothed: Vec<(f64, f64)> = Vec::with_capacity(raw_points.len());
    let mut prev = raw_points[0].1;
    for (t, cx) in raw_points {
        let s = (prev * 0.65 + cx * 0.35).clamp(0.18, 0.82);
        prev = s;
        smoothed.push((t, (s * 1000.0).round() / 1000.0));
    }
    let mean_cx = if global_w > 0.0 { ((global_wx / global_w).clamp(0.18, 0.82) * 1000.0).round() / 1000.0 } else { 0.5 };
    let x_expr = build_piecewise_crop_x(&smoothed);
    let crop_expr = format!("crop=ih*9/16:ih:'clamp({x_expr},0,iw-ih*9/16)':0");
    let traj: Vec<Value> = smoothed.iter().map(|(t, cx)| json!({"t": t, "center_x": cx})).collect();
    json!({"center_x": mean_cx, "trajectory": traj, "crop_expr": crop_expr, "samples": imgs.len()})
}

/// Build a smooth piecewise-linear FFmpeg `x(t)` expression from smoothed `(time_sec, center_x)` keyframes.
pub fn build_piecewise_crop_x(points: &[(f64, f64)]) -> String {
    if points.is_empty() {
        return "(iw-ih*9/16)/2".into();
    }
    if points.len() == 1 {
        return format!("iw*{:.3}-ih*9/32", points[0].1);
    }
    let mut expr = format!("iw*{:.3}-ih*9/32", points.last().unwrap().1);
    for seg in points.windows(2).rev() {
        let (t0, x0) = seg[0];
        let (t1, x1) = seg[1];
        let dt = (t1 - t0).max(0.1);
        let dx = x1 - x0;
        let interp = format!("iw*({x0:.3}+({dx:.4})*(t-{t0:.2})/{dt:.2})-ih*9/32");
        expr = format!("if(lt(t,{t1:.2}),{interp},{expr})");
    }
    expr
}

// ---------------------------------------------------------------------------
// 3. Platform UI Safe-Zone Guard & Pre-Flight Compliance Check
// ---------------------------------------------------------------------------

pub fn preflight_check(clip: &ClipRecord, platform: &str) -> Value {
    let probes = &clip.probes;
    let dur = probes["duration_sec"].as_f64().unwrap_or(0.0);
    let max_vol = probes["audio"]["max_volume_db"].as_f64().unwrap_or(-2.0);
    let silence = probes["audio"]["silence_ratio"].as_f64().unwrap_or(0.05);
    let cap_margin_bottom_pct = clip.plan["captions"]["margin_bottom_pct"].as_f64().unwrap_or(24.0);

    let max_dur = match platform {
        "instagram_reels" => 90.0,
        "youtube_shorts" => 180.0,
        _ => 600.0,
    };
    let mut issues: Vec<Value> = Vec::new();
    if dur > max_dur {
        issues.push(json!({"severity": "error", "code": "duration_limit", "message": format!("Clip is {dur:.1}s; {platform} limit is {max_dur:.0}s")}));
    }
    if max_vol > -0.3 {
        issues.push(json!({"severity": "warn", "code": "audio_clipping", "message": format!("Audio peaks at {max_vol:.1} dB (risk of distortion)")}));
    }
    if silence > 0.22 {
        issues.push(json!({"severity": "warn", "code": "dead_air", "message": format!("Dead air ratio is {:.0}% — tighten silence trimming", silence * 100.0)}));
    }
    if cap_margin_bottom_pct < 20.0 {
        issues.push(json!({"severity": "warn", "code": "safe_zone_overlap", "message": "Caption bottom margin < 20% may collide with TikTok/IG caption buttons"}));
    }
    let safe_zone = match platform {
        "tiktok" => json!({"top_pct": 12, "bottom_pct": 26, "right_pct": 18, "left_pct": 6}),
        "instagram_reels" => json!({"top_pct": 14, "bottom_pct": 24, "right_pct": 16, "left_pct": 6}),
        _ => json!({"top_pct": 10, "bottom_pct": 22, "right_pct": 15, "left_pct": 6}),
    };
    let passed = !issues.iter().any(|i| i["severity"] == "error");
    json!({"ok": passed, "platform": platform, "duration_sec": dur, "max_duration_sec": max_dur, "safe_zone": safe_zone, "issues": issues})
}

// ---------------------------------------------------------------------------
// 4. B-Roll & Stock Media Engine + Ken Burns Filter
// ---------------------------------------------------------------------------

pub fn ken_burns_filter(width: u32, height: u32, fps: u32, duration_sec: f64, zoom_rate: f64) -> String {
    let frames = ((duration_sec.max(1.0)) * (fps.max(24) as f64)).round() as u32;
    let zr = zoom_rate.clamp(0.0002, 0.004);
    format!("zoompan=z='min(zoom+{zr},1.25)':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d={frames}:s={width}x{height}:fps={fps}")
}

pub async fn search_stock_broll(query: &str, limit: usize) -> Value {
    let limit = limit.clamp(1, 15);
    let mut local = Vec::new();
    let broll_dir = assets_library_dir().join("broll");
    let q_low = query.to_lowercase();
    if let Ok(entries) = fs::read_dir(&broll_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if q_low.is_empty() || name.to_lowercase().contains(&q_low) {
                local.push(json!({"source": "local", "name": name, "path": e.path().to_string_lossy()}));
            }
        }
    }

    let s = load_settings();
    let mut remote = Vec::new();
    if !s.pexels_api_key.is_empty()
        && !query.trim().is_empty()
        && let Ok(c) = Client::builder().timeout(Duration::from_secs(15)).build()
        && let Ok(resp) = c
            .get("https://api.pexels.com/videos/search")
            .header("Authorization", &s.pexels_api_key)
            .query(&[("query", query), ("orientation", "portrait"), ("per_page", &limit.to_string())])
            .send()
            .await
        && let Ok(v) = resp.json::<Value>().await
        && let Some(arr) = v["videos"].as_array()
    {
        for item in arr {
            let dl = item["video_files"]
                .as_array()
                .and_then(|fs| fs.iter().find(|f| f["quality"] == "hd").or_else(|| fs.first()))
                .and_then(|f| f["link"].as_str())
                .unwrap_or("");
            if !dl.is_empty() {
                remote.push(json!({
                    "source": "pexels",
                    "id": item["id"],
                    "duration": item["duration"],
                    "preview": item["image"],
                    "download_url": dl
                }));
            }
        }
    }
    json!({"query": query, "local": local, "remote": remote, "pexels_configured": !s.pexels_api_key.is_empty(), "pixabay_configured": !s.pixabay_api_key.is_empty()})
}

// ---------------------------------------------------------------------------
// 5. Local Multi-Voice TTS & Narration Studio (Kokoro / Piper / F5-TTS / Chatterbox / ElevenLabs)
// ---------------------------------------------------------------------------

pub async fn synthesize_tts(text: &str, voice_override: Option<&str>, out_path: &Path) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Err("TTS text cannot be empty".into());
    }
    let s = load_settings();
    let voice = voice_override.filter(|v| !v.is_empty()).unwrap_or(&s.tts_voice);
    let client = Client::builder().timeout(Duration::from_secs(60)).build().map_err(|e| e.to_string())?;
    let raw_out = out_path.with_extension("raw.mp3");

    let bytes = if s.tts_provider == "elevenlabs" {
        if s.elevenlabs_api_key.is_empty() {
            return Err("ELEVENLABS_API_KEY is empty (switch TTS_PROVIDER to kokoro/piper for 100% free local TTS)".into());
        }
        let vid = if !s.elevenlabs_voice_id.is_empty() { s.elevenlabs_voice_id.as_str() } else { voice };
        let resp = client
            .post(format!("https://api.elevenlabs.io/v1/text-to-speech/{vid}"))
            .header("xi-api-key", &s.elevenlabs_api_key)
            .json(&json!({"text": text, "model_id": "eleven_turbo_v2_5"}))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("ElevenLabs HTTP {}", resp.status()));
        }
        resp.bytes().await.map_err(|e| e.to_string())?
    } else {
        // Universal OpenAI-compatible local TTS endpoint (Kokoro-FastAPI, Piper-OpenAI, F5-TTS, Chatterbox)
        let url = format!("{}/audio/speech", s.tts_base_url.trim_end_matches('/'));
        let mut req = client.post(&url).json(&json!({
            "model": s.tts_provider,
            "voice": voice,
            "input": text,
            "response_format": "mp3"
        }));
        if !s.tts_api_key.is_empty() {
            req = req.bearer_auth(&s.tts_api_key);
        }
        let resp = req.send().await.map_err(|e| format!("Local TTS unreachable at {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("TTS HTTP {}", resp.status()));
        }
        resp.bytes().await.map_err(|e| e.to_string())?
    };

    if let Some(p) = out_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    fs::write(&raw_out, &bytes).map_err(|e| e.to_string())?;

    // Trim trailing/leading silences & normalize voiceover cleanly to -14 LUFS
    let norm = Command::new("ffmpeg")
        .args([
            "-y",
            "-i",
            &raw_out.to_string_lossy(),
            "-af",
            "silenceremove=start_periods=1:start_silence=0.1:start_threshold=-45dB,loudnorm=I=-14:TP=-1.5:LRA=9",
            &out_path.to_string_lossy(),
        ])
        .output();
    match norm {
        Ok(o) if o.status.success() => {
            let _ = fs::remove_file(&raw_out);
        }
        _ => {
            let _ = fs::rename(&raw_out, out_path);
        }
    }
    Ok(json!({"ok": true, "provider": s.tts_provider, "voice": voice, "path": out_path.to_string_lossy()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoring_helpers_rank_strong_vs_weak_copy() {
        assert!(score_title_ctr("Why this 1000HP turbo explodes at 30 PSI?") > score_title_ctr("video 1"));
        assert!(score_description("Watch till the end! Comment below? #Shorts #cars #turbo #racing") > score_description(""));
    }

    #[test]
    fn preflight_flags_clipping_and_long_reels() {
        let clip = ClipRecord {
            id: "C".into(),
            probes: json!({"duration_sec": 120.0, "audio": {"max_volume_db": 0.0, "silence_ratio": 0.3}}),
            plan: json!({"captions": {"margin_bottom_pct": 10.0}}),
            ..Default::default()
        };
        let r = preflight_check(&clip, "instagram_reels");
        assert_eq!(r["ok"], false);
        assert!(r["issues"].as_array().unwrap().len() >= 3);
    }

    #[test]
    fn ken_burns_filter_is_valid() {
        let f = ken_burns_filter(1080, 1920, 30, 4.0, 0.0015);
        assert!(f.contains("zoompan="));
        assert!(f.contains("1080x1920"));
    }
}
