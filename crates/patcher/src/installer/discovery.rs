//! CWD walk, PATH scan, and default-location discovery for Antigravity installs.

use std::{env, path::{Path, PathBuf}};

use super::is_antigravity_dir;

/// Walk from `cwd` up to the filesystem root, looking for an Antigravity install root.
pub fn find_from_cwd() -> Option<PathBuf> {
    let mut dir = env::current_dir().ok()?;
    loop {
        if looks_like_root(&dir) && is_antigravity_dir(&dir) {
            return Some(dir);
        }
        let parent = dir.parent()?.to_path_buf();
        if parent == dir { break; }
        dir = parent;
    }
    None
}

/// Scan PATH entries for the Antigravity executable, then validate the parent dir.
pub fn find_from_path() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "Antigravity.exe" } else { "antigravity" };

    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        if dir.join(exe).exists() {
            if is_antigravity_dir(&dir) {
                return Some(dir);
            }
            if let Some(parent) = dir.parent() {
                if is_antigravity_dir(parent) {
                    return Some(parent.to_path_buf());
                }
            }
        }
    }
    None
}

/// Scan hardcoded default install locations for the current platform.
///
/// On Windows this includes:
///   - `%LOCALAPPDATA%\Programs\Antigravity`
///   - `%PROGRAMFILES%\Antigravity`
///   - `%PROGRAMFILES(X86)%\Antigravity`
///   - `<drive>:\Antigravity` for every mounted drive letter (A–Z)
pub fn find_from_defaults() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if cfg!(windows) {
        // Standard install locations from env vars
        for (var, suffix) in &[
            ("LOCALAPPDATA", "Programs\\Antigravity"),
            ("PROGRAMFILES", "Antigravity"),
            ("PROGRAMFILES(X86)", "Antigravity"),
        ] {
            if let Ok(base) = env::var(var) {
                candidates.push(PathBuf::from(base).join(suffix));
            }
        }

        // Scan all drive roots: C:\Antigravity, D:\Antigravity, …
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\Antigravity", letter as char);
            candidates.push(PathBuf::from(root));
        }
    } else if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/Applications/Antigravity.app/Contents/Resources"));
        if let Some(h) = dirs_home() {
            candidates.push(h.join("Applications/Antigravity.app/Contents/Resources"));
        }
    } else {
        candidates.push(PathBuf::from("/usr/share/antigravity"));
        candidates.push(PathBuf::from("/opt/antigravity"));
        if let Some(h) = dirs_home() {
            candidates.push(h.join(".local/share/antigravity"));
        }
    }

    candidates.into_iter().find(|p| is_antigravity_dir(p))
}

fn looks_like_root(dir: &Path) -> bool {
    let exe = if cfg!(windows) { "Antigravity.exe" } else { "antigravity" };
    dir.join(exe).exists()
}

fn dirs_home() -> Option<PathBuf> {
    env::var("HOME").ok().map(PathBuf::from)
}
