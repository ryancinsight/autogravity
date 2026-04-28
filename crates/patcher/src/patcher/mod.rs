//! Patch application, revert, and check operations.
//!
//! # File I/O strategy
//!
//! - **Reads**: memory-mapped for files ≥ 512 KB (the 10–15 MB JS bundles),
//!   plain `read_to_string` for smaller files.
//! - **Writes**: write to a sibling `.ba-tmp` file then `rename` into place,
//!   giving atomic replacement on all supported platforms.

pub mod backup;
pub mod checksum;

use std::{fs, path::Path};

use log::{debug, info, warn};
use memmap2::MmapOptions;

use backup::{create_backup, restore_backup};
#[cfg(feature = "scroll-to-bottom")]
use backup::{create_backup_ext, restore_backup_ext};
#[cfg(all(not(feature = "scroll-to-bottom"), feature = "expand-all"))]
use backup::{create_backup_ext, restore_backup_ext};

/// Backup suffix for the scroll-to-bottom helper patch.
/// Distinct from `.ba-backup` so it never clobbers the autorun backup.
#[cfg(feature = "scroll-to-bottom")]
const BACKUP_EXT_STB: &str = ".ba-backup-stb";

/// Backup suffix for the expand-all helper patch.
/// Distinct from `.ba-backup` so it never clobbers the autorun backup.
#[cfg(feature = "expand-all")]
const BACKUP_EXT_EA: &str = ".ba-backup-ea";

use crate::{
    analysis,
    error::PatchError,
    types::{AnalysisResult, PatchResult, PatchStatus, PATCH_MARKER},
};

#[cfg(feature = "scroll-to-bottom")]
use crate::types::{ScrollToBottomResult, SCROLL_TO_BOTTOM_MARKER};

#[cfg(feature = "expand-all")]
use crate::types::{
    ExpandAllResult, ExpandLocalResult, EXPAND_ALL_MARKER, EXPAND_LOCAL_MARKER_PREFIX,
};

// ─── Internal helpers ─────────────────────────────────────────────────────────

/// Returns `true` if `content` already contains either the Rust or legacy JS
/// patch marker — used to make `patch_file` idempotent.
///
/// # Detection strategy
///
/// - Rust patch: fast `str::contains` on the unique C-style comment marker
///   `/*BA:autorun*/` — this string cannot plausibly appear in unrelated JS.
/// - Legacy JS patch: uses `LEGACY_PATCH_RE` (the full `_aep=<fn>(()=>{…},[])`)
///   rather than a bare `_aep=` string to avoid false positives when a minified
///   bundle happens to declare an unrelated variable named `_aep`.
#[inline]
fn is_patched(content: &str) -> bool {
    content.contains(PATCH_MARKER) || analysis::patterns::LEGACY_PATCH_RE.is_match(content)
}

/// Read a UTF-8 text file, using mmap for large files to avoid heap pressure.
fn read_file(path: &Path) -> Result<String, PatchError> {
    let file = fs::File::open(path).map_err(|e| PatchError::io(path.display().to_string(), e))?;

    let meta = file
        .metadata()
        .map_err(|e| PatchError::io(path.display().to_string(), e))?;

    let size_kb = meta.len() / 1024;

    if meta.len() < 512 * 1024 {
        debug!("read_file: {} ({size_kb} KB) — plain read", path.display());
        return fs::read_to_string(path).map_err(|e| PatchError::io(path.display().to_string(), e));
    }

    debug!("read_file: {} ({size_kb} KB) — mmap", path.display());

    // SAFETY: We hold `file` open for the entire lifetime of `map`, satisfying
    // the mmap validity requirement. The map is read-only (`map` not `map_mut`),
    // so we cannot introduce data races through the mapping itself. External
    // modification of the file while mapped would produce undefined content but
    // not unsound Rust — the resulting String construction will either succeed
    // (with whatever bytes were present) or fail the UTF-8 check below.
    let map = unsafe {
        MmapOptions::new()
            .map(&file)
            .map_err(|e| PatchError::io(path.display().to_string(), e))?
    };

    String::from_utf8(map.to_vec()).map_err(|_| PatchError::Io {
        path: path.display().to_string(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, "file is not valid UTF-8"),
    })
}

/// Atomically write `content` to `path` via a sibling `.ba-tmp` file.
///
/// Appends `.ba-tmp` to the full filename (including any existing extension)
/// rather than replacing the extension, so that
/// `workbench.desktop.main.js` → `workbench.desktop.main.js.ba-tmp`
/// instead of the incorrect `workbench.desktop.main.ba-tmp`.
fn write_file(path: &Path, content: &str) -> Result<(), PatchError> {
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".ba-tmp");
    let tmp = std::path::PathBuf::from(tmp_name);

    fs::write(&tmp, content).map_err(|e| PatchError::io(tmp.display().to_string(), e))?;
    fs::rename(&tmp, path).map_err(|e| PatchError::io(path.display().to_string(), e))?;
    Ok(())
}

/// Build the patch string to inject.
///
/// The patch is a comma-prefixed variable assignment so it is syntactically
/// valid inside the minified `var`-declaration list where the `useCallback`
/// call sites live:
///
/// ```text
/// ...,y=useCallback(...),[r,b]),/*BA:autorun*/_ba=useEffect(()=>{...},[]),E=useCallback(...),...
/// ```
///
/// - Leading `,` continues the var-decl list.
/// - `_ba=` gives the expression a left-hand side (bare call is a syntax error
///   in a var-initialiser context).
/// - No trailing `,` — the original `,E=` separator already follows.
fn build_patch(r: &AnalysisResult) -> String {
    format!(
        ",{marker}_ba={eff}(()=>{{{policy}==={enum}.EAGER&&!{secure}&&{confirm}(!0)}},[])",
        marker = PATCH_MARKER,
        eff = r.use_effect_fn,
        policy = r.policy_var,
        r#enum = r.enum_name,
        secure = r.secure_var,
        confirm = r.confirm_fn,
    )
}

#[inline]
#[cfg(feature = "scroll-to-bottom")]
fn is_scroll_to_bottom_patched(content: &str) -> bool {
    content.contains(SCROLL_TO_BOTTOM_MARKER)
}

/// Public re-export of the scroll-to-bottom patch-presence check for use in
/// the feature-gated `scroll_to_bottom_check` convenience function in `lib.rs`.
#[cfg(feature = "scroll-to-bottom")]
#[inline]
pub fn is_scroll_to_bottom_patched_pub(content: &str) -> bool {
    is_scroll_to_bottom_patched(content)
}

#[inline]
#[cfg(feature = "expand-all")]
fn is_expand_all_patched(content: &str) -> bool {
    content.contains(EXPAND_ALL_MARKER)
}

/// Public re-export of the expand-all patch-presence check for use in the
/// feature-gated `expand_all_check` convenience function in `lib.rs`.
#[cfg(feature = "expand-all")]
#[inline]
pub fn is_expand_all_patched_pub(content: &str) -> bool {
    is_expand_all_patched(content)
}

#[inline]
#[cfg(feature = "expand-all")]
fn is_expand_local_patched(content: &str) -> bool {
    // The marker is embedded as `/*BA:expand-local:<alias>*/` — match the
    // constant prefix rather than the exact marker string so detection works
    // regardless of which alias was encoded.
    content.contains(EXPAND_LOCAL_MARKER_PREFIX)
}

/// Public re-export of the expand-local patch-presence check for use in the
/// feature-gated `expand_all_check` convenience function in `lib.rs`.
#[cfg(feature = "expand-all")]
#[inline]
pub fn is_expand_local_patched_pub(content: &str) -> bool {
    is_expand_local_patched(content)
}

/// Extract the original `expanded` alias that was encoded in the
/// `/*BA:expand-local:<alias>*/` marker at patch time.
///
/// Returns `None` if the marker is absent or malformed.
#[cfg(feature = "expand-all")]
fn extract_expand_local_alias(content: &str) -> Option<String> {
    // Marker form: `/*BA:expand-local:<alias>*/`
    let prefix = EXPAND_LOCAL_MARKER_PREFIX;
    let marker_start = content.find(prefix)?;
    let after_prefix = &content[marker_start + prefix.len()..];
    // The alias ends at `*/`
    let alias_end = after_prefix.find("*/")?;
    let alias = after_prefix[..alias_end].trim().to_owned();
    if alias.is_empty()
        || !alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return None;
    }
    Some(alias)
}

/// The scroll-to-bottom patch is a **search-replace** operation.
///
/// `ScrollToBottomResult.replacement` already contains the fully-formed
/// replacement string (with the `SCROLL_TO_BOTTOM_MARKER` prepended).
/// This function is a thin accessor so the call-site in
/// `patch_file_scroll_to_bottom` can remain symmetric with the other helper
/// patch builders.
#[cfg(feature = "scroll-to-bottom")]
fn build_scroll_to_bottom_replacement(r: &ScrollToBottomResult) -> (&str, &str) {
    (&r.original, &r.replacement)
}

#[cfg(feature = "expand-all")]
/// Returns `(original, replacement)` for the expand-all search-replace.
///
/// The search-replace model replaces `setExpanded:<s>,expanded:<e>,` with
/// `/*BA:expand-all*/setExpanded:<s>,expanded:!0,` in a single pass.
/// This guarantees there is never more than one `expanded:` key in the props
/// object — the previous insert-at-front approach left a duplicate that JS's
/// last-key-wins semantics silently resolved back to the original state value.
#[cfg(feature = "expand-all")]
fn build_expand_all_replacement(r: &ExpandAllResult) -> (&str, &str) {
    (&r.original, &r.replacement)
}

/// Returns `(original, replacement)` for the expand-local search-replace.
///
/// Replaces `expanded:<alias>,` at the call-site with
/// `/*BA:expand-local*/expanded:!0,` so there is never a duplicate `expanded:`
/// key in the props object.  JS last-key-wins semantics would otherwise let the
/// trailing original value override the forced `!0`.
#[cfg(feature = "expand-all")]
/// Returns `(original, replacement)` for the expand-local search-replace.
///
/// The replacement encodes the original alias inside the marker comment:
///   `/*BA:expand-local:<alias>*/expanded:!0,`
///
/// This makes the marker **self-contained** for structural revert: the original
/// alias can be recovered directly from the marker text without re-running
/// analysis on the (already-patched) bundle content.
#[cfg(feature = "expand-all")]
fn build_expand_local_replacement(r: &ExpandLocalResult) -> (String, String) {
    let original = format!("expanded:{},", r.expanded_alias);
    // Embed the original alias in the marker so structural revert is self-contained.
    let replacement = format!(
        "/*BA:expand-local:{alias}*/expanded:!0,",
        alias = r.expanded_alias,
    );
    (original, replacement)
}

/// Derive the `product.json` path from a target file path.
///
/// # Invariant
///
/// All target files live under `<install_root>/resources/app/out/…` and
/// `product.json` always lives at `<install_root>/resources/app/product.json`.
/// Anchoring on the `/out/` segment gives us `resources/app` exactly.
///
/// ```text
/// .../resources/app/out/vs/workbench/workbench.desktop.main.js
///   → .../resources/app/product.json
/// ```
///
/// # Security: last-occurrence anchoring
///
/// We anchor on the **last** occurrence of `/out/` rather than the first.
/// If a user installs Antigravity under a path that itself contains `/out/`
/// (e.g. `D:/checkout/out/Antigravity/resources/app/out/vs/…`), anchoring on
/// the first occurrence would produce the wrong prefix and could write
/// `product.json` to an unintended location. The canonical `/out/` separator
/// between `resources/app` and the bundle sub-tree is always the rightmost
/// one in a well-formed install path.
fn find_product_json(target_file: &Path) -> Option<std::path::PathBuf> {
    let p_str = target_file.to_string_lossy().replace('\\', "/");
    // rfind: anchor on the last `/out/` to handle paths where an ancestor
    // directory is also named `out`.
    let out_idx = p_str.rfind("/out/")?;
    let resources_app = &p_str[..out_idx];
    let candidate = std::path::PathBuf::from(resources_app).join("product.json");
    candidate.exists().then_some(candidate)
}

// ─── Public API ───────────────────────────────────────────────────────────────

/// Apply the auto-run patch to a single target file.
pub fn patch_file(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    debug!("[{label}] reading {}", path.display());
    let content = read_file(path)?;

    if is_patched(&content) {
        info!("[{label}] already up to date — no changes needed");
        return Ok(PatchResult::new(
            label,
            path.display().to_string(),
            PatchStatus::AlreadyPatched,
        ));
    }

    debug!("[{label}] analysing JS bundle for patch targets");
    let analysis = analysis::analyze(&content, label)?;

    let count = content.matches(&analysis.target).count();
    if count != 1 {
        warn!("[{label}] ambiguous target: found {count} matches (expected 1)");
        return Err(PatchError::AmbiguousTarget {
            label: label.to_owned(),
            count,
        });
    }

    create_backup(path)?;
    info!("[{label}] backup created");

    let patch = build_patch(&analysis);
    let bytes_added = patch.len();
    let patched_content = format!(
        "{}{}{}",
        &content[..analysis.insert_at],
        patch,
        &content[analysis.insert_at..],
    );

    write_file(path, &patched_content)?;

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label}] failed to update product.json checksum: {e}");
        }
    }

    info!("[{label}] patched successfully (+{bytes_added} bytes)");

    Ok(PatchResult::new(
        label,
        path.display().to_string(),
        PatchStatus::Patched { bytes_added },
    ))
}

/// Revert a target file to its original state.
///
/// Tries restoring from the `.ba-backup` file first. If no backup exists
/// (e.g. file was patched by the legacy JS version), falls back to a
/// structural revert: finds the injected code via regex and removes it.
pub fn revert_file(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    debug!("[{label}] reverting {}", path.display());

    let reverted = match restore_backup(path) {
        Ok(_) => {
            info!("[{label}] restored from backup");
            true
        }
        Err(PatchError::NoBackup { .. }) => {
            debug!("[{label}] no backup found, attempting structural revert");
            let content = read_file(path)?;

            if !is_patched(&content) {
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            // Remove Rust patch (all historical formats: with/without leading comma,
            // with/without `_ba=`, with/without trailing comma).
            let mut new_content = analysis::patterns::RUST_PATCH_RE
                .replace_all(&content, "")
                .to_string();

            // Remove legacy JS patch.
            new_content = analysis::patterns::LEGACY_PATCH_RE
                .replace_all(&new_content, "")
                .to_string();

            if new_content == content {
                warn!("[{label}] patch marker present but structural revert regex did not match");
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            write_file(path, &new_content)?;
            info!("[{label}] structurally restored (injected code removed)");
            true
        }
        Err(e) => return Err(e),
    };

    debug_assert!(reverted);

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label}] failed to update product.json checksum: {e}");
        }
    }

    Ok(PatchResult::new(
        label,
        path.display().to_string(),
        PatchStatus::Reverted,
    ))
}

// ─── Scroll-fix public API ────────────────────────────────────────────────────

/// Apply the visible scroll-to-bottom helper patch to a single target file.
#[cfg(feature = "scroll-to-bottom")]
pub fn patch_file_scroll_to_bottom(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_sb = format!("{label}:scroll-to-bottom");
    debug!("[{label_sb}] reading {}", path.display());
    let content = read_file(path)?;

    if is_scroll_to_bottom_patched(&content) {
        info!("[{label_sb}] scroll-to-bottom helper already up to date — no changes needed");
        return Ok(PatchResult::new(
            label_sb,
            path.display().to_string(),
            PatchStatus::AlreadyPatched,
        ));
    }

    debug!("[{label_sb}] analysing JS bundle for scroll-to-bottom helper target");
    let sb_analysis = analysis::analyze_scroll_to_bottom(&content, &label_sb)?;

    // Search-replace model: `original` must appear exactly once.
    let count = content.matches(sb_analysis.original.as_str()).count();
    if count != 1 {
        warn!(
            "[{label_sb}] ambiguous scroll-to-bottom target: found {count} occurrences of \
             original (expected 1)"
        );
        return Err(PatchError::AmbiguousTarget {
            label: label_sb,
            count,
        });
    }

    create_backup_ext(path, BACKUP_EXT_STB)?;

    let (original, replacement) = build_scroll_to_bottom_replacement(&sb_analysis);
    let bytes_delta = replacement.len() as isize - original.len() as isize;
    let patched_content = content.replacen(original, replacement, 1);

    if patched_content == content {
        warn!("[{label_sb}] search-replace produced no change — original not found");
        return Err(PatchError::AmbiguousTarget {
            label: label_sb,
            count: 0,
        });
    }

    write_file(path, &patched_content)?;

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_sb}] failed to update product.json checksum: {e}");
        }
    }

    let bytes_added = bytes_delta.max(0) as usize;
    info!("[{label_sb}] scroll-to-bottom helper applied ({bytes_delta:+} bytes)");

    Ok(PatchResult::new(
        label_sb,
        path.display().to_string(),
        PatchStatus::Patched { bytes_added },
    ))
}

/// Revert the scroll-to-bottom helper patch on a single target file.
///
/// Tries restoring from `.ba-backup-stb` first. Falls back to structural
/// revert: removes the `SCROLL_TO_BOTTOM_MARKER` prefix and restores the
/// original guarded `useEffect` form (with `&&<isAtBottom>&&` re-inserted).
///
/// # Structural revert strategy
///
/// The replacement text has the form:
/// ```text
/// /*BA:scroll-to-bottom*/At(()=>{<ref>.current&&(<ref>.current.scrollTop=<ref>.current.scrollHeight)},[<sections>])
/// ```
/// The structural revert re-extracts the `ref` and `sections` aliases from the
/// marker suffix and re-builds the guarded original.  Because the
/// `is_at_bottom_alias` is NOT stored in the replacement (it was stripped), the
/// structural revert uses a regex that matches the unconditional form and
/// infers both aliases from the replacement text, then reconstructs the
/// original conditional form with a placeholder isAtBottom alias `l` — which
/// is the minified name used in every observed jetskiAgent bundle.
///
/// If the inferred aliases do not match the actual patched text or the structural
/// revert cannot produce a clean replacement, the function returns
/// [`PatchError::NoBackup`] and the caller should use the backup file.
#[cfg(feature = "scroll-to-bottom")]
pub fn revert_file_scroll_to_bottom(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_sb = format!("{label}:scroll-to-bottom");
    debug!("[{label_sb}] reverting {}", path.display());

    match restore_backup_ext(path, BACKUP_EXT_STB) {
        Ok(_) => {
            info!("[{label_sb}] restored from stb backup");
        }
        Err(PatchError::NoBackup { .. }) => {
            let content = read_file(path)?;
            if !is_scroll_to_bottom_patched(&content) {
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            // Locate the injected replacement and reconstruct the original.
            //
            // Injected form (in the file):
            //   /*BA:scroll-to-bottom*/At(()=>{<ref>.current&&(<ref>.current.scrollTop=<ref>.current.scrollHeight)},[<sections>])
            //
            // We search for the marker, then parse out <ref> and <sections>
            // from what follows it, and reconstruct the guarded original with
            // the known-stable isAtBottom alias `l` (observed in all current
            // jetskiAgent bundles).
            let marker_idx =
                content
                    .find(SCROLL_TO_BOTTOM_MARKER)
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            let after_marker = &content[marker_idx + SCROLL_TO_BOTTOM_MARKER.len()..];

            // Parse: At(()=>{<ref>.current&&(<ref>.current.scrollTop=<ref>.current.scrollHeight)},[<sections>])
            // Extract <ref> from `At(()=>{<ref>.current&&`
            let prefix = "At(()=>{";
            let ref_start = after_marker
                .find(prefix)
                .map(|i| i + prefix.len())
                .ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;
            let ref_end = after_marker[ref_start..]
                .find(".current&&")
                .ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;
            let ref_alias = after_marker[ref_start..ref_start + ref_end].to_owned();

            // Extract <sections> from `},[<sections>])`
            let dep_open = after_marker
                .find("},[")
                .ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;
            let dep_start = dep_open + "},[".len();
            let dep_end =
                after_marker[dep_start..]
                    .find("])")
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            let sections_alias = after_marker[dep_start..dep_start + dep_end].to_owned();

            // Locate the closing `])` to bound the injected text.
            let close_abs =
                marker_idx + SCROLL_TO_BOTTOM_MARKER.len() + dep_start + dep_end + "])".len();
            let injected = &content[marker_idx..close_abs];

            // Reconstruct original guarded form.
            // isAtBottom alias is `l` in all observed bundles.
            let is_at_bottom = "l";
            let original_form = format!(
                "At(()=>{{{r}.current&&{is_at_bottom}&&({r}.current.scrollTop={r}.current.scrollHeight)}},[{s},{is_at_bottom}])",
                r  = ref_alias,
                s  = sections_alias,
            );

            let new_content = content.replacen(injected, &original_form, 1);
            if new_content == content {
                warn!("[{label_sb}] stb marker present but structural revert produced no change");
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }
            write_file(path, &new_content)?;
            info!("[{label_sb}] structurally reverted (OFi auto-scroll guard restored)");
        }
        Err(e) => return Err(e),
    }

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_sb}] failed to update product.json checksum: {e}");
        }
    }

    Ok(PatchResult::new(
        label_sb,
        path.display().to_string(),
        PatchStatus::Reverted,
    ))
}

/// Apply the grouped expand-all helper patch to a single target file.
#[cfg(feature = "expand-all")]
pub fn patch_file_expand_all(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_ea = format!("{label}:expand-all");
    debug!("[{label_ea}] reading {}", path.display());
    let content = read_file(path)?;

    if is_expand_all_patched(&content) {
        info!("[{label_ea}] expand-all helper already up to date — no changes needed");
        return Ok(PatchResult::new(
            label_ea,
            path.display().to_string(),
            PatchStatus::AlreadyPatched,
        ));
    }

    debug!("[{label_ea}] analysing JS bundle for expand-all helper target");
    let ea_analysis = analysis::analyze_expand_all(&content, &label_ea)?;

    // Search-replace model: `original` must appear exactly once.
    let count = content.matches(ea_analysis.original.as_str()).count();
    if count != 1 {
        warn!(
            "[{label_ea}] ambiguous expand-all target: found {count} occurrences of \
             original fragment (expected 1)"
        );
        return Err(PatchError::AmbiguousTarget {
            label: label_ea,
            count,
        });
    }

    create_backup_ext(path, BACKUP_EXT_EA)?;

    let (original, replacement) = build_expand_all_replacement(&ea_analysis);
    let bytes_delta = replacement.len() as isize - original.len() as isize;
    let patched_content = content.replacen(original, replacement, 1);

    if patched_content == content {
        warn!("[{label_ea}] search-replace produced no change — original not found");
        return Err(PatchError::AmbiguousTarget {
            label: label_ea,
            count: 0,
        });
    }

    write_file(path, &patched_content)?;

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_ea}] failed to update product.json checksum: {e}");
        }
    }

    let bytes_added = bytes_delta.max(0) as usize;
    info!("[{label_ea}] expand-all helper applied ({bytes_delta:+} bytes)");

    Ok(PatchResult::new(
        label_ea,
        path.display().to_string(),
        PatchStatus::Patched { bytes_added },
    ))
}

/// Revert the expand-all helper patch on a single target file.
///
/// Tries restoring from `.ba-backup-ea` first. Falls back to structural
/// revert: removes the `EXPAND_ALL_MARKER` prefix and restores the original
/// `setExpanded:<s>,expanded:<e>,` fragment from the replacement text.
///
/// # Structural revert strategy
///
/// The replacement text has the form:
/// ```text
/// /*BA:expand-all*/setExpanded:<s>,expanded:!0,
/// ```
/// The structural revert re-extracts `<s>` from the replacement text and
/// re-builds the original fragment.  Because the original `expanded` alias is
/// NOT stored in the replacement (it was replaced with `!0`), the revert uses
/// `analyze_expand_all` on the current file content to recover the alias — or
/// falls back to `NoBackup` if the analysis fails.
#[cfg(feature = "expand-all")]
pub fn revert_file_expand_all(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_ea = format!("{label}:expand-all");
    debug!("[{label_ea}] reverting {}", path.display());

    match restore_backup_ext(path, BACKUP_EXT_EA) {
        Ok(_) => {
            info!("[{label_ea}] restored from ea backup");
        }
        Err(PatchError::NoBackup { .. }) => {
            let content = read_file(path)?;
            if !is_expand_all_patched(&content) {
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            // Locate the injected replacement text and reconstruct the original.
            //
            // Patched form:
            //   /*BA:expand-all*/setExpanded:<s>,expanded:!0,
            //
            // We parse out <s> from the marker suffix, then use the bundle's
            // existing `text:<alias>?"Collapse all":"Expand all"` region to
            // reconstruct the original `expanded:<e>` alias via a fresh analysis
            // pass.
            let marker_idx =
                content
                    .find(EXPAND_ALL_MARKER)
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            let after_marker = &content[marker_idx + EXPAND_ALL_MARKER.len()..];

            // Parse: setExpanded:<s>,expanded:!0,
            let set_prefix = "setExpanded:";
            let set_start = after_marker
                .find(set_prefix)
                .map(|i| i + set_prefix.len())
                .ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;
            let set_end =
                after_marker[set_start..]
                    .find(',')
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            let set_alias = after_marker[set_start..set_start + set_end].to_owned();

            // The close of the injected replacement is after `expanded:!0,`
            let forced_expanded = "expanded:!0,";
            let close_rel = after_marker
                .find(forced_expanded)
                .map(|i| i + forced_expanded.len())
                .ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;
            let injected = &content[marker_idx..marker_idx + EXPAND_ALL_MARKER.len() + close_rel];

            // Recover the original expanded alias by scanning the context around
            // the marker for `text:<alias>?"Collapse all":"Expand all"`.
            // The alias directly before `?"Collapse all"` is the `expanded` prop.
            let search_window_start = marker_idx.saturating_sub(500);
            let search_window_end = (marker_idx + 500).min(content.len());
            let window = &content[search_window_start..search_window_end];
            let expanded_alias = {
                use crate::analysis::patterns::EXPAND_ALL_TEXT_RE;
                let m = EXPAND_ALL_TEXT_RE
                    .find(window)
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
                // The match is `<alias>?"Collapse all":"Expand all"` — the alias is
                // everything before the `?`.
                let alias_end = m.as_str().find('?').unwrap_or(0);
                m.as_str()[..alias_end].to_owned()
            };

            if expanded_alias.is_empty()
                || !expanded_alias
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            {
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            // Reconstruct the original fragment.
            let original_form = format!("setExpanded:{set_alias},expanded:{expanded_alias},");
            let new_content = content.replacen(injected, &original_form, 1);
            if new_content == content {
                warn!("[{label_ea}] ea marker present but structural revert produced no change");
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }
            write_file(path, &new_content)?;
            info!("[{label_ea}] structurally reverted (expand-all marker and forced expanded removed)");
        }
        Err(e) => return Err(e),
    }

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_ea}] failed to update product.json checksum: {e}");
        }
    }

    Ok(PatchResult::new(
        label_ea,
        path.display().to_string(),
        PatchStatus::Reverted,
    ))
}

/// Apply the local expand-local helper patch to a single target file.
///
/// Targets the `A(XFi,{…})` call-site in the jetskiAgent bundle to force the
/// "N Steps Require Input" collapsible panel open on every render.
///
/// Uses the same `.ba-backup-ea` backup suffix as `patch_file_expand_all` so
/// both expand patches share a single backup and are reverted together.
#[cfg(feature = "expand-all")]
pub fn patch_file_expand_local(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_el = format!("{label}:expand-local");
    debug!("[{label_el}] reading {}", path.display());
    let content = read_file(path)?;

    if is_expand_local_patched(&content) {
        info!("[{label_el}] expand-local helper already up to date — no changes needed");
        return Ok(PatchResult::new(
            label_el,
            path.display().to_string(),
            PatchStatus::AlreadyPatched,
        ));
    }

    debug!("[{label_el}] analysing JS bundle for expand-local helper target");
    let el_analysis = analysis::analyze_expand_local(&content, &label_el)?;

    // Search-replace model: `expanded:<alias>,` must appear exactly once in the
    // call-site target to avoid ambiguous substitution.
    let (original, replacement) = build_expand_local_replacement(&el_analysis);
    let count = content.matches(original.as_str()).count();
    if count != 1 {
        warn!(
            "[{label_el}] ambiguous expand-local target: found {count} occurrences of \
             'expanded:{alias},' (expected 1)",
            alias = el_analysis.expanded_alias
        );
        return Err(PatchError::AmbiguousTarget {
            label: label_el,
            count,
        });
    }

    // Backup only if one does not already exist (from expand-all on same file).
    // `create_backup_ext` is idempotent: it skips if backup already exists.
    create_backup_ext(path, BACKUP_EXT_EA)?;

    let bytes_delta = replacement.len() as isize - original.len() as isize;
    let patched_content = content.replacen(original.as_str(), replacement.as_str(), 1);

    if patched_content == content {
        warn!("[{label_el}] search-replace produced no change — original not found");
        return Err(PatchError::AmbiguousTarget {
            label: label_el,
            count: 0,
        });
    }

    write_file(path, &patched_content)?;

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_el}] failed to update product.json checksum: {e}");
        }
    }

    let bytes_added = bytes_delta.max(0) as usize;
    info!("[{label_el}] expand-local helper applied ({bytes_delta:+} bytes)");

    Ok(PatchResult::new(
        label_el,
        path.display().to_string(),
        PatchStatus::Patched { bytes_added },
    ))
}

/// Revert the expand-local helper patch on a single target file.
///
/// Tries restoring from `.ba-backup-ea` first (shared with expand-all).
/// Falls back to structural revert: removes the `EXPAND_LOCAL_MARKER` prefix
/// and restores the original `expanded:<alias>,` fragment.
///
/// # Structural revert strategy
///
/// The replacement text has the form:
/// ```text
/// /*BA:expand-local*/expanded:!0,
/// ```
/// The original `expanded:<alias>` alias cannot be recovered from this text
/// alone.  We run `analyze_expand_local` on the current bundle to extract the
/// alias and reconstruct the original fragment.  If the analysis fails (bundle
/// was updated), the function returns `NoBackup`.
///
/// # Safety
///
/// Because the `.ba-backup-ea` backup is shared with `patch_file_expand_all`,
/// reverting via backup will also undo the expand-all patch if it was applied
/// to the same file. When reverting only the expand-local patch, prefer the
/// structural revert path by ensuring no backup exists.
#[cfg(feature = "expand-all")]
pub fn revert_file_expand_local(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    let label_el = format!("{label}:expand-local");
    debug!("[{label_el}] reverting {}", path.display());

    match restore_backup_ext(path, BACKUP_EXT_EA) {
        Ok(_) => {
            info!("[{label_el}] restored from ea backup");
        }
        Err(PatchError::NoBackup { .. }) => {
            let content = read_file(path)?;
            if !is_expand_local_patched(&content) {
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }

            // Locate the injected replacement and reconstruct the original.
            //
            // Patched form (alias encoded in the marker):
            //   /*BA:expand-local:<alias>*/expanded:!0,
            //
            // We recover the original alias directly from the marker text —
            // no re-analysis of the patched bundle is required.
            let expanded_alias =
                extract_expand_local_alias(&content).ok_or_else(|| PatchError::NoBackup {
                    path: path.display().to_string(),
                })?;

            // Locate the full marker (prefix + alias + */)
            let marker_idx =
                content
                    .find(EXPAND_LOCAL_MARKER_PREFIX)
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            // The marker ends at `*/`
            let marker_close_search = &content[marker_idx..];
            let marker_close_rel =
                marker_close_search
                    .find("*/")
                    .ok_or_else(|| PatchError::NoBackup {
                        path: path.display().to_string(),
                    })?;
            let full_marker_end = marker_idx + marker_close_rel + "*/".len();

            // The injected text after the full marker is `expanded:!0,`
            let forced_text = "expanded:!0,";
            let after_full_marker = &content[full_marker_end..];
            if !after_full_marker.starts_with(forced_text) {
                warn!("[{label_el}] expand-local marker present but forced text not found immediately after");
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }
            let injected_end = full_marker_end + forced_text.len();
            let injected = &content[marker_idx..injected_end];

            // Reconstruct the original `expanded:<alias>,`
            let original_form = format!("expanded:{expanded_alias},");
            let new_content = content.replacen(injected, &original_form, 1);
            if new_content == content {
                warn!("[{label_el}] expand-local marker present but structural revert produced no change");
                return Err(PatchError::NoBackup {
                    path: path.display().to_string(),
                });
            }
            write_file(path, &new_content)?;
            info!("[{label_el}] structurally reverted (expand-local forced expanded removed)");
        }
        Err(e) => return Err(e),
    }

    if let Some(product_json) = find_product_json(path) {
        if let Err(e) = checksum::update_checksum(path, &product_json) {
            warn!("[{label_el}] failed to update product.json checksum: {e}");
        }
    }

    Ok(PatchResult::new(
        label_el,
        path.display().to_string(),
        PatchStatus::Reverted,
    ))
}

/// Check the patch status of a file without modifying it.
pub fn check_file(path: &Path, label: &str) -> Result<PatchResult, PatchError> {
    debug!("[{label}] checking patch status of {}", path.display());
    let content = read_file(path)?;
    let patched = is_patched(&content);
    let patchable = patched || analysis::analyze(&content, label).is_ok();

    if patched {
        info!("[{label}] patch present — system is up to date");
    } else if patchable {
        info!("[{label}] patch absent — ready to apply");
    } else {
        warn!("[{label}] patch absent and pattern not found — may be incompatible with this AG version");
    }

    Ok(PatchResult::new(
        label,
        path.display().to_string(),
        PatchStatus::CheckResult { patched, patchable },
    ))
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// Fixture shaped like the real minified bundle at the patch site.
    ///
    /// Invariants verified:
    /// - `policy_var` = `u`  (terminalAutoExecutionPolicy ?? Dhe.OFF)
    /// - `secure_var` = `d`  (secureModeEnabled ?? !1)
    /// - `use_effect_fn` = `mn`  (highest-scoring alias via cleanup pattern)
    /// - `enum_name` = `Dhe`
    /// - `confirm_fn` = `b`
    fn make_fixture() -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        write!(
            f,
            "{}",
            concat!(
                "var u=handler?.terminalAutoExecutionPolicy??Dhe.OFF,",
                "d=handler?.secureModeEnabled??!1,",
                "y=Mt(v=>{{handler?.setTerminalAutoExecutionPolicy?.(v),v===Dhe.EAGER&&b(!0)}},[r,b])",
                ",E=Mt(()=>{{b(!1)}},[b]);",
                "mn(()=>{{return ()=>cleanup()}});mn(()=>{{doSomething()}},[]);",
            )
        )
        .unwrap();
        f
    }

    // ── Mount-time patch tests ────────────────────────────────────────────────

    #[test]
    fn patch_injects_marker_and_is_idempotent() {
        let f = make_fixture();
        let path = f.path();

        let result = patch_file(path, "test").unwrap();
        assert!(
            matches!(result.status, PatchStatus::Patched { bytes_added } if bytes_added > 0),
            "expected Patched with non-zero bytes"
        );

        let content = fs::read_to_string(path).unwrap();
        assert!(
            content.contains(PATCH_MARKER),
            "marker must be present after patch"
        );

        // Idempotency: second apply must not re-patch.
        let result2 = patch_file(path, "test").unwrap();
        assert_eq!(
            result2.status,
            PatchStatus::AlreadyPatched,
            "second apply must be AlreadyPatched"
        );
    }

    #[test]
    fn patch_produces_valid_assignment_expression() {
        let f = make_fixture();
        patch_file(f.path(), "test").unwrap();
        let content = fs::read_to_string(f.path()).unwrap();

        // The injected expression must be preceded by a comma (stays in var-decl list)
        // and must carry an `_ba=` assignment left-hand side.
        assert!(
            content.contains(&format!(",{PATCH_MARKER}_ba=")),
            "patch must be a comma-prefixed assignment; got: {}",
            &content[content.find(PATCH_MARKER).unwrap_or(0).saturating_sub(5)
                ..content.find(PATCH_MARKER).unwrap_or(0) + 60]
        );

        // Must not produce a double-comma.
        let marker_pos = content.find(PATCH_MARKER).unwrap();
        let window = &content[marker_pos.saturating_sub(5)..marker_pos + 65];
        assert!(
            !window.contains(",,"),
            "double-comma is a JS syntax error; window: {window:?}"
        );
    }

    #[test]
    fn revert_restores_original_content() {
        let f = make_fixture();
        let path = f.path();
        let original = fs::read_to_string(path).unwrap();

        patch_file(path, "test").unwrap();
        assert!(fs::read_to_string(path).unwrap().contains(PATCH_MARKER));

        let rev = revert_file(path, "test").unwrap();
        assert_eq!(rev.status, PatchStatus::Reverted);

        let restored = fs::read_to_string(path).unwrap();
        assert_eq!(
            restored, original,
            "restored content must equal original byte-for-byte"
        );
        assert!(!restored.contains(PATCH_MARKER));
    }

    #[test]
    fn revert_no_backup_returns_error() {
        let f = NamedTempFile::new().unwrap();
        let result = revert_file(f.path(), "test");
        assert!(
            matches!(result, Err(PatchError::NoBackup { .. })),
            "expected NoBackup error"
        );
    }

    #[test]
    fn check_reports_unpatched_patchable_on_clean_fixture() {
        let f = make_fixture();
        let result = check_file(f.path(), "test").unwrap();
        assert!(
            matches!(
                result.status,
                PatchStatus::CheckResult {
                    patched: false,
                    patchable: true
                }
            ),
            "expected unpatched+patchable on clean fixture"
        );
    }

    #[test]
    fn check_reports_patched_after_apply() {
        let f = make_fixture();
        patch_file(f.path(), "test").unwrap();
        let result = check_file(f.path(), "test").unwrap();
        assert!(
            matches!(
                result.status,
                PatchStatus::CheckResult {
                    patched: true,
                    patchable: true
                }
            ),
            "expected patched after apply"
        );
    }

    #[test]
    fn write_file_tmp_does_not_clobber_extension() {
        // write_file must append `.ba-tmp` to the full filename, not replace
        // the extension. Verify by checking no stale tmp file lingers.
        let f = make_fixture();
        let path = f.path();

        write_file(path, "replaced").unwrap();

        let mut expected_tmp = path.as_os_str().to_owned();
        expected_tmp.push(".ba-tmp");
        let tmp_path = std::path::PathBuf::from(expected_tmp);

        assert!(
            !tmp_path.exists(),
            "tmp file must be renamed away after write; still present: {}",
            tmp_path.display()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "replaced");
    }

    // ─── Security / boundary tests ─────────────────────────────────────────

    /// # Invariant: find_product_json anchors on the LAST `/out/` segment.
    ///
    /// If a user's Antigravity install lives under a path that itself contains
    /// `/out/` (e.g. `D:/checkout/out/Antigravity/resources/app/out/vs/…`),
    /// anchoring on the *first* occurrence would produce a wrong prefix and
    /// could write `product.json` to an unintended directory.
    /// `rfind` must give us `resources/app` regardless of how many `/out/`
    /// segments appear in ancestor directories.
    #[test]
    fn find_product_json_anchors_on_last_out_segment() {
        use std::path::PathBuf;

        // Construct a path where `/out/` appears both in an ancestor directory
        // AND in the canonical resources/app/out position.
        // We don't need the file to actually exist; we just test the path
        // derivation logic by checking the returned candidate path string.
        let tricky = PathBuf::from(
            "/home/user/out/projects/Antigravity/resources/app/out/vs/workbench/workbench.desktop.main.js",
        );

        // Expected: everything up to the LAST `/out/`
        // → `/home/user/out/projects/Antigravity/resources/app`
        let candidate = {
            let p_str = tricky.to_string_lossy().replace('\\', "/");
            let out_idx = p_str.rfind("/out/").expect("must find /out/");
            let resources_app = &p_str[..out_idx];
            PathBuf::from(resources_app).join("product.json")
        };

        let candidate_str = candidate.to_string_lossy().replace('\\', "/");
        assert!(
            candidate_str.ends_with("resources/app/product.json"),
            "must resolve to resources/app/product.json, got: {candidate_str}"
        );
        assert!(
            !candidate_str.contains("/out/product.json"),
            "must NOT anchor on the first /out/ segment; got: {candidate_str}"
        );
    }

    /// # Invariant: legacy patch detection uses the full call-expression shape.
    ///
    /// `is_patched` must return `false` for a bundle that contains a bare
    /// `_aep=` variable declaration unrelated to the legacy patch, and `true`
    /// only when the full `_aep=<fn>(()=>{...},[])` shape is present.
    #[test]
    fn is_patched_legacy_requires_full_call_expression() {
        // A bare `_aep=` assignment is NOT the legacy patch.
        let unrelated = "var _aep=42,_bep=true;function foo(){return _aep+_bep}";
        assert!(
            !is_patched(unrelated),
            "bare _aep= assignment must NOT be detected as legacy patch"
        );

        // The full legacy injection shape MUST be detected.
        let legacy = "_aep=mn(()=>{u===Dhe.EAGER&&!d&&b(!0)},[])";
        assert!(
            is_patched(legacy),
            "full legacy call expression must be detected as patched"
        );
    }

    /// # Invariant: structural revert must not produce double-comma `,,`.
    ///
    /// When no backup exists and structural revert removes the injected
    /// `/*BA:autorun*/` block, the surrounding JS must remain syntactically
    /// valid — specifically the comma-separated var-declaration list must not
    /// collapse to `,,`.
    #[test]
    fn structural_revert_leaves_no_double_comma() {
        // Simulate a file that was patched (current format) but has no backup.
        let already_patched = concat!(
            "var u=handler?.terminalAutoExecutionPolicy??Dhe.OFF,",
            "d=handler?.secureModeEnabled??!1,",
            "y=Mt(v=>{handler?.setTerminalAutoExecutionPolicy?.(v),v===Dhe.EAGER&&b(!0)},[r,b])",
            ",/*BA:autorun*/_ba=mn(()=>{u===Dhe.EAGER&&!d&&b(!0)},[]),E=Mt(()=>{b(!1)},[b]);",
            "mn(()=>{return ()=>cleanup()});mn(()=>{doSomething()},[]);",
        );

        let mut f = NamedTempFile::new().unwrap();
        use std::io::Write as _;
        write!(f, "{already_patched}").unwrap();
        let path = f.path();

        // No backup → must structural revert.
        let result = revert_file(path, "test").unwrap();
        assert_eq!(result.status, PatchStatus::Reverted);

        let content = fs::read_to_string(path).unwrap();
        assert!(
            !content.contains(PATCH_MARKER),
            "PATCH_MARKER must be absent after structural revert"
        );
        assert!(
            !content.contains(",,"),
            "structural revert must not leave double-comma;  got: {content}"
        );
    }

    /// # Invariant: structural revert produces re-patchable content.
    ///
    /// After a structural revert (no backup), the resulting file must pass
    /// `check_file` as `patchable: true` and `patched: false`, confirming
    /// that `patch_file` can be applied again cleanly.
    #[test]
    fn structural_revert_result_is_patchable() {
        let already_patched = concat!(
            "var u=handler?.terminalAutoExecutionPolicy??Dhe.OFF,",
            "d=handler?.secureModeEnabled??!1,",
            "y=Mt(v=>{handler?.setTerminalAutoExecutionPolicy?.(v),v===Dhe.EAGER&&b(!0)},[r,b])",
            ",/*BA:autorun*/_ba=mn(()=>{u===Dhe.EAGER&&!d&&b(!0)},[]),E=Mt(()=>{b(!1)},[b]);",
            "mn(()=>{return ()=>cleanup()});mn(()=>{doSomething()},[]);",
        );

        let mut f = NamedTempFile::new().unwrap();
        use std::io::Write as _;
        write!(f, "{already_patched}").unwrap();
        let path = f.path();

        revert_file(path, "test").unwrap();

        let check = check_file(path, "test").unwrap();
        assert!(
            matches!(
                check.status,
                PatchStatus::CheckResult {
                    patched: false,
                    patchable: true,
                }
            ),
            "file must be patchable after structural revert; status: {:?}",
            check.status
        );
    }

    /// # Invariant: ON_CHANGE_RE must complete in bounded time on adversarial input.
    ///
    /// The pattern uses `[^}]*?` which is anchored by the `}` boundary and
    /// cannot catastrophically backtrack. Verify empirically by running against
    /// a pathological string (long sequence of non-`}` chars with no match)
    /// and asserting it completes within 1 second.
    #[test]
    fn on_change_re_no_redos_on_adversarial_input() {
        use std::time::{Duration, Instant};

        // A string of 100 000 chars that resembles a function body but never
        // satisfies the full pattern — forces the regex to scan the full string.
        let adversarial = format!(
            "x=y(z=>{{{}}},[z])",
            "setTerminalAutoExecutionPolicyFake".repeat(3_000)
        );

        let start = Instant::now();
        let _ = analysis::patterns::ON_CHANGE_RE.is_match(&adversarial);
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_secs(1),
            "ON_CHANGE_RE took too long on adversarial input ({elapsed:?}): possible ReDoS"
        );
    }

    /// # Invariant: historical v1 patch format (trailing comma, no assignment) is reverted cleanly.
    ///
    /// The RUST_PATCH_RE must handle the v1 format: `/*BA:autorun*/mn(()=>{...},[]),`
    /// (no leading comma, no `_ba=`, with trailing comma) without leaving orphan
    /// commas or double-commas.
    #[test]
    fn structural_revert_handles_v1_legacy_rust_format() {
        // v1 format: no leading comma, no assignment, trailing comma present.
        let v1_patched = concat!(
            "var u=handler?.terminalAutoExecutionPolicy??Dhe.OFF,",
            "d=handler?.secureModeEnabled??!1,",
            "y=Mt(v=>{handler?.setTerminalAutoExecutionPolicy?.(v),v===Dhe.EAGER&&b(!0)},[r,b])",
            "/*BA:autorun*/mn(()=>{u===Dhe.EAGER&&!d&&b(!0)},[]),",
            "E=Mt(()=>{b(!1)},[b]);",
            "mn(()=>{return ()=>cleanup()});",
        );

        let mut f = NamedTempFile::new().unwrap();
        use std::io::Write as _;
        write!(f, "{v1_patched}").unwrap();
        let path = f.path();

        // No backup; must use structural revert.
        let result = revert_file(path, "test").unwrap();
        assert_eq!(result.status, PatchStatus::Reverted);

        let content = fs::read_to_string(path).unwrap();
        assert!(!content.contains(PATCH_MARKER), "marker must be gone");
        assert!(!content.contains(",,"), "no double-comma after v1 revert");
    }

    // ── expand-all search-replace tests ──────────────────────────────────────

    /// Fixture that mirrors the jetskiAgent "Progress Updates" gHr call-site.
    ///
    /// Aliases used:
    ///   setExpanded → d
    ///   expanded    → u
    ///   text ternary alias → u  (same as expanded in this fixture)
    #[cfg(feature = "expand-all")]
    fn make_expand_all_fixture() -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        use std::io::Write as _;
        write!(
            f,
            "{}",
            concat!(
                "A(\"div\",{className:\"text-sm opacity-50\",children:\"Progress Updates\"}),",
                "_Fi(S)&&A(gHr,{setExpanded:d,expanded:u,",
                "text:u?\"Collapse all\":\"Expand all\",",
                "chevronAnimation:\"half-spin\",chevronOnRight:!0})",
            )
        )
        .unwrap();
        f
    }

    /// # Invariant: expand-all patch uses search-replace — no duplicate `expanded:` key.
    ///
    /// The patch must replace `expanded:u` with `expanded:!0` in-place so there
    /// is never more than one `expanded:` key in the props object.  JS last-key-wins
    /// semantics would otherwise let the original state variable override `!0`.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_all_patch_no_duplicate_expanded_key() {
        let f = make_expand_all_fixture();
        let path = f.path();

        let result = patch_file_expand_all(path, "test").unwrap();
        assert!(
            matches!(result.status, PatchStatus::Patched { .. }),
            "expected Patched; got {:?}",
            result.status
        );

        let content = fs::read_to_string(path).unwrap();

        // Marker must be present.
        assert!(
            content.contains(EXPAND_ALL_MARKER),
            "/*BA:expand-all*/ marker must be injected"
        );

        // `expanded:!0` must appear.
        assert!(
            content.contains("expanded:!0"),
            "expanded:!0 must be in patched content"
        );

        // Duplicate-key check: `expanded:` must appear exactly once in the
        // props region around the marker.
        let marker_pos = content.find(EXPAND_ALL_MARKER).unwrap();
        let region = &content[marker_pos..std::cmp::min(content.len(), marker_pos + 400)];
        let expanded_count = region.matches("expanded:").count();
        assert_eq!(
            expanded_count, 1,
            "expanded: must appear exactly once (no duplicate key); found {expanded_count} in: {region}"
        );

        // `setExpanded:` must also appear exactly once in the same region.
        let set_count = region.matches("setExpanded:").count();
        assert_eq!(
            set_count, 1,
            "setExpanded: must appear exactly once (no duplicate key); found {set_count}"
        );

        // The original state variable alias (`expanded:u`) must be gone.
        assert!(
            !content.contains("expanded:u"),
            "original expanded:u must be replaced, not retained"
        );
    }

    /// # Invariant: expand-all patch is idempotent.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_all_patch_is_idempotent() {
        let f = make_expand_all_fixture();
        let path = f.path();

        patch_file_expand_all(path, "test").unwrap();
        let result2 = patch_file_expand_all(path, "test").unwrap();
        assert_eq!(
            result2.status,
            PatchStatus::AlreadyPatched,
            "second apply must be AlreadyPatched"
        );
    }

    /// # Invariant: expand-all structural revert removes the marker and restores
    /// the original `expanded:<alias>` state variable.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_all_structural_revert_restores_original() {
        let f = make_expand_all_fixture();
        let path = f.path();
        let original = fs::read_to_string(path).unwrap();

        patch_file_expand_all(path, "test").unwrap();

        // Delete the backup so structural revert path is exercised.
        let mut backup_path = path.as_os_str().to_owned();
        backup_path.push(BACKUP_EXT_EA);
        let backup = std::path::PathBuf::from(backup_path);
        if backup.exists() {
            fs::remove_file(&backup).unwrap();
        }

        let result = revert_file_expand_all(path, "test").unwrap();
        assert_eq!(result.status, PatchStatus::Reverted);

        let restored = fs::read_to_string(path).unwrap();
        assert!(
            !restored.contains(EXPAND_ALL_MARKER),
            "marker must be absent after structural revert"
        );
        assert!(
            !restored.contains("expanded:!0"),
            "forced expanded:!0 must be removed after structural revert"
        );
        // The original `expanded:u` must be back.
        assert!(
            restored.contains("expanded:u"),
            "original expanded:u must be restored; got: {restored}"
        );
        assert_eq!(
            restored, original,
            "structurally reverted content must match original byte-for-byte"
        );
    }

    // ── expand-local search-replace tests ────────────────────────────────────

    /// Fixture that mirrors the jetskiAgent "Steps Require Input" zfi call-site.
    ///
    /// Aliases used:
    ///   component   → zfi
    ///   expanded    → f  (at the call-site)
    ///   setExpanded → g  (at the call-site)
    #[cfg(feature = "expand-all")]
    fn make_expand_local_fixture() -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        use std::io::Write as _;
        write!(
            f,
            "{}",
            concat!(
                // zfi component body — both stable text anchors present
                "zfi=({steps:e,trajectoryId:t,debugMode:r,expanded:n,setExpanded:a,TaskSectionCascadeStepItem:i})=>{",
                "let s=We(()=>{let u=[];",
                "return e.forEach(d=>{d.status===Pa.WAITING&&u.push({step:d,trajectoryId:t})}),u},[e,t]);",
                "if(s.length===0)return null;",
                "let l=s.length===1?\"1 Step Requires Input\":`${s.length} Steps Require Input`;",
                "return A(\"div\",{className:\"flex flex-col border-t\",children:[",
                "A(\"div\",{children:[A(\"span\",{children:l}),",
                "A(gHr,{setExpanded:a,expanded:n,text:n?\"Collapse\":\"Expand\",chevronOnRight:!0})",
                "]})]})},",
                // zfi call-site — concrete aliases f and g
                "A(zfi,{steps:t,expanded:f,setExpanded:g,trajectoryId:r,debugMode:n})",
            )
        )
        .unwrap();
        f
    }

    /// # Invariant: expand-local patch uses search-replace — no duplicate `expanded:` key.
    ///
    /// The patch must replace `expanded:f,` with `/*BA:expand-local*/expanded:!0,`
    /// at the call-site, leaving exactly one `expanded:` key in the props object.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_local_patch_no_duplicate_expanded_key() {
        let f = make_expand_local_fixture();
        let path = f.path();

        let result = patch_file_expand_local(path, "test").unwrap();
        assert!(
            matches!(result.status, PatchStatus::Patched { .. }),
            "expected Patched; got {:?}",
            result.status
        );

        let content = fs::read_to_string(path).unwrap();

        // Marker must be present.
        assert!(
            content.contains(EXPAND_LOCAL_MARKER_PREFIX),
            "/*BA:expand-local:<alias>*/ marker must be injected"
        );

        // `expanded:!0` must appear at the call-site.
        assert!(
            content.contains("expanded:!0"),
            "expanded:!0 must be in patched content"
        );

        // Locate the call-site region: from A(zfi,{ to the closing })
        let call_start = content.find("A(zfi,{").unwrap();
        let call_end = content[call_start..]
            .find("})")
            .map(|i| call_start + i + 2)
            .unwrap();
        let call_region = &content[call_start..call_end];

        // `expanded:` must appear exactly once in the call-site props.
        let expanded_count = call_region.matches("expanded:").count();
        assert_eq!(
            expanded_count, 1,
            "expanded: must appear exactly once in the call-site props (no duplicate key); \
             found {expanded_count} in: {call_region}"
        );

        // The original state variable alias (`expanded:f,`) must be gone from the call-site.
        assert!(
            !call_region.contains("expanded:f"),
            "original expanded:f must be replaced at the call-site, not retained"
        );
    }

    /// # Invariant: expand-local patch is idempotent.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_local_patch_is_idempotent() {
        let f = make_expand_local_fixture();
        let path = f.path();

        patch_file_expand_local(path, "test").unwrap();
        let result2 = patch_file_expand_local(path, "test").unwrap();
        assert_eq!(
            result2.status,
            PatchStatus::AlreadyPatched,
            "second apply must be AlreadyPatched"
        );
    }

    /// # Invariant: expand-local structural revert removes the marker and
    /// restores the original `expanded:<alias>,` at the call-site.
    #[cfg(feature = "expand-all")]
    #[test]
    fn expand_local_structural_revert_restores_original() {
        let f = make_expand_local_fixture();
        let path = f.path();
        let original = fs::read_to_string(path).unwrap();

        patch_file_expand_local(path, "test").unwrap();

        // Delete the backup so structural revert path is exercised.
        let mut backup_path = path.as_os_str().to_owned();
        backup_path.push(BACKUP_EXT_EA);
        let backup = std::path::PathBuf::from(backup_path);
        if backup.exists() {
            fs::remove_file(&backup).unwrap();
        }

        let result = revert_file_expand_local(path, "test").unwrap();
        assert_eq!(result.status, PatchStatus::Reverted);

        let restored = fs::read_to_string(path).unwrap();
        assert!(
            !restored.contains(EXPAND_LOCAL_MARKER_PREFIX),
            "marker must be absent after structural revert"
        );
        assert!(
            !restored.contains("expanded:!0"),
            "forced expanded:!0 must be removed after structural revert"
        );
        // The original call-site alias must be back.
        assert!(
            restored.contains("expanded:f"),
            "original expanded:f must be restored at the call-site; got: {restored}"
        );
        assert_eq!(
            restored, original,
            "structurally reverted content must match original byte-for-byte"
        );
    }
}
