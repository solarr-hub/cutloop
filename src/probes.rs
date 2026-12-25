//! Zero-VRAM deterministic signal probes (FFmpeg + pure-Rust Laplacian sharpness).
//! All FFmpeg log parsing lives in pure functions so it is unit-testable without media.

use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

static MEAN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"mean_volume:\s*([-\d.]+)\s*dB").unwrap());
static MAX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"max_volume:\s*([-\d.]+)\s*dB").unwrap());
static SIL_START_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"silence_start:\s*([-\d.]+)").unwrap());
static SIL_END_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"silence_end:\s*([-\d.]+)").unwrap());
static EBU_I_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*I:\s*([-\d.]+)\s*LUFS").unwrap());
static EBU_LRA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*LRA:\s*([-\d.]+)\s*LU").unwrap());
static EBU_PEAK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*Peak:\s*([-\d.]+|-inf)\s*dBFS").unwrap());

fn round_to(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

/// `(mean_volume_db, max_volume_db)` from FFmpeg `volumedetect`.
pub fn parse_volumedetect(stderr: &str) -> (f64, f64) {
    let mean = MEAN_RE.captures(stderr).and_then(|c| c[1].parse().ok()).unwrap_or(-99.0);
    let max = MAX_RE.captures(stderr).and_then(|c| c[1].parse().ok()).unwrap_or(-99.0);
    (mean, max)
}

/// Silence intervals from FFmpeg `silencedetect`. An open trailing silence ends at `total_dur`.
pub fn parse_silences(stderr: &str, total_dur: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut open: Option<f64> = None;
    for line in stderr.lines() {
        if let Some(c) = SIL_START_RE.captures(line) {
            open = c[1].parse::<f64>().ok().map(|v| v.max(0.0));
        } else if let Some(c) = SIL_END_RE.captures(line)
            && let (Some(s), Ok(e)) = (open.take(), c[1].parse::<f64>())
                && e > s {
                    out.push((s, e));
                }
    }
    if let Some(s) = open
        && total_dur > s {
            out.push((s, total_dur));
        }
    out
}

/// `(integrated_lufs, loudness_range_lu, true_peak_dbfs)` from the `ebur128` summary block.
pub fn parse_ebur128_summary(stderr: &str) -> (Option<f64>, Option<f64>, Option<f64>) {
    let summary = stderr.rsplit_once("Summary:").map(|(_, s)| s).unwrap_or("");
    let i = EBU_I_RE.captures(summary).and_then(|c| c[1].parse().ok());
    let lra = EBU_LRA_RE.captures(summary).and_then(|c| c[1].parse().ok());
    let peak = EBU_PEAK_RE.captures(summary).and_then(|c| {
        if &c[1] == "-inf" { Some(-99.0) } else { c[1].parse().ok() }
    });
    (i, lra, peak)
}

pub fn count_scene_cuts(stderr: &str) -> usize {
    stderr.matches("pts_time:").count()
}

pub fn parse_frame_rate(raw: &str) -> Option<f64> {
    let (n, d) = raw.split_once('/')?;
    let n: f64 = n.parse().ok()?;
    let d: f64 = d.parse().ok()?;
    if d <= 0.0 { None } else { Some(round_to(n / d, 2)) }
}

pub fn ffprobe_json(path: &Path) -> Value {
    crate::util::cmd("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or(json!({}))
}

pub fn duration_from_meta(meta: &Value) -> f64 {
    meta["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            meta["streams"]
                .as_array()
                .and_then(|a| a.iter().find_map(|s| s["duration"].as_str().and_then(|d| d.parse().ok())))
        })
        .unwrap_or(0.0)
}

pub fn media_duration(path: &Path) -> f64 {
    duration_from_meta(&ffprobe_json(path))
}

/// Width and height as shown, with a phone video's rotation applied.
pub fn picture_size(path: &Path) -> Option<(f64, f64)> {
    let meta = ffprobe_json(path);
    let v = meta["streams"].as_array()?.iter().find(|s| s["codec_type"] == "video")?;
    let (w, h) = (v["width"].as_f64()?, v["height"].as_f64()?);
    let turned = v["side_data_list"].as_array().into_iter().flatten().filter_map(|d| d["rotation"].as_f64()).any(|r| (r.abs() - 90.0).abs() < 1.0 || (r.abs() - 270.0).abs() < 1.0);
    (w > 0.0 && h > 0.0).then_some(if turned { (h, w) } else { (w, h) })
}

pub fn has_audio_stream(path: &Path) -> bool {
    ffprobe_json(path)["streams"]
        .as_array()
        .map(|a| a.iter().any(|s| s["codec_type"] == "audio"))
        .unwrap_or(false)
}

/// Silences inside `[start, end)` of a source file, returned relative to `start`.
pub fn detect_silences(path: &Path, start: f64, end: f64, noise_db: f64, min_dur: f64) -> Vec<(f64, f64)> {
    let len = (end - start).max(0.0);
    if len <= 0.0 {
        return Vec::new();
    }
    let out = crate::util::cmd("ffmpeg")
        .args(["-hide_banner", "-nostats", "-ss", &format!("{start:.3}"), "-t", &format!("{len:.3}"), "-i"])
        .arg(path)
        .args(["-vn", "-af", &format!("silencedetect=noise={noise_db}dB:d={min_dur:.2}"), "-f", "null", "-"])
        .output();
    let stderr = out.map(|o| String::from_utf8_lossy(&o.stderr).to_string()).unwrap_or_default();
    parse_silences(&stderr, len)
}

/// Pure-Rust 2D Laplacian variance of a grayscale image, normalized to 0-100.
pub fn laplacian_sharpness(gray: &image::GrayImage) -> Option<f64> {
    let (w, h) = gray.dimensions();
    if w < 3 || h < 3 {
        return None;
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
    let mean = sum / count;
    let var = (sum_sq / count) - mean * mean;
    Some(((var / 600.0) * 100.0).min(100.0))
}

/// Sharpness of an image file on disk (0-100).
pub fn image_sharpness(path: &Path) -> Option<f64> {
    image::open(path).ok().and_then(|img| laplacian_sharpness(&img.to_luma8()))
}

fn compute_sharpness(video_path: &Path) -> f64 {
    let Ok(tmp) = tempfile::tempdir() else {
        return 50.0;
    };
    let out_pat = tmp.path().join("s_%02d.jpg");
    // Key frames alone are enough here, and skip decoding the whole clip. A clip too short for that is cheap anyway.
    for only in [&["-skip_frame", "nokey"][..], &[]] {
        let _ = crate::util::cmd("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(only)
            .arg("-i")
            .arg(video_path)
            .args(["-vf", "fps=1/4,scale=360:-2", "-frames:v", "5"])
            .arg(&out_pat)
            .output();
        if tmp.path().join("s_01.jpg").is_file() {
            break;
        }
    }
    let mut scores = Vec::new();
    if let Ok(entries) = std::fs::read_dir(tmp.path()) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("jpg")
                && let Some(s) = image_sharpness(&p) {
                    scores.push(s);
                }
        }
    }
    if scores.is_empty() { 50.0 } else { round_to(scores.iter().sum::<f64>() / scores.len() as f64, 1) }
}

/// Zero-VRAM deterministic technical probes for local models & VL Eyes.
pub fn run_signal_probes(video_path: &Path) -> Value {
    if !video_path.exists() {
        return json!({"error": format!("File not found: {}", video_path.display())});
    }
    let meta = ffprobe_json(video_path);
    let vstream = meta["streams"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["codec_type"] == "video"))
        .cloned()
        .unwrap_or(json!({}));
    let has_audio = meta["streams"].as_array().map(|a| a.iter().any(|s| s["codec_type"] == "audio")).unwrap_or(false);
    let dur = duration_from_meta(&meta);
    let width = vstream["width"].as_i64().unwrap_or(0);
    let height = vstream["height"].as_i64().unwrap_or(0);
    let fps = vstream["r_frame_rate"].as_str().and_then(parse_frame_rate).unwrap_or(30.0);

    // Audio loudness (volumedetect + EBU R128) + dead-air detection in a single pass
    let listen = || if has_audio {
        crate::util::cmd("ffmpeg")
            .args(["-hide_banner", "-nostats", "-i"])
            .arg(video_path)
            .args(["-vn", "-af", "volumedetect,silencedetect=noise=-38dB:d=0.45,ebur128=peak=true", "-f", "null", "-"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    // Visual scene-cut cadence. Frames nothing else is built from are skipped: the same cuts for a third of the work.
    let look = || {
        crate::util::cmd("ffmpeg")
            .args(["-hide_banner", "-nostats", "-skip_frame", "noref", "-skip_loop_filter", "all", "-i"])
            .arg(video_path)
            .args(["-vf", "scale=320:-2:flags=fast_bilinear,select='gt(scene,0.28)',showinfo", "-an", "-f", "null", "-"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
            .unwrap_or_default()
    };
    let (stderr, sc_err, sharpness) = std::thread::scope(|s| {
        let (a, b) = (s.spawn(listen), s.spawn(look));
        let sharp = compute_sharpness(video_path);
        (a.join().unwrap_or_default(), b.join().unwrap_or_default(), sharp)
    });
    let (mean_db, max_db) = parse_volumedetect(&stderr);
    let (lufs, lra, true_peak) = parse_ebur128_summary(&stderr);
    let silences = parse_silences(&stderr, dur);
    let dead_air: f64 = silences.iter().map(|(s, e)| e - s).sum();
    let silence_ratio = if dur > 0.0 { round_to(dead_air / dur, 3) } else { 0.0 };

    let cuts = count_scene_cuts(&sc_err);
    let cuts_per_min = if dur > 0.0 { round_to((cuts as f64 / dur) * 60.0, 1) } else { 0.0 };

    let size_mb = std::fs::metadata(video_path).map(|m| round_to(m.len() as f64 / (1024.0 * 1024.0), 2)).unwrap_or(0.0);
    let peak_ref = true_peak.unwrap_or(max_db);

    json!({
        "video": {
            "width": width,
            "height": height,
            "fps": fps,
            "duration_sec": round_to(dur, 2),
            "size_mb": size_mb,
            "sharpness_score": sharpness
        },
        "audio": {
            "has_audio": has_audio,
            "mean_volume_db": mean_db,
            "max_volume_db": max_db,
            "integrated_lufs": lufs,
            "loudness_range_lu": lra,
            "true_peak_db": true_peak,
            "clipping_risk": has_audio && peak_ref > -0.4
        },
        "pacing": {
            "dead_air_sec": round_to(dead_air, 2),
            "silence_ratio": silence_ratio,
            "silences": silences.iter().take(40).map(|(s, e)| json!([round_to(*s, 2), round_to(*e, 2)])).collect::<Vec<_>>(),
            "scene_cuts_detected": cuts,
            "cuts_per_min": cuts_per_min
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUDIO_LOG: &str = "\
[silencedetect @ 0x1] silence_start: 1.25
[silencedetect @ 0x1] silence_end: 2.5 | silence_duration: 1.25
[silencedetect @ 0x1] silence_start: 9.1
[Parsed_volumedetect_0 @ 0x2] mean_volume: -18.4 dB
[Parsed_volumedetect_0 @ 0x2] max_volume: -0.2 dB
[Parsed_ebur128_2 @ 0x3] t: 0.4 TARGET:-23 LUFS M: -30.1 S:-120.7 I: -70.0 LUFS LRA: 0.0 LU
[Parsed_ebur128_2 @ 0x3] Summary:

  Integrated loudness:
    I:         -15.7 LUFS
    Threshold: -26.1 LUFS

  Loudness range:
    LRA:         6.3 LU
    Threshold:  -36.0 LUFS

  True peak:
    Peak:        -0.3 dBFS
";

    #[test]
    fn parses_volumedetect() {
        assert_eq!(parse_volumedetect(AUDIO_LOG), (-18.4, -0.2));
        assert_eq!(parse_volumedetect("nothing"), (-99.0, -99.0));
    }

    #[test]
    fn parses_silences_including_open_tail() {
        let s = parse_silences(AUDIO_LOG, 10.0);
        assert_eq!(s, vec![(1.25, 2.5), (9.1, 10.0)]);
        assert!(parse_silences("", 5.0).is_empty());
    }

    #[test]
    fn parses_ebur128_summary_not_frame_lines() {
        let (i, lra, peak) = parse_ebur128_summary(AUDIO_LOG);
        assert_eq!(i, Some(-15.7), "must read the summary I:, not per-frame I: -70");
        assert_eq!(lra, Some(6.3));
        assert_eq!(peak, Some(-0.3));
        assert_eq!(parse_ebur128_summary("no summary"), (None, None, None));
        assert_eq!(parse_ebur128_summary("Summary:\n    Peak:  -inf dBFS\n").2, Some(-99.0));
    }

    #[test]
    fn counts_scene_cuts_and_fps() {
        assert_eq!(count_scene_cuts("n:0 pts_time:1.2 x\nn:1 pts_time:3.4"), 2);
        assert_eq!(parse_frame_rate("30000/1001"), Some(29.97));
        assert_eq!(parse_frame_rate("60/1"), Some(60.0));
        assert_eq!(parse_frame_rate("0/0"), None);
        assert_eq!(parse_frame_rate("bad"), None);
    }

    #[test]
    fn duration_prefers_format_then_streams() {
        assert_eq!(duration_from_meta(&json!({"format": {"duration": "12.5"}})), 12.5);
        assert_eq!(duration_from_meta(&json!({"streams": [{"duration": "3.0"}]})), 3.0);
        assert_eq!(duration_from_meta(&json!({})), 0.0);
    }

    #[test]
    fn laplacian_flat_vs_edges() {
        let flat = image::GrayImage::from_pixel(16, 16, image::Luma([128]));
        assert_eq!(laplacian_sharpness(&flat), Some(0.0));
        let checker = image::GrayImage::from_fn(16, 16, |x, y| image::Luma([if (x + y) % 2 == 0 { 0 } else { 255 }]));
        assert_eq!(laplacian_sharpness(&checker), Some(100.0));
        assert_eq!(laplacian_sharpness(&image::GrayImage::new(2, 2)), None);
    }
}
