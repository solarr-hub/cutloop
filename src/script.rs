//! Edit a clip by editing its words, and find a moment by what was said.
//!
//! Crossing words out cuts them from the video. Fixing a word only changes the caption, and a fix
//! can be kept so the same name comes out right next time.

use crate::captions::{self, CaptionStyle, Segment, Word, is_profane, normalize_token};
use crate::{db, harvester, jobs, story, vault};
use axum::extract::{Path as AxPath, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// One caption fixed by hand. `at` is where the word starts in the stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fix {
    pub at: f64,
    pub text: String,
}

/// What was done to a clip's words. Times are in the stream, so re-trimming keeps them right.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Edits {
    pub fix: Vec<Fix>,
    pub cut: Vec<(f64, f64)>,
    /// Words that are always misheard: how it comes out, and how it's spelled.
    pub spell: BTreeMap<String, String>,
    /// Heard words that sound like swearing and aren't. Fixing the spelling doesn't clear a word,
    /// because that only says how it should look.
    pub no_bleep: Vec<String>,
}

impl Edits {
    pub fn of(plan: &Value) -> Self {
        let mut e: Edits = serde_json::from_value(plan["words"].clone()).unwrap_or_default();
        e.cut.retain(|(a, b)| a.is_finite() && b.is_finite() && b > a);
        e
    }

    /// What each word should say, in the same order. A hidden word is empty.
    /// This needs every word at once: a fix belongs to the nearest one, not to all that are close.
    fn texts(&self, words: &[Word]) -> Vec<String> {
        let mut out: Vec<String> = words.iter().map(|w| self.spell.get(&normalize_token(&w.text)).map_or_else(|| w.text.clone(), |s| keep_ending(&w.text, s))).collect();
        for f in &self.fix {
            let off = |i: usize| (words[i].start - f.at).abs();
            // Listening again can move a word by a hair.
            if let Some(i) = (0..words.len()).filter(|i| off(*i) < 0.25).min_by(|a, b| off(*a).total_cmp(&off(*b))) {
                out[i] = f.text.clone();
            }
        }
        out
    }

    /// Does this word get a bleep? Somebody saying "don't" about what was heard settles it, however
    /// the caption spells it.
    fn bleeped(&self, heard: &str, shown: &str, style: &CaptionStyle) -> bool {
        style.censor && !self.no_bleep.iter().any(|w| bleep_key(w) == bleep_key(heard)) && (is_profane(heard, style) || is_profane(shown, style))
    }

    /// Swearing as somebody chose it for this clip.
    pub fn allow(&self, style: &mut CaptionStyle) {
        style.profanity_allow.extend(self.no_bleep.iter().map(|w| bleep_key(w)));
    }

    /// Where the finished clip has to be bleeped. This goes by what was heard, so hiding or
    /// rewriting a swear word on screen doesn't let it through in the sound.
    pub fn bleeps(&self, heard: &[Word], segments: &[Segment], style: &CaptionStyle) -> Vec<(f64, f64)> {
        let bad: Vec<Word> = heard
            .iter()
            .zip(self.texts(heard))
            .filter(|(w, shown)| self.bleeped(&w.text, shown, style))
            // The listener can give a word no time at all, and nobody swears faster than this.
            .map(|(w, shown)| Word { end: w.end.max(w.start + 0.2), text: if is_profane(&w.text, style) { w.text.clone() } else { shown }, ..w.clone() })
            .collect();
        captions::censor_intervals(&captions::audible_on_timeline(&bad, segments), style)
    }

    /// The words as they should be shown.
    pub fn respell(&self, words: &[Word]) -> Vec<Word> {
        words.iter().zip(self.texts(words)).filter(|(_, text)| !text.trim().is_empty()).map(|(w, text)| Word { text, ..w.clone() }).collect()
    }
}

/// How a word is written down as not to be bleeped. A word that's all stars has no letters to go by.
fn bleep_key(w: &str) -> String {
    let t = normalize_token(w);
    if t.is_empty() { w.trim().to_lowercase() } else { t }
}

/// Keep the full stop when only the name was wrong.
fn keep_ending(old: &str, new: &str) -> String {
    let end = old.trim_end().len() - old.trim_end().trim_end_matches(['.', ',', '!', '?']).len();
    format!("{}{}", new.trim(), &old.trim_end()[old.trim_end().len() - end..])
}

/// Take stretches out of the kept pieces of a cut. Everything is relative to the cut's start.
pub fn without(pieces: Vec<(f64, f64)>, gone: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut left = pieces;
    for &(a, b) in gone {
        left = left.into_iter().flat_map(|(s, e)| if b <= s || a >= e { [(s, e), (0.0, 0.0)] } else { [(s, a.max(s)), (b.min(e), e)] }).filter(|(s, e)| e - s >= 0.08).collect();
    }
    left
}

const HESITATIONS: &[&str] = &["um", "umm", "uh", "uhh", "uhm", "er", "erm", "hmm", "hm", "mm", "mmm", "mhm"];

pub fn is_hesitation(w: &str) -> bool {
    HESITATIONS.contains(&normalize_token(w).as_str())
}

/// Where to cut for crossed-out words. Neighbours go together, and half of each pause around
/// them goes too, so there's no hole and no clipped breath.
fn cuts_for(words: &[Word], crossed: &[bool]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if !crossed[i] {
            i += 1;
            continue;
        }
        let from = i;
        while i < words.len() && crossed[i] {
            i += 1;
        }
        let before = if from == 0 { 0.4 } else { (words[from].start - words[from - 1].end).max(0.0) };
        let after = words.get(i).map_or(0.4, |n| (n.start - words[i - 1].end).max(0.0));
        let r = |v: f64| (v * 1000.0).round() / 1000.0;
        out.push((r((words[from].start - (before / 2.0).min(0.2)).max(0.0)), r(words[i - 1].end + (after / 2.0).min(0.2))));
    }
    out
}

fn fail(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": m.into()}))).into_response()
}

fn span(plan: &Value) -> Option<(f64, f64)> {
    let cuts = plan["cuts"].as_array()?;
    let a = cuts.iter().filter_map(|c| c["start"].as_f64()).fold(f64::MAX, f64::min);
    let b = cuts.iter().filter_map(|c| c["end"].as_f64()).fold(0.0, f64::max);
    (b > a).then_some((a, b))
}

/// The words of a clip on the stream's clock, and the language they're in.
async fn heard(clip: &db::ClipRecord) -> Result<(Vec<Word>, String), String> {
    let (a, b) = span(&clip.plan).ok_or("This clip has no words to edit.")?;
    if !Path::new(&clip.source_path).is_file() {
        return Err("The stream's video was deleted, so this clip can't be changed.".into());
    }
    if !captions::stt_configured() {
        return Err("Nothing on this computer can listen to speech yet. Install the listener first.".into());
    }
    let t = captions::transcribe_part(Path::new(&clip.source_path), a, b).await.map_err(|e| {
        tracing::warn!(clip = %clip.id, error = %e, "could not listen to a clip");
        "Couldn't hear the words just now. Is the listener running?".to_string()
    })?;
    // The same rule the captions use, so what's listed is what's on screen. The pause after a word
    // still belongs to it, so crossing it out takes both.
    let whole = [Segment { src_start: a, src_end: b, speed: 1.0 }];
    let shown = |w: &Word| !captions::map_words_to_timeline(&captions::without_tails(vec![w.clone()]), &whole).is_empty();
    let words = t.words.into_iter().filter(shown).map(|w| Word { start: w.start.max(a), end: w.end.min(b), text: w.text }).collect();
    Ok((words, captions::language_code(&t.language).unwrap_or_default().into()))
}

async fn api_words(AxPath(id): AxPath<String>) -> Response {
    let Some(clip) = db::get_clip(&id) else { return fail(StatusCode::NOT_FOUND, "That clip is gone.") };
    let (words, language) = match heard(&clip).await {
        Ok(w) => w,
        Err(e) => return fail(StatusCode::CONFLICT, e),
    };
    let edits = Edits::of(&clip.plan);
    let mut style = CaptionStyle::from_value(&clip.plan["captions"]);
    style.language = language;
    edits.allow(&mut style);
    let list: Vec<Value> = words
        .iter()
        .zip(edits.texts(&words))
        .map(|(w, now)| {
            let mid = (w.start + w.end) / 2.0;
            let bleep = edits.bleeped(&w.text, &now, &style);
            json!({"bleep": bleep, "at": w.start, "end": w.end, "heard": w.text, "text": now, "cut": edits.cut.iter().any(|(a, b)| mid >= *a && mid < *b), "um": is_hesitation(&w.text)})
        })
        .collect();
    let start = span(&clip.plan).map_or(0.0, |s| s.0);
    Json(json!({"ok": true, "words": list, "no_bleep": edits.no_bleep, "start": start, "source": clip.plan["source_vod"]["vod_id"]})).into_response()
}

#[derive(Deserialize)]
struct WordsReq {
    /// Every word's text, in the order they were listed.
    words: Vec<String>,
    /// Which of them are crossed out.
    crossed: Vec<usize>,
    /// Remember new spellings for this channel's next clips.
    #[serde(default)]
    always: bool,
    /// Heard words to leave in the sound. Left out means no change.
    no_bleep: Option<Vec<String>>,
}

async fn api_edit(AxPath(id): AxPath<String>, Json(b): Json<WordsReq>) -> Response {
    let Some(clip) = db::get_clip(&id) else { return fail(StatusCode::NOT_FOUND, "That clip is gone.") };
    let (words, _) = match heard(&clip).await {
        Ok(w) => w,
        Err(e) => return fail(StatusCode::CONFLICT, e),
    };
    if b.words.len() != words.len() || b.crossed.iter().any(|i| *i >= words.len()) {
        return fail(StatusCode::CONFLICT, "This clip changed since you opened it. Open its words again.");
    }
    let mut crossed = vec![false; words.len()];
    for i in &b.crossed {
        crossed[*i] = true;
    }
    if !words.is_empty() && crossed.iter().all(|c| *c) {
        return fail(StatusCode::BAD_REQUEST, "That crosses out the whole clip. Leave something in.");
    }
    let old = Edits::of(&clip.plan);
    let mut no_bleep = old.no_bleep.clone();
    if let Some(asked) = &b.no_bleep {
        // Only words from this clip.
        let said: Vec<String> = words.iter().map(|w| bleep_key(&w.text)).collect();
        no_bleep = asked.iter().map(|w| bleep_key(w)).filter(|w| !w.is_empty() && said.contains(w)).collect();
        no_bleep.sort();
        no_bleep.dedup();
    }
    let mut new = Edits { spell: old.spell.clone(), cut: cuts_for(&words, &crossed), fix: Vec::new(), no_bleep };
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for (w, typed) in words.iter().zip(&b.words) {
        let typed: String = typed.trim().chars().take(80).collect();
        let usual = Edits { spell: old.spell.clone(), ..Default::default() }.respell(std::slice::from_ref(w)).pop().map(|w| w.text).unwrap_or_default();
        if typed != usual {
            let (from, to) = (normalize_token(&w.text), typed.trim_end_matches(['.', ',', '!', '?']).to_string());
            if b.always && !from.is_empty() && !to.is_empty() && normalize_token(&typed) != from {
                names.insert(from, to);
            }
            new.fix.push(Fix { at: w.start, text: typed });
        }
    }
    if new == old {
        return fail(StatusCode::BAD_REQUEST, "Nothing is changed yet.");
    }
    if !names.is_empty() {
        let mut p = vault::load_channel_profile(&clip.channel_slug);
        if !p["spelling"].is_object() {
            p["spelling"] = json!({});
        }
        for (k, v) in &names {
            p["spelling"][k] = json!(v);
        }
        if let Err(e) = vault::save_channel_profile(&clip.channel_slug, &p) {
            return fail(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    let note = if new.cut != old.cut { "words cut" } else if new.fix != old.fix { "words fixed" } else { "bleeps changed" };
    match jobs::enqueue("manual_edit", &clip.channel_slug, &clip.id, json!({"clip_id": clip.id, "words": new, "note": note})).await {
        Ok(j) => Json(json!({"ok": true, "job_id": j.id, "remembered": names.len()})).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct RestoreReq {
    version: i64,
}

/// Go back to an older version. It's added on top, so going back can be undone too.
async fn api_restore(AxPath(id): AxPath<String>, Json(b): Json<RestoreReq>) -> Response {
    let Some(clip) = db::get_clip(&id) else { return fail(StatusCode::NOT_FOUND, "That clip is gone.") };
    let Some(old) = db::get_version(&id, b.version).filter(|v| Path::new(&v.export_path).is_file()) else {
        return fail(StatusCode::NOT_FOUND, "That version's video was cleaned up.");
    };
    if old.version == clip.version {
        return fail(StatusCode::BAD_REQUEST, "That's the version you have now.");
    }
    let busy = db::list_jobs(200).into_iter().any(|j| matches!(j.status.as_str(), "queued" | "running") && j.clip_id == id);
    if busy {
        return fail(StatusCode::CONFLICT, "This clip is being changed right now. Try again in a moment.");
    }
    let made = tokio::task::spawn_blocking(move || {
        let version = clip.version + 1;
        let out = crate::learning::export_path(&clip.channel_slug, &clip.id, version);
        if std::fs::hard_link(&old.export_path, &out).is_err() {
            std::fs::copy(&old.export_path, &out).map_err(|e| e.to_string())?;
        }
        let saved = db::upsert_clip(&db::ClipRecord { status: "pending".into(), version, export_path: out.to_string_lossy().to_string(), plan: old.plan, probes: old.probes, vl_report: old.vl_report, updated_at: 0.0, ..clip })?;
        db::record_version(&saved, &format!("back to version {}", old.version), "human-gold")?;
        Ok::<_, String>(saved)
    })
    .await;
    match made {
        Ok(Ok(c)) => {
            crate::events::publish("clip", json!({"clip_id": c.id, "channel_slug": c.channel_slug, "version": c.version, "action": "rendered"}));
            Json(json!({"ok": true, "version": c.version})).into_response()
        }
        Ok(Err(e)) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ------------------------------------------------------------------ search

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    pub at: f64,
    pub start: f64,
    pub end: f64,
    pub before: String,
    pub said: String,
    pub after: String,
}

/// Every place the words were said, each with a clip-sized window that starts and ends on a sentence.
pub fn find(words: &[Word], query: &str, duration: f64, most: usize) -> Vec<Hit> {
    let want: Vec<String> = query.split_whitespace().map(normalize_token).filter(|w| !w.is_empty()).collect();
    if want.is_empty() {
        return Vec::new();
    }
    let said: Vec<String> = words.iter().map(|w| normalize_token(&w.text)).collect();
    let lines = story::lines(words);
    let text = |r: std::ops::Range<usize>| words[r].iter().map(|w| w.text.trim()).collect::<Vec<_>>().join(" ");
    let mut out: Vec<Hit> = Vec::new();
    for i in 0..said.len().saturating_sub(want.len() - 1) {
        // The last word may still be half typed.
        let hit = want.iter().enumerate().all(|(k, w)| if k + 1 == want.len() && (k > 0 || w.len() > 2) { said[i + k].starts_with(w.as_str()) } else { said[i + k] == *w });
        if !hit {
            continue;
        }
        let at = words[i].start;
        if out.last().is_some_and(|h| at < h.end) {
            continue;
        }
        let j = i + want.len();
        let (a, b) = story::edges(words, &lines, at - 8.0, words[j - 1].end + 12.0, duration);
        let (start, end) = (a.unwrap_or(at - 8.0).max(0.0), b.unwrap_or(words[j - 1].end + 12.0));
        out.push(Hit { at, start, end: if duration > 0.0 { end.min(duration) } else { end }, before: text(i.saturating_sub(9)..i), said: text(i..j), after: text(j..(j + 12).min(words.len())) });
        if out.len() >= most {
            break;
        }
    }
    out
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default)]
    channel: String,
}

async fn api_search(Query(q): Query<SearchQuery>) -> Response {
    if q.q.trim().chars().count() < 2 {
        return Json(json!({"hits": [], "streams": 0})).into_response();
    }
    let found = tokio::task::spawn_blocking(move || {
        let channel = vault::slugify(&q.channel);
        let vods = db::list_vods(Some(&channel).filter(|c| !c.is_empty()).map(|c| c.as_str()));
        let (mut hits, mut streams) = (Vec::new(), 0);
        for v in vods.into_iter().filter(|v| v.status == "ready") {
            let words = harvester::said_between(&v, 0.0, f64::MAX);
            streams += !words.is_empty() as usize;
            for h in find(&words, &q.q, v.duration_sec, 40) {
                let mut j = json!(h);
                j["vod_id"] = json!(v.id);
                j["title"] = json!(v.title);
                hits.push(j);
            }
            if hits.len() >= 120 {
                break;
            }
        }
        json!({"hits": hits, "streams": streams})
    })
    .await;
    match found {
        Ok(v) => Json(v).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/clips/{id}/words", get(api_words).post(api_edit))
        .route("/api/clips/{id}/restore", post(api_restore))
        .route("/api/wall/search", get(api_search))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn talk(text: &str) -> Vec<Word> {
        text.split_whitespace().enumerate().map(|(i, w)| Word { start: i as f64 * 0.5, end: i as f64 * 0.5 + 0.4, text: w.into() }).collect()
    }

    #[test]
    fn crossing_out_words_cuts_them_and_half_the_pause() {
        let w = talk("so um uh that was insane");
        let c = cuts_for(&w, &[false, true, true, false, false, false]);
        assert_eq!(c, vec![(0.45, 1.45)]);
        assert_eq!(without(vec![(0.0, 3.0)], &c), vec![(0.0, 0.45), (1.45, 3.0)]);
        // Cuts that reach over a silence that's already gone, or off the end.
        assert_eq!(without(vec![(0.0, 1.0), (2.0, 4.0)], &[(0.5, 2.5), (3.9, 9.0)]), vec![(0.0, 0.5), (2.5, 3.9)]);
        assert!(without(vec![(0.0, 1.0)], &[(0.0, 5.0)]).is_empty());
        assert_eq!(cuts_for(&w, &[false; 6]), vec![]);
    }

    #[test]
    fn fixes_change_the_caption_and_keep_the_full_stop() {
        let w = talk("hi jinxy. gg jinxy bro");
        let e = Edits { spell: [("jinxy".to_string(), "Jynxzi".to_string())].into(), fix: vec![Fix { at: 1.1, text: "GG!!".into() }, Fix { at: 2.0, text: "".into() }], ..Default::default() };
        assert_eq!(e.respell(&w).iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["hi", "Jynxzi.", "GG!!", "Jynxzi"]);
        // Survives being saved in a plan, and junk is ignored.
        assert_eq!(Edits::of(&json!({"words": e})), e);
        assert_eq!(Edits::of(&json!({"words": {"cut": [[5.0, 2.0]]}})), Edits::default());
        assert_eq!(Edits::of(&json!({"words": "x"})), Edits::default());
    }

    #[test]
    fn bleeps_go_by_what_was_heard() {
        let w = talk("oh shit he won the ship");
        let whole = [Segment { src_start: 0.0, src_end: 9.0, speed: 1.0 }];
        let bleeps = |e: &Edits| {
            let mut st = CaptionStyle::default();
            e.allow(&mut st);
            e.bleeps(&w, &whole, &st).len()
        };
        let fixed = |at: f64, text: &str| Edits { fix: vec![Fix { at, text: text.into() }], ..Default::default() };
        for text in ["", "sh*t", "heck", "ship"] {
            assert_eq!(bleeps(&fixed(0.5, text)), 1, "{text:?} on screen doesn't take the bleep away");
        }
        assert_eq!(bleeps(&Edits { no_bleep: vec!["Shit!".into()], ..fixed(0.5, "ship") }), 0, "misheard, and somebody said so");
        assert_eq!(bleeps(&Edits { no_bleep: vec!["shit".into()], ..fixed(0.5, "sh*t") }), 0, "starred on screen, and still said on purpose");
        let quick = [Word { start: 1.0, end: 1.0, text: "shit".into() }];
        assert_eq!(Edits::default().bleeps(&quick, &whole, &CaptionStyle::default()).len(), 1, "written down with no length");
        assert_eq!(bleeps(&fixed(2.5, "shit")), 2, "heard as something harmless, put right");
        assert_eq!(bleeps(&Edits { spell: [("shit".to_string(), "heck".to_string())].into(), ..Default::default() }), 1);
        assert_eq!(Edits::of(&json!({"words": {"fix": [], "cut": [], "spell": {}}})), Edits::default(), "older clips never had the list");
    }

    #[test]
    fn a_fix_leaves_a_close_neighbour_alone() {
        let w = [Word { start: 12.0, end: 12.1, text: "a".into() }, Word { start: 12.18, end: 12.5, text: "golf".into() }];
        let fixed = |text: &str| Edits { fix: vec![Fix { at: 12.18, text: text.into() }], ..Default::default() };
        assert_eq!(fixed("Gold").texts(&w), ["a", "Gold"]);
        // A hidden word stays in the list, so the list still lines up, but isn't drawn.
        assert_eq!(fixed("").texts(&w), ["a", ""]);
        assert_eq!(fixed("").respell(&w).iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn finds_what_was_said() {
        let w = talk("Okay here we go. I cannot believe that just happened. Chat did you see that? That was a triple kill bro. No way. We win again.");
        let h = find(&w, "triple ki", 13.0, 10);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].said, "triple kill");
        assert!(h[0].before.ends_with("That was a") && h[0].after.starts_with("bro."));
        assert!(h[0].start <= h[0].at && h[0].end <= 13.0 && h[0].end > h[0].at);
        assert!(find(&w, "banana", 13.0, 10).is_empty());
        assert!(find(&w, "?!", 13.0, 10).is_empty());
        assert!(find(&[], "hi", 0.0, 10).is_empty());
        assert!(is_hesitation("Um,") && !is_hesitation("umbrella"));
    }
}
