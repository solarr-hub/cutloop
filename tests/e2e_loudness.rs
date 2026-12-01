//! Loudness regression: renders must actually land on the plan's LUFS target.
//!
//! Single-pass `loudnorm` used to leave short, peaky speech ~3-4 LU under target (−17.5 to
//! −20.9 LUFS for a −14 LUFS plan). The synthetic voice below reproduces that: a quiet tone
//! body with sharp near-full-scale transients, so the true-peak ceiling fights the gain.
//! Skipped automatically when FFmpeg is missing.

mod common;

use common::*;
use cutloop::jobs::JobCtx;
use cutloop::renderer::{LOUDNESS_TOLERANCE_LU, render_plan};
use serde_json::json;
use std::path::Path;

const PEAKY_VOICE: &str = "aevalsrc='0.08*sin(2*PI*180*t)*pow(abs(sin(2*PI*2.3*t)),4)+0.95*sin(2*PI*1500*t)*lt(mod(t,0.37),0.004)':s=48000:d=8";

/// (integrated LUFS, true peak dBTP) measured independently of the renderer.
fn measure(path: &Path) -> (f64, f64) {
    let out = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-af", "ebur128=peak=true", "-f", "null", "-"])
        .output()
        .unwrap();
    let (i, _, tp) = cutloop::probes::parse_ebur128_summary(&String::from_utf8_lossy(&out.stderr));
    (i.expect("integrated loudness"), tp.expect("true peak"))
}

fn assert_on_target(path: &Path, target: f64, report: &serde_json::Value) {
    let (lufs, tp) = measure(path);
    assert!((lufs - target).abs() <= LOUDNESS_TOLERANCE_LU + 0.2, "{} measured {lufs} LUFS, wanted {target} ± {LOUDNESS_TOLERANCE_LU}: {report}", path.display());
    eprintln!("{} -> {lufs} LUFS, {tp} dBTP: {report}", path.display());
    assert!(tp <= -1.3, "true peak {tp} dBTP over the -1.5 ceiling: {report}");
}

#[tokio::test]
async fn renders_hit_the_lufs_target_on_peaky_speech() {
    if !ffmpeg_available() {
        eprintln!("SKIPPED: ffmpeg/ffprobe not on PATH");
        return;
    }
    let root = setup("loudness", "VIDEO_ENCODER=libx264");
    let ctx = JobCtx::detached();
    let dir = root.join("uploads/sources/loudness");
    std::fs::create_dir_all(&dir).unwrap();

    let voice = dir.join("voice.wav");
    ffmpeg(&["-f", "lavfi", "-i", PEAKY_VOICE, voice.to_str().unwrap()]);
    let src = dir.join("source.mp4");
    ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=8",
        "-i", voice.to_str().unwrap(),
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-b:a", "192k", "-shortest", src.to_str().unwrap(),
    ]);

    // --- vod_clip ---------------------------------------------------------
    let plan = json!({
        "pipeline": "vod_clip",
        "source_path": src.to_string_lossy(),
        "composition": {"mode": "full_action"},
        "audio": {"target_lufs": -14.0, "true_peak_db": -1.5},
        "captions": {"enabled": false},
        "silence_trim": {"enabled": false},
        "cuts": [{"start": 0.0, "end": 8.0, "speed": 1.0}]
    });
    let out = root.join("exports/loudness/vod.mp4");
    let report = render_plan(&plan, &out, &ctx).await.expect("vod render").to_json();
    assert_on_target(&out, -14.0, &report["loudness"]);
    assert!(report["loudness"]["measured_before"].as_f64().unwrap() < -15.0, "fixture must reproduce the undershoot: {report}");
    assert!(report["loudness"]["passes"].as_u64().unwrap() >= 1);

    // A non-default target is honoured too.
    let mut quiet = plan.clone();
    quiet["audio"]["target_lufs"] = json!(-16.0);
    let out_q = root.join("exports/loudness/vod_-16.mp4");
    let report_q = render_plan(&quiet, &out_q, &ctx).await.expect("vod render -16").to_json();
    assert_on_target(&out_q, -16.0, &report_q["loudness"]);

    // --- faceless_explainer (voiceover path) -----------------------------
    let plan_f = json!({
        "pipeline": "faceless_explainer",
        "voiceover_path": voice.to_string_lossy(),
        "audio": {"target_lufs": -14.0, "true_peak_db": -1.5},
        "captions": {"enabled": false},
        "beats": [{"duration_sec": 8.0, "media_path": "", "bg_color": "#0b1320"}]
    });
    let out_f = root.join("exports/loudness/faceless.mp4");
    let report_f = render_plan(&plan_f, &out_f, &ctx).await.expect("faceless render").to_json();
    assert_on_target(&out_f, -14.0, &report_f["loudness"]);

    // Temp pass files are cleaned up; only the renders remain.
    let leftovers: Vec<_> = std::fs::read_dir(out.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains("loudfix"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let _ = std::fs::remove_dir_all(&root);
}
