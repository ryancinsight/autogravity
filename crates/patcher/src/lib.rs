//! ag-patcher — Core patch engine for autogravity.
//!
//! # Patch model
//!
//! The auto-run fix currently uses a single supported patch applied to both
//! target bundles:
//!
//! 1. **Mount-time fix** (`patch_file`) — injected inside the `DUc` React component.
//!    Fires `useEffect` on component mount (when the step scrolls into view).
//!
//! The previously implemented scroll-related patches targeted older workbench
//! bundle shapes and are no longer exported from the high-level surface. They
//! were structurally tied to anchors that changed in newer Antigravity builds
//! and are therefore treated as unsupported at this layer.
//!
//! # Architecture
//!
//! ```text
//! ag-patcher
//! ├── analysis/       — Structural regex analysis of minified JS bundles
//! │   ├── mod.rs      — analyze()
//! │   └── patterns.rs — lazy_static! compiled Regex patterns
//! ├── patcher/        — Patch apply / revert / check operations
//! │   ├── mod.rs      — patch_file(), revert_file(), check_file()
//! │   └── backup.rs   — create/restore .ba-backup files
//! ├── installer/      — Antigravity installation path discovery
//! │   ├── mod.rs      — find_antigravity_path(), target_files()
//! │   ├── discovery.rs — CWD walk, PATH scan, default locations
//! │   └── registry.rs  — Windows Registry lookup (cfg(windows))
//! ├── types.rs        — PatchResult, PatchStatus, AnalysisResult
//! └── error.rs        — PatchError unified error type
//! ```
//!
//! # NotApplicable semantics
//!
//! [`PatchError::NotApplicable`] is a *non-fatal* signal: it means the bundle in
//! question does not contain the structural anchor for a given patch. This is
//! expected for some bundles / patch classes.
//!
//! The convenience functions (`auto_apply`, `revert_all`, `check_all`) absorb
//! `NotApplicable` and convert it to `Ok(PatchStatus::NotApplicable)` so that
//! callers (CLI, WASM worker) never see a hard error for this expected case.

pub mod analysis;
pub mod error;
pub mod installer;
pub mod patcher;
pub mod types;

// ── Re-export the high-level surface ─────────────────────────────────────────

pub use error::PatchError;
pub use installer::{
    find_antigravity_path, get_version, is_antigravity_dir, resolve_explicit_path, target_files,
};
pub use patcher::{check_file, patch_file, revert_file};
pub use types::{AnalysisResult, PatchResult, PatchStatus, PATCH_MARKER};

#[cfg(feature = "scroll-to-bottom")]
pub use patcher::{patch_file_scroll_to_bottom, revert_file_scroll_to_bottom};
#[cfg(feature = "scroll-to-bottom")]
pub use types::SCROLL_TO_BOTTOM_MARKER;

#[cfg(feature = "expand-all")]
pub use patcher::{
    patch_file_expand_all, patch_file_expand_local, revert_file_expand_all,
    revert_file_expand_local,
};
#[cfg(feature = "expand-all")]
pub use types::{EXPAND_ALL_MARKER, EXPAND_LOCAL_MARKER};

// ── Public convenience API ────────────────────────────────────────────────────

/// Apply the supported mount-time patch to all target files.
///
/// Each file produces one result:
/// `[mount_0, mount_1, …]`.
pub fn auto_apply(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .map(|(path, label)| patch_file(&path, label))
        .collect()
}

/// Revert the supported mount-time patch on all target files from backups.
pub fn revert_all(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .map(|(path, label)| revert_file(&path, label))
        .collect()
}

/// Check patch status of all target files for the supported mount-time patch.
pub fn check_all(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .map(|(path, label)| check_file(&path, label))
        .collect()
}

// ── Feature-gated convenience APIs ───────────────────────────────────────────

/// Apply the scroll-to-bottom helper patch to all target files.
///
/// Each target file is attempted; `NotApplicable` is absorbed and returned as
/// `Ok(PatchStatus::NotApplicable)` so callers see a uniform result set.
#[cfg(feature = "scroll-to-bottom")]
pub fn scroll_to_bottom_apply(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .map(
            |(path, label)| match patcher::patch_file_scroll_to_bottom(&path, label) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            },
        )
        .collect()
}

/// Revert the scroll-to-bottom helper patch on all target files.
///
/// Uses the `.ba-backup-stb` backup so the autorun `.ba-backup` is never
/// touched. Falls back to structural marker removal if no backup exists.
#[cfg(feature = "scroll-to-bottom")]
pub fn scroll_to_bottom_revert(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .map(
            |(path, label)| match patcher::revert_file_scroll_to_bottom(&path, label) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            },
        )
        .collect()
}

/// Check scroll-to-bottom patch status on all target files.
///
/// Bundles where the structural analysis returns `NotApplicable` or
/// `PatternNotFound` are reported as `Ok(PatchStatus::NotApplicable)` —
/// they simply do not carry the right handler shape for this patch.
#[cfg(feature = "scroll-to-bottom")]
pub fn scroll_to_bottom_check(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    use patcher::is_scroll_to_bottom_patched_pub;
    target_files(base)
        .into_iter()
        .map(|(path, label)| {
            let content = std::fs::read_to_string(&path)
                .map_err(|e| PatchError::io(path.display().to_string(), e))?;
            let patched = is_scroll_to_bottom_patched_pub(&content);
            if patched {
                return Ok(PatchResult::new(
                    label,
                    path.display().to_string(),
                    PatchStatus::CheckResult {
                        patched: true,
                        patchable: true,
                    },
                ));
            }
            match analysis::analyze_scroll_to_bottom(&content, label) {
                Ok(_) => Ok(PatchResult::new(
                    label,
                    path.display().to_string(),
                    PatchStatus::CheckResult {
                        patched: false,
                        patchable: true,
                    },
                )),
                Err(PatchError::NotApplicable { .. }) | Err(PatchError::PatternNotFound { .. }) => {
                    Ok(PatchResult::new(
                        label,
                        path.display().to_string(),
                        PatchStatus::NotApplicable,
                    ))
                }
                Err(e) => Err(e),
            }
        })
        .collect()
}

/// Apply the expand-all and expand-local helper patches to all target files.
///
/// Both the grouped "Progress Updates" toggle (`expand-all`) and the local
/// per-section "N Steps Require Input" toggle (`expand-local`) are applied
/// in a single pass. `NotApplicable` results are absorbed so callers see a
/// uniform result set regardless of which bundles carry which anchors.
///
/// Each target file may produce two results: one for `expand-all` and one for
/// `expand-local`. Both are collected and returned in order.
#[cfg(feature = "expand-all")]
pub fn expand_all_apply(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .flat_map(|(path, label)| {
            let path2 = path.clone();
            let label2 = label;

            let ea = match patcher::patch_file_expand_all(&path, label) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            };

            let el = match patcher::patch_file_expand_local(&path2, label2) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path2.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            };

            vec![ea, el]
        })
        .collect()
}

/// Revert the expand-all and expand-local helper patches on all target files.
///
/// Uses the `.ba-backup-ea` backup (shared between both expand patches) so
/// neither the autorun `.ba-backup` nor the scroll-to-bottom `.ba-backup-stb`
/// is touched. Falls back to structural marker removal if no backup exists.
///
/// Note: because both patches share the same backup file, reverting via backup
/// restores the pre-patch state for both in one operation. When only one of
/// the two patches was applied, the structural revert path is used instead.
#[cfg(feature = "expand-all")]
pub fn expand_all_revert(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    target_files(base)
        .into_iter()
        .flat_map(|(path, label)| {
            let path2 = path.clone();
            let label2 = label;

            let ea = match patcher::revert_file_expand_all(&path, label) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            };

            let el = match patcher::revert_file_expand_local(&path2, label2) {
                Err(PatchError::NotApplicable { label: l }) => Ok(PatchResult::new(
                    l,
                    path2.display().to_string(),
                    PatchStatus::NotApplicable,
                )),
                other => other,
            };

            vec![ea, el]
        })
        .collect()
}

/// Check expand-all and expand-local patch status on all target files.
///
/// Each target file produces two check results — one for `expand-all` and one
/// for `expand-local`. Bundles where the structural analysis returns
/// `NotApplicable` or `PatternNotFound` are reported as
/// `Ok(PatchStatus::NotApplicable)` — they simply do not carry the relevant
/// toggle for that patch variant.
#[cfg(feature = "expand-all")]
pub fn expand_all_check(base: &std::path::Path) -> Vec<Result<PatchResult, PatchError>> {
    use patcher::{is_expand_all_patched_pub, is_expand_local_patched_pub};
    target_files(base)
        .into_iter()
        .flat_map(|(path, label)| {
            let label2 = label;
            let path_str = path.display().to_string();
            let path_str2 = path_str.clone();

            let content_res =
                std::fs::read_to_string(&path).map_err(|e| PatchError::io(path_str.clone(), e));

            let ea_result: Result<PatchResult, PatchError> = match content_res {
                Err(e) => Err(e),
                Ok(ref content) => {
                    let patched = is_expand_all_patched_pub(content);
                    if patched {
                        Ok(PatchResult::new(
                            format!("{label}:expand-all"),
                            path_str.clone(),
                            PatchStatus::CheckResult {
                                patched: true,
                                patchable: true,
                            },
                        ))
                    } else {
                        match analysis::analyze_expand_all(content, &label) {
                            Ok(_) => Ok(PatchResult::new(
                                format!("{label}:expand-all"),
                                path_str.clone(),
                                PatchStatus::CheckResult {
                                    patched: false,
                                    patchable: true,
                                },
                            )),
                            Err(PatchError::NotApplicable { .. })
                            | Err(PatchError::PatternNotFound { .. }) => Ok(PatchResult::new(
                                format!("{label}:expand-all"),
                                path_str.clone(),
                                PatchStatus::NotApplicable,
                            )),
                            Err(e) => Err(e),
                        }
                    }
                }
            };

            let content_res2 =
                std::fs::read_to_string(&path).map_err(|e| PatchError::io(path_str2.clone(), e));

            let el_result: Result<PatchResult, PatchError> = match content_res2 {
                Err(e) => Err(e),
                Ok(ref content) => {
                    let patched = is_expand_local_patched_pub(content);
                    if patched {
                        Ok(PatchResult::new(
                            format!("{label2}:expand-local"),
                            path_str2.clone(),
                            PatchStatus::CheckResult {
                                patched: true,
                                patchable: true,
                            },
                        ))
                    } else {
                        match analysis::analyze_expand_local(content, &label2) {
                            Ok(_) => Ok(PatchResult::new(
                                format!("{label2}:expand-local"),
                                path_str2.clone(),
                                PatchStatus::CheckResult {
                                    patched: false,
                                    patchable: true,
                                },
                            )),
                            Err(PatchError::NotApplicable { .. })
                            | Err(PatchError::PatternNotFound { .. }) => Ok(PatchResult::new(
                                format!("{label2}:expand-local"),
                                path_str2.clone(),
                                PatchStatus::NotApplicable,
                            )),
                            Err(e) => Err(e),
                        }
                    }
                }
            };

            vec![ea_result, el_result]
        })
        .collect()
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_apply_returns_one_result_per_target_file() {
        let base = std::path::Path::new("/fake/install");
        let results = auto_apply(base);

        let expected_len = target_files(base).len();
        assert_eq!(
            results.len(),
            expected_len,
            "auto_apply must return exactly one mount-patch result per target file"
        );
    }

    #[test]
    fn revert_all_returns_one_result_per_target_file() {
        let base = std::path::Path::new("/fake/install");
        let results = revert_all(base);

        let expected_len = target_files(base).len();
        assert_eq!(
            results.len(),
            expected_len,
            "revert_all must return exactly one mount-patch result per target file"
        );
    }

    #[test]
    fn check_all_returns_one_result_per_target_file() {
        let base = std::path::Path::new("/fake/install");
        let results = check_all(base);

        let expected_len = target_files(base).len();
        assert_eq!(
            results.len(),
            expected_len,
            "check_all must return exactly one mount-patch result per target file"
        );
    }

    #[test]
    fn exported_patch_marker_matches_autorun_marker() {
        assert_eq!(
            PATCH_MARKER, "/*BA:autorun*/",
            "high-level API must expose the supported autorun patch marker"
        );
    }
}
