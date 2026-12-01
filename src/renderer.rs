use crate::config::load_settings;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

static BEST_ENCODER: LazyLock<Vec<String>> = LazyLock::new(|| {
    let pref = load_settings().video_encoder.to_lowercase();
    if pref == "libx264" {
        return vec!["-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(), "-crf".into(), "20".into()];
    }
    let enc_list = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    if (pref == "auto" || pref == "h264_nvenc") && enc_list.contains("h264_nvenc") {
        let ok = Command::new("ffmpeg")
            .args([
                "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "color=c=black:s=256x256:d=0.1",
                "-c:v", "h264_nvenc", "-f", "null", "-",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return vec![
                "-c:v".into(), "h264_nvenc".into(),
                "-preset".into(), "p4".into(),
                "-cq".into(), "21".into(),
                "-rc:v".into(), "vbr".into(),
            ];
        }
    }

    if (pref == "auto" || pref == "h264_videotoolbox")
        && cfg!(target_os = "macos")
        && enc_list.contains("h264_videotoolbox")
    {
        return vec!["-c:v".into(), "h264_videotoolbox".into(), "-q:v".into(), "65".into()];
    }

    vec!["-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(), "-crf".into(), "20".into()]
});

pub fn encoder_name() -> String {
    BEST_ENCODER.get(1).cloned().unwrap_or_else(|| "libx264".into())
}

pub fn list_plugins() -> Value {
    json!([
        {
            "name": "vod_clip",
            "description": "VOD / Gaming / Car Clips supporting split_facecam, full_facecam, and full_action layouts."
        },
        {
            "name": "faceless_explainer",
            "description": "Beat-sheet faceless vertical explainers with stock shots, voiceover, and BGM ducking."
        }
    ])
}

pub fn default_plan(pipeline: &str, channel_profile: &Value, source_path: &str, title: &str, layout_mode: &str) -> Value {
    let target_lufs = channel_profile["audio"]["target_lufs"].as_f64().unwrap_or(-14.0);
    let bgm_vol = channel_profile["audio"]["bgm_volume"].as_f64().unwrap_or(0.30);
    let min_sil = channel_profile["pacing"]["min_silence_sec"].as_f64().unwrap_or(0.40);

    if pipeline == "faceless_explainer" {
        json!({
            "pipeline": "faceless_explainer",
            "title": title,
            "voiceover_path": source_path,
            "audio": {"target_lufs": target_lufs},
            "bgm": {"enabled": false, "path": "", "volume": bgm_vol},
            "visual": {"min_height": 1080, "min_sharpness": 45},
            "beats": [
                {"duration_sec": 3.0, "text": "Hook", "media_path": source_path, "bg_color": "#0b1320"}
            ]
        })
    } else {
        json!({
            "pipeline": "vod_clip",
            "title": title,
            "source_path": source_path,
            "composition": {
                "mode": layout_mode,
                "split_ratio_top": channel_profile["layout"]["split_ratio_top"].as_f64().unwrap_or(0.44),
                "facecam_crop": {"x": 0, "y": 0, "w": 480, "h": 270},
                "gameplay_crop": {"x": 420, "y": 0, "w": 1080, "h": 1080}
            },
            "audio": {"target_lufs": target_lufs, "true_peak_db": -1.5},
            "bgm": {"enabled": false, "path": "", "volume": bgm_vol},
            "silence_trim": {"enabled": true, "min_silence_sec": min_sil},
            "cuts": [{"start": 0.0, "end": 15.0, "speed": 1.0}]
        })
    }
}

pub fn render_plan(plan: &Value, out_mp4: &Path) -> Result<(), String> {
    if let Some(parent) = out_mp4.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let pipeline = plan["pipeline"].as_str().unwrap_or("vod_clip");
    if pipeline == "faceless_explainer" {
        render_faceless(plan, out_mp4)
    } else {
        render_vod_clip(plan, out_mp4)
    }
}

fn render_vod_clip(plan: &Value, out_mp4: &Path) -> Result<(), String> {
    let src = Path::new(plan["source_path"].as_str().unwrap_or(""));
    if !src.exists() {
        return Err(format!("Source video not found: {}", src.display()));
    }
    let src_str = src.to_string_lossy().to_string();

    let comp = &plan["composition"];
    let default_mode = comp["mode"].as_str().unwrap_or("full_action");
    let top_ratio = comp["split_ratio_top"].as_f64().unwrap_or(0.44);
    let top_h = (((1920.0 * top_ratio) / 2.0).round() as i64) * 2;
    let bot_h = 1920 - top_h;
    let target_lufs = plan["audio"]["target_lufs"].as_f64().unwrap_or(-14.0);

    let has_audio = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_type", "-of", "csv=p=0", &src_str])
        .output()
        .ok()
        .map(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false);

    let cuts = plan["cuts"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!({"start": 0.0, "end": 15.0, "speed": 1.0})]);

    let mut fc: Vec<String> = Vec::new();
    let mut v_segs: Vec<String> = Vec::new();
    let mut a_segs: Vec<String> = Vec::new();

    for (i, cut) in cuts.iter().enumerate() {
        let s = cut["start"].as_f64().unwrap_or(0.0).max(0.0);
        let e = cut["end"].as_f64().unwrap_or(s + 10.0);
        if e <= s {
            continue;
        }
        let spd = cut["speed"].as_f64().unwrap_or(1.0).clamp(0.5, 2.0);
        let mode = cut["layout_mode"].as_str().unwrap_or(default_mode);

        fc.push(format!("[0:v]trim=start={s:.3}:end={e:.3},setpts=(PTS-STARTPTS)/{spd:.3}[vr{i}]"));

        if mode == "split_facecam" {
            let fcb = if cut["facecam_crop"].is_object() { &cut["facecam_crop"] } else { &comp["facecam_crop"] };
            let gpb = if cut["gameplay_crop"].is_object() { &cut["gameplay_crop"] } else { &comp["gameplay_crop"] };
            let (fx, fy, fw, fh) = (
                fcb["x"].as_i64().unwrap_or(0), fcb["y"].as_i64().unwrap_or(0),
                fcb["w"].as_i64().unwrap_or(480), fcb["h"].as_i64().unwrap_or(270),
            );
            let (gx, gy, gw, gh) = (
                gpb["x"].as_i64().unwrap_or(420), gpb["y"].as_i64().unwrap_or(0),
                gpb["w"].as_i64().unwrap_or(1080), gpb["h"].as_i64().unwrap_or(1080),
            );
            fc.push(format!("[vr{i}]split=2[vt{i}][vb{i}]"));
            fc.push(format!(
                "[vt{i}]crop=min({fw}\\,iw):min({fh}\\,ih):min({fx}\\,iw-1):min({fy}\\,ih-1),scale=1080:{top_h}:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:{top_h}[top{i}]"
            ));
            fc.push(format!(
                "[vb{i}]crop=min({gw}\\,iw):min({gh}\\,ih):min({gx}\\,iw-1):min({gy}\\,ih-1),scale=1080:{bot_h}:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:{bot_h}[bot{i}]"
            ));
            fc.push(format!("[top{i}][bot{i}]vstack=inputs=2,fps=60,setsar=1[vseg{i}]"));
        } else if mode == "full_facecam" {
            let fx = cut["focus_x"].as_f64().unwrap_or(0.5);
            fc.push(format!(
                "[vr{i}]scale=-2:1920:flags=lanczos,crop=1080:1920:max(0\\,min(iw-1080\\,(iw-1080)*{fx:.3})):0,fps=60,setsar=1[vseg{i}]"
            ));
        } else {
            fc.push(format!(
                "[vr{i}]scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,fps=60,setsar=1[vseg{i}]"
            ));
        }
        v_segs.push(format!("[vseg{i}]"));

        if has_audio {
            fc.push(format!("[0:a]atrim=start={s:.3}:end={e:.3},asetpts=PTS-STARTPTS,atempo={spd:.3}[aseg{i}]"));
            a_segs.push(format!("[aseg{i}]"));
        }
    }

    let n = v_segs.len();
    if n == 0 {
        return Err("Edit plan has no valid cuts".into());
    }
    fc.push(format!("{}concat=n={n}:v=1:a=0,format=yuv420p[vout]", v_segs.join("")));

    let mut args: Vec<String> = vec![
        "-y".into(), "-hide_banner".into(), "-loglevel".into(), "error".into(),
        "-i".into(), src_str,
    ];
    let bgm_path = plan["bgm"]["path"].as_str().unwrap_or("");
    let use_bgm = plan["bgm"]["enabled"].as_bool().unwrap_or(false) && !bgm_path.is_empty() && Path::new(bgm_path).exists();
    if use_bgm {
        args.extend(["-stream_loop".into(), "-1".into(), "-i".into(), bgm_path.to_string()]);
    }

    if has_audio {
        fc.push(format!("{}concat=n={n}:v=0:a=1,loudnorm=I={target_lufs:.1}:TP=-1.5:LRA=11[adialog]", a_segs.join("")));
        if use_bgm {
            let bvol = plan["bgm"]["volume"].as_f64().unwrap_or(0.25).clamp(0.01, 1.0);
            fc.push(format!("[1:a]aresample=48000,aformat=channel_layouts=stereo,volume={bvol:.3}[abgm]"));
            fc.push("[adialog][abgm]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.89:level=0[aout]".into());
        } else {
            fc.push("[adialog]alimiter=limit=0.89:level=0[aout]".into());
        }
    } else {
        fc.push("anullsrc=r=48000:cl=stereo,atrim=0:1[aout]".into());
    }

    args.extend(["-filter_complex".into(), fc.join(";"), "-map".into(), "[vout]".into(), "-map".into(), "[aout]".into()]);
    args.extend(BEST_ENCODER.iter().cloned());
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-movflags".into(), "+faststart".into(), out_mp4.to_string_lossy().to_string()]);

    let out = Command::new("ffmpeg").args(&args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("FFmpeg failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

fn render_faceless(plan: &Value, out_mp4: &Path) -> Result<(), String> {
    let beats = plan["beats"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!({"duration_sec": 4.0, "media_path": "", "bg_color": "#0b1320"})]);
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-loglevel".into(), "error".into()];
    let mut fc: Vec<String> = Vec::new();
    let mut v_segs: Vec<String> = Vec::new();
    let mut in_idx = 0usize;
    let mut total_dur = 0.0f64;

    for (bi, b) in beats.iter().enumerate() {
        let dur = b["duration_sec"].as_f64().unwrap_or(3.5).max(0.8);
        total_dur += dur;
        let mp = b["media_path"].as_str().unwrap_or("");
        if !mp.is_empty() && Path::new(mp).exists() {
            args.extend(["-stream_loop".into(), "-1".into(), "-t".into(), format!("{dur:.3}"), "-i".into(), mp.to_string()]);
            fc.push(format!(
                "[{in_idx}:v]trim=0:{dur:.3},setpts=PTS-STARTPTS,scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,fps=30,setsar=1[vb{bi}]"
            ));
            in_idx += 1;
        } else {
            let color = b["bg_color"].as_str().unwrap_or("#0f172a").replace('#', "0x");
            fc.push(format!("color=c={color}:s=1080x1920:r=30:d={dur:.3},setsar=1[vb{bi}]"));
        }
        v_segs.push(format!("[vb{bi}]"));
    }

    fc.push(format!("{}concat=n={}:v=1:a=0,format=yuv420p[vout]", v_segs.join(""), v_segs.len()));
    fc.push(format!("anullsrc=r=48000:cl=stereo,atrim=0:{total_dur:.3}[aout]"));
    args.extend(["-filter_complex".into(), fc.join(";"), "-map".into(), "[vout]".into(), "-map".into(), "[aout]".into()]);
    args.extend(BEST_ENCODER.iter().cloned());
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-shortest".into(), "-movflags".into(), "+faststart".into(), out_mp4.to_string_lossy().to_string()]);

    let out = Command::new("ffmpeg").args(&args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("Faceless render failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}
