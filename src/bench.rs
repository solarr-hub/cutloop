//! `cutloop bench <links.txt>`: how good are the picks, measured on real streams?
//!
//! There are two answer keys, both hidden from the picker during the test:
//! - on Twitch, the moments viewers clipped. They have an exact start and end, so this one also shows
//!   whether a cut opens too late or stops too soon;
//! - on YouTube, the "most replayed" curve: the parts real viewers went back to.
//!
//! Every score is printed next to two yardsticks — random picks of the same lengths, and the
//! loudness-only ranking — because a hit rate means nothing alone. It also gets a range, because a
//! handful of streams can't settle a small difference.
//!
//! Only audio, chat and metadata are fetched (no video). With words, the AI chosen in the app marks
//! the moments, so an online one is sent what was said in them. Each prepared stream is saved in the folder,
//! so an interrupted run carries on where it stopped, and the same streams can be scored again long
//! after the site has deleted them.

use crate::crowd::Moment;
use crate::harvester::{self, Candidate, Signals, WindowOpts};
use crate::jobs::JobCtx;
use crate::taste::{self, Judgement, TasteModel};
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
    /// Most-replayed curve per second (a hidden answer key). Empty when there isn't one.
    pub truth: Vec<f64>,
    /// Moments viewers clipped (the other hidden answer key). Never put in `signals.crowd`: the
    /// picker reads that. Only the most watched clips are looked up, so a pick that hits nothing here
    /// may still have been clipped.
    #[serde(default)]
    pub clips: Vec<Moment>,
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

/// What viewers showed they liked in one stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    /// Replayed peaks, and how close a pick has to come to one.
    Peaks(Vec<f64>, f64),
    /// Clipped moments, start to end.
    Clips(Vec<(f64, f64)>),
}

impl Key {
    /// The curve is published in 100 buckets, so a peak is only known to within half a bucket.
    pub fn replays(s: &Sample) -> Key {
        Key::Peaks(truth_peaks(&s.truth, PICKS), (s.signals.duration / 200.0).clamp(5.0, 90.0))
    }
    pub fn clips(s: &Sample) -> Key {
        Key::Clips(s.clips.iter().map(|m| (m.start, m.end)).collect())
    }
    fn len(&self) -> usize {
        match self {
            Key::Peaks(p, _) => p.len(),
            Key::Clips(c) => c.len(),
        }
    }
    /// Does `start..end` show the `i`th thing viewers liked?
    fn shows(&self, i: usize, start: f64, end: f64) -> bool {
        match self {
            Key::Peaks(p, slack) => p[i] >= start - slack && p[i] <= end + slack,
            Key::Clips(c) => taste::same_moment((start, end), c[i]),
        }
    }
    fn hit(&self, start: f64, end: f64) -> bool {
        (0..self.len()).any(|i| self.shows(i, start, end))
    }
}

/// Chance that a window of this length placed at random would have hit.
fn random_rate(len: f64, duration: f64, key: &Key) -> f64 {
    let span = (duration - len).max(1.0);
    let steps = 2000;
    (0..steps).filter(|i| {
        let s = span * (*i as f64 + 0.5) / steps as f64;
        key.hit(s, s + len)
    }).count() as f64 / steps as f64
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Score {
    pub picks: usize,
    pub hits: usize,
    /// Expected hits had the same picks been placed at random.
    pub random: f64,
    /// Moments in the answer key, and how many of them a pick showed.
    pub moments: usize,
    pub found: usize,
}

impl Score {
    pub fn add(&mut self, o: Score) {
        self.picks += o.picks;
        self.hits += o.hits;
        self.random += o.random;
        self.moments += o.moments;
        self.found += o.found;
    }
    pub fn sum(all: &[Score]) -> Score {
        let mut t = Score::default();
        all.iter().for_each(|s| t.add(*s));
        t
    }
    pub fn precision(&self) -> f64 {
        self.hits as f64 / self.picks.max(1) as f64
    }
    pub fn recall(&self) -> f64 {
        self.found as f64 / self.moments.max(1) as f64
    }
    pub fn chance(&self) -> f64 {
        self.random / self.picks.max(1) as f64
    }
}

pub fn score(picks: &[Candidate], key: &Key, duration: f64) -> Score {
    Score {
        picks: picks.len(),
        hits: picks.iter().filter(|c| key.hit(c.start, c.end)).count(),
        random: picks.iter().map(|c| random_rate(c.end - c.start, duration, key)).sum(),
        moments: key.len(),
        found: (0..key.len()).filter(|i| picks.iter().any(|c| key.shows(*i, c.start, c.end))).count(),
    }
}

/// Where the hit rate would land nine times out of ten had other streams like these been picked:
/// whole streams are drawn again and again, because picks from one stream rise and fall together.
/// `None` under five streams, where it would only look precise.
pub fn range(streams: &[Score]) -> Option<(f64, f64)> {
    const DRAWS: usize = 2000;
    if streams.len() < 5 {
        return None;
    }
    let mut seed = 1u64;
    let mut rates: Vec<f64> = (0..DRAWS)
        .map(|_| {
            let mut t = Score::default();
            for _ in 0..streams.len() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                t.add(streams[(seed >> 33) as usize % streams.len()]);
            }
            t.precision()
        })
        .collect();
    rates.sort_by(f64::total_cmp);
    Some((rates[DRAWS / 20], rates[DRAWS - 1 - DRAWS / 20]))
}

/// How the cut compares with the viewers' own, for one clipped moment a pick showed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    /// Seconds the pick opens after the clip does (less than zero: before it).
    pub late: f64,
    /// Seconds the pick runs on after the clip ends (less than zero: it stops first).
    pub over: f64,
}

impl Cut {
    /// Nothing the viewers kept is missing. Half a second either way can't be heard.
    pub fn whole(&self) -> bool {
        self.late <= 0.5 && self.over >= -0.5
    }
}

/// Every clipped moment that was found, against the pick that shows the most of it.
pub fn cuts(picks: &[Candidate], clips: &[Moment]) -> Vec<Cut> {
    clips
        .iter()
        .filter_map(|m| {
            let shared = |c: &Candidate| c.end.min(m.end) - c.start.max(m.start);
            let c = picks.iter().filter(|c| taste::same_moment((c.start, c.end), (m.start, m.end))).max_by(|a, b| shared(a).total_cmp(&shared(b)))?;
            Some(Cut { late: c.start - m.start, over: c.end - m.end })
        })
        .collect()
}

fn middle(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0 }
}

/// Which inputs the picker gets, to see what each one is worth.
#[derive(Clone, Copy)]
struct Inputs {
    chat: bool,
    words: bool,
    ai: bool,
}

const ALL: Inputs = Inputs { chat: true, words: true, ai: true };

fn pick(s: &Sample, with: Inputs, m: &TasteModel, top_k: usize) -> Vec<Candidate> {
    let mut sig = s.signals.clone();
    // The answers stay hidden, whatever the sample holds.
    sig.heatmap.iter_mut().for_each(|v| *v = 0.0);
    sig.crowd.clear();
    if !with.chat {
        sig.chat.clear();
    }
    if !with.words {
        sig.hooks.iter_mut().for_each(|v| *v = 0.0);
    }
    if !with.ai {
        sig.marks.clear();
    }
    harvester::build_candidates_with(&sig, if with.words { &s.words } else { &[] }, WindowOpts { top_k, ..OPTS }, m, &[]).0
}

/// Taps a viewer who loves what the others loved would give on this stream's picks, best pick first.
fn judge_like_viewers(s: &Sample, key: &Key) -> Vec<Judgement> {
    pick(s, ALL, &TasteModel::default(), PICKS * 2)
        .into_iter()
        .map(|c| Judgement { vod_id: s.id.clone(), start: c.start, end: c.end, good: key.hit(c.start, c.end), features: c.features, text: c.snippet, ..Default::default() })
        .collect()
}

/// Learning test: each stream is scored after `taps` taps on *other* streams, starting with the next
/// one in the list. The model never sees the stream it is scored on.
pub fn after_taps(samples: &[&Sample], key: fn(&Sample) -> Key, taps: usize) -> Vec<Score> {
    let rated: Vec<Vec<Judgement>> = samples.iter().map(|s| judge_like_viewers(s, &key(s))).collect();
    (0..samples.len())
        .map(|i| {
            let js: Vec<Judgement> = (1..samples.len()).flat_map(|k| &rated[(i + k) % samples.len()]).take(taps).cloned().collect();
            let s = samples[i];
            score(&pick(s, ALL, &taste::fit(&js, &[]), PICKS), &key(s), s.signals.duration)
        })
        .collect()
}

/// One line of the report per setup, against one answer key.
fn table(samples: &[&Sample], key: fn(&Sample) -> Key) -> String {
    let mut out = format!("{:<34}{:>10}{:>14}{:>10}{:>11}{:>17}\n", "", "picks hit", "9 in 10 runs", "random", "vs random", "moments found");
    let mut row = |name: &str, streams: Vec<Score>| {
        let s = Score::sum(&streams);
        let range = range(&streams).map_or("-".to_string(), |(a, b)| format!("{:.0}-{:.0}%", a * 100.0, b * 100.0));
        out += &format!("{name:<34}{:>9.1}%{range:>14}{:>9.1}%{:>10.2}x{:>8.1}% of {}\n", s.precision() * 100.0, s.chance() * 100.0, s.precision() / s.chance().max(1e-9), s.recall() * 100.0, s.moments);
    };
    let read = samples.iter().any(|s| !s.signals.marks.is_empty());
    let base = Inputs { chat: false, words: false, ai: false };
    let mut rows = vec![("Loudness only", base), ("+ words said", Inputs { words: true, ..base }), ("+ chat", Inputs { chat: true, ..base })];
    if read {
        rows.push(("Everything but the AI", Inputs { ai: false, ..ALL }));
    }
    rows.push(("Everything", ALL));
    for (name, with) in rows {
        row(name, samples.iter().map(|s| score(&pick(s, with, &TasteModel::default(), PICKS), &key(s), s.signals.duration)).collect());
    }
    if samples.len() >= 4 {
        for taps in [1, 3, 10] {
            row(&format!("Everything, after {taps} tap{}", if taps == 1 { "" } else { "s" }), after_taps(samples, key, taps));
        }
        row("Everything, after learning", after_taps(samples, key, usize::MAX));
    }
    out
}

/// What only exact clips can tell: is the cut right, and did the moment ever reach the AI?
fn against_clips(samples: &[&Sample]) -> String {
    let (mut all, mut seen, mut clips) = (Vec::new(), 0, 0);
    for s in samples {
        all.extend(cuts(&pick(s, ALL, &TasteModel::default(), PICKS), &s.clips));
        seen += cuts(&pick(s, ALL, &TasteModel::default(), crate::judge::MOST), &s.clips).len();
        clips += s.clips.len();
    }
    let mut out = format!("\nThe {} moments the AI gets to read hold {seen} of {clips} clipped moments. It can't rescue one it never sees.\n", crate::judge::MOST);
    if !all.is_empty() {
        let side = |v: f64, after: &str, before: &str| format!("{:.1} s {}", v.abs(), if v >= 0.0 { after } else { before });
        out += &format!(
            "Of the {} it found, half open at least {} the clip does, and half end at least {} it. {} hold the whole clip.\n",
            all.len(),
            side(middle(all.iter().map(|c| c.late).collect()), "after", "before"),
            side(middle(all.iter().map(|c| c.over).collect()), "after", "before"),
            all.iter().filter(|c| c.whole()).count()
        );
    }
    out
}

pub fn report(samples: &[Sample]) -> String {
    let clipped: Vec<&Sample> = samples.iter().filter(|s| !s.clips.is_empty()).collect();
    let replayed: Vec<&Sample> = samples.iter().filter(|s| !truth_peaks(&s.truth, PICKS).is_empty()).collect();
    let hours = |v: &[&Sample]| v.iter().map(|s| s.signals.duration).sum::<f64>() / 3600.0;
    let has = |v: &[&Sample]| format!("{} with chat, {} with a transcript", v.iter().filter(|s| s.chat_messages >= 20).count(), v.iter().filter(|s| !s.words.is_empty()).count());
    let mut out = format!("{} streams prepared, {} with viewer clips and {} with a most-replayed curve to check against\n", samples.len(), clipped.len(), replayed.len());
    if clipped.is_empty() && replayed.is_empty() {
        return out + "\nNothing to score.\n";
    }
    if !clipped.is_empty() {
        out += &format!("\nAGAINST WHAT VIEWERS CLIPPED ({:.1} hours; {})\n\n{}", hours(&clipped), has(&clipped), table(&clipped, Key::clips));
        out += &against_clips(&clipped);
        out += "A pick hits when half of it, or half of the clip, is shared. Only the most watched clips are looked up, so the true rate may be higher.\n";
    }
    if !replayed.is_empty() {
        out += &format!("\nAGAINST WHAT VIEWERS REPLAYED ({:.1} hours; {})\n\n{}", hours(&replayed), has(&replayed), table(&replayed, Key::replays));
        out += "\nA pick hits when it lands on (or within half a curve step of) a most-replayed peak. That's too coarse to show whether a cut starts late.\n";
    }
    let alone: Vec<f64> = samples
        .iter()
        .filter(|s| !s.words.is_empty())
        .flat_map(|s| {
            let ls = crate::story::lines(&s.words);
            pick(s, ALL, &TasteModel::default(), PICKS).into_iter().filter_map(|c| crate::story::stands_alone(&s.words, &ls, c.start, c.end)).collect::<Vec<_>>()
        })
        .collect();
    if !alone.is_empty() {
        out += &format!("\nMakes sense on its own (CutLoop's own check, by what was said): {} of {} talking picks\n", alone.iter().filter(|x| **x >= 0.8).count(), alone.len());
    }
    out += "\nLearning is tested on streams it was not taught on. This shows what viewers clipped or replayed, not what makes a good clip.\n";
    out
}

async fn prepare(url: &str, dir: &Path, transcribe: bool) -> Result<Sample, String> {
    let ctx = JobCtx::detached();
    let info = harvester::ytdlp_info(url).await?;
    let id = info["id"].as_str().ok_or("no video id")?.to_string();
    let hm = harvester::parse_heatmap(&info);
    let twitch = info["extractor_key"].as_str().is_some_and(|k| k.starts_with("Twitch"));
    let who = if twitch { info["uploader_id"].as_str().and_then(crate::crowd::login) } else { None };
    if hm.is_empty() && who.is_none() {
        return Err("no viewer clips and no most-replayed curve to check against".into());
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
    let mut clips = Vec::new();
    if let Some(who) = who {
        let live_from = info["timestamp"].as_f64();
        clips = crate::crowd::moments(&who, live_from, live_from.unwrap_or(0.0) + dur, dur, &audio, &work, |_, _| ()).await?;
        if clips.is_empty() && hm.is_empty() {
            return Err("nobody clipped this stream".into());
        }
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
    let mut s = Sample { id, title: info["title"].as_str().unwrap_or("").to_string(), signals: sig, words, chat_messages: msgs.len(), truth: truth.heatmap, clips };
    if !s.words.is_empty() {
        // What the AI makes of the same moments a scan would show it. Without an AI there's no such row.
        let wins: Vec<(f64, f64)> = pick(&s, ALL, &TasteModel::default(), crate::judge::MOST).iter().map(|c| (c.start, c.end)).collect();
        s.signals.marks = crate::judge::marks(&crate::router::editor_endpoint(None), &s.words, &wins, &[], |_| ()).await.unwrap_or_default();
    }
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
        Sample { id: format!("S{n}"), title: String::new(), signals: s, words: vec![], chat_messages: 500, truth, clips: vec![] }
    }

    /// The same stream, where viewers also clipped the eight good seconds and a little around them.
    fn clipped(n: usize) -> Sample {
        let mut s = fake(n);
        s.clips = (0..12).step_by(3).map(|k| 200.0 + (k * 280 + (n * 37) % 90) as f64).map(|at| Moment { start: at - 6.0, end: at + 10.0, views: 5, clips: 1, title: String::new() }).collect();
        s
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
        let r = random_rate(60.0, 3660.0, &Key::Peaks(vec![1800.0], 0.0));
        assert!((r - 60.0 / 3600.0).abs() < 0.002, "{r}");
        // Half of a 20 s clip is shared by any 20 s window starting within 10 s of it.
        let r = random_rate(20.0, 2020.0, &Key::Clips(vec![(1000.0, 1020.0)]));
        assert!((r - 20.0 / 2000.0).abs() < 0.002, "{r}");
    }

    #[test]
    fn learning_beats_not_learning_on_unseen_streams() {
        let all: Vec<Sample> = (0..6).map(fake).collect();
        let refs: Vec<&Sample> = all.iter().collect();
        let (before, after) = (Score::sum(&after_taps(&refs, Key::replays, 0)), Score::sum(&after_taps(&refs, Key::replays, usize::MAX)));
        assert!(before.picks > 0);
        assert!(after.recall() >= before.recall(), "{before:?} -> {after:?}");
        let r = report(&all);
        assert!(r.contains("after 1 tap ") && r.contains("after 10 taps") && r.contains("after learning"), "{r}");
        assert!(r.contains("Loudness only") && !r.contains("cuts only"), "cuts are never measured here, so no row may claim them");
    }

    #[test]
    fn viewer_clips_are_an_answer_key_and_never_a_hint() {
        let s = clipped(1);
        let plain = pick(&fake(1), ALL, &TasteModel::default(), PICKS);
        assert_eq!(pick(&s, ALL, &TasteModel::default(), PICKS), plain, "knowing the answers changes nothing");
        // Not even from a sample that was filled in wrongly.
        let mut told = s.clone();
        told.signals.crowd = s.clips.clone();
        assert_eq!(pick(&told, ALL, &TasteModel::default(), PICKS), plain);
        // Somebody who picks exactly what viewers clipped scores full marks.
        let perfect: Vec<Candidate> = s.clips.iter().map(|m| Candidate { start: m.start, end: m.end, ..plain[0].clone() }).collect();
        let t = score(&perfect, &Key::clips(&s), s.signals.duration);
        assert_eq!((t.precision(), t.recall(), t.moments), (1.0, 1.0, 4));
        assert!(cuts(&perfect, &s.clips).iter().all(|c| *c == Cut { late: 0.0, over: 0.0 } && c.whole()));
        let r = report(&(0..5).map(clipped).collect::<Vec<_>>());
        assert!(r.contains("AGAINST WHAT VIEWERS CLIPPED") && r.contains("of 20 clipped moments") && r.contains("hold the whole clip"), "{r}");
        // Streams prepared before this existed still open.
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("clips");
        assert!(serde_json::from_value::<Sample>(old).unwrap().clips.is_empty());
    }
}
