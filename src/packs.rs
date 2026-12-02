//! Curated & Custom Video Style Presets ("Studio Packs").
//!
//! Lets beginners pick viral video formats (Stream Clipper, Stickman Story, 3D Story World,
//! What-If Science & HUD, Vox Paper Collage, Blocky "In This Town" 3D, Blender 3D Simulation,
//! or any custom GitHub skill repo), install them in 1 click into `<data_dir>/packs/<id>`,
//! and generate videos straight into the CutLoop review & publish pipeline.

use crate::config::data_dir;
use crate::db::{self, ClipRecord};
use crate::jobs::JobCtx;
use crate::learning;
use crate::router;
use crate::vault::{load_channel_profile, slugify};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioPack {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub icon: String,
    pub category: String,
    pub badge: String,
    pub builtin: bool,
    pub repo_url: String,
    pub license: String,
    pub author: String,
    pub runtime: String, // "builtin" | "remotion" | "blender" | "python" | "skill"
    pub requires: Vec<String>,
    pub example_prompt: String,
    pub default_pipeline: String,
    pub default_layout: String,
    #[serde(default)]
    pub custom: bool,
}

pub fn packs_root() -> PathBuf {
    let dir = data_dir().join("packs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn pack_dir(id: &str) -> PathBuf {
    packs_root().join(slugify(id))
}

fn custom_packs_path() -> PathBuf {
    data_dir().join("studio_packs.json")
}

/// Curated starter catalog of built-in + MIT-licensed open-source video style repos.
pub fn curated_packs() -> Vec<StudioPack> {
    vec![
        StudioPack {
            id: "builtin-vod-clipper".into(),
            name: "Stream & Gaming Clipper".into(),
            tagline: "Auto-cut VODs & streams into captioned vertical Shorts".into(),
            description: "Downloads long YouTube/Twitch VODs, detects hype peaks & hooks, reframes to 9:16, burns crisp captions, and gets clips ready to upload.".into(),
            icon: "✂️".into(),
            category: "Clips & Streams".into(),
            badge: "Built-In".into(),
            builtin: true,
            repo_url: String::new(),
            license: "MIT".into(),
            author: "CutLoop".into(),
            runtime: "builtin".into(),
            requires: vec!["ffmpeg".into()],
            example_prompt: "Paste any YouTube or Twitch stream link in the Clips menu".into(),
            default_pipeline: "vod_clip".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "builtin-faceless-explainer".into(),
            name: "Voiceover Explainer".into(),
            tagline: "Fast narrated Shorts with clean captions & punch-in hooks".into(),
            description: "Turns a script or topic into a tight vertical explainer Short with voiceover, bold word-by-word captions, and ducked background music.".into(),
            icon: "🎙️".into(),
            category: "Explainers".into(),
            badge: "Built-In".into(),
            builtin: true,
            repo_url: String::new(),
            license: "MIT".into(),
            author: "CutLoop".into(),
            runtime: "builtin".into(),
            requires: vec!["ffmpeg".into()],
            example_prompt: "Why do cargo ships have red bellies?".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "stickman-director".into(),
            name: "Stickman Story Director".into(),
            tagline: "20+ animated stickman styles with voiceover, captions & SFX".into(),
            description: "Turns any script or idea into viral animated stick-figure videos for YouTube Shorts & TikTok — zero After Effects or paid AI video APIs required.".into(),
            icon: "🏃".into(),
            category: "Animated Stories".into(),
            badge: "9.5k ★ · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/kaomei/stickman-video-director".into(),
            license: "MIT".into(),
            author: "kaomei".into(),
            runtime: "remotion".into(),
            requires: vec!["git".into(), "node".into()],
            example_prompt: "Why your brain remembers embarrassing moments from 10 years ago at 3 AM".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "threejs-3d-story".into(),
            name: "3D Animated Story World".into(),
            tagline: "Stylized Three.js + Remotion 3D cartoon worlds & gliding cameras".into(),
            description: "Renders charming 3D story Shorts right on your computer using Three.js inside Remotion — painted towns, depth-of-field, ink outlines, and synced sound.".into(),
            icon: "🌍".into(),
            category: "3D Animation".into(),
            badge: "5.9k ★ · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/mromidev/claude-animated-shorts".into(),
            license: "MIT".into(),
            author: "mromidev".into(),
            runtime: "remotion".into(),
            requires: vec!["git".into(), "node".into()],
            example_prompt: "The true story of the bridge that collapsed because soldiers marched in step".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "what-if-science".into(),
            name: "What-If Science & Scenarios".into(),
            tagline: "7-beat 'What If' animated Shorts (zero gravity, time travel, space)".into(),
            description: "Built specifically for viral 'What if Earth had no gravity for a day?' Shorts — cold-open demos, science twists, and code-drawn Remotion scenes.".into(),
            icon: "🪐".into(),
            category: "What-If & Science".into(),
            badge: "What-If · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/iamal38/what-if-animation".into(),
            license: "MIT".into(),
            author: "iamal38".into(),
            runtime: "remotion".into(),
            requires: vec!["git".into(), "node".into()],
            example_prompt: "What if Earth had no gravity for 24 hours?".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "faceless-multi-track".into(),
            name: "Vox Collage & Code Explainers".into(),
            tagline: "3 viral styles in 1: Remotion TSX, Vox paper collage & locked characters".into(),
            description: "Choose between pure-code kinetic graphics, Vox-style traveling paper collage documentaries, or recurring character Shorts with word-exact captions.".into(),
            icon: "📰".into(),
            category: "Explainers".into(),
            badge: "420 ★ · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/hassancs91/claude-faceless-shorts-creator".into(),
            license: "MIT".into(),
            author: "hassancs91".into(),
            runtime: "remotion".into(),
            requires: vec!["git".into(), "node".into()],
            example_prompt: "Vox-style explainer: How coffee secretly built modern cities".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "roblox-town-3d".into(),
            name: "Blocky 'In This Town' 3D".into(),
            tagline: "Roblox-style blocky 3D character stories rendered locally in code".into(),
            description: "Makes viral 'In this town, one weird rule runs everything...' vertical Shorts with blocky 3D characters, cartoon peril, and Three.js + Remotion.".into(),
            icon: "🧱".into(),
            category: "3D Animation".into(),
            badge: "Blocky 3D · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/playlikemen/roblox-reels-skill".into(),
            license: "MIT".into(),
            author: "playlikemen".into(),
            runtime: "remotion".into(),
            requires: vec!["git".into(), "node".into()],
            example_prompt: "In this town, the last kid picked sinks into the ground forever".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
        StudioPack {
            id: "blender-3d-sim".into(),
            name: "Blender 3D Simulation".into(),
            tagline: "Real Blender 3D lighting, camera motion & physics simulations".into(),
            description: "Drives Blender with Python scripts for realistic 3D simulations, FPV shots, and physical demos (floating oceans, dominoes, space physics).".into(),
            icon: "🧊".into(),
            category: "3D Animation".into(),
            badge: "240 ★ · MIT".into(),
            builtin: false,
            repo_url: "https://github.com/mromidev/claude-blender-skills".into(),
            license: "MIT".into(),
            author: "mromidev".into(),
            runtime: "blender".into(),
            requires: vec!["git".into(), "blender".into()],
            example_prompt: "Simulate what happens to city traffic when gravity drops to 0.00g".into(),
            default_pipeline: "faceless_explainer".into(),
            default_layout: "full_action".into(),
            custom: false,
        },
    ]
}

pub fn load_custom_packs() -> Vec<StudioPack> {
    let p = custom_packs_path();
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<StudioPack>>(&s).ok())
        .unwrap_or_default()
}

fn save_custom_packs(packs: &[StudioPack]) -> Result<(), String> {
    let p = custom_packs_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::to_string_pretty(packs).map_err(|e| e.to_string())?;
    std::fs::write(p, body).map_err(|e| e.to_string())
}

pub fn all_packs() -> Vec<StudioPack> {
    let mut out = curated_packs();
    for c in load_custom_packs() {
        if !out.iter().any(|p| p.id == c.id) {
            out.push(c);
        }
    }
    out
}

pub fn find_pack(id: &str) -> Option<StudioPack> {
    let target = slugify(id);
    all_packs().into_iter().find(|p| p.id == id || slugify(&p.id) == target)
}

/// Strictly validate a GitHub HTTPS repo URL so no shell flags or arbitrary URLs reach `git`.
pub fn validate_github_repo_url(raw: &str) -> Result<(String, String, String), String> {
    let trimmed = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .ok_or_else(|| "Repo URL must start with https://github.com/<owner>/<repo>".to_string())?;
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return Err("Provide a full GitHub repo URL like https://github.com/owner/repo".into());
    }
    let (owner, repo) = (parts[0], parts[1]);
    let valid_seg = |s: &str| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid_seg(owner) || !valid_seg(repo) {
        return Err("Invalid GitHub owner or repository name".into());
    }
    Ok((format!("https://github.com/{owner}/{repo}"), owner.to_string(), repo.to_string()))
}

pub fn add_custom_pack(repo_url: &str, name: Option<&str>, tagline: Option<&str>, category: Option<&str>) -> Result<StudioPack, String> {
    let (clean_url, owner, repo) = validate_github_repo_url(repo_url)?;
    let id = slugify(&format!("custom-{repo}"));
    let mut customs = load_custom_packs();
    let display = name.map(str::trim).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| repo.replace(['-', '_'], " "));
    let pack = StudioPack {
        id: id.clone(),
        name: display,
        tagline: tagline
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("Custom GitHub preset from {owner}/{repo}")),
        description: format!("Imported from {clean_url}. Installs locally so CutLoop can use its SKILL.md and templates."),
        icon: "🧩".into(),
        category: category.map(str::trim).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| "Custom Repo".into()),
        badge: "Custom GitHub".into(),
        builtin: false,
        repo_url: clean_url,
        license: "See repo".into(),
        author: owner,
        runtime: "skill".into(),
        requires: vec!["git".into()],
        example_prompt: "Describe your video topic or paste a short script".into(),
        default_pipeline: "faceless_explainer".into(),
        default_layout: "full_action".into(),
        custom: true,
    };
    customs.retain(|p| p.id != id);
    customs.push(pack.clone());
    save_custom_packs(&customs)?;
    Ok(pack)
}

pub fn remove_pack(id: &str) -> Result<Value, String> {
    let slug = slugify(id);
    let dir = pack_dir(&slug);
    let removed_files = if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
        true
    } else {
        false
    };
    let mut customs = load_custom_packs();
    let before = customs.len();
    customs.retain(|p| p.id != id && slugify(&p.id) != slug);
    let removed_custom = customs.len() != before;
    if removed_custom {
        save_custom_packs(&customs)?;
    }
    Ok(json!({"ok": true, "id": id, "removed_files": removed_files, "removed_custom": removed_custom}))
}

pub fn tool_exists(bin: &str) -> bool {
    let candidates: &[&str] = match bin {
        "node" => &["node", "node.exe"],
        "npm" => &["npm", "npm.cmd", "npm.exe"],
        "git" => &["git", "git.exe"],
        "blender" => &["blender", "blender.exe"],
        "ffmpeg" => &["ffmpeg", "ffmpeg.exe"],
        "yt-dlp" => &["yt-dlp", "yt-dlp.exe"],
        "agy" => &["agy", "agy.cmd", "agy.exe"],
        "claude" => &["claude", "claude.cmd", "claude.exe"],
        _ => &[bin],
    };
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        for c in candidates {
            if dir.join(c).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn runtime_status() -> Value {
    json!({
        "git": tool_exists("git"),
        "node": tool_exists("node"),
        "npm": tool_exists("npm"),
        "blender": tool_exists("blender"),
        "ffmpeg": tool_exists("ffmpeg"),
        "yt_dlp": tool_exists("yt-dlp"),
        "agy": tool_exists("agy"),
        "claude": tool_exists("claude"),
    })
}

fn find_skill_doc(dir: &Path) -> Option<PathBuf> {
    for rel in ["SKILL.md", "skills/SKILL.md", ".claude/skills/SKILL.md", "README.md"] {
        let p = dir.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path().join("SKILL.md");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn list_packs_with_status() -> Value {
    let tools = runtime_status();
    let packs: Vec<Value> = all_packs()
        .into_iter()
        .map(|p| {
            let dir = pack_dir(&p.id);
            let installed = p.builtin || (dir.is_dir() && std::fs::read_dir(&dir).map(|mut r| r.next().is_some()).unwrap_or(false));
            let missing_tools: Vec<String> = p
                .requires
                .iter()
                .filter(|t| !tool_exists(t))
                .cloned()
                .collect();
            let skill_file = if installed && !p.builtin {
                find_skill_doc(&dir).map(|x| x.file_name().unwrap_or_default().to_string_lossy().to_string())
            } else {
                None
            };
            let has_package_json = installed && !p.builtin && dir.join("package.json").is_file();
            let has_node_modules = installed && !p.builtin && dir.join("node_modules").is_dir();
            json!({
                "id": p.id,
                "name": p.name,
                "tagline": p.tagline,
                "description": p.description,
                "icon": p.icon,
                "category": p.category,
                "badge": p.badge,
                "builtin": p.builtin,
                "custom": p.custom,
                "repo_url": p.repo_url,
                "license": p.license,
                "author": p.author,
                "runtime": p.runtime,
                "requires": p.requires,
                "example_prompt": p.example_prompt,
                "default_pipeline": p.default_pipeline,
                "default_layout": p.default_layout,
                "installed": installed,
                "ready": installed && missing_tools.is_empty(),
                "missing_tools": missing_tools,
                "install_path": if installed && !p.builtin { dir.to_string_lossy().to_string() } else { String::new() },
                "skill_file": skill_file,
                "deps_installed": !has_package_json || has_node_modules,
            })
        })
        .collect();
    json!({"packs": packs, "tools": tools})
}

/// Background job: shallow-clone (or update) a GitHub video style preset into `<data_dir>/packs/<id>`.
pub async fn job_pack_install(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let pack_id = payload["pack_id"].as_str().ok_or("Missing pack_id")?;
    let pack = find_pack(pack_id).ok_or_else(|| format!("Unknown style preset: {pack_id}"))?;
    if pack.builtin {
        return Ok(json!({"ok": true, "pack_id": pack.id, "summary": format!("{} is built-in and ready!", pack.name), "engine": "packs"}));
    }
    let (clean_url, _, _) = validate_github_repo_url(&pack.repo_url)?;
    if !tool_exists("git") {
        return Err("Git is required to install GitHub style presets. Install Git from git-scm.com and retry.".into());
    }
    let dest = pack_dir(&pack.id);
    if dest.join(".git").exists() {
        ctx.progress(25.0, &format!("Updating {} from GitHub...", pack.name));
        let out = Command::new("git")
            .args(["-C", &dest.to_string_lossy(), "pull", "--ff-only"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("git pull failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("Could not update {}: {}", pack.name, err.trim()));
        }
    } else {
        if dest.exists() {
            let _ = std::fs::remove_dir_all(&dest);
        }
        ctx.progress(15.0, &format!("Downloading {} from GitHub...", pack.name));
        let out = Command::new("git")
            .args(["clone", "--depth", "1", "--single-branch", &clean_url, &dest.to_string_lossy()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("git clone failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("Clone failed for {}: {}", pack.name, err.trim()));
        }
    }
    ctx.progress(65.0, "Checking template dependencies...");
    let mut deps_note = "Ready".to_string();
    if dest.join("package.json").is_file() {
        if tool_exists("npm") {
            ctx.progress(72.0, "Installing Node/Remotion packages (first time takes ~1 min)...");
            let npm_bin = if cfg!(windows) { "npm.cmd" } else { "npm" };
            let out = Command::new(npm_bin)
                .current_dir(&dest)
                .args(["install", "--no-audit", "--no-fund"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await;
            match out {
                Ok(o) if o.status.success() => deps_note = "Node packages installed".into(),
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    deps_note = format!("Cloned (npm install note: {})", stderr.lines().last().unwrap_or("check Node version"));
                }
                Err(e) => deps_note = format!("Cloned (npm skipped: {e})"),
            }
        } else {
            deps_note = "Cloned — install Node.js to render Remotion/Three.js scenes".into();
        }
    }
    ctx.progress(100.0, &format!("{} installed!", pack.name));
    crate::events::publish("packs", json!({"pack_id": pack.id, "installed": true}));
    Ok(json!({
        "ok": true,
        "pack_id": pack.id,
        "install_path": dest.to_string_lossy(),
        "deps_note": deps_note,
        "engine": "packs",
        "summary": format!("Installed {} ({deps_note})", pack.name),
    }))
}

/// Background job: generate a new story/video concept + blueprint (and renderable clip card) using a Studio Pack.
pub async fn job_pack_generate(ctx: &JobCtx, payload: &Value) -> Result<Value, String> {
    let pack_id = payload["pack_id"].as_str().unwrap_or("builtin-faceless-explainer");
    let channel_slug = slugify(payload["channel_slug"].as_str().unwrap_or("starter"));
    let topic = payload["topic"].as_str().unwrap_or("").trim();
    if topic.is_empty() {
        return Err("Enter a topic or story idea first.".into());
    }
    let duration_sec = payload["duration_sec"].as_u64().unwrap_or(45).clamp(15, 180);
    let pack = find_pack(pack_id).ok_or_else(|| format!("Unknown style preset: {pack_id}"))?;
    let profile = load_channel_profile(&channel_slug);

    ctx.progress(12.0, &format!("Loading {} style preset & channel profile...", pack.name));
    let mut skill_excerpt = String::new();
    let dir = pack_dir(&pack.id);
    if !pack.builtin
        && let Some(doc) = find_skill_doc(&dir)
        && let Ok(raw) = std::fs::read_to_string(&doc)
    {
        skill_excerpt = raw.chars().take(3500).collect();
    }

    let ch_name = profile["display_name"].as_str().unwrap_or(&channel_slug);
    let ch_niche = profile["niche"].as_str().unwrap_or("General Shorts");
    let ch_purpose = profile["purpose"].as_str().unwrap_or("");
    let ch_tone = profile["tone"].as_str().unwrap_or("engaging, clear, punchy");

    ctx.progress(32.0, "Writing viral script, scene beats & visual cues...");
    let sys = format!(
        "You are a viral vertical video director for CutLoop Studio.\n\
         Channel: {ch_name}\n\
         Niche / What it's for: {ch_niche}\n\
         What this channel does: {ch_purpose}\n\
         Tone: {ch_tone}\n\
         Active Video Style Preset: {} ({})\n\
         Return STRICT JSON with keys: title (string, <=65 chars), hook (string, first 2s), \
         voiceover_script (string, ~{} seconds spoken), scenes (array of {{time_sec, visual, motion, caption, sfx}}), \
         description (string), hashtags (array of strings).",
        pack.name, pack.tagline, duration_sec
    );
    let user_prompt = if skill_excerpt.is_empty() {
        format!("Create a {duration_sec}-second vertical video blueprint for this topic:\n{topic}")
    } else {
        format!(
            "Follow this style preset guide:\n{}\n\nNow create a {duration_sec}-second vertical video blueprint for this topic:\n{topic}",
            skill_excerpt
        )
    };

    let ep = router::editor_endpoint(Some(&profile));
    let msgs = json!([
        {"role": "system", "content": sys},
        {"role": "user", "content": user_prompt}
    ]);
    let (blueprint, engine) = match router::chat_json(msgs, &ep, 0.7, None).await {
        Ok((v, eng)) => (v, eng),
        Err(_) => (
            json!({
                "title": topic.chars().take(65).collect::<String>(),
                "hook": format!("Wait — {}?", topic.chars().take(55).collect::<String>()),
                "voiceover_script": format!("Here is what would really happen if {topic}. In the first ten seconds, everything changes. By minute five, the chain reaction becomes unstoppable. Would you survive it?"),
                "scenes": [
                    {"time_sec": 0, "visual": format!("Opening hook shot: {topic}"), "motion": "zoom-in 1.2x", "caption": "WAIT A SECOND...", "sfx": "whoosh"},
                    {"time_sec": 8, "visual": "Escalation scene with clear visual stakes", "motion": "slow push", "caption": "IT HAPPENS FAST", "sfx": "pop"},
                    {"time_sec": 22, "visual": "Big twist / payoff visual", "motion": "punch-in", "caption": "THE TWIST", "sfx": "impact"}
                ],
                "description": format!("{topic}\n\nCreated with CutLoop ({})", pack.name),
                "hashtags": ["#shorts", "#story", "#explainer"]
            }),
            "offline-template".into(),
        ),
    };

    let clip_id = learning::new_clip_id(&channel_slug);
    let run_dir = data_dir().join("pack_runs").join(&clip_id);
    let _ = std::fs::create_dir_all(&run_dir);
    let blueprint_path = run_dir.join("blueprint.json");
    let _ = std::fs::write(&blueprint_path, serde_json::to_string_pretty(&blueprint).unwrap_or_default());

    let title = blueprint["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .unwrap_or_else(|| topic.chars().take(65).collect());

    ctx.progress(78.0, "Saving project to Review & Fix queue...");
    let clip = ClipRecord {
        id: clip_id.clone(),
        channel_slug: channel_slug.clone(),
        pipeline: pack.default_pipeline.clone(),
        title: title.clone(),
        status: "pending".into(),
        version: 1,
        source_path: blueprint_path.to_string_lossy().to_string(),
        export_path: String::new(),
        plan: json!({
            "pack_id": pack.id,
            "pack_name": pack.name,
            "pack_path": if pack.builtin { String::new() } else { dir.to_string_lossy().to_string() },
            "topic": topic,
            "duration_sec": duration_sec,
            "blueprint": blueprint,
        }),
        probes: json!({}),
        vl_report: json!({}),
        reject_count: 0,
        created_at: db::now_f64(),
        updated_at: db::now_f64(),
    };
    db::upsert_clip(&clip)?;
    let _ = db::record_version(&clip, &format!("Generated with {} preset", pack.name), &engine);

    ctx.progress(100.0, &format!("Blueprint ready: {title}"));
    Ok(json!({
        "ok": true,
        "clip": clip,
        "blueprint": blueprint,
        "blueprint_path": blueprint_path.to_string_lossy(),
        "engine": engine,
        "summary": format!("Generated '{}' using {}", title, pack.name),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_github_urls_strictly() {
        let (url, owner, repo) = validate_github_repo_url("https://github.com/kaomei/stickman-video-director.git").unwrap();
        assert_eq!(url, "https://github.com/kaomei/stickman-video-director");
        assert_eq!(owner, "kaomei");
        assert_eq!(repo, "stickman-video-director");

        assert!(validate_github_repo_url("http://github.com/a/b").is_err());
        assert!(validate_github_repo_url("https://evil.com/a/b").is_err());
        assert!(validate_github_repo_url("https://github.com/--upload-pack=evil/repo").is_err());
    }

    #[test]
    fn curated_catalog_has_expected_presets() {
        let packs = curated_packs();
        assert!(packs.len() >= 8);
        assert!(packs.iter().any(|p| p.id == "stickman-director"));
        assert!(packs.iter().any(|p| p.id == "what-if-science"));
        assert!(packs.iter().any(|p| p.id == "builtin-vod-clipper" && p.builtin));
    }
}
