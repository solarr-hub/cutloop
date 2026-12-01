use crate::config::vault_dir;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub fn slugify(input: &str) -> String {
    let re = Regex::new(r"[^a-z0-9]+").unwrap();
    let lowered = input.to_lowercase();
    let s = re.replace_all(&lowered, "-");
    let trimmed = s.trim_matches('-');
    if trimmed.is_empty() {
        "channel".into()
    } else {
        trimmed.to_string()
    }
}

pub fn channel_dir(slug: &str) -> PathBuf {
    vault_dir().join("channels").join(slugify(slug))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultNote {
    pub rel_path: String,
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub links: Vec<String>,
    pub body: String,
    pub raw: String,
    pub mtime: u64,
}

pub fn ensure_channel_vault(
    slug: &str,
    display_name: &str,
    niche: &str,
    pipeline: &str,
    platforms: &[String],
    layout_mode: &str,
) -> PathBuf {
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
        prof["channel_id"] = json!(cslug);
        prof["display_name"] = json!(if display_name.is_empty() { &cslug } else { display_name });
        prof["niche"] = json!(niche);
        prof["pipeline"] = json!(pipeline);
        prof["platforms"] = json!(if platforms.is_empty() {
            vec!["youtube_shorts", "tiktok", "instagram_reels"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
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
    let target = if p.exists() {
        p
    } else {
        vault_dir().join("channels").join("_template").join("PROFILE.yaml")
    };
    if let Ok(raw) = fs::read_to_string(target) {
        if let Ok(val) = serde_yaml::from_str::<Value>(&raw) {
            return val;
        }
    }
    json!({"channel_id": slugify(slug), "display_name": slug})
}

pub fn save_channel_profile(slug: &str, profile: &Value) -> Result<(), String> {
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
                .filter(|p| {
                    p.is_dir()
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("_")
                            .starts_with('_')
                })
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();

    dirs.into_iter()
        .map(|d| {
            let slug = d.file_name().unwrap().to_string_lossy().to_string();
            let prof = load_channel_profile(&slug);
            let dpo_path = d.join("datasets").join("editor_dpo.jsonl");
            let dpo_pairs = fs::read_to_string(&dpo_path)
                .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                .unwrap_or(0);
            let ref_count = count_md(&d.join("references"));
            let mistake_count = count_md(&d.join("mistakes"));
            json!({
                "slug": slug,
                "display_name": prof["display_name"].as_str().unwrap_or(&slug),
                "niche": prof["niche"].as_str().unwrap_or(""),
                "pipeline": prof["pipeline"].as_str().unwrap_or("vod_clip"),
                "platforms": prof["platforms"],
                "profile": prof,
                "stats": {
                    "dpo_pairs": dpo_pairs,
                    "reference_shorts": ref_count,
                    "learned_mistakes": mistake_count
                }
            })
        })
        .collect()
}

fn count_md(dir: &Path) -> usize {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
                .count()
        })
        .unwrap_or(0)
}

pub fn parse_note(path: &Path) -> Option<VaultNote> {
    let raw = fs::read_to_string(path).ok()?;
    let fm_re = Regex::new(r"(?s)^---\s*\r?\n(.*?)\r?\n---\s*\r?\n?").unwrap();
    let mut tags = Vec::new();
    let body = if let Some(caps) = fm_re.captures(&raw) {
        if let Ok(fm) = serde_yaml::from_str::<Value>(&caps[1]) {
            if let Some(arr) = fm["tags"].as_array() {
                tags = arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            }
        }
        raw[caps.get(0)?.end()..].trim().to_string()
    } else {
        raw.trim().to_string()
    };

    let wl_re = Regex::new(r"\[\[([^\]|#]+)(?:#[^\]|]+)?(?:\|[^\]]+)?\]\]").unwrap();
    let mut link_set = BTreeSet::new();
    for cap in wl_re.captures_iter(&body) {
        let l = cap[1].trim();
        if !l.is_empty() {
            link_set.insert(l.to_string());
        }
    }

    let id = path.file_stem()?.to_string_lossy().to_string();
    let title = body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_string()))
        .unwrap_or_else(|| id.clone());

    let rel_path = path
        .strip_prefix(vault_dir())
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let mtime = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    Some(VaultNote {
        rel_path,
        id,
        title,
        tags,
        links: link_set.into_iter().collect(),
        body,
        raw,
        mtime,
    })
}

pub fn write_note(
    channel_slug: &str,
    subfolder: &str,
    note_slug: &str,
    title: &str,
    body_md: &str,
    tags: &[String],
) -> Result<PathBuf, String> {
    let cslug = slugify(channel_slug);
    let cdir = ensure_channel_vault(&cslug, &cslug, "General", "vod_clip", &[], "full_action");
    let folder = cdir.join(subfolder);
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let target = folder.join(format!("{}.md", slugify(note_slug)));
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let tags_yaml = tags.join(", ");
    let content = format!(
        "---\nchannel: {cslug}\ncategory: {subfolder}\nupdated: {now}\ntags: [{tags_yaml}]\n---\n# {title}\n\n{}\n",
        body_md.trim()
    );
    fs::write(&target, content).map_err(|e| e.to_string())?;
    Ok(target)
}

pub fn list_notes(channel_slug: Option<&str>) -> Vec<VaultNote> {
    let mut roots = vec![vault_dir().join("_global")];
    if let Some(ch) = channel_slug.filter(|s| !s.is_empty()) {
        roots.push(channel_dir(ch));
    } else {
        let croot = vault_dir().join("channels");
        if let Ok(rd) = fs::read_dir(croot) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() && !p.file_name().unwrap().to_string_lossy().starts_with('_') {
                    roots.push(p);
                }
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
            if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md") {
                if let Some(n) = parse_note(p) {
                    out.push(n);
                }
            }
        }
    }
    out.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    out
}

pub fn search_notes(query: &str, channel_slug: Option<&str>, limit: usize) -> Vec<VaultNote> {
    let terms: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1)
        .map(String::from)
        .collect();
    let notes = list_notes(channel_slug);
    if terms.is_empty() {
        return notes.into_iter().take(limit).collect();
    }
    let mut scored: Vec<(usize, VaultNote)> = notes
        .into_iter()
        .filter_map(|n| {
            let hay = format!("{} {} {}", n.title, n.tags.join(" "), n.body).to_lowercase();
            let tlow = n.title.to_lowercase();
            let score: usize = terms
                .iter()
                .map(|t| if tlow.contains(t) { 3 } else if hay.contains(t) { 1 } else { 0 })
                .sum();
            if score > 0 { Some((score, n)) } else { None }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.mtime.cmp(&a.1.mtime)));
    scored.into_iter().take(limit).map(|(_, n)| n).collect()
}

pub fn build_graph(channel_slug: Option<&str>) -> Value {
    let notes = list_notes(channel_slug);
    let mut by_stem: HashMap<String, String> = HashMap::new();
    for n in &notes {
        by_stem.insert(n.id.to_lowercase(), n.rel_path.clone());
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
            let lbl: String = n.title.chars().take(42).collect();
            json!({
                "id": n.rel_path,
                "label": lbl,
                "stem": n.id,
                "group": group,
                "tags": n.tags,
                "link_count": n.links.len()
            })
        })
        .collect();

    let mut edges = Vec::new();
    for n in &notes {
        for link in &n.links {
            if let Some(target) = by_stem.get(&link.to_lowercase()) {
                if target != &n.rel_path {
                    edges.push(json!({"source": n.rel_path, "target": target}));
                }
            }
        }
    }
    json!({"nodes": nodes, "edges": edges, "total_notes": notes.len()})
}

pub fn read_note_rel(rel_path: &str) -> Option<VaultNote> {
    let base = fs::canonicalize(vault_dir()).ok()?;
    let target = fs::canonicalize(vault_dir().join(rel_path)).ok()?;
    if !target.starts_with(&base) {
        return None;
    }
    parse_note(&target)
}

pub fn save_note_rel(rel_path: &str, raw: &str) -> Result<VaultNote, String> {
    if rel_path.contains("..") {
        return Err("Invalid vault path".into());
    }
    let target = vault_dir().join(rel_path);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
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
        format!("# Compiled Rules — {}", prof["display_name"].as_str().unwrap_or(&cslug)),
        "".into(),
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
            prof["audio"]["bgm_volume"].as_f64().unwrap_or(0.30)
        ),
        format!(
            "- Pacing: cuts/min `{}` | min silence `{}s`",
            prof["pacing"]["target_cuts_per_min"].as_f64().unwrap_or(18.0),
            prof["pacing"]["min_silence_sec"].as_f64().unwrap_or(0.40)
        ),
        "".into(),
    ];

    let all = list_notes(Some(&cslug));
    let refs: Vec<&VaultNote> = all.iter().filter(|n| n.rel_path.contains("/references/")).take(5).collect();
    if !refs.is_empty() {
        lines.push("## Cloned Reference Short Styles".into());
        for r in refs {
            let first = r.body.lines().find(|l| l.trim().starts_with("- ")).unwrap_or(&r.title);
            lines.push(format!("- [[{}]]: {}", r.id, first.trim().trim_start_matches("- ")));
        }
        lines.push("".into());
    }

    let mistakes: Vec<&VaultNote> = all.iter().filter(|n| n.rel_path.contains("/mistakes/")).take(10).collect();
    if !mistakes.is_empty() {
        lines.push("## Learned Human Feedback (Never Repeat)".into());
        for m in mistakes {
            let first = m.body.lines().find(|l| l.trim().starts_with("- ")).unwrap_or(&m.title);
            lines.push(format!("- [[{}]]: {}", m.id, first.trim().trim_start_matches("- ")));
        }
        lines.push("".into());
    }

    let compiled = format!("{}\n", lines.join("\n").trim());
    fs::write(cdir.join("RULES_COMPILED.md"), &compiled).map_err(|e| e.to_string())?;
    Ok(compiled)
}

pub fn get_compiled_context(channel_slug: &str, query: &str) -> String {
    let mut parts = Vec::new();
    if let Ok(g) = fs::read_to_string(vault_dir().join("_global").join("core_rules.md")) {
        parts.push(g.chars().take(1400).collect::<String>());
    }
    if let Ok(c) = fs::read_to_string(channel_dir(channel_slug).join("RULES_COMPILED.md")) {
        parts.push(c.chars().take(2600).collect::<String>());
    }
    if !query.trim().is_empty() {
        let hits = search_notes(query, Some(channel_slug), 3);
        if !hits.is_empty() {
            let snips: Vec<String> = hits
                .iter()
                .map(|h| format!("### Note [[{}]]\n{}", h.id, h.body.chars().take(500).collect::<String>()))
                .collect();
            parts.push(snips.join("\n\n"));
        }
    }
    parts.join("\n\n---\n\n")
}
