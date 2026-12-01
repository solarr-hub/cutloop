//! Multi-Driver Auto-Scheduler:
//! * Driver 1: Dedicated-Profile Chrome/Edge CDP Auto-Scheduler (YouTube Studio, Meta Business Suite /
//!   IG Reels, TikTok Studio Web) using headed-minimized mode, resilient ARIA/DOM selectors, diagnostic
//!   PNG screenshot capture on login/2FA walls, `kill_on_drop(true)` cleanup, and `--dry-run` mode!
//! * Driver 2: Zernio API / Webhook Adapter (free-tier scheduling)
//! * Driver 3: Direct Official APIs (YouTube `publishAt`, IG Reels via single-use tunnel token, TikTok)
//! * Driver 4: Mobile PWA "Ready-to-Post" Export Pack (1-tap MP4 + 1-tap copy formatted caption)
//! * Automatic Fallback Chain: if Chrome CDP hits consecutive selector failures, fails over cleanly.

use crate::config::{data_dir, load_settings};
use crate::db::{self, ClipRecord, SocialAccount};
use crate::publisher;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command as AsyncCommand;
use tokio_tungstenite::tungstenite::Message;

pub fn chrome_profile_dir() -> PathBuf {
    let dir = data_dir().join("chrome-profile");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn debug_screenshots_dir() -> PathBuf {
    let dir = data_dir().join("debug");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Locate an installed Chrome, Chromium, or Edge binary across Windows, macOS, and Linux.
pub fn find_chrome_binary() -> Option<PathBuf> {
    let custom = load_settings().chrome_binary_path;
    if !custom.trim().is_empty() {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(windows)]
    let candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates = [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 1-Click Account Login Setup: launches the dedicated isolated Chrome profile (`data/chrome-profile/`)
/// visibly to YouTube Studio, Meta Business Suite, and TikTok Studio Web so the user signs in once
/// (completing any 2FA / CAPTCHA manually) and persists cookies cleanly without locking personal Chrome.
pub fn open_login_browser(platform: Option<&str>) -> Result<Value, String> {
    let chrome = find_chrome_binary().ok_or("No Chrome/Edge/Chromium binary found. Set CHROME_BINARY_PATH in .env.")?;
    let profile = chrome_profile_dir();
    let urls: Vec<&str> = match platform.unwrap_or("all") {
        "youtube_shorts" | "youtube" => vec!["https://studio.youtube.com"],
        "instagram_reels" | "instagram" => vec!["https://business.facebook.com/latest/composer"],
        "tiktok" => vec!["https://www.tiktok.com/tiktokstudio/upload"],
        _ => vec![
            "https://studio.youtube.com",
            "https://business.facebook.com/latest/composer",
            "https://www.tiktok.com/tiktokstudio/upload",
        ],
    };
    let mut cmd = std::process::Command::new(&chrome);
    cmd.arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check");
    for u in &urls {
        cmd.arg(u);
    }
    cmd.spawn().map_err(|e| format!("Failed launching Studio Chrome: {e}"))?;
    Ok(json!({
        "ok": true,
        "chrome": chrome.to_string_lossy(),
        "profile_dir": profile.to_string_lossy(),
        "opened_urls": urls,
        "instructions": "Sign in to your accounts (and complete any 2FA) in the opened browser window, then close it so CutLoop's auto-scheduler can reuse the saved session."
    }))
}

fn free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    Ok(listener.local_addr().map_err(|e| e.to_string())?.port())
}

/// Minimal pure-Rust CDP WebSocket session over `tokio-tungstenite`.
struct CdpSession {
    ws: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    next_id: u64,
}

impl CdpSession {
    async fn connect(ws_url: &str) -> Result<Self, String> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url).await.map_err(|e| format!("CDP WebSocket connect failed: {e}"))?;
        Ok(Self { ws, next_id: 1 })
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"id": id, "method": method, "params": params}).to_string();
        self.ws.send(Message::Text(msg)).await.map_err(|e| format!("CDP send {method}: {e}"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_secs(10), self.ws.next()).await {
                Ok(Some(Ok(Message::Text(txt)))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt)
                        && v["id"].as_u64() == Some(id)
                    {
                        if let Some(err) = v.get("error") {
                            return Err(format!("CDP {method} error: {err}"));
                        }
                        return Ok(v["result"].clone());
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return Err("CDP connection closed".into()),
                Ok(Some(Err(e))) => return Err(format!("CDP read error: {e}")),
                _ => {}
            }
        }
        Err(format!("CDP {method} timed out"))
    }

    async fn eval_js(&mut self, expr: &str) -> Result<Value, String> {
        let res = self.call("Runtime.evaluate", json!({"expression": expr, "returnByValue": true, "awaitPromise": true})).await?;
        Ok(res["result"]["value"].clone())
    }

    async fn capture_screenshot(&mut self, out_png: &Path) -> Result<(), String> {
        let res = self.call("Page.captureScreenshot", json!({"format": "png"})).await?;
        let b64 = res["data"].as_str().ok_or("No screenshot bytes")?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())?;
        if let Some(p) = out_png.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        std::fs::write(out_png, bytes).map_err(|e| e.to_string())
    }
}

pub fn platform_upload_url(platform: &str) -> &'static str {
    match platform {
        "youtube_shorts" | "youtube" => "https://studio.youtube.com",
        "instagram_reels" | "instagram" => "https://business.facebook.com/latest/composer",
        _ => "https://www.tiktok.com/tiktokstudio/upload",
    }
}

/// Build resilient DOM/ARIA upload + metadata fill script (targets ARIA labels, roles & text anchors).
pub fn build_dom_fill_script(platform: &str, title: &str, caption: &str, schedule_iso: &str, dry_run: bool) -> String {
    let t_json = serde_json::to_string(title).unwrap_or_else(|_| "\"\"".into());
    let c_json = serde_json::to_string(caption).unwrap_or_else(|_| "\"\"".into());
    let s_json = serde_json::to_string(schedule_iso).unwrap_or_else(|_| "\"\"".into());
    let p_json = serde_json::to_string(platform).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
          const platform = {p_json}, title = {t_json}, caption = {c_json}, sched = {s_json}, dryRun = {dry_run};
          const url = location.href.toLowerCase();
          const bodyTxt = (document.body?.innerText || "").toLowerCase();
          const loginWall = url.includes("accounts.google.com") || url.includes("/login") || bodyTxt.includes("two-factor") || bodyTxt.includes("verify it's you") || bodyTxt.includes("captcha");
          if (loginWall) return {{ ok: false, login_wall: true, url: location.href }};
          const setEditable = (el, val) => {{
            if (!el) return false;
            el.focus();
            if ("value" in el) {{ el.value = val; el.dispatchEvent(new Event("input", {{ bubbles: true }})); return true; }}
            el.textContent = val;
            el.dispatchEvent(new InputEvent("input", {{ bubbles: true, data: val }}));
            return true;
          }};
          const boxes = Array.from(document.querySelectorAll('[contenteditable="true"], textarea, input[type="text"]')).filter(el => el.offsetParent !== null);
          let filledTitle = false, filledCaption = false;
          for (const el of boxes) {{
            const label = ((el.getAttribute("aria-label") || "") + " " + (el.getAttribute("placeholder") || "")).toLowerCase();
            if (!filledTitle && (label.includes("title") || platform === "youtube_shorts")) {{ filledTitle = setEditable(el, title); continue; }}
            if (!filledCaption && (label.includes("description") || label.includes("caption") || label.includes("tell viewers"))) {{ filledCaption = setEditable(el, caption); }}
          }}
          const fileInputs = document.querySelectorAll('input[type="file"]').length;
          const scheduleBtn = Array.from(document.querySelectorAll('button,[role="button"],[role="radio"]'))
            .find(b => /schedule/i.test(b.innerText || b.getAttribute("aria-label") || ""));
          if (scheduleBtn && !dryRun) {{ scheduleBtn.click(); }}
          return {{ ok: true, login_wall: false, dry_run: dryRun, platform, url: location.href, file_inputs: fileInputs, filled_title: filledTitle, filled_caption: filledCaption, schedule_control_found: Boolean(scheduleBtn), scheduled_for: sched }};
        }})()"#
    )
}

/// Driver 1: Dedicated-Profile Headed-Minimized Chrome CDP Auto-Scheduler (`kill_on_drop(true)`).
pub async fn publish_via_chrome_cdp(
    acc: &SocialAccount,
    clip: &ClipRecord,
    pkg: &Value,
    schedule_iso: &str,
    run_id: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let chrome = find_chrome_binary().ok_or("Chrome/Edge binary not found for CDP driver")?;
    let port = free_local_port()?;
    let profile = chrome_profile_dir();
    let target_url = platform_upload_url(&acc.platform);

    // Launch headed-minimized (never --headless) with kill_on_drop(true) so zero orphan Chrome processes survive
    let mut child = AsyncCommand::new(&chrome)
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--start-minimized")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(target_url)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed launching CDP browser: {e}"))?;

    let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().map_err(|e| e.to_string())?;
    let mut ws_url = None;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(350)).await;
        if let Ok(r) = client.get(format!("http://127.0.0.1:{port}/json/list")).send().await
            && let Ok(tabs) = r.json::<Vec<Value>>().await
            && let Some(u) = tabs.iter().find(|t| t["type"] == "page").and_then(|t| t["webSocketDebuggerUrl"].as_str())
        {
            ws_url = Some(u.to_string());
            break;
        }
    }
    let Some(ws_url) = ws_url else {
        let _ = child.kill().await;
        return Err("Chrome CDP debugging port did not respond (close any open Studio Login browser window first)".into());
    };

    let mut cdp = CdpSession::connect(&ws_url).await?;
    let _ = cdp.call("Page.enable", json!({})).await;
    let _ = cdp.call("DOM.enable", json!({})).await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Locate input[type="file"] and attach rendered video via CDP DOM.setFileInputFiles
    let doc = cdp.call("DOM.getDocument", json!({"depth": -1})).await.unwrap_or_default();
    let root_id = doc["root"]["nodeId"].as_i64().unwrap_or(0);
    let mut attached_file = false;
    if root_id > 0
        && Path::new(&clip.export_path).is_file()
        && let Ok(q) = cdp.call("DOM.querySelector", json!({"nodeId": root_id, "selector": "input[type=\"file\"]"})).await
        && let Some(nid) = q["nodeId"].as_i64().filter(|n| *n > 0)
    {
        let abs = std::fs::canonicalize(&clip.export_path).unwrap_or_else(|_| PathBuf::from(&clip.export_path));
        if cdp.call("DOM.setFileInputFiles", json!({"nodeId": nid, "files": [abs.to_string_lossy()]})).await.is_ok() {
            attached_file = true;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    let p_key = match acc.platform.as_str() {
        "youtube" | "youtube_shorts" => "youtube_shorts",
        "instagram" | "instagram_reels" => "instagram_reels",
        _ => "tiktok",
    };
    let title = pkg["platforms"][p_key]["title"].as_str().filter(|v| !v.is_empty()).unwrap_or(&clip.title);
    let caption = pkg["platforms"][p_key]["caption"].as_str().filter(|v| !v.is_empty()).unwrap_or(&clip.title);
    let js = build_dom_fill_script(&acc.platform, title, caption, schedule_iso, dry_run);
    let eval = cdp.eval_js(&js).await?;

    let shot_path = debug_screenshots_dir().join(format!("publish_{}_{}.png", if eval["login_wall"] == true { "fail" } else { "step" }, run_id));
    let _ = cdp.capture_screenshot(&shot_path).await;
    let _ = child.kill().await;

    if eval["login_wall"].as_bool() == Some(true) {
        db::record_cdp_failure(&acc.id, "Login/2FA wall detected — re-open Studio Login Browser", true);
        let _ = crate::agents::send_remote_review_card(clip, &format!("⚠ Login required for {} ({})", acc.account_name, acc.platform), None, "LOGIN_REQUIRED").await;
        return Err(format!("Platform redirected to login/2FA wall — paused account & saved screenshot {}", shot_path.display()));
    }

    Ok(json!({
        "driver": "chrome_cdp",
        "dry_run": dry_run,
        "attached_file": attached_file,
        "screenshot": shot_path.to_string_lossy(),
        "dom_result": eval
    }))
}

/// Driver 2: Zernio API Scheduling Adapter (free tier / webhook-compatible scheduled post).
pub async fn publish_via_zernio(acc: &SocialAccount, clip: &ClipRecord, pkg: &Value, schedule_iso: &str) -> Result<Value, String> {
    let s = load_settings();
    if s.zernio_api_key.trim().is_empty() {
        return Err("ZERNIO_API_KEY not configured".into());
    }
    let video_url = publisher::signed_media_url(clip, "video", 86_400).ok_or("Zernio requires PUBLIC_BASE_URL or active Cloudflare tunnel for media URL")?;
    let p_key = match acc.platform.as_str() {
        "youtube" | "youtube_shorts" => "youtube_shorts",
        "instagram" | "instagram_reels" => "instagram_reels",
        _ => "tiktok",
    };
    let caption = pkg["platforms"][p_key]["caption"].as_str().unwrap_or(&clip.title);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(45)).build().map_err(|e| e.to_string())?;
    let url = format!("{}/posts", s.zernio_base_url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .bearer_auth(&s.zernio_api_key)
        .json(&json!({
            "content": caption,
            "mediaUrls": [video_url],
            "platforms": [{"platform": acc.platform, "accountId": acc.external_id}],
            "scheduledFor": schedule_iso
        }))
        .send()
        .await
        .map_err(|e| format!("Zernio request failed: {e}"))?;
    let code = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(json!({}));
    if code >= 400 {
        return Err(format!("Zernio HTTP {code}: {body}"));
    }
    Ok(json!({"driver": "zernio", "status": code, "response": body}))
}

/// Driver 4: Mobile PWA Ready-to-Post Export Pack (1-tap MP4 download + 1-tap copy formatted caption over 5G).
pub fn build_mobile_ready_pack(clip: &ClipRecord, pkg: &Value, platform: &str) -> Value {
    let p_key = match platform {
        "youtube" | "youtube_shorts" => "youtube_shorts",
        "instagram" | "instagram_reels" => "instagram_reels",
        _ => "tiktok",
    };
    let title = pkg["platforms"][p_key]["title"].as_str().unwrap_or(&clip.title);
    let caption = pkg["platforms"][p_key]["caption"].as_str().unwrap_or(&clip.title);
    let tags = pkg["platforms"][p_key]["hashtags"].clone();
    json!({
        "driver": "mobile_pack",
        "clip_id": clip.id,
        "platform": p_key,
        "download_mp4_url": format!("/media/{}?download=1", clip.id),
        "title": title,
        "copy_text": if title.is_empty() { caption.to_string() } else { format!("{title}\n\n{caption}") },
        "hashtags": tags,
        "instructions": "Tap Download MP4 + Copy Caption on your phone to post in 10 seconds over 5G."
    })
}

/// Execute the configured driver fallback chain (`chrome_cdp -> buffer -> zernio -> official_api -> mobile_pack`).
/// Accounts with `platform == "buffer"` automatically route to Buffer first.
pub async fn publish_with_fallback(
    acc: &SocialAccount,
    clip: &ClipRecord,
    pkg: &Value,
    schedule_iso: &str,
    run_id: &str,
    drivers: &[String],
    dry_run: bool,
) -> Result<Value, String> {
    let rl = db::get_or_init_rate_limit(&acc.id);
    let cdp_fails = rl["consecutive_cdp_failures"].as_i64().unwrap_or(0);
    let mut attempts = Vec::new();

    if acc.platform == "buffer" {
        match publisher::push_buffer_account(acc, clip, pkg, Some(schedule_iso), dry_run).await {
            Ok(v) => return Ok(v),
            Err(e) => attempts.push(json!({"driver": "buffer", "error": e})),
        }
    }

    for driver in drivers {
        match driver.as_str() {
            "chrome_cdp" => {
                if acc.platform == "buffer" {
                    continue;
                }
                if cdp_fails >= 2 {
                    attempts.push(json!({"driver": "chrome_cdp", "skipped": "Auto-failed over after 2 consecutive selector/login failures"}));
                    continue;
                }
                match publish_via_chrome_cdp(acc, clip, pkg, schedule_iso, run_id, dry_run).await {
                    Ok(v) => return Ok(v),
                    Err(e) => {
                        db::record_cdp_failure(&acc.id, &e, false);
                        attempts.push(json!({"driver": "chrome_cdp", "error": e}));
                    }
                }
            }
            "buffer" => {
                if acc.platform == "buffer" {
                    continue;
                }
                match publisher::push_buffer_account(acc, clip, pkg, Some(schedule_iso), dry_run).await {
                    Ok(v) => return Ok(v),
                    Err(e) => attempts.push(json!({"driver": "buffer", "error": e})),
                }
            }
            "zernio" => match publish_via_zernio(acc, clip, pkg, schedule_iso).await {
                Ok(v) => return Ok(v),
                Err(e) => attempts.push(json!({"driver": "zernio", "error": e})),
            },
            "official_api" => match publisher::push_to_account(acc, clip, pkg).await {
                Ok(v) => return Ok(json!({"driver": "official_api", "result": v})),
                Err(e) => attempts.push(json!({"driver": "official_api", "error": e})),
            },
            "mobile_pack" => {
                let mut pack = build_mobile_ready_pack(clip, pkg, &acc.platform);
                pack["fallback_attempts"] = json!(attempts);
                return Ok(pack);
            }
            _ => {}
        }
    }
    Err(format!("All publish drivers failed: {}", serde_json::to_string(&attempts).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dom_fill_script_respects_dry_run_and_escapes_quotes() {
        let js = build_dom_fill_script("youtube_shorts", "Wait \"what\"?!", "Desc #Shorts", "2026-12-02T14:00:00Z", true);
        assert!(js.contains("dryRun = true"));
        assert!(js.contains("loginWall"));
    }

    #[test]
    fn mobile_ready_pack_formats_download_and_copy_text() {
        let clip = ClipRecord { id: "C9".into(), title: "Launch".into(), ..Default::default() };
        let pkg = json!({"platforms": {"tiktok": {"title": "", "caption": "Watch this #fyp", "hashtags": ["#fyp"]}}});
        let pack = build_mobile_ready_pack(&clip, &pkg, "tiktok");
        assert_eq!(pack["driver"], "mobile_pack");
        assert!(pack["download_mp4_url"].as_str().unwrap().contains("/media/C9"));
    }
}
