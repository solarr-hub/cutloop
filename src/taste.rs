//! The taste brain: learns which *moments* a channel owner likes, and how they like them trimmed.
//!
//! Every Good / Bad tap on a suggested moment is stored with the moment's measurements. The model
//! is refit from that full history each time, so changing or undoing a tap really does undo what
//! was learned — nothing drifts.
//!
//! Three things are learned per channel:
//! 1. **What** — a pairwise ranking model over measured signals (loudness, chat, replays, talking,
//!    cuts...) plus the words said. "Good beats Bad" pairs count most; a Bad moment also counts as
//!    weakly worse than its un-judged neighbours, so it learns even from someone who only taps Bad.
//! 2. **How long** — target clip length.
//! 3. **Where to cut** — extra lead-in before the peak and extra tail after it.
//!
//! With no feedback the model is exactly neutral: ranking equals the built-in signal score.

use crate::db;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

/// Measured signals of a moment, each roughly 0..1.
pub const FEATURES: &[&str] = &["energy", "loud", "sustained", "chat", "replay", "viewers", "hooks", "laughs", "talk", "cuts", "late_peak", "clear"];
const N: usize = FEATURES.len();

pub type Features = BTreeMap<String, f64>;

fn vec_of(f: &Features) -> [f64; N] {
    let mut v = [0.0; N];
    for (i, k) in FEATURES.iter().enumerate() {
        // Not measured (no talking, or judged before this existed) means no opinion, not "makes no sense".
        let missing = if *k == "clear" { crate::story::UNKNOWN } else { 0.0 };
        v[i] = f.get(*k).copied().filter(|x| x.is_finite()).unwrap_or(missing).clamp(0.0, 1.0);
    }
    v
}

/// Everything a person can say about a moment with one tap: `(id, label)`.
pub const REASONS: &[(&str, &str)] = &[
    ("not_funny", "Not funny"),
    ("nothing_happens", "Nothing happens"),
    ("too_long", "Too long"),
    ("too_short", "Too short"),
    ("started_late", "Started too late"),
    ("started_early", "Slow start"),
    ("cut_off", "Cut off the ending"),
    ("ends_late", "Drags at the end"),
    ("no_context", "Needs context"),
];

/// Reasons about trimming only: the moment itself may be fine, so they never count against it.
pub fn is_trim_reason(r: &str) -> bool {
    !matches!(r, "not_funny" | "nothing_happens")
}

pub fn is_reason(r: &str) -> bool {
    REASONS.iter().any(|(id, _)| *id == r)
}

static NOTE_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("too_long", r"\b(too|way too|kinda|a bit|little) long\b|\bshorter\b|\bshorten\b|goes on (too long|forever)|\btrim it down\b"),
        ("too_short", r"\btoo short\b|\blonger\b|\bnot long enough\b"),
        ("cut_off", r"cuts? (it |him |her |them |me )?off|\bcutoff\b|ends? (way )?(too )?(early|soon|abruptly)|miss(es|ed|ing)? the (punch ?line|ending|end|payoff|reaction)|before (the|he|she|it|they) (punch ?line|finish\w*|end\w*|payoff)|let it (play|finish|breathe at the end)"),
        ("started_late", r"start(s|ed)? (way |a bit |a little |kinda )?(too )?late|start(s|ed)? (it )?(sooner|earlier)|(start|begin)s? (it )?(sooner|earlier)|miss(es|ed|ing)? the (start|beginning|set ?up|first)|jumps? in (too )?late"),
        ("started_early", r"start(s|ed)? (way |a bit |a little |kinda )?(too )?(early|slow\w*)|start(s|ed)? (it )?later|slow (start|intro|beginning)|takes? (too|so) long to (start|get)"),
        ("ends_late", r"ends? (way )?(too )?late|drags?( on)? at the end|end it (sooner|earlier)|keeps going after"),
        ("no_context", r"\bcontext\b|no idea what('?s| is) (going on|happening)|don'?t (get|understand) (it|what)|makes? no sense|\bconfus\w+|needs? (a |the )?set ?up"),
        ("not_funny", r"(not|isn'?t|wasn'?t|ain'?t|aint|isnt|wasnt|never) (even |really |that |very )*funny|\bunfunny\b|\bcringe\w*|\bcorny\b|\blame\b|\bnot a? ?good (clip|moment|part)\b"),
        ("nothing_happens", r"nothing (is |really |even |ever )*(happen\w*|going on)|\bboring\b|\bdead air\b|\bpointless\b|wrong (moment|part|clip|spot)|\bwho cares\b|just (talking|walking|standing|sitting)"),
    ]
    .into_iter()
    .map(|(id, re)| (id, Regex::new(re).expect("note rule")))
    .collect()
});

/// Understand a typed complaint ("you cut off the punchline") as one or more [`REASONS`].
pub fn reasons_from_note(note: &str) -> Vec<String> {
    let t = note.to_lowercase().replace('\u{2019}', "'");
    let mut out: Vec<String> = NOTE_RULES.iter().filter(|(_, re)| re.is_match(&t)).map(|(id, _)| id.to_string()).collect();
    // "too long to start" is about the start, "not too long" is praise.
    if t.contains("not too long") || (out.iter().any(|r| r == "started_early") && Regex::new(r"long to (start|get)").is_ok_and(|r| r.is_match(&t))) {
        out.retain(|r| r != "too_long");
    }
    if t.contains("not too short") {
        out.retain(|r| r != "too_short");
    }
    out
}

/// One stored judgement of one suggested moment.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Judgement {
    pub vod_id: String,
    pub channel_slug: String,
    pub start: f64,
    pub end: f64,
    pub good: bool,
    pub reasons: Vec<String>,
    pub note: String,
    pub features: Features,
    pub text: String,
    pub created_at: f64,
    /// Lead-in / tail that had already been applied when this moment was suggested.
    #[serde(default)]
    pub trim: (f64, f64),
    /// Exact seconds the owner added before / after by hand, when they re-trimmed it themselves.
    #[serde(default)]
    pub fix: Option<(f64, f64)>,
}

impl Judgement {
    /// A Bad tap given only for trimming reasons says nothing against the moment itself.
    fn moment_label(&self) -> Option<bool> {
        if self.good {
            Some(true)
        } else if !self.reasons.is_empty() && self.reasons.iter().all(|r| is_trim_reason(r)) {
            None
        } else {
            Some(false)
        }
    }
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
}

/// What still holds of a hand-made trim when the same moment is judged again: a side that the new
/// reasons talk about is up to them.
pub fn keep_fix(fix: Option<(f64, f64)>, reasons: &[String]) -> Option<(f64, f64)> {
    let said = |which: &[&str]| reasons.iter().any(|r| which.contains(&r.as_str()));
    let (lead, tail) = fix?;
    let lead = if said(&["started_late", "started_early", "no_context"]) { 0.0 } else { lead };
    let tail = if said(&["cut_off", "ends_late"]) { 0.0 } else { tail };
    (lead != 0.0 || tail != 0.0).then_some((lead, tail))
}

/// An un-judged moment from a stream that has judgements (context for the ranking model).
#[derive(Debug, Clone, Default)]
pub struct Neighbour {
    pub vod_id: String,
    pub features: Features,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TasteModel {
    pub weights: [f64; N],
    pub words: HashMap<String, f64>,
    /// Learned clip length in seconds, once there is an opinion about it.
    pub target_len: Option<f64>,
    /// Extra seconds before the peak (negative = start closer to it).
    pub lead_sec: f64,
    /// Extra seconds after the peak (negative = end sooner).
    pub tail_sec: f64,
    /// How much more than usual a clip has to make sense on its own, 0..1.
    #[serde(default)]
    pub clarity: f64,
    pub good: usize,
    pub bad: usize,
    /// How many taps said "too long" or "too short".
    #[serde(default)]
    pub length_votes: u32,
    /// Good and Bad taps that say something about the moment itself, not only its trimming.
    #[serde(default)]
    pub moment_votes: (usize, usize),
}

static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "the and you that this for are was with but not have just what they your all can its get got out like yeah going gonna there here from him her his she them then than when where who why how did does dont im were been has had will would could should about because one now right okay really know think want see some into over back off too very much more even well him let"
        .split_whitespace()
        .collect()
});

/// A word without what an apostrophe glued to it: "that's" is "that" and "l'équipe" is "équipe".
/// "Don't" and "wasn't" are never about anything.
fn bare(w: &str) -> &str {
    let quote = |c: char| matches!(c, '\'' | '\u{2019}');
    match w.split_once(quote) {
        Some((head, "t")) if head.ends_with('n') => "",
        Some(_) => w.split(quote).rev().max_by_key(|p| p.chars().count()).unwrap_or(w),
        None => w,
    }
}

/// Distinct meaningful words of a transcript excerpt.
pub fn tokens(text: &str) -> HashSet<String> {
    text.split_whitespace()
        .map(|w| bare(&w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).to_string())
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(w.as_str()) && !w.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

#[derive(Default)]
struct Estimate {
    sum: f64,
    weight: f64,
    opinion: bool,
}

impl Estimate {
    fn add(&mut self, change: Option<f64>, shown: f64, good: bool, w: f64) {
        let w = match change {
            Some(_) => w,
            None if good => 0.25 * w,
            None => return,
        };
        self.opinion |= change.is_some();
        self.sum += w * (shown + change.unwrap_or(0.0));
        self.weight += w;
    }
    /// Pulled slightly toward zero, so one tap nudges and repeated taps commit.
    fn shrunk(&self) -> f64 {
        if self.opinion { self.sum / (self.weight + 0.35) } else { 0.0 }
    }
}

const L2: f64 = 0.06;
const STEPS: usize = 260;
const MAX_PAIRS: usize = 6000;
/// Taps before what was learned about moments counts for half. Until then it's mostly luck.
const HALF_TRUST: f64 = 15.0;
/// How many taps the length someone usually rates is worth, against what they say about it.
const USUAL_LEN: f64 = 1.0;

/// Learn a channel's taste from all of its judgements.
pub fn fit(js: &[Judgement], neighbours: &[Neighbour]) -> TasteModel {
    let mut m = TasteModel { good: js.iter().filter(|j| j.good).count(), bad: js.iter().filter(|j| !j.good).count(), ..Default::default() };
    let good: Vec<(&Judgement, [f64; N])> = js.iter().filter(|j| j.moment_label() == Some(true)).map(|j| (j, vec_of(&j.features))).collect();
    let bad: Vec<(&Judgement, [f64; N])> = js.iter().filter(|j| j.moment_label() == Some(false)).map(|j| (j, vec_of(&j.features))).collect();
    m.moment_votes = (good.len(), bad.len());
    let mut by_vod: HashMap<&str, Vec<[f64; N]>> = HashMap::new();
    for n in neighbours {
        by_vod.entry(&n.vod_id).or_default().push(vec_of(&n.features));
    }

    // (better, worse, weight): each judgement contributes a bounded total weight.
    let mut pairs: Vec<([f64; N], [f64; N], f64)> = Vec::new();
    if !good.is_empty() && !bad.is_empty() {
        let total = good.len() * bad.len();
        let stride = total.div_ceil(MAX_PAIRS).max(1);
        let w = (good.len() + bad.len()) as f64 / total.div_ceil(stride) as f64;
        for k in (0..total).step_by(stride) {
            pairs.push((good[k / bad.len()].1, bad[k % bad.len()].1, w));
        }
    }
    for (j, x) in &bad {
        if let Some(ns) = by_vod.get(j.vod_id.as_str()) {
            pairs.extend(ns.iter().map(|n| (*n, *x, 0.6 / ns.len() as f64)));
        }
    }
    for (j, x) in &good {
        if let Some(ns) = by_vod.get(j.vod_id.as_str()) {
            pairs.extend(ns.iter().map(|n| (*x, *n, 0.6 / ns.len() as f64)));
        }
    }
    if !pairs.is_empty() {
        // Convex pairwise logistic loss, plain gradient descent: small, deterministic, no RNG.
        let total_w: f64 = pairs.iter().map(|p| p.2).sum();
        // The fewer opinions there are, the more the prior ("no preference") holds.
        let l2 = L2 + 0.35 / (1.0 + total_w);
        for _ in 0..STEPS {
            let mut g = [0.0; N];
            for (a, b, w) in &pairs {
                let s: f64 = (0..N).map(|i| m.weights[i] * (a[i] - b[i])).sum();
                let e = w / (1.0 + s.exp()) / total_w;
                for i in 0..N {
                    g[i] += e * (a[i] - b[i]);
                }
            }
            for i in 0..N {
                m.weights[i] += 1.5 * (g[i] - l2 * m.weights[i] * 0.2);
            }
        }
    }

    // How often each word was said in Good and in Bad moments, and in which streams.
    let mut said: HashMap<String, (f64, f64, HashSet<&str>)> = HashMap::new();
    for (j, _) in good.iter().chain(&bad) {
        for t in tokens(&j.text) {
            let c = said.entry(t).or_default();
            *(if j.good { &mut c.0 } else { &mut c.1 }) += 1.0;
            c.2.insert(&j.vod_id);
        }
    }
    let (ng, nb) = (good.len() as f64, bad.len() as f64);
    if ng > 0.0 && nb > 0.0 {
        for (t, (g, b, vods)) in said {
            // A word from one stream is about that stream, and twice is a coincidence.
            if g + b >= 3.0 && vods.len() >= 2 {
                let w = ((g + 0.5) / (ng + 1.0)).ln() - ((b + 0.5) / (nb + 1.0)).ln();
                let w = w.clamp(-2.0, 2.0) * (g + b) / (g + b + 3.0);
                if w.abs() > 0.15 {
                    m.words.insert(t, w);
                }
            }
        }
    }

    // Trimming. Each opinion is an estimate of the *right* trim given what was shown at the time,
    // so ten complaints about one batch agree with each other instead of adding up. Newer opinions
    // weigh more, and a plain Good gently confirms the trim it was shown with.
    let mut lead = Estimate::default();
    let mut tail = Estimate::default();
    let mut len = Estimate::default();
    // Never longer than what was called too long, or shorter than what was called too short. Where
    // two of those disagree, the newer one holds.
    let (mut longest, mut shortest) = (180.0f64, 8.0f64);
    for (age, j) in js.iter().rev().enumerate() {
        let has = |r: &str| j.reasons.iter().any(|x| x == r);
        let w = 0.95f64.powi(age.min(60) as i32);
        let step = |up: f64, down: f64| (up != 0.0 || down != 0.0).then_some(up - down);
        let on = |r: &str, sec: f64| if has(r) { sec } else { 0.0 };
        let want_lead = j.fix.map(|f| f.0).filter(|x| x.abs() >= 1.0).or(step(on("started_late", 4.0).max(on("no_context", 6.0)), on("started_early", 4.0)));
        let want_tail = j.fix.map(|f| f.1).filter(|x| x.abs() >= 1.0).or(step(on("cut_off", 5.0), on("ends_late", 4.0)));
        lead.add(want_lead, j.trim.0, j.good, w);
        tail.add(want_tail, j.trim.1, j.good, w);
        let d = j.duration();
        if d > 0.0 {
            let want = if has("too_long") { Some(-0.35 * d) } else if has("too_short") { Some(0.5 * d) } else { None };
            len.add(want, d, j.good, w);
            m.length_votes += u32::from(want.is_some());
            if has("too_long") && d >= shortest {
                longest = longest.min(d);
            } else if has("too_short") && d <= longest {
                shortest = shortest.max(d);
            }
        }
    }
    m.lead_sec = lead.shrunk().clamp(-8.0, 15.0);
    m.tail_sec = tail.shrunk().clamp(-8.0, 15.0);
    let lost = js.iter().filter(|j| j.reasons.iter().any(|r| r == "no_context")).count() as f64;
    m.clarity = (lost * 0.3).min(1.0);
    // One complaint is about one clip, so it's weighed against the lengths this person usually rates.
    let rated: Vec<f64> = js.iter().map(Judgement::duration).filter(|d| *d > 0.0).collect();
    let usual = rated.iter().sum::<f64>() / rated.len().max(1) as f64;
    m.target_len = len.opinion.then(|| ((len.sum + USUAL_LEN * usual) / (len.weight + USUAL_LEN)).clamp(shortest, longest));
    m
}

impl TasteModel {
    pub fn is_neutral(&self) -> bool {
        self.good + self.bad == 0
    }

    /// Preference for a moment relative to this stream's average moment (0 = no opinion).
    pub fn preference(&self, f: &Features, mean: &[f64; N], text: &str) -> f64 {
        let x = vec_of(f);
        let signal: f64 = (0..N).map(|i| self.weights[i] * (x[i] - mean[i])).sum();
        let mut w: Vec<f64> = if self.words.is_empty() { Vec::new() } else { tokens(text).iter().filter_map(|t| self.words.get(t)).copied().collect() };
        w.sort_by(|a, b| b.abs().total_cmp(&a.abs()));
        let spoken = w.iter().take(6).sum::<f64>().clamp(-1.5, 1.5) * 0.5;
        let n = (self.moment_votes.0 + self.moment_votes.1) as f64;
        (signal * 1.6 + spoken).clamp(-3.0, 3.0) * n / (n + HALF_TRUST)
    }

    pub fn mean_of<'a>(it: impl Iterator<Item = &'a Features>) -> [f64; N] {
        let (mut m, mut n) = ([0.0; N], 0.0);
        for f in it {
            let v = vec_of(f);
            for i in 0..N {
                m[i] += v[i];
            }
            n += 1.0;
        }
        m.map(|x| x / f64::max(n, 1.0))
    }

    /// What it has learned, in plain words, strongest first.
    pub fn explain(&self) -> Vec<Value> {
        // A few taps move the ranking a little, but with this many signals luck alone looks like a taste.
        let (good, bad) = self.moment_votes;
        let sure = good + bad >= 12 && good.min(bad) >= 4;
        let mut out: Vec<(f64, Value)> = Vec::new();
        for (i, k) in FEATURES.iter().enumerate() {
            let w = self.weights[i];
            if !sure || w.abs() < 0.25 {
                continue;
            }
            let (more, less) = match *k {
                "energy" => ("You like the big, obvious moments", "You skip some of the big, obvious moments"),
                "loud" => ("You like sudden loud reactions", "Loud on its own isn't enough for you"),
                "sustained" => ("You like moments that stay loud", "You skip long stretches of noise"),
                "chat" => ("You like it when chat goes wild", "Chat going wild doesn't sell you"),
                "viewers" => ("You like what viewers clip", "What viewers clip isn't your thing"),
                "replay" => ("You like the parts viewers replay", "Most-replayed parts aren't your thing"),
                "hooks" => ("You like big lines like \u{201c}no way\u{201d}", "Hype lines don't win you over"),
                "laughs" => ("You like moments with laughing", "Laughing alone isn't enough for you"),
                "talk" => ("You like moments with lots of talking", "You like less talking"),
                "clear" => ("You like clips that make sense on their own", "You don't mind jumping in halfway"),
                "cuts" => ("You like fast scene changes", "You like steadier shots"),
                _ => ("You like a build-up before the peak", "You like it to hit right away"),
            };
            out.push((w.abs(), json!({"kind": "moment", "text": if w > 0.0 { more } else { less }, "strength": (w.abs() / 2.0).min(1.0)})));
        }
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.truncate(5);
        let mut v: Vec<Value> = out.into_iter().map(|x| x.1).collect();
        for (like, label) in [(true, "Words you go for"), (false, "Words you skip")] {
            let mut w: Vec<(&String, f64)> = self.words.iter().filter(|(_, x)| (**x > 0.0) == like && x.abs() >= 0.4).map(|(k, x)| (k, x.abs())).collect();
            w.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
            if sure && !w.is_empty() {
                v.push(json!({"kind": "words", "text": format!("{label}: {}", w.iter().take(5).map(|x| x.0.as_str()).collect::<Vec<_>>().join(", "))}));
            }
        }
        if v.is_empty() && good + bad > 0 {
            v.push(json!({"kind": "unsure", "text": format!("No clear pattern yet in what you like. Counted so far: {good} good, {bad} bad")}));
        }
        if let Some(t) = self.target_len.filter(|_| self.length_votes >= 3) {
            v.push(json!({"kind": "trim", "text": format!("Clips should run about {t:.0} seconds")}));
        }
        if self.lead_sec.abs() >= 1.0 {
            v.push(json!({"kind": "trim", "text": if self.lead_sec > 0.0 { format!("Start {} earlier", secs(self.lead_sec)) } else { format!("Start {} later", secs(self.lead_sec)) }}));
        }
        if self.tail_sec.abs() >= 1.0 {
            v.push(json!({"kind": "trim", "text": if self.tail_sec > 0.0 { format!("Let the ending play {} longer", secs(self.tail_sec)) } else { format!("End {} sooner", secs(self.tail_sec)) }}));
        }
        if self.clarity > 0.5 {
            v.push(json!({"kind": "moment", "text": "Clips have to make sense on their own"}));
        }
        v
    }
}

fn secs(t: f64) -> String {
    let n = t.abs().round();
    format!("{n:.0} second{}", if n == 1.0 { "" } else { "s" })
}

/// Load a channel's model, refit from its full judgement history.
pub fn load(channel: &str) -> TasteModel {
    let js = db::list_judgements(channel);
    if js.is_empty() {
        return TasteModel::default();
    }
    let vods: HashSet<&str> = js.iter().map(|j| j.vod_id.as_str()).collect();
    let mut neighbours = Vec::new();
    for id in vods {
        let Some(vod) = db::get_vod(id) else { continue };
        for c in vod.candidates.as_array().into_iter().flatten() {
            let (s, e) = (c["start"].as_f64().unwrap_or(0.0), c["end"].as_f64().unwrap_or(0.0));
            if js.iter().any(|j| j.vod_id == id && same_moment((j.start, j.end), (s, e))) {
                continue;
            }
            if let Ok(f) = serde_json::from_value::<Features>(c["features"].clone())
                && !f.is_empty()
            {
                neighbours.push(Neighbour { vod_id: id.to_string(), features: f });
            }
        }
    }
    fit(&js, &neighbours)
}

/// Do two windows show the same moment (half of the shorter one overlaps)?
pub fn same_moment(a: (f64, f64), b: (f64, f64)) -> bool {
    let o = (a.1.min(b.1) - a.0.max(b.0)).max(0.0);
    o >= 0.5 * (a.1 - a.0).min(b.1 - b.0).max(0.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(pairs: &[(&str, f64)]) -> Features {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }
    fn j(good: bool, feats: &[(&str, f64)], reasons: &[&str], text: &str) -> Judgement {
        Judgement { vod_id: "V".into(), start: 100.0, end: 140.0, good, features: f(feats), reasons: reasons.iter().map(|s| s.to_string()).collect(), text: text.into(), ..Default::default() }
    }

    #[test]
    fn clipper_talk_is_understood() {
        for (note, want) in [
            ("this is way too long", "too_long"),
            ("it started too late", "started_late"),
            ("that wasn't funny", "not_funny"),
            ("wrong moment", "nothing_happens"),
            ("you cut off the punchline", "cut_off"),
            ("the clip ends too early", "cut_off"),
            ("needs more context before the joke", "no_context"),
            ("nothing happens in this one", "nothing_happens"),
            ("takes too long to start", "started_early"),
            ("start it earlier", "started_late"),
            ("it\u{2019}s not even funny bro", "not_funny"),
            ("make it longer", "too_short"),
            ("he's just talking", "nothing_happens"),
        ] {
            assert!(reasons_from_note(note).iter().any(|r| r == want), "{note:?} -> {:?}, wanted {want}", reasons_from_note(note));
        }
        assert!(!reasons_from_note("takes too long to start").iter().any(|r| r == "too_long"));
        assert!(reasons_from_note("love this one").is_empty());
        assert!(REASONS.iter().all(|(id, _)| is_reason(id)));
    }

    #[test]
    fn neutral_without_feedback() {
        let m = fit(&[], &[]);
        assert!(m.is_neutral());
        assert_eq!(m.preference(&f(&[("loud", 1.0)]), &[0.0; N], "anything"), 0.0);
        assert!(m.explain().is_empty());
    }

    #[test]
    fn learns_which_signal_matters() {
        let js: Vec<Judgement> = (0..6).flat_map(|_| [j(true, &[("chat", 0.9), ("loud", 0.2)], &[], ""), j(false, &[("chat", 0.1), ("loud", 0.9)], &["not_funny"], "")]).collect();
        let m = fit(&js, &[]);
        let mean = [0.0; N];
        assert!(m.preference(&f(&[("chat", 0.9)]), &mean, "") > m.preference(&f(&[("loud", 0.9)]), &mean, "") + 0.5);
        assert!(m.explain().iter().any(|e| e["text"].as_str().unwrap().contains("chat goes wild")));
    }

    #[test]
    fn learns_from_bad_taps_alone() {
        let ns = vec![Neighbour { vod_id: "V".into(), features: f(&[("loud", 0.2), ("talk", 0.8)]) }; 5];
        let m = fit(&[j(false, &[("loud", 1.0)], &[], ""), j(false, &[("loud", 0.9)], &[], "")], &ns);
        assert!(m.weights[1] < -0.05, "loud should lose appeal: {:?}", m.weights);
    }

    #[test]
    fn trim_complaints_change_the_cut_not_the_moment() {
        let m = fit(&[j(false, &[("loud", 1.0)], &["too_long", "cut_off"], "")], &[Neighbour { vod_id: "V".into(), features: f(&[("loud", 0.0)]) }]);
        assert_eq!(m.weights, [0.0; N]);
        assert_eq!(m.length_votes, 1);
        assert!((m.target_len.unwrap() - 33.0).abs() < 0.01, "halfway to the 26 they'd get if every clip were like this one");
        assert!((m.tail_sec - 5.0 / 1.35).abs() < 1e-9);
    }

    #[test]
    fn trim_converges_instead_of_running_away() {
        let mut first = j(false, &[], &["started_late"], "");
        let mut again = first.clone();
        again.trim = (3.0, 0.0);
        let one = fit(&[first.clone()], &[]).lead_sec;
        let two = fit(&[first.clone(), again], &[]).lead_sec;
        assert!(two > one && two < 7.0, "{one} -> {two}");
        first.fix = Some((9.0, 0.0));
        assert!(fit(&[first], &[]).lead_sec > one, "a hand-made trim is followed exactly");
    }

    #[test]
    fn a_hand_made_trim_outlives_later_opinions() {
        let r = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(keep_fix(Some((3.0, -2.0)), &[]), Some((3.0, -2.0)));
        assert_eq!(keep_fix(Some((3.0, -2.0)), &r(&["cut_off", "not_funny"])), Some((3.0, 0.0)));
        assert_eq!(keep_fix(Some((3.0, 0.0)), &r(&["started_early"])), None);
        assert_eq!(keep_fix(None, &[]), None);
    }

    #[test]
    fn learns_words_and_stays_bounded() {
        let mut js = Vec::new();
        for i in 0..40 {
            js.push(j(true, &[("loud", 0.5)], &["started_late"], "he hit the clutch shot"));
            js.push(j(false, &[("loud", 0.5)], &["nothing_happens"], "checking discord settings"));
            js.iter_mut().rev().take(2).for_each(|j| j.vod_id = format!("V{}", i % 3));
        }
        let m = fit(&js, &[]);
        assert!(m.words["clutch"] > 0.4 && m.words["discord"] < -0.4);
        assert!(m.preference(&f(&[]), &[0.0; N], "what a clutch") > 0.0);
        assert!((3.0..=4.0).contains(&m.lead_sec), "forty identical complaints about one batch mean one fix: {}", m.lead_sec);
        assert!(m.weights.iter().all(|w| w.is_finite()));
    }

    /// Repeatable "random" numbers, 0..1.
    fn dice(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn one_tap_nudges_and_thirty_commit() {
        let mean = [0.0; N];
        let ns = vec![Neighbour { vod_id: "V".into(), features: f(&[("talk", 0.8)]) }; 9];
        let one = fit(&[j(false, &[("cuts", 1.0), ("late_peak", 1.0)], &[], "")], &ns);
        let p = one.preference(&f(&[("cuts", 1.0), ("late_peak", 1.0)]), &mean, "");
        assert!(p < 0.0 && p > -0.3, "one Bad: {p}");
        let js: Vec<Judgement> = (0..15).flat_map(|_| [j(true, &[("talk", 0.9), ("cuts", 0.1)], &[], ""), j(false, &[("talk", 0.1), ("cuts", 0.9)], &[], "")]).collect();
        let many = fit(&js, &ns);
        assert!(many.preference(&f(&[("talk", 0.9)]), &mean, "") > 1.0, "thirty that agree");
        // Taps about the cut say nothing about how well the moments are known.
        assert_eq!(fit(&[j(false, &[], &["cut_off"], "")], &ns).moment_votes, (0, 0));
    }

    #[test]
    fn coin_flips_do_not_reorder_the_wall() {
        // Best to worst of ten guesses, after one tap that meant nothing.
        for seed in 1..40 {
            let mut d = dice(seed);
            let mut any = || FEATURES.iter().map(|k| (k.to_string(), d())).collect::<Features>();
            let ns: Vec<Neighbour> = (0..9).map(|_| Neighbour { vod_id: "V".into(), features: any() }).collect();
            let m = fit(&[Judgement { features: any(), ..j(seed % 2 == 0, &[], &[], "") }], &ns);
            let new: Vec<Features> = (0..10).map(|_| any()).collect();
            let mean = TasteModel::mean_of(new.iter());
            let p: Vec<f64> = new.iter().map(|x| m.preference(x, &mean, "")).collect();
            let spread = p.iter().copied().fold(f64::MIN, f64::max) - p.iter().copied().fold(f64::MAX, f64::min);
            assert!(spread.exp() < 1.5, "seed {seed}: {:.2} times apart", spread.exp());
        }
    }

    #[test]
    fn one_too_long_is_about_one_clip() {
        let rated = |sec: f64, why: &[&str]| Judgement { start: 100.0, end: 100.0 + sec, ..j(why.is_empty(), &[], why, "") };
        let len = |js: &[Judgement]| fit(js, &[]).target_len;
        let one = len(&[rated(20.0, &["too_long"])]).unwrap();
        assert!((15.0..20.0).contains(&one), "shorter, but not by everything they said: {one}");
        // They usually like longer ones, so it stays close, but what they complained about never grows.
        let mut js: Vec<Judgement> = (0..6).map(|_| rated(40.0, &[])).collect();
        js.push(rated(20.0, &["too_long"]));
        let m = fit(&js, &[]);
        assert_eq!(m.target_len, Some(20.0));
        assert_eq!(m.length_votes, 1);
        assert!(!m.explain().iter().any(|l| l["text"].as_str().unwrap().contains("should run")), "one tap isn't a rule: {:?}", m.explain());
        assert_eq!(len(&[rated(40.0, &[]), rated(40.0, &[]), rated(20.0, &["too_short"])]).map(|t| t >= 20.0), Some(true));
        // Saying it again and again gets there.
        let eight = fit(&vec![rated(20.0, &["too_long"]); 8], &[]);
        assert!(eight.target_len.unwrap() < 15.0);
        assert!(eight.explain().iter().any(|l| l["text"].as_str().unwrap().contains("should run")));
        // The newer of two that disagree holds.
        assert!(len(&[rated(20.0, &["too_long"]), rated(30.0, &["too_short"])]).unwrap() >= 30.0);
    }

    #[test]
    fn filler_never_becomes_taste() {
        assert!(tokens("that's he's you're they\u{2019}re \"don't\" wasn't can't it'll let's we've").is_empty());
        assert_eq!(tokens("L'équipe streamer's 'clutch'"), ["équipe", "streamer", "clutch"].map(String::from).into());
        let tap = |good: bool, vod: &str, text: &str| Judgement { vod_id: vod.into(), ..j(good, &[], &[], text) };
        let bads = |n: usize| (0..n).map(|_| tap(false, "C", "nothing")).collect::<Vec<_>>();
        let words = |goods: &[(&str, &str)]| fit(&goods.iter().map(|(v, t)| tap(true, v, t)).chain(bads(3)).collect::<Vec<_>>(), &[]).words;
        assert!(words(&[("A", "golazo"), ("A", "golazo"), ("A", "golazo")]).is_empty(), "one stream is about that stream");
        assert!(words(&[("A", "golazo"), ("B", "golazo"), ("B", "otra")]).is_empty(), "twice is a coincidence");
        assert!(words(&[("A", "golazo"), ("B", "golazo"), ("B", "golazo")])["golazo"] > 0.4);
    }

    #[test]
    fn a_few_taps_are_not_announced_as_a_taste() {
        let js = |n: usize, bad: usize| (0..n).map(|i| if i < bad { j(false, &[("loud", 0.9)], &[], "") } else { j(true, &[("chat", 0.9)], &[], "") }).collect::<Vec<_>>();
        let said = |n: usize, bad: usize| fit(&js(n, bad), &[]).explain().iter().map(|l| l["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        for (n, bad) in [(5, 2), (11, 5), (20, 3)] {
            assert_eq!(said(n, bad), [format!("No clear pattern yet in what you like. Counted so far: {} good, {bad} bad", n - bad)]);
        }
        assert!(said(12, 4).iter().any(|l| l.contains("chat goes wild")), "{:?}", said(12, 4));
    }
}
