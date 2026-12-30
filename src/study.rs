//! Study a niche: look at what's really on YouTube for a topic today.
//!
//! It reads public search results, with no key and no login. The most useful question for someone
//! starting out isn't "do big videos exist?" but "do small channels ever get through?", so it also
//! looks at a few of the channels and compares the video with what that channel normally gets.

use crate::harvester::ytdlp_list;
use crate::vault::{self, VaultNote};
use crate::{db, library};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;
use tokio::sync::Semaphore;

const LOOK_AT: usize = 40;
const CHANNELS: usize = 6;
const YEAR: f64 = 365.0 * 86_400.0;
/// This many times a channel's own normal counts as getting through.
const THROUGH: f64 = 3.0;
/// "Small" means the channel's normal video gets fewer views than this.
const SMALL: f64 = 10_000.0;

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub title: String,
    pub url: String,
    pub channel: String,
    pub channel_id: String,
    pub views: i64,
    pub seconds: f64,
    pub posted: f64,
}

pub fn read(list: &Value) -> Vec<Found> {
    list["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Found {
                title: e["title"].as_str()?.to_string(),
                url: format!("https://www.youtube.com/watch?v={}", e["id"].as_str().filter(|i| i.len() == 11)?),
                channel: e["channel"].as_str().or(e["uploader"].as_str()).unwrap_or("Unknown").to_string(),
                channel_id: e["channel_id"].as_str().unwrap_or("").to_string(),
                views: e["view_count"].as_i64()?,
                seconds: e["duration"].as_f64().unwrap_or(0.0),
                posted: e["timestamp"].as_f64().unwrap_or(0.0),
            })
        })
        .collect()
}

pub fn middle(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (n > 0).then(|| if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// 1234567 as "1.2 million". These counts are rounded by YouTube already.
pub fn say(n: f64) -> String {
    let short = |x: f64| if x < 10.0 { format!("{x:.1}").trim_end_matches(".0").to_string() } else { format!("{x:.0}") };
    match n {
        n if n >= 999_500_000.0 => format!("{} billion", short(n / 1e9)),
        n if n >= 999_500.0 => format!("{} million", short(n / 1e6)),
        n if n >= 10_000.0 => format!("{}k", short(n / 1e3)),
        n if n >= 999.5 => {
            let n = n.round() as i64;
            format!("{},{:03}", n / 1000, n % 1000)
        }
        n => format!("{n:.0}"),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Channel {
    pub name: String,
    pub usual: f64,
    pub best: Found,
}

#[derive(Debug, Clone, Serialize)]
pub struct Study {
    pub topic: String,
    /// What was typed into YouTube's search, which isn't always the topic.
    pub searched: String,
    pub looked_at: usize,
    pub channels: usize,
    pub usual: f64,
    /// Views taken by the three biggest videos, out of all of them.
    pub top_share: f64,
    pub this_year: usize,
    pub checked: Vec<Channel>,
    pub top: Vec<Found>,
    pub note: String,
}

impl Study {
    pub fn small_ones(&self) -> Vec<&Channel> {
        self.checked.iter().filter(|c| c.usual < SMALL && c.best.views as f64 >= THROUGH * c.usual.max(1.0) && c.best.views >= 1000).collect()
    }

    pub fn verdict(&self) -> String {
        let n = self.small_ones().len();
        match (self.checked.len(), n) {
            (0, _) => "I couldn't check any channels this time, so I can't say if small ones get through.".into(),
            (c, 0) => format!("None of the {c} channels I checked was a small one breaking through. That's a small sample, but it's not a good sign."),
            (c, n) => format!("{n} of the {c} channels I checked {} small, and had a video here that did at least {THROUGH:.0} times their usual.", if n == 1 { "is" } else { "are" }),
        }
    }
}

pub fn sum_up(topic: &str, mut all: Vec<Found>, checked: Vec<Channel>, now: f64) -> Option<Study> {
    all.sort_by_key(|f| std::cmp::Reverse(f.views));
    let total: i64 = all.iter().map(|f| f.views).sum();
    Some(Study {
        topic: topic.into(),
        searched: topic.into(),
        looked_at: all.len(),
        channels: all.iter().map(|f| f.channel_id.as_str()).collect::<HashSet<_>>().len(),
        usual: middle(all.iter().map(|f| f.views as f64).collect())?,
        top_share: all.iter().take(3).map(|f| f.views).sum::<i64>() as f64 / total.max(1) as f64,
        this_year: all.iter().filter(|f| f.posted > now - YEAR).count(),
        checked,
        top: all.into_iter().take(8).collect(),
        note: String::new(),
    })
}

fn cell(s: &str) -> String {
    s.chars().map(|c| if "|[]<>`\n\r".contains(c) { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn as_note(s: &Study, day: &str) -> String {
    let mut o = format!(
        "Read from YouTube's public search on {day}. These are the {} results YouTube showed for \"{}\", which isn't every video there is.\n\n## What it looks like\n- The middle video had about **{}** views.\n- {} different channels made them.\n- The three biggest took **{:.0}%** of all the views.\n- {} of them were posted in the last year or so.\n\n## Do small channels get through?\n{}\n",
        s.looked_at, cell(&s.searched), say(s.usual), s.channels, s.top_share * 100.0, s.this_year, s.verdict()
    );
    if !s.checked.is_empty() {
        o += "\n| Channel | Usual views | Here |\n|---|---|---|\n";
        for c in &s.checked {
            o += &format!("| {} | about {} | [{}]({}) got {} |\n", cell(&c.name), say(c.usual), cell(&c.best.title), c.best.url, say(c.best.views as f64));
        }
    }
    o += "\n## Biggest results\n";
    for f in &s.top {
        o += &format!("- [{}]({}) by {}: {} views\n", cell(&f.title), f.url, cell(&f.channel), say(f.views as f64));
    }
    o + "\nWatch a few and write down what they share in the first three seconds. Learn the idea, don't copy the video.\n\nSee [[Finding a niche]].\n"
}

pub fn clean_topic(t: &str) -> Result<String, String> {
    let t = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    match t.chars().count() {
        0 | 1 => Err("Type what you want to look into, like \"cars\" or \"chess traps\".".into()),
        n if n > 80 => Err("Keep it short, like you'd type it into YouTube.".into()),
        _ => Ok(t),
    }
}

/// `(topic, what to search for)`. A niche from the library has a better search than its own name, and
/// is always called by that name, so the web page and the terminal save the same note.
pub fn search_for(topic: &str) -> (String, String) {
    let known = library::niches().into_iter().find(|n| n.title.eq_ignore_ascii_case(topic));
    let topic = known.as_ref().map_or(topic, |n| &n.title).to_string();
    let search = known.and_then(|n| n.frontmatter["search"].as_str().map(String::from)).unwrap_or_else(|| topic.clone());
    (topic, search)
}

pub async fn study(topic: &str) -> Result<Study, String> {
    let (topic, search) = search_for(topic);
    static ONE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));
    let _turn = ONE.acquire().await.map_err(|e| e.to_string())?;
    let all = read(&ytdlp_list(&format!("ytsearch{LOOK_AT}:{search}"), LOOK_AT).await?);
    if all.len() < 5 {
        return Err("YouTube showed almost nothing for that. Try simpler words.".into());
    }
    // The best video of each channel, then a spread of channels rather than only the giants.
    let mut best: BTreeMap<String, Found> = BTreeMap::new();
    for f in all.iter().filter(|f| f.channel_id.starts_with("UC")) {
        let b = best.entry(f.channel_id.clone()).or_insert_with(|| f.clone());
        if f.views > b.views {
            *b = f.clone();
        }
    }
    let mut picks: Vec<Found> = best.into_values().collect();
    picks.sort_by_key(|f| std::cmp::Reverse(f.views));
    picks.truncate(20);
    let step = (picks.len() as f64 / CHANNELS as f64).max(1.0);
    let picks: Vec<Found> = (0..CHANNELS).filter_map(|i| picks.get((i as f64 * step) as usize).cloned()).collect();
    let looks = picks.into_iter().map(|f| async move {
        let l = read(&ytdlp_list(&format!("https://www.youtube.com/playlist?list=UU{}", &f.channel_id[2..]), 30).await.ok()?);
        let others: Vec<f64> = l.iter().filter(|x| x.url != f.url).map(|x| x.views as f64).collect();
        (others.len() >= 5).then(|| middle(others)).flatten().map(|usual| Channel { name: f.channel.clone(), usual, best: f })
    });
    let checked: Vec<Channel> = futures_util::future::join_all(looks).await.into_iter().flatten().collect();
    let mut s = sum_up(&topic, all, checked, db::now_f64()).ok_or("YouTube showed nothing for that.")?;
    s.searched = search;
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    match keep("Studies", &s, &day) {
        Ok(name) => s.note = format!("Library/Studies/{name}.md"),
        Err(e) => tracing::warn!(error = %e, "couldn't save the study"),
    }
    Ok(s)
}

fn mark(body: &str) -> String {
    hex::encode(Sha256::digest(body.replace("\r\n", "\n").trim().as_bytes()))
}

/// Is this note still just as a study wrote it? Obsidian never sets `changed`, so the words are
/// checked too. A note from before there was a mark counts as the person's.
fn untouched(n: &VaultNote) -> bool {
    n.frontmatter["changed"] != true && n.frontmatter["made"].as_str().is_some_and(|m| m == mark(&n.body))
}

/// Save the note and return its name. Fresh numbers replace the last study of the same topic, but
/// never one the person wrote in: then the new one gets the day in its name.
fn keep(folder: &str, s: &Study, day: &str) -> Result<String, String> {
    let free = |t: &String| {
        let p = library::dir().join(folder).join(format!("{}.md", library::file_name(t)));
        !p.exists() || vault::parse_note(&p).is_some_and(|n| untouched(&n))
    };
    // File names are cut at 80 letters, and the day has to fit.
    let topic: String = s.topic.chars().take(45).collect();
    let dated = format!("{} on YouTube, {day}", topic.trim());
    let mut title = format!("{} on YouTube", s.topic);
    let mut n = 1;
    while !free(&title) {
        title = if n == 1 { dated.clone() } else { format!("{dated} ({n})") };
        n += 1;
    }
    let body = as_note(s, day);
    let made = mark(&format!("# {title}\n\n{}", body.trim()));
    let front = json!({"kind": "study", "checked": day, "tags": ["study"], "blurb": format!("Read from YouTube on {day}"), "usual_views": s.usual, "videos": s.looked_at, "made": made});
    library::write(folder, &title, &front, &body)?;
    Ok(library::file_name(&title))
}

/// A fast look, for comparing niches with each other.
#[derive(Debug, Clone)]
pub struct Quick {
    pub channels: usize,
    /// Channels with a video from the last year or so that passed 10,000 views.
    pub through: usize,
}

impl Quick {
    pub fn score(&self) -> f64 {
        self.through as f64 / self.channels.max(1) as f64
    }
}

pub fn glance(all: &[Found], now: f64) -> Quick {
    let ids = |f: &dyn Fn(&&Found) -> bool| all.iter().filter(f).map(|x| x.channel_id.as_str()).collect::<HashSet<_>>().len();
    Quick { channels: ids(&|_| true), through: ids(&|x| x.views as f64 >= SMALL && x.posted > now - YEAR) }
}

pub async fn quick(search: &str) -> Result<Quick, String> {
    Ok(glance(&read(&ytdlp_list(&format!("ytsearch{LOOK_AT}:{search}"), LOOK_AT).await?), db::now_f64()))
}

#[derive(Deserialize)]
struct Req {
    topic: String,
}

async fn api_study(Json(b): Json<Req>) -> Response {
    let bad = |m: String| (StatusCode::BAD_REQUEST, Json(json!({"error": m}))).into_response();
    let topic = match clean_topic(&b.topic) {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    match study(&topic).await {
        Ok(s) => Json(json!({"ok": true, "verdict": s.verdict(), "study": s})).into_response(),
        Err(e) => bad(e),
    }
}

pub fn routes() -> Router {
    Router::new().route("/api/study", post(api_study))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(ch: &str, views: i64) -> Found {
        Found { title: format!("{ch} | video [x]"), url: "https://www.youtube.com/watch?v=abcdefghijk".into(), channel: ch.into(), channel_id: format!("UC{ch}"), views, seconds: 30.0, posted: 1000.0 }
    }

    #[test]
    fn numbers_read_like_words() {
        for (n, s) in [(0.0, "0"), (950.0, "950"), (999.7, "1,000"), (1_005.0, "1,005"), (9_999.0, "9,999"), (12_300.0, "12k"), (999_900.0, "1 million"), (1_250_000.0, "1.2 million"), (2.4e9, "2.4 billion")] {
            assert_eq!(say(n), s);
        }
    }

    #[test]
    fn only_small_channels_that_broke_out_count() {
        let checked = vec![Channel { name: "tiny".into(), usual: 200.0, best: f("tiny", 5000) }, Channel { name: "giant".into(), usual: 900_000.0, best: f("giant", 9_000_000) }, Channel { name: "same".into(), usual: 4000.0, best: f("same", 5000) }];
        let mut s = sum_up("cars", vec![f("tiny", 5000), f("giant", 9_000_000), f("same", 5000)], checked, 2000.0).unwrap();
        assert_eq!(s.small_ones().len(), 1);
        assert_eq!((s.usual, s.channels, s.this_year), (5000.0, 3, 3));
        assert!(s.verdict().starts_with("1 of the 3 channels I checked is small"));
        s.searched = "car engineering".into();
        let n = as_note(&s, "2026-12-25");
        assert!(n.contains("showed for \"car engineering\""), "{n}");
        assert!(n.contains("2026-12-25") && n.contains("[tiny video x]("), "{n}");
        assert!(sum_up("x", vec![], vec![], 0.0).is_none());
    }

    #[test]
    fn a_note_the_person_wrote_in_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        // A full path stands in for the Studies folder, so the real library isn't touched.
        let at = tmp.path().to_str().unwrap();
        let s = sum_up("chess traps", vec![f("a", 5000), f("b", 900)], vec![], 2000.0).unwrap();
        let file = |name: &str| tmp.path().join(format!("{name}.md"));
        let read = |name: &str| std::fs::read_to_string(file(name)).unwrap();
        let first = "chess traps on YouTube";
        assert_eq!(keep(at, &s, "2026-12-01").unwrap(), first);
        assert_eq!(keep(at, &s, "2026-12-08").unwrap(), first, "nobody wrote in it, so it's just refreshed");
        assert!(read(first).contains("2026-12-08") && !read(first).contains("2026-12-01"));

        // Written in with Obsidian, which leaves the top of the note alone.
        std::fs::write(file(first), read(first) + "\nThey all open on the trap.\n").unwrap();
        let second = "chess traps on YouTube, 2026-12-15";
        assert_eq!(keep(at, &s, "2026-12-15").unwrap(), second);
        assert!(read(first).contains("They all open on the trap."));

        // Saved on the Notes page, which says so at the top.
        std::fs::write(file(second), read(second).replacen("---\n", "---\nchanged: true\n", 1)).unwrap();
        assert_eq!(keep(at, &s, "2026-12-15").unwrap(), format!("{second} (2)"));

        // A long topic still leaves room for the day.
        let long = Study { topic: "a".repeat(80), ..s };
        let name = keep(at, &long, "2026-12-01").unwrap();
        std::fs::write(file(&name), "mine").unwrap();
        assert!(keep(at, &long, "2026-12-08").unwrap().ends_with("2026-12-08"));
        assert_eq!(read(&name), "mine");
    }

    #[test]
    fn results_without_a_count_are_left_out() {
        let l = json!({"entries": [{"id": "abcdefghijk", "title": "a", "view_count": 5, "channel": "c", "channel_id": "UCx"}, {"id": "abcdefghijk", "title": "no views"}, {"id": "a channel", "title": "x", "view_count": 5}, null]});
        assert_eq!(read(&l).len(), 1);
        assert!(clean_topic(" ").is_err() && clean_topic(&"a".repeat(90)).is_err());
        assert_eq!(clean_topic(" chess \n traps ").unwrap(), "chess traps");
    }
}
