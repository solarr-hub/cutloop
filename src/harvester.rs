//! VOD Harvester & auto-highlight moment finder.
//!
//! Ingests a YouTube / Twitch VOD (via `yt-dlp`, when installed) or an uploaded long-form MP4,
//! then fuses five signals into a per-second "moment score":
//! YouTube Most-Replayed heatmap peaks, audio loudness spikes (vs. a rolling median),
//! live-chat hype, transcript hook phrases, and scene-change bursts. Peak-anchored windows are
//! ranked, re-ranked by the channel's learned taste (`taste.rs`), trimmed to whole thoughts
//! (`story.rs`), de-duplicated with non-maximum suppression, and offered on the clip wall.

use crate::captions::{self, Word};
use crate::config::uploads_dir;
use crate::db::{self, VodRecord};
use crate::jobs::JobCtx;
use crate::renderer::run_ffmpeg;
use crate::story;
use crate::taste::{Features, TasteModel};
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
    /// Live-chat excitement above normal, 0..1 (empty when the stream has no chat replay).
    #[serde(default)]
    pub chat: Vec<f64>,
}

impl Signals {
    pub fn new(duration: f64) -> Self {
        let n = duration.ceil().max(1.0) as usize;
        Signals { duration, loudness_db: vec![-90.0; n], heatmap: vec![0.0; n], hooks: vec![0.0; n], scenes: vec![0.0; n], chat: Vec::new() }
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

pub fn moving_avg(v: &[f64], radius: usize) -> Vec<f64> {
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
    let chat_avail = s.chat.iter().any(|v| *v > 0.0);
    let (mut wh, mut wl, mut wk, mut ws) = (if heat_avail { 0.40 } else { 0.0 }, 0.30, if hook_avail { 0.20 } else { 0.0 }, if scene_avail { 0.10 } else { 0.0 });
    let mut wc = if chat_avail { 0.40 } else { 0.0 };
    let total = wh + wl + wk + ws + wc;
    wc /= total;
    wh /= total;
    wl /= total;
    wk /= total;
    ws /= total;
    let raw: Vec<f64> = (0..n).map(|i| wh * s.heatmap[i] + wl * loud[i] + wk * hooks[i] + ws * scenes[i] + wc * s.chat.get(i).copied().unwrap_or(0.0)).collect();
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
    /// Measurements the taste model ranks on (see `taste::FEATURES`).
    #[serde(default)]
    pub features: Features,
    /// How much the learned taste moved this pick (-3..3, 0 = no opinion yet).
    #[serde(default)]
    pub taste: f64,
    /// Learned lead-in / tail seconds already applied to this window.
    #[serde(default)]
    pub trim: (f64, f64),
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
        r.push(format!("Viewers replayed this ({:.0}%)", heat * 100.0));
    }
    if s.chat.get(si..ei.min(s.chat.len())).is_some_and(|c| c.iter().cloned().fold(0.0, f64::max) >= 0.45) {
        r.push("Chat went wild".into());
    }
    // Only the ±30 s around the window can affect its rolling median.
    let (la, lb) = (si.saturating_sub(65), (ei + 65).min(s.len()));
    let spikes = loudness_spikes(&s.loudness_db[la..lb]);
    let spike = spikes[si - la..ei - la].iter().cloned().fold(0.0, f64::max);
    if spike >= 6.0 {
        r.push(format!("Suddenly loud (+{spike:.0} dB)"));
    }
    let scenes: f64 = s.scenes[si..ei].iter().sum();
    if scenes >= 4.0 {
        r.push(format!("Lots of scene changes ({scenes:.0})"));
    }
    let lower: Vec<(f64, String)> = words.iter().filter(|w| w.start >= start && w.end <= end).map(|w| (w.start, w.text.to_lowercase())).collect();
    let joined = lower.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ");
    for (phrase, _) in HOOK_PHRASES.iter().take(14) {
        if joined.contains(phrase) {
            r.push(format!("Someone says \u{201c}{phrase}\u{201d}"));
            break;
        }
    }
    if r.is_empty() {
        r.push("One of the liveliest parts".into());
    }
    r
}

/// Measure one window for the taste model.
pub fn features_for(s: &Signals, spikes: &[f64], energy: f64, start: f64, end: f64, peak: f64, words: &[Word]) -> Features {
    let (si, ei) = (start as usize, (end.ceil() as usize).min(s.len()));
    if si >= ei {
        return Features::new();
    }
    let secs = (ei - si) as f64;
    let max = |v: &[f64]| v.get(si..ei.min(v.len())).map(|x| x.iter().cloned().fold(0.0, f64::max)).unwrap_or(0.0);
    let said: Vec<String> = window_words(words, start, end).map(|w| captions::normalize_token(&w.text)).collect();
    let laughs = said.iter().filter(|w| w.starts_with("haha") || w.starts_with("lmao") || *w == "lol" || w.starts_with("laugh")).count() as f64;
    [
        ("energy", energy),
        ("loud", max(spikes) / 20.0),
        ("sustained", spikes[si..ei].iter().filter(|x| **x >= 4.0).count() as f64 / secs * 2.0),
        ("chat", max(&s.chat)),
        ("replay", max(&s.heatmap)),
        ("hooks", s.hooks[si..ei].iter().sum::<f64>() / 8.0),
        ("laughs", laughs / 3.0),
        ("talk", said.len() as f64 / secs / 4.0),
        ("cuts", s.scenes[si..ei].iter().sum::<f64>() / 8.0),
        ("late_peak", (peak - start) / (end - start).max(1.0)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), (v.clamp(0.0, 1.0) * 1000.0).round() / 1000.0))
    .collect()
}

fn window_words(words: &[Word], start: f64, end: f64) -> impl Iterator<Item = &Word> {
    let from = words.partition_point(|w| w.start < start);
    words[from..].iter().take_while(move |w| w.start < end).filter(move |w| w.end <= end + 0.05)
}

/// Move a window's edges onto natural pauses so clips never open or close mid-sentence.
/// With a transcript that means whole spoken lines, or failing that gaps between words; without
/// one, the quietest nearby second.
pub fn snap_to_pauses(s: &Signals, words: &[Word], lines: &[story::Line], start: f64, end: f64) -> (f64, f64) {
    let quietest = |a: f64, b: f64, prefer: f64| -> f64 {
        let (ai, bi) = (a.max(0.0) as usize, (b.max(0.0) as usize).min(s.len().saturating_sub(1)));
        let best = (ai..=bi).min_by(|x, y| {
            let cost = |i: usize| s.loudness_db[i] + (i as f64 - prefer).abs() * 0.8;
            cost(*x).total_cmp(&cost(*y))
        });
        best.map(|i| i as f64).unwrap_or(prefer)
    };
    let gap = |t0: f64, t1: f64, prefer: f64, at_word_start: bool| -> Option<f64> {
        // Every boundary touching this range, including the ones before the first and after the last word.
        let from = words.partition_point(|w| w.end < t0);
        let to = words.partition_point(|w| w.start <= t1);
        (from..=to)
            .filter_map(|i| {
                let (prev, next) = (i.checked_sub(1).map(|k| &words[k]), words.get(i));
                let (left, right) = (prev.map(|w| w.end).unwrap_or(0.0), next.map(|w| w.start).unwrap_or(s.duration));
                if right - left < 0.35 && !prev.is_some_and(|w| w.text.trim_end().ends_with(['.', '!', '?'])) {
                    return None;
                }
                if at_word_start { next.map(|_| (right - 0.15).max(left)) } else { prev.map(|_| (left + 0.35).min(right.max(left))) }
            })
            .filter(|t| (t0..=t1).contains(t))
            .min_by(|a, b| (a - prefer).abs().total_cmp(&(b - prefer).abs()))
    };
    let (said_a, said_b) = story::edges(words, lines, start, end, s.duration);
    let st = if start <= 0.0 { 0.0 } else { said_a.or_else(|| gap(start - 4.0, start + 1.5, start, true)).unwrap_or_else(|| quietest(start - 3.0, start + 1.0, start)) };
    let en = if end >= s.duration { s.duration } else { said_b.or_else(|| gap(end - 1.0, end + 5.0, end, false)).unwrap_or_else(|| quietest(end, end + 3.0, end + 1.0)) };
    let (st, en) = (st.clamp(0.0, s.duration), en.clamp(0.0, s.duration));
    if en - st < 0.7 * (end - start) { (start, end) } else { (st, en) }
}

/// Build candidates from signals with no learned taste (pure; used by tests and benchmarks).
pub fn build_candidates(s: &Signals, words: &[Word], opts: WindowOpts) -> (Vec<Candidate>, Vec<f64>) {
    build_candidates_with(s, words, opts, &TasteModel::default(), &[])
}

/// Build candidates ranked by the signal score *and* the channel's learned taste.
///
/// `avoid` holds windows the owner already rejected in this stream; they are never offered again.
pub fn build_candidates_with(s: &Signals, words: &[Word], opts: WindowOpts, taste: &TasteModel, avoid: &[(f64, f64)]) -> (Vec<Candidate>, Vec<f64>) {
    let scores = score_timeline(s);
    // A learned length wins over the default range: "too long" must be able to go below it.
    let (min_len, max_len) = match taste.target_len {
        Some(t) => ((t * 0.8).max(5.0), t * 1.2),
        // Leave room for snapping to pauses, so clips still land inside the asked-for range.
        None if opts.max_len - opts.min_len > 20.0 => (opts.min_len + 2.5, opts.max_len - 9.0),
        None => (opts.min_len, opts.max_len),
    };
    // Look at far more moments than needed, so taste has something to choose from.
    let pool = WindowOpts { min_len, max_len, top_k: if taste.is_neutral() && avoid.is_empty() && words.is_empty() { opts.top_k } else { opts.top_k * 3 + avoid.len() + 6 } };
    let wins = propose_windows(&scores, s.duration, pool);
    let max_score = wins.iter().map(|w| w.2).fold(0.0, f64::max).max(1e-9);
    // Drop filler windows that carry almost none of the best window's energy (always keep one).
    let kept: Vec<_> = wins.iter().enumerate().filter(|(i, w)| *i == 0 || w.2 >= 0.12 * max_score).map(|(_, w)| *w).collect();
    let spikes = loudness_spikes(&s.loudness_db);
    let lines = story::lines(words);
    // Excitement leads and making sense on its own is a nudge, until "Needs context" taps raise it.
    let care = 0.2 * (1.0 + taste.clarity);

    let mut cands: Vec<Candidate> = kept
        .iter()
        .map(|(st, en, sc, pk)| {
            let (mut a, mut b) = (*st, *en);
            if !taste.is_neutral() {
                a = (a - taste.lead_sec).clamp(0.0, (pk - 1.0).max(0.0));
                b = (b + taste.tail_sec).clamp((pk + 2.0).min(s.duration), s.duration);
            }
            let (a, b) = snap_to_pauses(s, words, &lines, a, b);
            let r1 = |x: f64| (x * 10.0).round() / 10.0;
            let (a, b) = (r1(a), r1(b).min((s.duration * 10.0).floor() / 10.0));
            let snippet: String = window_words(words, a, b).take(60).map(|w| w.text.trim()).collect::<Vec<_>>().join(" ");
            let alone = story::stands_alone(words, &lines, a, b);
            let mut reasons = reasons_for(s, a, b, words);
            let mut features = features_for(s, &spikes, sc / max_score, a, b, *pk, words);
            if let Some(x) = alone {
                features.insert("clear".into(), (x * 1000.0).round() / 1000.0);
                if x >= 0.8 {
                    reasons.insert(1, "Makes sense on its own".into());
                }
            }
            Candidate {
                index: 0,
                start: a,
                end: b,
                duration: r1(b - a),
                score: sc / max_score * (1.0 - care * (1.0 - alone.unwrap_or(story::UNKNOWN))),
                peak_t: *pk,
                reasons,
                snippet,
                features,
                taste: 0.0,
                trim: (r1(taste.lead_sec), r1(taste.tail_sec)),
            }
        })
        .filter(|c| !avoid.iter().any(|r| crate::taste::same_moment(*r, (c.start, c.end))))
        .collect();

    if !taste.is_neutral() {
        let mean = TasteModel::mean_of(cands.iter().map(|c| &c.features));
        for c in &mut cands {
            c.taste = (taste.preference(&c.features, &mean, &c.snippet) * 100.0).round() / 100.0;
            c.score *= c.taste.exp();
        }
    }
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
    // Moving edges can make neighbours collide: keep the better one.
    let mut picked: Vec<Candidate> = Vec::new();
    for c in cands {
        if picked.len() >= opts.top_k.max(1) {
            break;
        }
        if picked.iter().all(|p| overlap((c.start, c.end), (p.start, p.end)) < 0.25 * c.duration.min(p.duration)) {
            picked.push(c);
        }
    }
    let best = picked.first().map(|c| c.score).unwrap_or(1.0).max(1e-9);
    for (i, c) in picked.iter_mut().enumerate() {
        c.index = i;
        c.score = (c.score / best * 100.0).round();
    }
    (picked, scores)
}

/// Signals kept next to a harvested stream so it can be re-ranked in an instant.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedScan {
    pub signals: Signals,
    pub words: Vec<Word>,
    pub min_len: f64,
    pub max_len: f64,
    pub top_k: usize,
}

fn scan_path(vod: &VodRecord) -> PathBuf {
    vod_dir(&vod.channel_slug).join(format!("{}.scan.json", vod.id))
}

/// The words said in one part of a scanned stream. Empty when it was never transcribed.
pub fn said_between(vod: &VodRecord, start: f64, end: f64) -> Vec<Word> {
    let scan = std::fs::read(scan_path(vod)).ok().and_then(|b| serde_json::from_slice::<SavedScan>(&b).ok()).unwrap_or_default();
    window_words(&scan.words, start, end).cloned().collect()
}

fn save_scan(vod: &VodRecord, scan: &SavedScan) -> Result<(), String> {
    let p = scan_path(vod);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(p, serde_json::to_vec(scan).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Windows already judged in this stream: `(rejected, everything judged)`.
fn judged(vod: &VodRecord) -> (Vec<(f64, f64)>, Vec<crate::taste::Judgement>) {
    let js: Vec<_> = db::list_judgements(&vod.channel_slug).into_iter().filter(|j| j.vod_id == vod.id).collect();
    // A moment rejected only for its trimming comes back, trimmed better.
    let trim_only = |j: &crate::taste::Judgement| !j.reasons.is_empty() && j.reasons.iter().all(|r| !matches!(r.as_str(), "not_funny" | "nothing_happens"));
    (js.iter().filter(|j| !j.good && !trim_only(j)).map(|j| (j.start, j.end)).collect(), js)
}

/// Re-rank a stream with what has been learned since it was scanned. No download, no re-listening.
pub fn rerank(vod_id: &str) -> Result<VodRecord, String> {
    let mut vod = db::get_vod(vod_id).ok_or("Stream not found")?;
    let raw = std::fs::read(scan_path(&vod)).map_err(|_| "This stream was scanned by an older version. Scan it again to use your taste on it.".to_string())?;
    let scan: SavedScan = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let taste = crate::taste::load(&vod.channel_slug);
    let (avoid, _) = judged(&vod);
    let opts = WindowOpts { min_len: scan.min_len, max_len: scan.max_len, top_k: scan.top_k };
    let (cands, _) = build_candidates_with(&scan.signals, &scan.words, opts, &taste, &avoid);
    vod.candidates = serde_json::to_value(&cands).map_err(|e| e.to_string())?;
    db::upsert_vod(&vod)?;
    crate::events::publish("vod", json!({"vod_id": vod.id, "status": vod.status, "candidates": cands.len()}));
    Ok(vod)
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

pub async fn ytdlp_info(url: &str) -> Result<Value, String> {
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

/// A public list (a search, a channel's uploads) without opening each video. No login, no cookies.
pub async fn ytdlp_list(what: &str, most: usize) -> Result<Value, String> {
    let what = if what.starts_with("ytsearch") { what.to_string() } else { crate::util::validate_remote_media_url(what)? };
    let bin = crate::installer::find_tool("yt-dlp").ok_or("This needs the free link downloader (yt-dlp). Install it on the setup page first.")?;
    let run = crate::util::tokio_cmd(bin)
        .args(["-J", "--flat-playlist", "--no-warnings", "--ignore-config", "--extractor-args", "youtubetab:approximate_date", "--playlist-end", &most.to_string(), "--", &what])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(75), run).await.map_err(|_| "That took too long. Try again in a minute.".to_string())?.map_err(|e| format!("Couldn't start yt-dlp: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        tracing::info!(why = %why.chars().take(300).collect::<String>(), "couldn't read a public list");
        return Err(if why.contains("Sign in") || why.contains("429") {
            "The site is asking this computer to slow down. Try again later.".into()
        } else if why.contains("getaddrinfo") || why.contains("resolve") || why.contains("Temporary failure") {
            "I couldn't get online.".into()
        } else {
            "That page couldn't be read. Check the link opens in a private window.".into()
        });
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "That page couldn't be read.".to_string())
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

/// Fetch the live-chat replay, when the stream has one. Never fails the harvest: chat is a bonus.
pub async fn ytdlp_chat(url: &str, dir: &Path) -> Vec<crate::chat::ChatMessage> {
    let Ok(url) = crate::util::validate_remote_media_url(url) else { return Vec::new() };
    let run = crate::util::tokio_cmd("yt-dlp")
        .args(["--skip-download", "--no-playlist", "--no-warnings", "--write-subs", "--sub-langs", "live_chat", "-o", "chat", "--", &url])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1200), run).await;
    match tokio::fs::read_to_string(dir.join("chat.live_chat.json")).await {
        Ok(raw) => crate::chat::parse_chat(&raw),
        Err(_) => Vec::new(),
    }
}

/// Does this yt-dlp metadata say a chat replay exists?
pub fn has_chat_replay(info: &Value) -> bool {
    info["subtitles"]["live_chat"].is_array()
}

/// Loudness per second. Works on audio-only files too.
pub async fn scan_loudness(ctx: &JobCtx, src: &Path, dur: f64, tmp: &Path, from: f64, to: f64) -> Result<Vec<(f64, f64)>, String> {
    let src_s = src.to_string_lossy().to_string();
    let args: Vec<String> = [
        "-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-i", &src_s, "-vn", "-af",
        "aresample=8000,asetnsamples=n=8000:p=0,astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=rms.txt",
        "-f", "null", "-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    run_ffmpeg(&args, Some(tmp), dur, ctx, from, to, "Listening for loud moments").await?;
    Ok(parse_rms_levels(&std::fs::read_to_string(tmp.join("rms.txt")).unwrap_or_default()))
}

/// Scan a stream and fill its candidate list. A failure is written on the stream itself, so the
/// dashboard can say what went wrong instead of showing it as "analyzing" forever.
pub async fn job_harvest(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let res = harvest(ctx, payload).await;
    if let (Err(e), Some(mut vod)) = (&res, payload["vod_id"].as_str().and_then(db::get_vod)) {
        vod.status = "failed".into();
        vod.signals["error"] = json!(e);
        let _ = db::upsert_vod(&vod);
        crate::events::publish("vod", json!({"vod_id": vod.id, "status": "failed"}));
    }
    res
}

async fn harvest(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let vod_id = payload["vod_id"].as_str().ok_or("vod_id missing")?;
    let mut vod = db::get_vod(vod_id).ok_or("VOD not found")?;
    let opts = WindowOpts {
        min_len: payload["min_sec"].as_f64().unwrap_or(30.0),
        max_len: payload["max_sec"].as_f64().unwrap_or(90.0),
        top_k: payload["top_k"].as_u64().unwrap_or(8).clamp(1, 60) as usize,
    };
    let use_transcript = payload["use_transcript"].as_bool().unwrap_or(true);
    vod.status = "analyzing".into();
    let _ = db::upsert_vod(&vod);

    let mut heatmap = Vec::new();
    let mut chat_replay = false;
    let mut creator = vod.signals["creator"].clone();
    if !vod.source_url.is_empty() && (vod.source_path.is_empty() || !Path::new(&vod.source_path).exists()) {
        if looks_like_channel(&vod.source_url) {
            ctx.progress(1.0, "Finding their newest stream...");
            vod.source_url = resolve_latest_vod_url(&vod.source_url).await?;
        }
        ctx.progress(2.0, "Reading VOD metadata (yt-dlp)...");
        let info = ytdlp_info(&vod.source_url).await?;
        heatmap = parse_heatmap(&info);
        chat_replay = has_chat_replay(&info);
        creator = json!(["uploader", "channel"].iter().find_map(|k| info[*k].as_str()).unwrap_or("").chars().take(60).collect::<String>());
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
        sig.add_rms(&scan_loudness(ctx, &src, dur, tmp.path(), 46.0, 62.0).await?);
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
    let mut chat_messages = 0;
    if chat_replay {
        ctx.progress(75.0, "Reading the chat replay...");
        let msgs = ytdlp_chat(&vod.source_url, tmp.path()).await;
        chat_messages = msgs.len();
        sig.chat = crate::chat::chat_energy(&msgs, dur);
    }
    let mut words: Vec<Word> = Vec::new();
    let mut transcript_note = Value::Null;
    if use_transcript && has_audio && captions::stt_configured() {
        ctx.progress(76.0, "Transcribing VOD for hook phrases...");
        let c2 = ctx.clone();
        match captions::transcribe_with(&src, move |f| c2.progress(76.0 + 16.0 * f, &format!("Listening to the words, {:.0}% done", f * 100.0))).await {
            Ok(t) => {
                transcript_note = json!({"engine": t.engine, "words": t.words.len()});
                words = t.words;
                sig.add_hooks(&words);
            }
            Err(e) => transcript_note = json!({"error": e}),
        }
    }
    ctx.progress(92.0, "Ranking highlight windows...");
    let taste = crate::taste::load(&vod.channel_slug);
    let (avoid, _) = judged(&vod);
    let (cands, curve) = build_candidates_with(&sig, &words, opts, &taste, &avoid);
    vod.candidates = serde_json::to_value(&cands).unwrap_or(json!([]));
    vod.signals = json!({
        "curve": downsample(&curve, 400),
        "has_heatmap": !heatmap.is_empty(),
        "has_audio": has_audio,
        "creator": creator,
        "chat_messages": chat_messages,
        "transcript": transcript_note,
        "options": {"min_sec": opts.min_len, "max_sec": opts.max_len, "top_k": opts.top_k}
    });
    if let Err(e) = save_scan(&vod, &SavedScan { signals: sig, words, min_len: opts.min_len, max_len: opts.max_len, top_k: opts.top_k }) {
        tracing::warn!(vod = %vod.id, error = %e, "could not save the scan; re-ranking will need a fresh one");
    }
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

/// Remove a stream and its downloaded files. What it taught stays learned.
pub fn delete_vod(vod_id: &str) -> Result<(), String> {
    let vod = db::get_vod(vod_id).ok_or("That stream is already gone")?;
    let busy = db::list_jobs(200).into_iter().any(|j| matches!(j.status.as_str(), "queued" | "running") && (j.payload["vod_id"] == json!(vod_id) || j.payload["vod"]["vod_id"] == json!(vod_id)));
    if busy {
        return Err("Still working on this stream. Try again when it's finished.".into());
    }
    let dir = vod_dir(&vod.channel_slug);
    let media = PathBuf::from(&vod.source_path);
    // Only ever delete copies CutLoop made itself, never a file that lives somewhere else.
    if media.parent() == Some(dir.as_path()) && media.is_file() {
        std::fs::remove_file(&media).map_err(|e| format!("Could not delete the video file: {e}"))?;
    }
    let _ = std::fs::remove_file(scan_path(&vod));
    // What was heard, and any half-finished listening.
    let heard = media.file_name().map(|n| format!(".{}.", n.to_string_lossy())).unwrap_or_default();
    if media.parent() == Some(dir.as_path()) && heard.len() > 2 {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(&heard) && (n.ends_with(".transcript.json") || n.ends_with(".part.json")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir.join("frames").join(&vod.id));
    db::delete_vod(vod_id)
}

/// Is this a creator's page rather than one video?
pub fn looks_like_channel(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    if l.contains("twitch.tv/") {
        return !l.contains("/videos/") && !l.contains("/clip/") && !l.contains("clips.twitch.tv");
    }
    let page = l.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    l.contains("/@") || l.contains("/channel/") || l.contains("/c/") || l.contains("/user/") || page.ends_with("/streams") || page.ends_with("/videos")
}

/// Pages to look for past streams on, best first.
pub fn creator_pages(url: &str) -> Vec<String> {
    let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/').to_string();
    if base.to_ascii_lowercase().contains("twitch.tv/") {
        let root = base.trim_end_matches("/videos");
        return vec![format!("{root}/videos?filter=archives&sort=time")];
    }
    let lower = base.to_ascii_lowercase();
    if ["/streams", "/videos", "/shorts", "/live"].iter().any(|t| lower.ends_with(t)) {
        return vec![base];
    }
    vec![format!("{base}/streams"), format!("{base}/videos")]
}

/// Finished videos in a `yt-dlp -J --flat-playlist` listing: `(url, title)`, newest first.
/// Streams that are still live or haven't started are skipped until they're over.
pub fn parse_listing(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for e in v["entries"].as_array().into_iter().flatten() {
        if e["entries"].is_array() {
            out.extend(parse_listing(e));
        } else if !matches!(e["live_status"].as_str(), Some("is_live" | "is_upcoming" | "post_live"))
            && let Some(u) = e["url"].as_str().or_else(|| e["webpage_url"].as_str()).filter(|u| u.starts_with("http"))
        {
            out.push((u.to_string(), e["title"].as_str().unwrap_or("").to_string()));
        }
    }
    out
}

/// A creator's most recent finished streams (falling back to normal uploads).
pub async fn recent_vods(creator_url: &str, limit: usize) -> Result<Vec<(String, String)>, String> {
    let url = crate::util::validate_remote_media_url(creator_url)?;
    let mut last_err = "No finished streams found on that page yet.".to_string();
    for page in creator_pages(&url) {
        let run = crate::util::tokio_cmd("yt-dlp")
            .args(["-J", "--flat-playlist", "--no-warnings", "--playlist-end", &limit.to_string(), "--", &page])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(std::time::Duration::from_secs(120), run)
            .await
            .map_err(|_| "The site took too long to answer.".to_string())?
            .map_err(|e| format!("The link downloader (yt-dlp) isn't installed: {e}"))?;
        if !out.status.success() {
            last_err = String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("yt-dlp failed").chars().take(200).collect();
            continue;
        }
        let list = serde_json::from_slice::<Value>(&out.stdout).map(|v| parse_listing(&v)).unwrap_or_default();
        if !list.is_empty() {
            return Ok(list);
        }
    }
    Err(last_err)
}

/// Creator page → their newest finished stream. Direct video links pass through.
pub async fn resolve_latest_vod_url(raw_url: &str) -> Result<String, String> {
    let url = crate::util::validate_remote_media_url(raw_url)?;
    if !looks_like_channel(&url) {
        return Ok(url);
    }
    recent_vods(&url, 5).await?.into_iter().next().map(|v| v.0).ok_or_else(|| "No finished streams found on that page yet.".into())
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
            "top_k": 24,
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
            "vod": {"vod_id": vod.id, "candidate": idx, "start": start, "end": end, "reasons": cand["reasons"], "autopilot": true}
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
    fn creator_links_and_listings() {
        assert!(looks_like_channel("https://www.youtube.com/@someone"));
        assert!(looks_like_channel("https://www.twitch.tv/someone"));
        assert!(looks_like_channel("https://www.twitch.tv/someone/videos"));
        assert!(!looks_like_channel("https://www.twitch.tv/videos/12345"));
        assert!(!looks_like_channel("https://www.youtube.com/watch?v=abc"));
        assert_eq!(creator_pages("https://www.youtube.com/@a?si=x"), vec!["https://www.youtube.com/@a/streams", "https://www.youtube.com/@a/videos"]);
        assert_eq!(creator_pages("https://www.twitch.tv/a/videos"), vec!["https://www.twitch.tv/a/videos?filter=archives&sort=time"]);
        let v = json!({"entries": [
            {"url": "https://y/1", "title": "live now", "live_status": "is_live"},
            {"entries": [{"url": "https://y/2", "title": "done", "live_status": "was_live"}]},
            {"url": "abc"}
        ]});
        assert_eq!(parse_listing(&v), vec![("https://y/2".to_string(), "done".to_string())]);
    }

    fn sentence(at: f64, text: &str) -> Vec<Word> {
        text.split(' ').enumerate().map(|(i, t)| w(at + i as f64 * 0.35, t)).collect()
    }

    #[test]
    fn edges_snap_to_pauses_in_speech() {
        let mut s = Signals::new(200.0);
        s.loudness_db = vec![-30.0; 200];
        let mut words = sentence(97.0, "so I was walking down the street and then.");
        words.extend(sentence(130.0, "this is the punchline right here you guys!"));
        words.extend(sentence(140.0, "anyway back to the game"));
        let (a, b) = snap_to_pauses(&s, &words, &story::lines(&words), 98.5, 131.0);
        assert!((94.0..=97.0).contains(&a), "opens before the sentence: {a}");
        assert!((132.6..=136.0).contains(&b), "lets the punchline finish: {b}");
    }

    #[test]
    fn taste_reorders_and_never_repeats_a_rejected_moment() {
        let mut s = Signals::new(1800.0);
        s.loudness_db = vec![-32.0; 1800];
        for t in [300, 700, 1100, 1500] {
            for i in 0..8 {
                s.loudness_db[t + i] = -10.0;
            }
        }
        s.chat = vec![0.0; 1800];
        for i in 0..8 {
            s.chat[1100 + i] = 0.5;
        }
        let o = WindowOpts { min_len: 20.0, max_len: 60.0, top_k: 3 };
        let (before, _) = build_candidates(&s, &[], o);
        assert_eq!(before.len(), 3);
        let reject = (before[0].start, before[0].end);
        let (after, _) = build_candidates_with(&s, &[], o, &TasteModel { bad: 1, ..Default::default() }, &[reject]);
        assert!(after.iter().all(|c| !crate::taste::same_moment(reject, (c.start, c.end))));
        assert_eq!(after.len(), 3, "a rejected moment is replaced by the next one");
        let (short, _) = build_candidates_with(&s, &[], o, &TasteModel { bad: 1, target_len: Some(12.0), ..Default::default() }, &[]);
        assert!(short.iter().all(|c| c.duration < 24.0), "learned length beats the default range");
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
