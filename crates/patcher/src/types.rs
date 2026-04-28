//! Shared data types used across the supported patcher surface.
//!
//! # Patch model
//!
//! The current supported fix set consists of four focused patches:
//!
//! 1. **`PATCH_MARKER` / `AnalysisResult`** — injected inside the `DUc` React
//!    component (the Run/Reject button renderer). It adds a `useEffect` that
//!    fires on component mount so new run-command steps auto-confirm when the
//!    saved execution policy is `EAGER` and secure mode is disabled.
//!
//! 2. **`SCROLL_TO_BOTTOM_MARKER` / `ScrollToBottomResult`** — injected into the
//!    agent-chat viewport handoff (`renderChildren:(b,v)=>A(DRe,{...,forceScrollToBottom:v})`)
//!    that passes the live scroll callback into the conversation renderer. The
//!    analysis extracts the concrete minified prop alias so the patch can wrap
//!    the real callback rather than referencing a non-existent bare identifier.
//!
//! 3. **`EXPAND_ALL_MARKER` / `ExpandAllResult`** — injected into the grouped
//!    "Progress Updates" task/progress toggle props object (`Gqr` call carrying
//!    `text:u?"Collapse all":"Expand all"`). The analysis extracts the concrete
//!    minified `setExpanded` / `expanded` prop aliases so the patch can force
//!    the expanded state without referencing undefined bare identifiers.
//!
//! 4. **`EXPAND_LOCAL_MARKER` / `ExpandLocalResult`** — injected into the local
//!    per-section `XFi` call-site (`A(XFi,{steps:t,expanded:f,setExpanded:g,…})`).
//!    The `XFi` component renders a collapsible "N Steps Require Input" panel.
//!    The analysis extracts the concrete minified `expanded` / `setExpanded` prop
//!    aliases at the call-site so the patch can force the panel open on first
//!    render without referencing undefined bare identifiers.

/// Status of a single patch operation on one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchStatus {
    /// Patch successfully applied; reports bytes added.
    Patched { bytes_added: usize },
    /// File was already patched — no action taken.
    AlreadyPatched,
    /// File was reverted from backup.
    Reverted,
    /// File was checked; this status is the check result.
    CheckResult { patched: bool, patchable: bool },
    /// The patch is structurally inapplicable to this bundle.
    NotApplicable,
}

/// Result of a patch/revert/check operation on a single target file.
#[derive(Debug, Clone)]
pub struct PatchResult {
    /// Human-readable label (e.g. `"workbench"` or `"jetskiAgent"`).
    pub label: String,
    /// Absolute path to the file that was operated on.
    pub path: String,
    /// Outcome of the operation.
    pub status: PatchStatus,
}

impl PatchResult {
    pub fn new(label: impl Into<String>, path: impl Into<String>, status: PatchStatus) -> Self {
        Self {
            label: label.into(),
            path: path.into(),
            status,
        }
    }
}

/// Extracted variable names and insertion offset from analyzing a JS file.
#[derive(Debug, Clone)]
pub struct AnalysisResult {
    /// Minified name of the EAGER enum (e.g. `"Dhe"`).
    pub enum_name: String,
    /// Minified name of the confirm function (e.g. `"b"`).
    pub confirm_fn: String,
    /// Minified name of the policy state variable (e.g. `"u"`).
    pub policy_var: String,
    /// Minified name of the secure-mode boolean variable (e.g. `"d"`).
    pub secure_var: String,
    /// Minified name of the useEffect alias (e.g. `"mn"`).
    pub use_effect_fn: String,
    /// Byte offset in the file where the patch should be inserted.
    pub insert_at: usize,
    /// The exact string to search-and-replace used for uniqueness verification.
    pub target: String,
}

/// Extracted anchor text and search-replace strings for the agent-chat
/// `"Scroll to bottom"` helper patch.
///
/// # Structural target
///
/// The `OFi` component (`groupedTaskSections` progress-updates panel) owns the
/// visible "Scroll to bottom" button. Inside `OFi`, a `useEffect` only
/// auto-scrolls to the bottom when `l` (the `isAtBottom` state) is currently
/// `true`:
///
/// ```text
/// At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l])
/// ```
///
/// When the user has scrolled away, `l` becomes `false` and the auto-scroll
/// stops firing — the button then becomes visible (`d = !l`). Removing the
/// `l &&` guard forces the panel to always scroll to the bottom whenever
/// `e` (groupedTaskSections) changes, keeping it pinned at the bottom.
///
/// # Patch model
///
/// This patch is a **search-replace**: `original` is replaced by `replacement`
/// in the file. The `SCROLL_TO_BOTTOM_MARKER` comment is prepended to
/// `replacement` for idempotency detection.
#[derive(Debug, Clone)]
pub struct ScrollToBottomResult {
    /// The exact text in the file that must be replaced (the conditional
    /// auto-scroll useEffect call, including its dependency array).
    pub original: String,
    /// The replacement text (same useEffect call without the boolean guard,
    /// dependency array narrowed to `[e]`).
    pub replacement: String,
    /// Concrete minified alias of the scroll container ref (e.g. `i`).
    pub scroll_ref_alias: String,
    /// Concrete minified alias of the `isAtBottom` state variable (e.g. `l`).
    pub is_at_bottom_alias: String,
    /// Concrete minified alias of the `groupedTaskSections` prop (e.g. `e`).
    pub sections_alias: String,
}

/// Extracted anchor text, concrete prop aliases, and search-replace pair for
/// the grouped `"Expand all"` / `"Collapse all"` toggle helper patch.
///
/// # Structural target
///
/// The patch targets the `A(Gqr,{…})` call (or equivalent) that renders the
/// "Progress Updates" section header toggle.  The `Gqr` component receives
/// `setExpanded` and `expanded` as props.
///
/// # Patch model: search-replace (no duplicate-key bug)
///
/// Earlier versions inserted `expanded:!0,` at the *start* of the props object,
/// leaving the original `expanded:<alias>` later in the same literal.  JS
/// object literals are last-key-wins, so the original value silently overrode
/// the injected `!0`.
///
/// This version uses a **search-replace** model identical to
/// [`ScrollToBottomResult`]: `original` is the exact
/// `setExpanded:<s>,expanded:<e>,` substring and `replacement` substitutes
/// `expanded:!0` for `expanded:<e>`.  There is therefore never more than one
/// `expanded:` key in the patched props object.
#[derive(Debug, Clone)]
pub struct ExpandAllResult {
    /// Exact anchor text identifying the expand/collapse toggle site.
    pub target: String,
    /// The exact `setExpanded:<s>,expanded:<e>,` fragment to be replaced.
    /// Used by the search-replace patcher for in-place substitution.
    pub original: String,
    /// The replacement fragment: `/*BA:expand-all*/setExpanded:<s>,expanded:!0,`.
    /// Contains the `EXPAND_ALL_MARKER` for idempotency detection.
    pub replacement: String,
    /// Byte offset where a prefix insertion would go (kept for structural-revert
    /// bookkeeping; unused when the search-replace model is active).
    pub insert_at: usize,
    /// Concrete minified alias of the `setExpanded` prop value.
    pub set_expanded_alias: String,
    /// Concrete minified alias of the `expanded` prop value.
    pub expanded_alias: String,
}

/// Extracted anchor text, concrete prop aliases, and insertion offset for the
/// local per-section "Steps Require Input" panel expand/collapse helper patch.
///
/// # Structural target
///
/// The patch is injected inside the props object of the call-site that renders
/// the "N Steps Require Input" collapsible panel (previously `A(XFi,{…})`,
/// now `A(zfi,{…})` or any alias the bundler assigns). The props carry
/// `expanded` (boolean state) and `setExpanded` (state setter).
///
/// # Patch model
///
/// Unlike the earlier insert-at-front approach (which suffered from the JS
/// last-key-wins duplicate-key problem), the analysis now targets the exact
/// `expanded:<alias>` key in the call-site props and the patcher replaces it
/// with `/*BA:expand-local*/expanded:!0` in a single search-replace step.
///
/// # Alias extraction
///
/// The concrete minified aliases are extracted from the call-site props.
/// These are bundle-specific and must not be assumed to match the
/// `expand-all` patch aliases.
#[derive(Debug, Clone)]
pub struct ExpandLocalResult {
    /// Exact anchor text identifying the XFi call-site.
    pub target: String,
    /// Byte offset where the helper patch should be inserted (just after `{`).
    pub insert_at: usize,
    /// Concrete minified alias of the `expanded` prop value at this call-site.
    pub expanded_alias: String,
    /// Concrete minified alias of the `setExpanded` prop value at this call-site.
    pub set_expanded_alias: String,
}

/// Marker embedded by the Rust patcher to detect already-applied autorun patches.
pub const PATCH_MARKER: &str = "/*BA:autorun*/";

/// Marker embedded by the helper patcher for the `OFi` auto-scroll useEffect fix.
///
/// Prepended to the `replacement` string in [`ScrollToBottomResult`] so that
/// the patcher can detect already-applied patches with a simple `str::contains`.
pub const SCROLL_TO_BOTTOM_MARKER: &str = "/*BA:scroll-to-bottom*/";

/// Marker embedded by the helper patcher for the grouped `"Expand all"` toggle.
pub const EXPAND_ALL_MARKER: &str = "/*BA:expand-all*/";

/// Marker prefix embedded by the helper patcher for the local per-section
/// "Steps Require Input" panel collapse/expand toggle.
///
/// The full marker has the form `/*BA:expand-local:<alias>*/` where `<alias>`
/// is the original minified `expanded` prop alias at the call-site (e.g. `f`).
/// Encoding the alias inside the marker makes the marker **self-contained** for
/// structural revert: the original alias can be recovered directly from the
/// marker text without re-running analysis on the (already-patched) bundle.
///
/// Uses a distinct prefix from `EXPAND_ALL_MARKER` so that the two injections
/// can be independently detected, applied, and structurally reverted.
///
/// # Detection
///
/// Use `EXPAND_LOCAL_MARKER_PREFIX` (not this constant) for idempotency checks,
/// since the full marker varies per bundle (different alias suffixes).
pub const EXPAND_LOCAL_MARKER: &str = "/*BA:expand-local*/";

/// The invariant prefix of every `expand-local` marker.
///
/// All expand-local markers start with `/*BA:expand-local:` regardless of
/// which alias was encoded.  Use this for `str::contains` idempotency checks.
pub const EXPAND_LOCAL_MARKER_PREFIX: &str = "/*BA:expand-local:";
