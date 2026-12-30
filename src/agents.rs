//! Multi-Agent Studio Orchestrator + Hermes/OpenClaw-inspired Pure-Rust Vault Personas & Skills.
//!
//! * 8 specialized agent roles (`niche_finder`, `harvester_scriptwriter`, `video_editor`,
//!   `vl_critic`, `title_maker`, `description_maker`, `thumbnail_picker`, `vault_curator`)
//! * 3 built-in team presets (`solo_creator`, `growth_squad`, `media_factory`) with configurable
//!   agent count, target channel count, and per-role model overrides
//! * OpenClaw-style editable Markdown personas (`vault/agents/<role>/SOUL.md`, `MEMORY.md`)
//! * Hermes-style self-improving procedural skills (`vault/skills/<slug>/SKILL.md`) with trigger
//!   matching, auto-injection into prompts, and crystallization from recurring wins/critiques
//! * Optional Discord / Telegram / Webhook remote review cards

use crate::config::{load_settings, save_env_updates, vault_dir};
use crate::db::{self, ClipRecord};
use crate::router::{Endpoint, chat_json, editor_endpoint};
use crate::vault::{ensure_channel_vault, get_compiled_context, load_channel_profile, slugify};
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRoleSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub default_soul: &'static str,
}

pub const AGENT_ROLES: &[AgentRoleSpec] = &[
    AgentRoleSpec {
        id: "niche_finder",
        name: "Niche Finder & Trend Scout",
        category: "strategy",
        description: "Discovers high-retention sub-niches, viral hook formulas, outlier angles, and target VOD/topic lists.",
        default_soul: "# Niche Finder & Trend Scout\n\nYou hunt for high-retention, repeatable short-form niches (Car Engineering, Drag/F1, Gaming VODs, Podcasts, Faceless Explainers).\nAlways propose concrete sub-niches, 3-second visual hooks, target channels/VOD types, and realistic upload cadences.\n",
    },
    AgentRoleSpec {
        id: "harvester_scriptwriter",
        name: "Clip Harvester & Scriptwriter",
        category: "creation",
        description: "Picks highest-retention 30-90s highlight windows from VODs or writes hook-first faceless explainer scripts.",
        default_soul: "# Clip Harvester & Scriptwriter\n\nLead with maximum curiosity or payoff tension in the first 2.5 seconds. Zero slow intros, zero 'hey guys'.\nStructure every Short as: Hook (0-3s) -> Escalation (3-25s) -> Twist/Proof (25-45s) -> Punchy Loop/CTA.\n",
    },
    AgentRoleSpec {
        id: "video_editor",
        name: "Video Editor Agent",
        category: "production",
        description: "Generates and patches FFmpeg edit plans (cuts, pacing, crops, layouts, captions, BGM ducking, SFX).",
        default_soul: "# Video Editor Agent\n\nTranslate channel Taste Vault rules and human critiques into exact, surgical JSON plan patches.\nRespect audio headroom (-14 LUFS voice, sidechain-ducked BGM), tight pacing (<0.35s dead air), and clean 9:16 framing.\n",
    },
    AgentRoleSpec {
        id: "vl_critic",
        name: "VL Quality Critic (Eyes)",
        category: "quality",
        description: "Inspects keyframe contact sheets, audio excerpts, and 0-VRAM signal probes before human review.",
        default_soul: "# VL Quality Critic\n\nBe ruthless about the first 3 seconds, caption readability, subject framing, blur, and audio balance.\nOnly PASS clips that look ready to post on YouTube Shorts, TikTok, and Instagram Reels.\n",
    },
    AgentRoleSpec {
        id: "title_maker",
        name: "Title Maker Agent",
        category: "packaging",
        description: "Generates 5-10 high-CTR Shorts/TikTok/Reels titles and A/B title variants matched to the channel's Vault.",
        default_soul: "# Title Maker Agent\n\nWrite short, curiosity-gap titles (under 55 chars ideal for Shorts) that pair with the opening frame without repeating captions word-for-word.\nProduce distinct A/B angles: curiosity, shock/numbers, challenge, and direct payoff.\n",
    },
    AgentRoleSpec {
        id: "description_maker",
        name: "Description & Hashtag Maker",
        category: "packaging",
        description: "Writes platform-tailored descriptions, SEO keywords, hashtags, and engagement-bait pinned comments.",
        default_soul: "# Description & Hashtag Maker\n\nTailor every caption to the platform: concise SEO + #Shorts on YouTube, punchy hook + 4-6 niche tags on TikTok, story-driven + 8-12 tags on Instagram Reels.\nAlways include a natural pinned comment question to boost comment velocity.\n",
    },
    AgentRoleSpec {
        id: "thumbnail_picker",
        name: "Thumbnail & Hook-Frame Picker",
        category: "packaging",
        description: "Selects the sharpest, highest-contrast hook frame and recommends 2-4 word overlay text.",
        default_soul: "# Thumbnail & Hook-Frame Picker\n\nPick frames with clear focal contrast, expressive emotion or peak action, and zero motion blur. Keep overlay text to 2-4 punchy words max.\n",
    },
    AgentRoleSpec {
        id: "vault_curator",
        name: "Vault Memory Curator",
        category: "learning",
        description: "Consolidates critiques, resolves rule contradictions, and crystallizes winning recipes into SKILL.md files.",
        default_soul: "# Vault Memory Curator\n\nDistill noisy critiques into crisp, non-contradictory rules and reusable procedural skills so local student models improve every week.\n",
    },
];

pub fn team_presets() -> Vec<Value> {
    vec![
        json!({
            "id": "solo_creator",
            "name": "Solo Creator",
            "agent_count": 2,
            "target_channels": 2,
            "recommended_workers": 1,
            "hardware_hint": "16 GB RAM CPU or 8-12 GB VRAM GPU (e.g. RTX 4070)",
            "roles": ["video_editor", "vl_critic", "title_maker", "description_maker"],
            "summary": "Lean local editing + VL Eyes critic + fast packaging sharing 1 local model."
        }),
        json!({
            "id": "growth_squad",
            "name": "Growth Squad",
            "agent_count": 5,
            "target_channels": 8,
            "recommended_workers": 2,
            "hardware_hint": "12-24 GB VRAM GPU or 64-128 GB RAM CPU Server",
            "roles": ["niche_finder", "harvester_scriptwriter", "video_editor", "vl_critic", "title_maker", "description_maker", "thumbnail_picker"],
            "summary": "Full creative squad: Niche Finder, Harvester, Editor, VL Eyes, Title & Description Makers."
        }),
        json!({
            "id": "media_factory",
            "name": "Media Factory",
            "agent_count": 24,
            "target_channels": 30,
            "recommended_workers": 6,
            "hardware_hint": "128 GB RAM Multi-Core Server or 48-500 GB VRAM vLLM Cluster",
            "roles": ["niche_finder", "harvester_scriptwriter", "video_editor", "vl_critic", "title_maker", "description_maker", "thumbnail_picker", "vault_curator"],
            "summary": "Parallel multi-channel pods running 10-40+ channels with autonomous scheduling & Redis/HTTP workers."
        }),
    ]
}

/// Ensure OpenClaw-style `vault/agents/<role>/SOUL.md` + `MEMORY.md` and starter Hermes `vault/skills/` exist.
pub fn ensure_agent_vault() {
    let agents_root = vault_dir().join("agents");
    let _ = fs::create_dir_all(&agents_root);
    for r in AGENT_ROLES {
        let dir = agents_root.join(r.id);
        let _ = fs::create_dir_all(&dir);
        let soul = dir.join("SOUL.md");
        if !soul.exists() {
            let content = format!(
                "---\nrole: {}\nname: \"{}\"\ncategory: {}\n---\n\n{}",
                r.id, r.name, r.category, r.default_soul
            );
            let _ = fs::write(&soul, content);
        }
        let mem = dir.join("MEMORY.md");
        if !mem.exists() {
            let content = format!(
                "---\nrole: {}\ntype: agent_memory\n---\n\n# {} — Bounded Memory\n\n- Keep notes concise and high-signal.\n",
                r.id, r.name
            );
            let _ = fs::write(&mem, content);
        }
    }

    let skills_root = vault_dir().join("skills");
    let _ = fs::create_dir_all(&skills_root);
    let starter_skills = [
        (
            "viral-3s-hook",
            "Viral 3-Second Hook Formula",
            "hook, pacing, intro, retention, shorts",
            "# Viral 3-Second Hook Formula\n\n1. Start directly on peak motion or the boldest claim at `0.0s`.\n2. Cut all breathing room / dead air longer than `0.30s` in the first 5 seconds.\n3. Pair a subtle `0:00` punch SFX with centered 3-word captions above the platform UI safe zone.\n",
        ),
        (
            "car-exhaust-pacing",
            "Car Clips & Engineering Pacing",
            "car, exhaust, drag, f1, nascar, engine, automotive",
            "# Car Clips & Engineering Pacing\n\n1. Duck background music heavily (`-18 dB` under engine revs/exhaust notes) so real exhaust audio shines.\n2. Keep average cut cadence between `14-24 cuts/min` during action sequences.\n3. Use `full_action` 9:16 motion-tracked framing centered on the vehicle.\n",
        ),
        (
            "gaming-facecam-split",
            "Gaming VOD Split Facecam",
            "gaming, vod, stream, facecam, clip, twitch",
            "# Gaming VOD Split Facecam\n\n1. Use `split_facecam` (top reaction cam, bottom gameplay) during dialogue and swap to `full_facecam` on huge reactions.\n2. Auto-censor and bleep profanity cleanly while keeping caption timing frame-accurate.\n3. Normalize voice to `-14 LUFS` and trim pauses longer than `0.32s`.\n",
        ),
    ];
    for (slug, name, triggers, body) in starter_skills {
        let dir = skills_root.join(slug);
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("SKILL.md");
        if !path.exists() {
            let content = format!(
                "---\nname: \"{}\"\nslug: {}\ntriggers: [{}]\nenabled: true\nuses: 0\nupdated: \"{}\"\n---\n\n{}",
                name,
                slug,
                triggers,
                Utc::now().to_rfc3339(),
                body
            );
            let _ = fs::write(path, content);
        }
    }
}

pub fn role_soul_path(role: &str) -> PathBuf {
    vault_dir().join("agents").join(slugify(role)).join("SOUL.md")
}

pub fn role_memory_path(role: &str) -> PathBuf {
    vault_dir().join("agents").join(slugify(role)).join("MEMORY.md")
}

pub fn read_role_persona(role: &str) -> (String, String) {
    ensure_agent_vault();
    let soul = fs::read_to_string(role_soul_path(role)).unwrap_or_default();
    let mem = fs::read_to_string(role_memory_path(role)).unwrap_or_default();
    (soul, mem)
}

pub fn save_role_persona(role: &str, soul: &str, memory: Option<&str>) -> Result<(), String> {
    ensure_agent_vault();
    if !AGENT_ROLES.iter().any(|r| r.id == role) {
        return Err(format!("Unknown agent role '{role}'"));
    }
    let dir = vault_dir().join("agents").join(role);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::write(dir.join("SOUL.md"), soul).map_err(|e| e.to_string())?;
    if let Some(m) = memory {
        fs::write(dir.join("MEMORY.md"), m).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Append a concise learned bullet to an agent's bounded `MEMORY.md` (keeps latest 40 bullets).
pub fn append_role_memory(role: &str, bullet: &str) {
    ensure_agent_vault();
    let path = role_memory_path(role);
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    let entry = format!("- [{}] {}", Utc::now().format("%Y-%m-%d"), bullet.trim());
    if !lines.iter().any(|l| l.ends_with(bullet.trim())) {
        lines.push(entry);
    }
    // Keep frontmatter/header + newest 40 bullets
    let bullet_indices: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("- ")).map(|(i, _)| i).collect();
    if bullet_indices.len() > 40 {
        let drop_n = bullet_indices.len() - 40;
        let to_drop: std::collections::HashSet<usize> = bullet_indices.into_iter().take(drop_n).collect();
        lines = lines.into_iter().enumerate().filter(|(i, _)| !to_drop.contains(i)).map(|(_, l)| l).collect();
    }
    let _ = fs::write(path, format!("{}\n", lines.join("\n")));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDoc {
    pub slug: String,
    pub name: String,
    pub triggers: Vec<String>,
    pub enabled: bool,
    pub body: String,
    pub raw: String,
}

fn parse_skill_md(slug: &str, raw: &str) -> SkillDoc {
    let mut name = slug.to_string();
    let mut triggers = Vec::new();
    let mut enabled = true;
    let mut body = raw.to_string();
    if let Some(rest) = raw.strip_prefix("---")
        && let Some(end) = rest.find("\n---")
    {
        let fm = &rest[..end];
        body = rest[end + 4..].trim().to_string();
        for line in fm.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let val = v.trim().trim_matches('"').trim_matches('\'');
                match k.trim() {
                    "name" if !val.is_empty() => name = val.to_string(),
                    "enabled" => enabled = val != "false",
                    "triggers" => {
                        let inner = val.trim_start_matches('[').trim_end_matches(']');
                        triggers = inner.split(',').map(|s| s.trim().trim_matches('"').to_lowercase()).filter(|s| !s.is_empty()).collect();
                    }
                    _ => {}
                }
            }
        }
    }
    SkillDoc { slug: slug.to_string(), name, triggers, enabled, body, raw: raw.to_string() }
}

pub fn list_skills() -> Vec<SkillDoc> {
    ensure_agent_vault();
    let root = vault_dir().join("skills");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for e in entries.flatten() {
            if e.path().is_dir() {
                let slug = e.file_name().to_string_lossy().to_string();
                let path = e.path().join("SKILL.md");
                if let Ok(raw) = fs::read_to_string(&path) {
                    out.push(parse_skill_md(&slug, &raw));
                }
            }
        }
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

pub fn save_skill(slug: &str, name: &str, triggers: &[String], enabled: bool, body: &str) -> Result<SkillDoc, String> {
    ensure_agent_vault();
    let clean = slugify(slug);
    if clean.is_empty() {
        return Err("Skill slug cannot be empty".into());
    }
    let dir = vault_dir().join("skills").join(&clean);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let trig_str = triggers.iter().map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ");
    let raw = format!(
        "---\nname: \"{}\"\nslug: {}\ntriggers: [{}]\nenabled: {}\nupdated: \"{}\"\n---\n\n{}\n",
        name.replace('"', "'"),
        clean,
        trig_str,
        enabled,
        Utc::now().to_rfc3339(),
        body.trim()
    );
    fs::write(dir.join("SKILL.md"), &raw).map_err(|e| e.to_string())?;
    db::index_memory_fts("skill", "", &clean, name, body);
    Ok(parse_skill_md(&clean, &raw))
}

pub fn delete_skill(slug: &str) -> bool {
    let dir = vault_dir().join("skills").join(slugify(slug));
    dir.exists() && fs::remove_dir_all(dir).is_ok()
}

/// Hermes-style procedural skill matching: find enabled skills whose triggers overlap the query.
pub fn match_skills_context(query: &str, limit: usize) -> String {
    let q = query.to_lowercase();
    let mut scored: Vec<(usize, SkillDoc)> = list_skills()
        .into_iter()
        .filter(|s| s.enabled)
        .filter_map(|s| {
            let hits = s.triggers.iter().filter(|t| q.contains(t.as_str())).count();
            if hits > 0 { Some((hits, s)) } else { None }
        })
        .collect();
    scored.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, s)| format!("### Skill: {}\n{}", s.name, s.body))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Crystallize a winning pattern or resolved critique into a reusable `SKILL.md` in `vault/skills/`.
pub fn crystallize_skill(slug: &str, name: &str, triggers: &[String], recipe: &str) -> Result<SkillDoc, String> {
    save_skill(slug, name, triggers, true, recipe)
}

pub fn role_model_overrides() -> HashMap<String, String> {
    let s = load_settings();
    serde_json::from_str::<HashMap<String, String>>(&s.agent_role_models_json).unwrap_or_default()
}

pub fn endpoint_for_role(role: &str, profile: Option<&Value>) -> Endpoint {
    let mut ep = editor_endpoint(profile);
    // Those names belong to the AI on this PC.
    if crate::brain::endpoint(&load_settings()).is_some() {
        return ep;
    }
    let overrides = role_model_overrides();
    if let Some(m) = overrides.get(role).map(|v| v.trim()).filter(|v| !v.is_empty()) {
        ep.model = m.to_string();
    }
    ep
}

pub fn get_team_config() -> Value {
    ensure_agent_vault();
    let s = load_settings();
    let overrides = role_model_overrides();
    let roles: Vec<Value> = AGENT_ROLES
        .iter()
        .map(|r| {
            let (soul, mem) = read_role_persona(r.id);
            json!({
                "id": r.id,
                "name": r.name,
                "category": r.category,
                "description": r.description,
                "model_override": overrides.get(r.id).cloned().unwrap_or_default(),
                "soul": soul,
                "memory": mem
            })
        })
        .collect();
    json!({
        "preset": s.agent_team_preset,
        "agent_count": s.agent_count,
        "target_channels": s.target_channels,
        "max_concurrent_workers": s.max_concurrent_workers,
        "presets": team_presets(),
        "roles": roles,
        "skills": list_skills(),
        "recent_runs": db::list_agent_runs(None, 25)
    })
}

pub fn save_team_config(preset: &str, agent_count: usize, target_channels: usize, max_workers: Option<usize>, role_models: &HashMap<String, String>) -> Result<Value, String> {
    let mut updates = HashMap::new();
    updates.insert("AGENT_TEAM_PRESET".into(), preset.trim().to_lowercase());
    updates.insert("AGENT_COUNT".into(), agent_count.clamp(1, 256).to_string());
    updates.insert("TARGET_CHANNELS".into(), target_channels.clamp(1, 500).to_string());
    if let Some(w) = max_workers {
        updates.insert("MAX_CONCURRENT_WORKERS".into(), w.clamp(1, 256).to_string());
    }
    updates.insert("AGENT_ROLE_MODELS_JSON".into(), serde_json::to_string(role_models).unwrap_or_else(|_| "{}".into()));
    save_env_updates(&updates)?;
    Ok(get_team_config())
}

// ---------------------------------------------------------------------------
// Executable Specialized Agents (Niche Finder, Title Maker, Description Maker, Scriptwriter)
// ---------------------------------------------------------------------------

async fn ask_json(ep: &Endpoint, system: &str, user: &str, temp: f32) -> Result<(Value, String), String> {
    let msgs = json!([
        {"role": "system", "content": system},
        {"role": "user", "content": user}
    ]);
    chat_json(msgs, ep, temp, None).await
}

pub async fn run_niche_finder(interests: &str, platform: &str, target_channels: usize) -> Value {
    let (soul, mem) = read_role_persona("niche_finder");
    let skills = match_skills_context(interests, 2);
    let ep = endpoint_for_role("niche_finder", None);
    let system = format!("{soul}\n\n{mem}\n\n{skills}\nReturn ONLY valid JSON.");
    let user = format!(
        "User interests/seed: {interests}\nPrimary platform: {platform}\nTarget channel count: {target_channels}\n\n\
         Return JSON:\n\
         {{\"niches\":[{{\"name\":\"...\",\"slug\":\"...\",\"pipeline\":\"vod_clip|faceless_explainer\",\"layout_mode\":\"full_action|split_facecam|full_facecam\",\"why_it_works\":\"...\",\"rpm_tier\":\"high|medium\",\"hook_formulas\":[\"...\"],\"starter_topics\":[\"...\"],\"cadence_per_day\":2}}]}}"
    );
    let (out, engine) = match ask_json(&ep, &system, &user, 0.7).await {
        Ok((v, eng)) if v["niches"].is_array() => (v, eng),
        _ => (deterministic_niches(interests, target_channels), "deterministic-fallback".into()),
    };
    let run_id = db::log_agent_run("niche_finder", "", "", &format!("Niche scout: {interests}"), &out, &engine, "done");
    append_role_memory("niche_finder", &format!("Scouted {} niches for '{interests}'", out["niches"].as_array().map(|a| a.len()).unwrap_or(0)));
    json!({"ok": true, "run_id": run_id, "engine": engine, "result": out})
}

fn deterministic_niches(interests: &str, target_channels: usize) -> Value {
    let seed = if interests.trim().is_empty() { "cars, gaming, engineering" } else { interests.trim() };
    let low = seed.to_lowercase();
    let mut niches = Vec::new();
    if low.contains("car") || low.contains("drag") || low.contains("f1") || low.contains("auto") || niches.is_empty() {
        niches.push(json!({
            "name": "How Cars Work",
            "slug": "how-cars-work",
            "pipeline": "faceless_explainer",
            "layout_mode": "full_action",
            "why_it_works": "High watch-time visual breakdowns of turbos, transmissions, and drag launches with strong international replay value.",
            "rpm_tier": "high",
            "hook_formulas": ["Why this 1000HP engine explodes if you skip this $12 part...", "Most drivers have no idea what happens inside a turbo at 30 PSI..."],
            "starter_topics": ["How Anti-Lag Actually Works", "Why Drag Tires Wrinkle at Launch", "Sequential vs Dual-Clutch in 45 Seconds"],
            "cadence_per_day": 2
        }));
        niches.push(json!({
            "name": "Raw Drag & Track Clips",
            "slug": "raw-drag-clips",
            "pipeline": "vod_clip",
            "layout_mode": "full_action",
            "why_it_works": "Instant 0:00 exhaust audio hook + debate-bait matchups drive massive comment velocity.",
            "rpm_tier": "medium",
            "hook_formulas": ["Sleeper minivan vs $250k supercar — watch the launch...", "Wait until the wastegate opens at 0:04..."],
            "starter_topics": ["Sleeper vs Supercar Upsets", "Dyno Pulls That Broke the Rollers", "F1 Pit Stops Explained Frame-by-Frame"],
            "cadence_per_day": 3
        }));
    }
    if low.contains("game") || low.contains("vod") || low.contains("clip") || target_channels >= 3 {
        niches.push(json!({
            "name": "Daily High-Stakes Gaming Clips",
            "slug": "daily-gaming-clips",
            "pipeline": "vod_clip",
            "layout_mode": "split_facecam",
            "why_it_works": "Split facecam + fast captioning turns long VOD moments into repeatable high-retention stories.",
            "rpm_tier": "medium",
            "hook_formulas": ["Bro risked his entire rank on a 1v5 clutch...", "Zero chance he survived that trap..."],
            "starter_topics": ["Impossible 1v5 Comebacks", "Instant Karma Moments", "Most Replayed Stream Fails"],
            "cadence_per_day": 2
        }));
    }
    niches.push(json!({
        "name": format!("{} Deep Cuts", seed.split(',').next().unwrap_or("Trending").trim()),
        "slug": slugify(&format!("{}-deep-cuts", seed.split(',').next().unwrap_or("trending"))),
        "pipeline": "faceless_explainer",
        "layout_mode": "full_action",
        "why_it_works": "Evergreen curiosity explainers compound views across YouTube Shorts, TikTok, and IG Reels.",
        "rpm_tier": "high",
        "hook_formulas": ["Nobody talks about why this actually works...", "The 3-second engineering trick hidden in plain sight..."],
        "starter_topics": ["Top 3 Hidden Mechanics", "Why Everyone Gets This Wrong", "Before vs After Breakdown"],
        "cadence_per_day": 2
    }));
    json!({"niches": niches})
}

pub async fn run_title_maker(channel_slug: &str, topic: &str, clip_id: Option<&str>, count: usize) -> Value {
    let count = count.clamp(3, 12);
    let profile = if !channel_slug.is_empty() { Some(load_channel_profile(channel_slug)) } else { None };
    let vault = if !channel_slug.is_empty() { get_compiled_context(channel_slug, &format!("{topic} title hook")) } else { String::new() };
    let recall = db::search_memory_fts(topic, if channel_slug.is_empty() { None } else { Some(channel_slug) }, 4);
    let (soul, mem) = read_role_persona("title_maker");
    let ep = endpoint_for_role("title_maker", profile.as_ref());
    let system = format!("{soul}\n\n{mem}\nReturn ONLY valid JSON.");
    let user = format!(
        "Channel: {channel_slug}\nTopic/Clip: {topic}\nCount: {count}\nVault:\n{vault}\nPast memory hits: {recall:?}\n\n\
         Return JSON: {{\"titles\":[{{\"title\":\"...\",\"angle\":\"curiosity|shock|challenge|payoff\",\"estimated_ctr_score\":88}}],\"ab_pair\":[\"variant A\",\"variant B\"]}}"
    );
    let (out, engine) = match ask_json(&ep, &system, &user, 0.75).await {
        Ok((v, eng)) if v["titles"].is_array() => (v, eng),
        _ => (deterministic_titles(topic, count), "deterministic-fallback".into()),
    };
    let run_id = db::log_agent_run("title_maker", channel_slug, clip_id.unwrap_or(""), &format!("Titles: {topic}"), &out, &engine, "done");
    json!({"ok": true, "run_id": run_id, "engine": engine, "result": out})
}

fn deterministic_titles(topic: &str, count: usize) -> Value {
    let clean = if topic.trim().is_empty() { "this wild moment" } else { topic.trim() };
    let templates = [
        (format!("Wait until you see {clean}…"), "curiosity", 91),
        (format!("Nobody expected {clean} to end like this"), "shock", 89),
        (format!("Why {clean} actually works (explained fast)"), "payoff", 87),
        (format!("Bro really tried {clean} 💀"), "challenge", 90),
        (format!("The 3-second mistake in {clean}"), "curiosity", 86),
        (format!("How {clean} breaks every rule"), "shock", 85),
        (format!("Watch closely at 0:04 — {clean}"), "curiosity", 88),
        (format!("{clean}: genius or pure luck?"), "challenge", 84),
    ];
    let titles: Vec<Value> = templates
        .into_iter()
        .take(count)
        .map(|(t, a, s)| json!({"title": t, "angle": a, "estimated_ctr_score": s}))
        .collect();
    let a = titles.first().and_then(|v| v["title"].as_str()).unwrap_or(clean).to_string();
    let b = titles.get(1).and_then(|v| v["title"].as_str()).unwrap_or(clean).to_string();
    json!({"titles": titles, "ab_pair": [a, b]})
}

pub async fn run_description_maker(channel_slug: &str, title: &str, transcript: &str, clip_id: Option<&str>) -> Value {
    let profile = if !channel_slug.is_empty() { Some(load_channel_profile(channel_slug)) } else { None };
    let (soul, mem) = read_role_persona("description_maker");
    let ep = endpoint_for_role("description_maker", profile.as_ref());
    let system = format!("{soul}\n\n{mem}\nReturn ONLY valid JSON.");
    let user = format!(
        "Channel: {channel_slug}\nTitle: {title}\nTranscript/Notes: {transcript}\n\n\
         Return JSON: {{\"youtube_shorts\":{{\"description\":\"...\",\"hashtags\":[\"#Shorts\"],\"pinned_comment\":\"...\"}},\"tiktok\":{{\"caption\":\"...\",\"hashtags\":[]}},\"instagram_reels\":{{\"caption\":\"...\",\"hashtags\":[]}},\"seo_keywords\":[]}}"
    );
    let (out, engine) = match ask_json(&ep, &system, &user, 0.5).await {
        Ok((v, eng)) if v["youtube_shorts"].is_object() => (v, eng),
        _ => {
            let niche_tag = profile
                .as_ref()
                .and_then(|p| p["niche"].as_str())
                .map(|n| format!("#{}", slugify(n).replace('-', "")))
                .unwrap_or_else(|| "#viral".into());
            let body = if transcript.trim().is_empty() { title } else { transcript.trim() };
            let short_body: String = body.chars().take(160).collect();
            (
                json!({
                    "youtube_shorts": {
                        "description": format!("{short_body}\n\nSubscribe for daily drops! #Shorts {niche_tag}"),
                        "hashtags": ["#Shorts", niche_tag.clone(), "#fyp"],
                        "pinned_comment": "Would you have done this differently? Drop your take below 👇"
                    },
                    "tiktok": {
                        "caption": format!("{title} — watch till the end 👀 #fyp {niche_tag} #viral"),
                        "hashtags": ["#fyp", niche_tag.clone(), "#viral", "#shorts"]
                    },
                    "instagram_reels": {
                        "caption": format!("{short_body}\n\nSave this & follow for more!\n\n#reels {niche_tag} #explore #viral #trending"),
                        "hashtags": ["#reels", niche_tag, "#explore", "#viral", "#trending"]
                    },
                    "seo_keywords": crate::publisher::extract_keywords(&format!("{title} {transcript}"), 8)
                }),
                "deterministic-fallback".into(),
            )
        }
    };
    let run_id = db::log_agent_run("description_maker", channel_slug, clip_id.unwrap_or(""), &format!("Desc: {title}"), &out, &engine, "done");
    json!({"ok": true, "run_id": run_id, "engine": engine, "result": out})
}

pub async fn run_scriptwriter(channel_slug: &str, topic: &str, duration_sec: u32) -> Value {
    let duration_sec = duration_sec.clamp(15, 90);
    if !channel_slug.is_empty() {
        let plats = vec!["youtube_shorts".to_string(), "tiktok".to_string(), "instagram_reels".to_string()];
        let _ = ensure_channel_vault(channel_slug, channel_slug, "general", "faceless_explainer", &plats, "full_action");
    }
    let profile = if !channel_slug.is_empty() { Some(load_channel_profile(channel_slug)) } else { None };
    let skills = match_skills_context(topic, 2);
    let (soul, mem) = read_role_persona("harvester_scriptwriter");
    let ep = endpoint_for_role("harvester_scriptwriter", profile.as_ref());
    let system = format!("{soul}\n\n{mem}\n\n{skills}\nReturn ONLY valid JSON.");
    let user = format!(
        "Write a {duration_sec}-second vertical Short script & beat sheet for topic: {topic}\n\
         Return JSON: {{\"hook_0_3s\":\"...\",\"voiceover_script\":\"...\",\"beats\":[{{\"start_sec\":0,\"end_sec\":3,\"visual\":\"...\",\"caption\":\"...\",\"sfx\":\"...\"}}]}}"
    );
    let (out, engine) = match ask_json(&ep, &system, &user, 0.65).await {
        Ok((v, eng)) if v["beats"].is_array() => (v, eng),
        _ => {
            let mid = (duration_sec as f64 * 0.55) as u32;
            (
                json!({
                    "hook_0_3s": format!("Most people completely miss what actually happens in {topic}."),
                    "voiceover_script": format!("Most people completely miss what actually happens in {topic}. Watch this closely: right at the turning point, everything shifts in under half a second. That single detail is why pros obsess over it — follow for part two."),
                    "beats": [
                        {"start_sec": 0, "end_sec": 3, "visual": format!("Tight macro hook shot of {topic}"), "caption": "WATCH THIS 0:00 HOOK", "sfx": "whoosh_punch"},
                        {"start_sec": 3, "end_sec": mid, "visual": "Fast breakdown B-roll with zoom pan", "caption": "THE HIDDEN MECHANIC", "sfx": ""},
                        {"start_sec": mid, "end_sec": duration_sec, "visual": "Peak payoff slow-mo + clean loop out", "caption": "THAT'S WHY IT WORKS", "sfx": "riser_hit"}
                    ]
                }),
                "deterministic-fallback".into(),
            )
        }
    };
    let run_id = db::log_agent_run("harvester_scriptwriter", channel_slug, "", &format!("Script: {topic}"), &out, &engine, "done");
    json!({"ok": true, "run_id": run_id, "engine": engine, "result": out})
}

/// OpenClaw-style Remote Review Card Bridge (Discord Webhook / Telegram Bot).
pub async fn send_remote_review_card(clip: &ClipRecord, title: &str, hook_score: Option<f64>, vl_verdict: &str) -> Value {
    let s = load_settings();
    let mut sent = Vec::new();
    let mut errors = Vec::new();
    let preview = if s.public_base_url.is_empty() {
        format!("http://{}:{}", s.host, s.port)
    } else {
        s.public_base_url.clone()
    };
    let hook_str = hook_score.map(|v| format!("{v:.0}/100")).unwrap_or_else(|| "n/a".into());
    let summary = format!(
        "🎬 **CutLoop Review Ready** — `{}` (v{})\n**Channel:** `{}` | **VL Eyes:** `{}` | **3s Hook:** `{}`\n**Title:** {}\n👉 Review: {}/#review/{}",
        clip.id, clip.version, clip.channel_slug, vl_verdict, hook_str, title, preview, clip.id
    );

    let Ok(client) = Client::builder().timeout(Duration::from_secs(15)).build() else {
        return json!({"ok": false, "error": "HTTP client init failed"});
    };

    if !s.discord_webhook_url.is_empty() {
        match client.post(&s.discord_webhook_url).json(&json!({"content": summary})).send().await {
            Ok(r) if r.status().is_success() => sent.push("discord"),
            Ok(r) => errors.push(format!("discord HTTP {}", r.status())),
            Err(e) => errors.push(format!("discord: {e}")),
        }
    }
    if !s.telegram_bot_token.is_empty() && !s.telegram_chat_id.is_empty() {
        let tg_url = format!("https://api.telegram.org/bot{}/sendMessage", s.telegram_bot_token);
        match client
            .post(&tg_url)
            .json(&json!({"chat_id": s.telegram_chat_id, "text": summary}))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => sent.push("telegram"),
            Ok(r) => errors.push(format!("telegram HTTP {}", r.status())),
            Err(e) => errors.push(format!("telegram: {e}")),
        }
    }
    json!({"ok": errors.is_empty(), "sent": sent, "errors": errors})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_frontmatter_parsing_and_matching() {
        let raw = "---\nname: \"Fast Hook\"\nslug: fast-hook\ntriggers: [car, turbo, drag]\nenabled: true\n---\n\nCut dead air.";
        let doc = parse_skill_md("fast-hook", raw);
        assert_eq!(doc.name, "Fast Hook");
        assert!(doc.enabled);
        assert_eq!(doc.triggers, vec!["car", "turbo", "drag"]);
        assert_eq!(doc.body, "Cut dead air.");
    }

    #[test]
    fn deterministic_agents_produce_valid_outputs() {
        let n = deterministic_niches("drag racing cars", 4);
        assert!(n["niches"].as_array().unwrap().len() >= 2);
        let t = deterministic_titles("turbo launch", 5);
        assert_eq!(t["titles"].as_array().unwrap().len(), 5);
        assert_eq!(t["ab_pair"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn team_presets_have_three_tiers() {
        let p = team_presets();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0]["id"], "solo_creator");
        assert_eq!(p[2]["id"], "media_factory");
    }
}
