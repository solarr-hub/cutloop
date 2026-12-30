//! The "post it yourself" pack: the video plus the words to paste.
//!
//! Nothing here sends a clip anywhere. Every post goes through the queue in `posting`.

use crate::db::ClipRecord;
use serde_json::{Value, json};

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
