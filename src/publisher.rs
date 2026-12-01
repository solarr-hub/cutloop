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
use crate::captions::{self, CaptionStyle};
use crate::config::{exports_dir, load_settings};
use crate::db::{self, ClipRecord};
use crate::jobs::JobCtx;
use crate::router::{chat_json, editor_endpoint};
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

/// Deterministic package when no LLM is reachable.
pub fn fallback_package(clip: &ClipRecord, transcript: &str, profile: &Value) -> Value {
    let kws = extract_keywords(transcript, 8);
    let mut tags: Vec<String> = kws.iter().take(5).cloned().collect();
    tags.extend(niche_tags(profile));
    let hook: String = transcript.split_whitespace().take(18).collect::<Vec<_>>().join(" ");
    let title = if clip.title.trim().is_empty() { kws.first().cloned().unwrap_or_else(|| "Must-see moment".into()) } else { clip.title.trim().to_string() };
    let desc = if hook.is_empty() { format!("{title} — watch till the end!") } else { format!("{hook}… 👀 Watch till the end!") };
    let base = json!({"title": title, "description": desc, "hashtags": tags});
    let mut platforms = serde_json::Map::new();
    for p in PLATFORMS {
        platforms.insert((*p).into(), enforce_limits(p, &base, &tags));
    }
    json!({"engine": "deterministic-fallback", "platforms": platforms})
}

async fn clip_transcript(clip: &ClipRecord) -> String {
    let p = Path::new(&clip.export_path);
    if !p.is_file() || !captions::stt_configured() {
        return String::new();
    }
    captions::transcribe(p).await.map(|t| t.text).unwrap_or_default()
}

pub async fn generate_package(clip: &ClipRecord, ctx: &JobCtx) -> Value {
    let profile = load_channel_profile(&clip.channel_slug);
    ctx.progress(10.0, "Transcribing clip for copywriting...");
    let transcript = clip_transcript(clip).await;
    let vault = get_compiled_context(&clip.channel_slug, &format!("{} titles hashtags", clip.title));
    let ep = editor_endpoint(Some(&profile));
    ctx.progress(40.0, &format!("Writing platform copy with {}...", ep.model));
    let sys = "You are CutLoop's short-form packaging strategist. Write scroll-stopping, honest copy (no clickbait lies). Return STRICT JSON: {\"youtube_shorts\":{\"title\":\"<=70 chars\",\"description\":\"...\",\"hashtags\":[\"#..\"]},\"tiktok\":{\"description\":\"caption\",\"hashtags\":[]},\"instagram_reels\":{\"description\":\"caption\",\"hashtags\":[]}}";
    let user = format!(
        "CHANNEL: {} ({})\nCLIP TITLE: {}\nTASTE VAULT:\n{}\n\nTRANSCRIPT:\n{}",
        profile["display_name"].as_str().unwrap_or(&clip.channel_slug),
        profile["niche"].as_str().unwrap_or(""),
        clip.title,
        vault.chars().take(1800).collect::<String>(),
        if transcript.is_empty() { "(no transcript available)".to_string() } else { transcript.chars().take(3000).collect() }
    );
    let fallback = fallback_package(clip, &transcript, &profile);
    let mut pkg = match chat_json(json!([{"role": "system", "content": sys}, {"role": "user", "content": user}]), &ep, 0.6, None).await {
        Ok((parsed, _)) => {
            let mut platforms = serde_json::Map::new();
            for p in PLATFORMS {
                let fb_tags: Vec<String> = fallback["platforms"][*p]["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
                let src = if parsed[*p].is_object() { parsed[*p].clone() } else { fallback["platforms"][*p].clone() };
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
        let ok = tokio::process::Command::new("ffmpeg")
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
    let ok = tokio::process::Command::new("ffmpeg")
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
    if captions::stt_configured()
        && let Ok(t) = captions::transcribe(video).await {
            let style = CaptionStyle::from_value(&clip.plan["captions"]);
            let srt = dir.join("captions.srt");
            std::fs::write(&srt, captions::build_srt(&t.words, &style)).map_err(|e| e.to_string())?;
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

pub async fn push_webhook(clip: &ClipRecord, pkg: &Value) -> Result<Value, String> {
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
    let resp = req.body(body).send().await.map_err(|e| format!("Webhook unreachable: {e}"))?;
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
        .post("https://oauth2.googleapis.com/token")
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
            "title": yt["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(&clip.title),
            "description": yt["caption"].as_str().unwrap_or(""),
            "tags": tags,
            "categoryId": profile["publishing"]["youtube_category_id"].as_str().unwrap_or("22")
        },
        "status": {"privacyStatus": privacy, "selfDeclaredMadeForKids": false}
    });
    let bytes = tokio::fs::read(&clip.export_path).await.map_err(|e| format!("Video missing: {e}"))?;
    let c = http(900)?;
    let init = c
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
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

pub async fn push_buffer(clip: &ClipRecord, pkg: &Value, platforms: &[String]) -> Result<Value, String> {
    let s = load_settings();
    if s.buffer_access_token.is_empty() {
        return Err("Set BUFFER_ACCESS_TOKEN to push via Buffer".into());
    }
    let video_url = signed_media_url(clip, "video", 7 * 86_400).ok_or("Buffer needs PUBLIC_BASE_URL so it can fetch the rendered video")?;
    let thumb_url = signed_media_url(clip, "thumb", 7 * 86_400).unwrap_or_default();
    let profile = load_channel_profile(&clip.channel_slug);
    let mut results = Vec::new();
    for p in platforms {
        let Some(pid) = profile["publishing"]["buffer_profile_ids"][p.as_str()].as_str().filter(|x| !x.is_empty()) else {
            results.push(json!({"platform": p, "ok": false, "error": "No publishing.buffer_profile_ids entry in PROFILE.yaml"}));
            continue;
        };
        let text = pkg["platforms"][p.as_str()]["caption"].as_str().unwrap_or("").to_string();
        let form = vec![
            ("access_token", s.buffer_access_token.clone()),
            ("profile_ids[]", pid.to_string()),
            ("text", text),
            ("media[video]", video_url.clone()),
            ("media[thumbnail]", thumb_url.clone()),
            ("shorten", "false".into()),
        ];
        let resp = http(60)?.post("https://api.bufferapp.com/1/updates/create.json").form(&form).send().await;
        match resp {
            Ok(r) => {
                let code = r.status().as_u16();
                let body: Value = r.json().await.unwrap_or(json!({}));
                results.push(json!({"platform": p, "ok": code < 400 && body["success"].as_bool().unwrap_or(code < 400), "status": code, "response": body}));
            }
            Err(e) => results.push(json!({"platform": p, "ok": false, "error": e.to_string()})),
        }
    }
    Ok(json!({"results": results}))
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
}
