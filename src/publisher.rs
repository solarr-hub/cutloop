//! One-click multi-platform packaging & publishing (YouTube Shorts, TikTok, Instagram Reels).
//!
//! * Generates platform-tailored titles / descriptions / hashtags from the clip transcript +
//!   channel Taste Vault (local editor LLM, deterministic keyword fallback), enforcing each
//!   platform's limits.
//! * Picks the sharpest thumbnail frame, builds a ready-to-post bundle (`.zip`: video,
//!   thumbnail, captions `.srt`, per-platform copy, `metadata.json`).
//! * Optional push targets when the user supplies credentials: signed webhook, YouTube Data API
//!   v3 resumable upload (OAuth refresh token, default `private`), and Buffer (experimental).

use crate::auth::now_sec;
use crate::captions::{self, CaptionStyle, Segment, Word};
use crate::config::{exports_dir, load_settings};
use crate::db::{self, ClipRecord};
use crate::jobs::JobCtx;
use crate::posting::base;
use crate::router::{chat_json, editor_endpoint};
use crate::script::Edits;
use crate::vault::{get_compiled_context, load_channel_profile, slugify};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PLATFORMS: &[&str] = &["youtube_shorts", "tiktok", "instagram_reels"];

struct Limits {
    title: usize,
    body: usize,
    tags_min: usize,
    tags_max: usize,
}

fn limits(platform: &str) -> Limits {
    match platform {
        "youtube_shorts" => Limits { title: 100, body: 5000, tags_min: 3, tags_max: 5 },
        "tiktok" => Limits { title: 0, body: 2200, tags_min: 3, tags_max: 6 },
        _ => Limits { title: 0, body: 2200, tags_min: 5, tags_max: 15 },
    }
}

const STOP: &[&str] = &[
    "the", "and", "you", "that", "this", "with", "for", "are", "was", "but", "not", "have", "what", "just", "like", "your", "they", "from", "all", "can",
    "out", "get", "got", "its", "it's", "i'm", "dont", "don't", "there", "then", "when", "about", "would", "could", "into", "gonna", "yeah", "okay",
    "really", "right", "here", "know", "think", "going", "one", "some", "them", "were", "been", "has", "his", "her", "him", "our", "who", "how",
    "why", "very", "too", "now", "see", "say", "said", "let", "lets", "let's", "well", "also", "because", "than", "more", "way",
];

/// Most frequent meaningful words (≥ 4 chars, stopwords removed, profanity skipped).
pub fn extract_keywords(text: &str, k: usize) -> Vec<String> {
    let style = CaptionStyle::default();
    let mut counts: Vec<(String, usize)> = Vec::new();
    for raw in text.split_whitespace() {
        let t = captions::normalize_token(raw);
        if t.len() < 4 || STOP.contains(&t.as_str()) || t.chars().all(|c| c.is_ascii_digit()) || captions::is_profane(&t, &style) {
            continue;
        }
        match counts.iter_mut().find(|(w, _)| *w == t) {
            Some((_, c)) => *c += 1,
            None => counts.push((t, 1)),
        }
    }
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    counts.into_iter().take(k).map(|(w, _)| w).collect()
}

pub fn normalize_hashtag(raw: &str) -> Option<String> {
    let body: String = raw.trim().trim_start_matches('#').chars().filter(|c| c.is_alphanumeric() || *c == '_').take(30).collect();
    if body.is_empty() || body.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("#{body}"))
}

/// Truncate at a word boundary with an ellipsis (character-safe).
pub fn truncate_words(s: &str, max: usize) -> String {
    let s = s.trim();
    if max == 0 || s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    let trimmed = match cut.rfind(' ') {
        Some(i) if i > max / 2 => cut[..i].to_string(),
        _ => cut,
    };
    format!("{}…", trimmed.trim_end_matches([',', '.', ' ', '-']))
}

/// YouTube turns down any title or description with `<` or `>` in it. A typed heart stays a heart.
pub(crate) fn no_brackets(text: &str) -> String {
    let mut parts = text.split("<3");
    let mut out = parts.next().unwrap_or("").to_string();
    for after in parts {
        // "<30 seconds" is a number, not a heart.
        out.push(if after.starts_with(|c: char| c.is_ascii_digit()) { '3' } else { '\u{2665}' });
        out.push_str(after);
    }
    out.replace(['<', '>'], "")
}

/// Enforce one platform's limits on `{title, description, hashtags}`.
pub fn enforce_limits(platform: &str, pkg: &Value, fallback_tags: &[String]) -> Value {
    let lim = limits(platform);
    let mut seen = HashSet::new();
    let mut tags: Vec<String> = pkg["hashtags"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_str()).filter_map(normalize_hashtag).collect())
        .unwrap_or_default();
    if platform == "youtube_shorts" && !tags.iter().any(|t| t.eq_ignore_ascii_case("#shorts")) {
        tags.insert(0, "#Shorts".into());
    }
    for f in fallback_tags {
        if tags.len() >= lim.tags_min {
            break;
        }
        if let Some(t) = normalize_hashtag(f) {
            tags.push(t);
        }
    }
    tags.retain(|t| seen.insert(t.to_lowercase()));
    tags.truncate(lim.tags_max);
    let tag_line = tags.join(" ");
    let title = if lim.title > 0 { truncate_words(pkg["title"].as_str().unwrap_or(""), lim.title) } else { String::new() };
    let room = lim.body.saturating_sub(tag_line.chars().count() + 2);
    let desc = truncate_words(pkg["description"].as_str().unwrap_or(""), room);
    let caption = if desc.is_empty() { tag_line.clone() } else { format!("{desc}\n\n{tag_line}") };
    json!({"platform": platform, "title": title, "description": desc, "hashtags": tags, "caption": caption})
}

fn niche_tags(profile: &Value) -> Vec<String> {
    let mut out: Vec<String> = profile["publishing"]["default_hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
    for w in profile["niche"].as_str().unwrap_or("").split(['/', ',', '&']) {
        let t: String = w.split_whitespace().collect();
        if !t.is_empty() {
            out.push(t);
        }
    }
    out.push("viral".into());
    out
}

/// A clip's title for a post. "My stream @1:02:33" and "My stream #2" only say where a clip came
/// from, so the best line somebody said goes first. A title a person typed is left alone.
fn post_title(clip: &ClipRecord) -> String {
    let label = crate::titles::without_time(clip.title.trim());
    let bare = label.rsplit_once(" #").filter(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).map_or(label, |(t, _)| t.trim());
    if bare != clip.title.trim() || bare.is_empty() {
        let m = crate::titles::material(clip);
        if (m.stream.is_empty() || m.stream.starts_with(bare))
            && let Some(t) = crate::titles::best(&m)
        {
            return t;
        }
    }
    label.to_string()
}

/// What's spoken in a clip, as a code like "es". Empty means English, or that nobody knows.
fn language(clip: &ClipRecord) -> String {
    let heard = clip.vl_report["render"]["captions"]["language"].as_str().and_then(captions::language_code).map(String::from);
    heard.or_else(|| captions::language_of(Path::new(&clip.source_path))).unwrap_or_default()
}

fn has_slur(text: &str, lang: &str) -> bool {
    text.split_whitespace().any(|w| captions::is_slur(w, lang))
}

/// Deterministic package when no LLM is reachable.
pub fn fallback_package(clip: &ClipRecord, transcript: &str, profile: &Value) -> Value {
    let lang = language(clip);
    let mut kws = extract_keywords(transcript, 8);
    let rude = CaptionStyle { language: lang.clone(), ..Default::default() };
    kws.retain(|w| !captions::is_profane(w, &rude));
    let mut tags: Vec<String> = kws.iter().take(5).cloned().collect();
    tags.extend(niche_tags(profile));
    let hook = Some(captions::join_words(transcript.split_whitespace().flat_map(captions::pieces).take(18))).filter(|h| !has_slur(h, &lang)).unwrap_or_default();
    let title = Some(post_title(clip)).filter(|t| !t.is_empty()).or_else(|| kws.first().cloned()).unwrap_or_else(|| "New clip".into());
    let desc = if hook.is_empty() { title.clone() } else { format!("{hook}…") };
    let base = json!({"title": title, "description": desc, "hashtags": tags});
    let mut platforms = serde_json::Map::new();
    for p in PLATFORMS {
        platforms.insert((*p).into(), enforce_limits(p, &base, &tags));
    }
    json!({"engine": "deterministic-fallback", "platforms": platforms})
}

/// The words of a finished clip as its captions spell them, and what counts as swearing in it.
async fn spoken(clip: &ClipRecord) -> Option<(Vec<Word>, CaptionStyle)> {
    let (video, stream) = (Path::new(&clip.export_path), Path::new(&clip.source_path));
    if !video.is_file() || !captions::stt_configured() {
        return None;
    }
    let mut edits = Edits::of(&clip.plan);
    let kept: Vec<Segment> = serde_json::from_value(clip.vl_report["render"]["kept"].clone()).unwrap_or_default();
    let (t, words) = if !kept.is_empty() && stream.is_file() {
        // What the captions were made from. It was heard then, so this doesn't listen again.
        let from = kept.iter().map(|s| s.src_start).fold(f64::MAX, f64::min);
        let to = kept.iter().map(|s| s.src_end).fold(0.0, f64::max);
        let t = captions::transcribe_part(stream, from, to).await.ok()?;
        let words = captions::map_words_to_timeline(&captions::without_tails(edits.respell(&t.words)), &kept);
        (t, words)
    } else {
        let t = captions::transcribe(video).await.ok()?;
        // Fixes are kept on the stream's clock, and these words are on the clip's.
        edits.fix = edits.fix.into_iter().filter_map(|f| captions::map_words_to_timeline(&[Word { start: f.at, end: f.at + 0.1, text: f.text }], &kept).pop()).map(|w| crate::script::Fix { at: w.start, text: w.text }).collect();
        let words = edits.respell(&t.words);
        (t, words)
    };
    let mut style = CaptionStyle::from_value(&clip.plan["captions"]);
    style.language = captions::language_code(&t.language).map(String::from).unwrap_or_else(|| language(clip));
    edits.allow(&mut style);
    Some((words, style))
}

/// What was said, for writing a post from. Swearing is starred out like in the captions. Slurs stay
/// as they are, so whoever uses this can see and refuse them.
async fn clip_transcript(clip: &ClipRecord) -> String {
    let Some((words, style)) = spoken(clip).await else { return String::new() };
    let shown = |w: &Word| if captions::is_profane(&w.text, &style) && !captions::is_slur(&w.text, &style.language) { captions::mask_word(w.text.trim()) } else { w.text.clone() };
    let texts: Vec<String> = words.iter().map(shown).collect();
    captions::join_words(texts.iter().map(String::as_str))
}

pub async fn generate_package(clip: &ClipRecord, ctx: &JobCtx) -> Value {
    let profile = load_channel_profile(&clip.channel_slug);
    ctx.progress(10.0, "Transcribing clip for copywriting...");
    let (transcript, lang) = (clip_transcript(clip).await, language(clip));
    let vault = get_compiled_context(&clip.channel_slug, &format!("{} titles hashtags", clip.title));
    let ep = editor_endpoint(Some(&profile));
    ctx.progress(40.0, &format!("Writing platform copy with {}...", ep.model));
    let sys = format!("You are CutLoop's short-form packaging strategist. Write honest copy that makes people stop scrolling. {} Return STRICT JSON: {{\"youtube_shorts\":{{\"title\":\"<=70 chars\",\"description\":\"...\",\"hashtags\":[\"#..\"]}},\"tiktok\":{{\"description\":\"caption\",\"hashtags\":[]}},\"instagram_reels\":{{\"description\":\"caption\",\"hashtags\":[]}}}}", crate::titles::RULES);
    let user = format!(
        "CHANNEL: {} ({})\nCLIP TITLE: {}\nTASTE VAULT:\n{}\n\nTRANSCRIPT:\n{}",
        profile["display_name"].as_str().unwrap_or(&clip.channel_slug),
        profile["niche"].as_str().unwrap_or(""),
        clip.title,
        vault.chars().take(1800).collect::<String>(),
        if transcript.is_empty() { "(no transcript available)".to_string() } else { transcript.split_whitespace().filter(|w| !captions::is_slur(w, &lang)).collect::<Vec<_>>().join(" ").chars().take(3000).collect() }
    );
    let fallback = fallback_package(clip, &transcript, &profile);
    let mut pkg = match chat_json(json!([{"role": "system", "content": sys}, {"role": "user", "content": user}]), &ep, 0.6, None).await {
        Ok((parsed, _)) => {
            let mut platforms = serde_json::Map::new();
            for p in PLATFORMS {
                let fb_tags: Vec<String> = fallback["platforms"][*p]["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
                let own = &parsed[*p];
                let texts = [&own["title"], &own["description"]].into_iter().chain(own["hashtags"].as_array().into_iter().flatten());
                let clean = !texts.filter_map(Value::as_str).any(|t| has_slur(t, &lang));
                let src = if own.is_object() && clean { own.clone() } else { fallback["platforms"][*p].clone() };
                let mut merged = src.clone();
                if merged["title"].as_str().unwrap_or("").is_empty() {
                    merged["title"] = fallback["platforms"][*p]["title"].clone();
                }
                platforms.insert((*p).into(), enforce_limits(p, &merged, &fb_tags));
            }
            json!({"engine": format!("{}:{}", ep.name, ep.model), "platforms": platforms})
        }
        Err(_) => fallback,
    };
    ctx.progress(75.0, "Selecting the sharpest thumbnail frame...");
    if let Some(t) = pick_thumbnail(clip).await {
        pkg["thumbnail"] = json!(t.file_name().map(|n| n.to_string_lossy().to_string()));
    }
    pkg["clip_id"] = json!(clip.id);
    pkg["version"] = json!(clip.version);
    pkg["transcript_chars"] = json!(transcript.chars().count());
    pkg["generated_at"] = json!(chrono::Utc::now().to_rfc3339());
    pkg
}

pub fn thumbnail_path(clip: &ClipRecord) -> PathBuf {
    let e = Path::new(&clip.export_path);
    let stem = e.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| clip.id.clone());
    e.with_file_name(format!("{stem}_thumb.jpg"))
}

/// Grab 6 candidate frames, keep the sharpest one as a full-res 1080x1920 JPEG.
pub async fn pick_thumbnail(clip: &ClipRecord) -> Option<PathBuf> {
    let src = PathBuf::from(&clip.export_path);
    if !src.is_file() {
        return None;
    }
    let dur = clip.probes["video"]["duration_sec"].as_f64().unwrap_or(10.0).max(1.0);
    let tmp = tempfile::tempdir().ok()?;
    let mut best: Option<(f64, f64)> = None;
    for i in 0..6 {
        let t = (dur * (0.08 + 0.16 * i as f64)).min(dur - 0.2).max(0.0);
        let p = tmp.path().join(format!("c{i}.jpg"));
        let ok = crate::util::tokio_cmd("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.2}"), "-i"])
            .arg(&src)
            .args(["-frames:v", "1", "-vf", "scale=-2:480"])
            .arg(&p)
            .kill_on_drop(true)
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            continue;
        }
        let p2 = p.clone();
        if let Some(s) = tokio::task::spawn_blocking(move || crate::probes::image_sharpness(&p2)).await.ok().flatten()
            && best.map(|b| s > b.0).unwrap_or(true) {
                best = Some((s, t));
            }
    }
    let (_, t) = best?;
    let out = thumbnail_path(clip);
    let ok = crate::util::tokio_cmd("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.2}"), "-i"])
        .arg(&src)
        .args(["-frames:v", "1", "-q:v", "2"])
        .arg(&out)
        .kill_on_drop(true)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    ok.then_some(out)
}

pub async fn job_package(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let clip_id = payload["clip_id"].as_str().ok_or("clip_id missing")?;
    let clip = db::get_clip(clip_id).ok_or("Clip not found")?;
    let pkg = generate_package(&clip, ctx).await;
    db::save_package(clip_id, &pkg)?;
    Ok(json!({"package": pkg, "engine": pkg["engine"], "summary": format!("Packaged {clip_id} for {} platforms", PLATFORMS.len())}))
}

fn platform_text(p: &Value) -> String {
    let title = p["title"].as_str().unwrap_or("");
    let caption = p["caption"].as_str().unwrap_or("");
    if title.is_empty() { format!("{caption}\n") } else { format!("TITLE:\n{title}\n\nDESCRIPTION:\n{caption}\n") }
}

pub fn bundle_dir(clip: &ClipRecord) -> PathBuf {
    exports_dir().join(slugify(&clip.channel_slug)).join("bundles").join(format!("{}_v{}", clip.id, clip.version))
}

/// Write the ready-to-post bundle folder + `.zip`. Returns the zip path.
pub async fn build_bundle(clip: &ClipRecord, pkg: &Value) -> Result<PathBuf, String> {
    let dir = bundle_dir(clip);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let video = Path::new(&clip.export_path);
    if !video.is_file() {
        return Err("Rendered video missing".into());
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let vdest = dir.join("video.mp4");
    std::fs::copy(video, &vdest).map_err(|e| format!("Copy video failed: {e}"))?;
    files.push(("video.mp4".into(), vdest));
    let thumb = thumbnail_path(clip);
    if thumb.is_file() {
        let t = dir.join("thumbnail.jpg");
        std::fs::copy(&thumb, &t).map_err(|e| e.to_string())?;
        files.push(("thumbnail.jpg".into(), t));
    }
    if let Some((words, style)) = spoken(clip).await {
        let srt = dir.join("captions.srt");
        std::fs::write(&srt, captions::build_srt(&words, &style)).map_err(|e| e.to_string())?;
        files.push(("captions.srt".into(), srt));
    }
    for p in PLATFORMS {
        let f = dir.join(format!("{p}.txt"));
        std::fs::write(&f, platform_text(&pkg["platforms"][*p])).map_err(|e| e.to_string())?;
        files.push((format!("{p}.txt"), f));
    }
    let meta = dir.join("metadata.json");
    let meta_v = json!({"clip_id": clip.id, "version": clip.version, "channel": clip.channel_slug, "title": clip.title, "package": pkg, "probes": clip.probes});
    std::fs::write(&meta, serde_json::to_string_pretty(&meta_v).unwrap_or_default()).map_err(|e| e.to_string())?;
    files.push(("metadata.json".into(), meta));

    let zip_path = dir.with_extension("zip");
    let zp = zip_path.clone();
    tokio::task::spawn_blocking(move || write_zip(&zp, &files)).await.map_err(|e| e.to_string())??;
    Ok(zip_path)
}

fn write_zip(path: &Path, files: &[(String, PathBuf)]) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut zw = zip::ZipWriter::new(f);
    for (name, p) in files {
        // Video is already compressed — store it; deflate the small text files.
        let method = if name.ends_with(".mp4") || name.ends_with(".jpg") { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
        let opts = zip::write::SimpleFileOptions::default().compression_method(method).large_file(true);
        zw.start_file(name.as_str(), opts).map_err(|e| e.to_string())?;
        let mut src = std::fs::File::open(p).map_err(|e| e.to_string())?;
        std::io::copy(&mut src, &mut zw).map_err(|e| e.to_string())?;
    }
    zw.finish().map_err(|e| e.to_string())?.flush().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Signed public media links (for webhooks / Buffer, which cannot log in)
// ---------------------------------------------------------------------------

fn signing_key() -> String {
    let s = load_settings();
    if !s.session_secret.is_empty() {
        s.session_secret
    } else if !s.publish_webhook_secret.is_empty() {
        s.publish_webhook_secret
    } else {
        format!("cutloop-{}", s.password_salt)
    }
}

pub fn media_signature(key: &str, clip_id: &str, kind: &str, version: i64, exp: u64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC key");
    mac.update(format!("{clip_id}|{kind}|{version}|{exp}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn verify_media_signature(clip_id: &str, kind: &str, version: i64, exp: u64, sig: &str) -> bool {
    exp > now_sec() && crate::auth::constant_time_eq(media_signature(&signing_key(), clip_id, kind, version, exp).as_bytes(), sig.as_bytes())
}

/// `{PUBLIC_BASE_URL}/public/media/{clip}/{video|thumb}?v=&exp=&sig=` valid for `ttl` seconds.
pub fn signed_media_url(clip: &ClipRecord, kind: &str, ttl: u64) -> Option<String> {
    let base = load_settings().public_base_url;
    if base.is_empty() {
        return None;
    }
    let exp = now_sec() + ttl;
    let sig = media_signature(&signing_key(), &clip.id, kind, clip.version, exp);
    Some(format!("{base}/public/media/{}/{kind}?v={}&exp={exp}&sig={sig}", clip.id, clip.version))
}

// ---------------------------------------------------------------------------
// Push targets
// ---------------------------------------------------------------------------

fn http(timeout: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(timeout)).build().map_err(|e| e.to_string())
}

/// The Studio's own send buttons go around the posting queue, so look there first.
fn not_there_yet(clip: &ClipRecord, which: impl Fn(&db::SocialAccount) -> bool) -> Result<(), String> {
    match db::list_social_accounts(Some(&clip.channel_slug)).into_iter().find(|a| which(a) && db::has_live_post(&clip.id, &a.id)) {
        Some(a) => Err(format!("This clip is already lined up or posted on {}. Look in Schedule first, so it doesn't go out twice.", a.account_name)),
        None => Ok(()),
    }
}

/// Did this clip already go to this account, from the queue or from the Studio's own buttons?
pub(crate) fn already_there(clip_id: &str, acc: &db::SocialAccount) -> bool {
    if db::has_live_post(clip_id, &acc.id) {
        return true;
    }
    let Some(place) = crate::posting::place(acc) else { return false };
    db::list_publications(clip_id).iter().filter(|p| p["status"] == "ok").any(|p| match p["target"].as_str() {
        Some("youtube") => place == "youtube",
        Some("buffer") => p["response"]["results"].as_array().into_iter().flatten().any(|r| r["ok"] == true && r["platform"].as_str().is_some_and(|n| n.starts_with(place))),
        _ => false,
    })
}

/// The Studio's webhook button.
pub async fn push_webhook(clip: &ClipRecord, pkg: &Value) -> Result<Value, String> {
    // Accounts with their own address go somewhere else.
    let same = |a: &db::SocialAccount| {
        let creds: Value = crate::auth::decrypt_secret(&a.credentials_enc).ok().and_then(|c| serde_json::from_str(&c).ok()).unwrap_or(Value::Null);
        matches!(a.platform.as_str(), "webhook" | "n8n" | "zapier") && creds["webhook_url"].as_str().unwrap_or("").trim().is_empty()
    };
    not_there_yet(clip, same)?;
    send_webhook(clip, pkg).await
}

async fn send_webhook(clip: &ClipRecord, pkg: &Value) -> Result<Value, String> {
    let s = load_settings();
    if s.publish_webhook_url.is_empty() {
        return Err("Set PUBLISH_WEBHOOK_URL in Providers to use the webhook publisher".into());
    }
    let body = json!({
        "event": "cutloop.clip.ready",
        "clip_id": clip.id,
        "version": clip.version,
        "channel": clip.channel_slug,
        "title": clip.title,
        "package": pkg,
        "video_url": signed_media_url(clip, "video", 86_400),
        "thumbnail_url": signed_media_url(clip, "thumb", 86_400)
    })
    .to_string();
    let mut req = http(30)?.post(&s.publish_webhook_url).header("Content-Type", "application/json");
    if !s.publish_webhook_secret.is_empty() {
        let mut mac = Hmac::<Sha256>::new_from_slice(s.publish_webhook_secret.as_bytes()).map_err(|e| e.to_string())?;
        mac.update(body.as_bytes());
        req = req.header("X-CutLoop-Signature", format!("sha256={}", hex::encode(mac.finalize().into_bytes())));
    }
    let resp = req.body(body).send().await.map_err(|e| format!("Webhook unreachable: {}", e.without_url()))?;
    let code = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if code >= 400 {
        return Err(format!("Webhook HTTP {code}: {}", text.chars().take(200).collect::<String>()));
    }
    Ok(json!({"status": code, "response": text.chars().take(500).collect::<String>()}))
}

async fn youtube_access_token() -> Result<String, String> {
    let s = load_settings();
    if s.youtube_client_id.is_empty() || s.youtube_client_secret.is_empty() || s.youtube_refresh_token.is_empty() {
        return Err("Set YOUTUBE_CLIENT_ID, YOUTUBE_CLIENT_SECRET and YOUTUBE_REFRESH_TOKEN to upload via the YouTube Data API".into());
    }
    let resp = http(30)?
        .post(format!("{}/token", base("https://oauth2.googleapis.com")))
        .form(&[
            ("client_id", s.youtube_client_id.as_str()),
            ("client_secret", s.youtube_client_secret.as_str()),
            ("refresh_token", s.youtube_refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    v["access_token"].as_str().map(String::from).ok_or_else(|| format!("OAuth refresh failed: {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("unknown")))
}

pub async fn push_youtube(clip: &ClipRecord, pkg: &Value) -> Result<Value, String> {
    not_there_yet(clip, |a| crate::posting::place(a) == Some("youtube"))?;
    let s = load_settings();
    let token = youtube_access_token().await?;
    let yt = &pkg["platforms"]["youtube_shorts"];
    let profile = load_channel_profile(&clip.channel_slug);
    let tags: Vec<String> = yt["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(|x| x.trim_start_matches('#').to_string())).collect()).unwrap_or_default();
    let privacy = match s.youtube_privacy.as_str() {
        "public" | "unlisted" | "private" => s.youtube_privacy.clone(),
        _ => "private".into(),
    };
    let meta = json!({
        "snippet": {
            "title": no_brackets(yt["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(&clip.title)),
            "description": no_brackets(yt["caption"].as_str().unwrap_or("")),
            "tags": tags,
            "categoryId": profile["publishing"]["youtube_category_id"].as_str().unwrap_or("22")
        },
        "status": {"privacyStatus": privacy, "selfDeclaredMadeForKids": false}
    });
    let bytes = tokio::fs::read(&clip.export_path).await.map_err(|e| format!("Video missing: {e}"))?;
    let c = http(900)?;
    let init = c
        .post(format!("{}/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status", base("https://www.googleapis.com")))
        .bearer_auth(&token)
        .header("X-Upload-Content-Type", "video/mp4")
        .header("X-Upload-Content-Length", bytes.len().to_string())
        .json(&meta)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !init.status().is_success() {
        let code = init.status().as_u16();
        return Err(format!("YouTube init HTTP {code}: {}", init.text().await.unwrap_or_default().chars().take(300).collect::<String>()));
    }
    let location = init.headers().get("location").and_then(|v| v.to_str().ok()).map(String::from).ok_or("YouTube did not return an upload URL")?;
    let up = c.put(&location).header("Content-Type", "video/mp4").body(bytes).send().await.map_err(|e| e.to_string())?;
    let code = up.status().as_u16();
    let v: Value = up.json().await.unwrap_or(json!({}));
    if code >= 400 {
        return Err(format!("YouTube upload HTTP {code}: {}", v["error"]["message"].as_str().unwrap_or("")));
    }
    let id = v["id"].as_str().unwrap_or("").to_string();
    Ok(json!({"video_id": id, "url": format!("https://youtube.com/shorts/{id}"), "privacy": privacy}))
}

pub const BUFFER_GRAPHQL_URL: &str = "https://api.buffer.com/graphql";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BufferChannelInfo {
    pub id: String,
    pub name: String,
    pub service: String,
    pub organization_id: String,
}

/// Build the Buffer GraphQL `createPost` mutation variables for scheduling or queueing a Short/Reel/TikTok.
pub fn build_buffer_create_post_payload(
    channel_id: &str,
    text: &str,
    video_url: Option<&str>,
    thumb_url: Option<&str>,
    due_at_iso: Option<&str>,
    title: Option<&str>,
    service_hint: &str,
) -> Value {
    let mode = if due_at_iso.is_some_and(|d| !d.trim().is_empty()) {
        "customScheduled"
    } else {
        "addToQueue"
    };
    let mut input = json!({
        "channelId": channel_id,
        "text": text,
        "schedulingType": "automatic",
        "mode": mode,
    });
    if let Some(due) = due_at_iso.filter(|d| !d.trim().is_empty()) {
        input["dueAt"] = json!(due);
    }
    if let Some(vurl) = video_url.filter(|u| !u.trim().is_empty()) {
        let mut vid = json!({"url": vurl});
        if let Some(turl) = thumb_url.filter(|u| !u.trim().is_empty()) {
            vid["thumbnail"] = json!(turl);
        }
        input["assets"] = json!({"videos": [vid]});
    }
    let svc = service_hint.to_lowercase();
    if svc.contains("youtube") {
        input["metadata"] = json!({
            "youtube": {
                "title": title.filter(|t| !t.trim().is_empty()).unwrap_or("New Short"),
                "categoryId": "24",
                "notifySubscribers": true
            }
        });
    } else if svc.contains("instagram") {
        input["metadata"] = json!({
            "instagram": {
                "type": "reel",
                "shouldShareToFeed": true
            }
        });
    }
    json!({
        "query": "mutation CreatePost($input: CreatePostInput!) { createPost(input: $input) { ... on PostActionSuccess { post { id status dueAt text } } ... on MutationError { message } } }",
        "variables": { "input": input }
    })
}

/// Parse Buffer GraphQL `channels` response (or legacy REST `/1/profiles.json` array) into normalized channels.
pub fn parse_buffer_channels(v: &Value, org_id: &str) -> Vec<BufferChannelInfo> {
    if let Some(arr) = v["data"]["channels"].as_array() {
        return arr
            .iter()
            .filter_map(|c| {
                let id = c["id"].as_str()?.trim();
                if id.is_empty() {
                    return None;
                }
                let name = c["displayName"]
                    .as_str()
                    .or_else(|| c["name"].as_str())
                    .unwrap_or(id)
                    .to_string();
                let service = c["service"].as_str().unwrap_or("social").to_lowercase();
                Some(BufferChannelInfo {
                    id: id.to_string(),
                    name,
                    service,
                    organization_id: org_id.to_string(),
                })
            })
            .collect();
    }
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(|p| {
                let id = p["id"].as_str()?.trim();
                if id.is_empty() {
                    return None;
                }
                let name = p["formatted_username"]
                    .as_str()
                    .or_else(|| p["service_username"].as_str())
                    .unwrap_or(id)
                    .to_string();
                let service = p["service"].as_str().unwrap_or("social").to_lowercase();
                Some(BufferChannelInfo {
                    id: id.to_string(),
                    name,
                    service,
                    organization_id: "legacy".into(),
                })
            })
            .collect();
    }
    Vec::new()
}

/// Discover all connected channels on a Buffer account via modern GraphQL API (`api.buffer.com/graphql`)
/// with automatic fallback to legacy Buffer v1 REST (`/1/profiles.json`).
pub async fn buffer_list_channels(token_override: Option<&str>) -> Result<Vec<BufferChannelInfo>, String> {
    let s = load_settings();
    let tok = token_override
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(s.buffer_access_token.trim());
    if tok.is_empty() {
        return Err("Provide a Buffer API token (or set BUFFER_ACCESS_TOKEN in .env)".into());
    }
    let c = http(25)?;
    let org_q = json!({
        "query": "query { account { id organizations { id name } } }"
    });
    if let Ok(resp) = c.post(BUFFER_GRAPHQL_URL).bearer_auth(tok).json(&org_q).send().await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<Value>().await
        && let Some(orgs) = v["data"]["account"]["organizations"].as_array()
    {
        let mut all = Vec::new();
        for org in orgs {
            let Some(oid) = org["id"].as_str() else { continue };
            let ch_q = json!({
                "query": "query GetChannels($input: ChannelsInput!) { channels(input: $input) { id name displayName service } }",
                "variables": { "input": { "organizationId": oid } }
            });
            if let Ok(cr) = c.post(BUFFER_GRAPHQL_URL).bearer_auth(tok).json(&ch_q).send().await
                && cr.status().is_success()
                && let Ok(cv) = cr.json::<Value>().await
            {
                all.extend(parse_buffer_channels(&cv, oid));
            }
        }
        if !all.is_empty() || !orgs.is_empty() {
            return Ok(all);
        }
    }

    // Fallback to legacy Buffer v1 REST API
    let legacy = c
        .get("https://api.bufferapp.com/1/profiles.json")
        .query(&[("access_token", tok)])
        .send()
        .await
        .map_err(|e| format!("Buffer API unreachable: {e}"))?;
    let code = legacy.status().as_u16();
    let body: Value = legacy.json().await.unwrap_or(json!({}));
    if code >= 400 {
        let msg = body["message"].as_str().or_else(|| body["error"].as_str()).unwrap_or("Unauthorized or invalid Buffer token");
        return Err(format!("Buffer HTTP {code}: {msg}"));
    }
    Ok(parse_buffer_channels(&body, "legacy"))
}

/// 1-click import all connected Buffer channels into CutLoop's encrypted `social_accounts` table.
pub async fn sync_buffer_channels_to_accounts(channel_slug: &str, token_override: Option<&str>, save_global_token: bool) -> Result<Value, String> {
    let s = load_settings();
    let tok = token_override
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(s.buffer_access_token.trim())
        .to_string();
    if tok.is_empty() {
        return Err("Enter your Buffer API token first".into());
    }
    let channels = buffer_list_channels(Some(&tok)).await?;
    if save_global_token && !tok.is_empty() {
        let mut up = std::collections::HashMap::new();
        up.insert("BUFFER_ACCESS_TOKEN".into(), tok.clone());
        let _ = crate::config::save_env_updates(&up);
    }
    let slug = if channel_slug.trim().is_empty() {
        "default"
    } else {
        channel_slug.trim()
    };
    let mut imported = Vec::new();
    for ch in &channels {
        let label = format!("Buffer · {} ({})", ch.name, ch.service);
        let creds = json!({
            "access_token": tok,
            "buffer_channel_id": ch.id,
            "service": ch.service,
            "organization_id": ch.organization_id
        });
        let enc = crate::auth::encrypt_secret(&creds.to_string());
        let acc = db::upsert_social_account(&db::SocialAccount {
            id: format!("buf_{}", ch.id.chars().take(16).collect::<String>()),
            channel_slug: slug.to_string(),
            platform: "buffer".into(),
            account_name: label,
            external_id: ch.id.clone(),
            credentials_enc: enc,
            refresh_token_enc: String::new(),
            rate_limit_per_day: 10,
            enabled: true,
            ..Default::default()
        })?;
        imported.push(json!({"id": acc.id, "name": acc.account_name, "service": ch.service, "buffer_channel_id": ch.id}));
    }
    Ok(json!({
        "ok": true,
        "imported_count": imported.len(),
        "channels": imported
    }))
}

fn buffer_media_url(clip: &ClipRecord, kind: &str) -> Option<String> {
    if let Some(u) = signed_media_url(clip, kind, 7 * 86_400) {
        return Some(u);
    }
    // Also check active remote tunnel URL with single-use media token for video
    if kind == "video" {
        let rem = crate::remote::remote_status();
        if let Some(base) = rem["public_url"].as_str().filter(|u| u.starts_with("https://")) {
            let tok = db::mint_one_time_token(&clip.export_path, 3_600.0);
            return Some(format!("{}/public/once/{tok}", base.trim_end_matches('/')));
        }
    }
    None
}

const BUFFER_LOST: &str = "Buffer didn't give a clear answer, so this may have gone out. Look there before you try again.";

/// Only a clear "I don't know you" is safe to try again through Buffer's older door. After anything
/// else the post may already be there, and a second try would post it twice.
fn buffer_wants_old_way(code: u16, body: &Value) -> bool {
    matches!(code, 401 | 403 | 404) || matches!(body["errors"][0]["extensions"]["code"].as_str(), Some("UNAUTHORIZED" | "UNAUTHENTICATED"))
}

/// Push or schedule a clip to a specific Buffer Channel ID via GraphQL (`api.buffer.com/graphql`)
/// with automatic legacy REST fallback.
pub async fn push_buffer_channel(
    token: &str,
    channel_id: &str,
    service_hint: &str,
    clip: &ClipRecord,
    pkg: &Value,
    due_at_iso: Option<&str>,
    dry_run: bool,
) -> Result<Value, String> {
    if token.trim().is_empty() {
        return Err("Set BUFFER_ACCESS_TOKEN or add an access_token to your Buffer account".into());
    }
    if channel_id.trim().is_empty() {
        return Err("Buffer channel ID is required (use Sync Buffer Channels or paste your Channel ID)".into());
    }
    let p_key = match service_hint.to_lowercase().as_str() {
        "youtube" | "youtube_shorts" => "youtube_shorts",
        "instagram" | "instagram_reels" => "instagram_reels",
        _ => "tiktok",
    };
    let title = pkg["platforms"][p_key]["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&clip.title);
    let text = pkg["platforms"][p_key]["caption"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let clean = |s: &str| if p_key == "youtube_shorts" { no_brackets(s) } else { s.to_string() };
    let (title, text) = (clean(title), clean(text));
    let video_url = buffer_media_url(clip, "video");
    let thumb_url = buffer_media_url(clip, "thumb");

    let gql_payload = build_buffer_create_post_payload(
        channel_id,
        &text,
        video_url.as_deref(),
        thumb_url.as_deref(),
        due_at_iso,
        Some(&title),
        service_hint,
    );
    if dry_run {
        return Ok(json!({
            "driver": "buffer",
            "dry_run": true,
            "channel_id": channel_id,
            "service": service_hint,
            "payload": gql_payload
        }));
    }

    let c = http(60)?;
    // 1. Primary: Modern Buffer GraphQL API (`https://api.buffer.com/graphql`)
    let first = c.post(BUFFER_GRAPHQL_URL).bearer_auth(token).json(&gql_payload).send().await;
    if first.as_ref().is_err_and(|e| !e.is_connect()) {
        return Err(BUFFER_LOST.into());
    }
    if let Ok(resp) = first {
        let code = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(json!({}));
        if code < 400 && body["data"]["createPost"]["post"]["id"].as_str().is_some() {
            return Ok(json!({
                "driver": "buffer",
                "api": "graphql",
                "status": code,
                "post": body["data"]["createPost"]["post"]
            }));
        }
        // If Buffer GraphQL explicitly returned a domain error (not an auth fallback case), surface it clearly
        if let Some(msg) = body["data"]["createPost"]["message"].as_str() {
            return Err(format!("Buffer GraphQL error: {msg}"));
        }
        if !buffer_wants_old_way(code, &body) {
            return Err(if (400..500).contains(&code) { format!("Buffer refused it (error {code}).") } else { BUFFER_LOST.into() });
        }
    }

    // 2. Fallback: Legacy Buffer REST v1 (`https://api.bufferapp.com/1/updates/create.json`)
    let vurl = video_url.ok_or("Buffer needs PUBLIC_BASE_URL or an active HTTPS tunnel so Buffer can fetch the rendered video")?;
    let mut form = vec![
        ("access_token", token.to_string()),
        ("profile_ids[]", channel_id.to_string()),
        ("text", text.to_string()),
        ("media[video]", vurl),
        ("media[thumbnail]", thumb_url.unwrap_or_default()),
        ("shorten", "false".into()),
    ];
    if let Some(due) = due_at_iso.filter(|d| !d.trim().is_empty()) {
        form.push(("scheduled_at", due.to_string()));
    }
    let resp = c
        .post("https://api.bufferapp.com/1/updates/create.json")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Buffer request failed: {e}"))?;
    let code = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(json!({}));
    if code >= 400 || body["success"].as_bool() == Some(false) {
        return Err(format!("Buffer HTTP {code}: {}", body["message"].as_str().unwrap_or(&body.to_string())));
    }
    Ok(json!({"driver": "buffer", "api": "rest_v1", "status": code, "response": body}))
}

pub async fn push_buffer(clip: &ClipRecord, pkg: &Value, platforms: &[String]) -> Result<Value, String> {
    let s = load_settings();
    if s.buffer_access_token.is_empty() {
        return Err("Set BUFFER_ACCESS_TOKEN (or connect a Buffer account in Auto-Post) to push via Buffer".into());
    }
    let profile = load_channel_profile(&clip.channel_slug);
    let mut results = Vec::new();
    for p in platforms {
        let Some(pid) = profile["publishing"]["buffer_profile_ids"][p.as_str()].as_str().filter(|x| !x.is_empty()) else {
            results.push(json!({"platform": p, "ok": false, "error": "No publishing.buffer_profile_ids entry in PROFILE.yaml (tip: use Sync Buffer Channels in Auto-Post tab!)"}));
            continue;
        };
        if let Err(e) = not_there_yet(clip, |a| crate::posting::place(a).is_some_and(|x| p.starts_with(x))) {
            results.push(json!({"platform": p, "ok": false, "error": e}));
            continue;
        }
        match push_buffer_channel(&s.buffer_access_token, pid, p, clip, pkg, None, false).await {
            Ok(res) => results.push(json!({"platform": p, "ok": true, "response": res})),
            Err(e) => results.push(json!({"platform": p, "ok": false, "error": e})),
        }
    }
    Ok(json!({"results": results}))
}

pub async fn push_buffer_account(
    acc: &db::SocialAccount,
    clip: &ClipRecord,
    pkg: &Value,
    due_at_iso: Option<&str>,
    dry_run: bool,
) -> Result<Value, String> {
    let raw_creds = crate::auth::decrypt_secret(&acc.credentials_enc).unwrap_or_default();
    let creds: Value = serde_json::from_str(&raw_creds).unwrap_or_else(|_| json!({}));
    let s = load_settings();
    let tok = creds["access_token"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(s.buffer_access_token.trim());
    let ch_id = creds["buffer_channel_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(acc.external_id.trim());
    let svc = creds["service"].as_str().unwrap_or(&acc.platform);
    push_buffer_channel(tok, ch_id, svc, clip, pkg, due_at_iso, dry_run).await
}

// ---------------------------------------------------------------------------
// Unlimited Multi-Account Auto-Posting (YouTube Shorts, TikTok v2, IG Reels)
// ---------------------------------------------------------------------------

/// Dispatch a clip to a specific connected [`db::SocialAccount`] using its decrypted per-account credentials.
pub async fn push_to_account(acc: &db::SocialAccount, clip: &ClipRecord, pkg: &Value) -> Result<Value, String> {
    let raw_creds = crate::auth::decrypt_secret(&acc.credentials_enc)?;
    let creds: Value = serde_json::from_str(&raw_creds).unwrap_or_else(|_| json!({}));
    let refresh = crate::auth::decrypt_secret(&acc.refresh_token_enc).unwrap_or_default();
    match acc.platform.as_str() {
        "youtube_shorts" | "youtube" => push_youtube_account(clip, pkg, &creds, &refresh).await,
        "tiktok" => push_tiktok_account(clip, pkg, &creds).await,
        "instagram_reels" | "instagram" => push_instagram_account(clip, pkg, &creds).await,
        "webhook" | "n8n" | "zapier" => {
            let url = creds["webhook_url"].as_str().unwrap_or("").trim();
            if url.is_empty() {
                return send_webhook(clip, pkg).await;
            }
            let body = serde_json::to_vec(&json!({
                "event": "cutloop.publish",
                "account": acc.account_name,
                "platform": acc.platform,
                "clip": {"id": clip.id, "channel": clip.channel_slug, "title": clip.title, "version": clip.version},
                "media": {"video_url": signed_media_url(clip, "video", 86_400), "thumbnail_url": signed_media_url(clip, "thumb", 86_400)},
                "package": pkg
            }))
            .map_err(|e| e.to_string())?;
            // The address is the secret here, so it stays out of the message.
            let resp = http(30)?.post(url).header("Content-Type", "application/json").body(body).send().await.map_err(|e| e.without_url().to_string())?;
            let code = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            if code >= 400 {
                return Err(format!("Webhook HTTP {code}: {}", text.chars().take(200).collect::<String>()));
            }
            Ok(json!({"status": code, "response": text.chars().take(400).collect::<String>()}))
        }
        "buffer" => push_buffer_account(acc, clip, pkg, None, false).await,
        other => Err(format!("Unsupported social account platform '{other}'")),
    }
}

async fn push_youtube_account(clip: &ClipRecord, pkg: &Value, creds: &Value, refresh: &str) -> Result<Value, String> {
    let s = load_settings();
    let client_id = creds["client_id"].as_str().filter(|v| !v.is_empty()).unwrap_or(&s.youtube_client_id);
    let client_secret = creds["client_secret"].as_str().filter(|v| !v.is_empty()).unwrap_or(&s.youtube_client_secret);
    let refresh_tok = if !refresh.is_empty() { refresh } else { creds["refresh_token"].as_str().unwrap_or(&s.youtube_refresh_token) };
    let access_direct = creds["access_token"].as_str().unwrap_or("");
    // What the person picked for this post goes before what the account or Settings say.
    let privacy = [&pkg["platforms"]["youtube_shorts"]["privacy"], &creds["privacy"]].into_iter().filter_map(Value::as_str).find(|v| !v.is_empty()).unwrap_or(&s.youtube_privacy);
    let c = http(300)?;

    let access = if !access_direct.is_empty() && refresh_tok.is_empty() {
        access_direct.to_string()
    } else {
        if client_id.is_empty() || client_secret.is_empty() || refresh_tok.is_empty() {
            return Err("YouTube account requires client_id, client_secret & refresh_token (or access_token)".into());
        }
        let tok: Value = c
            .post(format!("{}/token", base("https://oauth2.googleapis.com")))
            .form(&[
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("refresh_token", refresh_tok),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        tok["access_token"].as_str().map(String::from).ok_or_else(|| format!("YouTube OAuth refresh failed: {tok}"))?
    };

    let bytes = tokio::fs::read(&clip.export_path).await.map_err(|e| format!("Read clip: {e}"))?;
    let yt = &pkg["platforms"]["youtube_shorts"];
    let title = no_brackets(yt["title"].as_str().filter(|x| !x.is_empty()).unwrap_or(&clip.title));
    let desc = no_brackets(yt["caption"].as_str().unwrap_or(""));
    let tags: Vec<String> = yt["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str()).map(|t| t.trim_start_matches('#').to_string()).collect()).unwrap_or_default();
    let mut status_obj = json!({"privacyStatus": privacy, "selfDeclaredMadeForKids": false});
    if let Some(pub_at) = creds["publish_at"].as_str().filter(|v| !v.is_empty()) {
        // YouTube requires privacyStatus="private" when scheduling native publishAt
        status_obj["privacyStatus"] = json!("private");
        status_obj["publishAt"] = json!(pub_at);
    }
    let meta = json!({
        "snippet": {"title": title, "description": desc, "tags": tags, "categoryId": "24"},
        "status": status_obj
    });
    let init = c
        .post(format!("{}/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status", base("https://www.googleapis.com")))
        .bearer_auth(&access)
        .header("X-Upload-Content-Length", bytes.len())
        .header("X-Upload-Content-Type", "video/mp4")
        .json(&meta)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !init.status().is_success() {
        return Err(format!("YouTube init HTTP {}", init.status()));
    }
    let location = init.headers().get("location").and_then(|v| v.to_str().ok()).map(String::from).ok_or("Missing YouTube upload Location")?;
    let up = c.put(&location).header("Content-Type", "video/mp4").body(bytes).send().await.map_err(|e| e.to_string())?;
    let code = up.status().as_u16();
    let v: Value = up.json().await.unwrap_or(json!({}));
    if code >= 400 {
        return Err(format!("YouTube upload HTTP {code}: {}", v["error"]["message"].as_str().unwrap_or("")));
    }
    let id = v["id"].as_str().unwrap_or("").to_string();
    Ok(json!({"id": id, "url": format!("https://youtube.com/shorts/{id}"), "privacy": privacy}))
}

/// Official TikTok Content Posting API v2 (Direct Post or Inbox Draft chunked upload).
async fn push_tiktok_account(clip: &ClipRecord, pkg: &Value, creds: &Value) -> Result<Value, String> {
    let access = creds["access_token"].as_str().unwrap_or("").trim();
    if access.is_empty() {
        return Err("TikTok account requires OAuth2 access_token".into());
    }
    let mode = creds["mode"].as_str().unwrap_or("inbox"); // "direct" | "inbox"
    let privacy = creds["privacy"].as_str().unwrap_or("SELF_ONLY");
    let bytes = tokio::fs::read(&clip.export_path).await.map_err(|e| format!("Read clip: {e}"))?;
    let total_size = bytes.len();
    let caption = pkg["platforms"]["tiktok"]["caption"].as_str().filter(|v| !v.is_empty()).unwrap_or(&clip.title);

    let endpoint = if mode == "direct" {
        "https://open.tiktokapis.com/v2/post/publish/video/init/"
    } else {
        "https://open.tiktokapis.com/v2/post/publish/inbox/video/init/"
    };
    let mut payload = json!({
        "source_info": {
            "source": "FILE_UPLOAD",
            "video_size": total_size,
            "chunk_size": total_size,
            "total_chunk_count": 1
        }
    });
    if mode == "direct" {
        payload["post_info"] = json!({"title": truncate_words(caption, 2200), "privacy_level": privacy});
    }

    let c = http(300)?;
    let init: Value = c
        .post(endpoint)
        .bearer_auth(access)
        .header("Content-Type", "application/json; charset=UTF-8")
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let upload_url = init["data"]["upload_url"].as_str().ok_or_else(|| format!("TikTok init failed: {init}"))?;
    let publish_id = init["data"]["publish_id"].as_str().unwrap_or("").to_string();

    let end_byte = total_size.saturating_sub(1);
    let put = c
        .put(upload_url)
        .header("Content-Type", "video/mp4")
        .header("Content-Length", total_size)
        .header("Content-Range", format!("bytes 0-{end_byte}/{total_size}"))
        .body(bytes)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !put.status().is_success() {
        return Err(format!("TikTok chunk upload HTTP {}", put.status()));
    }
    Ok(json!({
        "publish_id": publish_id,
        "mode": mode,
        "privacy": privacy,
        "mode_notice": if mode == "inbox" { "Uploaded to TikTok Inbox Drafts (SELF_ONLY) — safe for unaudited developer apps" } else { "Direct Post submitted" },
        "platform": "tiktok"
    }))
}

/// Official Meta Instagram Graph API Reels container creation -> poll -> publish.
/// Automatically mints a single-use revocable media URL over CutLoop's active Cloudflare tunnel (or PUBLIC_BASE_URL)
/// and revokes it immediately once Meta finishes ingesting the video!
async fn push_instagram_account(clip: &ClipRecord, pkg: &Value, creds: &Value) -> Result<Value, String> {
    let access = creds["access_token"].as_str().unwrap_or("").trim();
    let ig_user_id = creds["ig_user_id"].as_str().unwrap_or("").trim();
    if access.is_empty() || ig_user_id.is_empty() {
        return Err("Instagram Reels requires access_token and ig_user_id".into());
    }
    let base = {
        let s = load_settings();
        if !s.public_base_url.is_empty() {
            Some(s.public_base_url)
        } else {
            crate::remote::remote_status()["public_url"].as_str().map(String::from)
        }
    };
    let Some(base_url) = base.filter(|u| u.starts_with("https://")) else {
        return Err("Instagram Graph API requires an HTTPS PUBLIC_BASE_URL or active Cloudflare Tunnel so Meta can fetch the video".into());
    };
    let one_time_tok = db::mint_one_time_token(&clip.export_path, 900.0);
    let video_url = format!("{}/public/once/{}", base_url.trim_end_matches('/'), one_time_tok);
    let caption = pkg["platforms"]["instagram_reels"]["caption"].as_str().filter(|v| !v.is_empty()).unwrap_or(&clip.title);
    let c = http(120)?;

    let create_res = c
        .post(format!("https://graph.facebook.com/v21.0/{ig_user_id}/media"))
        .form(&[
            ("media_type", "REELS"),
            ("video_url", video_url.as_str()),
            ("caption", caption),
            ("share_to_feed", "true"),
            ("access_token", access),
        ])
        .send()
        .await;
    let create: Value = match create_res {
        Ok(r) => r.json().await.unwrap_or(json!({})),
        Err(e) => {
            db::revoke_one_time_token(&one_time_tok);
            return Err(e.without_url().to_string());
        }
    };
    let Some(container_id) = create["id"].as_str() else {
        db::revoke_one_time_token(&one_time_tok);
        return Err(format!("IG container create failed: {create}"));
    };

    // Poll up to ~40 seconds for Meta transcoding to report FINISHED, then revoke one-time token!
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let st: Value = c
            .get(format!("https://graph.facebook.com/v21.0/{container_id}"))
            .query(&[("fields", "status_code"), ("access_token", access)])
            .send()
            .await
            // The token is in the address, so the address stays out of the message.
            .map_err(|e| e.without_url().to_string())?
            .json()
            .await
            .unwrap_or(json!({}));
        match st["status_code"].as_str().unwrap_or("") {
            "FINISHED" => break,
            "ERROR" => {
                db::revoke_one_time_token(&one_time_tok);
                return Err(format!("IG media processing error: {st}"));
            }
            _ => {}
        }
    }
    db::revoke_one_time_token(&one_time_tok);

    let pub_resp: Value = c
        .post(format!("https://graph.facebook.com/v21.0/{ig_user_id}/media_publish"))
        .form(&[("creation_id", container_id), ("access_token", access)])
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let media_id = pub_resp["id"].as_str().ok_or_else(|| format!("IG publish failed: {pub_resp}"))?;
    Ok(json!({"id": media_id, "container_id": container_id, "platform": "instagram_reels", "token_revoked": true}))
}

/// Schedule a clip across the accounts its channel posts to by itself, with natural spacing + jitter.
pub fn auto_schedule_clip(clip: &ClipRecord, posts_per_day: u32, jitter_min: u32) -> Vec<db::ScheduledPost> {
    let accounts: Vec<db::SocialAccount> = db::list_social_accounts(Some(&clip.channel_slug)).into_iter().filter(|a| a.enabled && a.platform != "reminder").collect();
    let existing = db::scheduled_posts_in(&["scheduled", "posting", "handed"]);
    let off = crate::posting::auto_off(&accounts);
    let interval_sec = (86_400.0 / (posts_per_day.max(1) as f64)).max(1800.0);
    let now = db::now_f64();
    let mut created = Vec::new();
    for (idx, acc) in accounts.into_iter().enumerate() {
        if already_there(&clip.id, &acc) || crate::posting::auto_skip(clip, &acc, &off).is_some() {
            continue;
        }
        let same = crate::posting::same_accounts(std::slice::from_ref(&acc.id));
        let last_for_acc = existing
            .iter()
            .filter(|p| same.contains(&p.account_id))
            .map(|p| p.scheduled_for)
            .fold(now, f64::max);
        let jitter = ((idx as u32 * 7 + 3) % jitter_min.max(1)) as f64 * 60.0;
        let slot = if last_for_acc > now { last_for_acc + interval_sec + jitter } else { now + 300.0 + jitter };
        if let Ok(sp) = db::create_scheduled_post(&clip.id, &clip.channel_slug, &acc.id, &acc.platform, slot) {
            created.push(sp);
        }
    }
    created
}

/// Real Audience Performance Feedback Loop: score real viewer stats & feed wins/misses back into the Taste Vault + FTS5.
pub fn record_performance_feedback(metric: &db::ClipMetric) -> Result<Value, String> {
    let saved = db::record_clip_metric(metric)?;
    let retention_score = (saved.stayed_pct * 0.6 + (saved.avg_view_sec.min(45.0) / 45.0 * 100.0) * 0.4).clamp(0.0, 100.0);
    let tier = if retention_score >= 70.0 && saved.views >= 1_000 {
        "WINNER"
    } else if retention_score < 45.0 && saved.views >= 200 {
        "UNDERPERFORMED"
    } else {
        "BASELINE"
    };
    let summary = format!(
        "[{}] Clip {} on {} ({}): {} views, {:.1}% stayed-to-watch, {:.1}s AVD, {} likes, {} shares (score {:.0}/100)",
        tier, saved.clip_id, saved.platform, saved.variant, saved.views, saved.stayed_pct, saved.avg_view_sec, saved.likes, saved.shares, retention_score
    );
    db::index_memory_fts("performance", &saved.channel_slug, &saved.clip_id, &format!("{tier} {}", saved.platform), &summary);
    if tier == "WINNER" {
        crate::agents::append_role_memory("title_maker", &summary);
        crate::agents::append_role_memory("video_editor", &summary);
    }
    Ok(json!({"ok": true, "metric": saved, "retention_score": (retention_score * 10.0).round() / 10.0, "tier": tier}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashtags_normalize_and_dedupe() {
        assert_eq!(normalize_hashtag("car tips!").as_deref(), Some("#cartips"));
        assert_eq!(normalize_hashtag("##Gaming").as_deref(), Some("#Gaming"));
        assert_eq!(normalize_hashtag("2024"), None);
        assert_eq!(normalize_hashtag("  "), None);
    }

    #[test]
    fn truncation_is_word_and_char_safe() {
        assert_eq!(truncate_words("short", 10), "short");
        let t = truncate_words("the quick brown fox jumps over the lazy dog", 20);
        assert!(t.chars().count() <= 20 && t.ends_with('…'), "{t}");
        assert!(!t.contains("jum"), "no mid-word cut: {t}");
        let emoji = truncate_words("🔥🔥🔥🔥🔥🔥🔥🔥", 4);
        assert_eq!(emoji.chars().count(), 4);
    }

    #[test]
    fn platform_limits_enforced() {
        let long_title = "x".repeat(300);
        let pkg = json!({"title": long_title, "description": "d".repeat(6000), "hashtags": ["a", "#b", "c", "d", "e", "f", "g", "#a"]});
        let yt = enforce_limits("youtube_shorts", &pkg, &[]);
        assert!(yt["title"].as_str().unwrap().chars().count() <= 100);
        let tags: Vec<&str> = yt["hashtags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
        assert_eq!(tags[0], "#Shorts");
        assert_eq!(tags.len(), 5);
        assert!(yt["caption"].as_str().unwrap().chars().count() <= 5000);
        let tt = enforce_limits("tiktok", &pkg, &[]);
        assert_eq!(tt["title"], "", "TikTok has no title field");
        assert!(tt["caption"].as_str().unwrap().chars().count() <= 2200);
        assert!(tt["hashtags"].as_array().unwrap().len() <= 6);
        let ig = enforce_limits("instagram_reels", &json!({"description": "hi", "hashtags": []}), &["one".into(), "two".into(), "three".into(), "four".into(), "five".into(), "six".into()]);
        assert_eq!(ig["hashtags"].as_array().unwrap().len(), 5, "filled up to the platform minimum");
    }

    #[test]
    fn keywords_skip_stopwords_and_profanity() {
        let k = extract_keywords("The turbo spooled the turbo and the fucking engine screamed. Turbo engine!", 3);
        assert_eq!(k[0], "turbo");
        assert!(k.contains(&"engine".to_string()));
        assert!(!k.iter().any(|w| w.contains("fuck")));
    }

    #[test]
    fn fallback_package_covers_all_platforms() {
        let clip = ClipRecord { id: "C".into(), title: "Drag strip launch".into(), ..Default::default() };
        let pkg = fallback_package(&clip, "this launch was insane the turbo screamed", &json!({"niche": "Cars / Drag Racing"}));
        for p in PLATFORMS {
            assert!(pkg["platforms"][*p]["caption"].as_str().unwrap().contains('#'), "{p} has hashtags");
        }
        assert_eq!(pkg["platforms"]["youtube_shorts"]["title"], "Drag strip launch");
    }

    #[test]
    fn a_package_without_ai_uses_what_was_said_and_no_hype() {
        let said = "okay so I never lost a fight this badly in my life. thank you for the follow.";
        let clip = |title: &str| ClipRecord { id: "C".into(), title: title.into(), plan: json!({"source_vod": {"said": said}}), ..Default::default() };
        let title = |c: &ClipRecord| fallback_package(c, "", &json!({}))["platforms"]["youtube_shorts"]["title"].as_str().unwrap().to_string();
        for label in ["Ranked with Sam #1", "Ranked with Sam @1:02:33", ""] {
            assert_eq!(title(&clip(label)), "I never lost a fight this badly in my life", "{label}");
        }
        assert_eq!(title(&clip("How Sam lost it all")), "How Sam lost it all", "a person's title stays");
        assert_eq!(title(&ClipRecord { title: "Ranked with Sam #1".into(), ..Default::default() }), "Ranked with Sam #1", "nothing said, nothing made up");
        for text in ["", said] {
            let p = fallback_package(&clip("Ranked with Sam #1"), text, &json!({})).to_string().to_lowercase();
            assert!(!p.contains("till the end") && !p.contains("must-see"), "{p}");
        }
    }

    #[test]
    fn a_slur_never_ends_up_in_a_post_nobody_wrote() {
        let clip = |lang: &str| ClipRecord { id: "C".into(), title: "How it ended".into(), vl_report: json!({"render": {"captions": {"language": lang}}}), ..Default::default() };
        let text = |lang: &str, said: &str| fallback_package(&clip(lang), said, &json!({})).to_string().to_lowercase();
        let es = "mira ese maricones maricones que pasada";
        assert!(!text("spanish", es).contains("maricones") && text("en", es).contains("maricones"), "each language has its own");
        let p = text("en", "he called him a retard on stream");
        assert!(!p.contains("retard") && p.contains("how it ended"), "{p}");
        assert!(text("en", "what a lovely stream").contains("what a lovely stream…"));
        assert!(text("ja", "今日は本当に面白い 配信でした").contains("今日は本当に面白い配信でした"), "no spaces where the script has none");
    }

    #[test]
    fn youtube_text_has_no_brackets_and_keeps_its_hearts() {
        assert_eq!(no_brackets("ty for watching <3 #valorant"), "ty for watching \u{2665} #valorant");
        assert_eq!(no_brackets("<3<3 in <30 seconds, 2 > 1 <b>"), "\u{2665}\u{2665} in 30 seconds, 2  1 b");
        assert_eq!(no_brackets("plain\nwords"), "plain\nwords");
    }

    #[test]
    fn buffers_older_door_is_only_for_a_key_it_doesnt_know() {
        assert!(buffer_wants_old_way(401, &json!({})));
        assert!(buffer_wants_old_way(200, &json!({"errors": [{"extensions": {"code": "UNAUTHORIZED"}}]})));
        for (code, body) in [(502, json!({})), (200, json!({})), (200, json!({"errors": [{"message": "Oops", "extensions": {"code": "INTERNAL_SERVER_ERROR"}}]})), (429, json!({}))] {
            assert!(!buffer_wants_old_way(code, &body), "{code} {body}");
        }
    }

    #[test]
    fn media_signatures_verify_and_expire() {
        let sig = media_signature("k", "C1", "video", 2, 100);
        assert_eq!(sig, media_signature("k", "C1", "video", 2, 100));
        assert_ne!(sig, media_signature("k", "C1", "thumb", 2, 100));
        assert_ne!(sig, media_signature("k2", "C1", "video", 2, 100));
        assert!(!verify_media_signature("C1", "video", 2, 1, &sig), "expired links rejected");
    }

    #[test]
    fn zip_bundle_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "hello").unwrap();
        let z = dir.path().join("b.zip");
        write_zip(&z, &[("a.txt".into(), a)]).unwrap();
        let bytes = std::fs::read(&z).unwrap();
        assert_eq!(&bytes[0..2], b"PK");
    }

    #[test]
    fn buffer_graphql_payload_and_channel_parsing() {
        let p = build_buffer_create_post_payload(
            "ch_123",
            "Watch this turbo launch #cars",
            Some("https://example.com/v.mp4"),
            Some("https://example.com/t.jpg"),
            Some("2026-12-05T15:00:00Z"),
            Some("Twin-Turbo Launch"),
            "youtube",
        );
        assert_eq!(p["variables"]["input"]["channelId"], "ch_123");
        assert_eq!(p["variables"]["input"]["mode"], "customScheduled");
        assert_eq!(p["variables"]["input"]["dueAt"], "2026-12-05T15:00:00Z");
        assert_eq!(p["variables"]["input"]["assets"]["videos"][0]["url"], "https://example.com/v.mp4");
        assert_eq!(p["variables"]["input"]["metadata"]["youtube"]["title"], "Twin-Turbo Launch");

        let q = build_buffer_create_post_payload("ch_ig", "Reel caption", None, None, None, None, "instagram");
        assert_eq!(q["variables"]["input"]["mode"], "addToQueue");
        assert_eq!(q["variables"]["input"]["metadata"]["instagram"]["type"], "reel");

        let gql_resp = json!({
            "data": {
                "channels": [
                    {"id": "buf_yt", "displayName": "Car Lab", "service": "youtube"},
                    {"id": "buf_tt", "name": "@carlab", "service": "tiktok"}
                ]
            }
        });
        let parsed = parse_buffer_channels(&gql_resp, "org_1");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "buf_yt");
        assert_eq!(parsed[0].service, "youtube");
        assert_eq!(parsed[1].name, "@carlab");
    }
}
