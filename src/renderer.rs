//! Unified plugin renderer (`vod_clip` + `faceless_explainer`).
//!
//! FFmpeg runs asynchronously with `-progress pipe:1`, streaming live render % into the job's
//! SSE feed. Each cut is input-seeked (fast even deep inside multi-hour VODs), silence trimming
//! splits cuts into jump-cut pieces, captions are burned from a generated `.ass`, profanity is
//! bleeped/muted, background music is sidechain-ducked under dialogue and hook/transition SFX
//! are mixed on top.

use crate::audio_lib::resolve_asset;
use crate::captions::{self, CaptionStyle, Segment, Word};
use crate::config::load_settings;
use crate::jobs::JobCtx;
use crate::probes::{detect_silences, has_audio_stream, media_duration};
use crate::util::absolute;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

/// The ceiling keeps a grainy, fast clip from coming out hundreds of megabytes big. Most never reach it.
const X264: [&str; 10] = ["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-maxrate", "20M", "-bufsize", "40M"];
const NVENC: [&str; 12] = ["-c:v", "h264_nvenc", "-preset", "p4", "-cq", "21", "-rc:v", "vbr", "-maxrate", "20M", "-bufsize", "40M"];

static BEST_ENCODER: LazyLock<Vec<String>> = LazyLock::new(|| {
    let pref = load_settings().video_encoder.to_lowercase();
    let x264 = || X264.map(String::from).to_vec();
    if pref == "libx264" {
        return x264();
    }
    let enc_list = crate::util::cmd("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    if (pref == "auto" || pref == "h264_nvenc") && enc_list.contains("h264_nvenc") {
        let ok = crate::util::cmd("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=256x256:d=0.1", "-c:v", "h264_nvenc", "-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return NVENC.map(String::from).to_vec();
        }
    }
    if (pref == "auto" || pref == "h264_videotoolbox") && cfg!(target_os = "macos") && enc_list.contains("h264_videotoolbox") {
        return vec!["-c:v".into(), "h264_videotoolbox".into(), "-q:v".into(), "65".into()];
    }
    x264()
});

pub fn encoder_name() -> String {
    BEST_ENCODER.get(1).cloned().unwrap_or_else(|| "libx264".into())
}

pub fn list_plugins() -> Value {
    json!([
        {"name": "vod_clip", "description": "VOD / Gaming / Car Clips supporting split_facecam, full_facecam, and full_action layouts, silence-trim jump cuts, captions, bleeps, ducked BGM + SFX."},
        {"name": "faceless_explainer", "description": "Beat-sheet faceless vertical explainers with stock shots / images, voiceover, captions and sidechain-ducked BGM."}
    ])
}

fn num(v: &Value, default: f64) -> f64 {
    v.as_f64().unwrap_or(default)
}

/// Build the BGM / SFX / captions / silence-trim blocks of a plan from a channel profile.
fn audio_blocks(channel_profile: &Value, channel: Option<&str>) -> (Value, Value) {
    let audio = &channel_profile["audio"];
    let bgm_cfg = &audio["bgm"];
    let track = bgm_cfg["track"].as_str().unwrap_or("").to_string();
    let resolved = resolve_asset(channel, "bgm", &track).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let duck = &bgm_cfg["ducking"];
    let bgm = json!({
        "enabled": bgm_cfg["enabled"].as_bool().unwrap_or(false) && !resolved.is_empty(),
        "track": track,
        "path": resolved,
        "volume": num(&bgm_cfg["volume"], num(&audio["bgm_volume"], 0.30)),
        "ducking": {
            "enabled": duck["enabled"].as_bool().unwrap_or(true),
            "threshold": num(&duck["threshold"], 0.04),
            "ratio": num(&duck["ratio"], 8.0),
            "attack_ms": num(&duck["attack_ms"], 20.0),
            "release_ms": num(&duck["release_ms"], 400.0)
        }
    });
    let sfx_cfg = &audio["sfx"];
    let hook_file = sfx_cfg["hook_file"].as_str().unwrap_or("");
    let trans_file = sfx_cfg["transition_file"].as_str().unwrap_or("");
    let hook_path = resolve_asset(channel, "sfx", hook_file).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let trans_path = resolve_asset(channel, "sfx", trans_file).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let sfx = json!({
        "hook": {
            "enabled": sfx_cfg["hook_enabled"].as_bool().unwrap_or(true) && !hook_path.is_empty(),
            "file": hook_file,
            "path": hook_path,
            "gain_db": num(&sfx_cfg["hook_gain_db"], num(&audio["opening_sfx_gain_db"], 4.0))
        },
        "transitions": {
            "enabled": sfx_cfg["transitions"].as_bool().unwrap_or(false) && !trans_path.is_empty(),
            "file": trans_file,
            "path": trans_path,
            "gain_db": num(&sfx_cfg["transition_gain_db"], -3.0)
        }
    });
    (bgm, sfx)
}

fn captions_block(channel_profile: &Value) -> Value {
    let c = &channel_profile["captions"];
    let mut style = CaptionStyle::from_value(c);
    // Legacy profiles: `one_word_bounce: true` without an explicit chunk size → 1 word per chunk.
    if c["words_per_chunk"].is_null() && c["one_word_bounce"].as_bool().unwrap_or(false) {
        style.words_per_chunk = 1;
    }
    style.enabled = c["enabled"].as_bool().unwrap_or(true);
    serde_json::to_value(&style).unwrap_or_default()
}

pub fn default_plan(pipeline: &str, channel_profile: &Value, source_path: &str, title: &str, layout_mode: &str) -> Value {
    let target_lufs = num(&channel_profile["audio"]["target_lufs"], -14.0);
    let min_sil = num(&channel_profile["pacing"]["min_silence_sec"], 0.40);
    let channel = channel_profile["channel_id"].as_str();
    let (bgm, sfx) = audio_blocks(channel_profile, channel);
    let captions = captions_block(channel_profile);

    if pipeline == "faceless_explainer" {
        json!({
            "pipeline": "faceless_explainer",
            "title": title,
            "voiceover_path": source_path,
            "audio": {"target_lufs": target_lufs, "true_peak_db": -1.5},
            "bgm": bgm,
            "sfx": sfx,
            "captions": captions,
            "visual": {"min_height": 1080, "min_sharpness": 45},
            "beats": [{"duration_sec": 3.0, "text": "Hook", "media_path": source_path, "bg_color": "#0b1320"}]
        })
    } else {
        json!({
            "pipeline": "vod_clip",
            "title": title,
            "source_path": source_path,
            "composition": {
                "mode": layout_mode,
                "split_ratio_top": num(&channel_profile["layout"]["split_ratio_top"], 0.44),
                "facecam_crop": {"x": 0, "y": 0, "w": 480, "h": 270},
                "gameplay_crop": {"x": 420, "y": 0, "w": 1080, "h": 1080}
            },
            "audio": {"target_lufs": target_lufs, "true_peak_db": -1.5},
            "bgm": bgm,
            "sfx": sfx,
            "captions": captions,
            "silence_trim": {"enabled": true, "min_silence_sec": min_sil, "keep_pad_sec": 0.08, "noise_db": -35.0},
            "words": {"spell": if channel_profile["spelling"].is_object() { channel_profile["spelling"].clone() } else { json!({}) }},
            "extras": crate::extras::Extras::of(&channel_profile["extras"]),
            "cuts": [{"start": 0.0, "end": 15.0, "speed": 1.0}]
        })
    }
}

/// Pieces of `[0, len)` to keep after removing silences ≥ `min_silence` (each shrunk by `pad`).
pub fn keep_pieces(len: f64, silences: &[(f64, f64)], min_silence: f64, pad: f64) -> Vec<(f64, f64)> {
    let mut removed: Vec<(f64, f64)> = silences
        .iter()
        .filter(|(s, e)| e - s >= min_silence.max(0.05))
        .map(|(s, e)| {
            let rs = if *s <= 0.0 { 0.0 } else { s + pad };
            let re = if *e >= len { len } else { e - pad };
            (rs.max(0.0), re.min(len))
        })
        .filter(|(s, e)| e > s)
        .collect();
    removed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut keep = Vec::new();
    let mut cursor = 0.0;
    for (s, e) in removed {
        if s > cursor {
            keep.push((cursor, s));
        }
        cursor = cursor.max(e);
    }
    if cursor < len {
        keep.push((cursor, len));
    }
    let keep: Vec<(f64, f64)> = keep.into_iter().filter(|(s, e)| e - s >= 0.12).collect();
    if keep.is_empty() { vec![(0.0, len)] } else { keep }
}

#[derive(Debug, Clone)]
pub struct CutSpec {
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    pub cut: Value,
    /// Kept pieces relative to `start`.
    pub pieces: Vec<(f64, f64)>,
}

impl CutSpec {
    pub fn segments(&self) -> Vec<Segment> {
        self.pieces
            .iter()
            .map(|(s, e)| Segment { src_start: self.start + s, src_end: self.start + e, speed: self.speed })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ducking {
    pub threshold: f64,
    pub ratio: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BgmSpec {
    pub path: String,
    pub volume: f64,
    pub ducking: Option<Ducking>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SfxSpec {
    pub path: String,
    pub at_sec: f64,
    pub gain_db: f64,
}

/// Where and how the pure argument builders write their output.
pub struct OutputSpec<'a> {
    pub ass_file: Option<&'a str>,
    /// Seconds to zoom in at, on the finished clip.
    pub zooms: &'a [f64],
    pub encoder: &'a [String],
    pub out: &'a str,
}

/// Everything the pure FFmpeg argument builder needs.
#[derive(Debug, Clone)]
pub struct AudioPost {
    pub target_lufs: f64,
    pub true_peak: f64,
    pub censor: Vec<(f64, f64)>,
    pub censor_mode: String,
    pub bgm: Option<BgmSpec>,
    pub sfx: Vec<SfxSpec>,
    pub voice: Option<VoiceLine>,
}

/// A spoken line laid over the clip; everything else drops down while it talks.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceLine {
    pub path: String,
    pub at_sec: f64,
    pub duration: f64,
}

fn voice_from_plan(plan: &Value) -> Option<VoiceLine> {
    let v = &plan["voice_line"];
    let path = v["path"].as_str().filter(|p| !p.is_empty() && Path::new(p).is_file())?;
    Some(VoiceLine { path: absolute(Path::new(path)).to_string_lossy().to_string(), at_sec: num(&v["at_sec"], 0.0).max(0.0), duration: num(&v["duration_sec"], 0.0).max(0.1) })
}

fn bgm_from_plan(plan: &Value) -> Option<BgmSpec> {
    let b = &plan["bgm"];
    let path = b["path"].as_str().unwrap_or("");
    if !b["enabled"].as_bool().unwrap_or(false) || path.is_empty() || !Path::new(path).exists() {
        return None;
    }
    let d = &b["ducking"];
    Some(BgmSpec {
        path: absolute(Path::new(path)).to_string_lossy().to_string(),
        volume: num(&b["volume"], 0.25).clamp(0.01, 1.5),
        ducking: if d["enabled"].as_bool().unwrap_or(true) {
            Some(Ducking {
                threshold: num(&d["threshold"], 0.04).clamp(0.001, 1.0),
                ratio: num(&d["ratio"], 8.0).clamp(1.0, 20.0),
                attack_ms: num(&d["attack_ms"], 20.0).clamp(0.01, 2000.0),
                release_ms: num(&d["release_ms"], 400.0).clamp(0.01, 9000.0),
            })
        } else {
            None
        },
    })
}

/// Hook SFX at 0s + optional transition SFX at every cut boundary (output timeline).
pub fn sfx_from_plan(plan: &Value, cut_starts_out: &[f64]) -> Vec<SfxSpec> {
    let mut out = Vec::new();
    let hook = &plan["sfx"]["hook"];
    let hp = hook["path"].as_str().unwrap_or("");
    if hook["enabled"].as_bool().unwrap_or(false) && !hp.is_empty() && Path::new(hp).exists() {
        out.push(SfxSpec { path: absolute(Path::new(hp)).to_string_lossy().to_string(), at_sec: 0.0, gain_db: num(&hook["gain_db"], 4.0) });
    }
    let tr = &plan["sfx"]["transitions"];
    let tp = tr["path"].as_str().unwrap_or("");
    if tr["enabled"].as_bool().unwrap_or(false) && !tp.is_empty() && Path::new(tp).exists() {
        for t in cut_starts_out.iter().skip(1) {
            out.push(SfxSpec { path: absolute(Path::new(tp)).to_string_lossy().to_string(), at_sec: (t - 0.12).max(0.0), gain_db: num(&tr["gain_db"], -3.0) });
        }
    }
    out
}

/// Append the shared audio post chain (censor → ducked BGM → SFX → limiter).
/// `extra_inputs` receives `-i` arguments for BGM / SFX; `next_input` is the next FFmpeg input index.
fn push_audio_post(fc: &mut Vec<String>, extra_inputs: &mut Vec<String>, mut next_input: usize, post: &AudioPost, total: f64) {
    fc.extend(captions::censor_filters(&post.censor, &post.censor_mode, total, "adialog", "aclean"));
    let mut cur = "aclean".to_string();

    if let Some(bgm) = &post.bgm {
        extra_inputs.extend(["-stream_loop".into(), "-1".into(), "-i".into(), bgm.path.clone()]);
        let bi = next_input;
        next_input += 1;
        fc.push(format!("[{bi}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,volume={:.3}[abgm]", bgm.volume));
        match &bgm.ducking {
            Some(d) => {
                fc.push(format!("[{cur}]asplit=2[adlg][asc]"));
                fc.push(format!(
                    "[abgm][asc]sidechaincompress=threshold={:.4}:ratio={:.2}:attack={:.2}:release={:.2}:makeup=1[aduck]",
                    d.threshold, d.ratio, d.attack_ms, d.release_ms
                ));
                fc.push("[adlg][aduck]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[amixed]".into());
            }
            None => fc.push(format!("[{cur}][abgm]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[amixed]")),
        }
        cur = "amixed".into();
    }

    if let Some(v) = &post.voice {
        extra_inputs.extend(["-i".into(), v.path.clone()]);
        let vi = next_input;
        next_input += 1;
        let (a, b, ms) = (v.at_sec, v.at_sec + v.duration, (v.at_sec * 1000.0).round() as i64);
        // Slide down just before the voice starts and back up just after it ends. The level is set
        // once per chunk of sound, and loudnorm ends on a chunk seconds long, so slice it up first.
        fc.push(format!("[{cur}]asetnsamples=n=480:p=0,volume=volume='1-0.78*clip((t-{a:.3}+0.15)/0.15,0,1)*clip(({b:.3}+0.3-t)/0.3,0,1)':eval=frame[aunder]"));
        fc.push(format!("[{vi}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,adelay={ms}|{ms}[avoice]"));
        fc.push("[aunder][avoice]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[aspoken]".into());
        cur = "aspoken".into();
    }

    if !post.sfx.is_empty() {
        let mut labels = vec![format!("[{cur}]")];
        for (k, s) in post.sfx.iter().enumerate() {
            extra_inputs.extend(["-i".into(), s.path.clone()]);
            let si = next_input;
            next_input += 1;
            let ms = (s.at_sec.max(0.0) * 1000.0).round() as i64;
            fc.push(format!(
                "[{si}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,volume={:.1}dB,adelay={ms}|{ms}[sfx{k}]",
                s.gain_db
            ));
            labels.push(format!("[sfx{k}]"));
        }
        fc.push(format!("{}amix=inputs={}:duration=first:dropout_transition=0:normalize=0[asfx]", labels.join(""), labels.len()));
        cur = "asfx".into();
    }
    let _ = next_input;
    fc.push(format!("[{cur}]alimiter=limit=0.89:level=0,aformat=sample_fmts=fltp:channel_layouts=stereo[aout]"));
}

fn layout_filter(i: usize, cut: &Value, comp: &Value) -> Vec<String> {
    let default_mode = comp["mode"].as_str().unwrap_or("full_action");
    let mode = cut["layout_mode"].as_str().unwrap_or(default_mode);
    let top_ratio = comp["split_ratio_top"].as_f64().unwrap_or(0.44).clamp(0.2, 0.8);
    let top_h = (((1920.0 * top_ratio) / 2.0).round() as i64) * 2;
    let bot_h = 1920 - top_h;
    let src = format!("vr{i}");
    let dst = format!("vseg{i}");
    if mode == "split_facecam" {
        let fcb = if cut["facecam_crop"].is_object() { &cut["facecam_crop"] } else { &comp["facecam_crop"] };
        let gpb = if cut["gameplay_crop"].is_object() { &cut["gameplay_crop"] } else { &comp["gameplay_crop"] };
        let g = |b: &Value, k: &str, d: i64| b[k].as_f64().map(|v| v.round() as i64).unwrap_or(d).max(0);
        let (fx, fy, fw, fh) = (g(fcb, "x", 0), g(fcb, "y", 0), g(fcb, "w", 480).max(16), g(fcb, "h", 270).max(16));
        let (gx, gy, gw, gh) = (g(gpb, "x", 420), g(gpb, "y", 0), g(gpb, "w", 1080).max(16), g(gpb, "h", 1080).max(16));
        vec![
            format!("[{src}]split=2[vt{i}][vb{i}]"),
            format!("[vt{i}]crop=min({fw}\\,iw):min({fh}\\,ih):min({fx}\\,iw-16):min({fy}\\,ih-16),scale=1080:{top_h}:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:{top_h}[top{i}]"),
            format!("[vb{i}]crop=min({gw}\\,iw):min({gh}\\,ih):min({gx}\\,iw-16):min({gy}\\,ih-16),scale=1080:{bot_h}:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:{bot_h}[bot{i}]"),
            format!("[top{i}][bot{i}]vstack=inputs=2,fps=60,setsar=1[{dst}]"),
        ]
    } else if mode == "fit" {
        // The whole picture (or one part of it) on a soft, darker copy of itself.
        let part = if cut["fit_crop"].is_object() { &cut["fit_crop"] } else { &comp["fit_crop"] };
        let g = |k: &str| part[k].as_f64().map(|v| v.round() as i64).unwrap_or(0).max(0);
        let crop = if part.is_object() && g("w") >= 16 && g("h") >= 16 { format!("crop=min({}\\,iw):min({}\\,ih):min({}\\,iw-16):min({}\\,ih-16),", g("w"), g("h"), g("x"), g("y")) } else { String::new() };
        vec![
            format!("[{src}]{crop}split=2[fb{i}][ff{i}]"),
            // Blurring a tiny copy and blowing it up looks the same and costs almost nothing.
            format!("[fb{i}]scale=108:192:force_original_aspect_ratio=increase,crop=108:192,boxblur=5:2,scale=1080:1920:flags=bicubic,eq=brightness=-0.10:saturation=0.9[bg{i}]"),
            format!("[ff{i}]scale=1080:1920:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos[fg{i}]"),
            format!("[bg{i}][fg{i}]overlay=(W-w)/2:(H-h)/2,fps=60,setsar=1[{dst}]"),
        ]
    } else {
        // Cut the tall slice out first: enlarging a whole wide picture to throw two thirds away is wasted work.
        let fx = if mode == "full_facecam" { cut["focus_x"].as_f64().or_else(|| comp["focus_x"].as_f64()).unwrap_or(0.5).clamp(0.0, 1.0) } else { 0.5 };
        vec![format!("[{src}]crop=min(iw\\,ih*9/16):min(ih\\,iw*16/9):(iw-ow)*{fx:.3}:(ih-oh)/2,scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,fps=60,setsar=1[{dst}]")]
    }
}

/// Sound that's missing from a recording becomes silence. Otherwise everything after the gap plays
/// too early, against the picture and against the bleeps.
const NO_GAPS: &str = "aresample=async=1:first_pts=0";

/// After joining cuts, loudnorm in newer FFmpeg stamps its sound with the wrong times, and every bleep
/// landed somewhere else. Its sound has no holes, so the clock is simply counted again.
const RECLOCK: &str = "aresample=48000,asetpts=N/SR/TB";

/// Pure FFmpeg argument builder for the `vod_clip` pipeline (unit-tested without media).
pub fn build_vod_args(plan: &Value, src: &str, has_audio: bool, cuts: &[CutSpec], post: &AudioPost, output: &OutputSpec<'_>) -> Vec<String> {
    let (ass_file, encoder, out) = (output.ass_file, output.encoder, output.out);
    let comp = &plan["composition"];
    let mut args: Vec<String> = ["-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1"].iter().map(|s| s.to_string()).collect();
    let mut fc: Vec<String> = Vec::new();
    let mut v_segs = Vec::new();
    let mut a_segs = Vec::new();
    let mut total = 0.0;

    for (i, c) in cuts.iter().enumerate() {
        args.extend(["-ss".into(), format!("{:.3}", c.start), "-t".into(), format!("{:.3}", (c.end - c.start).max(0.05)), "-i".into(), src.to_string()]);
        let m = c.pieces.len().max(1);
        let spd = c.speed;
        if m > 1 && has_audio {
            fc.push(format!("[{i}:a]{NO_GAPS},asplit={m}{}", (0..m).map(|j| format!("[as{i}_{j}]")).collect::<String>()));
        }
        // The picture goes through once: drop what was cut out and close the gaps. A chain of its own for
        // every piece would keep whole seconds of full-size frames waiting in memory (2.5 GB became 0.8).
        let keep: Vec<String> = c.pieces.iter().map(|(ps, pe)| format!("gte(t,{ps:.3})*lt(t,{pe:.3})")).collect();
        let mut before = 0.0;
        let gaps: String = c.pieces.iter().map(|(ps, pe)| {
            let gap = ps - std::mem::replace(&mut before, *pe);
            format!("-{gap:.3}*gte(T,{ps:.3})")
        }).collect();
        fc.push(format!("[{i}:v]select='{}',setpts='(T{gaps})/{spd:.3}/TB'[vr{i}]", keep.join("+")));
        fc.extend(layout_filter(i, &c.cut, comp));
        v_segs.push(format!("[vseg{i}]"));
        for (j, (ps, pe)) in c.pieces.iter().enumerate() {
            if has_audio {
                let ain = if m > 1 { format!("[as{i}_{j}]") } else { format!("[{i}:a]{NO_GAPS},") };
                // A hair of fade on every join, or each cut clicks.
                let soft = if m > 1 && pe - ps > 0.05 { format!("afade=t=in:d=0.008,afade=t=out:st={:.3}:d=0.008,", pe - ps - 0.008) } else { String::new() };
                fc.push(format!("{ain}atrim=start={ps:.3}:end={pe:.3},asetpts=PTS-STARTPTS,{soft}atempo={spd:.3}[aseg{i}_{j}]"));
                a_segs.push(format!("[aseg{i}_{j}]"));
            }
            total += (pe - ps) / spd;
        }
    }

    fc.push(format!("{}concat=n={}:v=1:a=0[vcat]", v_segs.join(""), v_segs.len()));
    let bar = plan["extras"]["bar"].as_bool().unwrap_or(false);
    let zoom = crate::extras::zoom_filter(output.zooms);
    let steps: Vec<String> = [(!zoom.is_empty()).then_some(zoom), ass_file.map(|f| format!("ass={f}")), Some("format=yuv420p".into())].into_iter().flatten().collect();
    fc.push(format!("[vcat]{}[{}]", steps.join(","), if bar { "vbar" } else { "vout" }));
    if bar {
        fc.extend(crate::extras::bar_filters("vbar", "vout", total, &CaptionStyle::from_value(&plan["captions"])));
    }
    if has_audio {
        fc.push(format!(
            "{}concat=n={}:v=0:a=1,loudnorm=I={:.1}:TP={:.1}:LRA=11,{RECLOCK}[adialog]",
            a_segs.join(""),
            a_segs.len(),
            post.target_lufs,
            post.true_peak
        ));
    } else {
        fc.push(format!("anullsrc=r=48000:cl=stereo,atrim=0:{total:.3},asetpts=PTS-STARTPTS[adialog]"));
    }
    let mut extra_inputs = Vec::new();
    let post = if has_audio { post.clone() } else { AudioPost { censor: Vec::new(), ..post.clone() } };
    push_audio_post(&mut fc, &mut extra_inputs, cuts.len(), &post, total);
    args.extend(extra_inputs);

    args.extend(["-filter_complex".into(), fc.join(";"), "-map".into(), "[vout]".into(), "-map".into(), "[aout]".into()]);
    args.extend(encoder.iter().cloned());
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-ar".into(), "48000".into(), "-movflags".into(), "+faststart".into(), out.to_string()]);
    args
}

/// `out_time_us=` / `out_time_ms=` (both microseconds) / `out_time=HH:MM:SS.micro` → seconds.
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let (k, v) = line.trim().split_once('=')?;
    match k {
        "out_time_us" | "out_time_ms" => v.trim().parse::<f64>().ok().filter(|x| *x >= 0.0).map(|us| us / 1_000_000.0),
        "out_time" => {
            let mut parts = v.trim().split(':');
            let h: f64 = parts.next()?.parse().ok()?;
            let m: f64 = parts.next()?.parse().ok()?;
            let s: f64 = parts.next()?.parse().ok()?;
            Some(h * 3600.0 + m * 60.0 + s)
        }
        _ => None,
    }
}

/// Windows allows about 32,000 characters for a whole command, and a long clip with many cuts needs more.
const LONGEST_GRAPH: usize = 20_000;

/// Where the filter graph is in the arguments, when it's too long to pass along.
fn long_graph(args: &[String]) -> Option<usize> {
    let at = args.iter().position(|a| a == "-filter_complex")? + 1;
    (args.get(at)?.len() > LONGEST_GRAPH).then_some(at)
}

/// The option that reads the filter graph from a file. FFmpeg 7 (libavfilter 10) brought a new one,
/// and later versions dropped the old one.
fn graph_file_option(version: &str) -> &'static str {
    let filters = version.lines().find_map(|l| l.trim().strip_prefix("libavfilter")).and_then(|l| l.trim().split('.').next()?.trim().parse::<u32>().ok());
    if filters.is_some_and(|v| v < 10) { "-filter_complex_script" } else { "-/filter_complex" }
}

/// The same arguments with the graph at `at` moved into a file, which is deleted when the path is dropped.
async fn graph_in_file(args: &[String], at: usize) -> Result<(Vec<String>, tempfile::TempPath), String> {
    let version = crate::util::tokio_cmd("ffmpeg").arg("-version").stdin(Stdio::null()).kill_on_drop(true).output().await;
    let version = version.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?.into_temp_path();
    std::fs::write(&file, &args[at]).map_err(|e| e.to_string())?;
    let mut args = args.to_vec();
    args[at - 1] = graph_file_option(&version).into();
    args[at] = absolute(&file).to_string_lossy().to_string();
    Ok((args, file))
}

/// Run FFmpeg, streaming progress (mapped into `[pct_from, pct_to]`) to the job feed.
pub async fn run_ffmpeg(args: &[String], cwd: Option<&Path>, expected: f64, ctx: &JobCtx, pct_from: f64, pct_to: f64, label: &str) -> Result<(), String> {
    // Kept until the end: the file goes away with it.
    let in_file = match long_graph(args) {
        Some(at) => Some(graph_in_file(args, at).await?),
        None => None,
    };
    let args = in_file.as_ref().map_or(args, |(a, _)| a.as_slice());
    let mut cmd = crate::util::tokio_cmd("ffmpeg");
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { format!("FFmpeg not found on PATH: {e}") } else { format!("FFmpeg couldn't start: {e}") })?;
    let stdout = child.stdout.take().ok_or("no ffmpeg stdout")?;
    let mut stderr = child.stderr.take().ok_or("no ffmpeg stderr")?;
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(t) = parse_progress_line(&line)
            && expected > 0.0 {
                let frac = (t / expected).clamp(0.0, 1.0);
                ctx.progress(pct_from + (pct_to - pct_from) * frac, &format!("{label} {:.0}%", frac * 100.0));
            }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let stderr_txt = err_task.await.unwrap_or_default();
    if !status.success() {
        let tail: String = stderr_txt.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(format!("FFmpeg failed: {tail}"));
    }
    Ok(())
}

/// Result of a render (stored on the clip version + shown in the Studio).
#[derive(Debug, Clone, Default)]
pub struct RenderReport {
    pub duration_sec: f64,
    pub segments: Vec<Segment>,
    pub words: Vec<Word>,
    pub captions: Value,
    pub censored: usize,
    pub loudness: Value,
}

impl RenderReport {
    pub fn to_json(&self) -> Value {
        json!({
            "duration_sec": (self.duration_sec * 100.0).round() / 100.0,
            "segments": self.segments.len(),
            "captions": self.captions,
            "censored_words": self.censored,
            "loudness": self.loudness
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Loudness correction
//
// Single-pass dynamic `loudnorm` undershoots badly on short, peaky speech (a −20 LUFS voice
// track typically lands near −17.5 LUFS instead of −14), and the final limiter can only lower
// levels. So every render is measured afterwards with `ebur128` and, when it misses the target
// by more than `LOUDNESS_TOLERANCE_LU`, its audio is re-encoded (video stream-copied) with a
// measured gain into a 4× oversampled true-peak limiter. Because the limiter swallows part of
// the gain, the gain is refined with a bracketed secant search over a few bounded passes.
// ---------------------------------------------------------------------------------------------

/// Integrated loudness must land within this many LU of the target.
pub const LOUDNESS_TOLERANCE_LU: f64 = 0.5;
/// Corrective encode passes before settling for the closest result.
const MAX_LOUDNESS_PASSES: usize = 6;
/// Never boost more than this (protects near-silent renders from turning noise into "speech").
const MAX_LOUDNESS_GAIN_DB: f64 = 24.0;
/// Below this the render is effectively silent (`anullsrc`, muted source) — leave it alone.
const SILENT_LUFS: f64 = -60.0;
/// AAC re-encoding adds inter-sample overshoot (~0.2 dB on speech, more on hard transients), so the
/// limiter starts this far below the ceiling and is lowered further if an encoded pass still overshoots.
const AAC_PEAK_HEADROOM_DB: f64 = 0.3;
/// Encoded true peak may exceed the requested ceiling by at most this much.
const TRUE_PEAK_TOLERANCE_DB: f64 = 0.1;

/// How far a measured result is from spec: LU off target, plus a heavy penalty per dB of
/// true peak over the ceiling. 0 = perfect; used to pick the best corrective pass.
pub fn loudness_miss(lufs: f64, tp: f64, target: f64, true_peak: f64) -> f64 {
    (lufs - target).abs() + 2.0 * (tp - true_peak - TRUE_PEAK_TOLERANCE_DB).max(0.0)
}

/// Audio filter for one corrective pass: gain, then a true-peak limiter at `true_peak` dBTP
/// (oversampled to 192 kHz so inter-sample peaks are caught), back to 48 kHz stereo.
pub fn loudness_fix_filter(gain_db: f64, true_peak: f64) -> String {
    let limit = 10f64.powf(true_peak.clamp(-9.0, 0.0) / 20.0);
    format!(
        "aresample=192000,volume={gain_db:.2}dB,alimiter=limit={limit:.4}:attack=5:release=50:level=0,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo"
    )
}

/// Next gain to try given the `(gain_db, measured_lufs)` history (first entry = the untouched
/// render at 0 dB). Once the target is bracketed (one pass too quiet, one too loud) this
/// interpolates inside the bracket, kept 15% away from either end so it always converges.
/// Before that it extrapolates with a secant whose slope is clamped to [0.35, 1.0]: the limiter
/// only ever makes an extra dB of gain worth *less* than 1 LU, never more.
pub fn next_loudness_gain(history: &[(f64, f64)], target: f64) -> f64 {
    let Some(&(g1, l1)) = history.last() else { return 0.0 };
    let below = history.iter().filter(|p| p.1 < target).max_by(|a, b| a.0.total_cmp(&b.0));
    let above = history.iter().filter(|p| p.1 > target).min_by(|a, b| a.0.total_cmp(&b.0));
    if let (Some(&(g_lo, l_lo)), Some(&(g_hi, l_hi))) = (below, above)
        && g_hi > g_lo
        && l_hi > l_lo
    {
        let w = g_hi - g_lo;
        let g = g_lo + (target - l_lo) * w / (l_hi - l_lo);
        return g.clamp(g_lo + 0.15 * w, g_hi - 0.15 * w);
    }
    let slope = match history.len() {
        0 | 1 => 1.0,
        n => {
            let (g0, l0) = history[n - 2];
            if (g1 - g0).abs() < 1e-6 { 1.0 } else { ((l1 - l0) / (g1 - g0)).clamp(0.35, 1.0) }
        }
    };
    (g1 + (target - l1) / slope).clamp(-MAX_LOUDNESS_GAIN_DB, MAX_LOUDNESS_GAIN_DB)
}

/// Measure integrated loudness (LUFS) and true peak (dBTP) of the first audio stream.
async fn measure_loudness(path: &Path) -> Option<(f64, f64)> {
    let out = crate::util::tokio_cmd("ffmpeg")
        .args(["-hide_banner", "-nostats", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-af", "ebur128=peak=true", "-f", "null", "-"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let (i, _, peak) = crate::probes::parse_ebur128_summary(&String::from_utf8_lossy(&out.stderr));
    Some((i?, peak.unwrap_or(0.0)))
}

async fn ffmpeg_quiet(args: &[String]) -> Result<(), String> {
    let out = crate::util::tokio_cmd("ffmpeg").args(args).stdin(Stdio::null()).kill_on_drop(true).output().await.map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().rev().take(4).collect::<Vec<_>>().join(" | "))
    }
}

/// Bring `out_mp4`'s audio to `target` LUFS (±`LOUDNESS_TOLERANCE_LU`) without exceeding
/// `true_peak` dBTP. Never fails the render: on any problem the original file is kept.
async fn correct_loudness(out_mp4: &Path, target: f64, true_peak: f64, ctx: &JobCtx) -> Value {
    let Some((start, start_tp)) = measure_loudness(out_mp4).await else {
        return json!({"target_lufs": target, "skipped": "could not measure"});
    };
    let base = json!({"target_lufs": target, "true_peak_db": true_peak, "measured_before": start, "true_peak_before": start_tp});
    let in_spec = |l: f64, tp: f64| (l - target).abs() <= LOUDNESS_TOLERANCE_LU && tp <= true_peak + TRUE_PEAK_TOLERANCE_DB;
    if start < SILENT_LUFS {
        return json!({"measured": start, "skipped": "silent audio", "passes": 0, "target_lufs": target});
    }
    if in_spec(start, start_tp) {
        let mut v = base;
        v["measured"] = json!(start);
        v["true_peak"] = json!(start_tp);
        v["passes"] = json!(0);
        return v;
    }

    ctx.step(&format!("Loudness {start:.1} LUFS → correcting to {target:.1} LUFS..."));
    let stem = out_mp4.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "render".into());
    let dir = out_mp4.parent().map(Path::to_path_buf).unwrap_or_default();
    let pass_file = |k: usize| dir.join(format!("{stem}.loudfix{k}.m4a"));
    let mut history = vec![(0.0, start)];
    // (miss, pass index, lufs, tp) of the best corrective pass so far.
    let mut best: Option<(f64, usize, f64, f64)> = None;
    let mut gain = next_loudness_gain(&history, target);
    let mut ceiling = true_peak - AAC_PEAK_HEADROOM_DB;
    for k in 0..MAX_LOUDNESS_PASSES {
        ctx.progress(86.0 + k as f64, &format!("Loudness pass {}", k + 1));
        let args: Vec<String> = vec![
            "-y".into(), "-hide_banner".into(), "-loglevel".into(), "error".into(), "-i".into(), out_mp4.to_string_lossy().into(),
            "-map".into(), "0:a:0".into(), "-vn".into(), "-af".into(), loudness_fix_filter(gain, ceiling),
            "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-ar".into(), "48000".into(), pass_file(k).to_string_lossy().into(),
        ];
        if let Err(e) = ffmpeg_quiet(&args).await {
            tracing::warn!(error = %e, "loudness correction pass failed — keeping original audio");
            break;
        }
        let Some((lufs, tp)) = measure_loudness(&pass_file(k)).await else { break };
        let miss = loudness_miss(lufs, tp, target, true_peak);
        if best.is_none_or(|b| miss < b.0) {
            best = Some((miss, k, lufs, tp));
        }
        if in_spec(lufs, tp) {
            break;
        }
        if tp > true_peak + TRUE_PEAK_TOLERANCE_DB && ceiling > true_peak - 6.0 {
            // The encoder overshot the limiter: lower the ceiling by the excess and retry the
            // same gain. Earlier points were measured under the old ceiling, so drop them.
            ceiling -= tp - true_peak + 0.1;
            history.truncate(1);
            continue;
        }
        history.push((gain, lufs));
        let next = next_loudness_gain(&history, target);
        if (next - gain).abs() < 0.05 {
            break; // limiter-bound: more gain no longer moves the needle
        }
        gain = next;
    }

    let mut report = base;
    match best {
        Some((miss, k, lufs, tp)) if miss < loudness_miss(start, start_tp, target, true_peak) => {
            let muxed = dir.join(format!("{stem}.loudfix.mp4"));
            let args: Vec<String> = vec![
                "-y".into(), "-hide_banner".into(), "-loglevel".into(), "error".into(),
                "-i".into(), out_mp4.to_string_lossy().into(), "-i".into(), pass_file(k).to_string_lossy().into(),
                "-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into(), "-c".into(), "copy".into(),
                "-movflags".into(), "+faststart".into(), muxed.to_string_lossy().into(),
            ];
            match ffmpeg_quiet(&args).await.and_then(|_| std::fs::rename(&muxed, out_mp4).map_err(|e| e.to_string())) {
                Ok(()) => {
                    report["measured"] = json!(lufs);
                    report["true_peak"] = json!(tp);
                    report["passes"] = json!(k + 1);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "loudness remux failed — keeping original audio");
                    let _ = std::fs::remove_file(&muxed);
                    report["measured"] = json!(start);
                    report["error"] = json!(e);
                }
            }
        }
        _ => {
            report["measured"] = json!(start);
            report["passes"] = json!(0);
        }
    }
    for k in 0..MAX_LOUDNESS_PASSES {
        let _ = std::fs::remove_file(pass_file(k));
    }
    report
}

/// Transcribe `media`, remap onto the output timeline, write `<out>.ass` and compute censor intervals.
async fn prepare_captions(plan: &Value, media: &Path, segments: &[Segment], out_mp4: &Path, ctx: &JobCtx) -> (Option<PathBuf>, Vec<(f64, f64)>, Vec<Word>, Value) {
    let mut style = CaptionStyle::from_value(&plan["captions"]);
    let wants = plan["captions"]["enabled"].as_bool().unwrap_or(false);
    // `bleep_wanted` next to `skipped` or `error` means swearing may still be heard in this clip.
    let bleep = style.censor;
    if !wants && !bleep {
        return (None, Vec::new(), Vec::new(), json!({"enabled": false, "bleep_wanted": false}));
    }
    let missing = match (wants, bleep) {
        (true, true) => "it has no captions and swearing isn't bleeped",
        (true, false) => "it has no captions",
        _ => "swearing isn't bleeped",
    };
    if !captions::stt_configured() {
        return (None, Vec::new(), Vec::new(), json!({"enabled": wants, "bleep_wanted": bleep, "skipped": format!("There was no listener when this clip was made, so {missing}.")}));
    }
    ctx.step("Transcribing speech (word-level timestamps)...");
    let from = segments.iter().map(|s| s.src_start).fold(f64::MAX, f64::min);
    let to = segments.iter().map(|s| s.src_end).fold(0.0, f64::max);
    match captions::transcribe_part(media, from.min(to), to).await {
        Ok(t) => {
            let edits = crate::script::Edits::of(plan);
            style.language = captions::language_code(&t.language).unwrap_or_default().into();
            edits.allow(&mut style);
            let words = captions::map_words_to_timeline(&captions::without_tails(edits.respell(&t.words)), segments);
            let intervals = edits.bleeps(&t.words, segments, &style);
            let mut ass_path = None;
            if wants && !words.is_empty() {
                let p = out_mp4.with_extension("ass");
                if std::fs::write(&p, crate::looks::with_own_font(captions::build_ass(&words, &style), &style.font)).is_ok() {
                    ass_path = Some(p);
                }
            }
            let info = json!({
                "enabled": wants,
                "bleep_wanted": bleep,
                "engine": t.engine,
                "language": t.language,
                "words": words.len(),
                "style": style.mode,
                "censored": intervals.len(),
                "censor_mode": style.censor_mode
            });
            (ass_path, intervals, words, info)
        }
        Err(e) => {
            tracing::warn!(error = %e, "captions skipped");
            (None, Vec::new(), Vec::new(), json!({"enabled": wants, "bleep_wanted": bleep, "error": format!("The listener didn't work for this clip, so {missing}."), "detail": e}))
        }
    }
}

/// Put the opening words on screen, over the captions if there are any.
fn add_opener(plan: &Value, language: String, ass: Option<PathBuf>, out_mp4: &Path) -> Option<PathBuf> {
    let text = plan["opener"]["text"].as_str().map(str::trim).unwrap_or("");
    if text.is_empty() {
        return ass;
    }
    let style = CaptionStyle { language, ..CaptionStyle::from_value(&plan["captions"]) };
    let base = ass.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| crate::looks::with_own_font(captions::build_ass(&[], &style), &style.font));
    let path = ass.clone().unwrap_or_else(|| out_mp4.with_extension("ass"));
    match std::fs::write(&path, captions::with_opener(&base, text, num(&plan["opener"]["sec"], crate::titles::OPENER_SEC).clamp(0.5, 10.0), &style)) {
        Ok(()) => Some(path),
        Err(e) => {
            tracing::warn!(error = %e, "opening words skipped");
            ass
        }
    }
}

fn add_name(plan: &Value, name: &str, total: f64, ass: Option<PathBuf>, out_mp4: &Path) -> Option<PathBuf> {
    let style = CaptionStyle::from_value(&plan["captions"]);
    let base = ass.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| crate::looks::with_own_font(captions::build_ass(&[], &style), &style.font));
    let path = ass.clone().unwrap_or_else(|| out_mp4.with_extension("ass"));
    std::fs::write(&path, crate::extras::with_name(&base, name, &plan["composition"], total, &style)).ok().map(|()| path).or(ass)
}

fn post_from_plan(plan: &Value, censor: Vec<(f64, f64)>, sfx: Vec<SfxSpec>) -> AudioPost {
    AudioPost {
        target_lufs: num(&plan["audio"]["target_lufs"], -14.0).clamp(-30.0, -6.0),
        true_peak: num(&plan["audio"]["true_peak_db"], -1.5).clamp(-9.0, 0.0),
        censor,
        censor_mode: CaptionStyle::from_value(&plan["captions"]).censor_mode,
        bgm: bgm_from_plan(plan),
        sfx,
        voice: voice_from_plan(plan),
    }
}

/// Render an edit plan to `out_mp4`, streaming progress into `ctx`.
pub async fn render_plan(plan: &Value, out_mp4: &Path, ctx: &JobCtx) -> Result<RenderReport, String> {
    let out_mp4 = absolute(out_mp4);
    if let Some(parent) = out_mp4.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if plan["pipeline"].as_str() == Some("faceless_explainer") {
        render_faceless(plan, &out_mp4, ctx).await
    } else {
        render_vod_clip(plan, &out_mp4, ctx).await
    }
}

async fn render_vod_clip(plan: &Value, out_mp4: &Path, ctx: &JobCtx) -> Result<RenderReport, String> {
    let src = absolute(Path::new(plan["source_path"].as_str().unwrap_or("")));
    if !src.is_file() {
        return Err(format!("Source video not found: {}", src.display()));
    }
    let src_c = src.clone();
    let (has_audio, src_dur) = tokio::task::spawn_blocking(move || (has_audio_stream(&src_c), media_duration(&src_c)))
        .await
        .map_err(|e| e.to_string())?;

    let raw_cuts = plan["cuts"].as_array().cloned().unwrap_or_else(|| vec![json!({"start": 0.0, "end": 15.0, "speed": 1.0})]);
    let trim = &plan["silence_trim"];
    let trim_on = has_audio && trim["enabled"].as_bool().unwrap_or(false);
    let min_sil = num(&trim["min_silence_sec"], 0.4).clamp(0.12, 5.0);
    let pad = num(&trim["keep_pad_sec"], 0.08).clamp(0.0, 0.5);
    let noise = num(&trim["noise_db"], -35.0).clamp(-80.0, -10.0);

    let crossed = crate::script::Edits::of(plan).cut;
    ctx.step("Planning cuts & silence trim...");
    let mut cuts: Vec<CutSpec> = Vec::new();
    for cut in raw_cuts {
        let start = num(&cut["start"], 0.0).max(0.0);
        let mut end = num(&cut["end"], start + 10.0);
        if src_dur > 0.0 {
            end = end.min(src_dur);
        }
        if end - start < 0.1 {
            continue;
        }
        let speed = num(&cut["speed"], 1.0).clamp(0.5, 2.0);
        let len = end - start;
        let pieces = if trim_on {
            let s2 = src.clone();
            let sil = tokio::task::spawn_blocking(move || detect_silences(&s2, start, end, noise, min_sil)).await.unwrap_or_default();
            keep_pieces(len, &sil, min_sil, pad)
        } else {
            vec![(0.0, len)]
        };
        let pieces = crate::script::without(pieces, &crossed.iter().map(|(a, b)| (a - start, b - start)).collect::<Vec<_>>());
        if pieces.is_empty() {
            continue;
        }
        cuts.push(CutSpec { start, end, speed, cut, pieces });
    }
    if cuts.is_empty() {
        return Err("Edit plan has no valid cuts inside the source duration".into());
    }
    let segments: Vec<Segment> = cuts.iter().flat_map(|c| c.segments()).collect();
    let total: f64 = segments.iter().map(|s| s.out_len()).sum();
    // The voice follows its moment when the clip was cut differently.
    let voice_at = voice_from_plan(plan).map(|_| crate::learning::voice_start(plan, &segments)).transpose()?;

    let (ass, censor, words, cap_info) = if has_audio {
        prepare_captions(plan, &src, &segments, out_mp4, ctx).await
    } else {
        // Nobody can swear in a video without sound, so nothing is missing.
        (None, Vec::new(), Vec::new(), json!({"enabled": plan["captions"]["enabled"].as_bool().unwrap_or(false), "bleep_wanted": false, "words": 0}))
    };
    let language = cap_info["language"].as_str().and_then(captions::language_code).map(String::from).or_else(|| captions::language_of(&src));
    let ass = add_opener(plan, language.unwrap_or_default(), ass, out_mp4);
    let extras = crate::extras::Extras::of(&plan["extras"]);
    let ass = if extras.name.is_empty() { ass } else { add_name(plan, &extras.name, total, ass, out_mp4) };
    let zooms = if extras.zoom && has_audio { crate::extras::big_moments(&src, &segments).await } else { Vec::new() };
    let mut cut_starts = Vec::new();
    let mut acc = 0.0;
    for c in &cuts {
        cut_starts.push(acc);
        acc += c.segments().iter().map(|s| s.out_len()).sum::<f64>();
    }
    let censored = censor.len();
    let mut post = post_from_plan(plan, censor, sfx_from_plan(plan, &cut_starts));
    if let (Some(v), Some(at)) = (post.voice.as_mut(), voice_at) {
        v.at_sec = at;
    }

    let ass_name = ass.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    let args = build_vod_args(plan, &src.to_string_lossy(), has_audio, &cuts, &post, &OutputSpec { ass_file: ass_name.as_deref(), zooms: &zooms, encoder: &BEST_ENCODER, out: &out_mp4.to_string_lossy() });
    let cwd = ass.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    ctx.step(&format!("Rendering {:.1}s vertical clip with {} ...", total, encoder_name()));
    if let Err(first_err) = run_ffmpeg(&args, cwd.as_deref(), total, ctx, 15.0, 85.0, "Rendering").await {
        if encoder_name() != "libx264" {
            tracing::warn!(encoder = %encoder_name(), error = %first_err, "hardware encoder failed (session limit or legacy GPU) — falling back cleanly to libx264");
            ctx.step("Hardware encoder failed — falling back to CPU libx264...");
            let fb_args = build_vod_args(plan, &src.to_string_lossy(), has_audio, &cuts, &post, &OutputSpec { ass_file: ass_name.as_deref(), zooms: &zooms, encoder: &X264.map(String::from), out: &out_mp4.to_string_lossy() });
            run_ffmpeg(&fb_args, cwd.as_deref(), total, ctx, 15.0, 85.0, "Rendering (CPU fallback)").await?;
        } else {
            return Err(first_err);
        }
    }
    let loudness = if has_audio { correct_loudness(out_mp4, post.target_lufs, post.true_peak, ctx).await } else { json!({"skipped": "source has no audio"}) };

    Ok(RenderReport { duration_sec: total, segments, words, captions: cap_info, censored, loudness })
}

fn is_image(p: &Path) -> bool {
    crate::util::has_extension(p, &["jpg", "jpeg", "png", "webp", "bmp"])
}

/// Pure argument builder for the faceless pipeline.
pub fn build_faceless_args(plan: &Value, beats: &[(f64, Option<String>, String)], voiceover: Option<&str>, post: &AudioPost, output: &OutputSpec<'_>) -> Vec<String> {
    let (ass_file, encoder, out) = (output.ass_file, output.encoder, output.out);
    let mut args: Vec<String> = ["-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1"].iter().map(|s| s.to_string()).collect();
    let mut fc = Vec::new();
    let mut v_segs = Vec::new();
    let mut in_idx = 0usize;
    let mut total = 0.0;
    for (bi, (dur, media, color)) in beats.iter().enumerate() {
        total += dur;
        match media {
            Some(mp) => {
                if is_image(Path::new(mp)) {
                    args.extend(["-loop".into(), "1".into(), "-t".into(), format!("{dur:.3}"), "-i".into(), mp.clone()]);
                } else {
                    args.extend(["-stream_loop".into(), "-1".into(), "-t".into(), format!("{dur:.3}"), "-i".into(), mp.clone()]);
                }
                fc.push(format!(
                    "[{in_idx}:v]trim=0:{dur:.3},setpts=PTS-STARTPTS,scale=1080:1920:force_original_aspect_ratio=increase:flags=lanczos,crop=1080:1920,fps=30,setsar=1[vb{bi}]"
                ));
                in_idx += 1;
            }
            None => fc.push(format!("color=c={}:s=1080x1920:r=30:d={dur:.3},setsar=1[vb{bi}]", color.replace('#', "0x"))),
        }
        v_segs.push(format!("[vb{bi}]"));
    }
    fc.push(format!("{}concat=n={}:v=1:a=0[vcat]", v_segs.join(""), v_segs.len()));
    match ass_file {
        Some(f) => fc.push(format!("[vcat]ass={f},format=yuv420p[vout]")),
        None => fc.push("[vcat]format=yuv420p[vout]".into()),
    }
    match voiceover {
        Some(vo) => {
            args.extend(["-i".into(), vo.to_string()]);
            fc.push(format!(
                "[{in_idx}:a]aresample=48000,apad,atrim=0:{total:.3},loudnorm=I={:.1}:TP={:.1}:LRA=11,{RECLOCK}[adialog]",
                post.target_lufs, post.true_peak
            ));
            in_idx += 1;
        }
        None => fc.push(format!("anullsrc=r=48000:cl=stereo,atrim=0:{total:.3},asetpts=PTS-STARTPTS[adialog]")),
    }
    let mut extra = Vec::new();
    let post = if voiceover.is_some() { post.clone() } else { AudioPost { censor: Vec::new(), ..post.clone() } };
    push_audio_post(&mut fc, &mut extra, in_idx, &post, total);
    args.extend(extra);
    let _ = plan;
    args.extend(["-filter_complex".into(), fc.join(";"), "-map".into(), "[vout]".into(), "-map".into(), "[aout]".into()]);
    args.extend(encoder.iter().cloned());
    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-ar".into(), "48000".into(), "-t".into(), format!("{total:.3}"), "-movflags".into(), "+faststart".into(), out.to_string()]);
    args
}

async fn render_faceless(plan: &Value, out_mp4: &Path, ctx: &JobCtx) -> Result<RenderReport, String> {
    let raw = plan["beats"].as_array().cloned().unwrap_or_else(|| vec![json!({"duration_sec": 4.0, "media_path": "", "bg_color": "#0b1320"})]);
    let vo_path = plan["voiceover_path"].as_str().filter(|p| !p.is_empty()).map(|p| absolute(Path::new(p)));
    let vo = match vo_path {
        Some(p) if p.is_file() => {
            let p2 = p.clone();
            let (has_a, d) = tokio::task::spawn_blocking(move || (has_audio_stream(&p2), media_duration(&p2))).await.map_err(|e| e.to_string())?;
            if has_a { Some((p, d)) } else { None }
        }
        _ => None,
    };
    let mut beats: Vec<(f64, Option<String>, String)> = raw
        .iter()
        .map(|b| {
            let dur = num(&b["duration_sec"], 3.5).max(0.8);
            let mp = b["media_path"].as_str().filter(|p| !p.is_empty() && Path::new(p).is_file()).map(|p| absolute(Path::new(p)).to_string_lossy().to_string());
            (dur, mp, b["bg_color"].as_str().unwrap_or("#0f172a").to_string())
        })
        .collect();
    let mut total: f64 = beats.iter().map(|b| b.0).sum();
    if let Some((_, vo_dur)) = &vo
        && *vo_dur > total {
            if let Some(last) = beats.last_mut() {
                last.0 += vo_dur - total;
            }
            total = *vo_dur;
        }
    let segments = vec![Segment { src_start: 0.0, src_end: total, speed: 1.0 }];
    let (ass, censor, words, cap_info) = match &vo {
        Some((p, _)) => prepare_captions(plan, p, &segments, out_mp4, ctx).await,
        None => (None, Vec::new(), Vec::new(), json!({"enabled": false, "bleep_wanted": false, "skipped": "No voiceover audio"})),
    };
    let censored = censor.len();
    let post = post_from_plan(plan, censor, sfx_from_plan(plan, &[0.0]));
    let ass_name = ass.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    let vo_str = vo.as_ref().map(|(p, _)| p.to_string_lossy().to_string());
    let args = build_faceless_args(plan, &beats, vo_str.as_deref(), &post, &OutputSpec { ass_file: ass_name.as_deref(), zooms: &[], encoder: &BEST_ENCODER, out: &out_mp4.to_string_lossy() });
    let cwd = ass.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    ctx.step(&format!("Rendering {total:.1}s faceless explainer..."));
    run_ffmpeg(&args, cwd.as_deref(), total, ctx, 15.0, 85.0, "Rendering").await?;
    let loudness = correct_loudness(out_mp4, post.target_lufs, post.true_peak, ctx).await;
    Ok(RenderReport { duration_sec: total, segments, words, captions: cap_info, censored, loudness })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post() -> AudioPost {
        AudioPost { target_lufs: -14.0, true_peak: -1.5, censor: vec![], censor_mode: "bleep".into(), bgm: None, sfx: vec![], voice: None }
    }

    #[test]
    fn keep_pieces_removes_long_silences_with_padding() {
        let pieces = keep_pieces(10.0, &[(2.0, 3.0), (5.0, 5.2), (9.0, 10.0)], 0.4, 0.1);
        assert_eq!(pieces, vec![(0.0, 2.1), (2.9, 9.1)]);
        assert_eq!(keep_pieces(5.0, &[], 0.4, 0.1), vec![(0.0, 5.0)]);
        assert_eq!(keep_pieces(5.0, &[(0.0, 5.0)], 0.4, 0.1), vec![(0.0, 5.0)], "never returns an empty edit");
        assert_eq!(keep_pieces(6.0, &[(0.0, 1.0)], 0.4, 0.1), vec![(1.0 - 0.1, 6.0)]);
    }

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress_line("out_time_us=2500000"), Some(2.5));
        assert_eq!(parse_progress_line("out_time_ms=1000000"), Some(1.0));
        assert_eq!(parse_progress_line("out_time=00:01:02.500000"), Some(62.5));
        assert_eq!(parse_progress_line("out_time_us=N/A"), None);
        assert_eq!(parse_progress_line("progress=end"), None);
    }

    fn cut(start: f64, end: f64, pieces: Vec<(f64, f64)>) -> CutSpec {
        CutSpec { start, end, speed: 1.0, cut: json!({}), pieces }
    }

    #[test]
    fn vod_args_seek_per_cut_and_split_pieces() {
        let plan = json!({"composition": {"mode": "split_facecam"}});
        let cuts = vec![cut(100.0, 110.0, vec![(0.0, 4.0), (5.0, 10.0)]), cut(200.0, 205.0, vec![(0.0, 5.0)])];
        let args = build_vod_args(&plan, "/src.mp4", true, &cuts, &post(), &OutputSpec { ass_file: Some("cap.ass"), zooms: &[], encoder: &["-c:v".into(), "libx264".into()], out: "/out.mp4" });
        let joined = args.join(" ");
        assert!(joined.contains("-ss 100.000 -t 10.000 -i /src.mp4"));
        assert!(joined.contains("-ss 200.000 -t 5.000 -i /src.mp4"));
        let fc = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(fc.contains("[0:v]select='gte(t,0.000)*lt(t,4.000)+gte(t,5.000)*lt(t,10.000)',setpts='(T-0.000*gte(T,0.000)-1.000*gte(T,5.000))/1.000/TB'[vr0]"), "{fc}");
        assert!(fc.contains("[0:a]aresample=async=1:first_pts=0,asplit=2[as0_0][as0_1];") && fc.contains("[1:a]aresample=async=1:first_pts=0,atrim="));
        assert!(fc.contains("[vseg0][vseg1]concat=n=2:v=1:a=0[vcat]"));
        assert!(fc.contains("[aseg0_0][aseg0_1][aseg1_0]concat=n=3:v=0:a=1"));
        assert!(fc.contains("[vcat]ass=cap.ass,format=yuv420p[vout]"));
        assert!(fc.contains("vstack=inputs=2"));
        assert!(fc.contains("loudnorm=I=-14.0:TP=-1.5"));
        assert!(fc.ends_with("[aout]"));
        assert!(args.last().unwrap() == "/out.mp4");
    }

    #[test]
    fn nothing_is_enlarged_only_to_be_thrown_away() {
        let of = |mode: &str| layout_filter(0, &json!({}), &json!({"mode": mode, "focus_x": 0.8})).join(";");
        for (mode, at) in [("full_action", "0.500"), ("full_facecam", "0.800")] {
            let f = of(mode);
            assert!(f.contains(&format!("(iw-ow)*{at}")), "{f}");
            assert!(f.find("crop=min(iw").unwrap() < f.find("scale=1080:1920").unwrap(), "{f}");
        }
        for enc in [X264.as_slice(), NVENC.as_slice()] {
            assert!(enc.join(" ").contains("-maxrate 20M -bufsize 40M"));
        }
    }

    #[test]
    fn a_graph_too_long_for_windows_goes_through_a_file() {
        let plan = json!({"composition": {"mode": "full_action"}});
        let args = |n: usize| {
            let pieces = (0..n).map(|i| (i as f64 * 2.0, i as f64 * 2.0 + 1.5)).collect();
            build_vod_args(&plan, "/src.mp4", true, &[cut(0.0, 600.0, pieces)], &post(), &OutputSpec { ass_file: None, zooms: &[], encoder: &[], out: "/out.mp4" })
        };
        assert_eq!(long_graph(&args(3)), None);
        let long = args(300);
        assert!(long[long_graph(&long).unwrap()].contains("select="));

        assert_eq!(graph_file_option("ffmpeg version 6.1.1\nlibavfilter     9. 12.100 /  9. 12.100\n"), "-filter_complex_script");
        assert_eq!(graph_file_option("ffmpeg version 7.0\nlibavfilter    10.  1.100 / 10.  1.100\n"), "-/filter_complex");
        assert_eq!(graph_file_option("ffmpeg version N-120000-g1234567\n"), "-/filter_complex");
    }

    #[test]
    fn vod_args_duck_bgm_and_sfx_and_bleep() {
        let plan = json!({"composition": {"mode": "full_action"}});
        let cuts = vec![cut(0.0, 8.0, vec![(0.0, 8.0)])];
        let p = AudioPost {
            censor: vec![(1.0, 1.5)],
            bgm: Some(BgmSpec { path: "/bgm.mp3".into(), volume: 0.3, ducking: Some(Ducking { threshold: 0.04, ratio: 8.0, attack_ms: 20.0, release_ms: 400.0 }) }),
            sfx: vec![SfxSpec { path: "/hit.wav".into(), at_sec: 0.0, gain_db: 4.0 }],
            ..post()
        };
        let args = build_vod_args(&plan, "/src.mp4", true, &cuts, &p, &OutputSpec { ass_file: None, zooms: &[], encoder: &[], out: "/out.mp4" });
        let joined = args.join(" ");
        assert!(joined.contains("-stream_loop -1 -i /bgm.mp3"));
        assert!(joined.contains("-i /hit.wav"));
        let fc = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(fc.contains("[1:a]aresample=48000"), "BGM is input #1 after the single cut");
        assert!(fc.contains("sidechaincompress=threshold=0.0400:ratio=8.00:attack=20.00:release=400.00"));
        assert!(fc.contains("[2:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,volume=4.0dB,adelay=0|0[sfx0]"));
        assert!(fc.contains("sine=frequency=1000"));
        assert!(fc.contains("[aclean]asplit=2[adlg][asc]"));
    }

    #[test]
    fn silent_source_uses_anullsrc_and_skips_censor() {
        let plan = json!({});
        let cuts = vec![cut(0.0, 3.0, vec![(0.0, 3.0)])];
        let p = AudioPost { censor: vec![(1.0, 2.0)], ..post() };
        let args = build_vod_args(&plan, "/s.mp4", false, &cuts, &p, &OutputSpec { ass_file: None, zooms: &[], encoder: &[], out: "/o.mp4" });
        let fc = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(fc.contains("anullsrc=r=48000:cl=stereo,atrim=0:3.000"));
        assert!(!fc.contains("sine="));
        assert!(!fc.contains("[0:a]"));
    }

    #[test]
    fn faceless_args_loop_images_and_mix_voiceover() {
        let beats = vec![(2.0, Some("/a.png".to_string()), "#000".to_string()), (3.0, None, "#112233".to_string())];
        let args = build_faceless_args(&json!({}), &beats, Some("/vo.wav"), &post(), &OutputSpec { ass_file: None, zooms: &[], encoder: &[], out: "/o.mp4" });
        let joined = args.join(" ");
        assert!(joined.contains("-loop 1 -t 2.000 -i /a.png"));
        assert!(joined.contains("-i /vo.wav"));
        let fc = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(fc.contains("color=c=0x112233"));
        assert!(fc.contains("[1:a]aresample=48000,apad,atrim=0:5.000"));
    }

    #[test]
    fn loudness_fix_filter_limits_true_peak_oversampled() {
        let f = loudness_fix_filter(6.1, -1.5);
        assert!(f.starts_with("aresample=192000,volume=6.10dB,alimiter=limit=0.8414:"), "{f}");
        assert!(f.contains("level=0") && f.contains("aresample=48000"));
        assert!(f.ends_with("channel_layouts=stereo"));
        // out-of-range ceilings are clamped (alimiter rejects limit > 1)
        assert!(loudness_fix_filter(0.0, 3.0).contains("limit=1.0000"));
    }

    /// Replays real measurements: a −20.1 LUFS TTS voice that single-pass loudnorm left at
    /// −17.5 LUFS must reach −14 ± 0.5 LUFS within the pass budget under a limiter that eats gain.
    #[test]
    fn loudness_gain_search_converges_under_limiting() {
        // simulated limiter: each dB above 4 dB of gain is only worth 0.4 LU
        let model = |g: f64| -18.0 + if g <= 4.0 { g } else { 4.0 + (g - 4.0) * 0.4 };
        let mut h = vec![(0.0, model(0.0))];
        let mut hit = None;
        for k in 0..MAX_LOUDNESS_PASSES {
            let g = next_loudness_gain(&h, -14.0);
            let l = model(g);
            if (l + 14.0).abs() <= LOUDNESS_TOLERANCE_LU {
                hit = Some(k + 1);
                break;
            }
            h.push((g, l));
        }
        assert!(hit.is_some(), "did not converge: {h:?}");
        // first guess is the plain measured gain; quieter → boost, louder → cut, linearly
        assert!((next_loudness_gain(&[(0.0, -17.5)], -14.0) - 3.5).abs() < 1e-9);
        assert!((next_loudness_gain(&[(0.0, -10.0)], -14.0) + 4.0).abs() < 1e-9);
        // bracketed: stays strictly inside (6.9 dB too quiet, 12.2 dB too loud)
        let g = next_loudness_gain(&[(0.0, -20.9), (6.9, -17.0), (12.2, -12.5)], -14.0);
        assert!(g > 6.9 && g < 12.2, "{g}");
        // never runs away on near-silence
        assert!(next_loudness_gain(&[(0.0, -59.0)], -14.0) <= MAX_LOUDNESS_GAIN_DB);
        assert_eq!(next_loudness_gain(&[], -14.0), 0.0);
    }

    #[test]
    fn loudness_miss_penalises_true_peak_overs() {
        assert_eq!(loudness_miss(-14.0, -1.5, -14.0, -1.5), 0.0);
        assert!((loudness_miss(-17.5, -1.5, -14.0, -1.5) - 3.5).abs() < 1e-9);
        // 0.7 dB over (beyond the 0.1 dB tolerance) costs more than 1 LU of loudness error
        assert!(loudness_miss(-14.1, -0.8, -14.0, -1.5) > loudness_miss(-15.0, -1.6, -14.0, -1.5));
    }

    #[test]
    fn render_report_json_includes_loudness() {
        let r = RenderReport { loudness: json!({"measured": -14.1, "passes": 2}), ..Default::default() };
        assert_eq!(r.to_json()["loudness"]["passes"], 2);
    }

    #[test]
    fn default_plan_has_all_blocks() {
        let prof = json!({"channel_id": "x", "audio": {"target_lufs": -13.0}, "captions": {"font_size": 128, "one_word_bounce": true}});
        let p = default_plan("vod_clip", &prof, "/s.mp4", "T", "full_action");
        assert_eq!(p["audio"]["target_lufs"], -13.0);
        assert_eq!(p["captions"]["words_per_chunk"], 1, "legacy one_word_bounce honoured");
        assert_eq!(p["bgm"]["enabled"], false, "no track → disabled");
        assert!(p["silence_trim"]["enabled"].as_bool().unwrap());
        let f = default_plan("faceless_explainer", &prof, "/vo.wav", "T", "full_action");
        assert_eq!(f["voiceover_path"], "/vo.wav");
    }
}
