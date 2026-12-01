//! Built-in BGM / SFX asset library (`assets_library/bgm`, `assets_library/sfx`, plus
//! per-channel `assets_library/channels/<slug>/{bgm,sfx}`) used by the sidechain-ducking renderer.

use crate::config::assets_library_dir;
use crate::util::{has_extension, safe_join, sanitize_filename};
use crate::vault::slugify;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

pub const AUDIO_EXTS: &[&str] = &["mp3", "wav", "m4a", "aac", "ogg", "opus", "flac"];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AssetInfo {
    pub name: String,
    pub kind: String,
    pub scope: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub duration_sec: f64,
}

pub fn valid_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "bgm" | "music" => Some("bgm"),
        "sfx" | "fx" => Some("sfx"),
        _ => None,
    }
}

/// Search order: channel-specific folder first, then the global library.
pub fn library_dirs(channel: Option<&str>, kind: &str) -> Vec<(String, PathBuf)> {
    let root = assets_library_dir();
    let mut dirs = Vec::new();
    if let Some(ch) = channel.filter(|c| !c.trim().is_empty()) {
        dirs.push((format!("channel:{}", slugify(ch)), root.join("channels").join(slugify(ch)).join(kind)));
    }
    dirs.push(("global".to_string(), root.join(kind)));
    dirs
}

type DurationKey = (PathBuf, Option<SystemTime>);
static DURATION_CACHE: LazyLock<Mutex<HashMap<DurationKey, f64>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_duration(p: &Path) -> f64 {
    let mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
    let key = (p.to_path_buf(), mtime);
    if let Some(d) = DURATION_CACHE.lock().ok().and_then(|g| g.get(&key).copied()) {
        return d;
    }
    let d = crate::probes::media_duration(p);
    if let Ok(mut g) = DURATION_CACHE.lock() {
        g.insert(key, d);
    }
    d
}

pub fn list_assets(channel: Option<&str>) -> Vec<AssetInfo> {
    let root = assets_library_dir();
    let mut out = Vec::new();
    for kind in ["bgm", "sfx"] {
        for (scope, dir) in library_dirs(channel, kind) {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && has_extension(p, AUDIO_EXTS)).collect();
            files.sort();
            for p in files {
                let rel = p.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                out.push(AssetInfo {
                    name: p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    kind: kind.to_string(),
                    scope: scope.clone(),
                    rel_path: rel,
                    size_bytes: std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
                    duration_sec: cached_duration(&p),
                });
            }
        }
    }
    out
}

/// Resolve a track reference: absolute path, library-relative path, bare file name, or `random`.
pub fn resolve_asset(channel: Option<&str>, kind: &str, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let as_path = Path::new(name);
    if as_path.is_absolute() {
        return as_path.exists().then(|| as_path.to_path_buf());
    }
    let dirs = library_dirs(channel, kind);
    if name.eq_ignore_ascii_case("random") {
        let mut all: Vec<PathBuf> = dirs
            .iter()
            .filter_map(|(_, d)| std::fs::read_dir(d).ok())
            .flat_map(|rd| rd.flatten().map(|e| e.path()))
            .filter(|p| p.is_file() && has_extension(p, AUDIO_EXTS))
            .collect();
        all.sort();
        if all.is_empty() {
            return None;
        }
        let idx = (rand::random::<u64>() as usize) % all.len();
        return Some(all.swap_remove(idx));
    }
    if let Ok(p) = safe_join(&assets_library_dir(), name)
        && p.is_file() {
            return Some(p);
        }
    dirs.into_iter().map(|(_, d)| d.join(sanitize_filename(name))).find(|p| p.is_file())
}

/// Destination for a new upload (creates folders). Rejects non-audio extensions.
pub fn upload_destination(kind: &str, channel: Option<&str>, filename: &str) -> Result<PathBuf, String> {
    let kind = valid_kind(kind).ok_or("kind must be bgm or sfx")?;
    let clean = sanitize_filename(filename);
    if !has_extension(Path::new(&clean), AUDIO_EXTS) {
        return Err(format!("Unsupported audio type. Allowed: {}", AUDIO_EXTS.join(", ")));
    }
    let (_, dir) = library_dirs(channel, kind).into_iter().next().ok_or("no library dir")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join(clean))
}

pub fn asset_abs_path(rel: &str) -> Result<PathBuf, String> {
    let p = safe_join(&assets_library_dir(), rel)?;
    if !has_extension(&p, AUDIO_EXTS) {
        return Err("Not an audio asset".into());
    }
    Ok(p)
}

pub fn delete_asset(rel: &str) -> Result<(), String> {
    let p = asset_abs_path(rel)?;
    std::fs::remove_file(&p).map_err(|e| format!("Delete failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_rejections() {
        assert_eq!(valid_kind("music"), Some("bgm"));
        assert_eq!(valid_kind("sfx"), Some("sfx"));
        assert_eq!(valid_kind("video"), None);
        assert!(asset_abs_path("../.env").is_err());
        assert!(asset_abs_path("bgm/readme.txt").is_err());
        assert!(asset_abs_path("bgm/song.mp3").is_ok());
    }
}
