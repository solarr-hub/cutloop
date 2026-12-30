//! Obsidian-compatible Taste Vault: plain Markdown + YAML frontmatter + `[[wikilinks]]`.
//!
//! v0.3 adds BM25 relevance ranking, structured learned rules (`rule_key` / `direction` /
//! `confidence` frontmatter), confidence decay + reinforcement, and automatic contradiction
//! resolution: a newer opposite rule (e.g. "music slightly louder" after "lower the music")
//! supersedes the old one so the local LLM never receives conflicting instructions.

use crate::config::vault_dir;
use crate::util::safe_join;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use walkdir::WalkDir;

static SLUG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
static FM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^---\s*\r?\n(.*?)\r?\n---\s*(?:\r?\n|$)").unwrap());
static WIKILINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([^\]|#]+)(?:#[^\]|]+)?(?:\|[^\]]+)?\]\]").unwrap());

pub fn slugify(input: &str) -> String {
    let lowered = input.to_lowercase();
    let s = SLUG_RE.replace_all(&lowered, "-");
    let trimmed: String = s.trim_matches('-').chars().take(80).collect();
    let trimmed = trimmed.trim_matches('-');
    if trimmed.is_empty() { "channel".into() } else { trimmed.to_string() }
}

pub fn channel_dir(slug: &str) -> PathBuf {
    vault_dir().join("channels").join(slugify(slug))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VaultNote {
    pub rel_path: String,
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub links: Vec<String>,
    pub body: String,
    pub raw: String,
    pub mtime: u64,
    #[serde(default)]
    pub frontmatter: Value,
}

impl VaultNote {
    pub fn status(&self) -> &str {
        self.frontmatter["status"].as_str().unwrap_or("active")
    }
    pub fn is_retired(&self) -> bool {
        matches!(self.status(), "superseded" | "merged" | "forgotten")
    }
}

pub fn ensure_channel_vault(slug: &str, display_name: &str, niche: &str, pipeline: &str, platforms: &[String], layout_mode: &str) -> PathBuf {
    let cslug = slugify(slug);
    let cdir = channel_dir(&cslug);
    if !cdir.exists() {
        let _ = fs::create_dir_all(&cdir);
        for sub in ["patterns", "mistakes", "references", "episodes", "datasets"] {
            let _ = fs::create_dir_all(cdir.join(sub));
        }
        let tpl = vault_dir().join("channels").join("_template");
        for f in ["PROFILE.yaml", "RULES_COMPILED.md"] {
            if tpl.join(f).exists() {
                let _ = fs::copy(tpl.join(f), cdir.join(f));
            }
        }
        let mut prof = load_channel_profile(&cslug);
        if !prof.is_object() {
            prof = json!({});
        }
        prof["channel_id"] = json!(cslug);
        prof["display_name"] = json!(if display_name.is_empty() { &cslug } else { display_name });
        prof["niche"] = json!(niche);
        prof["pipeline"] = json!(pipeline);
        prof["platforms"] = json!(if platforms.is_empty() {
            vec!["youtube_shorts".to_string(), "tiktok".into(), "instagram_reels".into()]
        } else {
            platforms.to_vec()
        });
        if !prof["layout"].is_object() {
            prof["layout"] = json!({});
        }
        prof["layout"]["default_mode"] = json!(layout_mode);
        let _ = save_channel_profile(&cslug, &prof);
        let _ = consolidate_channel_rules(&cslug);
    }
    cdir
}

pub fn load_channel_profile(slug: &str) -> Value {
    let p = channel_dir(slug).join("PROFILE.yaml");
    let target = if p.exists() { p } else { vault_dir().join("channels").join("_template").join("PROFILE.yaml") };
    if let Ok(raw) = fs::read_to_string(target)
        && let Ok(val) = serde_yaml::from_str::<Value>(&raw)
            && val.is_object() {
                return val;
            }
    json!({"channel_id": slugify(slug), "display_name": slug})
}

pub fn save_channel_profile(slug: &str, profile: &Value) -> Result<(), String> {
    if !profile.is_object() {
        return Err("Profile must be a YAML/JSON object".into());
    }
    let p = channel_dir(slug).join("PROFILE.yaml");
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let yaml_str = serde_yaml::to_string(profile).map_err(|e| e.to_string())?;
    fs::write(p, yaml_str).map_err(|e| e.to_string())
}

pub fn list_channels() -> Vec<Value> {
    let root = vault_dir().join("channels");
    let _ = fs::create_dir_all(&root);
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .ok()
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && !p.file_name().and_then(|n| n.to_str()).unwrap_or("_").starts_with('_'))
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs.into_iter()
        .map(|d| {
            let slug = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let prof = load_channel_profile(&slug);
            let dpo_pairs = fs::read_to_string(d.join("datasets").join("editor_dpo.jsonl"))
                .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                .unwrap_or(0);
            let connected_accounts = crate::db::list_social_accounts(Some(&slug));
            let connected_platforms: Vec<String> = connected_accounts.iter().map(|a| a.platform.clone()).collect();
            json!({
                "slug": slug,
                "display_name": prof["display_name"].as_str().unwrap_or(&slug),
                "handle": prof["handle"].as_str().unwrap_or(""),
                "niche": prof["niche"].as_str().unwrap_or(""),
                "purpose": prof["purpose"].as_str().unwrap_or(""),
                "bio": prof["bio"].as_str().unwrap_or(""),
                "tone": prof["tone"].as_str().unwrap_or(""),
                "default_pack_id": prof["default_pack_id"].as_str().unwrap_or("builtin-vod-clipper"),
                "pipeline": prof["pipeline"].as_str().unwrap_or("vod_clip"),
                "platforms": prof["platforms"],
                "connected_accounts_count": connected_accounts.len(),
                "connected_platforms": connected_platforms,
                "autopilot": prof["autopilot"],
                "profile": prof,
                "stats": {
                    "dpo_pairs": dpo_pairs,
                    "reference_shorts": count_md(&d.join("references")),
                    "learned_mistakes": count_md(&d.join("mistakes"))
                }
            })
        })
        .collect()
}

fn count_md(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .map(|rd| rd.flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md")).count())
        .unwrap_or(0)
}

/// Split raw Markdown into (frontmatter value, body).
pub fn split_frontmatter(raw: &str) -> (Value, String) {
    if let Some(caps) = FM_RE.captures(raw) {
        let fm = serde_yaml::from_str::<Value>(&caps[1]).ok().filter(|v| v.is_object()).unwrap_or(json!({}));
        let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
        (fm, raw[end..].trim().to_string())
    } else {
        (json!({}), raw.trim().to_string())
    }
}

pub fn extract_wikilinks(body: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for cap in WIKILINK_RE.captures_iter(body) {
        let l = cap[1].trim();
        if !l.is_empty() {
            set.insert(l.to_string());
        }
    }
    set.into_iter().collect()
}

fn tags_from_fm(fm: &Value) -> Vec<String> {
    match &fm["tags"] {
        Value::Array(arr) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        Value::String(s) => s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
        _ => Vec::new(),
    }
}

pub fn parse_note_str(raw: &str, id: &str, rel_path: &str, mtime: u64) -> VaultNote {
    let (fm, body) = split_frontmatter(raw);
    let title = body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()))
        .unwrap_or_else(|| id.to_string());
    VaultNote {
        rel_path: rel_path.to_string(),
        id: id.to_string(),
        title,
        tags: tags_from_fm(&fm),
        links: extract_wikilinks(&body),
        body,
        raw: raw.to_string(),
        mtime,
        frontmatter: fm,
    }
}

pub fn parse_note(path: &Path) -> Option<VaultNote> {
    let raw = fs::read_to_string(path).ok()?;
    let id = path.file_stem()?.to_string_lossy().to_string();
    let rel_path = path
        .strip_prefix(vault_dir())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .ok()
        .or_else(|| rel_from_canonical(path))
        .unwrap_or_default();
    let mtime = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(parse_note_str(&raw, &id, &rel_path, mtime))
}

fn rel_from_canonical(path: &Path) -> Option<String> {
    let base = fs::canonicalize(vault_dir()).ok()?;
    let p = fs::canonicalize(path).ok()?;
    p.strip_prefix(base).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
}

fn render_note(fm: &Value, body: &str) -> String {
    let yaml = serde_yaml::to_string(fm).unwrap_or_default();
    format!("---\n{}---\n{}\n", yaml, body.trim())
}

/// Write a note with arbitrary extra frontmatter fields. Returns its path.
pub fn write_note_fm(channel_slug: &str, subfolder: &str, note_slug: &str, title: &str, body_md: &str, tags: &[String], extra: &Map<String, Value>) -> Result<PathBuf, String> {
    let cslug = slugify(channel_slug);
    let cdir = ensure_channel_vault(&cslug, &cslug, "General", "vod_clip", &[], "full_action");
    let folder = cdir.join(slugify(subfolder));
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let target = folder.join(format!("{}.md", slugify(note_slug)));
    let mut fm = Map::new();
    fm.insert("channel".into(), json!(cslug));
    fm.insert("category".into(), json!(subfolder));
    fm.insert("updated".into(), json!(Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()));
    fm.insert("tags".into(), json!(tags));
    for (k, v) in extra {
        fm.insert(k.clone(), v.clone());
    }
    let content = render_note(&Value::Object(fm), &format!("# {title}\n\n{}", body_md.trim()));
    fs::write(&target, content).map_err(|e| e.to_string())?;
    Ok(target)
}

pub fn write_note(channel_slug: &str, subfolder: &str, note_slug: &str, title: &str, body_md: &str, tags: &[String]) -> Result<PathBuf, String> {
    write_note_fm(channel_slug, subfolder, note_slug, title, body_md, tags, &Map::new())
}

/// Rewrite a note's frontmatter in place, keeping its body byte-for-byte (modulo trim).
pub fn update_frontmatter(path: &Path, f: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (fm, body) = split_frontmatter(&raw);
    let mut map = fm.as_object().cloned().unwrap_or_default();
    f(&mut map);
    fs::write(path, render_note(&Value::Object(map), &body)).map_err(|e| e.to_string())
}

pub fn list_notes(channel_slug: Option<&str>) -> Vec<VaultNote> {
    let mut roots = vec![vault_dir().join("_global")];
    if let Some(ch) = channel_slug.filter(|s| !s.is_empty()) {
        roots.push(channel_dir(ch));
    } else if let Ok(rd) = fs::read_dir(vault_dir().join("channels")) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && !p.file_name().map(|n| n.to_string_lossy().starts_with('_')).unwrap_or(true) {
                roots.push(p);
            }
        }
    }
    let mut out = Vec::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root).into_iter().flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md")
                && let Some(n) = parse_note(p) {
                    out.push(n);
                }
        }
    }
    out.sort_by_key(|n| std::cmp::Reverse(n.mtime));
    out
}

// ---------------------------------------------------------------------------
// BM25 relevance ranking
// ---------------------------------------------------------------------------

const STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "but", "is", "are", "was", "were", "be", "to", "of", "in", "on", "at", "for", "with", "it", "this", "that",
    "too", "very", "so", "as", "by", "from", "my", "me", "i", "you", "we", "they", "its", "into", "than", "then", "there", "here", "just",
    "md", "linked", "rules", "compiled",
];

fn stem(tok: &str) -> String {
    for suf in ["ing", "ers", "er", "ed", "es", "ly", "s"] {
        if tok.len() > suf.len() + 3
            && let Some(base) = tok.strip_suffix(suf) {
                return base.to_string();
            }
    }
    tok.to_string()
}

pub fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1 && !STOPWORDS.contains(t))
        .map(stem)
        .collect()
}

/// Okapi BM25 over title (×2.5), tags (×2) and body; returns `(note index, score)` best-first.
pub fn bm25_rank(notes: &[VaultNote], query: &str) -> Vec<(usize, f64)> {
    let q: Vec<String> = {
        let mut seen = HashSet::new();
        tokenize(query).into_iter().filter(|t| seen.insert(t.clone())).collect()
    };
    if q.is_empty() || notes.is_empty() {
        return Vec::new();
    }
    let docs: Vec<HashMap<String, f64>> = notes
        .iter()
        .map(|n| {
            let mut tf: HashMap<String, f64> = HashMap::new();
            for t in tokenize(&n.title) {
                *tf.entry(t).or_default() += 2.5;
            }
            for t in tokenize(&n.tags.join(" ")) {
                *tf.entry(t).or_default() += 2.0;
            }
            for t in tokenize(&n.body) {
                *tf.entry(t).or_default() += 1.0;
            }
            tf
        })
        .collect();
    let lens: Vec<f64> = docs.iter().map(|d| d.values().sum::<f64>()).collect();
    let avgdl = (lens.iter().sum::<f64>() / lens.len() as f64).max(1.0);
    let n = docs.len() as f64;
    let (k1, b) = (1.2, 0.75);
    let mut scored: Vec<(usize, f64)> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let mut s = 0.0;
            for t in &q {
                let Some(f) = d.get(t) else { continue };
                let df = docs.iter().filter(|o| o.contains_key(t)).count() as f64;
                let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                s += idf * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b + b * lens[i] / avgdl));
            }
            (i, s)
        })
        .filter(|(_, s)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(notes[b.0].mtime.cmp(&notes[a.0].mtime)));
    scored
}

pub fn search_notes(query: &str, channel_slug: Option<&str>, limit: usize) -> Vec<VaultNote> {
    let notes = list_notes(channel_slug);
    if tokenize(query).is_empty() {
        return notes.into_iter().take(limit).collect();
    }
    let ranked = bm25_rank(&notes, query);
    ranked.into_iter().take(limit).map(|(i, _)| notes[i].clone()).collect()
}

// ---------------------------------------------------------------------------
// Learned rules: classification, confidence, contradiction resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RuleSignal {
    pub key: String,
    /// `increase` | `decrease` | `enable` | `disable`
    pub direction: String,
}

impl RuleSignal {
    pub fn new(key: &str, direction: &str) -> Self {
        RuleSignal { key: key.into(), direction: direction.into() }
    }
    pub fn opposes(&self, other: &RuleSignal) -> bool {
        self.key == other.key && opposite(&self.direction) == other.direction
    }
    pub fn arrow(&self) -> &'static str {
        match self.direction.as_str() {
            "increase" => "↑",
            "decrease" => "↓",
            "enable" => "on",
            "disable" => "off",
            _ => "·",
        }
    }
}

pub fn opposite(direction: &str) -> &'static str {
    match direction {
        "increase" => "decrease",
        "decrease" => "increase",
        "enable" => "disable",
        "disable" => "enable",
        _ => "",
    }
}

fn has(re: &str, text: &str) -> bool {
    Regex::new(re).map(|r| r.is_match(text)).unwrap_or(false)
}

/// Classify a natural-language critique into structured rule signals.
pub fn classify_critique(text: &str) -> Vec<RuleSignal> {
    let t = format!(" {} ", text.to_lowercase());
    let mut out = Vec::new();

    let music = has(r"\b(music|bgm|song|track|beat|soundtrack)\b", &t);
    if music {
        let up = has(r"\b(louder|turn (it |the music )?up|more music|boost|raise|too (quiet|soft)|barely hear|can'?t hear the (music|song|beat)|bring (the )?music up)\b", &t);
        let down = has(r"\b(too loud|\bloud\b|quieter|softer|lower|turn (it |the music )?down|less music|reduce|overpower\w*|drown\w*|fights?|can'?t hear (the )?(voice|dialogue|him|her|them|speaker))\b", &t)
            || has(r"\bloud\b", &t);
        if up && !t.contains("too loud") {
            out.push(RuleSignal::new("bgm.volume", "increase"));
        } else if down {
            out.push(RuleSignal::new("bgm.volume", "decrease"));
        }
        if has(r"\b(duck\w*|under (the )?(voice|dialogue)|over (the )?(voice|dialogue))\b", &t) {
            let less = has(r"\b(pumping|ducks? too much|too much ducking|less ducking)\b", &t);
            out.push(RuleSignal::new("bgm.ducking", if less { "decrease" } else { "increase" }));
        }
    }
    if has(r"\b(pacing|slow|dead air|boring|faster|drag\w*|pauses?|tighter|snappier|choppy|jumpy|rushed|breathe|breathing room)\b", &t) {
        let looser = has(r"\b(too fast|choppy|jumpy|rushed|slower|breathe|breathing room|too many cuts)\b", &t);
        out.push(RuleSignal::new("pacing.silence_trim", if looser { "decrease" } else { "increase" }));
    }
    if has(r"\b(blurry|low.?res|pixelated|grainy|bad quality|quality|clips look bad)\b", &t) {
        out.push(RuleSignal::new("visual.quality_gate", "increase"));
    }
    let captions = has(r"\b(captions?|subtitles?|subs|text|words on screen)\b", &t);
    if captions {
        if has(r"\b(bigger|larger|too small|tiny|hard to read|increase)\b", &t) {
            out.push(RuleSignal::new("captions.size", "increase"));
        } else if has(r"\b(smaller|too big|too large|huge|massive)\b", &t) {
            out.push(RuleSignal::new("captions.size", "decrease"));
        }
        if has(r"\b(too many words|fewer words|one word at a time|less words)\b", &t) {
            out.push(RuleSignal::new("captions.words_per_chunk", "decrease"));
        } else if has(r"\b(more words|too few words|full sentences)\b", &t) {
            out.push(RuleSignal::new("captions.words_per_chunk", "increase"));
        }
        if has(r"\b(move (the )?(captions?|text|subs?) up|higher|covering (the )?face)\b", &t) {
            out.push(RuleSignal::new("captions.position", "decrease"));
        } else if has(r"\b(move (the )?(captions?|text|subs?) down|lower (the )?(captions?|text))\b", &t) {
            out.push(RuleSignal::new("captions.position", "increase"));
        }
        if has(r"\b(no captions|remove (the )?captions|turn off captions|without captions)\b", &t) {
            out.push(RuleSignal::new("captions.enabled", "disable"));
        } else if has(r"\b(add captions|needs captions|missing captions|turn on captions)\b", &t) {
            out.push(RuleSignal::new("captions.enabled", "enable"));
        }
    }
    if has(r"\b(sfx|sound effects?|whoosh|swoosh|punch.?in sound|hit sound|boom)\b", &t) {
        let off = has(r"\b(no|remove|without|annoying|stop|less|too many)\b", &t);
        out.push(RuleSignal::new("sfx.hook", if off { "disable" } else { "enable" }));
    }
    if has(r"\b(bleep\w*|censor\w*|swear\w*|curs(e|ing)|profanity)\b", &t) {
        let off = has(r"\b(don'?t|do not|stop|no|uncensor\w*|remove)\b", &t);
        out.push(RuleSignal::new("captions.censor", if off { "disable" } else { "enable" }));
    }
    if !music && has(r"\b(voice|dialogue|overall|audio|volume)\b", &t) {
        if has(r"\b(too quiet|too low|can'?t hear|louder|quiet)\b", &t) {
            out.push(RuleSignal::new("audio.loudness", "increase"));
        } else if has(r"\b(too loud|distort\w*|clipping|peaking|blown out)\b", &t) {
            out.push(RuleSignal::new("audio.loudness", "decrease"));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|s| seen.insert(s.key.clone()));
    out
}

/// Base confidence by who taught the rule.
pub fn base_confidence(actor: &str) -> f64 {
    match actor {
        "human-gold" => 0.95,
        "teacher" => 0.85,
        "human" => 0.80,
        "student" => 0.60,
        _ => 0.50,
    }
}

/// Confidence after age decay (half-life 120 days) and reinforcement bonuses.
pub fn effective_confidence(base: f64, age_days: f64, reinforced: u64) -> f64 {
    let decayed = base * 0.5f64.powf(age_days.max(0.0) / 120.0);
    (decayed + 0.05 * reinforced as f64).clamp(0.05, 0.99)
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleView {
    pub note: String,
    pub rel_path: String,
    pub title: String,
    pub key: String,
    pub direction: String,
    pub arrow: String,
    pub confidence: f64,
    pub effective_confidence: f64,
    pub reinforced: u64,
    pub status: String,
    pub superseded_by: String,
    pub created: String,
    pub summary: String,
}

fn note_summary(n: &VaultNote) -> String {
    n.body
        .lines()
        .find(|l| l.trim().starts_with("- "))
        .unwrap_or(&n.title)
        .trim()
        .trim_start_matches("- ")
        .replace("**", "")
        .replace('`', "")
        .chars()
        .take(220)
        .collect()
}

fn age_days(created: &str) -> f64 {
    DateTime::parse_from_rfc3339(created)
        .map(|d| (Utc::now() - d.with_timezone(&Utc)).num_seconds() as f64 / 86_400.0)
        .unwrap_or(0.0)
}

pub fn rule_views(channel_slug: &str) -> Vec<RuleView> {
    let mut out: Vec<RuleView> = list_notes(Some(channel_slug))
        .into_iter()
        .filter(|n| n.frontmatter["rule_key"].is_string())
        .map(|n| {
            let fm = &n.frontmatter;
            let base = fm["confidence"].as_f64().unwrap_or(0.6);
            let reinforced = fm["reinforced"].as_u64().unwrap_or(0);
            let created = fm["created"].as_str().or(fm["updated"].as_str()).unwrap_or("").to_string();
            let sig = RuleSignal::new(fm["rule_key"].as_str().unwrap_or(""), fm["direction"].as_str().unwrap_or(""));
            RuleView {
                note: n.id.clone(),
                rel_path: n.rel_path.clone(),
                title: n.title.clone(),
                key: sig.key.clone(),
                direction: sig.direction.clone(),
                arrow: sig.arrow().to_string(),
                confidence: base,
                effective_confidence: (effective_confidence(base, age_days(&created), reinforced) * 100.0).round() / 100.0,
                reinforced,
                status: n.status().to_string(),
                superseded_by: fm["superseded_by"].as_str().or(fm["merged_into"].as_str()).unwrap_or("").to_string(),
                created,
                summary: note_summary(&n),
            }
        })
        .collect();
    out.sort_by(|a, b| (a.status != "active").cmp(&(b.status != "active")).then(b.effective_confidence.total_cmp(&a.effective_confidence)));
    out
}

/// Outcome of recording a learned rule.
#[derive(Debug, Clone, Serialize)]
pub struct RuleOutcome {
    pub note_path: String,
    pub superseded: Vec<String>,
    pub merged: Vec<String>,
}

/// A learned rule to write into the vault.
#[derive(Debug, Clone, Copy)]
pub struct NewRule<'a> {
    pub subfolder: &'a str,
    pub note_slug: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub tags: &'a [String],
    pub signals: &'a [RuleSignal],
    /// `human` | `human-gold` | `teacher` | `student` (drives base confidence)
    pub actor: &'a str,
}

/// Write a learned-rule note and resolve contradictions against existing active rules:
/// * opposite direction on the same key → old rule `status: superseded`
/// * same direction → old rule `status: merged`, its reinforcement carried into the new note
pub fn record_learned_rule(channel_slug: &str, rule: &NewRule<'_>) -> Result<RuleOutcome, String> {
    let NewRule { subfolder, note_slug, title, body, tags, signals, actor } = *rule;
    let cslug = slugify(channel_slug);
    let existing: Vec<VaultNote> = list_notes(Some(&cslug)).into_iter().filter(|n| n.frontmatter["rule_key"].is_string() && !n.is_retired()).collect();
    let new_id = slugify(note_slug);
    let now = Utc::now().to_rfc3339();
    let mut superseded = Vec::new();
    let mut merged = Vec::new();
    let mut reinforced = 0u64;
    let mut links = Vec::new();

    for sig in signals {
        for n in &existing {
            let old = RuleSignal::new(n.frontmatter["rule_key"].as_str().unwrap_or(""), n.frontmatter["direction"].as_str().unwrap_or(""));
            if n.id == new_id || old.key != sig.key {
                continue;
            }
            let path = vault_dir().join(&n.rel_path);
            if sig.opposes(&old) {
                update_frontmatter(&path, |fm| {
                    fm.insert("status".into(), json!("superseded"));
                    fm.insert("superseded_by".into(), json!(new_id));
                    fm.insert("superseded_at".into(), json!(now));
                })?;
                superseded.push(n.id.clone());
                links.push(format!("- Supersedes [[{}]] ({} {} → {})", n.id, sig.key, old.arrow(), sig.arrow()));
            } else if old.direction == sig.direction {
                reinforced += n.frontmatter["reinforced"].as_u64().unwrap_or(0) + 1;
                update_frontmatter(&path, |fm| {
                    fm.insert("status".into(), json!("merged"));
                    fm.insert("merged_into".into(), json!(new_id));
                })?;
                merged.push(n.id.clone());
                links.push(format!("- Reinforces [[{}]] ({} {})", n.id, sig.key, sig.arrow()));
            }
        }
    }

    let mut extra = Map::new();
    if let Some(primary) = signals.first() {
        extra.insert("rule_key".into(), json!(primary.key));
        extra.insert("direction".into(), json!(primary.direction));
        if signals.len() > 1 {
            extra.insert("also".into(), json!(signals[1..].iter().map(|s| format!("{}:{}", s.key, s.direction)).collect::<Vec<_>>()));
        }
    }
    extra.insert("confidence".into(), json!(base_confidence(actor)));
    extra.insert("actor".into(), json!(actor));
    extra.insert("reinforced".into(), json!(reinforced));
    extra.insert("status".into(), json!("active"));
    extra.insert("created".into(), json!(now));
    let full_body = if links.is_empty() { body.to_string() } else { format!("{}\n\n## Rule History\n{}", body.trim(), links.join("\n")) };
    let p = write_note_fm(&cslug, subfolder, &new_id, title, &full_body, tags, &extra)?;
    Ok(RuleOutcome { note_path: p.to_string_lossy().to_string(), superseded, merged })
}

/// Retire every active rule about one setting. A rule that was also about something else carries on
/// as a new note without that part, because the old one quotes what was said about both.
pub fn forget_rule(channel_slug: &str, rule_key: &str) -> Result<(), String> {
    let cslug = slugify(channel_slug);
    let now = Utc::now().to_rfc3339();
    let active: Vec<VaultNote> = list_notes(Some(&cslug)).into_iter().filter(|n| !n.is_retired() && !n.rel_path.starts_with("_global/")).collect();
    let about = |n: &VaultNote| -> Vec<RuleSignal> {
        let fm = &n.frontmatter;
        let main = fm["rule_key"].as_str().map(|k| RuleSignal::new(k, fm["direction"].as_str().unwrap_or("")));
        let also = fm["also"].as_array().into_iter().flatten().filter_map(Value::as_str).filter_map(|s| s.split_once(':')).map(|(k, d)| RuleSignal::new(k, d));
        main.into_iter().chain(also).collect()
    };
    let said_at = |n: &VaultNote| n.frontmatter["created"].as_str().and_then(|c| DateTime::parse_from_rfc3339(c).ok());
    for n in &active {
        let fm = &n.frontmatter;
        let mut signals = about(n);
        if !signals.iter().any(|s| s.key == rule_key) {
            continue;
        }
        update_frontmatter(&vault_dir().join(&n.rel_path), |fm| {
            fm.insert("status".into(), json!("forgotten"));
            fm.insert("forgotten_at".into(), json!(now));
        })?;
        // A rule of its own about one of the others, or a newer mention of it, counts instead of this one.
        let said_better = |k: &str, o: &VaultNote| o.id != n.id && (o.frontmatter["rule_key"] == k || (said_at(o) > said_at(n) && about(o).iter().any(|x| x.key == k)));
        signals.retain(|s| s.key != rule_key && !s.key.starts_with("edit.") && !active.iter().any(|o| said_better(&s.key, o)));
        if signals.is_empty() {
            continue;
        }
        let kept = signals.iter().map(|s| format!("{} {}", s.key, s.arrow())).collect::<Vec<_>>().join(", ");
        let rest = record_learned_rule(
            &cslug,
            &NewRule {
                subfolder: "patterns",
                note_slug: &format!("kept-{}", n.id),
                title: "Learned Fix, in part",
                body: &format!("- **Still wanted:** {kept}\n- The rest of [[{}]] was forgotten.", n.id),
                tags: &["learned-fix".into(), cslug.clone()],
                signals: &signals,
                actor: fm["actor"].as_str().unwrap_or("human"),
            },
        )?;
        // It's as old, and was said as often, as the rule it comes from.
        update_frontmatter(Path::new(&rest.note_path), |new| {
            for k in ["created", "reinforced"] {
                if !fm[k].is_null() {
                    new.insert(k.into(), fm[k].clone());
                }
            }
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Graph, CRUD & consolidation
// ---------------------------------------------------------------------------

pub fn build_graph(channel_slug: Option<&str>) -> Value {
    let notes = list_notes(channel_slug);
    let by_stem: HashMap<String, String> = notes.iter().map(|n| (n.id.to_lowercase(), n.rel_path.clone())).collect();
    let mut backlinks: HashMap<String, usize> = HashMap::new();
    let mut edges = Vec::new();
    for n in &notes {
        for link in &n.links {
            if let Some(target) = by_stem.get(&link.to_lowercase())
                && target != &n.rel_path {
                    edges.push(json!({"source": n.rel_path, "target": target}));
                    *backlinks.entry(target.clone()).or_default() += 1;
                }
        }
    }
    let nodes: Vec<Value> = notes
        .iter()
        .map(|n| {
            let parts: Vec<&str> = n.rel_path.split('/').collect();
            let group = if parts.first() == Some(&"channels") {
                if parts.len() >= 4 { parts[2] } else { "channel_root" }
            } else {
                "global"
            };
            json!({
                "id": n.rel_path,
                "label": n.title.chars().take(42).collect::<String>(),
                "title": n.title,
                "stem": n.id,
                "group": group,
                "tags": n.tags,
                "links": n.links,
                "link_count": n.links.len(),
                "backlinks": backlinks.get(&n.rel_path).copied().unwrap_or(0),
                "status": n.status(),
                "rule_key": n.frontmatter["rule_key"].as_str().unwrap_or(""),
                "summary": note_summary(n)
            })
        })
        .collect();
    json!({"nodes": nodes, "edges": edges, "total_notes": notes.len()})
}

/// Resolve a `[[wikilink]]` stem to a note path (case-insensitive), preferring the channel.
pub fn resolve_wikilink(stem: &str, channel_slug: Option<&str>) -> Option<String> {
    let low = stem.trim().to_lowercase();
    list_notes(channel_slug).into_iter().find(|n| n.id.to_lowercase() == low).map(|n| n.rel_path)
}

pub fn read_note_rel(rel_path: &str) -> Option<VaultNote> {
    let target = safe_join(&vault_dir(), rel_path).ok()?;
    let base = fs::canonicalize(vault_dir()).ok()?;
    let canon = fs::canonicalize(&target).ok()?;
    if !canon.starts_with(&base) {
        return None;
    }
    parse_note(&target)
}

pub fn save_note_rel(rel_path: &str, raw: &str) -> Result<VaultNote, String> {
    let target = safe_join(&vault_dir(), rel_path)?;
    if target.extension().and_then(|e| e.to_str()) != Some("md") {
        return Err("Only Markdown (.md) notes can be saved".into());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        // Block symlinked folders escaping the vault.
        let base = fs::canonicalize(vault_dir()).map_err(|e| e.to_string())?;
        let cp = fs::canonicalize(parent).map_err(|e| e.to_string())?;
        if !cp.starts_with(&base) {
            return Err("Invalid vault path".into());
        }
    }
    fs::write(&target, raw).map_err(|e| e.to_string())?;
    parse_note(&target).ok_or_else(|| "Failed to re-parse note".into())
}

pub fn consolidate_channel_rules(channel_slug: &str) -> Result<String, String> {
    let cslug = slugify(channel_slug);
    let cdir = channel_dir(&cslug);
    if !cdir.exists() {
        return Err("Channel vault not found".into());
    }
    let prof = load_channel_profile(&cslug);
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let mut lines = vec![
        "---".to_string(),
        format!("channel: {cslug}"),
        format!("compiled_at: {now}"),
        format!("tags: [rules, compiled, {cslug}]"),
        "---".to_string(),
        format!("# What CutLoop learned for {}", prof["display_name"].as_str().unwrap_or(&cslug)),
        String::new(),
        "## Core Targets".into(),
        "- Inherits universal physics from [[core_rules]].".into(),
        format!(
            "- Pipeline: `{}` | Default layout: `{}`",
            prof["pipeline"].as_str().unwrap_or("vod_clip"),
            prof["layout"]["default_mode"].as_str().unwrap_or("full_action")
        ),
        format!(
            "- Audio: target `{} LUFS`, BGM volume `{}`",
            prof["audio"]["target_lufs"].as_f64().unwrap_or(-14.0),
            prof["audio"]["bgm"]["volume"].as_f64().or(prof["audio"]["bgm_volume"].as_f64()).unwrap_or(0.30)
        ),
        format!(
            "- Pacing: cuts/min `{}` | min silence `{}s`",
            prof["pacing"]["target_cuts_per_min"].as_f64().unwrap_or(18.0),
            prof["pacing"]["min_silence_sec"].as_f64().unwrap_or(0.40)
        ),
        String::new(),
    ];

    let all = list_notes(Some(&cslug));
    let refs: Vec<&VaultNote> = all.iter().filter(|n| n.rel_path.contains("/references/")).take(5).collect();
    if !refs.is_empty() {
        lines.push("## Cloned Reference Short Styles".into());
        for r in refs {
            lines.push(format!("- [[{}]]: {}", r.id, note_summary(r)));
        }
        lines.push(String::new());
    }

    let rules = rule_views(&cslug);
    let active: Vec<&RuleView> = rules.iter().filter(|r| r.status == "active").take(14).collect();
    if !active.is_empty() {
        lines.push("## Active Learned Rules (highest confidence first)".into());
        for r in &active {
            lines.push(format!("- **{} {}** (conf {:.2}) [[{}]]: {}", r.key, r.arrow, r.effective_confidence, r.note, r.summary));
        }
        lines.push(String::new());
    }

    // Free-form feedback notes that predate structured rules (never retired).
    let freeform: Vec<&VaultNote> = all
        .iter()
        .filter(|n| (n.rel_path.contains("/mistakes/") || n.rel_path.contains("/patterns/")) && !n.frontmatter["rule_key"].is_string() && !n.is_retired())
        .take(8)
        .collect();
    if !freeform.is_empty() {
        lines.push("## Learned Human Feedback (Never Repeat)".into());
        for m in freeform {
            lines.push(format!("- [[{}]]: {}", m.id, note_summary(m)));
        }
        lines.push(String::new());
    }

    let retired: Vec<&RuleView> = rules.iter().filter(|r| r.status != "active").take(12).collect();
    if !retired.is_empty() {
        lines.push("## Superseded (history only — never sent to the model)".into());
        for r in retired {
            let by = if r.superseded_by.is_empty() { String::new() } else { format!(" by [[{}]]", r.superseded_by) };
            lines.push(format!("- ~~{} {}~~ [[{}]] → {}{by}", r.key, r.arrow, r.note, r.status));
        }
        lines.push(String::new());
    }

    let compiled = format!("{}\n", lines.join("\n").trim());
    fs::write(cdir.join("RULES_COMPILED.md"), &compiled).map_err(|e| e.to_string())?;
    Ok(compiled)
}

/// Strip the history-only section so superseded rules never reach the LLM.
pub fn strip_superseded_section(compiled: &str) -> String {
    match compiled.find("## Superseded") {
        Some(idx) => compiled[..idx].trim_end().to_string(),
        None => compiled.to_string(),
    }
}

pub fn get_compiled_context(channel_slug: &str, query: &str) -> String {
    let mut parts = Vec::new();
    if let Ok(g) = fs::read_to_string(vault_dir().join("_global").join("core_rules.md")) {
        parts.push(g.chars().take(1400).collect::<String>());
    }
    if let Ok(c) = fs::read_to_string(channel_dir(channel_slug).join("RULES_COMPILED.md")) {
        parts.push(strip_superseded_section(&c).chars().take(2600).collect::<String>());
    }
    if !query.trim().is_empty() {
        let notes: Vec<VaultNote> = list_notes(Some(channel_slug)).into_iter().filter(|n| !n.is_retired() && !n.id.eq_ignore_ascii_case("RULES_COMPILED")).collect();
        let hits: Vec<String> = bm25_rank(&notes, query)
            .into_iter()
            .take(3)
            .map(|(i, _)| format!("### Note [[{}]]\n{}", notes[i].id, notes[i].body.chars().take(500).collect::<String>()))
            .collect();
        if !hits.is_empty() {
            parts.push(hits.join("\n\n"));
        }
    }
    parts.join("\n\n---\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, title: &str, body: &str, tags: &[&str], mtime: u64) -> VaultNote {
        VaultNote {
            rel_path: format!("channels/x/mistakes/{id}.md"),
            id: id.into(),
            title: title.into(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            links: vec![],
            body: body.into(),
            raw: String::new(),
            mtime,
            frontmatter: json!({}),
        }
    }

    #[test]
    fn slugify_cases() {
        assert_eq!(slugify("How Cars Work!"), "how-cars-work");
        assert_eq!(slugify("   "), "channel");
        assert_eq!(slugify("../../etc"), "etc");
    }

    #[test]
    fn parses_frontmatter_tags_and_wikilinks() {
        let raw = "---\nchannel: x\ntags: [a, b]\nrule_key: bgm.volume\n---\n# Title Here\n\nSee [[core_rules]] and [[RULES_COMPILED|rules]] and [[note#Heading]].\n";
        let n = parse_note_str(raw, "n1", "channels/x/n1.md", 5);
        assert_eq!(n.title, "Title Here");
        assert_eq!(n.tags, vec!["a", "b"]);
        assert_eq!(n.links, vec!["RULES_COMPILED", "core_rules", "note"]);
        assert_eq!(n.frontmatter["rule_key"], "bgm.volume");
        let plain = parse_note_str("no fm [[x]]", "p", "p.md", 0);
        assert_eq!(plain.links, vec!["x"]);
        assert_eq!(plain.title, "p");
        let csv = parse_note_str("---\ntags: a, b\n---\nbody", "c", "c.md", 0);
        assert_eq!(csv.tags, vec!["a", "b"]);
    }

    #[test]
    fn bm25_ranks_relevant_notes_first() {
        let notes = vec![
            note("a", "Captions too small", "Make captions bigger for mobile", &["captions"], 1),
            note("b", "Music too loud", "Lowered BGM music volume under dialogue", &["audio", "music"], 2),
            note("c", "Pacing", "Dead air trimmed, faster pacing", &["pacing"], 3),
        ];
        let r = bm25_rank(&notes, "the music is too loud");
        assert_eq!(r[0].0, 1);
        let r = bm25_rank(&notes, "captions");
        assert_eq!(r[0].0, 0);
        assert!(bm25_rank(&notes, "the a an").is_empty(), "stopword-only query matches nothing");
    }

    #[test]
    fn classifies_critique_directions() {
        assert_eq!(classify_critique("Music is too loud"), vec![RuleSignal::new("bgm.volume", "decrease")]);
        assert_eq!(classify_critique("actually make music slightly louder"), vec![RuleSignal::new("bgm.volume", "increase")]);
        assert_eq!(classify_critique("I can't hear the music at all"), vec![RuleSignal::new("bgm.volume", "increase")]);
        assert_eq!(classify_critique("music drowns out the voice")[0], RuleSignal::new("bgm.volume", "decrease"));
        assert_eq!(classify_critique("pacing feels too slow"), vec![RuleSignal::new("pacing.silence_trim", "increase")]);
        assert_eq!(classify_critique("way too choppy, let it breathe"), vec![RuleSignal::new("pacing.silence_trim", "decrease")]);
        assert!(classify_critique("captions are tiny, make them bigger").contains(&RuleSignal::new("captions.size", "increase")));
        assert!(classify_critique("remove the whoosh sound effect").contains(&RuleSignal::new("sfx.hook", "disable")));
        assert!(classify_critique("add a punch-in sound effect at the start").contains(&RuleSignal::new("sfx.hook", "enable")));
        assert!(classify_critique("don't bleep the swearing").contains(&RuleSignal::new("captions.censor", "disable")));
        assert!(classify_critique("voice is too quiet").contains(&RuleSignal::new("audio.loudness", "increase")));
        assert!(classify_critique("great clip").is_empty());
    }

    #[test]
    fn opposites_and_confidence() {
        assert!(RuleSignal::new("k", "increase").opposes(&RuleSignal::new("k", "decrease")));
        assert!(!RuleSignal::new("k", "increase").opposes(&RuleSignal::new("j", "decrease")));
        assert!(RuleSignal::new("k", "enable").opposes(&RuleSignal::new("k", "disable")));
        assert!(base_confidence("human-gold") > base_confidence("human"));
        assert!((effective_confidence(0.8, 0.0, 0) - 0.8).abs() < 1e-9);
        assert!((effective_confidence(0.8, 120.0, 0) - 0.4).abs() < 1e-9, "half-life 120 days");
        assert_eq!(effective_confidence(0.95, 0.0, 5), 0.99, "capped");
    }

    #[test]
    fn strips_superseded_section() {
        let c = "# Rules\n- keep\n\n## Superseded (history)\n- ~~old~~\n";
        assert_eq!(strip_superseded_section(c), "# Rules\n- keep");
        assert_eq!(strip_superseded_section("plain"), "plain");
    }

    #[test]
    fn frontmatter_render_roundtrip() {
        let s = render_note(&json!({"status": "active", "tags": ["a: b", "c"]}), "# T\n\nbody");
        let n = parse_note_str(&s, "t", "t.md", 0);
        assert_eq!(n.frontmatter["status"], "active");
        assert_eq!(n.tags, vec!["a: b", "c"], "special characters survive via proper YAML quoting");
        assert_eq!(n.title, "T");
    }
}
