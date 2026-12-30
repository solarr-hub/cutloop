//! Setup: five questions, a "Pick for me" on every one, and a channel plan at the end.
//!
//! The plan is saved as a note the person can edit. Nothing here creates accounts anywhere or posts.

use crate::config::{load_settings, save_env_updates};
use crate::vault::{self, VaultNote};
use crate::{db, installer, library, onboarding, router, study};
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

pub const PLATFORMS: &[(&str, &str)] = &[("youtube_shorts", "YouTube"), ("tiktok", "TikTok"), ("instagram_reels", "Instagram")];

pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"), ("es", "Español"), ("pt", "Português"), ("fr", "Français"), ("de", "Deutsch"), ("it", "Italiano"), ("nl", "Nederlands"), ("pl", "Polski"), ("tr", "Türkçe"), ("ru", "Русский"), ("uk", "Українська"),
    ("ar", "العربية"), ("hi", "हिन्दी"), ("bn", "বাংলা"), ("id", "Bahasa Indonesia"), ("vi", "Tiếng Việt"), ("th", "ไทย"), ("ja", "日本語"), ("ko", "한국어"), ("zh", "中文"),
];

/// `(id, label, videos a week, days)`
pub type Pace = (&'static str, &'static str, u32, &'static [&'static str]);
pub const PACES: &[Pace] = &[
    ("little", "A little: an evening a week", 2, &["Wednesday", "Saturday"]),
    ("some", "Some: a few evenings a week", 4, &["Monday", "Wednesday", "Friday", "Sunday"]),
    ("lot", "A lot: most days", 7, &["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"]),
];

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Answers {
    /// A niche from the library, the person's own words, or "" to pick one.
    pub niche: String,
    pub platforms: Vec<String>,
    pub language: String,
    pub time: String,
    pub name: String,
    /// They have a channel and only want to clip for it: no plan, no ideas.
    pub have: bool,
}

fn list(n: &VaultNote, k: &str) -> Vec<String> {
    n.frontmatter[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn text(n: &VaultNote, k: &str) -> String {
    n.frontmatter[k].as_str().unwrap_or("").to_string()
}

/// Would this niche fit in the time they have?
fn fits(effort: &str, time: &str) -> bool {
    let size = |s: &str| match s { "little" => 0, "some" => 1, _ => 2 };
    size(effort) <= size(time)
}

/// Short, sayable names. Whether one is taken isn't something we can know, and the page says so.
pub fn names(words: &[String], seed: u64) -> Vec<String> {
    const ENDS: &[&str] = &["Lab", "Room", "Files", "Daily", "House", "Club", "Corner", "Works", "Diary", "Shop"];
    let words: Vec<&String> = words.iter().filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for i in 0..40u64 {
        let n = seed.wrapping_add(i);
        let n = format!("{} {}", words[(n % words.len() as u64) as usize], ENDS[(n.wrapping_mul(7).wrapping_add(seed / 6) % ENDS.len() as u64) as usize]);
        if !out.contains(&n) {
            out.push(n);
        }
        if out.len() == 6 {
            break;
        }
    }
    out
}

/// Idea starters for a niche nobody wrote a note about.
fn own_ideas(topic: &str) -> Vec<String> {
    let t = topic.to_lowercase();
    ["The mistake everyone makes with {}", "What nobody tells you about {}", "One small thing that changed how I see {}", "{}, explained to a ten-year-old", "The strangest story about {}", "Three levels of {}: easy, hard, silly", "I tried {} for a week", "A question about {} I can't answer"]
        .iter()
        .map(|s| {
            let s = s.replace("{}", &t);
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect()
}

/// Look at a few niches that fit, and take the one where the views are shared out best.
async fn pick_niche(time: &str) -> (VaultNote, String) {
    // With only an evening a week, most niches still work at a slower pace. Only the heavy ones don't.
    let time = if time == "little" { "some" } else { time };
    let all: Vec<VaultNote> = library::niches().into_iter().filter(|n| fits(&text(n, "effort"), time)).collect();
    let safe = |all: &[VaultNote]| all.iter().find(|n| n.title == "Stream clips").or(all.first()).cloned();
    let fallback = safe(&all).unwrap_or_else(|| vault::parse_note_str("# Stream clips\n", "Stream clips", "", 0));
    let why = "CutLoop finds and cuts these for you, so it's the quickest way to a first video.".to_string();
    if all.len() < 3 || installer::find_tool("yt-dlp").is_none() {
        return (fallback, why);
    }
    // A different few each time, so everybody isn't sent to the same niche.
    let start = (db::now_f64() as usize / 60) % all.len();
    let few: Vec<VaultNote> = (0..4).map(|i| all[(start + i * (all.len() / 4).max(1)) % all.len()].clone()).collect();
    let looks = few.into_iter().map(|n| async move {
        let s = study::quick(&text(&n, "search")).await.ok()?;
        Some((n, s))
    });
    let mut seen: Vec<(VaultNote, study::Quick)> = match tokio::time::timeout(Duration::from_secs(40), futures_util::future::join_all(looks)).await {
        Ok(v) => v.into_iter().flatten().collect(),
        Err(_) => Vec::new(),
    };
    seen.sort_by(|a, b| b.1.score().total_cmp(&a.1.score()));
    let tried: Vec<String> = seen.iter().map(|(n, _)| n.title.clone()).collect();
    match seen.into_iter().next() {
        Some((n, q)) if tried.len() > 1 && q.score() > 0.0 => {
            let others = tried[1..].join(", ");
            (n, format!("I looked at {} niches on YouTube just now. Here, {} of the {} channels in the results had a video from the last year with over 10,000 views, the best share of the lot. I also looked at {others}.", tried.len(), q.through, q.channels))
        }
        _ => (fallback, why),
    }
}

fn picked<'a>(want: &str, from: &'a [(&'a str, &'a str)]) -> Option<(&'a str, &'a str)> {
    from.iter().find(|(id, _)| *id == want).copied()
}

fn free_slug(name: &str) -> String {
    let base = match vault::slugify(name) {
        // Names with no Latin letters all come out as "channel".
        s if s == "channel" => "my-channel".to_string(),
        s => s,
    };
    let taken = |s: &str| vault::channel_dir(s).exists() || s.starts_with('_');
    if !taken(&base) {
        return base;
    }
    (2..).map(|i| format!("{base}-{i}")).find(|s| !taken(s)).unwrap_or(base)
}

/// What a channel is called when nobody names it. A second one gets a number, so they can be told apart.
fn my_clips() -> String {
    (1..).map(|i| if i == 1 { "My clips".to_string() } else { format!("My clips {i}") }).find(|n| !vault::channel_dir(&vault::slugify(n)).exists()).unwrap_or_default()
}

/// Ideas from the chosen writing AI. They're labelled as suggestions, not facts.
async fn written(niche: &str, language: &str, count: usize, said: &str) -> Result<Vec<String>, String> {
    let sys = "You suggest ideas for short videos. Each is a working title under 60 characters for one specific video a beginner could make. No hashtags, no emoji, no numbers or records you can't be sure of, no real people. Reply with JSON only: {\"ideas\": [strings]}.";
    let ask = format!("NICHE: {niche}\nWRITE IN: {language}\nHOW MANY: {count}\nWHAT THE PERSON SAID THEY LIKE:\n{said}");
    let ep = router::editor_endpoint(None);
    let (v, _) = tokio::time::timeout(Duration::from_secs(90), router::chat_json(json!([{"role": "system", "content": sys}, {"role": "user", "content": ask}]), &ep, 0.9, None)).await.map_err(|_| "It took too long.".to_string())??;
    let mut out: Vec<String> = Vec::new();
    for s in v["ideas"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let s = s.trim().trim_matches(['"', '-', ' ']).to_string();
        if (4..=90).contains(&s.chars().count()) && !out.contains(&s) {
            out.push(s);
        }
    }
    out.truncate(count);
    if out.is_empty() { Err("It didn't come up with anything.".into()) } else { Ok(out) }
}

fn plan_note(p: &Value) -> String {
    let l = |k: &str| p[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
    let s = |k: &str| p[k].as_str().unwrap_or("").to_string();
    let links = if p["known"] == true { format!("How to make them: [[{}]].\n", s("niche")) } else { "Start with [[Finding a niche]] and [[The first seconds]].\n".into() };
    format!(
        "**Making:** {} ({})\n**Posting on:** {}\n**Language:** {}\n**Pace:** {} videos a week, on {}\n\nWhy this one: {}\n\n{links}\n## First videos\n{}\n\n## About text\n{}\n\n## Picture idea\n{}\n\n## The next ten videos\n1. Make the first three before you post any.\n2. Post them on your days, at a time you can keep. Nobody can tell you the best hour yet, and your own numbers will after about twenty videos.\n3. Change one thing at a time: the first line, then the length, then the topic.\n4. Paste your channel's link on the Numbers page. It starts pointing out patterns once there's enough to go on.\n\nThis note is yours. Change anything.\n",
        s("niche"), s("makes"), l("platform_names").join(", "), s("language_name"), p["per_week"], l("days").join(", "), s("why"),
        l("ideas").iter().map(|i| format!("- [ ] {i}")).collect::<Vec<_>>().join("\n"), s("bio"), s("picture")
    )
}

pub async fn begin(a: Answers) -> Result<Value, String> {
    let pace = PACES.iter().find(|p| p.0 == a.time).unwrap_or(&PACES[0]);
    let own = if a.have { "Stream clips".to_string() } else { a.niche.split_whitespace().collect::<Vec<_>>().join(" ") };
    if own.chars().count() > 60 {
        return Err("Describe your niche in a few words.".into());
    }
    let (note, why) = if own.is_empty() {
        let (n, w) = pick_niche(pace.0).await;
        (Some(n), w)
    } else {
        (library::niches().into_iter().find(|n| n.title.eq_ignore_ascii_case(&own)), "You picked it.".to_string())
    };
    let niche = note.as_ref().map(|n| n.title.clone()).unwrap_or(own);
    let mut platforms: Vec<(&str, &str)> = PLATFORMS.iter().copied().filter(|p| a.platforms.iter().any(|x| x == p.0)).collect();
    if platforms.is_empty() {
        // Counts are public on these two, so the Numbers page works straight away.
        platforms = PLATFORMS[..2].to_vec();
    }
    let (lang, lang_name) = picked(&a.language, LANGUAGES).unwrap_or(LANGUAGES[0]);
    let words = note.as_ref().map(|n| list(n, "words")).filter(|w| !w.is_empty()).unwrap_or_else(|| {
        let first: String = niche.split(' ').next().unwrap_or("Clip").chars().take(14).collect();
        vec![first]
    });
    let name = a.name.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(50).collect::<String>();
    let name = if name.is_empty() && a.have { my_clips() } else if name.is_empty() { names(&words, db::now_f64() as u64).into_iter().next().unwrap_or("My channel".into()) } else { name };
    let ideas = note.as_ref().map(|n| list(n, "ideas")).filter(|i| !i.is_empty()).unwrap_or_else(|| own_ideas(&niche));
    let blurb = note.as_ref().map(|n| text(n, "blurb")).filter(|b| !b.is_empty()).unwrap_or_else(|| format!("Short videos about {}", niche.to_lowercase()));
    let slug = free_slug(&name);
    let plan = json!({
        "slug": slug, "name": name, "niche": niche, "known": note.is_some(),
        "makes": note.as_ref().map(|n| text(n, "makes")).filter(|m| !m.is_empty()).unwrap_or("Short videos".into()), "why": why,
        "platforms": platforms.iter().map(|p| p.0).collect::<Vec<_>>(), "platform_names": platforms.iter().map(|p| p.1).collect::<Vec<_>>(),
        "language": lang, "language_name": lang_name, "pace": pace.0, "per_week": pace.2, "days": pace.3, "ideas": ideas,
        "bio": format!("{blurb}. New videos {}.", if pace.2 == 7 { "every day".to_string() } else { format!("{} times a week", if pace.2 == 2 { "two" } else { "four" }) }),
        "picture": format!("One simple shape that says \"{}\", two strong colours, no words. Check you can still tell what it is at the size of a fingernail.", niche.to_lowercase()),
    });
    let pipeline = note.as_ref().map(|n| text(n, "pipeline")).filter(|p| !p.is_empty()).unwrap_or("vod_clip".into());
    let ids: Vec<String> = platforms.iter().map(|p| p.0.to_string()).collect();
    vault::ensure_channel_vault(&slug, &name, &niche, &pipeline, &ids, if niche == "Stream clips" { "split_facecam" } else { "full_action" });
    let mut prof = vault::load_channel_profile(&slug);
    prof["language"] = json!(lang);
    if !a.have {
        prof["bio"] = plan["bio"].clone();
        prof["plan"] = plan.clone();
    }
    vault::save_channel_profile(&slug, &prof)?;
    if !a.have {
        save_plan(&slug, &plan)?;
    }
    save_env_updates(&HashMap::from([("ONBOARDING_COMPLETED".to_string(), "true".to_string())]))?;
    Ok(plan)
}

fn save_plan(slug: &str, plan: &Value) -> Result<(), String> {
    let p = vault::channel_dir(slug).join("Your plan.md");
    let front = "---\nkind: yours\ntags: [plan]\n---\n";
    std::fs::write(p, format!("{front}# Your plan\n\n{}", plan_note(plan))).map_err(|e| e.to_string())
}

/// Swap the ideas for freshly written ones, in the channel's own language.
pub async fn more_ideas(slug: &str) -> Result<Value, String> {
    let mut prof = vault::load_channel_profile(slug);
    if !vault::channel_dir(slug).exists() {
        return Err("That channel is gone.".into());
    }
    let mut plan = if prof["plan"].is_object() { prof["plan"].clone() } else { json!({}) };
    let niche = plan["niche"].as_str().or(prof["niche"].as_str()).unwrap_or("short videos").to_string();
    let ideas = written(&niche, plan["language_name"].as_str().unwrap_or("English"), 8, &crate::stats::said(slug, 12)).await.map_err(|e| {
        tracing::info!(error = %e, "no new ideas");
        if crate::brain::chosen() == "local" { "The AI on this computer isn't ready. Install it on the setup page, or pick another one under Writing AI.".to_string() } else { crate::brain::plain(&e) }
    })?;
    plan["ideas"] = json!(ideas);
    if plan["slug"].is_string() {
        let edited = std::fs::read_to_string(vault::channel_dir(slug).join("Your plan.md")).is_ok_and(|t| !t.contains(&plan_note(&prof["plan"])));
        prof["plan"] = plan.clone();
        vault::save_channel_profile(slug, &prof)?;
        // Their own edits to the note win over ours.
        if !edited {
            save_plan(slug, &plan)?;
        }
    }
    Ok(plan)
}

/// What this computer can do, in words. `shares` is a Mac whose graphics side can use all the memory.
fn computer(rep: &Value, hw: &Value, shares: bool) -> Value {
    let gb = |v: &Value| v.as_f64().unwrap_or(0.0).round() as i64;
    let (ram, vram) = (gb(&hw["memory"]["total_gb"]), hw["total_vram_gb"].as_f64().unwrap_or(0.0));
    let can = if vram >= 7.5 || (shares && ram >= 28) {
        "Fast enough for everything, with the AI running right here."
    } else if ram >= 12 {
        "Good for making clips. The AI runs here too, but takes its time."
    } else {
        "Fine for making clips. The AI would be slow here, so CutLoop works without it, or you can use one online."
    };
    let os = match hw["os"].as_str().unwrap_or("") { "windows" => "Windows", "macos" => "Mac", "linux" => "Linux", _ => "This computer" };
    // Only NVIDIA's cards are looked for, so that's all there is to say. No Mac has one.
    let gpu = hw["gpus"][0]["name"].as_str().or((os != "Mac").then_some("no NVIDIA card found"));
    json!({"os": os, "cores": hw["cpu"]["logical_cores"], "ram_gb": ram, "gpu": gpu, "free_gb": gb(&rep["free_disk_gb"]), "can": can, "small": vram < 7.5 && ram < 12})
}

/// Whether the AI's box starts ticked, and what's said next to it. `download_mb` is all of it, and
/// `model_mb` only the model.
fn ai_offer(pc: &Value, vram: f64, shares: bool, own_ai: bool, model_mb: f64, download_mb: f64) -> (bool, &'static str) {
    let gb = model_mb / 1000.0;
    if own_ai {
        (false, "You already use another AI, and it stays in charge. This adds a free one that runs here.")
    } else if pc["free_gb"].as_f64().unwrap_or(0.0) * 1000.0 <= download_mb * 1.3 + 5000.0 {
        (false, "Free and private, but it needs more room than this disk has free.")
    } else if pc["small"] == true {
        (false, "Free and private, but slow on this computer. CutLoop works without it.")
    } else if gb > 7.0 && !shares && vram < gb {
        (false, "Free and private, but this one is big, and slow on this computer. CutLoop works without it.")
    } else {
        (true, "Free and private. Writes titles and answers your questions.")
    }
}

async fn api_start() -> Response {
    let (rep, hw) = tokio::join!(installer::component_report(), onboarding::scan_hardware());
    let shares = onboarding::shares_memory();
    let pc = computer(&rep, &hw, shares);
    let niches: Vec<Value> = library::niches().iter().map(|n| json!({"title": n.title, "blurb": text(n, "blurb"), "effort": text(n, "effort"), "names": names(&list(n, "words"), 0)})).collect();
    // On a Mac, the video engine and the listener come through Homebrew.
    let needs_brew = rep["os"] == "macos" && rep["brew"] != true
        && rep["components"].as_array().into_iter().flatten().any(|c| c["installed"] != true && (c["id"] == "ffmpeg" || c["id"] == "whisper"));
    let s = load_settings();
    // Without Homebrew the listener counts as unsupported, but it's listed so one press gets it afterwards.
    let tools: Vec<Value> = rep["components"].as_array().into_iter().flatten().filter(|c| c["installed"] != true && c["id"] != "cloudflared")
        .filter(|c| c["supported"] == true || (needs_brew && c["id"] == "whisper"))
        .map(|c| {
            let id = c["id"].as_str().unwrap_or("");
            let (name, need) = match id {
                "ffmpeg" => ("Video engine", "must"), "yt_dlp" => ("Link downloader", "must"), "whisper" => ("Listener, for captions", "must"),
                "ollama" => ("AI engine", "ai"), "models" => ("AI models", "ai"), _ => ("Obsidian, to read your notes", "extra"),
            };
            json!({"id": id, "name": name, "need": need, "mb": c["approx_mb"]})
        })
        .collect();
    let mb = |id: &str| tools.iter().find(|t| t["id"] == id).and_then(|t| t["mb"].as_f64()).unwrap_or(0.0);
    let (on, why) = ai_offer(&pc, hw["total_vram_gb"].as_f64().unwrap_or(0.0), shares, installer::own_ai(&s), mb("models"), mb("ollama") + mb("models"));
    Json(json!({
        "done": s.onboarding_completed, "pc": pc, "tools": tools, "ai": {"on": on, "why": why}, "niches": niches,
        "needs_brew": needs_brew,
        "platforms": PLATFORMS.iter().map(|p| json!({"id": p.0, "name": p.1})).collect::<Vec<_>>(),
        "languages": LANGUAGES.iter().map(|p| json!({"id": p.0, "name": p.1})).collect::<Vec<_>>(),
        "paces": PACES.iter().map(|p| json!({"id": p.0, "name": p.1, "per_week": p.2})).collect::<Vec<_>>(),
    }))
    .into_response()
}

fn bad(m: String) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": m}))).into_response()
}

async fn api_begin(Json(a): Json<Answers>) -> Response {
    match begin(a).await {
        Ok(p) => Json(json!({"ok": true, "plan": p})).into_response(),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct Which {
    slug: String,
}

async fn api_ideas(Json(w): Json<Which>) -> Response {
    match more_ideas(&vault::slugify(&w.slug)).await {
        Ok(p) => Json(json!({"ok": true, "plan": p})).into_response(),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
struct NameReq {
    #[serde(default)]
    niche: String,
    #[serde(default)]
    seed: u64,
}

async fn api_names(Query(n): Query<NameReq>) -> Response {
    let words = library::niches().into_iter().find(|x| x.title.eq_ignore_ascii_case(n.niche.trim())).map(|x| list(&x, "words")).unwrap_or_else(|| {
        let own: String = n.niche.split_whitespace().next().unwrap_or("Clip").chars().filter(|c| c.is_alphanumeric()).take(14).collect();
        let mut c = own.chars();
        vec![c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or("Clip".into()), "Tiny".into(), "Bright".into(), "Odd".into()]
    });
    Json(json!({"names": names(&words, n.seed)})).into_response()
}

pub fn routes() -> Router {
    Router::new().route("/api/start", get(api_start).post(api_begin)).route("/api/start/names", get(api_names)).route("/api/start/ideas", post(api_ideas))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_about_a_computer_is_true() {
        let rep = json!({"free_disk_gb": 500.0});
        let pc = |os: &str, ram: f64, vram: f64, shares| {
            let gpus = if vram > 0.0 { json!([{"name": "NVIDIA something"}]) } else { json!([]) };
            computer(&rep, &json!({"os": os, "memory": {"total_gb": ram}, "gpus": gpus, "total_vram_gb": vram}), shares)
        };
        let fast = |v: &Value| v["can"].as_str().unwrap().starts_with("Fast");
        // It may well have a card, only not one CutLoop can see.
        let radeon = pc("windows", 31.7, 0.0, false);
        assert_eq!(radeon["gpu"], "no NVIDIA card found");
        assert!(!fast(&radeon));
        assert!(fast(&pc("windows", 15.8, 8.0, false)) && fast(&pc("macos", 32.0, 0.0, true)));
        assert!(pc("macos", 32.0, 0.0, true)["gpu"].is_null(), "no Mac has one, so it isn't missing");

        // A big model is only ticked where it runs well.
        let ticked = |pc: &Value, vram, shares, own, model_mb: f64| ai_offer(pc, vram, shares, own, model_mb, model_mb + 1200.0).0;
        assert!(ticked(&radeon, 0.0, false, false, 3320.0) && !ticked(&radeon, 0.0, false, false, 15630.0));
        assert!(ticked(&pc("macos", 32.0, 0.0, true), 0.0, true, false, 15630.0));
        assert!(ticked(&pc("windows", 32.0, 24.0, false), 24.0, false, false, 17770.0));
        assert!(!ticked(&pc("windows", 128.0, 8.0, false), 8.0, false, false, 22620.0), "it doesn't fit that card");
        assert!(!ticked(&pc("windows", 7.8, 0.0, false), 0.0, false, false, 1930.0), "a small computer");
        assert!(!ticked(&radeon, 0.0, false, true, 3320.0), "somebody with their own AI");
        let full = computer(&json!({"free_disk_gb": 8.0}), &json!({"memory": {"total_gb": 32.0}}), false);
        assert!(!ticked(&full, 0.0, false, false, 3320.0), "no room for it");
    }

    #[test]
    fn names_are_different_from_each_other() {
        let w: Vec<String> = ["Gear", "Piston", "Torque"].map(String::from).to_vec();
        for seed in 0..50 {
            let n = names(&w, seed);
            assert_eq!(n.len(), 6, "{n:?}");
            assert_eq!(n.iter().collect::<std::collections::HashSet<_>>().len(), 6);
        }
        assert!(names(&[], 1).is_empty());
        assert_eq!(names(&["Solo".into()], 3).len(), 6);
    }

    #[test]
    fn a_little_time_never_gets_a_lot_of_work() {
        assert!(fits("little", "little") && !fits("some", "little") && !fits("lot", "some") && fits("lot", "lot") && fits("some", "lot"));
    }

    #[test]
    fn made_up_ideas_start_with_a_capital() {
        for i in own_ideas("Old Radios") {
            assert!(i.chars().next().unwrap().is_uppercase(), "{i}");
            assert!(i.to_lowercase().contains("old radios"));
        }
    }
}
