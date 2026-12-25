//! Which posts beat your usual?
//!
//! A big number only shows how big an account is. What says something about a clip is how it did
//! against that same account's normal post, so every post is measured against its own middle one.
//! View counts come from the post's public page, or from the person typing them in, and the screen
//! always says which.

use crate::db::{self, ScheduledPost};
use crate::harvester;
use axum::extract::Path as AxPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const HOUR: f64 = 3600.0;
const DAY: f64 = 86_400.0;
/// Fewer posts than this and "usual" is a guess.
pub const ENOUGH: usize = 4;
/// Younger counts are still climbing, so they don't set the usual.
const SETTLED: f64 = 2.0 * DAY;
/// This many times the usual makes a post worth pointing out.
const BEAT: f64 = 1.5;

/// One count: post, account it went to, views, and how old the post was when they were counted.
#[derive(Debug, Clone, PartialEq)]
pub struct Count {
    pub post: String,
    pub account: String,
    pub views: f64,
    pub age: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ranked {
    /// Times the usual, per post. Only for accounts with enough posts.
    pub times: HashMap<String, f64>,
    /// `(usual, posts it is based on)` per account. The usual is `None` until there are enough.
    pub usual: BTreeMap<String, (Option<f64>, usize)>,
}

fn middle(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

pub fn rank(all: &[Count]) -> Ranked {
    let mut out = Ranked::default();
    let mut by: BTreeMap<&str, Vec<&Count>> = BTreeMap::new();
    for c in all {
        by.entry(&c.account).or_default().push(c);
    }
    for (acc, cs) in by {
        let old: Vec<f64> = cs.iter().filter(|c| c.age >= SETTLED).map(|c| c.views).collect();
        let n = old.len();
        let usual = (n >= ENOUGH).then(|| middle(old));
        out.usual.insert(acc.into(), (usual, n));
        let Some(u) = usual else { continue };
        for c in cs {
            let t = c.views / u.max(1.0);
            // A new post is only judged once it's already ahead. Behind means nothing yet.
            if c.age >= SETTLED || t >= 1.0 {
                out.times.insert(c.post.clone(), t);
            }
        }
    }
    out
}

/// "12,345", "12.3k" or "1.2M views" as a number.
pub fn parse_count(s: &str) -> Option<i64> {
    let t = s.trim().to_lowercase().replace([',', ' ', '_'], "");
    let t = t.trim_end_matches("views").trim_end_matches("view");
    let (num, by) = match t.chars().last()? {
        'k' => (&t[..t.len() - 1], 1e3),
        'm' => (&t[..t.len() - 1], 1e6),
        'b' => (&t[..t.len() - 1], 1e9),
        _ => (t, 1.0),
    };
    if !num.starts_with(|c: char| c.is_ascii_digit()) || !num.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let v = num.parse::<f64>().ok()? * by;
    (v <= 2e11 && (by > 1.0 || v.fract() == 0.0)).then_some(v.round() as i64)
}

/// A link to a post on one of the three platforms, without tracking bits. Nothing else is opened.
pub fn post_link(raw: &str) -> Option<String> {
    let u = reqwest::Url::parse(raw.trim()).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").trim_start_matches("m.").to_string();
    let fine = matches!(host.as_str(), "youtube.com" | "youtu.be" | "tiktok.com" | "vm.tiktok.com" | "vt.tiktok.com" | "instagram.com");
    if u.scheme() != "https" || !fine || u.port().is_some() || !u.username().is_empty() || u.path().len() < 2 {
        return None;
    }
    let id = u.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect::<String>());
    Some(format!("https://{}{}{}", u.host_str()?, u.path(), id.map(|v| format!("?v={v}")).unwrap_or_default()))
}

fn went_out(p: &ScheduledPost) -> f64 {
    p.options["out_at"].as_f64().unwrap_or(p.updated_at)
}

fn keep(p: &ScheduledPost, more: Value) {
    let mut o = if p.options.is_object() { p.options.clone() } else { json!({}) };
    o["out_at"] = json!(went_out(p));
    for (k, v) in more.as_object().into_iter().flatten() {
        o[k] = v.clone();
    }
    db::set_post_options(&p.id, &o);
}

/// Read the count off the post's public page. Nothing is signed in and nothing is posted.
async fn read(p: &ScheduledPost) -> Result<i64, String> {
    let link = post_link(&p.remote_url).ok_or("This post has no link to look at.")?;
    let now = db::now_f64();
    let got = tokio::time::timeout(std::time::Duration::from_secs(60), harvester::ytdlp_info(&link)).await.map_err(|_| "It took too long.".to_string()).and_then(|r| r);
    match got.map(|v| v["view_count"].as_i64()) {
        Ok(Some(n)) => {
            keep(p, json!({"views": n, "views_at": now, "views_by": "page", "views_try": now, "views_miss": 0}));
            Ok(n)
        }
        r => {
            keep(p, json!({"views_try": now, "views_miss": p.options["views_miss"].as_i64().unwrap_or(0) + 1}));
            tracing::info!(post = %p.id, why = ?r.err(), "couldn't read a view count");
            Err("That page didn't show a view count. Type it in instead.".into())
        }
    }
}

/// When a post is next worth looking at: often while it's new, then less, then never.
fn next_look(p: &ScheduledPost, now: f64) -> Option<f64> {
    let (age, last) = (now - went_out(p), p.options["views_try"].as_f64());
    let every = if age < 3.0 * DAY { 8.0 * HOUR } else if age < 30.0 * DAY { DAY } else if age < 120.0 * DAY { 7.0 * DAY } else { return None };
    if p.options["views_miss"].as_i64().unwrap_or(0) >= 4 {
        return None;
    }
    Some(last.map_or(went_out(p) + 3.0 * HOUR, |t| t + every))
}

/// Look at one post that's due. Called now and then, so it's never a burst of requests.
pub fn tick() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async {
        let now = db::now_f64();
        let due = db::scheduled_posts_in(&["posted"]).into_iter().filter(|p| post_link(&p.remote_url).is_some()).find(|p| next_look(p, now).is_some_and(|t| t <= now));
        if let Some(p) = due
            && read(&p).await.is_ok()
        {
            crate::events::publish("posting", json!({"id": p.id, "clip_id": p.clip_id, "status": "views"}));
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// Views and standing for posts that went out: `(per post, what to say about each account)`.
/// `name` turns an account id into words.
pub fn standing(posts: &[ScheduledPost], name: impl Fn(&str) -> String) -> (HashMap<String, Value>, Value) {
    let out: Vec<&ScheduledPost> = posts.iter().filter(|p| p.status == "posted").collect();
    let counts: Vec<Count> = out
        .iter()
        .filter_map(|p| Some(Count { post: p.id.clone(), account: p.account_id.clone(), views: p.options["views"].as_f64()?, age: p.options["views_at"].as_f64()? - went_out(p) }))
        .collect();
    let r = rank(&counts);
    let each = out
        .iter()
        .map(|p| {
            let times = r.times.get(&p.id);
            let v = json!({
                "views": p.options["views"], "at": p.options["views_at"], "by": p.options["views_by"],
                "times": times.map(|t| (t * 10.0).round() / 10.0), "usual": r.usual.get(&p.account_id).and_then(|u| u.0),
                "beat": times.is_some_and(|t| *t >= BEAT), "early": counts.iter().any(|c| c.post == p.id && c.age < SETTLED),
            });
            (p.id.clone(), v)
        })
        .collect();
    let need: Vec<Value> = r.usual.iter().filter(|(_, u)| u.0.is_none()).map(|(a, u)| json!({"where": name(a), "more": ENOUGH - u.1})).collect();
    let mut top: Vec<(&String, &f64)> = r.times.iter().filter(|(_, t)| **t >= BEAT).collect();
    top.sort_by(|a, b| b.1.total_cmp(a.1).then(a.0.cmp(b.0)));
    (each, json!({"posts": top.iter().take(8).map(|t| t.0).collect::<Vec<_>>(), "need": need, "ready": r.usual.values().any(|u| u.0.is_some())}))
}

#[derive(Deserialize)]
struct ViewsReq {
    /// A number of views, or a link to the post.
    text: String,
}

fn fail(m: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": m.into()}))).into_response()
}

async fn api_views(AxPath(id): AxPath<String>, Json(b): Json<ViewsReq>) -> Response {
    let Some(mut p) = db::get_scheduled_post(&id) else { return fail("That post is gone.") };
    if p.status != "posted" {
        return fail("That one hasn't been posted yet.");
    }
    let text = b.text.trim();
    let now = db::now_f64();
    if let Some(n) = parse_count(text) {
        keep(&p, json!({"views": n, "views_at": now, "views_by": "you"}));
        return Json(json!({"ok": true, "views": n})).into_response();
    }
    if !text.is_empty() {
        let Some(link) = post_link(text) else { return fail("Type a number like 1,200 or 3.4k, or paste the post's YouTube, TikTok or Instagram link.") };
        // A YouTube count on a TikTok post would make "usual" meaningless.
        let goes = db::list_social_accounts(Some(&p.channel_slug)).iter().find(|a| a.id == p.account_id).and_then(crate::posting::place);
        if goes.is_some_and(|g| !link.contains(if g == "youtube" { "youtu" } else { g })) {
            return fail("That link is from a different app than this post. Paste the one for this post.");
        }
        keep(&p, json!({"views_miss": 0}));
        db::set_post_url(&p.id, &link);
        p = db::get_scheduled_post(&id).unwrap_or(p);
    }
    match read(&p).await {
        Ok(n) => Json(json!({"ok": true, "views": n})).into_response(),
        Err(e) => fail(e),
    }
}

pub fn routes() -> Router {
    Router::new().route("/api/wall/posting/{id}/views", post(api_views))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(post: &str, account: &str, views: f64, days: f64) -> Count {
        Count { post: post.into(), account: account.into(), views, age: days * DAY }
    }

    #[test]
    fn each_account_is_its_own_yardstick() {
        let mut all = vec![c("a", "small", 100.0, 5.0), c("b", "small", 120.0, 5.0), c("c", "small", 80.0, 5.0), c("hit", "small", 1000.0, 5.0)];
        all.extend([c("d", "big", 50_000.0, 5.0), c("e", "big", 40_000.0, 5.0), c("f", "big", 60_000.0, 5.0), c("g", "big", 50_000.0, 9.0)]);
        let r = rank(&all);
        assert_eq!(r.usual["small"], (Some(110.0), 4));
        assert!(r.times["hit"] > 9.0 && r.times["d"] == 1.0, "1,000 views on a small account beats 50,000 on a big one");
    }

    #[test]
    fn says_nothing_until_there_is_enough() {
        let r = rank(&[c("a", "x", 10.0, 5.0), c("b", "x", 9000.0, 5.0), c("c", "x", 10.0, 5.0), c("d", "x", 10.0, 0.5)]);
        assert_eq!((r.usual["x"], r.times.len()), ((None, 3), 0), "the new one doesn't count towards the four");
        assert_eq!(rank(&[]), Ranked::default());
        let zero = rank(&[c("a", "x", 0.0, 5.0), c("b", "x", 0.0, 5.0), c("c", "x", 0.0, 5.0), c("d", "x", 7.0, 5.0)]);
        assert_eq!(zero.times["d"], 7.0, "no dividing by zero");
    }

    #[test]
    fn a_new_post_can_be_ahead_but_not_behind() {
        let mut all: Vec<Count> = (0..5).map(|i| c(&format!("o{i}"), "x", 100.0, 4.0)).collect();
        all.extend([c("slow", "x", 20.0, 0.2), c("fast", "x", 300.0, 0.2)]);
        let r = rank(&all);
        assert_eq!((r.times.get("slow"), r.times.get("fast")), (None, Some(&3.0)));
        assert_eq!(r.usual["x"], (Some(100.0), 5));
    }

    #[test]
    fn counts_as_people_type_them() {
        for (s, n) in [("1200", 1200), ("12,345", 12_345), ("3.4k", 3400), ("1.2M views", 1_200_000), (" 0 ", 0)] {
            assert_eq!(parse_count(s), Some(n), "{s}");
        }
        for s in ["", "k", "lots", "-5", "1.5", "https://x.com/1", "1e9", "9999999999999"] {
            assert_eq!(parse_count(s), None, "{s}");
        }
    }

    #[test]
    fn only_real_post_links_are_opened() {
        assert_eq!(post_link("https://www.youtube.com/watch?v=ab_C-1&si=track").as_deref(), Some("https://www.youtube.com/watch?v=ab_C-1"));
        assert_eq!(post_link(" https://www.tiktok.com/@me/video/1?is_from=x ").as_deref(), Some("https://www.tiktok.com/@me/video/1"));
        for bad in ["http://youtube.com/shorts/a", "https://youtube.com.evil.com/a", "https://127.0.0.1/a", "https://me@youtube.com/a", "https://youtube.com:8080/a", "https://youtube.com/", "file:///c:/x", "--exec"] {
            assert_eq!(post_link(bad), None, "{bad}");
        }
    }
}
