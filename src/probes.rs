use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

/// Compute normalized 0-100 frame sharpness via pure-Rust 2D Laplacian variance (zero OpenCV/Python!).
fn compute_sharpness(video_path: &Path) -> f64 {
    let Ok(tmp) = tempfile::tempdir() else {
        return 50.0;
    };
    let out_pat = tmp.path().join("s_%02d.jpg");
    let _ = Command::new("ffmpeg")
        .args([
            "-y", "-hide_banner", "-loglevel", "error",
            "-i", &video_path.to_string_lossy(),
            "-vf", "fps=1/4,scale=360:-2",
            "-frames:v", "5",
            &out_pat.to_string_lossy(),
        ])
        .output();

    let mut scores = Vec::new();
    if let Ok(entries) = std::fs::read_dir(tmp.path()) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jpg") {
                continue;
            }
            if let Ok(img) = image::open(&p) {
                let gray = img.to_luma8();
                let (w, h) = gray.dimensions();
                if w < 3 || h < 3 {
                    continue;
                }
                let mut sum = 0.0f64;
                let mut sum_sq = 0.0f64;
                let mut count = 0.0f64;
                for y in 1..(h - 1) {
                    for x in 1..(w - 1) {
                        let c = gray.get_pixel(x, y)[0] as f64;
                        let lap = -4.0 * c
                            + gray.get_pixel(x, y - 1)[0] as f64
                            + gray.get_pixel(x, y + 1)[0] as f64
                            + gray.get_pixel(x - 1, y)[0] as f64
                            + gray.get_pixel(x + 1, y)[0] as f64;
                        sum += lap;
                        sum_sq += lap * lap;
                        count += 1.0;
                    }
                }
                if count > 0.0 {
                    let mean = sum / count;
                    let var = (sum_sq / count) - mean * mean;
                    scores.push(((var / 600.0) * 100.0).min(100.0));
                }
            }
        }
    }
    if scores.is_empty() {
        50.0
    } else {
        let avg = scores.iter().sum::<f64>() / scores.len() as f64;
        (avg * 10.0).round() / 10.0
    }
}

/// Zero-VRAM deterministic technical probes for local models & VL Eyes.
pub fn run_signal_probes(video_path: &Path) -> Value {
    if !video_path.exists() {
        return json!({"error": format!("File not found: {}", video_path.display())});
    }
    let path_str = video_path.to_string_lossy().to_string();

    // 1. ffprobe metadata
    let fp = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", &path_str])
        .output();
    let meta: Value = fp
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or(json!({}));

    let vstream = meta["streams"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["codec_type"] == "video"))
        .cloned()
        .unwrap_or(json!({}));

    let dur: f64 = meta["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| vstream["duration"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0.0);
    let width = vstream["width"].as_i64().unwrap_or(0);
    let height = vstream["height"].as_i64().unwrap_or(0);
    let fps: f64 = vstream["r_frame_rate"]
        .as_str()
        .and_then(|s| s.split_once('/'))
        .and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?.max(1.0)))
        .map(|f| (f * 100.0).round() / 100.0)
        .unwrap_or(30.0);

    // 2. Audio loudness + dead-air silence detection
    let aud = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-i", &path_str,
            "-af", "volumedetect,silencedetect=noise=-38dB:d=0.45",
            "-vn", "-f", "null", "-",
        ])
        .output();
    let stderr = aud
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
        .unwrap_or_default();

    let mean_re = Regex::new(r"mean_volume:\s*([-\d.]+)\s*dB").unwrap();
    let max_re = Regex::new(r"max_volume:\s*([-\d.]+)\s*dB").unwrap();
    let sil_re = Regex::new(r"silence_duration:\s*([\d.]+)").unwrap();

    let mean_db: f64 = mean_re
        .captures(&stderr)
        .and_then(|c| c.get(1)?.as_str().parse().ok())
        .unwrap_or(-99.0);
    let max_db: f64 = max_re
        .captures(&stderr)
        .and_then(|c| c.get(1)?.as_str().parse().ok())
        .unwrap_or(-99.0);
    let dead_air: f64 = sil_re
        .captures_iter(&stderr)
        .filter_map(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .sum();
    let silence_ratio = if dur > 0.0 {
        ((dead_air / dur) * 1000.0).round() / 1000.0
    } else {
        0.0
    };

    // 3. Visual scene-cut cadence
    let sc = Command::new("ffmpeg")
        .args([
            "-hide_banner", "-i", &path_str,
            "-vf", "select='gt(scene,0.28)',showinfo",
            "-an", "-f", "null", "-",
        ])
        .output();
    let sc_err = sc
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
        .unwrap_or_default();
    let cuts = sc_err.matches("pts_time:").count();
    let cuts_per_min = if dur > 0.0 {
        (((cuts as f64 / dur) * 60.0) * 10.0).round() / 10.0
    } else {
        0.0
    };

    let size_mb = std::fs::metadata(video_path)
        .map(|m| ((m.len() as f64 / (1024.0 * 1024.0)) * 100.0).round() / 100.0)
        .unwrap_or(0.0);
    let sharpness = compute_sharpness(video_path);

    json!({
        "video": {
            "width": width,
            "height": height,
            "fps": fps,
            "duration_sec": (dur * 100.0).round() / 100.0,
            "size_mb": size_mb,
            "sharpness_score": sharpness
        },
        "audio": {
            "mean_volume_db": mean_db,
            "max_volume_db": max_db,
            "clipping_risk": max_db > -0.4
        },
        "pacing": {
            "dead_air_sec": (dead_air * 100.0).round() / 100.0,
            "silence_ratio": silence_ratio,
            "scene_cuts_detected": cuts,
            "cuts_per_min": cuts_per_min
        }
    })
}
