//! Compiled regex patterns for analyzing supported Antigravity JS bundle shapes.
//!
//! Note: Rust's `regex` crate does NOT support backreferences. Patterns that
//! previously used `\N` group references have been rewritten as two-pass matches
//! where needed.
//!
//! The supported patch surface currently includes:
//! - the mount-time autorun patch
//! - a visible `Scroll to bottom` helper patch
//! - a grouped `Expand all` helper patch

use lazy_static::lazy_static;
use regex::Regex;

lazy_static! {
    /// Stage-1: locate the `onChange` handler by matching the EAGER sentinel.
    ///
    /// We match the outer structure (`useCallback` call containing
    /// `setTerminalAutoExecutionPolicy` and `EAGER && confirm(true)`) without
    /// relying on stable minified variable names.
    ///
    /// Captures:
    ///   1 — `assignVar`     (variable receiving the callback result)
    ///   2 — `callbackAlias` (minified `useCallback`)
    ///   3 — `argName`       (arrow-function parameter)
    ///   4 — `enumAlias`     (minified policy enum)
    ///   5 — `confirmFn`     (minified confirm function)
    pub static ref ON_CHANGE_RE: Regex = Regex::new(
        r"(\w+)=(\w+)\((\w+)=>(?s:\{.*?setTerminalAutoExecutionPolicy.*?(\w+)\.EAGER&&(\w+)\(!0\).*?\})",
    ).expect("ON_CHANGE_RE is a valid regex");

    /// Matches the legacy policy state variable assignment.
    ///
    /// Supported observed shape:
    /// - `u=handler?.terminalAutoExecutionPolicy??Dhe.OFF`
    ///
    /// The `{enum}` placeholder is substituted at runtime with the captured enum alias.
    pub static ref POLICY_LEGACY_TEMPLATE: &'static str =
        r"(?:^|[,;])(?:var\s+)?(\w+)=\w+\?\.terminalAutoExecutionPolicy\?\?{enum}\.OFF";

    /// Matches the current guarded policy state variable assignment.
    ///
    /// Supported observed shape:
    /// - `E=v&&a?.terminalAutoExecutionPolicy||Yx.OFF`
    ///
    /// The `{enum}` placeholder is substituted at runtime with the captured enum alias.
    pub static ref POLICY_CURRENT_TEMPLATE: &'static str =
        r"(?:^|[,;])(\w+)=\w+&&\w+\?\.terminalAutoExecutionPolicy\|\|{enum}\.OFF";

    /// Matches the secure-mode boolean variable.
    ///
    /// Current bundles vary across optional chaining and direct property access.
    ///
    /// Supported observed shapes:
    /// - `d=handler?.secureModeEnabled??!1`
    /// - `V=o?.secureModeEnabled??!1`
    ///
    /// Capture 1 — `secureVar`
    pub static ref SECURE_RE: Regex = Regex::new(
        r"(?:^|[,;])(\w+)=\w+\?\.secureModeEnabled\?\?!1",
    ).expect("SECURE_RE is a valid regex");

    /// Matches effect-like calls with an empty dependency array.
    ///
    /// Capture 1 — short alias (typically the minified `useEffect`)
    pub static ref EFFECT_RE: Regex = Regex::new(
        r"\b(\w{2,3})\(\(\)=>\{[^}]{3,80}\},\[",
    ).expect("EFFECT_RE is a valid regex");

    /// Matches effect-like calls with cleanup return — a stronger signal for
    /// the `useEffect` alias than a generic callback helper.
    ///
    /// Capture 1 — short alias
    pub static ref EFFECT_CLEANUP_RE: Regex = Regex::new(
        r"\b(\w{2,3})\(\(\)=>\{[^}]*return\s*\(\)=>",
    ).expect("EFFECT_CLEANUP_RE is a valid regex");

    /// Matches the legacy JS patch shape.
    ///
    /// Example:
    /// `_aep=mn(()=>{u===Dhe.EAGER&&!d&&b(!0)},[]),`
    pub static ref LEGACY_PATCH_RE: Regex = Regex::new(
        r"_aep=\w+\(\(\)=>\{[^}]+\},\[\]\)(,)?"
    ).expect("LEGACY_PATCH_RE is a valid regex");

    /// Matches the Rust patch shape across historical formats for idempotency
    /// and structural revert compatibility.
    pub static ref RUST_PATCH_RE: Regex = Regex::new(
        r",?/\*BA:autorun\*/(?:_ba=)?\w+\(\(\)=>\{[^}]+\},\[\]\),?"
    ).expect("RUST_PATCH_RE is a valid regex");

    /// Matches the visible local `Scroll to bottom` handler shape in the
    /// current workbench bundle.
    ///
    /// Example shape:
    /// `F=Zt(()=>{r.current&&(r.current.scrollTop=r.current.scrollHeight)},[])`
    pub static ref SCROLL_TO_BOTTOM_HANDLER_RE: Regex = Regex::new(
        r"\w+=\w+\(\(\)=>\{\w+\.current&&\(\w+\.current\.scrollTop=\w+\.current\.scrollHeight\)\},\[\]\)"
    ).expect("SCROLL_TO_BOTTOM_HANDLER_RE is a valid regex");

    /// Matches the grouped progress toggle props that render
    /// `Collapse all` / `Expand all`.
    ///
    /// Structural match: any JSX renderer alias and any component alias.
    ///
    /// Observed shapes across bundles:
    /// - workbench:   `L(c1o,{setExpanded:u,expanded:l,text:l?"Collapse all":"Expand all",...})`
    /// - jetskiAgent: `A(Gqr,{setExpanded:d,expanded:u,text:u?"Collapse all":"Expand all",...})`
    ///
    /// The text prop `\w+?"Collapse all":"Expand all"` is the stable anchor.
    /// We match the nearest enclosing `<renderer>(<component>,{` by searching
    /// backwards in `analyze_expand_all` rather than trying to capture it inline,
    /// because `[^}]*` cannot span multiple nesting levels in minified JS.
    pub static ref EXPAND_ALL_TEXT_RE: Regex = Regex::new(
        r#"\w+\?"Collapse all":"Expand all""#
    ).expect("EXPAND_ALL_TEXT_RE is a valid regex");

    /// Matches the opening of any JSX-renderer call with a props object:
    /// `<renderer>(<component>,{`
    /// Used to locate the insertion point preceding the expand-all text anchor.
    pub static ref JSX_CALL_OPEN_RE: Regex = Regex::new(
        r"\w+\(\w+,\{"
    ).expect("JSX_CALL_OPEN_RE is a valid regex");

    /// Matches the stable text anchor for the local per-section Collapse/Expand
    /// toggle rendered by the `XFi` component (the "N Steps Require Input" panel).
    ///
    /// Observed shape in jetskiAgent:
    /// `text:n?"Collapse":"Expand"`
    ///
    /// The ternary alias (`n`) varies; we match the stable quoted string literals.
    pub static ref EXPAND_LOCAL_TEXT_RE: Regex = Regex::new(
        r#"\w+\?"Collapse":"Expand""#
    ).expect("EXPAND_LOCAL_TEXT_RE is a valid regex");

    /// Matches the component definition for the "Steps Require Input" panel —
    /// regardless of the minified component alias the bundler chose.
    ///
    /// The invariant is the props destructuring shape:
    ///   `<alias>=({steps:<p>,trajectoryId:<p>,…})`
    ///
    /// This is sufficient to locate the component definition without relying on
    /// a stable component name like `XFi` or `zfi`.
    ///
    /// Captures:
    ///   1 — `compAlias`  (the minified component name, e.g. `zfi`)
    ///
    /// Observed shapes:
    ///   - `XFi=({steps:e,trajectoryId:t,…`  (older bundles)
    ///   - `zfi=({steps:e,trajectoryId:t,…`  (current bundles)
    pub static ref STEPS_COMPONENT_DEF_RE: Regex = Regex::new(
        r"(\w+)=\(\{steps:\w+,trajectoryId"
    ).expect("STEPS_COMPONENT_DEF_RE is a valid regex");
}

/// Build the legacy `Regex` for the policy variable by substituting the captured enum alias.
pub fn build_policy_legacy_re(enum_alias: &str) -> Result<Regex, regex::Error> {
    let pattern = POLICY_LEGACY_TEMPLATE.replace("{enum}", &regex::escape(enum_alias));
    Regex::new(&pattern)
}

/// Build the current guarded `Regex` for the policy variable by substituting the captured enum alias.
pub fn build_policy_current_re(enum_alias: &str) -> Result<Regex, regex::Error> {
    let pattern = POLICY_CURRENT_TEMPLATE.replace("{enum}", &regex::escape(enum_alias));
    Regex::new(&pattern)
}
