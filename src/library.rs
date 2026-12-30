//! What CutLoop knows, as a folder of plain notes.
//!
//! Three kinds of note, and every one says which it is:
//!
//! * `starter`   written once, shipped inside the program. Good habits, not proven laws.
//! * `study`     made by [`crate::study`] from real public numbers, with the date they were read.
//! * `yours`     anything the person wrote, told us, or changed.
//!
//! It's Markdown, so Obsidian can open it, and nothing here needs Obsidian to work.

use crate::config::vault_dir;
use crate::util::safe_join;
use crate::vault::{self, VaultNote};
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(RustEmbed)]
#[folder = "assets/library/"]
struct Starter;

const LONGEST: usize = 60_000;

pub fn dir() -> PathBuf {
    vault_dir().join("Library")
}

fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn plain_lines(b: &[u8]) -> String {
    String::from_utf8_lossy(b).replace("\r\n", "\n")
}

/// Put the starter notes in the folder. A note the person changed or deleted is left that way.
pub fn install() -> usize {
    let (root, list) = (dir(), dir().join(".starter.json"));
    let mut had: BTreeMap<String, String> = std::fs::read_to_string(&list).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let before = had.clone();
    let mut wrote = 0;
    for name in Starter::iter() {
        let Some(f) = Starter::get(&name) else { continue };
        let (text, path) = (plain_lines(&f.data), root.join(name.as_ref()));
        let (new, old) = (hash(&text), had.get(name.as_ref()));
        let ours = match (std::fs::read(&path), old) {
            (Ok(b), Some(o)) => *o != new && hash(&plain_lines(&b)) == *o,
            (Ok(_), None) => false,
            (Err(_), Some(_)) => false,
            (Err(_), None) => true,
        };
        if ours {
            let _ = path.parent().map(std::fs::create_dir_all);
            if std::fs::write(&path, &text).is_ok() {
                wrote += 1;
                had.insert(name.to_string(), new);
            }
        }
    }
    if had != before {
        let _ = std::fs::write(&list, serde_json::to_string_pretty(&had).unwrap_or_default());
    }
    wrote
}

pub fn kind(n: &VaultNote) -> &'static str {
    match n.frontmatter["kind"].as_str() {
        Some("starter") => "starter",
        Some("study") => "study",
        _ => "yours",
    }
}

/// Every note in the library folder.
pub fn notes() -> Vec<VaultNote> {
    let mut v: Vec<VaultNote> = WalkDir::new(dir()).into_iter().flatten().filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "md")).filter_map(|e| vault::parse_note(e.path())).collect();
    v.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    v
}

pub fn niches() -> Vec<VaultNote> {
    notes().into_iter().filter(|n| n.rel_path.starts_with("Library/Niches/")).collect()
}

/// Library notes plus what this channel has learned, best match first.
pub fn search(q: &str, channel: Option<&str>, limit: usize) -> Vec<VaultNote> {
    let mut all = notes();
    all.extend(vault::list_notes(channel));
    let hits = vault::bm25_rank(&all, q);
    // The person's own notes and studies outrank the starter ones when they're about as relevant.
    let mut hits: Vec<(usize, f64)> = hits.into_iter().map(|(i, s)| (i, s * match kind(&all[i]) { "yours" => 1.3, "study" => 1.2, _ => 1.0 })).collect();
    hits.sort_by(|a, b| b.1.total_cmp(&a.1));
    hits.into_iter().take(limit).map(|(i, _)| all[i].clone()).collect()
}

/// A file name people can read, which every system accepts.
pub fn file_name(title: &str) -> String {
    let t: String = title.chars().map(|c| if c.is_control() || "<>:\"/\\|?*#^[]".contains(c) { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.trim_matches(['.', ' ']).chars().take(80).collect();
    let stem = t.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    if t.is_empty() { "Note".into() } else if reserved { format!("{t} note") } else { t.trim().into() }
}

pub fn write(folder: &str, title: &str, front: &Value, body: &str) -> Result<PathBuf, String> {
    let d = dir().join(folder);
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let p = d.join(format!("{}.md", file_name(title)));
    let fm = serde_yaml::to_string(front).map_err(|e| e.to_string())?;
    std::fs::write(&p, format!("---\n{}\n---\n# {title}\n\n{}\n", fm.trim(), body.trim())).map_err(|e| e.to_string())?;
    Ok(p)
}

// ------------------------------------------------------------------ Obsidian

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}

pub fn obsidian_app() -> Option<PathBuf> {
    let mut at: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for (var, sub) in [("LOCALAPPDATA", "Programs/Obsidian/Obsidian.exe"), ("LOCALAPPDATA", "Obsidian/Obsidian.exe"), ("ProgramFiles", "Obsidian/Obsidian.exe")] {
            at.extend(std::env::var_os(var).map(|d| PathBuf::from(d).join(sub)));
        }
    } else if cfg!(target_os = "macos") {
        at.extend([PathBuf::from("/Applications/Obsidian.app"), home().join("Applications/Obsidian.app")]);
    } else {
        at.extend(["/opt/Obsidian/obsidian", "/var/lib/flatpak/app/md.obsidian.Obsidian", "/snap/bin/obsidian"].map(PathBuf::from));
        at.push(home().join(".local/share/flatpak/app/md.obsidian.Obsidian"));
        at.extend(crate::installer::find_tool("obsidian"));
    }
    at.into_iter().find(|p| p.exists())
}

fn same_or_inside(vault: &Path, folder: &Path) -> bool {
    let norm = |p: &Path| {
        let s = crate::util::absolute(p).to_string_lossy().replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if cfg!(target_os = "linux") { s } else { s.to_lowercase() }
    };
    let (v, f) = (norm(vault), norm(folder));
    f == v || f.starts_with(&format!("{v}/"))
}

/// Has the person already opened this folder in Obsidian? Only looks, never edits its settings.
fn obsidian_knows() -> bool {
    let base = if cfg!(windows) { std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default() } else if cfg!(target_os = "macos") { home().join("Library/Application Support") } else { home().join(".config") };
    [base.join("obsidian/obsidian.json"), home().join(".var/app/md.obsidian.Obsidian/config/obsidian/obsidian.json")]
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
        .any(|v| v["vaults"].as_object().into_iter().flatten().filter_map(|(_, x)| x["path"].as_str()).any(|p| same_or_inside(Path::new(p), &vault_dir())))
}

fn percent(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Hand a link to whatever this computer opens links with.
pub(crate) fn start_link(link: &str) -> std::io::Result<()> {
    let (bin, args): (&str, &[&str]) = if cfg!(windows) { ("rundll32", &["url.dll,FileProtocolHandler"]) } else if cfg!(target_os = "macos") { ("open", &[]) } else { ("xdg-open", &[]) };
    crate::util::cmd(bin).args(args).arg(link).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map(|_| ())
}

fn obsidian() -> Value {
    json!({"installed": obsidian_app().is_some(), "knows": obsidian_knows(), "folder": crate::util::absolute(&vault_dir()).to_string_lossy()})
}

// ------------------------------------------------------------------ web

fn fail(code: StatusCode, m: impl Into<String>) -> Response {
    (code, Json(json!({"error": m.into()}))).into_response()
}

fn group(n: &VaultNote) -> String {
    let mut p = n.rel_path.split('/');
    match (p.next(), p.next(), p.next()) {
        (Some("Library"), Some(g), Some(_)) => g.into(),
        (Some("Library"), ..) => "Start here".into(),
        (Some("channels"), Some(slug), _) => vault::load_channel_profile(slug)["display_name"].as_str().unwrap_or(slug).to_string(),
        _ => "House rules".into(),
    }
}

fn line(n: &VaultNote) -> Value {
    json!({"path": n.rel_path, "title": n.title, "kind": kind(n), "group": group(n), "blurb": n.frontmatter["blurb"].as_str().unwrap_or("")})
}

async fn api_list() -> Response {
    let r = tokio::task::spawn_blocking(|| {
        let mut all = notes();
        all.extend(vault::list_notes(None).into_iter().filter(|n| !n.is_retired() && !n.rel_path.contains("/_")));
        json!({"notes": all.iter().map(line).collect::<Vec<_>>(), "obsidian": obsidian()})
    });
    r.await.map(|v| Json(v).into_response()).unwrap_or_else(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
struct Find {
    #[serde(default)]
    q: String,
}

async fn api_search(Query(f): Query<Find>) -> Response {
    Json(json!({"notes": search(&f.q, None, 20).iter().map(line).collect::<Vec<_>>()})).into_response()
}

/// A note's file, only inside the parts of the vault this page shows.
fn place(rel: &str) -> Result<PathBuf, String> {
    if !rel.ends_with(".md") || !["Library/", "channels/", "_global/"].iter().any(|p| rel.starts_with(p)) || rel.split('/').any(|s| s.starts_with('.')) {
        return Err("That isn't one of the notes.".into());
    }
    safe_join(&vault_dir(), rel).map_err(|_| "That isn't one of the notes.".into())
}

#[derive(Deserialize)]
struct Which {
    path: String,
}

async fn api_note(Query(w): Query<Which>) -> Response {
    let Some(n) = place(&w.path).ok().and_then(|p| vault::parse_note(&p)) else { return fail(StatusCode::NOT_FOUND, "That note is gone.") };
    let mut v = line(&n);
    v["body"] = json!(n.body);
    v["checked"] = json!(n.frontmatter["checked"].as_str());
    v["changed"] = json!(n.frontmatter["changed"].as_bool().unwrap_or(false));
    Json(v).into_response()
}

#[derive(Deserialize)]
struct Save {
    #[serde(default)]
    path: String,
    #[serde(default)]
    title: String,
    body: String,
}

/// Save a change to a note, or a new one when there's no path.
async fn api_save(Json(b): Json<Save>) -> Response {
    if b.body.len() > LONGEST {
        return fail(StatusCode::BAD_REQUEST, "That note is too long. Split it in two.");
    }
    if b.path.is_empty() {
        let title = b.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return fail(StatusCode::BAD_REQUEST, "Give the note a name.");
        }
        let rel = format!("Library/Yours/{}.md", file_name(&title));
        if vault_dir().join(&rel).exists() {
            return fail(StatusCode::CONFLICT, "You already have a note with that name.");
        }
        return match write("Yours", &title, &json!({"kind": "yours", "tags": ["yours"]}), &b.body) {
            Ok(_) => Json(json!({"ok": true, "path": rel})).into_response(),
            Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
    }
    let Some((p, n)) = place(&b.path).ok().and_then(|p| vault::parse_note(&p).map(|n| (p, n))) else { return fail(StatusCode::NOT_FOUND, "That note is gone.") };
    let mut fm = if n.frontmatter.is_object() { n.frontmatter.clone() } else { json!({}) };
    fm["changed"] = json!(true);
    let head = serde_yaml::to_string(&fm).unwrap_or_default();
    match std::fs::write(p, format!("---\n{}\n---\n{}\n", head.trim(), b.body.trim())) {
        Ok(()) => Json(json!({"ok": true, "path": b.path})).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_open() -> Response {
    let o = obsidian();
    if o["installed"] != true {
        return fail(StatusCode::CONFLICT, "Obsidian isn't installed on this computer yet.");
    }
    // Obsidian can only be sent to folders it has opened before. The first time, the person picks it.
    let link = if o["knows"] == true { format!("obsidian://open?path={}", percent(&crate::util::absolute(&dir().join("Start here.md")).to_string_lossy())) } else { "obsidian://choose-vault".into() };
    match start_link(&link) {
        Ok(()) => Json(json!({"ok": true, "obsidian": o})).into_response(),
        Err(_) => fail(StatusCode::CONFLICT, "This computer has no screen to open it on. Copy the folder to a computer with Obsidian instead."),
    }
}

pub fn routes() -> Router {
    Router::new().route("/api/library", get(api_list)).route("/api/library/search", get(api_search)).route("/api/library/note", get(api_note).put(api_save)).route("/api/library/obsidian", post(api_open))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_starter_note_is_whole() {
        let all: Vec<VaultNote> = Starter::iter().map(|n| vault::parse_note_str(&plain_lines(&Starter::get(&n).unwrap().data), n.trim_end_matches(".md"), &format!("Library/{n}"), 0)).collect();
        assert!(all.len() >= 48);
        let titles: Vec<&str> = all.iter().map(|n| n.title.as_str()).collect();
        for n in &all {
            assert_eq!(kind(n), "starter", "{}", n.rel_path);
            assert!(n.rel_path.ends_with(&format!("{}.md", n.title)), "{} is titled {}", n.rel_path, n.title);
            for l in &n.links {
                assert!(titles.contains(&l.as_str()), "{} links to {l}, which isn't there", n.rel_path);
            }
        }
        for n in all.iter().filter(|n| n.rel_path.contains("/Niches/")) {
            let f = &n.frontmatter;
            assert_eq!(f["ideas"].as_array().map(Vec::len), Some(8), "{}", n.title);
            assert_eq!(f["words"].as_array().map(Vec::len), Some(6), "{}", n.title);
            assert!(matches!(f["effort"].as_str(), Some("little" | "some" | "lot")), "{}", n.title);
            assert!(matches!(f["pipeline"].as_str(), Some("vod_clip" | "faceless_explainer")), "{}", n.title);
            assert!(!f["search"].as_str().unwrap_or("").is_empty() && !f["blurb"].as_str().unwrap_or("").is_empty());
        }
    }

    #[test]
    fn file_names_work_everywhere() {
        assert_eq!(file_name("  What: is / this? "), "What is this");
        assert_eq!(file_name("../../etc"), "etc");
        assert_eq!(file_name("con"), "con note");
        assert_eq!(file_name("???"), "Note");
        assert_eq!(file_name("한국어 노트"), "한국어 노트");
    }

    #[test]
    fn only_notes_can_be_reached() {
        for bad in ["../.env", "Library/../../.env.md", "Library/.starter.json", "agents/x.md", "Library/.obsidian/x.md", "/etc/passwd.md"] {
            assert!(place(bad).is_err(), "{bad}");
        }
    }
}
