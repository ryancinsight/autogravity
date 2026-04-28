//! Unified error type for the ag-patcher crate.

use thiserror::Error;

/// All errors that can occur during patch operations.
#[derive(Debug, Error)]
pub enum PatchError {
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("Pattern not found in '{label}': the file structure may have changed after an Antigravity update")]
    PatternNotFound { label: String },

    #[error("Patch target found {count} times in '{label}' (expected exactly 1)")]
    AmbiguousTarget { label: String, count: usize },

    #[error("Backup not found for '{path}': cannot revert")]
    NoBackup { path: String },

    #[error("Antigravity installation not found — try --path or run from the install directory")]
    InstallNotFound,

    #[error("Path '{path}' is not a valid Antigravity installation")]
    InvalidInstall { path: String },

    /// The requested patch is not applicable to this bundle.
    ///
    /// Used by the scroll-fix analysis when the `$Hc` conversation-component
    /// anchor is absent (e.g. `jetskiAgent` does not contain `$Hc`). This is
    /// not a failure — the caller should skip the patch silently.
    #[error("Patch not applicable to '{label}': this bundle does not contain the required anchor")]
    NotApplicable { label: String },
}

impl PatchError {
    /// Convenience: wrap a std::io::Error with a path label.
    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
