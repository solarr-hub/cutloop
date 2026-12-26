//! `cutloop bench <links.txt>`: how good are the picks, measured on real streams?
//!
//! The answer key is YouTube's "most replayed" curve: the parts real viewers went back to. It is
//! hidden from the picker during the test. Every score is printed next to two yardsticks — random
//! picks of the same lengths, and the loudness-only ranking — because a hit rate means nothing alone.
//!
//! Only audio, chat and metadata are fetched (no video), and results are saved after every stream,
//! so an interrupted run carries on where it stopped.

use crate::harvester::{self, Candidate, Signals, WindowOpts};
use crate::jobs::JobCtx;
use crate::taste::{self, Judgement, Neighbour, TasteModel};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const PICKS: usize = 10;
const OPTS: WindowOpts = WindowOpts { min_len: 15.0, max_len: 60.0, top_k: PICKS };

/// One prepared stream: everything needed to score it again without the network.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub id: String,
    pub title: String,
    pub signals: Signals,
    pub words: Vec<crate::captions::Word>,
    pub chat_messages: usize,
    /// Most-replayed curve per second (the hidden answer key).
    pub truth: Vec<f64>,
}

/// The parts viewers replayed most: up to `k` separate peaks standing clear of the curve's normal
/// level. The opening minute is ignored: everyone passes through it, so it is always "replayed".
pub fn truth_peaks(curve: &[f64], k: usize) -> Vec<f64> {
    let skip = 60.min(curve.len() / 20);
    let mut sorted: Vec<f64> = curve.iter().skip(skip).copied().collect();
    if sorted.len() < 60 {
        return Vec::new();
    }
    sorted.sort_by(f64::total_cmp);
    let (median, p90) = (sorted[sorted.len() / 2], sorted[sorted.len() * 9 / 10]);
    let need = (median + 0.15).max(p90);
    let mut idx: Vec<usize> = (skip..curve.len()).filter(|i| curve[*i] >= need).collect();
    idx.sort_by(|a, b| curve[*b].total_cmp(&curve[*a]).then(a.cmp(b)));
    let mut peaks: Vec<f64> = Vec::new();
    for i in idx {
        if peaks.len() >= k {
            break;
        }
        // The curve comes in flat buckets: aim for the middle of this one.
        let (mut a, mut b) = (i, i);
        while a > 0 && curve[a - 1] == curve[i] {
            a -= 1;
        }
        while b + 1 < curve.len() && curve[b + 1] == curve[i] {
            b += 1;
        }
        let mid = (a + b) as f64 / 2.0;
        if peaks.iter().all(|p| (p - mid).abs() >= 90.0) {
            peaks.push(mid);
        }
    }
    peaks
}

/// A pick hits when it comes within `slack` seconds of a replayed peak.
fn hits(start: f64, end: f64, peaks: &[f64], slack: f64) -> bool {
    peaks.iter().any(|p| *p >= start - slack && *p <= end + slack)
}

/// The curve is published in 100 buckets, so a peak is only known to within half a bucket.
fn slack_for(duration: f64) -> f64 {
    (duration / 200.0).clamp(5.0, 90.0)
}

/// Chance that a window of this length placed at random would have hit.
fn random_rate(len: f64, duration: f64, peaks: &[f64], slack: f64) -> f64 {
    let span = (duration - len).max(1.0);
    let steps = 2000;
    (0..steps).filter(|i| {
        let s = span * (*i as f64 + 0.5) / steps as f64;
        hits(s, s + len, peaks, slack)
    }).count() as f64 / steps as f64
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Score {
    pub picks: usize,
    pub hits: usize,
    /// Expected hits had the same picks been placed at random.
    pub random: f64,
    pub peaks: usize,
    pub found: usize,
}

impl Score {
    pub fn add(&mut self, o: Score) {
        self.picks += o.picks;
        self.hits += o.hits;
        self.random += o.random;
        self.peaks += o.peaks;
        self.found += o.found;
    }
    pub fn precision(&self) -> f64 {
        self.hits as f64 / self.picks.max(1) as f64
    }
    pub fn recall(&self) -> f64 {
        self.found as f64 / self.peaks.max(1) as f64
    }
    pub fn chance(&self) -> f64 {
        self.random / self.picks.max(1) as f64
    }
}

pub fn score(picks: &[Candidate], peaks: &[f64], duration: f64) -> Score {
    let slack = slack_for(duration);
    Score {
        picks: picks.len(),
        hits: picks.iter().filter(|c| hits(c.start, c.end, peaks, slack)).count(),
        random: picks.iter().map(|c| random_rate(c.duration, duration, peaks, slack)).sum(),
        peaks: peaks.len(),
        found: peaks.iter().filter(|p| picks.iter().any(|c| hits(c.start, c.end, &[**p], slack))).count(),
    }
}

/// Signals with some inputs switched off, to see what each one is worth.
fn only(s: &Signals, chat: bool, words: bool) -> Signals {
    let mut o = s.clone();
    o.heatmap.iter_mut().for_each(|v| *v = 0.0);
    if !chat {
        o.chat.clear();
    }
    if !words {
        o.hooks.iter_mut().for_each(|v| *v = 0.0);
    }
    o
}

fn pick(s: &Sample, sig: &Signals, words: bool, m: &TasteModel) -> Vec<Candidate> {
    harvester::build_candidates_with(sig, if words { &s.words } else { &[] }, OPTS, m, &[]).0
}

/// Judgements a viewer who loves the replayed parts would give on this stream's picks.
fn judge_like_viewers(s: &Sample) -> (Vec<Judgement>, Vec<Neighbour>) {
    let peaks = truth_peaks(&s.truth, PICKS);
    let sig = only(&s.signals, true, true);
    let wide = WindowOpts { top_k: PICKS * 2, ..OPTS };
    let cands = harvester::build_candidates(&sig, &s.words, wide).0;
    let slack = slack_for(sig.duration);
    let js = cands
        .iter()
        .map(|c| Judgement { vod_id: s.id.clone(), start: c.start, end: c.end, good: hits(c.start, c.end, &peaks, slack), features: c.features.clone(), text: c.snippet.clone(), ..Default::default() })
        .collect();
    (js, Vec::new())
}

/// Learning test: rate half the streams, then score on the other half (and swap). The model never
/// sees a stream it is scored on.
pub fn learning_test(samples: &[&Sample]) -> (Score, Score) {
    let (mut before, mut after) = (Score::default(), Score::default());
    for fold in 0..2 {
        let (mut js, mut ns) = (Vec::new(), Vec::new());
        for s in samples.iter().enumerate().filter(|(i, _)| i % 2 == fold).map(|x| x.1) {
            let (j, n) = judge_like_viewers(s);
            js.extend(j);
            ns.extend(n);
        }
        let model = taste::fit(&js, &ns);
        for s in samples.iter().enumerate().filter(|(i, _)| i % 2 != fold).map(|x| x.1) {
            let sig = only(&s.signals, true, true);
            let peaks = truth_peaks(&s.truth, PICKS);
            before.add(score(&pick(s, &sig, true, &TasteModel::default()), &peaks, sig.duration));
            after.add(score(&pick(s, &sig, true, &model), &peaks, sig.duration));
        }
    }
    (before, after)
}

pub fn report(samples: &[Sample]) -> String {
    let usable: Vec<&Sample> = samples.iter().filter(|s| !truth_peaks(&s.truth, PICKS).is_empty()).collect();
    let hours: f64 = usable.iter().map(|s| s.signals.duration).sum::<f64>() / 3600.0;
    let mut out = format!(
        "{} streams prepared, {} have a most-replayed curve to check against ({hours:.1} hours; {} with chat, {} with a transcript)\n\n",
        samples.len(),
        usable.len(),
        usable.iter().filter(|s| s.chat_messages >= 20).count(),
        usable.iter().filter(|s| !s.words.is_empty()).count()
    );
    if usable.is_empty() {
        return out + "Nothing to score.\n";
    }
    out += &format!("{:<34}{:>10}{:>12}{:>10}{:>16}\n", "", "picks hit", "random", "vs random", "peaks found");
    let mut row = |name: &str, s: Score| {
        out += &format!("{name:<34}{:>9.1}%{:>11.1}%{:>9.2}x{:>9.1}% of {}\n", s.precision() * 100.0, s.chance() * 100.0, s.precision() / s.chance().max(1e-9), s.recall() * 100.0, s.peaks);
    };
    for (name, chat, words) in [("Loudness + cuts only", false, false), ("+ words said", false, true), ("+ chat", true, false), ("Everything", true, true)] {
        let mut t = Score::default();
        for s in &usable {
            let sig = only(&s.signals, chat, words);
            t.add(score(&pick(s, &sig, words, &TasteModel::default()), &truth_peaks(&s.truth, PICKS), sig.duration));
        }
        row(name, t);
    }
    let alone: Vec<f64> = usable
        .iter()
        .filter(|s| !s.words.is_empty())
        .flat_map(|s| {
            let ls = crate::story::lines(&s.words);
            pick(s, &only(&s.signals, true, true), true, &TasteModel::default()).into_iter().filter_map(|c| crate::story::stands_alone(&s.words, &ls, c.start, c.end)).collect::<Vec<_>>()
        })
        .collect();
    if usable.len() >= 4 {
        let (_, after) = learning_test(&usable);
        row("Everything, after learning", after);
    }
    if !alone.is_empty() {
        out += &format!("\nMakes sense on its own (CutLoop's own check, by what was said): {} of {} talking picks\n", alone.iter().filter(|x| **x >= 0.8).count(), alone.len());
    }
    out += "\nA pick hits when it lands on (or within half a curve step of) a most-replayed peak.\nLearning is tested on streams it was not taught on. The curve shows what viewers replayed, not what makes a good clip.\n";
    out
}

async fn prepare(url: &str, dir: &Path, transcribe: bool) -> Result<Sample, String> {
    let ctx = JobCtx::detached();
    let info = harvester::ytdlp_info(url).await?;
    let id = info["id"].as_str().ok_or("no video id")?.to_string();
    let hm = harvester::parse_heatmap(&info);
    if hm.is_empty() {
        return Err("no most-replayed curve on this video".into());
    }
    let work = dir.join("work").join(&id);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let audio = work.join("audio.m4a");
    if !audio.is_file() {
        let out = crate::util::tokio_cmd("yt-dlp")
            .args(["--no-playlist", "--no-warnings", "-f", "worstaudio[ext=m4a]/worstaudio/worst", "-o"])
            .arg(&audio)
            .args(["--", &crate::util::validate_remote_media_url(url)?])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| e.to_string())?;
        if !out.status.success() || !audio.is_file() {
            return Err(format!("download failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()));
        }
    }
    let dur = crate::probes::media_duration(&audio);
    if dur <= 0.0 {
        return Err("could not read the audio".into());
    }
    let mut sig = Signals::new(dur);
    sig.add_rms(&harvester::scan_loudness(&ctx, &audio, dur, &work, 0.0, 100.0).await?);
    let msgs = if harvester::has_chat_replay(&info) { harvester::ytdlp_chat(url, &work).await } else { Vec::new() };
    sig.chat = crate::chat::chat_energy(&msgs, dur);
    let mut words = Vec::new();
    if transcribe && crate::captions::stt_configured() {
        words = crate::captions::transcribe(&audio).await.map(|t| t.words).unwrap_or_default();
        sig.add_hooks(&words);
    }
    let mut truth = Signals::new(dur);
    truth.add_heatmap(&hm);
    let s = Sample { id, title: info["title"].as_str().unwrap_or("").to_string(), signals: sig, words, chat_messages: msgs.len(), truth: truth.heatmap };
    // The audio is only needed once.
    let _ = std::fs::remove_dir_all(&work);
    Ok(s)
}

/// Prepare every link (resuming earlier work) and return the report.
pub async fn run(list: &Path, dir: &Path, transcribe: bool, max_hours: f64) -> Result<String, String> {
    let urls: Vec<String> = std::fs::read_to_string(list).map_err(|e| format!("{}: {e}", list.display()))?.lines().map(|l| l.trim().to_string()).filter(|l| l.starts_with("http")).collect();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let key = |u: &str| -> PathBuf {
        let tail: String = u.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        dir.join(format!("{}.sample.json", &tail[tail.len().saturating_sub(40)..]))
    };
    let (mut samples, mut hours) = (Vec::new(), 0.0);
    for (i, u) in urls.iter().enumerate() {
        if hours >= max_hours {
            break;
        }
        let file = key(u);
        let sample = match std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Sample>(&b).ok()) {
            Some(s) => s,
            None => match prepare(u, dir, transcribe).await {
                Ok(s) => {
                    std::fs::write(&file, serde_json::to_vec(&s).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                    s
                }
                Err(e) => {
                    println!("[{}/{}] skipped {u}: {e}", i + 1, urls.len());
                    continue;
                }
            },
        };
        hours += sample.signals.duration / 3600.0;
        println!("[{}/{}] {:.1}h total | {} ({} chat messages, {} words)", i + 1, urls.len(), hours, sample.title, sample.chat_messages, sample.words.len());
        samples.push(sample);
    }
    let text = report(&samples);
    std::fs::write(dir.join("report.txt"), &text).map_err(|e| e.to_string())?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake stream where viewers replay what chat went wild for, and loudness is a decoy.
    fn fake(n: usize) -> Sample {
        let mut s = Signals::new(3600.0);
        s.loudness_db = vec![-32.0; 3600];
        s.chat = vec![0.0; 3600];
        let mut truth = vec![0.1; 3600];
        for k in 0..12 {
            let at = 200 + k * 280 + (n * 37) % 90;
            for i in 0..8 {
                if k % 3 == 0 {
                    s.chat[at + i] = 0.6;
                    s.loudness_db[at + i] = -26.0;
                    truth[at + i] = 0.9;
                } else {
                    s.loudness_db[at + i] = -8.0;
                }
            }
        }
        Sample { id: format!("S{n}"), title: String::new(), signals: s, words: vec![], chat_messages: 500, truth }
    }

    #[test]
    fn peaks_ignore_the_opening_and_flat_curves() {
        let mut c = vec![0.2; 3600];
        for v in c.iter_mut().take(36) {
            *v = 1.0;
        }
        assert!(truth_peaks(&c, 5).is_empty(), "only the opening stands out");
        for v in c.iter_mut().skip(1800).take(36) {
            *v = 0.9;
        }
        assert_eq!(truth_peaks(&c, 5), vec![1817.5]);
        assert!(truth_peaks(&[], 5).is_empty());
    }

    #[test]
    fn random_yardstick_is_fair() {
        let r = random_rate(60.0, 3660.0, &[1800.0], 0.0);
        assert!((r - 60.0 / 3600.0).abs() < 0.002, "{r}");
    }

    #[test]
    fn learning_beats_not_learning_on_unseen_streams() {
        let all: Vec<Sample> = (0..6).map(fake).collect();
        let refs: Vec<&Sample> = all.iter().collect();
        let (before, after) = learning_test(&refs);
        assert!(before.picks > 0);
        assert!(after.recall() >= before.recall(), "{before:?} -> {after:?}");
        assert!(report(&all).contains("after learning"));
    }
}
