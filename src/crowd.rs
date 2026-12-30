//! What viewers already clipped.
//!
//! People watching a Twitch stream press "clip" when something good happens, and Twitch lists
//! those clips with their view counts for anyone to see. That is the best evidence there is of a
//! good moment, so it leads the picks.
//!
//! The listing only says when a clip was *published*, which can be minutes after it happened
//! (people trim it first). So each clip's sound is matched against the stream to find the exact
//! spot. That also works when the stream is a recording from somewhere else.

use crate::harvester;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Loudness steps per second used for matching.
const RATE: usize = 40;
/// Matches score about 0.98 when right and under 0.6 when wrong.
const SURE: f64 = 0.8;
/// Clips fetched per stream, most watched first.
const MOST: usize = 48;
/// How long after a moment its clip may still be published.
const LATE_SEC: f64 = 1500.0;

/// One moment viewers clipped, with overlapping clips counted together.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    pub start: f64,
    pub end: f64,
    pub views: u64,
    pub clips: u64,
    /// What the most watched clip was called.
    #[serde(default)]
    pub title: String,
}

impl Moment {
    /// How strong the evidence is. Views count most, though a clip seen 50,000 times isn't a
    /// thousand times better than one seen 50. Several people clipping the same thing adds to it.
    /// Never zero: a clip nobody has watched yet still means a viewer liked the moment.
    pub fn strength(&self) -> f64 {
        ((self.views as f64 + 1.0).log10() + 0.5 * (self.clips.max(1) as f64).ln()).max(0.1)
    }

    pub fn why(&self) -> String {
        let views = match self.views {
            0..=1 => String::new(),
            v if v < 1000 => format!(", {v} views"),
            v if v < 10_000 => format!(", {:.1}K views", v as f64 / 1000.0),
            v => format!(", {}K views", v / 1000),
        };
        match self.clips {
            0 | 1 => format!("A viewer clipped this{views}"),
            n => format!("{n} viewers clipped this{views}"),
        }
    }
}

/// A clip in a creator's public list.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub url: String,
    pub title: String,
    pub views: u64,
    pub at: f64,
}

/// The creator's name in a Twitch link, or as typed ("@name", "twitch.tv/name").
pub fn login(text: &str) -> Option<String> {
    let t = text.trim().trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_start_matches("m.");
    let t = t.strip_prefix("twitch.tv/").unwrap_or(t).trim_start_matches('@');
    let name = t.split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
    let ok = (3..=25).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !matches!(name.as_str(), "videos" | "directory" | "clips");
    ok.then_some(name)
}

pub fn parse_list(v: &Value) -> Vec<Listed> {
    v["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Listed {
                url: e["url"].as_str().filter(|u| u.starts_with("https://"))?.to_string(),
                title: e["title"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(80).collect::<String>().trim().to_string(),
                views: e["view_count"].as_u64().unwrap_or(0),
                at: e["timestamp"].as_f64()?,
            })
        })
        .collect()
}

/// A clip nobody named carries the stream's own title, so the same name on several says nothing.
fn drop_default_names(list: &mut [Listed]) {
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    for c in list.iter() {
        *seen.entry(c.title.to_lowercase()).or_default() += 1;
    }
    for c in list.iter_mut().filter(|c| seen[&c.title.to_lowercase()] >= 3) {
        c.title.clear();
    }
}

/// The shortest list that still reaches back to when the stream was live.
fn range_for(age_sec: f64) -> &'static str {
    match age_sec / 86_400.0 {
        d if d < 0.9 => "24hr",
        d if d < 6.5 => "7d",
        d if d < 29.0 => "30d",
        _ => "all",
    }
}

/// Everything viewers clipped between two times (seconds since 1970).
pub async fn listed(login: &str, from: f64, to: f64) -> Result<Vec<Listed>, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let url = format!("https://www.twitch.tv/{login}/clips?range={}", range_for(now - from));
    let mut all = parse_list(&harvester::ytdlp_list(&url, 1000).await?);
    all.retain(|c| c.at >= from && c.at <= to);
    all.sort_by_key(|c| std::cmp::Reverse(c.views));
    Ok(all)
}

/// How loud the sound is, 40 times a second. Small enough to keep a whole day of stream in memory.
pub async fn envelope(src: &Path) -> Result<Vec<f32>, String> {
    let mut child = crate::util::tokio_cmd("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(src)
        // Sound that is missing stays missing: without the filter everything after a gap moves up.
        .args(["-vn", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut pipe = child.stdout.take().ok_or("no sound")?;
    let step = 8000 / RATE;
    let (mut out, mut buf, mut have) = (Vec::new(), vec![0u8; step * 2 * 256], 0usize);
    loop {
        let n = pipe.read(&mut buf[have..]).await.map_err(|e| e.to_string())?;
        have += n;
        let whole = have / (step * 2) * (step * 2);
        for c in buf[..whole].chunks_exact(step * 2) {
            let sum: f64 = c.as_chunks::<2>().0.iter().map(|b| (i16::from_le_bytes(*b) as f64).powi(2)).sum();
            out.push((sum / step as f64).sqrt().ln_1p() as f32);
        }
        buf.copy_within(whole..have, 0);
        have -= whole;
        if n == 0 {
            break;
        }
    }
    let _ = child.wait().await;
    Ok(out)
}

/// Best place for `clip` inside `stream`: `(position, likeness -1..1)`.
fn slide(stream: &[f32], clip: &[f32]) -> Vec<(usize, f64)> {
    let n = clip.len();
    if n < 4 || stream.len() < n {
        return Vec::new();
    }
    let mean = clip.iter().map(|x| *x as f64).sum::<f64>() / n as f64;
    let dev = (clip.iter().map(|x| (*x as f64 - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
    if dev < 1e-3 {
        return Vec::new(); // flat silence looks like everything
    }
    let q: Vec<f32> = clip.iter().map(|x| ((*x as f64 - mean) / dev / n as f64) as f32).collect();
    let (mut sum, mut sq) = (0.0f64, 0.0f64);
    for x in &stream[..n] {
        sum += *x as f64;
        sq += (*x as f64).powi(2);
    }
    let mut out = Vec::with_capacity(stream.len() - n + 1);
    for p in 0..=stream.len() - n {
        if p > 0 {
            let (a, b) = (stream[p - 1] as f64, stream[p + n - 1] as f64);
            sum += b - a;
            sq += b * b - a * a;
        }
        let m = sum / n as f64;
        let sd = (sq / n as f64 - m * m).max(1e-6).sqrt();
        let dot: f32 = stream[p..p + n].iter().zip(&q).map(|(x, y)| x * y).sum();
        out.push((p, dot as f64 / sd));
    }
    out
}

fn thin(v: &[f32], by: usize) -> Vec<f32> {
    v.chunks(by).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect()
}

/// Where a clip was cut from, in seconds, or `None` when it isn't in this stream.
pub fn locate(stream: &[f32], clip: &[f32], near: Option<(f64, f64)>) -> Option<(f64, f64)> {
    let (a, b) = match near {
        Some((a, b)) => ((a.max(0.0) * RATE as f64) as usize, ((b.max(0.0) * RATE as f64) as usize).min(stream.len())),
        None => (0, stream.len()),
    };
    let part = stream.get(a..b)?;
    // A quick pass at a quarter of the detail, then a close look around the best few.
    const BY: usize = 4;
    let mut rough = slide(&thin(part, BY), &thin(clip, BY));
    rough.sort_by(|x, y| y.1.total_cmp(&x.1));
    let mut best: Option<(usize, f64)> = None;
    let mut tried: Vec<usize> = Vec::new();
    for (p, _) in rough {
        if tried.len() >= 4 {
            break;
        }
        if tried.iter().any(|t| t.abs_diff(p) < RATE / BY) {
            continue;
        }
        tried.push(p);
        let (lo, hi) = ((p * BY).saturating_sub(2 * BY), (p * BY + 2 * BY + clip.len()).min(part.len()));
        for (k, s) in slide(&part[lo..hi], clip) {
            if best.is_none_or(|b| s > b.1) {
                best = Some((lo + k, s));
            }
        }
    }
    best.filter(|b| b.1 >= SURE).map(|(p, _)| {
        let start = (a + p) as f64 / RATE as f64;
        (start, start + clip.len() as f64 / RATE as f64)
    })
}

/// Count overlapping clips as one moment. The most watched clip decides where it starts and ends.
pub fn merge(mut found: Vec<Moment>) -> Vec<Moment> {
    found.sort_by(|a, b| b.views.cmp(&a.views).then(a.start.total_cmp(&b.start)));
    let mut out: Vec<Moment> = Vec::new();
    for c in found {
        let shared = |m: &Moment| (m.end.min(c.end) - m.start.max(c.start)) / (m.end - m.start).min(c.end - c.start).max(1.0);
        match out.iter_mut().find(|m| shared(m) > 0.4) {
            Some(m) => {
                m.views += c.views;
                m.clips += c.clips;
            }
            None => out.push(c),
        }
    }
    out.sort_by(|a, b| b.strength().total_cmp(&a.strength()));
    out
}

async fn fetch(urls: &[String], dir: &Path) {
    let bin = crate::installer::find_tool("yt-dlp").unwrap_or_else(|| "yt-dlp".into());
    // A few at a time: quick, without hammering the site.
    let jobs = urls.chunks(urls.len().div_ceil(4).max(1)).enumerate().map(|(k, part)| {
        let mut cmd = crate::util::tokio_cmd(&bin);
        cmd.args(["-q", "--no-warnings", "--ignore-config", "--ignore-errors", "--no-playlist", "--max-filesize", "80M", "-f", "worst/best", "-o"])
            .arg(format!("{k}-%(autonumber)s.%(ext)s"))
            .arg("--print-to-file")
            .arg("after_move:%(original_url)s\t%(filename)s")
            .arg(format!("{k}.tsv"))
            .arg("--")
            .args(part)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        async move {
            let _ = tokio::time::timeout(Duration::from_secs(240), cmd.status()).await;
        }
    });
    futures_util::future::join_all(jobs).await;
}

/// Clips grouped by the time they were live, nearest to `around` first, best clips first in each.
fn sessions(mut list: Vec<Listed>, around: f64) -> Vec<Vec<Listed>> {
    list.sort_by(|a, b| a.at.total_cmp(&b.at));
    let mut out: Vec<Vec<Listed>> = Vec::new();
    for c in list {
        match out.last_mut() {
            Some(s) if c.at - s[s.len() - 1].at < 3.0 * 3600.0 => s.push(c),
            _ => out.push(vec![c]),
        }
    }
    out.sort_by(|a, b| (a[0].at - around).abs().total_cmp(&(b[0].at - around).abs()));
    out.iter_mut().for_each(|s| s.sort_by_key(|c| std::cmp::Reverse(c.views)));
    out
}

/// Fetch these clips and find each one in the stream by its sound: `(which clip, start, end)`.
async fn place(list: &[Listed], live_from: Option<f64>, stream: &std::sync::Arc<Vec<f32>>, dir: &Path, progress: &impl Fn(f64, &str)) -> Vec<(usize, f64, f64)> {
    let _ = std::fs::create_dir_all(dir);
    let urls: Vec<String> = list.iter().map(|c| c.url.clone()).collect();
    fetch(&urls, dir).await;
    let mut files = std::collections::HashMap::new();
    for k in 0..4 {
        for l in std::fs::read_to_string(dir.join(format!("{k}.tsv"))).unwrap_or_default().lines() {
            if let Some((u, f)) = l.split_once('\t') {
                files.insert(u.trim().to_string(), dir.join(f.trim()));
            }
        }
    }
    let mut found = Vec::new();
    for (i, c) in list.iter().enumerate() {
        let Some(f) = files.get(&c.url) else { continue };
        let Ok(e) = envelope(f).await else { continue };
        if e.len() < RATE * 4 {
            continue;
        }
        let near = live_from.map(|t| (c.at - t - LATE_SEC, c.at - t + 30.0));
        let s = stream.clone();
        if let Some((start, end)) = tokio::task::spawn_blocking(move || locate(&s, &e, near)).await.ok().flatten() {
            found.push((i, start, end));
        }
        progress((i + 1) as f64 / list.len() as f64, &format!("Matched {} of {} viewer clips", found.len(), list.len()));
    }
    let _ = std::fs::remove_dir_all(dir);
    found
}

/// The moments of this stream that viewers clipped, strongest first.
///
/// `live_from` is when the stream started. Without it (a recording, an upload), a few clips from
/// each of the streamer's recent streams are tried first, to find out which one this is.
/// `progress` hears a fraction and a line to show.
pub async fn moments(login: &str, live_from: Option<f64>, recorded: f64, dur: f64, src: &Path, tmp: &Path, progress: impl Fn(f64, &str)) -> Result<Vec<Moment>, String> {
    const DAY: f64 = 86_400.0;
    let dir = tmp.join("viewer-clips");
    progress(0.0, "Looking for clips viewers already made...");
    let (from, to) = match live_from {
        Some(t) => (t, t + dur + LATE_SEC),
        None => (recorded - dur - 26.0 * DAY, recorded + 2.0 * DAY),
    };
    let mut list = listed(login, from, to).await?;
    if list.is_empty() {
        return Ok(Vec::new());
    }
    let stream = std::sync::Arc::new(envelope(src).await?);
    let start = match live_from {
        Some(t) => t,
        None => {
            progress(0.1, "Working out which stream this is...");
            let mut hit = None;
            for some in sessions(list.clone(), recorded).chunks(8).take(4) {
                let few: Vec<Listed> = some.iter().flat_map(|s| s.iter().take(3).cloned()).collect();
                let at = place(&few, None, &stream, &dir, &|_, _| ()).await;
                // People press the button up to minutes later, so the earliest guess is the safest.
                hit = at.iter().map(|(i, _, end)| few[*i].at - end - 600.0).min_by(f64::total_cmp);
                if hit.is_some() {
                    break;
                }
            }
            let Some(t) = hit else { return Ok(Vec::new()) };
            // Asked again for just that stream: long lists stop at 1,000 and lose the quieter clips.
            let until = t + dur + 600.0 + LATE_SEC;
            match listed(login, t, until).await {
                Ok(l) if !l.is_empty() => list = l,
                _ => list.retain(|c| c.at >= t && c.at <= until),
            }
            t
        }
    };
    let total = list.len();
    drop_default_names(&mut list);
    list.truncate(MOST);
    progress(0.3, &format!("Viewers made {total} clips. Finding them in the stream..."));
    let found = place(&list, Some(start), &stream, &dir, &|f, m| progress(0.3 + 0.7 * f, m)).await;
    Ok(merge(found.into_iter().map(|(i, start, end)| Moment { start, end, views: list[i].views, clips: 1, title: list[i].title.clone() }).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Made-up loudness that never repeats.
    fn noise(n: usize, mut seed: u64) -> Vec<f32> {
        let mut v = 5.0f32;
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                v = v * 0.8 + ((seed >> 40) % 1000) as f32 / 500.0;
                v
            })
            .collect()
    }

    #[test]
    fn clips_are_grouped_by_stream() {
        let c = |at: f64, views: u64| Listed { at, views, url: format!("{at}"), title: String::new() };
        let h = 3600.0;
        let s = sessions(vec![c(50.0 * h, 1), c(1.0 * h, 5), c(2.0 * h, 90), c(49.0 * h, 7), c(4.5 * h, 2)], 48.0 * h);
        assert_eq!(s.iter().map(|s| s.iter().map(|c| c.views).collect::<Vec<_>>()).collect::<Vec<_>>(), vec![vec![7, 1], vec![90, 5, 2]]);
        assert!(sessions(vec![], 0.0).is_empty());
    }

    #[test]
    fn finds_a_clip_by_its_sound() {
        let s = noise(RATE * 3600, 7);
        // Quieter and re-encoded, like a real clip.
        let c: Vec<f32> = s[RATE * 1000 + 13..RATE * 1030 + 13].iter().zip(noise(RATE * 30, 99)).map(|(x, n)| x * 0.9 + 0.3 + n * 0.05).collect();
        for near in [None, Some((700.0, 1100.0))] {
            let (a, b) = locate(&s, &c, near).expect("found");
            assert!((a - 1000.325).abs() < 0.1 && (b - a - 30.0).abs() < 0.01, "{a} {b}");
        }
        assert!(locate(&s, &c, Some((0.0, 500.0))).is_none(), "not in that part");
        assert!(locate(&s, &noise(RATE * 30, 5), None).is_none(), "a clip from another stream");
        assert!(locate(&s, &vec![0.0; RATE * 30], None).is_none(), "silence matches nothing");
        assert!(locate(&s[..100], &c, None).is_none());
    }

    #[test]
    fn counts_overlapping_clips_together() {
        let m = |start: f64, end: f64, views: u64, title: &str| Moment { start, end, views, clips: 1, title: title.into() };
        let out = merge(vec![m(100.0, 130.0, 5, "a"), m(110.0, 140.0, 900, "b"), m(500.0, 530.0, 40, "c"), m(108.0, 118.0, 1, "d")]);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].start, out[0].end, out[0].views, out[0].clips, out[0].title.as_str()), (110.0, 140.0, 906, 3, "b"));
        assert_eq!(out[0].why(), "3 viewers clipped this, 906 views");
        assert_eq!(out[1].why(), "A viewer clipped this, 40 views");
        assert_eq!(m(0.0, 1.0, 54_765, "").why(), "A viewer clipped this, 54K views");
    }

    #[test]
    fn reads_names_and_lists() {
        for (t, want) in [("https://www.twitch.tv/Some_One/videos?x=1", Some("some_one")), ("@SomeOne", Some("someone")), ("twitch.tv/someone", Some("someone")), ("https://www.twitch.tv/videos/123", None), ("two words", None), ("", None), ("https://youtube.com/@x", None)] {
            assert_eq!(login(t).as_deref(), want, "{t}");
        }
        let l = parse_list(&json!({"entries": [
            {"url": "https://www.twitch.tv/x/clip/A", "title": " hi\n ", "view_count": 7, "timestamp": 10.0},
            {"url": "file:///etc/passwd", "title": "no", "timestamp": 10.0}, {"title": "no link"}
        ]}));
        assert_eq!(l, vec![Listed { url: "https://www.twitch.tv/x/clip/A".into(), title: "hi".into(), views: 7, at: 10.0 }]);
        let mut same: Vec<Listed> = ["Game day", "GAME DAY", "no way", "game day"].iter().map(|t| Listed { title: t.to_string(), ..l[0].clone() }).collect();
        drop_default_names(&mut same);
        assert_eq!(same.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["", "", "no way", ""]);
        assert_eq!([range_for(3600.0), range_for(2e5), range_for(1e6), range_for(1e8)], ["24hr", "7d", "30d", "all"]);
    }
}
