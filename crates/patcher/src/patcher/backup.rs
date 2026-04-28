//! Backup management — create and restore `.ba-backup` files.
//!
//! # Backup naming
//!
//! Each patch layer owns a distinct backup suffix so that applying or reverting
//! one patch never touches another patch's backup:
//!
//! | Patch            | Suffix               |
//! |------------------|----------------------|
//! | autorun          | `.ba-backup`         |
//! | scroll-to-bottom | `.ba-backup-stb`     |
//! | expand-all       | `.ba-backup-ea`      |
//!
//! The generic `create_backup` / `restore_backup` / `has_backup` functions use
//! the autorun suffix and are unchanged for backwards compatibility.
//! The `_ext` variants accept an explicit suffix and are used by the helper
//! patches so they never share a backup file with each other or with autorun.

use std::{fs, path::Path};

use crate::error::PatchError;

const BACKUP_EXT: &str = ".ba-backup";

// ── Internal helpers ──────────────────────────────────────────────────────────

/// Build a backup path by appending `ext` to the full filename.
///
/// Appends rather than replaces the extension so that
/// `workbench.desktop.main.js` → `workbench.desktop.main.js.ba-backup`
/// instead of the incorrect `workbench.desktop.main.ba-backup`.
fn make_backup_path(original: &Path, ext: &str) -> std::path::PathBuf {
    let mut s = original.as_os_str().to_owned();
    s.push(ext);
    std::path::PathBuf::from(s)
}

// ── Public API — default suffix (autorun patch) ───────────────────────────────

/// Returns the `.ba-backup` path for `original`.
pub fn backup_path(original: &Path) -> std::path::PathBuf {
    make_backup_path(original, BACKUP_EXT)
}

/// Create a `.ba-backup` of `original` unless one already exists.
///
/// Returns `Ok(true)` if a new backup was created, `Ok(false)` if already exists.
pub fn create_backup(original: &Path) -> Result<bool, PatchError> {
    create_backup_ext(original, BACKUP_EXT)
}

/// Restore `original` from its `.ba-backup`, removing the backup afterwards.
///
/// Returns `Err(PatchError::NoBackup)` if no backup file exists.
pub fn restore_backup(original: &Path) -> Result<(), PatchError> {
    restore_backup_ext(original, BACKUP_EXT)
}

/// Returns `true` if a `.ba-backup` file exists for `original`.
pub fn has_backup(original: &Path) -> bool {
    has_backup_ext(original, BACKUP_EXT)
}

// ── Public API — named suffix (helper patches) ────────────────────────────────

/// Returns the backup path for `original` using an explicit `suffix`.
pub fn backup_path_ext(original: &Path, suffix: &str) -> std::path::PathBuf {
    make_backup_path(original, suffix)
}

/// Create a backup of `original` with `suffix` unless one already exists.
///
/// Returns `Ok(true)` if a new backup was created, `Ok(false)` if already exists.
pub fn create_backup_ext(original: &Path, suffix: &str) -> Result<bool, PatchError> {
    let bak = make_backup_path(original, suffix);
    if bak.exists() {
        return Ok(false);
    }
    fs::copy(original, &bak).map_err(|e| PatchError::io(bak.display().to_string(), e))?;
    Ok(true)
}

/// Restore `original` from the backup identified by `suffix`, then delete it.
///
/// Returns `Err(PatchError::NoBackup)` if the backup does not exist.
pub fn restore_backup_ext(original: &Path, suffix: &str) -> Result<(), PatchError> {
    let bak = make_backup_path(original, suffix);
    if !bak.exists() {
        return Err(PatchError::NoBackup {
            path: original.display().to_string(),
        });
    }
    fs::copy(&bak, original).map_err(|e| PatchError::io(original.display().to_string(), e))?;
    fs::remove_file(&bak).map_err(|e| PatchError::io(bak.display().to_string(), e))?;
    Ok(())
}

/// Returns `true` if a backup with `suffix` exists for `original`.
pub fn has_backup_ext(original: &Path, suffix: &str) -> bool {
    make_backup_path(original, suffix).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    #[test]
    fn test_create_and_restore_backup() {
        let mut tmp = NamedTempFile::new().unwrap();
        use std::io::Write;
        writeln!(tmp, "original content").unwrap();
        let path = tmp.path().to_path_buf();

        let created = create_backup(&path).unwrap();
        assert!(created);
        assert!(has_backup(&path));

        // Idempotent
        let created2 = create_backup(&path).unwrap();
        assert!(!created2);

        fs::write(&path, "patched content").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "patched content");

        restore_backup(&path).unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("original content"));
        assert!(!has_backup(&path));
    }

    #[test]
    fn test_restore_no_backup() {
        let tmp = NamedTempFile::new().unwrap();
        let result = restore_backup(tmp.path());
        assert!(matches!(result, Err(PatchError::NoBackup { .. })));
    }

    #[test]
    fn test_named_suffix_round_trip() {
        let mut tmp = NamedTempFile::new().unwrap();
        use std::io::Write;
        writeln!(tmp, "original").unwrap();
        let path = tmp.path().to_path_buf();

        // Each suffix is independent — creating one does not affect the other.
        let c1 = create_backup_ext(&path, ".ba-backup-stb").unwrap();
        let c2 = create_backup_ext(&path, ".ba-backup-ea").unwrap();
        assert!(c1, "stb backup should be created");
        assert!(c2, "ea backup should be created");
        assert!(has_backup_ext(&path, ".ba-backup-stb"));
        assert!(has_backup_ext(&path, ".ba-backup-ea"));
        // Default autorun backup must NOT exist
        assert!(
            !has_backup(&path),
            "named-suffix backups must not create the default backup"
        );

        // Patch the file twice (simulating two helper patches applied)
        fs::write(&path, "patched-stb").unwrap();
        fs::write(&path, "patched-stb-ea").unwrap();

        // Restoring stb restores original, removes stb backup, leaves ea backup intact
        restore_backup_ext(&path, ".ba-backup-stb").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), "original");
        assert!(!has_backup_ext(&path, ".ba-backup-stb"));
        assert!(
            has_backup_ext(&path, ".ba-backup-ea"),
            "ea backup must survive stb revert"
        );

        // Clean up ea backup
        restore_backup_ext(&path, ".ba-backup-ea").unwrap();
        assert!(!has_backup_ext(&path, ".ba-backup-ea"));
    }

    #[test]
    fn test_named_suffix_no_backup_returns_error() {
        let tmp = NamedTempFile::new().unwrap();
        let result = restore_backup_ext(tmp.path(), ".ba-backup-stb");
        assert!(matches!(result, Err(PatchError::NoBackup { .. })));
    }

    #[test]
    fn test_named_suffix_is_idempotent() {
        let mut tmp = NamedTempFile::new().unwrap();
        use std::io::Write;
        writeln!(tmp, "data").unwrap();
        let path = tmp.path().to_path_buf();

        let c1 = create_backup_ext(&path, ".ba-backup-stb").unwrap();
        let c2 = create_backup_ext(&path, ".ba-backup-stb").unwrap();
        assert!(c1);
        assert!(!c2, "second create_backup_ext must be a no-op");

        // Cleanup
        let bak = backup_path_ext(&path, ".ba-backup-stb");
        fs::remove_file(bak).unwrap();
    }
}
