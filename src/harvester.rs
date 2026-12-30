//! VOD Harvester & auto-highlight moment finder.
//!
//! Ingests a YouTube / Twitch VOD (via `yt-dlp`, when installed) or an uploaded long-form MP4,
//! then fuses its signals into a per-second "moment score": clips viewers already made
//! (`crowd.rs`), YouTube Most-Replayed heatmap peaks, stretches livelier than what's around them,
//! and live-chat hype. Windows grown around the peaks are ranked, given a second
//! opinion by an AI that reads what was said (`judge.rs`), re-ranked by the channel's learned taste (`taste.rs`), trimmed to whole thoughts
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
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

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
    /// Moments viewers clipped themselves (empty when nobody did, or nobody could).
    #[serde(default)]
    pub crowd: Vec<crate::crowd::Moment>,
    /// What the AI thought of the likeliest moments, from the words alone.
    #[serde(default)]
    pub marks: Vec<crate::judge::Mark>,
}

impl Signals {
    pub fn new(duration: f64) -> Self {
        let n = duration.ceil().max(1.0) as usize;
        Signals { duration, loudness_db: vec![-90.0; n], heatmap: vec![0.0; n], hooks: vec![0.0; n], scenes: vec![0.0; n], chat: Vec::new(), crowd: Vec::new(), marks: Vec::new() }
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

/// No sound at all: a muted part or a dead microphone. The quietest room is well above this.
const SILENT_DB: f64 = -80.0;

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
    db.iter().zip(medians).map(|(d, m)| if *d <= SILENT_DB { 0.0 } else { (d - m).max(0.0) }).collect()
}

/// How lively each part is next to the ten minutes on either side of it, 0..1.
///
/// This is for streams nobody clipped or replayed, and it's a guess. Checked against 890 moments
/// viewers clipped in 38 streams, about one pick in six was one of them: two to three times better
/// than luck, and models trained on sound and words did no better.
///
/// Muted parts are left out of "around it": counted in, ordinary talk beside one looks lively and
/// the real moments sink. (The numbers above are from before that.)
pub fn liveliness(db: &[f64]) -> Vec<f64> {
    const AROUND: usize = 600;
    let heard: Vec<f64> = db.iter().map(|d| if *d > SILENT_DB { 1.0 } else { 0.0 }).collect();
    let x: Vec<f64> = db.iter().zip(&heard).map(|(d, h)| d.max(-60.0) * h).collect();
    let mean = moving_avg(&x, AROUND);
    let sq = moving_avg(&x.iter().map(|v| v * v).collect::<Vec<_>>(), AROUND);
    let share = moving_avg(&heard, AROUND);
    // Silence is not lively, and neither is a recording where nothing ever changes.
    let z: Vec<f64> = (0..x.len())
        .map(|i| {
            if heard[i] == 0.0 {
                return -1.5;
            }
            let (mean, sq) = (mean[i] / share[i], sq[i] / share[i]);
            (x[i] - mean) / (sq - mean * mean).max(0.0).sqrt().max(1.5)
        })
        .collect();
    // Mostly the stretch, and a little of the few seconds around each point, to find its middle.
    let (wide, near) = (moving_avg(&z, 10), moving_avg(&z, 2));
    let mut s: Vec<f64> = wide.iter().zip(near).map(|(w, n)| 0.85 * w + 0.15 * n).collect();
    // Long streams open with a waiting screen and its music.
    if s.len() > 1800 {
        s[..120].iter_mut().for_each(|v| *v *= 0.4);
    }
    let top = s.iter().cloned().fold(0.0, f64::max).max(1e-9);
    s.iter().map(|v| (v / top).max(0.0)).collect()
}

/// A part of the video that viewers went back to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Replay {
    /// The part YouTube measured. On a two-hour stream that's over a minute long.
    pub part: (f64, f64),
    /// The liveliest stretch of it: the graph can't say which seconds, so this is a best guess.
    pub best: (f64, f64),
    /// 0..1, next to the most replayed part.
    pub how: f64,
}

/// Bumps in the most-replayed graph, biggest first.
///
/// Raw height would be misleading: every video is watched most at the start and less and less
/// after, so a part has to stand out from what's around it.
pub fn replays(s: &Signals, opts: WindowOpts) -> Vec<Replay> {
    let n = s.heatmap.len();
    let mut parts: Vec<(usize, usize, f64)> = Vec::new();
    for (i, v) in s.heatmap.iter().enumerate() {
        match parts.last_mut() {
            Some(p) if p.2 == *v => p.1 = i + 1,
            _ => parts.push((i, i + 1, *v)),
        }
    }
    let over: Vec<f64> = (0..parts.len())
        .map(|i| {
            let mut near: Vec<f64> = parts[i.saturating_sub(8)..(i + 9).min(parts.len())].iter().map(|p| p.2).collect();
            near.sort_by(f64::total_cmp);
            (parts[i].2 - near[(near.len() - 1) / 2]).max(0.0)
        })
        .collect();
    let bump = |i: usize| i > 0 && over[i] > 0.05 && parts[i].2 >= parts[i - 1].2 && parts.get(i + 1).is_none_or(|p| parts[i].2 > p.2);
    let top = (0..parts.len()).filter(|i| bump(*i)).map(|i| over[i]).fold(0.0, f64::max);
    let lively = liveliness(&s.loudness_db);
    // The shortest can be set above the longest, and then the shortest wins.
    let least = opts.min_len.min(s.duration);
    let most = opts.max_len.clamp(1.0, 45.0f64.max(opts.min_len)).max(least);
    let mut out: Vec<Replay> = (0..parts.len())
        .filter(|i| bump(*i) && over[*i] >= 0.15 * top)
        .map(|i| {
            let (a, b, _) = parts[i];
            let len = ((b - a) as f64).clamp(least, most).round() as usize;
            let len = len.clamp(1, n);
            // Never further out than a clip shorter than the asked-for length needs.
            let last = b.saturating_sub(len).max(a).min(n - len);
            let sum = |x: usize| lively.get(x..x + len).map_or(0.0, |v| v.iter().sum::<f64>());
            let at = (a.min(last)..=last).max_by(|x, y| sum(*x).total_cmp(&sum(*y))).unwrap_or(last);
            Replay { part: (a as f64, b as f64), best: (at as f64, (at + len) as f64), how: over[i] / top }
        })
        .collect();
    out.sort_by(|a, b| b.how.total_cmp(&a.how));
    out
}

/// Fused, smoothed per-second moment score in 0..1.
pub fn score_timeline(s: &Signals) -> Vec<f64> {
    let n = s.len();
    if n == 0 {
        return Vec::new();
    }
    let loud = liveliness(&s.loudness_db);
    let (wl, wc) = if s.chat.iter().any(|v| *v > 0.0) { (3.0 / 7.0, 4.0 / 7.0) } else { (1.0, 0.0) };
    // Not in here, though they all still count for taste:
    // - phrases like "oh my god": on real streams they made the picks worse, because streamers say
    //   them all day;
    // - cuts: in a stream with only a few, one switch to a waiting screen looked like a highlight;
    // - the height of the most-replayed graph: every video is watched most at the start. Its bumps
    //   are what counts, and they come next.
    let mut raw: Vec<f64> = (0..n).map(|i| wl * loud[i] + wc * s.chat.get(i).copied().unwrap_or(0.0)).collect();
    // What viewers went back to and what they clipped stand above everything measured.
    for r in replays(s, WindowOpts { min_len: 15.0, max_len: 60.0, top_k: 0 }) {
        for x in raw.iter_mut().take(r.best.1 as usize).skip(r.best.0 as usize) {
            *x = x.max((0.5 + 0.5 * r.how) * 1.2);
        }
    }
    let best = s.crowd.iter().map(|m| m.strength()).fold(0.0, f64::max);
    for m in &s.crowd {
        for x in raw.iter_mut().take(m.end.ceil() as usize).skip(m.start.max(0.0) as usize) {
            *x = x.max(0.5 + 0.5 * m.strength() / best) * 1.2;
        }
    }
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

/// The lively stretch around a peak: out to where the score falls halfway back to what's normal
/// there, carried across short dips, because nobody is loud every single second.
fn stretch(scores: &[f64], p: usize, most: usize) -> (usize, usize) {
    const DIP: usize = 5;
    let mut near = scores[p.saturating_sub(300)..(p + 301).min(scores.len())].to_vec();
    near.sort_by(f64::total_cmp);
    let normal = near[(near.len() - 1) / 2];
    let up = |i: usize| scores[i] > 0.0 && scores[i] >= (normal + scores[p]) / 2.0;
    let (mut a, mut b) = (p, p);
    while let Some(i) = (a.saturating_sub(DIP)..a).find(|i| up(*i)).filter(|_| p - a < most) {
        a = i;
    }
    while let Some(i) = (b + 1..(b + 1 + DIP).min(scores.len())).rev().find(|i| up(*i)).filter(|_| b - p < most) {
        b = i;
    }
    (a, b + 1)
}

/// Windows grown around the peaks, best first, with non-maximum suppression:
/// `(start, end, score, peak)`.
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
    // A flat top is one peak, not one for each of its seconds: they'd leave no room for the rest.
    let mut apart: Vec<usize> = Vec::new();
    for p in peaks {
        if apart.len() >= opts.top_k.max(1) * 6 {
            break;
        }
        if apart.iter().all(|a| a.abs_diff(p) > 10) {
            apart.push(p);
        }
    }
    let mut peaks = apart;
    if peaks.is_empty() {
        peaks.push(0);
    }
    let mut wins: Vec<(f64, f64, f64, f64)> = Vec::new();
    for &p in &peaks {
        let at = p as f64;
        // Scored on a stretch of the same length for all of them, so a long moment isn't marked
        // down for being long.
        let start = (at - 0.3 * min_len).clamp(0.0, (duration - min_len).max(0.0));
        let (si, ei) = (start as usize, ((start + min_len).ceil() as usize).min(n).max(start as usize + 1));
        let seg = &scores[si..ei];
        let mean = seg.iter().sum::<f64>() / seg.len() as f64;
        let max = seg.iter().cloned().fold(0.0, f64::max);
        // Cut around the whole of it, with a moment before to see it coming and one after to land.
        let (a, b) = stretch(scores, p, max_len.ceil() as usize);
        let (mut a, mut b) = (a as f64 - 4.0, b as f64 + 2.0);
        // Too short: the room goes mostly before, because what led up to it is what's missing.
        let short = (min_len - (b - a)).max(0.0);
        a -= 0.65 * short;
        b += 0.35 * short;
        // Too long: keep the end, where it pays off, but never lose the peak itself.
        if b - a > max_len {
            a = (b - max_len).min(at - 0.3 * max_len);
        }
        let len = (b - a).min(max_len);
        let start = a.clamp(0.0, (duration - len).max(0.0));
        wins.push((start, (start + len).min(duration), 0.6 * mean + 0.4 * max, at));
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

/// The viewer-clipped moment this window shows, if most of either is inside the other.
fn clipped(s: &Signals, start: f64, end: f64) -> Option<&crate::crowd::Moment> {
    s.crowd.iter().find(|m| overlap((start, end), (m.start, m.end)) > 0.5 * (m.end - m.start).min(end - start))
}

/// The replayed part this window shows. YouTube's parts can be minutes long, so only the stretch
/// picked out of one counts: another window in the same part isn't what viewers went back to.
fn replayed(all: &[Replay], start: f64, end: f64) -> Option<&Replay> {
    all.iter().find(|r| crate::taste::same_moment(r.best, (start, end)))
}

/// Where a window came from.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Guess,
    Replay,
    Clip,
}

/// Did viewers point at this window, by clipping it or by going back to it?
fn from_viewers(s: &Signals, back: &[Replay], start: f64, end: f64) -> bool {
    clipped(s, start, end).is_some() || replayed(back, start, end).is_some()
}

/// What a card says when nothing viewers did backs it up.
const MY_GUESS: &str = "My guess: a lively stretch";

/// Explain why a window was chosen (for the Studio UI).
pub fn reasons_for(s: &Signals, back: &[Replay], start: f64, end: f64) -> Vec<String> {
    let (si, ei) = (start as usize, (end.ceil() as usize).min(s.len()));
    let mut r = Vec::new();
    if si >= ei {
        return r;
    }
    if let Some(m) = clipped(s, start, end) {
        r.push(m.why());
        // Clips nobody named carry the stream's own long title.
        if (3..=48).contains(&m.title.chars().count()) {
            r.push(format!("They called it \u{201c}{}\u{201d}", m.title));
        }
    }
    let again = replayed(back, start, end);
    if let Some(p) = again {
        r.push(if p.how >= 1.0 { "The biggest jump in replays" } else { "Viewers replayed this part" }.into());
    }
    if s.chat.get(si..ei.min(s.chat.len())).is_some_and(|c| c.iter().cloned().fold(0.0, f64::max) >= 0.45) {
        r.push("Chat went wild".into());
    }
    if clipped(s, start, end).is_none() && again.is_none() {
        // Nobody backed this one up, so say so.
        r.push(if ai_liked(s, start, end) { format!("{MY_GUESS}, and the AI liked what was said") } else { MY_GUESS.into() });
    }
    r
}

/// The AI put this in the top third of what it read. The same mark for nearly everything says nothing.
fn ai_liked(s: &Signals, start: f64, end: f64) -> bool {
    let Some(m) = mark_of(s, start, end) else { return false };
    s.marks.len() >= 6 && s.marks.iter().filter(|o| o.mark >= m).count() * 3 <= s.marks.len()
}

fn mark_of(s: &Signals, start: f64, end: f64) -> Option<f64> {
    s.marks.iter().find(|m| crate::taste::same_moment((m.start, m.end), (start, end))).map(|m| m.mark)
}

/// Measure one window for the taste model.
pub fn features_for(s: &Signals, back: &[Replay], spikes: &[f64], energy: f64, start: f64, end: f64, peak: f64, words: &[Word]) -> Features {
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
        ("replay", replayed(back, start, end).map_or(0.0, |r| r.how)),
        ("viewers", clipped(s, start, end).map_or(0.0, |m| m.strength() / 6.0)),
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
                if right - left < 0.35 && !prev.is_some_and(|w| w.text.trim_end().ends_with(captions::SENTENCE_ENDS)) {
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

/// Let the laugh play. When a clip stops on somebody's last word and what follows, with nobody
/// talking, is about as loud as they were, the end runs on until it dies down: four seconds at
/// most. Steady game sound or music doesn't count, so it has to stand clear of what this part of
/// the stream sounds like when nobody talks. Gives back `end` itself when there's nothing to keep.
fn let_it_land(s: &Signals, words: &[Word], lines: &[story::Line], end: f64, latest: f64) -> f64 {
    const MOST: f64 = 4.0;
    let next = lines.partition_point(|l| l.end < end + 0.05);
    let Some(line) = next.checked_sub(1).map(|i| &lines[i]).filter(|l| end - l.end < 0.6) else { return end };
    let quiet_until = lines.get(next).map_or(s.duration, |l| l.start - 0.15);
    let latest = latest.min(line.end + MOST).min(quiet_until);
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let level = mean(s.loudness_db.get(line.start as usize..(line.end.ceil() as usize).min(s.len())).unwrap_or(&[]));
    // The first whole second after the last word.
    let from = line.end.ceil() as usize;
    let mut hush: Vec<f64> = (from.saturating_sub(60)..(from + 60).min(s.len()))
        .filter(|i| !(from..from + MOST as usize).contains(i))
        .filter(|i| {
            let t = *i as f64;
            words.get(words.partition_point(|w| w.end <= t)).is_none_or(|w| w.start >= t + 1.0)
        })
        .map(|i| s.loudness_db[i])
        .collect();
    if hush.len() < 5 {
        return end;
    }
    hush.sort_by(f64::total_cmp);
    let need = (level - 4.0).max(hush[hush.len() / 2] + 6.0);
    let mut out = end;
    for i in from..s.len() {
        if s.loudness_db[i] < need || out >= latest {
            break;
        }
        out = out.max((i as f64 + 1.0).min(latest));
    }
    out
}

/// This many moments clipped or replayed by viewers, and CutLoop stops adding guesses of its own.
const ENOUGH_PICKS: usize = 6;
/// This many taps about length, and it's how somebody likes their clips and not about one card.
const SURE_LENGTH: u32 = 3;
/// The most a pick can score when nothing viewers did backs up any of them.
const BEST_GUESS: f64 = 60.0;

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
        // No wider after a single tap: one "too short" sets this to 1.25 times that card, so with more
        // room below, the same card could come back as short as it was.
        Some(t) => ((t * 0.8).max(5.0), t * 1.2),
        // Leave room for snapping to pauses, so clips still land inside the asked-for range.
        None if opts.max_len - opts.min_len > 20.0 => (opts.min_len + 2.5, opts.max_len - 9.0),
        None => (opts.min_len, opts.max_len),
    };
    let back = replays(s, WindowOpts { min_len, max_len, top_k: 0 });
    // Look at far more moments than needed, so taste has something to choose from and there are
    // guesses left when viewers already picked the best ones.
    let pool = WindowOpts { min_len, max_len, top_k: if taste.is_neutral() && avoid.is_empty() && words.is_empty() && s.crowd.is_empty() && back.is_empty() { opts.top_k } else { opts.top_k * 3 + avoid.len() + 6 } };
    let wins = propose_windows(&scores, s.duration, pool);
    let max_score = wins.iter().map(|w| w.2).fold(0.0, f64::max).max(1e-9);
    // Drop filler windows that carry almost none of the best window's energy (always keep one).
    let mut kept: Vec<_> = wins.iter().enumerate().filter(|(i, w)| *i == 0 || w.2 >= 0.12 * max_score).map(|(_, w)| (w.0, w.1, w.2, w.3, Source::Guess)).collect();
    // A replayed part gets one card, for its liveliest stretch, and no guesses next to it.
    let in_replay = |w: (f64, f64)| back.iter().any(|r| (r.part.0..r.part.1).contains(&((w.0 + w.1) / 2.0)));
    if !s.crowd.is_empty() || !back.is_empty() {
        // Viewers already did the picking: start from exactly what they clipped or went back to,
        // and let what was only measured fill in behind it.
        kept.retain(|w| s.crowd.iter().all(|m| overlap((w.0, w.1), (m.start, m.end)) < 3.0) && back.iter().all(|r| overlap((w.0, w.1), r.best) < 3.0) && !in_replay((w.0, w.1)));
        // Only a strong guess earns a place, and only after them.
        let guess = kept.iter().map(|w| w.2).fold(0.0, f64::max).max(1e-9);
        kept.retain(|w| w.2 >= 0.4 * guess);
        kept.iter_mut().for_each(|w| w.2 *= 0.3 * max_score / guess);
        for r in back.iter().filter(|r| s.crowd.iter().all(|m| overlap(r.best, (m.start, m.end)) < 3.0)) {
            kept.push((r.best.0, r.best.1.min(s.duration), max_score * (0.3 + 0.7 * r.how), r.best.0 + 0.6 * (r.best.1 - r.best.0), Source::Replay));
        }
        let best = s.crowd.iter().map(|m| m.strength()).fold(0.0, f64::max);
        // Viewers chose these lengths, so only one that was asked for a few times changes them much.
        let (least, most) = if taste.target_len.is_some() && taste.length_votes >= SURE_LENGTH { (min_len, max_len) } else { (opts.min_len.min(15.0), opts.max_len) };
        for m in &s.crowd {
            let (a, b) = (m.start.max(0.0), m.end.min(s.duration));
            // A long clip keeps its end: that's where the thing happens, and people press the button after.
            let a = a.max(b - most);
            // A very short one gets a little room, mostly before it, so it makes sense.
            let short = (least - (b - a)).max(0.0);
            let (a, b) = ((a - 0.65 * short).max(0.0), (b + 0.35 * short).min(s.duration));
            if b - a >= 4.0 {
                kept.push((a, b, max_score * (0.3 + 0.7 * m.strength() / best), a + 0.6 * (b - a), Source::Clip));
            }
        }
    }
    let spikes = loudness_spikes(&s.loudness_db);
    let lines = story::lines(words);
    // Excitement leads and making sense on its own is a nudge, until "Needs context" taps raise it.
    let care = 0.2 * (1.0 + taste.clarity);

    let mut cands: Vec<Candidate> = kept
        .iter()
        .filter_map(|(st, en, sc, pk, from)| {
            let (mut a, mut b) = (*st, *en);
            if !taste.is_neutral() {
                a = (a - taste.lead_sec).clamp(0.0, (pk - 1.0).max(0.0));
                b = (b + taste.tail_sec).clamp((pk + 2.0).min(s.duration), s.duration);
            }
            let (mut a, mut b) = snap_to_pauses(s, words, &lines, a, b);
            // Whole sentences at both ends can add up to more than they asked for. Then it opens on
            // a later one (a line is looked for up to 6 s before the given start, and a bit).
            let longest = opts.max_len.max(max_len);
            if *from != Source::Clip && b - a > longest {
                let later = snap_to_pauses(s, words, &lines, b - longest + 6.2, b).0;
                if later < *pk && b - later >= min_len.min(opts.min_len) {
                    a = later;
                }
            }
            // Viewers chose their own endings, and so did anyone who taps "Drags at the end".
            if *from != Source::Clip && taste.tail_sec > -1.0 {
                b = let_it_land(s, words, &lines, b, a + if taste.target_len.is_some() { max_len } else { longest });
            }
            if *from == Source::Guess && in_replay((a, b)) {
                return None;
            }
            let r1 = |x: f64| (x * 10.0).round() / 10.0;
            let (a, b) = (r1(a), r1(b).min((s.duration * 10.0).floor() / 10.0));
            let snippet: String = window_words(words, a, b).take(60).map(|w| w.text.trim()).collect::<Vec<_>>().join(" ");
            let alone = story::stands_alone(words, &lines, a, b);
            let mut reasons = reasons_for(s, &back, a, b);
            let mut features = features_for(s, &back, &spikes, sc / max_score, a, b, *pk, words);
            if let Some(x) = alone {
                features.insert("clear".into(), (x * 1000.0).round() / 1000.0);
                if x >= 0.8 {
                    reasons.push("Makes sense on its own".into());
                }
            }
            Some(Candidate {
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
            })
        })
        .filter(|c| !avoid.iter().any(|r| crate::taste::same_moment(*r, (c.start, c.end))))
        .collect();

    // The AI reorders what was only measured. What viewers picked is not up for debate.
    let read: Vec<(usize, f64)> = cands.iter().enumerate().filter(|(_, c)| !from_viewers(s, &back, c.start, c.end)).filter_map(|(i, c)| Some((i, mark_of(s, c.start, c.end)?))).collect();
    let scores_then: Vec<f64> = read.iter().map(|(i, _)| cands[*i].score).collect();
    for ((i, _), new) in read.iter().zip(crate::judge::reorder(&scores_then, &read.iter().map(|x| x.1).collect::<Vec<_>>())) {
        cands[*i].score = new;
    }

    if !taste.is_neutral() {
        let mean = TasteModel::mean_of(cands.iter().map(|c| &c.features));
        for c in &mut cands {
            c.taste = (taste.preference(&c.features, &mean, &c.snippet) * 100.0).round() / 100.0;
            // Your taste reorders what viewers liked, but a few taps don't outvote thousands of them.
            let sway = if from_viewers(s, &back, c.start, c.end) { c.taste.clamp(-1.0, 1.0) * 0.2 } else { c.taste };
            c.score *= sway.exp();
        }
    }
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
    // Moving edges can make neighbours collide: keep the better one.
    let apart = |c: &Candidate, p: &Candidate| overlap((c.start, c.end), (p.start, p.end)) < 0.25 * c.duration.min(p.duration);
    // Moments, not windows: two windows on the same one are still one card.
    let mut theirs: Vec<&Candidate> = Vec::new();
    for c in cands.iter().filter(|c| from_viewers(s, &back, c.start, c.end)) {
        if theirs.iter().all(|p| apart(c, p)) {
            theirs.push(c);
        }
    }
    let viewers_picked = theirs.len();
    let mut picked: Vec<Candidate> = Vec::new();
    for c in cands {
        if picked.len() >= opts.top_k.max(1) {
            break;
        }
        // With enough picks made by real people, guesses only water them down.
        if viewers_picked >= ENOUGH_PICKS && !from_viewers(s, &back, c.start, c.end) {
            continue;
        }
        if picked.iter().all(|p| apart(&c, p)) {
            picked.push(c);
        }
    }
    let best = picked.first().map(|c| c.score).unwrap_or(1.0).max(1e-9);
    // Next to other streams, a best guess is still a guess: only moments that viewers replayed,
    // clipped or went wild over in chat fill the bar.
    let backed = |c: &Candidate| from_viewers(s, &back, c.start, c.end) || c.features.get("chat").is_some_and(|v| *v >= 0.45);
    let full = if picked.iter().any(backed) { 100.0 } else { BEST_GUESS };
    for (i, c) in picked.iter_mut().enumerate() {
        c.index = i;
        c.score = (c.score / best * full).round();
    }
    (picked, scores)
}

/// The guesses worth an AI's time. None when nothing was said, or when viewers picked enough moments
/// that no guess will be shown.
pub fn worth_reading(s: &Signals, words: &[Word], opts: WindowOpts, taste: &TasteModel, avoid: &[(f64, f64)]) -> Vec<(f64, f64)> {
    if words.is_empty() {
        return Vec::new();
    }
    let guess = |c: &Candidate| c.reasons.iter().any(|r| r.starts_with(MY_GUESS));
    build_candidates_with(s, words, WindowOpts { top_k: crate::judge::MOST, ..opts }, taste, avoid).0.iter().filter(|c| guess(c)).map(|c| (c.start, c.end)).collect()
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

fn last_scan(vod: &VodRecord) -> SavedScan {
    std::fs::read(scan_path(vod)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The words said in one part of a scanned stream. Empty when it was never transcribed.
pub fn said_between(vod: &VodRecord, start: f64, end: f64) -> Vec<Word> {
    window_words(&last_scan(vod).words, start, end).cloned().collect()
}

fn save_scan(vod: &VodRecord, scan: &SavedScan) -> Result<(), String> {
    let p = scan_path(vod);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(p, serde_json::to_vec(scan).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Moments already settled in this stream: `(every one of them, the liked ones)`. None of them
/// needs a new card, so the picks are all new ones.
fn settled(vod: &VodRecord) -> (Vec<(f64, f64)>, Vec<(f64, f64)>) {
    let js: Vec<_> = db::list_judgements(&vod.channel_slug).into_iter().filter(|j| j.vod_id == vod.id).collect();
    // A moment rejected only for its trimming comes back, trimmed better.
    let trim_only = |j: &crate::taste::Judgement| !j.reasons.is_empty() && j.reasons.iter().all(|r| !matches!(r.as_str(), "not_funny" | "nothing_happens"));
    let win = |j: &crate::taste::Judgement| (j.start, j.end);
    (js.iter().filter(|j| j.good || !trim_only(j)).map(win).collect(), js.iter().filter(|j| j.good).map(win).collect())
}

/// New picks, and after them the liked ones from last time, which keep their score and reasons.
fn with_liked(new: Vec<Candidate>, old: &Value, liked: &[(f64, f64)]) -> Vec<Candidate> {
    let same = |a: f64, b: f64| (a - b).abs() < 0.051;
    let old = old.as_array().into_iter().flatten().filter_map(|c| serde_json::from_value::<Candidate>(c.clone()).ok());
    let kept = old.filter(|c| liked.iter().any(|l| same(l.0, c.start) && same(l.1, c.end)));
    let mut all: Vec<Candidate> = new.into_iter().chain(kept).collect();
    all.iter_mut().enumerate().for_each(|(i, c)| c.index = i);
    all
}

/// Re-rank a stream with what has been learned since it was scanned. No download, no re-listening.
pub fn rerank(vod_id: &str) -> Result<VodRecord, String> {
    let mut vod = db::get_vod(vod_id).ok_or("Stream not found")?;
    let raw = std::fs::read(scan_path(&vod)).map_err(|_| "This stream was scanned by an older version. Scan it again to use your taste on it.".to_string())?;
    let scan: SavedScan = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let taste = crate::taste::load(&vod.channel_slug);
    let (avoid, liked) = settled(&vod);
    let opts = WindowOpts { min_len: scan.min_len, max_len: scan.max_len, top_k: scan.top_k };
    let (cands, _) = build_candidates_with(&scan.signals, &scan.words, opts, &taste, &avoid);
    let cands = with_liked(cands, &vod.candidates, &liked);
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

/// Which version of a video to get: the biggest whose short side is at most 1080, so an upright one
/// comes in full size too. `to_watch` is for videos that get played here: H.264 plays everywhere, and
/// HDR colours would come out wrong in a clip.
pub fn formats(to_watch: bool) -> [&'static str; 4] {
    ["-f", "bv*[ext=mp4]+ba[ext=m4a]/b", "-S", if to_watch { "res:1080,fps,hdr:SDR,vcodec:h264" } else { "res:1080" }]
}

/// Half-made files that go away when the work on them is stopped. They're named `<id>.` and then something.
struct Unfinished {
    dir: PathBuf,
    own: String,
    done: bool,
    /// Trying again can go on from these, so closing CutLoop leaves them.
    resumes: bool,
}

impl Unfinished {
    fn new(dir: &Path, own: String, resumes: bool) -> Self {
        Unfinished { dir: dir.to_path_buf(), own, done: false, resumes }
    }

    /// True when nothing is left except `keep` and the saved scan.
    fn clear(&self, keep: Option<&Path>) -> bool {
        let files = std::fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path());
        let ours = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&self.own) && !n.to_string_lossy().ends_with(".scan.json"));
        files.filter(|p| ours(p) && Some(p.as_path()) != keep).fold(true, |all, p| std::fs::remove_file(p).is_ok() && all)
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.resumes && *crate::jobs::shutdown_signal().borrow() {
            return;
        }
        // Windows holds on to a file for a moment after the program that wrote it is gone.
        for _ in 0..20 {
            if self.done || self.clear(None) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Download a stream. What's left behind when it fails, or when CutLoop is closed, stays, so trying
/// again goes on from there. Stopping it takes everything away.
async fn ytdlp_download_vod(ctx: &JobCtx, url: &str, dest: &Path) -> Result<(), String> {
    let own = format!("{}.", dest.file_stem().unwrap_or_default().to_string_lossy());
    let mut parts = Unfinished::new(dest.parent().unwrap_or(dest), own, true);
    let hear = |p: f64| ctx.progress(5.0 + 40.0 * p / 100.0, &format!("Downloading the stream, {p:.0}%"));
    let mut got = ytdlp_fetch(url, formats(true), dest, hear).await;
    if got.is_err() {
        ctx.progress(3.0, "That didn't work. Updating the downloader...");
        if crate::installer::update_ytdlp().await {
            got = ytdlp_fetch(url, formats(true), dest, hear).await;
        }
    }
    parts.done = true;
    if got.is_ok() {
        parts.clear(Some(dest));
    }
    got.map_err(|e| {
        tracing::warn!("yt-dlp download failed: {}", e.chars().take(1500).collect::<String>());
        why_not(&e)
    })
}

/// What to tell someone when a download fails: the line that says why, not the warnings above it.
fn why_not(stderr: &str) -> String {
    let line = stderr.lines().rev().find_map(|l| l.trim().strip_prefix("ERROR:")).unwrap_or_else(|| stderr.lines().last().unwrap_or("")).trim();
    let has = |w: &[&str]| w.iter().any(|w| line.contains(w));
    if has(&["Private video", "members-only", "members on level", "subscriber"]) {
        "Only some people can watch this one, so it can't be downloaded.".into()
    } else if has(&["Sign in to confirm", "HTTP Error 429"]) {
        "The site is asking this computer to slow down. Try again later, or use the video file.".into()
    } else if has(&["No space left", "not enough space"]) {
        "This computer is out of space for the stream.".into()
    } else {
        format!("The stream couldn't be downloaded: {}", line.chars().take(200).collect::<String>())
    }
}

/// Hand over a program's output line by line, all the way to its end.
///
/// The bytes don't have to be UTF-8: on Windows yt-dlp writes a name like "Jos\u{e9}" in the old code
/// page. Stopping there would leave the pipe to fill up, and the download would hang for good.
pub async fn each_line(out: impl AsyncRead + Unpin, mut hear: impl FnMut(&str)) {
    let (mut out, mut line) = (BufReader::new(out), Vec::new());
    while out.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
        hear(String::from_utf8_lossy(&line).trim_end());
        line.clear();
    }
}

/// Download one video. `hear` gets the percentage. The error is what yt-dlp complained about.
/// Dropping this ends the downloader and everything it started.
pub async fn ytdlp_fetch(url: &str, formats: [&str; 4], dest: &Path, hear: impl Fn(f64)) -> Result<(), String> {
    let child = crate::util::tokio_cmd("yt-dlp")
        .args(["--newline", "--no-playlist", "-N", "6"])
        .args(formats)
        .args(["--merge-output-format", "mp4", "-o"])
        .arg(dest)
        .arg("--")
        .arg(crate::util::validate_remote_media_url(url)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("yt-dlp not found on PATH: {e}"))?;
    let mut child = crate::util::ProcTree::new(child);
    let (stdout, stderr) = (child.stdout.take().ok_or("no yt-dlp stdout")?, child.stderr.take().ok_or("no yt-dlp stderr")?);
    let mut said = String::new();
    // Both at once, so a long list of warnings can't fill the other pipe.
    tokio::join!(
        each_line(stdout, |line| {
            if let Some(p) = parse_ytdlp_progress(line) {
                hear(p);
            }
        }),
        each_line(stderr, |line| {
            said.push_str(line);
            said.push('\n');
        })
    );
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if status.success() && dest.exists() { Ok(()) } else { Err(said) }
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
        .spawn();
    let Ok(child) = run else { return Vec::new() };
    let mut child = crate::util::ProcTree::new(child);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1200), child.wait()).await;
    match tokio::fs::read_to_string(dir.join("chat.live_chat.json")).await {
        Ok(raw) => crate::chat::parse_chat(&raw),
        Err(_) => Vec::new(),
    }
}

/// Does this yt-dlp metadata say the stream is still going, hasn't started, or only just ended?
pub fn still_live(info: &Value) -> bool {
    info["is_live"] == json!(true) || matches!(info["live_status"].as_str(), Some("is_live" | "is_upcoming" | "post_live"))
}

/// An unnamed clip carries the stream's own title, and nobody called the moment that.
fn drop_stream_title(found: &mut [crate::crowd::Moment], titles: &[&str]) {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    for m in found.iter_mut().filter(|m| titles.iter().any(|t| same(t, &m.title))) {
        m.title.clear();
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

const NO_ENGINE: &str = "This needs the video engine. Install it on your clips page, then try again.";
const ONLY_SOUND: &str = "That file only has sound. CutLoop needs a video.";
const NOT_A_VIDEO: &str = "That file isn't a video, or it didn't finish copying. Try the original.";
const CUT_SHORT: &str = "This recording was cut short. I fixed what was there.";
const SILENT: &str = "This video has no sound, so I could only go by the picture.";

/// Nothing can be scanned without the video engine. While it's being installed, wait for it.
async fn video_engine(ctx: &JobCtx) -> Result<(), String> {
    loop {
        let coming = db::unfinished_jobs().iter().any(|j| j.kind == "install_deps" && crate::installer::brings(&j.payload, "ffmpeg", &Value::Null));
        if tokio::task::spawn_blocking(crate::installer::ffmpeg_ready).await.unwrap_or(false) {
            return Ok(());
        }
        if !coming {
            return Err(NO_ENGINE.into());
        }
        ctx.progress(1.0, "Waiting for the video engine to be installed...");
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

struct Media {
    dur: f64,
    sound: bool,
    picture: bool,
}

async fn look_at(src: &Path) -> Result<Media, String> {
    let src = src.to_path_buf();
    let meta = tokio::task::spawn_blocking(move || crate::probes::ffprobe_json(&src)).await.map_err(|e| e.to_string())?;
    let has = |f: &dyn Fn(&Value) -> bool| meta["streams"].as_array().into_iter().flatten().any(f);
    Ok(Media {
        dur: crate::probes::duration_from_meta(&meta),
        sound: has(&|s| s["codec_type"] == "audio"),
        // The cover of a song counts as a video stream too.
        picture: has(&|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1),
    })
}

/// A recording that stopped when the PC did has no length written in it. A copy with the same
/// picture and sound gets one. The person's own file is never changed.
async fn give_it_a_length(ctx: &JobCtx, vod: &mut VodRecord) -> Result<Media, String> {
    let (src, dir) = (PathBuf::from(&vod.source_path), vod_dir(&vod.channel_slug));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let need = std::fs::metadata(&src).map(|m| m.len() as f64 / 1e9).unwrap_or(0.0);
    if crate::installer::free_disk_gb(&dir) < need + 1.0 {
        return Err(format!("This recording was cut short, and fixing it needs {:.0} GB of free space.", (need + 1.0).ceil()));
    }
    ctx.progress(45.0, "This recording was cut short. Fixing it...");
    let mut parts = Unfinished::new(&dir, format!("{}.part.", vod.id), false);
    // Not every kind of sound and picture fits in an mp4.
    for ext in ["mp4", "mkv"] {
        let part = dir.join(format!("{}.part.{ext}", vod.id));
        let args = ["-y", "-hide_banner", "-loglevel", "error", "-i", &src.to_string_lossy(), "-map", "0:V:0", "-map", "0:a?", "-c", "copy", &part.to_string_lossy()].map(String::from);
        if run_ffmpeg(&args, None, 0.0, ctx, 45.0, 46.0, "Fixing the recording").await.is_err() {
            continue;
        }
        let media = look_at(&part).await?;
        // A picture that was named like a video comes out as a single frame.
        if media.dur < 1.0 {
            continue;
        }
        let fixed = dir.join(format!("{}.{ext}", vod.id));
        std::fs::rename(&part, &fixed).map_err(|e| format!("The fixed recording couldn't be saved: {e}"))?;
        vod.source_path = fixed.to_string_lossy().to_string();
        db::upsert_vod(vod)?;
        // Only ever CutLoop's own copy of it.
        if src != fixed && src.parent() == Some(dir.as_path()) {
            let _ = std::fs::remove_file(&src);
        }
        parts.done = parts.clear(None);
        return Ok(media);
    }
    Err(NOT_A_VIDEO.into())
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
    let min_len = payload["min_sec"].as_f64().unwrap_or(30.0);
    let opts = WindowOpts {
        min_len,
        max_len: payload["max_sec"].as_f64().unwrap_or(90.0).max(min_len),
        top_k: payload["top_k"].as_u64().unwrap_or(8).clamp(1, 60) as usize,
    };
    let use_transcript = payload["use_transcript"].as_bool().unwrap_or(true);
    vod.status = "analyzing".into();
    let _ = db::upsert_vod(&vod);
    video_engine(ctx).await?;

    let before = last_scan(&vod);
    let mut heatmap = Vec::new();
    let mut chat_replay = false;
    let mut creator = vod.signals["creator"].clone();
    let mut info = Value::Null;
    let have_file = !vod.source_path.is_empty() && Path::new(&vod.source_path).exists();
    if !vod.source_url.is_empty() && have_file {
        // Scanning again: what viewers replayed and clipped since then still counts.
        ctx.progress(2.0, "Checking what viewers did...");
        info = ytdlp_info(&vod.source_url).await.unwrap_or_default();
        heatmap = parse_heatmap(&info);
        chat_replay = has_chat_replay(&info);
    }
    if !vod.source_url.is_empty() && !have_file {
        if looks_like_channel(&vod.source_url) {
            ctx.progress(1.0, "Finding their newest stream...");
            vod.source_url = resolve_latest_vod_url(&vod.source_url).await?;
        }
        crate::installer::ready_for_link(ctx, &vod.source_url).await;
        ctx.progress(2.0, "Reading about the stream...");
        info = ytdlp_info(&vod.source_url).await?;
        // Downloading it now would run until the stream ends.
        if still_live(&info) {
            return Err("This stream isn't over yet. Try again when it is.".into());
        }
        heatmap = parse_heatmap(&info);
        chat_replay = has_chat_replay(&info);
        creator = json!(["uploader", "channel"].iter().find_map(|k| info[*k].as_str()).unwrap_or("").chars().take(60).collect::<String>());
        if vod.title.is_empty() {
            vod.title = info["title"].as_str().unwrap_or("VOD").chars().take(160).collect();
        }
        let dir = vod_dir(&vod.channel_slug);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // Which stream it is, before the long part. A creator's page may have a newer one by the time
        // somebody tries again, and half a download only goes on with the same video.
        let _ = db::upsert_vod(&vod);
        let dest = dir.join(format!("{}.mp4", vod.id));
        ytdlp_download_vod(ctx, &vod.source_url, &dest).await?;
        vod.source_path = dest.to_string_lossy().to_string();
        let _ = db::upsert_vod(&vod);
    }
    let mut src = PathBuf::from(&vod.source_path);
    if !src.is_file() {
        return Err("The video for this stream isn't on this computer any more. Add it again to scan it.".into());
    }
    let mut media = look_at(&src).await?;
    if !media.picture {
        return Err(if media.sound { ONLY_SOUND } else { NOT_A_VIDEO }.into());
    }
    let mut note = vod.signals["note"].as_str().filter(|n| n.starts_with(CUT_SHORT)).map_or("", |_| CUT_SHORT).to_string();
    if media.dur <= 0.0 {
        media = give_it_a_length(ctx, &mut vod).await?;
        src = PathBuf::from(&vod.source_path);
        note = CUT_SHORT.into();
    }
    let (dur, has_audio) = (media.dur, media.sound);
    if !has_audio {
        note = format!("{note} {SILENT}").trim().into();
    }
    vod.duration_sec = dur;
    // What was found before stays when this time nobody could look.
    let before = if (before.signals.duration - dur).abs() < 1.0 { before.signals } else { Signals::default() };
    let no_answer = !vod.source_url.is_empty() && info.is_null();
    let mut sig = Signals::new(dur);
    sig.add_heatmap(&heatmap);
    if no_answer && before.heatmap.len() == sig.len() {
        sig.heatmap = before.heatmap;
    }

    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let src_s = src.to_string_lossy().to_string();
    if has_audio {
        ctx.step("Measuring loudness curve...");
        sig.add_rms(&scan_loudness(ctx, &src, dur, tmp.path(), 46.0, 58.0).await?);
    }
    ctx.step("Detecting scene-change bursts (keyframes)...");
    let args: Vec<String> = [
        "-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-skip_frame", "nokey", "-i", &src_s, "-an", "-vf",
        "scale=160:-2,select='gt(scene,0.30)',metadata=print:file=scenes.txt", "-f", "null", "-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if run_ffmpeg(&args, Some(tmp.path()), dur, ctx, 58.0, 66.0, "Scene scan").await.is_ok() {
        let txt = std::fs::read_to_string(tmp.path().join("scenes.txt")).unwrap_or_default();
        sig.add_scenes(&parse_pts_times(&txt));
    }
    // A channel can clip more than one streamer, so the name that belongs to this stream comes first.
    let on_twitch = info["extractor_key"].as_str().is_some_and(|k| k.starts_with("Twitch"));
    let theirs = vod.signals["twitch"].as_str().and_then(crate::crowd::login);
    let mut names: Vec<String> = if on_twitch {
        info["uploader_id"].as_str().and_then(crate::crowd::login).into_iter().collect()
    } else {
        theirs.into_iter().chain(crate::vault::load_channel_profile(&vod.channel_slug)["twitch"].as_str().and_then(crate::crowd::login)).collect()
    };
    names.dedup();
    let old_note = vod.signals["viewer_clips"].clone();
    let (mut clips_note, mut couldnt) = (Value::Null, None);
    for who in names.iter().filter(|_| has_audio) {
        // A Twitch replay starts when the stream did. Anything else is matched by sound alone.
        let live_from = if on_twitch { info["timestamp"].as_f64() } else { None };
        let made = info["release_timestamp"].as_f64().or(info["timestamp"].as_f64()).map(|t| t + dur).or_else(|| std::fs::metadata(&src).and_then(|m| m.modified()).ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs_f64()));
        let c2 = ctx.clone();
        match crate::crowd::moments(who, live_from, made.unwrap_or(0.0), dur, &src, tmp.path(), move |f, m| c2.progress(66.0 + 9.0 * f, m)).await {
            Ok(mut m) => {
                drop_stream_title(&mut m, &[info["title"].as_str().unwrap_or(""), &vod.title]);
                if clips_note.is_null() || !m.is_empty() {
                    clips_note = json!({"from": who, "moments": m.len(), "clips": m.iter().map(|x| x.clips).sum::<u64>()});
                }
                sig.crowd = m;
            }
            // A bonus, never a reason to stop.
            Err(e) => couldnt = Some(json!({"from": who, "error": e})),
        }
        if !sig.crowd.is_empty() {
            break;
        }
    }
    let twitch = if sig.crowd.is_empty() { names.first().cloned() } else { clips_note["from"].as_str().map(String::from) }.or(vod.signals["twitch"].as_str().map(String::from));
    // Clips found under a name that was put right since came from the wrong streamer.
    let same = old_note["from"].as_str().is_some_and(|f| names.iter().any(|n| n == f));
    if sig.crowd.is_empty() && !before.crowd.is_empty() && (couldnt.is_some() || names.is_empty() || same) {
        sig.crowd = before.crowd;
        clips_note = old_note;
        clips_note["error"] = couldnt.map_or(Value::Null, |c| c["error"].clone());
    } else if let Some(c) = couldnt.filter(|_| sig.crowd.is_empty()) {
        clips_note = c;
    }
    let mut chat_messages = 0;
    if chat_replay {
        ctx.progress(75.0, "Reading the chat replay...");
        let msgs = ytdlp_chat(&vod.source_url, tmp.path()).await;
        chat_messages = msgs.len();
        sig.chat = crate::chat::chat_energy(&msgs, dur);
    }
    if chat_messages == 0 && (chat_replay || no_answer) && !before.chat.is_empty() {
        sig.chat = before.chat;
        chat_messages = vod.signals["chat_messages"].as_u64().unwrap_or(0) as usize;
    }
    let mut words: Vec<Word> = Vec::new();
    let mut transcript_note = Value::Null;
    if use_transcript && has_audio && captions::stt_configured() {
        ctx.progress(76.0, "Listening to the words...");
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
    let (avoid, liked) = settled(&vod);
    let mut ai_note = Value::Null;
    let wins = worth_reading(&sig, &words, opts, &taste, &avoid);
    if !wins.is_empty() {
        crate::calm::wait().await;
        ctx.progress(93.0, "Reading the best moments...");
        let ep = crate::router::editor_endpoint(Some(&crate::vault::load_channel_profile(&vod.channel_slug)));
        let (examples, c2) = (crate::judge::go_by(&vod.channel_slug), ctx.clone());
        // A bonus too: without an AI the measured order stands.
        match crate::judge::marks(&ep, &words, &wins, &examples, move |f| c2.progress(93.0 + 6.0 * f, "Reading the best moments...")).await {
            Ok(m) => {
                ai_note = json!({"read": m.len(), "examples": examples.len()});
                sig.marks = m;
            }
            Err(e) => {
                tracing::info!(error = %e, "no AI to read the moments");
                ai_note = json!({"error": e});
            }
        }
    }
    let (cands, curve) = build_candidates_with(&sig, &words, opts, &taste, &avoid);
    let found = cands.len();
    let cands = with_liked(cands, &vod.candidates, &liked);
    vod.candidates = serde_json::to_value(&cands).unwrap_or(json!([]));
    vod.signals = json!({
        "curve": downsample(&curve, 400),
        "has_heatmap": sig.heatmap.iter().any(|v| *v > 0.0),
        "has_audio": has_audio,
        "creator": creator,
        "chat_messages": chat_messages,
        "viewer_clips": clips_note,
        "twitch": twitch,
        "note": note,
        "ai": ai_note,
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
        "summary": format!("Found {found} {} in {}. {note}", if found == 1 { "moment" } else { "moments" }, crate::server::fmt_ts(dur)).trim()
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
    let busy = |j: &db::JobRecord| [&j.payload["vod_id"], &j.payload["vod"]["vod_id"], &j.payload["scanning"]].iter().any(|v| **v == json!(vod_id));
    if db::unfinished_jobs().iter().any(busy) {
        return Err("Still working on this stream. Try again when it's finished.".into());
    }
    let dir = vod_dir(&vod.channel_slug);
    let media = PathBuf::from(&vod.source_path);
    // Only ever delete copies CutLoop made itself, never a file that lives somewhere else.
    if media.parent() == Some(dir.as_path()) && media.is_file() {
        std::fs::remove_file(&media).map_err(|e| format!("Could not delete the video file: {e}"))?;
    }
    let _ = std::fs::remove_file(scan_path(&vod));
    // What's left of a download that never finished.
    let own = format!("{}.", vod.id);
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&own)) {
        let _ = std::fs::remove_file(e.path());
    }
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
/// 1. Download and scan the stream (a link to it, or to a creator's page)
/// 2. Make the best moments into upright clips with captions
/// 3. Line them up on the connected accounts, when that's turned on
pub async fn job_vod_autopilot(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let channel_slug = slugify(payload["channel_slug"].as_str().unwrap_or("starter"));
    let source_url = payload["url"].as_str().unwrap_or("").trim().to_string();
    let existing_vod_id = payload["vod_id"].as_str().unwrap_or("").trim().to_string();
    let auto_clip = payload["auto_clip"].as_bool().unwrap_or(true);
    let auto_upload = payload["auto_upload"].as_bool().unwrap_or(false);
    let clip_count = payload["clip_count"].as_u64().unwrap_or(3).clamp(1, 10) as usize;
    let min_sec = payload["min_sec"].as_f64().unwrap_or(30.0).clamp(10.0, 180.0);
    let max_sec = payload["max_sec"].as_f64().unwrap_or(75.0).clamp(15.0, 300.0);
    let layout_mode = payload["layout_mode"].as_str().unwrap_or("auto").to_string();

    // Step 1: get the stream and scan it. Trying again goes on with the one this job already had.
    let earlier = payload["scanning"].as_str().and_then(db::get_vod);
    let vod_id = if !existing_vod_id.is_empty() {
        existing_vod_id
    } else if let Some(v) = earlier.as_ref().filter(|v| v.status == "ready") {
        v.id.clone()
    } else {
        let vod = match earlier {
            Some(v) => v,
            None => {
                if source_url.is_empty() {
                    return Err("Paste a link to a stream or a creator's page first.".into());
                }
                ctx.progress(3.0, "Finding their newest stream...");
                let resolved_url = resolve_latest_vod_url(&source_url).await?;
                create_vod(&channel_slug, &resolved_url, "", "")?
            }
        };
        // So a restart halfway through marks this stream as failed instead of forgetting it.
        db::note_job_scanning(&ctx.id, &vod.id);
        let harvest_payload = json!({
            "vod_id": vod.id,
            "min_sec": min_sec,
            "max_sec": max_sec,
            "top_k": 10,
            "use_transcript": true,
        });
        let _ = job_harvest(ctx, &harvest_payload).await?;
        vod.id
    };

    let vod = db::get_vod(&vod_id).ok_or("That stream is gone")?;
    let cands = vod.candidates.as_array().cloned().unwrap_or_default();
    if !auto_clip || cands.is_empty() {
        return Ok(json!({
            "ok": true,
            "vod": vod,
            "clips": [],
            "uploaded": 0,
            "engine": "autopilot",
            "summary": if cands.is_empty() { format!("Nothing in \u{201c}{}\u{201d} looked like a clip.", vod.title) } else { format!("{} moments in \u{201c}{}\u{201d} are ready to look at.", cands.len(), vod.title) },
        }));
    }

    // Step 2: make the best ones into clips.
    let to_render: Vec<Value> = cands.into_iter().take(clip_count).collect();
    let total = to_render.len();
    let mut rendered_clips: Vec<Value> = Vec::new();
    let mut run = Outcome { upload: auto_upload, ..Default::default() };
    for (idx, cand) in to_render.iter().enumerate() {
        ctx.progress(45.0 + (idx as f64 / total as f64) * 50.0, &format!("Making clip {} of {total}...", idx + 1));
        let clip_id = crate::learning::new_clip_id(&channel_slug);
        let start = cand["start"].as_f64().unwrap_or(0.0);
        let end = cand["end"].as_f64().unwrap_or((start + min_sec).min(vod.duration_sec.max(start + 10.0)));
        // Reads the whole saved scan, so not on the async threads.
        let v = vod.clone();
        let title = tokio::task::spawn_blocking(move || crate::titles::best(&crate::titles::of_stream(&v, start, end)))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| format!("{} @{}", vod.title.chars().take(60).collect::<String>(), crate::server::fmt_ts(start)));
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
        if let Err(e) = crate::learning::job_import_render(ctx, &render_payload).await {
            run.broken.push(e.clone());
            rendered_clips.push(json!({"clip_id": clip_id, "title": title, "error": e}));
            continue;
        }
        run.made += 1;
        // Step 3: line them up to be posted, when that's on.
        let mut clip = json!({"clip_id": clip_id, "title": title, "status": "Ready to check"});
        if auto_upload {
            ctx.progress(45.0 + ((idx as f64 + 0.8) / total as f64) * 50.0, &format!("Lining up clip {} of {total}...", idx + 1));
            let (queued, skipped) = line_up(ctx, &clip_id).await;
            run.posts += queued;
            run.lined_up += usize::from(queued > 0);
            clip["status"] = json!(if queued > 0 { "Lined up" } else { "Not lined up" });
            clip["queued"] = json!(queued);
            clip["skipped"] = json!(skipped);
            run.skipped.extend(skipped);
        }
        rendered_clips.push(clip);
    }

    if run.made == 0 {
        let what = if total == 1 { "The clip couldn't be made" } else { "None of the clips could be made" };
        return Err(format!("{what}: {}", run.broken.first().map_or("", String::as_str)));
    }
    ctx.progress(100.0, "Finished");
    Ok(json!({
        "ok": true,
        "vod": vod,
        "clips": rendered_clips,
        "uploaded": run.lined_up,
        "queued": run.posts,
        "skipped": run.skipped,
        "engine": "autopilot",
        "summary": run.in_words(),
    }))
}

/// How an automatic run went.
#[derive(Default)]
struct Outcome {
    upload: bool,
    made: usize,
    lined_up: usize,
    posts: u64,
    skipped: Vec<Value>,
    broken: Vec<String>,
}

impl Outcome {
    fn in_words(&self) -> String {
        let mut out = vec![format!("Made {} {}.", self.made, if self.made == 1 { "clip" } else { "clips" })];
        let not = self.made - self.lined_up;
        out.push(match (self.upload, self.lined_up) {
            (false, _) if self.made == 1 => "It's ready to check.".into(),
            (false, _) => "They're ready to check.".into(),
            (true, 0) if self.made == 1 => "It isn't lined up to be posted.".into(),
            (true, 0) => "None are lined up to be posted.".into(),
            (true, n) if not == 0 => if n == 1 { "It's lined up.".into() } else { "All of them are lined up.".into() },
            (true, n) => format!("{n} {} lined up, {not} {}.", if n == 1 { "is" } else { "are" }, if not == 1 { "isn't" } else { "aren't" }),
        });
        // The same reason for every clip is said once.
        let mut whys: Vec<String> = Vec::new();
        for s in &self.skipped {
            let (who, why) = (s["account"].as_str().unwrap_or(""), s["why"].as_str().unwrap_or(""));
            let line = if who.is_empty() { why.to_string() } else { format!("{who}: {why}") };
            if !whys.contains(&line) {
                whys.push(line);
            }
        }
        out.extend(whys);
        if let Some(e) = self.broken.first() {
            out.push(format!("{} couldn't be made: {e}", self.broken.len()));
        }
        out.join(" ")
    }
}

/// Line a finished clip up on every account of its channel. Gives back how many posts are really
/// waiting to go out, and who was left out and why.
async fn line_up(ctx: &JobCtx, clip_id: &str) -> (u64, Vec<Value>) {
    let left_out = |why: &str| (0, vec![json!({"account": "", "why": why})]);
    let Some(clip) = db::get_clip(clip_id) else { return left_out("The clip is gone.") };
    // Ready for posting by hand, whatever happens next.
    let _ = crate::publisher::job_package(ctx, &json!({"clip_id": clip_id})).await;
    if let Some(why) = may_swear(&clip) {
        return left_out(&format!("Swearing couldn't be bleeped, because {why}. Listen to it before you post it."));
    }
    let (on, paused): (Vec<_>, Vec<_>) = db::list_social_accounts(Some(&clip.channel_slug)).into_iter().filter(|a| a.platform != "reminder").partition(|a| a.enabled);
    if on.is_empty() && paused.is_empty() {
        return left_out("No account is connected yet. Connect one on your clips page.");
    }
    let mut skipped: Vec<Value> = paused.iter().map(|a| json!({"account": a.account_name, "why": "That account is paused."})).collect();
    if on.is_empty() {
        return (0, skipped);
    }
    match crate::workflows::run_workflow_for_clip("default-shorts-pipeline", clip_id, false).await {
        Ok(r) => {
            skipped.extend(r["skipped"].as_array().cloned().unwrap_or_default());
            (r["queued"].as_u64().unwrap_or(0), skipped)
        }
        Err(e) => left_out(&e),
    }
}

/// Bleeping was wanted, and this is why the words couldn't be heard to do it.
fn may_swear(clip: &db::ClipRecord) -> Option<&'static str> {
    let c = &clip.vl_report["render"]["captions"];
    let why = if c["error"].is_string() { "the listener didn't work" } else { "there was no listener when it was made" };
    (c["bleep_wanted"] == true && (c["skipped"].is_string() || c["error"].is_string())).then_some(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: f64, t: &str) -> Word {
        Word { start: s, end: s + 0.3, text: t.into() }
    }

    #[test]
    fn replayed_parts_come_first() {
        // Two hours in 72-second parts, watched less and less, with three real bumps.
        let mut s = Signals::new(7200.0);
        let hm: Vec<(f64, f64, f64)> = (0..100).map(|i| {
            let v = if i == 0 { 1.0 } else { 0.45 * (-(i as f64) / 40.0).exp() } + match i { 28 => 0.7, 52 => 0.3, 80 => 0.2, _ => 0.0 } + (i % 3) as f64 * 0.004;
            (i as f64 * 72.0, (i + 1) as f64 * 72.0, v)
        }).collect();
        s.add_heatmap(&hm);
        // Loud for a while elsewhere, and a little livelier at the end of the best part.
        let loud = |t: usize| if (4000..4040).contains(&t) || (6000..6040).contains(&t) { -10.0 } else if (2056..2084).contains(&t) { -20.0 } else { -32.0 + (t % 7) as f64 * 0.3 };
        s.add_rms(&(0..7200).map(|t| (t as f64, loud(t))).collect::<Vec<_>>());
        let opts = WindowOpts { min_len: 15.0, max_len: 60.0, top_k: 10 };
        let r = replays(&s, opts);
        assert_eq!(r.iter().map(|r| r.part.0).collect::<Vec<_>>(), vec![2016.0, 3744.0, 5760.0], "the start of the video is not a bump: {r:?}");
        assert!(r.iter().all(|r| r.best.0 >= r.part.0 && r.best.1 <= r.part.1 + 1.0));
        assert!(r[0].best.0 <= 2056.0 && r[0].best.1 >= 2084.0, "the lively end of it: {:?}", r[0]);
        let (c, _) = build_candidates(&s, &[], opts);
        assert_eq!(c[0].reasons, vec!["The biggest jump in replays"]);
        assert!(c[1..3].iter().all(|c| c.reasons == vec!["Viewers replayed this part"]), "{c:?}");
        assert!(c[3..].iter().all(|c| c.reasons[0].starts_with("My guess") && c.score <= 45.0), "{c:?}");
        assert!(replays(&Signals::new(300.0), opts).is_empty());
        // The shortest set above the longest must not bring the app down.
        let odd = WindowOpts { min_len: 120.0, max_len: 90.0, top_k: 10 };
        assert!(replays(&s, odd).iter().all(|r| r.best.1 - r.best.0 == 120.0));
        assert!(!build_candidates(&s, &[], odd).0.is_empty());
    }

    /// A trim complaint keeps the moment, so its next cut has to be the one that was asked for.
    #[test]
    fn one_too_short_never_brings_back_a_shorter_cut() {
        let mut seed: u64 = 9;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let opts = WindowOpts { min_len: 30.0, max_len: 75.0, top_k: 8 };
        let mut asked = 0;
        for _ in 0..12 {
            let mut loud: Vec<f64> = (0..3000).map(|_| -34.0 + 4.0 * rnd()).collect();
            for _ in 0..25 {
                let (at, long, up) = ((rnd() * 2900.0) as usize, 2 + (rnd() * 40.0) as usize, 6.0 + 16.0 * rnd());
                loud.iter_mut().skip(at).take(long).for_each(|l| *l += up * (0.5 + 0.5 * rnd()));
            }
            let mut s = Signals::new(3000.0);
            s.add_rms(&loud.iter().enumerate().map(|(i, l)| (i as f64, *l)).collect::<Vec<_>>());
            for old in build_candidates(&s, &[], opts).0.iter().take(4) {
                let tap = crate::taste::Judgement { vod_id: "V".into(), start: old.start, end: old.end, reasons: vec!["too_short".into()], features: old.features.clone(), ..Default::default() };
                let (new, _) = build_candidates_with(&s, &[], opts, &crate::taste::fit(&[tap], &[]), &[]);
                for n in new.iter().filter(|n| crate::taste::same_moment((old.start, old.end), (n.start, n.end))) {
                    assert!(n.duration > old.duration - 0.5, "{} came back as {}", old.duration, n.duration);
                    asked += 1;
                }
            }
        }
        assert!(asked > 30, "{asked}");
    }

    #[test]
    fn download_errors_say_why() {
        let e = "WARNING: [youtube] No supported JavaScript runtime could be found.\nERROR: unable to download video data: HTTP Error 403: Forbidden\n";
        assert_eq!(why_not(e), "The stream couldn't be downloaded: unable to download video data: HTTP Error 403: Forbidden");
        assert!(why_not("ERROR: [youtube] x: Private video. Sign in if you've been granted access").starts_with("Only some people"));
        assert!(why_not("").starts_with("The stream couldn't"));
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
        assert!(cands.iter().all(|c| c.score >= 12.0), "zero-energy filler windows are dropped: {cands:?}");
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

    #[test]
    fn what_viewers_clipped_leads() {
        let mut s = Signals::new(3600.0);
        s.loudness_db = vec![-32.0; 3600];
        // The loudest part of the stream, that nobody cared about.
        for x in &mut s.loudness_db[2000..2010] {
            *x = -4.0;
        }
        let m = |start: f64, views: u64, clips: u64, title: &str| crate::crowd::Moment { start, end: start + 30.0, views, clips, title: title.into() };
        s.crowd = vec![m(900.0, 50_000, 6, "the timing is crazy"), m(3000.0, 12, 1, "x")];
        let (c, curve) = build_candidates(&s, &[], WindowOpts { min_len: 15.0, max_len: 60.0, top_k: 5 });
        assert!((c[0].start - 900.0).abs() < 5.0 && (c[0].end - 930.0).abs() < 5.0, "{:?}", c[0]);
        assert_eq!(c[0].reasons[0], "6 viewers clipped this, 50K views");
        assert_eq!(c[0].reasons[1], "They called it \u{201c}the timing is crazy\u{201d}");
        assert!((c[1].start - 3000.0).abs() < 5.0, "{:?}", c[1]);
        assert_eq!(c[1].reasons.iter().filter(|r| r.contains("called it")).count(), 0, "a one letter name says nothing");
        assert!(c.iter().skip(2).all(|x| x.score < 60.0), "loud parts come after");
        assert!(c[0].features["viewers"] > c[1].features["viewers"]);
        assert!(curve[910] > curve[2005]);
        // Saved scans from before this existed still open.
        let old: Signals = serde_json::from_value(json!({"duration": 1.0, "loudness_db": [0.0], "heatmap": [0.0], "hooks": [0.0], "scenes": [0.0]})).unwrap();
        assert!(old.crowd.is_empty());
    }

    #[test]
    fn viewer_clips_without_views_and_with_a_learned_length() {
        let mut s = Signals::new(3600.0);
        s.loudness_db = vec![-32.0; 3600];
        let m = |start: f64, title: &str| crate::crowd::Moment { start, end: start + 30.0, views: 0, clips: 1, title: title.into() };
        s.crowd = vec![m(900.0, "Minecraft Day 3 "), m(3000.0, "he fell off")];
        drop_stream_title(&mut s.crowd, &["", "minecraft day 3"]);
        let o = WindowOpts { min_len: 15.0, max_len: 60.0, top_k: 5 };
        let first = |t: &TasteModel| build_candidates_with(&s, &[], o, t, &[]).0.into_iter().find(|c| (c.end - 930.0).abs() < 8.0).expect("still offered");
        let (c, curve) = build_candidates(&s, &[], o);
        assert!(c[..2].iter().all(|c| c.score == 100.0 && c.reasons[0] == "A viewer clipped this"), "nobody watched them yet, but they still lead: {c:?}");
        assert!(curve.iter().all(|x| x.is_finite()));
        assert_eq!(c.iter().flat_map(|c| &c.reasons).filter(|r| r.contains("called it")).collect::<Vec<_>>(), ["They called it \u{201c}he fell off\u{201d}"], "the stream's title is nobody's name for it");

        let plain = first(&TasteModel::default()).duration;
        let short = first(&TasteModel { bad: 1, target_len: Some(20.0), length_votes: 3, ..Default::default() }).duration;
        let long = first(&TasteModel { bad: 1, target_len: Some(50.0), length_votes: 3, ..Default::default() }).duration;
        assert!(short < plain - 3.0 && long > plain + 5.0, "{short} {plain} {long}");
        // One "Too long" was about one card. It doesn't chop what viewers chose.
        assert_eq!(first(&TasteModel { bad: 1, target_len: Some(13.0), length_votes: 1, ..Default::default() }).duration, plain);
    }

    #[test]
    fn only_top_marks_count_as_liked() {
        let mark = |i: usize, mark: f64| crate::judge::Mark { start: i as f64 * 100.0, end: i as f64 * 100.0 + 30.0, mark };
        let mut s = Signals::new(2400.0);
        s.marks = (0..24).map(|i| mark(i, if i < 2 { 8.0 } else { 1.0 })).collect();
        assert!(ai_liked(&s, 100.0, 130.0) && !ai_liked(&s, 500.0, 530.0));
        s.marks = (0..24).map(|i| mark(i, 0.0)).collect();
        assert!(!ai_liked(&s, 100.0, 130.0), "the same mark for everything");
    }

    #[test]
    fn a_stream_that_is_still_on_waits() {
        for v in [json!({"is_live": true}), json!({"live_status": "is_live"}), json!({"live_status": "is_upcoming"}), json!({"live_status": "post_live"})] {
            assert!(still_live(&v), "{v}");
        }
        for v in [json!({"is_live": false, "live_status": "was_live"}), json!({"live_status": "not_live"}), Value::Null] {
            assert!(!still_live(&v), "{v}");
        }
    }
}
