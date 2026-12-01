//! Shared path-safety helpers.

use std::path::{Component, Path, PathBuf};

/// Join a user-supplied relative path onto `base`, rejecting absolute paths, drive prefixes,
/// `..` traversal and NUL bytes. Never touches the filesystem.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err("Invalid path".into());
    }
    let normalized = rel.replace('\\', "/");
    let rel_path = Path::new(&normalized);
    let mut out = base.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            // ':' would be a drive letter / alternate data stream on Windows — reject on every OS.
            Component::Normal(c) if c.to_string_lossy().contains(':') => {
                return Err("Path must stay inside its folder".into());
            }
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Path must stay inside its folder".into());
            }
        }
    }
    if out == base {
        return Err("Invalid path".into());
    }
    Ok(out)
}

/// Keep only a safe file name (no directories, no control characters, bounded length).
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').to_string();
    let trimmed: String = trimmed.chars().take(120).collect();
    if trimmed.is_empty() { "file".into() } else { trimmed }
}

pub fn has_extension(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| allowed.iter().any(|a| a.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// Total size of all files under `dir` (0 if missing).
pub fn dir_size(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Absolute version of a path without resolving symlinks (and without `\\?\` prefixes).
pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_blocks_traversal_and_absolute_paths() {
        let base = Path::new("/srv/vault");
        assert_eq!(safe_join(base, "channels/a/note.md").unwrap(), PathBuf::from("/srv/vault/channels/a/note.md"));
        assert_eq!(safe_join(base, "./x.md").unwrap(), PathBuf::from("/srv/vault/x.md"));
        for bad in ["../etc/passwd", "a/../../b", "/etc/passwd", "\\windows\\x", "C:\\x", "", "a\0b", "."] {
            assert!(safe_join(base, bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(sanitize_filename("../../evil.mp3"), "evil.mp3");
        assert_eq!(sanitize_filename("C:\\x\\my track (1).wav"), "my track _1_.wav");
        assert_eq!(sanitize_filename(".hidden"), "hidden");
        assert_eq!(sanitize_filename("///"), "file");
    }

    #[test]
    fn extension_check() {
        assert!(has_extension(Path::new("a/b.MP3"), &["mp3", "wav"]));
        assert!(!has_extension(Path::new("a/b.exe"), &["mp3"]));
        assert!(!has_extension(Path::new("noext"), &["mp3"]));
    }
}
