//! VOD Harvester & auto-highlight moment finder.
//!
//! Ingests a YouTube / Twitch VOD (via `yt-dlp`, when installed) or an uploaded long-form MP4,
//! then fuses four signals into a per-second "moment score":
//! YouTube Most-Replayed heatmap peaks, audio loudness spikes (vs. a rolling median),
//! transcript hook phrases, and scene-change bursts. Peak-anchored 30–90 s windows are ranked,
//! de-duplicated with non-maximum suppression, and offered for one-click batch rendering.

use crate::captions::{self, Word};
use crate::config::uploads_dir;
use crate::db::{self, VodRecord};
use crate::jobs::JobCtx;
use crate::renderer::run_ffmpeg;
use crate::vault::slugify;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use tokio::io::{AsyncBufReadExt, BufReader};

static YTDLP_PCT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[download\]\s+([\d.]+)%").unwrap());
static PTS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"pts_time:\s*([\d.]+)").unwrap());
static RMS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"lavfi\.astats\.Overall\.RMS_level=(-?inf|[-\d.]+)").unwrap());

/// Weighted hook phrases (lowercase). Multi-word phrases are matched on consecutive words.
const HOOK_PHRASES: &[(&str, f64)] = &[
    ("oh my god", 3.0), ("no way", 3.0), ("let's go", 2.5), ("lets go", 2.5), ("watch this", 2.5), ("what the", 2.0), ("are you kidding", 2.5),
    ("i can't believe", 2.5), ("insane", 2.0), ("crazy", 1.5), ("holy", 2.0), ("wait", 1.2), ("look at", 1.2), ("clutch", 2.0),
    ("unbelievable", 2.0), ("oh no", 2.0), ("dude", 1.0), ("bro", 1.0), ("wow", 1.5), ("yes", 0.8), ("haha", 1.5), ("lol", 1.2),
    ("secret", 1.5), ("here's why", 2.0), ("the truth", 1.5), ("never", 0.8), ("biggest", 1.2), ("fastest", 1.2),
];

pub fn parse_ytdlp_progress(line: &str) -> Option<f64> {
    YTDLP_PCT_RE.captures(line.trim()).and_then(|c| c[1].parse::<f64>().ok()).map(|p| p.clamp(0.0, 100.0))
}

pub fn parse_heatmap(info: &Value) -> Vec<(f64, f64, f64)> {
    info["heatmap"]
        .as_array()
        .map(|a| a.iter().filter_map(|h| Some((h["start_time"].as_f64()?, h["end_time"].as_f64()?, h["value"].as_f64()?))).collect())
        .unwrap_or_default()
}

/// Per-second RMS levels from `astats` + `ametadata=print` output (1 frame = 1 second).
pub fn parse_rms_levels(text: &str) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut cur_t: Option<f64> = None;
    for line in text.lines() {
        if let Some(c) = PTS_RE.captures(line) {
            cur_t = c[1].parse().ok();
        } else if let (Some(t), Some(c)) = (cur_t, RMS_RE.captures(line)) {
            let db = if c[1].ends_with("inf") { -90.0 } else { c[1].parse::<f64>().unwrap_or(-90.0).max(-90.0) };
            out.push((t, db));
            cur_t = None;
        }
    }
    out
}

pub fn parse_pts_times(text: &str) -> Vec<f64> {
    PTS_RE.captures_iter(text).filter_map(|c| c[1].parse().ok()).collect()
}

/// Per-second signal tracks for a VOD.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Signals {
    pub duration: f64,
    pub loudness_db: Vec<f64>,
    pub heatmap: Vec<f64>,
    pub hooks: Vec<f64>,
    pub scenes: Vec<f64>,
}

impl Signals {
    pub fn new(duration: f64) -> Self {
        let n = duration.ceil().max(1.0) as usize;
        Signals { duration, loudness_db: vec![-90.0; n], heatmap: vec![0.0; n], hooks: vec![0.0; n], scenes: vec![0.0; n] }
    }
    fn len(&self) -> usize {
        self.loudness_db.len()
    }
    pub fn add_rms(&mut self, rms: &[(f64, f64)]) {
        for (t, db) in rms {
            let i = *t as usize;
            if i < self.len() {
                self.loudness_db[i] = *db;
            }
        }
    }
    pub fn add_heatmap(&mut self, hm: &[(f64, f64, f64)]) {
        for (s, e, v) in hm {
            let (si, ei) = (*s as usize, (e.ceil() as usize).min(self.len()));
            for h in self.heatmap.iter_mut().take(ei).skip(si) {
                *h = h.max(*v);
            }
        }
    }
    pub fn add_scenes(&mut self, times: &[f64]) {
        for t in times {
            let i = *t as usize;
            if i < self.len() {
                self.scenes[i] += 1.0;
            }
        }
    }
    pub fn add_hooks(&mut self, words: &[Word]) {
        let lower: Vec<String> = words.iter().map(|w| captions::normalize_token(&w.text)).collect();
        for (i, w) in words.iter().enumerate() {
            let raw = w.text.trim();
            let mut score = 0.0;
            for (phrase, weight) in HOOK_PHRASES {
                let parts: Vec<String> = phrase.split_whitespace().map(captions::normalize_token).collect();
                if lower.len() >= i + parts.len() && parts.iter().enumerate().all(|(k, p)| &lower[i + k] == p) {
                    score += weight;
                }
            }
            if raw.ends_with('!') {
                score += 0.8;
            }
            if raw.ends_with('?') {
                score += 0.4;
            }
            let idx = w.start as usize;
            if score > 0.0 && idx < self.len() {
                self.hooks[idx] += score;
            }
        }
    }
}

fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[((s.len() - 1) as f64 * p).round() as usize]
}

fn normalize(v: &[f64]) -> Vec<f64> {
    let p95 = percentile(v, 0.95).max(1e-9);
    v.iter().map(|x| (x / p95).clamp(0.0, 1.0)).collect()
}

fn moving_avg(v: &[f64], radius: usize) -> Vec<f64> {
    let n = v.len();
    let mut prefix = vec![0.0; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + v[i];
    }
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(radius), (i + radius + 1).min(n));
            (prefix[b] - prefix[a]) / (b - a) as f64
        })
        .collect()
}

/// Loudness spikes: dB above a rolling ±30 s median (strided for speed on multi-hour VODs).
pub fn loudness_spikes(db: &[f64]) -> Vec<f64> {
    let n = db.len();
    let mut medians = vec![-90.0; n];
    let stride = 5usize;
    let mut i = 0;
    while i < n {
        let (a, b) = (i.saturating_sub(30), (i + 31).min(n));
        let mut w: Vec<f64> = db[a..b].to_vec();
        w.sort_by(|x, y| x.total_cmp(y));
        let m = w[w.len() / 2];
        for v in medians.iter_mut().skip(i).take(stride) {
            *v = m;
        }
        i += stride;
    }
    db.iter().zip(medians).map(|(d, m)| if *d <= -80.0 { 0.0 } else { (d - m).max(0.0) }).collect()
}

/// Fused, smoothed per-second moment score in 0..1.
pub fn score_timeline(s: &Signals) -> Vec<f64> {
    let n = s.len();
    if n == 0 {
        return Vec::new();
    }
    let loud = normalize(&loudness_spikes(&s.loudness_db));
    let heat_avail = s.heatmap.iter().any(|v| *v > 0.0);
    let hook_avail = s.hooks.iter().any(|v| *v > 0.0);
    let scene_avail = s.scenes.iter().any(|v| *v > 0.0);
    let hooks = normalize(&moving_avg(&s.hooks, 2));
    let scenes = normalize(&moving_avg(&s.scenes, 3));
    let (mut wh, mut wl, mut wk, mut ws) = (if heat_avail { 0.40 } else { 0.0 }, 0.30, if hook_avail { 0.20 } else { 0.0 }, if scene_avail { 0.10 } else { 0.0 });
    let total = wh + wl + wk + ws;
    wh /= total;
    wl /= total;
    wk /= total;
    ws /= total;
    let raw: Vec<f64> = (0..n).map(|i| wh * s.heatmap[i] + wl * loud[i] + wk * hooks[i] + ws * scenes[i]).collect();
    moving_avg(&raw, 2)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Candidate {
    pub index: usize,
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    pub score: f64,
    pub peak_t: f64,
    pub reasons: Vec<String>,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy)]
pub struct WindowOpts {
    pub min_len: f64,
    pub max_len: f64,
    pub top_k: usize,
}

fn overlap(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0.0)
}

/// Peak-anchored window proposals with non-maximum suppression.
pub fn propose_windows(scores: &[f64], duration: f64, opts: WindowOpts) -> Vec<(f64, f64, f64, f64)> {
    let n = scores.len();
    if n == 0 || duration <= 0.0 {
        return Vec::new();
    }
    let min_len = opts.min_len.clamp(5.0, 600.0).min(duration);
    let max_len = opts.max_len.max(min_len).min(duration);
    // Local maxima within ±10 s, strongest first.
    let mut peaks: Vec<usize> = (0..n).filter(|&i| {
        let (a, b) = (i.saturating_sub(10), (i + 11).min(n));
        scores[i] > 0.0 && scores[a..b].iter().all(|v| *v <= scores[i])
    }).collect();
    peaks.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]));
    peaks.truncate(opts.top_k.max(1) * 6);
    if peaks.is_empty() {
        peaks.push(0);
    }
    let lens = [min_len, (min_len + max_len) / 2.0, max_len];
    let mut wins: Vec<(f64, f64, f64, f64)> = Vec::new();
    for &p in &peaks {
        for l in lens {
            let start = (p as f64 - 0.3 * l).clamp(0.0, (duration - l).max(0.0));
            let end = (start + l).min(duration);
            let (si, ei) = (start as usize, (end.ceil() as usize).min(n).max(start as usize + 1));
            let seg = &scores[si..ei];
            let mean = seg.iter().sum::<f64>() / seg.len() as f64;
            let max = seg.iter().cloned().fold(0.0, f64::max);
            // Mild preference for mid-length windows (most Shorts land at 35–60 s).
            let len_bias = 1.0 - ((l - 45.0).abs() / 300.0).min(0.1);
            wins.push((start, end, (0.6 * mean + 0.4 * max) * len_bias, p as f64));
        }
    }
    wins.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut picked: Vec<(f64, f64, f64, f64)> = Vec::new();
    for w in wins {
        let ok = picked.iter().all(|p| overlap((w.0, w.1), (p.0, p.1)) < 0.25 * (w.1 - w.0).min(p.1 - p.0));
        if ok {
            picked.push(w);
        }
        if picked.len() >= opts.top_k.max(1) {
            break;
        }
    }
    picked
}

/// Explain why a window was chosen (for the Studio UI).
pub fn reasons_for(s: &Signals, start: f64, end: f64, words: &[Word]) -> Vec<String> {
    let (si, ei) = (start as usize, (end.ceil() as usize).min(s.len()));
    let mut r = Vec::new();
    if si >= ei {
        return r;
    }
    let heat = s.heatmap[si..ei].iter().cloned().fold(0.0, f64::max);
    if heat >= 0.6 {
        r.push(format!("YouTube Most-Replayed peak ({:.0}%)", heat * 100.0));
    }
    let spikes = loudness_spikes(&s.loudness_db);
    let spike = spikes[si..ei].iter().cloned().fold(0.0, f64::max);
    if spike >= 6.0 {
        r.push(format!("Loudness spike +{spike:.0} dB over baseline"));
    }
    let scenes: f64 = s.scenes[si..ei].iter().sum();
    if scenes >= 4.0 {
        r.push(format!("Scene-change burst ({scenes:.0} cuts)"));
    }
    let lower: Vec<(f64, String)> = words.iter().filter(|w| w.start >= start && w.end <= end).map(|w| (w.start, w.text.to_lowercase())).collect();
    let joined = lower.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ");
    for (phrase, _) in HOOK_PHRASES.iter().take(14) {
        if joined.contains(phrase) {
            r.push(format!("Hook phrase: \u{201c}{phrase}\u{201d}"));
            break;
        }
    }
    if r.is_empty() {
        r.push("Strongest combined energy in this stretch".into());
    }
    r
}

/// Build candidates from signals (pure; used by the job and tests).
pub fn build_candidates(s: &Signals, words: &[Word], opts: WindowOpts) -> (Vec<Candidate>, Vec<f64>) {
    let scores = score_timeline(s);
    let wins = propose_windows(&scores, s.duration, opts);
    let max_score = wins.iter().map(|w| w.2).fold(0.0, f64::max).max(1e-9);
    // Drop filler windows that carry almost none of the best window's energy (always keep one).
    let kept: Vec<_> = wins.iter().enumerate().filter(|(i, w)| *i == 0 || w.2 >= 0.12 * max_score).map(|(_, w)| *w).collect();
    let cands = kept
        .iter()
        .enumerate()
        .map(|(i, (st, en, sc, pk))| {
            let snippet: String = words.iter().filter(|w| w.start >= *st && w.end <= *en).take(28).map(|w| w.text.trim()).collect::<Vec<_>>().join(" ");
            Candidate {
                index: i,
                start: (st * 10.0).round() / 10.0,
                end: (en * 10.0).round() / 10.0,
                duration: ((en - st) * 10.0).round() / 10.0,
                score: ((sc / max_score) * 100.0).round(),
                peak_t: *pk,
                reasons: reasons_for(s, *st, *en, words),
                snippet,
            }
        })
        .collect();
    (cands, scores)
}

/// Downsample a curve for the UI sparkline.
pub fn downsample(v: &[f64], max_points: usize) -> Vec<f64> {
    if v.len() <= max_points || max_points == 0 {
        return v.iter().map(|x| (x * 1000.0).round() / 1000.0).collect();
    }
    let bucket = v.len() as f64 / max_points as f64;
    (0..max_points)
        .map(|i| {
            let (a, b) = ((i as f64 * bucket) as usize, (((i + 1) as f64 * bucket) as usize).min(v.len()).max((i as f64 * bucket) as usize + 1));
            let m = v[a..b].iter().cloned().fold(0.0, f64::max);
            (m * 1000.0).round() / 1000.0
        })
        .collect()
}

pub fn vod_dir(channel: &str) -> PathBuf {
    uploads_dir().join("vods").join(slugify(channel))
}

async fn ytdlp_info(url: &str) -> Result<Value, String> {
    let out = crate::util::tokio_cmd("yt-dlp")
        .args(["-J", "--no-playlist", "--no-warnings", "--", &crate::util::validate_remote_media_url(url)?])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("yt-dlp not found on PATH (install it to harvest URLs): {e}"))?;
    if !out.status.success() {
        return Err(format!("yt-dlp metadata failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>()));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("yt-dlp JSON parse failed: {e}"))
}

async fn ytdlp_download_vod(ctx: &JobCtx, url: &str, dest: &Path) -> Result<(), String> {
    let mut child = crate::util::tokio_cmd("yt-dlp")
        .args(["--newline", "--no-playlist", "-f", "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/b[height<=1080]/b", "--merge-output-format", "mp4", "-o"])
        .arg(dest)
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
            ctx.progress(5.0 + 40.0 * p / 100.0, &format!("Downloading VOD {p:.0}%"));
        }
    }
    let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
    if !out.status.success() || !dest.exists() {
        return Err(format!("yt-dlp download failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(400).collect::<String>()));
    }
    Ok(())
}

pub async fn job_harvest(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let vod_id = payload["vod_id"].as_str().ok_or("vod_id missing")?;
    let mut vod = db::get_vod(vod_id).ok_or("VOD not found")?;
    let opts = WindowOpts {
        min_len: payload["min_sec"].as_f64().unwrap_or(30.0),
        max_len: payload["max_sec"].as_f64().unwrap_or(90.0),
        top_k: payload["top_k"].as_u64().unwrap_or(8).clamp(1, 20) as usize,
    };
    let use_transcript = payload["use_transcript"].as_bool().unwrap_or(true);
    vod.status = "analyzing".into();
    let _ = db::upsert_vod(&vod);

    let mut heatmap = Vec::new();
    if !vod.source_url.is_empty() && (vod.source_path.is_empty() || !Path::new(&vod.source_path).exists()) {
        ctx.progress(2.0, "Reading VOD metadata (yt-dlp)...");
        let info = ytdlp_info(&vod.source_url).await?;
        heatmap = parse_heatmap(&info);
        if vod.title.is_empty() {
            vod.title = info["title"].as_str().unwrap_or("VOD").chars().take(160).collect();
        }
        let dir = vod_dir(&vod.channel_slug);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(format!("{}.mp4", vod.id));
        ytdlp_download_vod(ctx, &vod.source_url, &dest).await?;
        vod.source_path = dest.to_string_lossy().to_string();
        let _ = db::upsert_vod(&vod);
    }
    let src = PathBuf::from(&vod.source_path);
    if !src.is_file() {
        return Err(format!("VOD media missing: {}", src.display()));
    }
    let s2 = src.clone();
    let (dur, has_audio) = tokio::task::spawn_blocking(move || (crate::probes::media_duration(&s2), crate::probes::has_audio_stream(&s2))).await.map_err(|e| e.to_string())?;
    if dur <= 0.0 {
        return Err("Could not read VOD duration".into());
    }
    vod.duration_sec = dur;
    let mut sig = Signals::new(dur);
    sig.add_heatmap(&heatmap);

    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let src_s = src.to_string_lossy().to_string();
    if has_audio {
        ctx.step("Measuring loudness curve...");
        let args: Vec<String> = [
            "-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-i", &src_s, "-vn", "-af",
            "aresample=8000,asetnsamples=n=8000:p=0,astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=rms.txt",
            "-f", "null", "-",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        run_ffmpeg(&args, Some(tmp.path()), dur, ctx, 46.0, 62.0, "Loudness scan").await?;
        let txt = std::fs::read_to_string(tmp.path().join("rms.txt")).unwrap_or_default();
        sig.add_rms(&parse_rms_levels(&txt));
    }
    ctx.step("Detecting scene-change bursts (keyframes)...");
    let args: Vec<String> = [
        "-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-skip_frame", "nokey", "-i", &src_s, "-an", "-vf",
        "scale=160:-2,select='gt(scene,0.30)',metadata=print:file=scenes.txt", "-f", "null", "-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if run_ffmpeg(&args, Some(tmp.path()), dur, ctx, 62.0, 75.0, "Scene scan").await.is_ok() {
        let txt = std::fs::read_to_string(tmp.path().join("scenes.txt")).unwrap_or_default();
        sig.add_scenes(&parse_pts_times(&txt));
    }
    let mut words: Vec<Word> = Vec::new();
    let mut transcript_note = Value::Null;
    if use_transcript && has_audio && captions::stt_configured() {
        ctx.progress(76.0, "Transcribing VOD for hook phrases...");
        match captions::transcribe(&src).await {
            Ok(t) => {
                transcript_note = json!({"engine": t.engine, "words": t.words.len()});
                words = t.words;
                sig.add_hooks(&words);
            }
            Err(e) => transcript_note = json!({"error": e}),
        }
    }
    ctx.progress(92.0, "Ranking highlight windows...");
    let (cands, curve) = build_candidates(&sig, &words, opts);
    vod.candidates = serde_json::to_value(&cands).unwrap_or(json!([]));
    vod.signals = json!({
        "curve": downsample(&curve, 400),
        "has_heatmap": !heatmap.is_empty(),
        "has_audio": has_audio,
        "transcript": transcript_note,
        "options": {"min_sec": opts.min_len, "max_sec": opts.max_len, "top_k": opts.top_k}
    });
    vod.status = "ready".into();
    db::upsert_vod(&vod)?;
    crate::events::publish("vod", json!({"vod_id": vod.id, "status": "ready", "candidates": cands.len()}));
    Ok(json!({
        "vod": vod,
        "engine": "harvester",
        "summary": format!("Found {} highlight window(s) in {:.0} min VOD", cands.len(), dur / 60.0)
    }))
}

/// Create a VOD record (status `queued`) ready for the harvest job.
pub fn create_vod(channel: &str, url: &str, path: &str, title: &str) -> Result<VodRecord, String> {
    let v = VodRecord {
        id: format!("VOD-{}", uuid::Uuid::new_v4().simple().to_string()[..8].to_uppercase()),
        channel_slug: slugify(channel),
        title: title.chars().take(160).collect(),
        source_url: url.trim().to_string(),
        source_path: path.to_string(),
        status: "queued".into(),
        candidates: json!([]),
        signals: json!({}),
        ..Default::default()
    };
    db::upsert_vod(&v)?;
    Ok(v)
}

/// If `raw_url` points to a YouTube/Twitch channel or `/streams` or `/videos` tab, resolve its
/// latest VOD URL via `yt-dlp --flat-playlist --playlist-end 1`. Direct video URLs pass through.
pub async fn resolve_latest_vod_url(raw_url: &str) -> Result<String, String> {
    let url = crate::util::validate_remote_media_url(raw_url)?;
    let lower = url.to_ascii_lowercase();
    let looks_like_channel = lower.contains("/@")
        || lower.contains("/channel/")
        || lower.contains("/streams")
        || lower.ends_with("/videos")
        || (lower.contains("twitch.tv/") && !lower.contains("/videos/"));
    if !looks_like_channel {
        return Ok(url);
    }
    let out = tokio::process::Command::new("yt-dlp")
        .args(["--flat-playlist", "--playlist-end", "1", "--print", "webpage_url", "--no-warnings", "--", &url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("yt-dlp not found on PATH: {e}"))?;
    if !out.status.success() {
        return Ok(url);
    }
    let resolved = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string();
    if resolved.starts_with("http://") || resolved.starts_with("https://") {
        Ok(resolved)
    } else {
        Ok(url)
    }
}

/// End-to-end Auto-Clipper job:
/// 1. Auto-Download VOD (supports direct VOD links OR creator channel links)
/// 2. Auto-Clip top N viral moments into vertical 9:16 captioned Shorts
/// 3. Auto-Upload / Schedule to connected platforms (when enabled and accounts are connected)
pub async fn job_vod_autopilot(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let channel_slug = slugify(payload["channel_slug"].as_str().unwrap_or("starter"));
    let source_url = payload["url"].as_str().unwrap_or("").trim().to_string();
    let existing_vod_id = payload["vod_id"].as_str().unwrap_or("").trim().to_string();
    let auto_clip = payload["auto_clip"].as_bool().unwrap_or(true);
    let auto_upload = payload["auto_upload"].as_bool().unwrap_or(false);
    let clip_count = payload["clip_count"].as_u64().unwrap_or(3).clamp(1, 10) as usize;
    let min_sec = payload["min_sec"].as_f64().unwrap_or(30.0).clamp(10.0, 180.0);
    let max_sec = payload["max_sec"].as_f64().unwrap_or(75.0).clamp(15.0, 300.0);
    let layout_mode = payload["layout_mode"].as_str().unwrap_or("full_action").to_string();

    // Step 1: Download & analyze VOD
    let vod_id = if !existing_vod_id.is_empty() {
        existing_vod_id
    } else {
        if source_url.is_empty() {
            return Err("Paste a VOD or creator channel URL first.".into());
        }
        ctx.progress(3.0, "Step 1/3: Finding latest VOD...");
        let resolved_url = resolve_latest_vod_url(&source_url).await?;
        let vod = create_vod(&channel_slug, &resolved_url, "", "")?;
        let harvest_payload = json!({
            "vod_id": vod.id,
            "min_sec": min_sec,
            "max_sec": max_sec,
            "top_k": (clip_count + 3).clamp(3, 12),
            "use_transcript": true,
        });
        ctx.progress(6.0, "Step 1/3: Auto-downloading & scanning VOD for viral moments...");
        let _ = job_harvest(ctx, &harvest_payload).await?;
        vod.id
    };

    let vod = db::get_vod(&vod_id).ok_or("VOD record missing after download")?;
    let cands = vod.candidates.as_array().cloned().unwrap_or_default();
    if !auto_clip || cands.is_empty() {
        return Ok(json!({
            "ok": true,
            "vod": vod,
            "clips": [],
            "uploaded": 0,
            "engine": "autopilot",
            "summary": format!("Downloaded VOD '{}' ({} candidate moments ready)", vod.title, cands.len()),
        }));
    }

    // Step 2: Auto-Clip top N moments
    let to_render: Vec<Value> = cands.into_iter().take(clip_count).collect();
    let total = to_render.len().max(1);
    let mut rendered_clips: Vec<Value> = Vec::new();
    let mut uploaded_count: usize = 0;
    let connected_accounts = db::list_social_accounts(Some(&channel_slug));

    for (idx, cand) in to_render.iter().enumerate() {
        let base_pct = 45.0 + (idx as f64 / total as f64) * 40.0;
        ctx.progress(base_pct, &format!("Step 2/3: Auto-clipping Short {}/{total}...", idx + 1));
        let clip_id = crate::learning::new_clip_id(&channel_slug);
        let start = cand["start"].as_f64().unwrap_or(0.0);
        let end = cand["end"].as_f64().unwrap_or((start + min_sec).min(vod.duration_sec.max(start + 10.0)));
        let title = format!(
            "{} #{}",
            if vod.title.is_empty() { "Auto Clip".to_string() } else { vod.title.chars().take(52).collect() },
            idx + 1
        );
        let render_payload = json!({
            "clip_id": clip_id,
            "channel_slug": channel_slug,
            "title": title,
            "pipeline": "vod_clip",
            "layout_mode": layout_mode,
            "source_path": vod.source_path,
            "cuts": [{"start": start, "end": end, "speed": 1.0}],
            "vod": {"vod_id": vod.id, "candidate": idx, "reasons": cand["reasons"], "autopilot": true}
        });
        match crate::learning::job_import_render(ctx, &render_payload).await {
            Ok(_) => {
                // Step 3: Auto-Upload / Schedule if enabled
                let mut upload_note = "Ready in Review & Fix".to_string();
                if auto_upload {
                    ctx.progress(86.0 + (idx as f64 / total as f64) * 12.0, &format!("Step 3/3: Packaging & auto-uploading Short {}/{total}...", idx + 1));
                    let _ = crate::publisher::job_package(ctx, &json!({"clip_id": clip_id})).await;
                    if !connected_accounts.is_empty() {
                        match crate::workflows::run_workflow_for_clip("default-shorts-pipeline", &clip_id, false).await {
                            Ok(_) => {
                                uploaded_count += 1;
                                upload_note = "Auto-scheduled / uploaded".into();
                            }
                            Err(e) => upload_note = format!("Packaged (upload pending: {e})"),
                        }
                    } else {
                        upload_note = "Packaged (connect YouTube/TikTok in My Channels for auto-upload)".into();
                    }
                }
                rendered_clips.push(json!({"clip_id": clip_id, "title": title, "status": upload_note}));
            }
            Err(e) => {
                rendered_clips.push(json!({"clip_id": clip_id, "title": title, "error": e}));
            }
        }
    }

    ctx.progress(100.0, "Auto-Clipper finished!");
    Ok(json!({
        "ok": true,
        "vod": vod,
        "clips": rendered_clips,
        "uploaded": uploaded_count,
        "engine": "autopilot",
        "summary": if auto_upload {
            format!("Auto-Clipper created {} Short(s) and auto-scheduled {} from '{}'", rendered_clips.len(), uploaded_count, vod.title)
        } else {
            format!("Auto-Clipper created {} Short(s) from '{}' — ready in Review & Fix", rendered_clips.len(), vod.title)
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: f64, t: &str) -> Word {
        Word { start: s, end: s + 0.3, text: t.into() }
    }

    #[test]
    fn parses_tool_outputs() {
        assert_eq!(parse_ytdlp_progress("[download]  42.3% of ~ 10.00MiB at 2MiB/s"), Some(42.3));
        assert_eq!(parse_ytdlp_progress("[info] something"), None);
        let hm = parse_heatmap(&json!({"heatmap": [{"start_time": 0.0, "end_time": 10.0, "value": 0.2}, {"start_time": 10.0, "end_time": 20.0, "value": 1.0}]}));
        assert_eq!(hm.len(), 2);
        let rms = parse_rms_levels("frame:0 pts:0 pts_time:0\nlavfi.astats.Overall.RMS_level=-23.5\nframe:1 pts:8000 pts_time:1\nlavfi.astats.Overall.RMS_level=-inf\n");
        assert_eq!(rms, vec![(0.0, -23.5), (1.0, -90.0)]);
        assert_eq!(parse_pts_times("frame:3 pts:90 pts_time:3.0\nlavfi.scene_score=0.4\nframe:9 pts:270 pts_time:9.5"), vec![3.0, 9.5]);
    }

    #[test]
    fn hooks_detect_phrases_and_punctuation() {
        let mut s = Signals::new(10.0);
        s.add_hooks(&[w(1.0, "Oh"), w(1.3, "my"), w(1.6, "god!"), w(5.0, "normal"), w(7.0, "really?")]);
        assert!(s.hooks[1] >= 3.0 + 0.0);
        assert!(s.hooks[1] > 0.0 && s.hooks[5] == 0.0);
        assert!(s.hooks[7] > 0.0);
    }

    #[test]
    fn loudness_spikes_relative_to_baseline() {
        let mut db = vec![-30.0; 120];
        db[60] = -10.0;
        db[61] = -12.0;
        let sp = loudness_spikes(&db);
        assert!((sp[60] - 20.0).abs() < 1e-9);
        assert_eq!(sp[10], 0.0);
        let silent = loudness_spikes(&[-90.0; 10]);
        assert!(silent.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn finds_the_planted_highlights() {
        let mut s = Signals::new(1200.0);
        let rms: Vec<(f64, f64)> = (0..1200).map(|t| (t as f64, if (300..315).contains(&t) || (900..910).contains(&t) { -8.0 } else { -32.0 })).collect();
        s.add_rms(&rms);
        s.add_heatmap(&[(895.0, 915.0, 1.0)]);
        let (cands, curve) = build_candidates(&s, &[], WindowOpts { min_len: 30.0, max_len: 90.0, top_k: 5 });
        assert_eq!(curve.len(), 1200);
        assert!(cands.len() >= 2);
        assert!(cands.iter().all(|c| c.score >= 12.0), "zero-energy filler windows are dropped");
        assert!(cands[0].start <= 905.0 && cands[0].end >= 905.0, "heatmap + loudness peak ranks first: {:?}", cands[0]);
        assert!(cands.iter().any(|c| c.start <= 305.0 && c.end >= 305.0), "second loudness spike found");
        assert_eq!(cands[0].score, 100.0);
        for c in &cands {
            assert!(c.duration >= 29.9 && c.duration <= 90.1);
            assert!(!c.reasons.is_empty());
        }
        // Non-maximum suppression: no heavy overlaps.
        for (i, a) in cands.iter().enumerate() {
            for b in cands.iter().skip(i + 1) {
                assert!(overlap((a.start, a.end), (b.start, b.end)) < 0.26 * a.duration.min(b.duration));
            }
        }
    }

    #[test]
    fn short_vod_and_empty_inputs() {
        let s = Signals::new(20.0);
        let (c, _) = build_candidates(&s, &[], WindowOpts { min_len: 30.0, max_len: 90.0, top_k: 3 });
        assert_eq!(c.len(), 1, "always proposes at least one window");
        assert!(c[0].end <= 20.0);
        assert!(propose_windows(&[], 0.0, WindowOpts { min_len: 30.0, max_len: 90.0, top_k: 3 }).is_empty());
    }

    #[test]
    fn downsample_keeps_peaks() {
        let mut v = vec![0.0; 1000];
        v[500] = 1.0;
        let d = downsample(&v, 100);
        assert_eq!(d.len(), 100);
        assert_eq!(d.iter().cloned().fold(0.0, f64::max), 1.0);
    }
}
