//! Antigravity installation path discovery orchestrator.
//!
//! Tries discovery strategies in priority order:
//!   1. CWD ancestry walk
//!   2. PATH scan
//!   3. Windows Registry (InnoSetup uninstall keys)
//!   4. Hardcoded default locations per platform

pub mod discovery;
pub mod registry;

use std::path::{Path, PathBuf};

pub use discovery::{find_from_cwd, find_from_defaults, find_from_path};
pub use registry::find_from_registry;

use crate::error::PatchError;
use log::{debug, info, warn};

/// Validate that `dir` is a real Antigravity installation root by checking
/// for the workbench main bundle.
pub fn is_antigravity_dir(dir: &Path) -> bool {
    dir.join("resources/app/out/vs/workbench/workbench.desktop.main.js").exists()
}

/// Locate the Antigravity installation directory using all available strategies.
///
/// Returns `Err(PatchError::InstallNotFound)` if no install can be found.
pub fn find_antigravity_path() -> Result<PathBuf, PatchError> {
    if let Some(p) = find_from_cwd() {
        info!("Antigravity found via CWD walk: {}", p.display());
        return Ok(p);
    }
    if let Some(p) = find_from_path() {
        info!("Antigravity found via PATH: {}", p.display());
        return Ok(p);
    }
    if let Some(p) = find_from_registry() {
        info!("Antigravity found via Registry: {}", p.display());
        return Ok(p);
    }
    if let Some(p) = find_from_defaults() {
        info!("Antigravity found via default location: {}", p.display());
        return Ok(p);
    }
    warn!("Antigravity installation not found — tried CWD, PATH, Registry, and default locations");
    Err(PatchError::InstallNotFound)
}

/// Locate using a user-supplied explicit path, validating it first.
pub fn resolve_explicit_path(raw: &str) -> Result<PathBuf, PatchError> {
    let p = PathBuf::from(raw);
    if is_antigravity_dir(&p) {
        Ok(p)
    } else {
        Err(PatchError::InvalidInstall { path: raw.to_owned() })
    }
}

/// Return the canonical list of target JS files for patching given an install root.
pub fn target_files(base: &Path) -> Vec<(PathBuf, &'static str)> {
    let candidates = [
        (base.join("resources/app/out/vs/workbench/workbench.desktop.main.js"), "workbench"),
        (base.join("resources/app/out/jetskiAgent/main.js"),                    "jetskiAgent"),
    ];
    let found: Vec<_> = candidates.into_iter().filter(|(p, _)| p.exists()).collect();
    debug!("target_files: found {} file(s) under {}", found.len(), base.display());
    found
}

/// Read Antigravity version strings from `package.json` and `product.json`.
pub fn get_version(base: &Path) -> String {
    let pkg_version = read_json_field(base.join("resources/app/package.json"), "version");
    let ide_version = read_json_field(base.join("resources/app/product.json"), "ideVersion");
    match (pkg_version, ide_version) {
        (Some(v), Some(i)) => format!("{v} (IDE {i})"),
        (Some(v), None)    => v,
        _                  => "unknown".to_owned(),
    }
}

fn read_json_field(path: PathBuf, field: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    // Minimal JSON field extraction — avoids a full JSON dep for two string fields.
    let needle = format!("\"{}\"", field);
    let idx = text.find(&needle)?;
    let after_colon = text[idx + needle.len()..].trim_start();
    let after_colon = after_colon.trim_start_matches(':').trim_start();
    let value = after_colon.trim_start_matches('"');
    let end = value.find('"')?;
    Some(value[..end].to_owned())
}
