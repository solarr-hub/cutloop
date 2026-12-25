//! Which habits go with more views, and which only look like they do?
//!
//! Any pile of videos shows "patterns", and most are luck. A habit is only reported when:
//!
//! * there are enough settled videos, and enough on both sides of the comparison,
//! * the gap is big enough to care about,
//! * shuffling the same videos thousands of times almost never gives a gap that big, with the bar
//!   raised for every extra habit we check (Holm's method).
//!
//! Each video is first compared with the ones posted around it, so a channel that grew while it
//! happened to change its titles doesn't get told the titles did it. It still can't prove a cause.

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::SeedableRng;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

pub const ENOUGH: usize = 20;
const EACH_SIDE: usize = 6;
const GAP: f64 = 1.25;
const SHUFFLES: usize = 4000;
const LUCK: f64 = 0.05;
const WORDS: usize = 8;

#[derive(Debug, Clone, Default)]
pub struct Video {
    pub title: String,
    pub views: f64,
    pub seconds: f64,
    pub posted: f64,
    /// Local weekday (0 is Monday) and hour, only when the exact time is known.
    pub when: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Pattern {
    pub id: String,
    /// "Videos under 40 seconds"
    pub what: String,
    /// "longer ones"
    pub than: String,
    /// How many times the views, typically.
    pub times: f64,
    pub with: usize,
    pub without: usize,
    /// How often luck alone gives a gap this big, after allowing for everything we checked.
    pub luck: f64,
}

/// "3.1 times the views of longer ones", or "about 40% of the views of longer ones".
pub fn against(times: f64, than: &str) -> String {
    if times >= 1.0 { format!("{times:.1} times the views of {than}") } else { format!("about {:.0}% of the views of {than}", times * 100.0) }
}

fn middle(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 { 0.0 } else if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

/// How each video did against the ten or so posted around it, on a scale where doubling is a step.
fn against_neighbours(v: &[Video]) -> Vec<f64> {
    let logs: Vec<f64> = v.iter().map(|x| (x.views + 1.0).ln()).collect();
    (0..v.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(8), (i + 9).min(v.len()));
            let near: Vec<f64> = (a..b).filter(|j| *j != i).map(|j| logs[j]).collect();
            logs[i] - middle(&near)
        })
        .collect()
}

/// Ranks spread evenly from 0 to 1, so one giant hit can't make a pattern on its own.
fn ranks(y: &[f64]) -> Vec<f64> {
    let mut at: Vec<usize> = (0..y.len()).collect();
    at.sort_by(|a, b| y[*a].total_cmp(&y[*b]));
    let mut r = vec![0.0; y.len()];
    let mut i = 0;
    while i < at.len() {
        let mut j = i;
        while j + 1 < at.len() && y[at[j + 1]] == y[at[i]] {
            j += 1;
        }
        for k in i..=j {
            r[at[k]] = (i + j) as f64 / 2.0 / y.len() as f64;
        }
        i = j + 1;
    }
    r
}

const DULL: &[&str] = &["the", "and", "for", "you", "your", "with", "this", "that", "from", "was", "are", "but", "not", "have", "has", "what", "when", "why", "how", "who", "his", "her", "him", "she", "they", "them", "its", "shorts", "short", "video", "into", "out", "can", "will", "just", "all", "one", "get", "got", "did", "does", "about", "than", "then", "there", "were", "our"];

fn title_words(t: &str) -> HashSet<String> {
    t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 2 && !DULL.contains(w) && !w.chars().all(|c| c.is_ascii_digit())).map(String::from).collect()
}

fn length(s: f64) -> String {
    if s < 90.0 { format!("{} seconds", s.round()) } else { format!("{} minutes", (s / 60.0 * 10.0).round() / 10.0) }
}

type Habit = (String, String, String, Vec<Option<bool>>);

fn habits(v: &[Video]) -> Vec<Habit> {
    let all = |f: &dyn Fn(&Video) -> bool| v.iter().map(|x| Some(f(x))).collect::<Vec<_>>();
    let mut h: Vec<Habit> = Vec::new();
    let long: Vec<f64> = v.iter().map(|x| x.seconds).filter(|s| *s > 0.0).collect();
    if long.len() == v.len() {
        let m = middle(&long);
        // Shorts and long videos are different things, so when a channel makes both, compare those.
        let shorts = long.iter().filter(|s| **s <= 180.0).count();
        if shorts >= EACH_SIDE && long.len() - shorts >= EACH_SIDE {
            h.push(("shorts".into(), "Shorts of 3 minutes or less".into(), "long videos".into(), all(&|x| x.seconds <= 180.0)));
        } else {
            h.push(("short".into(), format!("Videos under {}", length(m)), "longer ones".into(), all(&|x| x.seconds < m)));
        }
    }
    let size = middle(&v.iter().map(|x| x.title.chars().count() as f64).collect::<Vec<_>>());
    h.push(("brief-title".into(), format!("Titles under {} characters", size.round()), "longer titles".into(), all(&|x| (x.title.chars().count() as f64) < size)));
    h.push(("question".into(), "Titles that ask a question".into(), "titles that don't".into(), all(&|x| x.title.contains(['?', '？', '؟']))));
    h.push(("number".into(), "Titles with a number in them".into(), "titles without one".into(), all(&|x| x.title.split('#').next().unwrap_or("").contains(|c: char| c.is_numeric()))));
    h.push(("tags".into(), "Titles with hashtags".into(), "titles without".into(), all(&|x| x.title.contains('#'))));
    h.push(("weekend".into(), "Videos posted on a weekend".into(), "weekday ones".into(), v.iter().map(|x| x.when.map(|w| w.0 >= 5)).collect()));
    h.push(("evening".into(), "Videos posted after 5 pm".into(), "earlier ones".into(), v.iter().map(|x| x.when.map(|w| w.1 >= 17)).collect()));
    let mut seen: HashMap<String, usize> = HashMap::new();
    let words: Vec<HashSet<String>> = v.iter().map(|x| title_words(&x.title)).collect();
    for w in words.iter().flatten() {
        *seen.entry(w.clone()).or_default() += 1;
    }
    let mut top: Vec<(String, usize)> = seen.into_iter().filter(|(_, n)| *n >= EACH_SIDE && v.len() - n >= EACH_SIDE).collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (w, _) in top.into_iter().take(WORDS) {
        h.push((format!("word-{w}"), format!("Titles with \"{w}\""), "the rest".into(), words.iter().map(|s| Some(s.contains(&w))).collect()));
    }
    h
}

/// `videos` must be settled ones only, in any order.
pub fn find(videos: &[Video]) -> Vec<Pattern> {
    if videos.len() < ENOUGH {
        return Vec::new();
    }
    let mut v = videos.to_vec();
    v.sort_by(|a, b| a.posted.total_cmp(&b.posted));
    let y = against_neighbours(&v);
    let mut rng = StdRng::seed_from_u64(7);
    let mut out: Vec<Pattern> = Vec::new();
    for (id, what, than, has) in habits(&v) {
        let known: Vec<(f64, bool)> = has.iter().zip(&y).filter_map(|(h, y)| h.map(|h| (*y, h))).collect();
        let (yes, no): (Vec<f64>, Vec<f64>) = (known.iter().filter(|k| k.1).map(|k| k.0).collect(), known.iter().filter(|k| !k.1).map(|k| k.0).collect());
        if yes.len() < EACH_SIDE || no.len() < EACH_SIDE || known.len() < ENOUGH {
            continue;
        }
        let mut r = ranks(&known.iter().map(|k| k.0).collect::<Vec<_>>());
        let total: f64 = r.iter().sum();
        let gap = |sum: f64| (sum / yes.len() as f64 - (total - sum) / no.len() as f64).abs();
        let real = gap(r.iter().zip(&known).filter(|(_, k)| k.1).map(|(r, _)| r).sum());
        let mut as_big = 0;
        for _ in 0..SHUFFLES {
            let (some, _) = r.partial_shuffle(&mut rng, yes.len());
            if gap(some.iter().sum()) >= real - 1e-12 {
                as_big += 1;
            }
        }
        let luck = (as_big + 1) as f64 / (SHUFFLES + 1) as f64;
        out.push(Pattern { id, what, than, times: (middle(&yes) - middle(&no)).exp(), with: yes.len(), without: no.len(), luck });
    }
    // Checking many habits gives luck many chances, so each has to clear a higher bar.
    out.sort_by(|a, b| a.luck.total_cmp(&b.luck));
    let (n, mut worst) = (out.len(), 0.0f64);
    for (i, p) in out.iter_mut().enumerate() {
        worst = worst.max((p.luck * (n - i) as f64).min(1.0));
        p.luck = worst;
    }
    out.retain(|p| p.luck <= LUCK && (p.times >= GAP || p.times <= 1.0 / GAP));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    fn channel(rng: &mut StdRng, n: usize) -> Vec<Video> {
        const W: &[&str] = &["engine", "turbo", "wheel", "brake", "race", "sound", "old", "fast"];
        (0..n)
            .map(|i| {
                let u: f64 = (0..6).map(|_| rng.gen_range(-1.0..1.0)).sum();
                let mut t: Vec<&str> = (0..rng.gen_range(3..8)).map(|_| W[rng.gen_range(0..W.len())]).collect();
                if rng.gen_bool(0.3) {
                    t.push("?");
                }
                if rng.gen_bool(0.3) {
                    t.push("5");
                }
                Video { title: t.join(" "), views: (6.0 + u).exp(), seconds: rng.gen_range(15.0..60.0), posted: i as f64 * 86400.0, when: Some((rng.gen_range(0..7), rng.gen_range(8..23))) }
            })
            .collect()
    }

    /// The test that matters: on channels where nothing matters, it should almost never speak up.
    #[test]
    fn stays_quiet_when_there_is_nothing_there() {
        let mut rng = StdRng::seed_from_u64(42);
        let wrong = (0..120).filter(|_| !find(&channel(&mut rng, 60)).is_empty()).count();
        assert!(wrong <= 12, "spoke up on {wrong} of 120 random channels");
    }

    /// Growth isn't a pattern, even when a habit changed halfway through.
    #[test]
    fn growing_is_not_mistaken_for_a_habit() {
        let mut rng = StdRng::seed_from_u64(9);
        let mut wrong = 0;
        for _ in 0..40 {
            let mut v = channel(&mut rng, 80);
            for (i, x) in v.iter_mut().enumerate() {
                x.views *= (i as f64 / 16.0).exp();
                x.title = x.title.replace('?', "") + if i > 40 { " ?" } else { "" };
            }
            wrong += find(&v).iter().any(|p| p.id == "question") as usize;
        }
        assert!(wrong <= 4, "blamed the titles {wrong} times in 40");
    }

    #[test]
    fn finds_a_real_one_and_gets_its_size_right() {
        let mut rng = StdRng::seed_from_u64(3);
        let (mut hits, mut sizes) = (0, Vec::new());
        for _ in 0..30 {
            let mut v = channel(&mut rng, 80);
            for x in v.iter_mut().filter(|x| x.title.contains('?')) {
                x.views *= 5.0;
            }
            if let Some(p) = find(&v).iter().find(|p| p.id == "question") {
                hits += 1;
                sizes.push(p.times);
            }
        }
        assert!(hits >= 24, "found it {hits} times in 30");
        let m = middle(&sizes);
        assert!((3.0..9.0).contains(&m), "said {m:.1} times, it was 5");
    }

    #[test]
    fn says_nothing_about_a_handful_of_videos() {
        let mut rng = StdRng::seed_from_u64(1);
        assert!(find(&channel(&mut rng, ENOUGH - 1)).is_empty());
        assert!(find(&[]).is_empty());
    }
}
