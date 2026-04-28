//! VS Code `product.json` checksum updater.
//!
//! When patching core files like `workbench.desktop.main.js`, VS Code's background
//! integrity check compares each file's SHA-256 (base64, no padding) against the
//! `checksums` object in `product.json`. After any write we recompute and update
//! that entry atomically so the check stays green.
//!
//! # Algorithm
//!
//! For a file at `.../resources/app/out/<key>`:
//!   1. Read the file bytes.
//!   2. SHA-256 → base64-standard, strip `=` padding.
//!   3. Parse `product.json`, update `checksums[key]`, write back via tmp-rename.

use std::fs;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use log::{debug, warn};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::PatchError;

// ─── Public API ───────────────────────────────────────────────────────────────

/// Recompute the SHA-256/base64 checksum of `file_path` and update the
/// corresponding entry in `product_json_path`.
///
/// Silently skips (with a `warn!`) if the key is absent from `product.json`
/// or if the `checksums` object does not exist — those cases indicate an
/// Antigravity build that does not use file-integrity checks.
pub fn update_checksum(file_path: &Path, product_json_path: &Path) -> Result<(), PatchError> {
    debug!(
        "Updating checksum for {} in product.json",
        file_path.file_name().unwrap_or_default().to_string_lossy()
    );

    let key = match extract_checksum_key(file_path) {
        Some(k) => k,
        None => {
            warn!(
                "Could not extract checksum key from path: {}",
                file_path.display()
            );
            return Ok(());
        }
    };

    let new_hash = compute_checksum(file_path)?;
    debug!("Computed new checksum for {key}: {new_hash}");

    let content = fs::read_to_string(product_json_path)
        .map_err(|e| PatchError::io(product_json_path.display().to_string(), e))?;

    let mut root: Value = serde_json::from_str(&content).map_err(|e| {
        PatchError::io(
            product_json_path.display().to_string(),
            std::io::Error::new(std::io::ErrorKind::InvalidData, e),
        )
    })?;

    match root.get_mut("checksums").and_then(|v| v.as_object_mut()) {
        Some(checksums) if checksums.contains_key(&key) => {
            checksums.insert(key.clone(), Value::String(new_hash));

            let new_content = serde_json::to_string_pretty(&root).map_err(|e| {
                PatchError::io(
                    product_json_path.display().to_string(),
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e),
                )
            })?;

            // Atomic write: write to a sibling tmp file then rename.
            // Append `.ba-tmp` rather than replacing the extension so that
            // `product.json` → `product.ba-tmp` instead of `product` (no ext).
            let mut tmp_name = product_json_path.as_os_str().to_owned();
            tmp_name.push(".ba-tmp");
            let tmp = std::path::PathBuf::from(tmp_name);

            fs::write(&tmp, new_content)
                .map_err(|e| PatchError::io(tmp.display().to_string(), e))?;
            fs::rename(&tmp, product_json_path)
                .map_err(|e| PatchError::io(product_json_path.display().to_string(), e))?;

            debug!("Successfully updated product.json checksum for {key}");
        }
        Some(_) => {
            warn!("product.json checksums object does not contain key '{key}', skipping update");
        }
        None => {
            warn!("product.json has no 'checksums' object, skipping update");
        }
    }

    Ok(())
}

// ─── Internal helpers ─────────────────────────────────────────────────────────

/// Compute the base64-encoded (no padding) SHA-256 digest of a file.
///
/// This matches the format VS Code stores in `product.json`:
/// `base64(sha256(file_bytes))` with trailing `=` stripped.
fn compute_checksum(path: &Path) -> Result<String, PatchError> {
    let content = fs::read(path).map_err(|e| PatchError::io(path.display().to_string(), e))?;
    let hash = Sha256::digest(&content);
    let b64 = STANDARD.encode(hash);
    Ok(b64.trim_end_matches('=').to_string())
}

/// Convert an absolute target-file path to the key used in `product.json`.
///
/// All target files live under `<root>/resources/app/out/<key>`.
/// We anchor on the `/out/` segment and return everything after it.
///
/// ```text
/// D:\Antigravity\resources\app\out\vs\workbench\workbench.desktop.main.js
///   → "vs/workbench/workbench.desktop.main.js"
/// ```
fn extract_checksum_key(path: &Path) -> Option<String> {
    // Normalise separators so the search works on both Windows and Unix.
    let p_str = path.to_string_lossy().replace('\\', "/");
    let idx = p_str.find("/out/")?;
    Some(p_str[idx + "/out/".len()..].to_string())
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn extract_key_windows_path() {
        let p = PathBuf::from(
            r"D:\Antigravity\resources\app\out\vs\workbench\workbench.desktop.main.js",
        );
        assert_eq!(
            extract_checksum_key(&p).unwrap(),
            "vs/workbench/workbench.desktop.main.js"
        );
    }

    #[test]
    fn extract_key_windows_nested_path() {
        let p =
            PathBuf::from(r"C:\Program Files\Antigravity\resources\app\out\jetskiAgent\main.js");
        assert_eq!(extract_checksum_key(&p).unwrap(), "jetskiAgent/main.js");
    }

    #[test]
    fn extract_key_unix_path() {
        let p = PathBuf::from(
            "/opt/antigravity/resources/app/out/vs/workbench/workbench.desktop.main.js",
        );
        assert_eq!(
            extract_checksum_key(&p).unwrap(),
            "vs/workbench/workbench.desktop.main.js"
        );
    }

    #[test]
    fn extract_key_no_out_segment_returns_none() {
        let p = PathBuf::from(r"D:\Antigravity\resources\app\product.json");
        assert!(extract_checksum_key(&p).is_none());
    }

    #[test]
    fn compute_checksum_is_base64_no_padding() {
        use std::io::Write;
        let mut f = tempfile::NamedTempFile::new().unwrap();
        write!(f, "hello").unwrap();
        let hash = compute_checksum(f.path()).unwrap();
        // SHA-256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
        // base64 of those 32 bytes, no padding
        assert_eq!(hash, "LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ");
        assert!(!hash.ends_with('='));
    }
}
