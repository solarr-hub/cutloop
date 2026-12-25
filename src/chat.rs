//! Chat replay as a highlight signal: when chat explodes, something just happened.
//!
//! Reads the YouTube live-chat replay that `yt-dlp --write-subs --sub-langs live_chat` saves, and
//! the common Twitch chat export shape (`{"comments": [{"content_offset_seconds", "message"}]}`).

use serde_json::Value;

/// Viewers react a few seconds after the moment (stream delay + typing).
pub const REACTION_LAG_SEC: f64 = 6.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub t: f64,
    pub text: String,
}

const HYPE_WORDS: &[&str] = &["clip", "wtf", "lmao", "lmfao", "lol", "insane", "omg", "bruh", "crazy", "pog", "pogchamp", "kekw", "omegalul", "lul", "haha", "holy", "nahh", "sheesh", "goat"];

/// Is this a hype message? Whole words only: "w" counts, "with" does not.
pub fn is_hype(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    if lower.contains("no way") || lower.contains("let's go") || lower.contains("lets go") || lower.contains('\u{1F602}') || lower.contains('\u{1F480}') || lower.contains('\u{1F62D}') {
        return true;
    }
    lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).any(|w| {
        w.chars().all(|c| c == 'w') // W, WW, WWWWW
            || HYPE_WORDS.contains(&w)
            || (w.starts_with("haha") || w.starts_with("lmao") || w.starts_with("nooo") || w.starts_with("ayoo"))
    })
}

fn youtube_line(v: &Value) -> Option<ChatMessage> {
    let r = &v["replayChatItemAction"];
    let ms = r["videoOffsetTimeMsec"].as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| r["videoOffsetTimeMsec"].as_f64())?;
    let item = r["actions"].as_array()?.iter().find_map(|a| {
        let it = &a["addChatItemAction"]["item"];
        ["liveChatTextMessageRenderer", "liveChatPaidMessageRenderer"].iter().map(|k| &it[*k]).find(|x| x.is_object())
    })?;
    let text: String = item["message"]["runs"]
        .as_array()
        .map(|runs| {
            runs.iter()
                .filter_map(|x| x["text"].as_str().or_else(|| x["emoji"]["emojiId"].as_str().filter(|e| !e.is_ascii())).or_else(|| x["emoji"]["shortcuts"][0].as_str()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    // Messages sent before the stream started have offset 0 and would fake a spike.
    (ms > 0.0).then_some(ChatMessage { t: ms / 1000.0, text })
}

/// Parse a chat replay file of either supported format. Unknown content yields no messages.
pub fn parse_chat(raw: &str) -> Vec<ChatMessage> {
    if let Ok(v) = serde_json::from_str::<Value>(raw)
        && let Some(list) = v["comments"].as_array().or_else(|| v.as_array())
    {
        return list
            .iter()
            .filter_map(|c| {
                let t = c["content_offset_seconds"].as_f64().filter(|t| *t > 0.0)?;
                let text = c["message"]["body"].as_str().or_else(|| c["message"].as_str()).unwrap_or("").to_string();
                Some(ChatMessage { t, text })
            })
            .collect();
    }
    raw.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| youtube_line(&v)).collect()
}

/// Per-second chat excitement in 0..1: how far chat speed rises above what is normal *around that
/// time*, so a quiet stream's small spike and a huge stream's big one both register.
pub fn chat_energy(msgs: &[ChatMessage], duration: f64) -> Vec<f64> {
    let n = duration.ceil().max(1.0) as usize;
    let mut raw = vec![0.0; n];
    for m in msgs {
        let t = m.t - REACTION_LAG_SEC;
        if t >= 0.0 && (t as usize) < n {
            raw[t as usize] += if is_hype(&m.text) { 2.0 } else { 1.0 };
        }
    }
    if msgs.len() < 20 {
        return vec![0.0; n];
    }
    let fast = crate::harvester::moving_avg(&raw, 3);
    let slow = crate::harvester::moving_avg(&raw, 150);
    let floor = msgs.len() as f64 / n as f64 * 0.25;
    (0..n).map(|i| ((fast[i] + 0.05) / (slow[i].max(floor) + 0.05)).log2().clamp(0.0, 3.0) / 3.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hype_is_whole_words() {
        for yes in ["W", "WWWW", "clip that", "LMAOOO", "no way bro", "OMEGALUL", "hahahaha", "\u{1F480}\u{1F480}"] {
            assert!(is_hype(yes), "{yes}");
        }
        for no in ["what game is this", "with", "how are you", "wow", "eclipse", ""] {
            assert!(!is_hype(no), "{no}");
        }
    }

    #[test]
    fn parses_both_formats() {
        let yt = concat!(
            r#"{"replayChatItemAction":{"actions":[{"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"message":{"runs":[{"text":"clip it"},{"emoji":{"shortcuts":[":joy:"]}}]}}}}}],"videoOffsetTimeMsec":"12500"}}"#,
            "\n",
            r#"{"replayChatItemAction":{"actions":[{"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"message":{"runs":[{"text":"early"}]}}}}}],"videoOffsetTimeMsec":"0"}}"#,
            "\nnot json\n",
            r#"{"clickTrackingParams":"x"}"#
        );
        assert_eq!(parse_chat(yt), vec![ChatMessage { t: 12.5, text: "clip it :joy:".into() }]);
        let tw = r#"{"comments":[{"content_offset_seconds":3.5,"message":{"body":"POG"}}]}"#;
        assert_eq!(parse_chat(tw), vec![ChatMessage { t: 3.5, text: "POG".into() }]);
        assert!(parse_chat("").is_empty());
    }

    #[test]
    fn spike_lands_on_the_moment_not_after_it() {
        let mut m: Vec<ChatMessage> = (0..600).map(|i| ChatMessage { t: i as f64 + 0.5, text: "hi".into() }).collect();
        m.extend((0..60).map(|i| ChatMessage { t: 306.0 + i as f64 / 12.0, text: "LMAO".into() }));
        let e = chat_energy(&m, 600.0);
        let peak = (0..600).max_by(|a, b| e[*a].total_cmp(&e[*b])).unwrap();
        assert!((298..=306).contains(&peak), "peak at {peak}");
        assert!(e[100] < 0.2 && e[peak] > 0.8);
        assert!(chat_energy(&m[..5], 600.0).iter().all(|v| *v == 0.0), "a handful of messages is not a signal");
    }
}
