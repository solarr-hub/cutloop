//! What's left of the Studio's own browser: finding Chrome or Edge, opening the channel pages, and
//! the "post it yourself" pack (the video plus the words to paste).
//!
//! Nothing here sends a clip anywhere. Every post goes through the queue in `posting`.

use crate::config::{data_dir, load_settings};
use crate::db::ClipRecord;
use serde_json::{Value, json};
use std::path::PathBuf;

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

/// Opens YouTube Studio, Meta Business Suite and TikTok Studio in a browser profile of CutLoop's own
/// (`data/chrome-profile/`), apart from the person's everyday Chrome. Posting doesn't use it.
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
    let mut cmd = crate::util::cmd(&chrome);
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
        "instructions": "This window is just for looking around your channel pages. CutLoop doesn't post through it: connect your accounts on the front page for that."
    }))
}

/// Mobile PWA Ready-to-Post Export Pack (1-tap MP4 download + 1-tap copy formatted caption over 5G).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_ready_pack_formats_download_and_copy_text() {
        let clip = ClipRecord { id: "C9".into(), title: "Launch".into(), ..Default::default() };
        let pkg = json!({"platforms": {"tiktok": {"title": "", "caption": "Watch this #fyp", "hashtags": ["#fyp"]}}});
        let pack = build_mobile_ready_pack(&clip, &pkg, "tiktok");
        assert_eq!(pack["driver"], "mobile_pack");
        assert!(pack["download_mp4_url"].as_str().unwrap().contains("/media/C9"));
    }
}
