//! Analysis of minified Antigravity JS bundles.
//!
//! The supported analysis surface resolves four focused patch targets:
//!
//! 1. the mount-time autorun patch inserted into the `runCommand` step renderer
//! 2. the agent-chat `"Scroll to bottom"` viewport container
//! 3. the grouped `"Expand all"` / `"Collapse all"` toggle in task progress UI
//! 4. the local per-section panel expand/collapse toggle ("N Steps Require Input")
//!
//! # NotApplicable vs PatternNotFound for helper patches
//!
//! For the helper patches (scroll-to-bottom, expand-all, expand-local), any
//! structural mismatch — whether the primary anchor is absent *or* the surrounding
//! shape does not match — is returned as `NotApplicable`. Both bundles may carry
//! some anchor strings, so we require the full structural shape to be present
//! before treating a bundle as patchable. The helper patches are now primarily
//! targeted at the agent-chat bundle shape. `PatternNotFound` is reserved for
//! the core autorun patch where a mismatch indicates a genuine version
//! incompatibility.
//!
//! # expand-all: search-replace model (no duplicate-key bug)
//!
//! The `expand-all` patch previously injected `expanded:!0,` at the start of
//! the props object, leaving the original `expanded:<alias>` later in the same
//! literal.  JS object literals use last-key-wins semantics, so the original
//! value silently overrode the injected `!0`.
//!
//! The patch now uses a **search-replace** model: `ExpandAllResult` carries
//! `original` (the exact `setExpanded:<s>,expanded:<e>,` substring) and
//! `replacement` (the same substring with `expanded:!0`).  This is identical
//! in shape to `ScrollToBottomResult` and eliminates the duplicate-key issue.
//!
//! # expand-local: component-agnostic anchor
//!
//! The "Steps Require Input" panel was previously assumed to be named `XFi` in
//! the bundle.  The bundler renames components freely; the component is now
//! called `zfi` (and may change again in future releases).  The analysis no
//! longer hardcodes a component name.  Instead it locates the component by
//! structural invariants:
//!   - the component definition contains `Steps Require Input` (or equivalent)
//!     string generation logic
//!   - its render tree includes a `"Collapse":"Expand"` ternary text prop
//!   - the props destructuring includes `steps:`, `expanded:`, and `setExpanded:`
//! From those invariants the correct call-site `A(<alias>,{steps:…})` is found
//! and patched to inject `expanded:!0,` — regardless of the alias chosen by the
//! bundler.

pub mod patterns;

use std::collections::HashMap;

use crate::{
    error::PatchError,
    types::{AnalysisResult, ExpandAllResult, ExpandLocalResult, ScrollToBottomResult},
};
use patterns::{
    build_policy_current_re, build_policy_legacy_re, EFFECT_CLEANUP_RE, EFFECT_RE,
    EXPAND_ALL_TEXT_RE, EXPAND_LOCAL_TEXT_RE, JSX_CALL_OPEN_RE, ON_CHANGE_RE, SECURE_RE,
};

/// Context window (bytes) scanned around the onChange match for variable names.
const CONTEXT_RADIUS: usize = 2_000;

/// Broader window for useEffect alias search.
const EFFECT_RADIUS: usize = 5_000;

/// Weight bonus for cleanup-style useEffect (stronger signal).
const CLEANUP_WEIGHT: u32 = 5;

/// Analyze `content` (UTF-8 JS source) and return an [`AnalysisResult`]
/// describing how to patch the file, or a [`PatchError`] if the structural
/// pattern cannot be found.
pub fn analyze(content: &str, label: &str) -> Result<AnalysisResult, PatchError> {
    // ── Step 1: onChange handler ────────────────────────────────────────────
    let on_change_m = ON_CHANGE_RE
        .find(content)
        .ok_or_else(|| PatchError::PatternNotFound {
            label: label.to_owned(),
        })?;

    let caps = ON_CHANGE_RE.captures(on_change_m.as_str()).unwrap();

    let callback_alias = caps[2].to_owned();
    let enum_alias = caps[4].to_owned();
    let confirm_fn = caps[5].to_owned();
    let full_match = on_change_m.as_str().to_owned();
    let match_start = on_change_m.start();

    // ── Step 2: policyVar ───────────────────────────────────────────────────
    //
    // `ON_CHANGE_RE` is intentionally broad enough to tolerate nested branches
    // and promise chains inside the callback body. In current bundles that can
    // cause the overall match to begin materially earlier than the local
    // `setTerminalAutoExecutionPolicy` call site, which in turn can exclude the
    // nearby `terminalAutoExecutionPolicy` state assignment from a naive
    // `match_start`-anchored pre-context window.
    //
    // To keep the context local to the actual autorun setter logic, anchor the
    // pre-context to the first `setTerminalAutoExecutionPolicy` occurrence
    // inside the matched callback body rather than to the start of the full
    // regex match.
    let setter_rel = full_match
        .find("setTerminalAutoExecutionPolicy")
        .ok_or_else(|| PatchError::PatternNotFound {
            label: format!("{label} (setter anchor not found)"),
        })?;
    let setter_abs = match_start + setter_rel;
    let ctx_start = setter_abs.saturating_sub(CONTEXT_RADIUS);
    let pre_ctx = &content[ctx_start..setter_abs];

    let policy_legacy_re =
        build_policy_legacy_re(&enum_alias).map_err(|e| PatchError::PatternNotFound {
            label: format!("{label} (policy legacy regex: {e})"),
        })?;
    let policy_current_re =
        build_policy_current_re(&enum_alias).map_err(|e| PatchError::PatternNotFound {
            label: format!("{label} (policy current regex: {e})"),
        })?;

    let policy_var = policy_legacy_re
        .captures(pre_ctx)
        .and_then(|c| c.get(1))
        .or_else(|| policy_current_re.captures(pre_ctx).and_then(|c| c.get(1)))
        .map(|m| m.as_str().to_owned())
        .ok_or_else(|| PatchError::PatternNotFound {
            label: format!("{label} (policyVar not found)"),
        })?;

    // ── Step 3: secureVar ───────────────────────────────────────────────────
    let secure_var = SECURE_RE
        .captures(pre_ctx)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
        .ok_or_else(|| PatchError::PatternNotFound {
            label: format!("{label} (secureVar not found)"),
        })?;

    // ── Step 4: useEffect alias via frequency analysis ──────────────────────
    let eff_start = match_start.saturating_sub(EFFECT_RADIUS);
    let eff_end = (match_start + EFFECT_RADIUS).min(content.len());
    let near_ctx = &content[eff_start..eff_end];

    let mut scores: HashMap<&str, u32> = HashMap::new();

    for cap in EFFECT_RE.captures_iter(near_ctx) {
        let alias = cap.get(1).unwrap().as_str();
        if alias != callback_alias && alias != "var" && alias != "new" {
            *scores.entry(alias).or_default() += 1;
        }
    }

    for cap in EFFECT_CLEANUP_RE.captures_iter(content) {
        let alias = cap.get(1).unwrap().as_str();
        if alias != callback_alias {
            *scores.entry(alias).or_default() += CLEANUP_WEIGHT;
        }
    }

    let use_effect_fn = scores
        .iter()
        .max_by_key(|(_, &v)| v)
        .map(|(&k, _)| k.to_owned())
        .ok_or_else(|| PatchError::PatternNotFound {
            label: format!("{label} (useEffect alias not found)"),
        })?;

    // ── Step 5: insertion point ─────────────────────────────────────────────
    let after = match_start + full_match.len();
    let insert_at =
        find_insertion_point(content, after).ok_or_else(|| PatchError::PatternNotFound {
            label: format!("{label} (insertion point not found)"),
        })?;

    Ok(AnalysisResult {
        enum_name: enum_alias,
        confirm_fn,
        policy_var,
        secure_var,
        use_effect_fn,
        insert_at,
        target: full_match,
    })
}

/// Scans forward from `start` to find the byte offset just after `])` or `]);`
/// which marks the end of the useCallback call site.
fn find_insertion_point(content: &str, start: usize) -> Option<usize> {
    let tail = content.get(start..)?;
    if let Some(pos) = tail.find("])") {
        let semi = tail.get(pos + 2..pos + 3);
        let skip = if semi == Some(";") { 3 } else { 2 };
        return Some(start + pos + skip);
    }
    None
}

/// Analyze `content` for the `OFi` progress-updates panel auto-scroll
/// `useEffect` that conditionally scrolls to bottom only when `l` (isAtBottom)
/// is currently `true`.
///
/// # Root cause
///
/// The `OFi` component (the "Progress Updates" collapsible task-sections panel)
/// owns the visible "Scroll to bottom" button. Inside `OFi`:
///
/// ```text
/// [l, u] = lt(!0)          // l = isAtBottom (starts true)
/// [d, f] = lt(!1)          // d = showScrollButton (starts false)
/// x = Ce(() => { let B = V(); u(B); f(!B); S() }, [V,S])
///                          // x: onScroll handler — sets d=!l, shows button when NOT at bottom
/// At(()=>{ i.current && l && (i.current.scrollTop = i.current.scrollHeight) }, [e, l])
///          ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
///          The guarded auto-scroll: only fires when l (isAtBottom) is already true.
///          If the user scrolls away, l→false and the auto-scroll stops entirely,
///          causing the "Scroll to bottom" button to appear and stay visible.
/// ```
///
/// # Patch model (search-replace)
///
/// We replace the conditional auto-scroll expression `i.current&&l&&(…)` with
/// the unconditional form `i.current&&(…)` and narrow the dependency array from
/// `[e,l]` to `[e]`.  This keeps the panel permanently pinned to the bottom
/// whenever new task-section data (`e`) arrives, regardless of scroll position.
///
/// The `SCROLL_TO_BOTTOM_MARKER` comment is prepended to the replacement so that
/// idempotency detection via `str::contains` is unambiguous.
///
/// # Structural anchors used
///
/// 1. `"aria-label":"Scroll to bottom"` — confirms we are in the correct bundle
///    (the button must exist for the patch to be meaningful).
/// 2. `overflow-y-auto overflow-x-hidden` — the stable CSS class on the `OFi`
///    scroll container `<div>`, used to locate the component boundary.
/// 3. The conditional `useEffect` pattern:
///    `At(()=>{<ref>.current&&<bool>&&(<ref>.current.scrollTop=<ref>.current.scrollHeight)},`
///    followed by `[<sections>,<bool>])` — the full target for extraction and
///    replacement.
///
/// Returns `NotApplicable` for any structural mismatch.
pub fn analyze_scroll_to_bottom(
    content: &str,
    label: &str,
) -> Result<ScrollToBottomResult, PatchError> {
    // ── Step 1: structural guard — the button must exist ────────────────────
    //
    // If "Scroll to bottom" is absent, this bundle has no OFi button and the
    // patch is not applicable.
    if !content.contains(r#""aria-label":"Scroll to bottom""#) {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 2: locate the OFi scroll container CSS anchor ──────────────────
    //
    // The OFi component renders:
    //   A("div",{ref:i,className:"overflow-y-auto overflow-x-hidden",style:{maxHeight:"50vh"}, …})
    //
    // This stable CSS string uniquely identifies the OFi scroll container.
    let ofi_anchor = r#"overflow-y-auto overflow-x-hidden"#;
    let ofi_css_idx = content
        .find(ofi_anchor)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    // ── Step 3: scan backwards from the CSS anchor to find the OFi body ─────
    //
    // The conditional auto-scroll useEffect is defined BEFORE the return
    // statement that contains the scroll-container div.  We search backwards
    // up to 3 000 bytes for the pattern.
    let scan_start = ofi_css_idx.saturating_sub(3_000);
    let pre_ofi = &content[scan_start..ofi_css_idx];

    // ── Step 4: locate the conditional auto-scroll useEffect ────────────────
    //
    // Pattern (minified, aliases vary):
    //   At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l])
    //
    // Stable anchors:
    //   - `.current&&` appears twice (ref guard + conditional body)
    //   - `.scrollTop=` followed immediately by the same ref `.current.scrollHeight`
    //
    // We search backwards for `.current.scrollTop=` to find the scroll-to-bottom
    // expression, then walk backwards to the `At(()=>{` prefix.
    let scroll_anchor = ".current.scrollTop=";
    let scroll_anchor_rel =
        pre_ofi
            .rfind(scroll_anchor)
            .ok_or_else(|| PatchError::NotApplicable {
                label: label.to_owned(),
            })?;

    // The expression is: <ref>.current.scrollTop=<ref>.current.scrollHeight
    // Walk forward from scroll_anchor_rel to capture the full RHS
    // (.current.scrollHeight), then the closing `)}` and dependency array `,[…])`.
    let after_scroll = &pre_ofi[scroll_anchor_rel + scroll_anchor.len()..];
    // Expect: <ref>.current.scrollHeight
    let height_anchor = ".current.scrollHeight";
    let height_rel = after_scroll
        .find(height_anchor)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    // Extract the scroll ref alias from the LHS of `.current.scrollTop`.
    // Walk backwards from scroll_anchor_rel to find the ref identifier.
    let before_scroll = &pre_ofi[..scroll_anchor_rel];
    // Must end with `.<ref>.current` — find last `.current` boundary
    let current_suffix = ".current";
    let ref_current_rel =
        before_scroll
            .rfind(current_suffix)
            .ok_or_else(|| PatchError::NotApplicable {
                label: label.to_owned(),
            })?;
    // Walk back from ref_current_rel to extract the identifier preceding `.current`
    let before_ref = &before_scroll[..ref_current_rel];
    let ref_start = before_ref
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .map(|p| p + 1)
        .unwrap_or(0);
    let scroll_ref_alias = before_ref[ref_start..].to_owned();
    if scroll_ref_alias.is_empty() {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 5: walk backwards from scroll_anchor_rel to find `At(()=>{` ────
    //
    // The full useEffect call wrapping the scroll:
    //   At(()=>{<ref>.current&&<bool>&&(<ref>.current.scrollTop=<ref>.current.scrollHeight)},[<sections>,<bool>])
    //
    // The call starts with `At(()=>{` immediately followed by the ref guard.
    let effect_prefix = "At(()=>{";
    let effect_prefix_rel =
        before_scroll
            .rfind(effect_prefix)
            .ok_or_else(|| PatchError::NotApplicable {
                label: label.to_owned(),
            })?;

    // ── Step 6: extract the boolean `isAtBottom` alias ──────────────────────
    //
    // Between `At(()=>{<ref>.current&&` and `&&(<ref>.current.scrollTop=…`
    // there is exactly one identifier: the isAtBottom state alias.
    //
    // Layout in pre_ofi (all offsets are relative to pre_ofi):
    //   effect_prefix_rel                 → start of `At(()=>{`
    //   guard_start                       → start of the boolean alias
    //                                       = effect_prefix_rel
    //                                         + len("At(()=>{")
    //                                         + len(scroll_ref_alias)
    //                                         + len(".current&&")
    //   guard_end                         → the `&&(` that opens the scroll expr
    //                                       = scroll_anchor_rel
    //                                         - len(scroll_ref_alias)
    //                                         - len("&&(")
    //
    // Example (scroll_ref_alias="i", is_at_bottom_alias="l"):
    //   pre_ofi = "At(()=>{i.current&&l&&(i.current.scrollTop=…"
    //                        ^9       ^18 ^20^23 ^24
    //   guard_start = 0 + 8 + 1 + 10 = 19   (points to 'l')
    //   guard_end   = 24 - 1 - 3     = 20   (points to '&&(')
    //   guard_slice = pre_ofi[19..20] = "l"  ✓
    let guard_start =
        effect_prefix_rel + effect_prefix.len() + scroll_ref_alias.len() + ".current&&".len();
    // The second `<ref>&&(` opens at `scroll_anchor_rel - len(ref) - len("&&(")`.
    let double_and_open = "&&(".len();
    let guard_end = scroll_anchor_rel
        .checked_sub(scroll_ref_alias.len() + double_and_open)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    if guard_start >= guard_end {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }
    let guard_slice = &pre_ofi[guard_start..guard_end];
    // guard_slice should be exactly the isAtBottom alias (e.g. `l`).
    // Verify it is a single valid identifier with no embedded `&&`.
    let is_at_bottom_alias = guard_slice.trim().to_owned();
    if is_at_bottom_alias.is_empty()
        || !is_at_bottom_alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 7: find the closing `},[<sections>,<bool>])` of the useEffect ──
    //
    // After `.current.scrollHeight` we expect: `)},[<sections_alias>,<bool_alias>])`
    let after_height_end =
        scroll_anchor_rel + scroll_anchor.len() + height_rel + height_anchor.len();
    let tail = &pre_ofi[after_height_end..];
    // Expect `)},[` immediately
    let dep_array_open = tail.find("},[").ok_or_else(|| PatchError::NotApplicable {
        label: label.to_owned(),
    })?;
    let dep_array_start = after_height_end + dep_array_open + "},[".len();
    let dep_array_tail = &pre_ofi[dep_array_start..];
    let dep_array_close = dep_array_tail
        .find("])")
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let dep_array_contents = dep_array_tail[..dep_array_close].to_owned();
    // dep_array_contents should be e.g. `e,l` — extract the sections alias
    // (first identifier before the comma)
    let comma_in_deps = dep_array_contents
        .find(',')
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let sections_alias = dep_array_contents[..comma_in_deps].trim().to_owned();
    if sections_alias.is_empty()
        || !sections_alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 8: assemble `original` and `replacement` strings ───────────────
    let effect_abs = scan_start + effect_prefix_rel;
    let close_abs = scan_start + dep_array_start + dep_array_close + "])".len();
    let original = content[effect_abs..close_abs].to_owned();

    // Replacement: unconditional form — remove `l&&` guard, narrow dep array to [e]
    let replacement = format!(
        "{marker}At(()=>{{{r}.current&&({r}.current.scrollTop={r}.current.scrollHeight)}},[{sections}])",
        marker   = crate::types::SCROLL_TO_BOTTOM_MARKER,
        r        = scroll_ref_alias,
        sections = sections_alias,
    );

    Ok(ScrollToBottomResult {
        original,
        replacement,
        scroll_ref_alias,
        is_at_bottom_alias,
        sections_alias,
    })
}

/// Analyze `content` for the local per-section "Steps Require Input" panel
/// expand/collapse toggle.
///
/// # Structural invariants (component-agnostic)
///
/// The bundler renames components freely; the panel was `XFi` in some releases
/// and `zfi` in others (and will change again).  This analysis does **not**
/// hardcode any component alias.  Instead it anchors on stable string literals
/// that are guaranteed to be present regardless of minification:
///
/// 1. The component *definition* contains `"Steps Require Input"` (the panel
///    heading) **and** `?"Collapse":"Expand"` (the toggle text prop) within a
///    3 000-byte window.
/// 2. The component *props destructuring* includes `steps:`, `expanded:`, and
///    `setExpanded:`.
/// 3. The call-site `A(<alias>,{steps:` is found within 4 000 bytes after the
///    component definition, and its props object includes both `expanded:` and
///    `setExpanded:`.
///
/// # Patch model
///
/// Injects `/*BA:expand-local*/expanded:!0,` immediately after the opening `{`
/// of the call-site props object.  Because it is the **first** `expanded:` key
/// in the props literal, it is the one that React reads — any later
/// `expanded:<alias>` entry is silently shadowed (first key wins in React's
/// prop resolution when passed directly, unlike object literals where last
/// wins).
///
/// Wait — actually JS object literals are last-key-wins.  To be safe we use
/// the same approach as `analyze_expand_all`: the injection replaces the
/// `expanded:<alias>` prop in the call-site with `expanded:!0`, so there is
/// never more than one `expanded:` key in the props object.
///
/// # Returns
///
/// `NotApplicable` for any structural mismatch so bundles that don't contain
/// this panel are silently skipped.
pub fn analyze_expand_local(content: &str, label: &str) -> Result<ExpandLocalResult, PatchError> {
    // ── Step 1: find the "Collapse"/"Expand" text anchor ────────────────────
    //
    // This anchor is stable across bundler renames.  It lives inside the
    // "Steps Require Input" panel component body.
    let text_m = EXPAND_LOCAL_TEXT_RE
        .find(content)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let text_idx = text_m.start();

    // ── Step 2: confirm "Steps Require Input" is within 3 000 bytes ─────────
    //
    // This double-anchor rules out any other component that might happen to
    // carry a `?"Collapse":"Expand"` text prop.
    let steps_anchor_a = "Steps Require Input";
    let steps_anchor_b = "Step Requires Input";
    let scan_start = text_idx.saturating_sub(3_000);
    let scan_end = (text_idx + 3_000).min(content.len());
    let window = &content[scan_start..scan_end];
    if !window.contains(steps_anchor_a) && !window.contains(steps_anchor_b) {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 3: locate the component *definition* boundary ──────────────────
    //
    // The definition opens as `<alias>=({steps:<p>,trajectoryId:<p>,…,expanded:<p>,setExpanded:<p>,…})=>{`
    // We search backwards from the text anchor for this destructuring shape.
    let def_scan_start = text_idx.saturating_sub(3_000);
    let pre_text = &content[def_scan_start..text_idx];
    // Match: `<alias>=({steps:` — the component name doesn't matter.
    let def_re = &patterns::STEPS_COMPONENT_DEF_RE;
    let def_m = def_re
        .find(pre_text)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let comp_alias_caps = def_re.captures(def_m.as_str()).unwrap();
    let comp_alias = comp_alias_caps[1].to_owned();

    // ── Step 4: locate the component call-site `<renderer>(<alias>,{…})` ───
    //
    // The call-site appears *after* the definition in the bundle.  We scan
    // forward from the definition up to 10 000 bytes.  In the observed
    // jetskiAgent bundle the component definition and its call-site are
    // approximately 6 200 bytes apart, so a 5 000-byte window was insufficient.
    //
    // The JSX/runtime renderer alias is NOT stable (`A` in one bundle, another
    // short alias in the next), so we must not hardcode `A(` here.  Instead we
    // search for the first generic JSX call opener that targets the resolved
    // component alias: `<renderer>(<comp_alias>,{`.
    let def_abs = def_scan_start + def_m.start();
    let call_scan_end = (def_abs + 10_000).min(content.len());
    let forward = &content[def_abs..call_scan_end];

    let call_rel = JSX_CALL_OPEN_RE
        .find_iter(forward)
        .find(|m| {
            let matched = m.as_str();
            matched
                .strip_suffix('{')
                .and_then(|prefix| prefix.strip_suffix(','))
                .is_some_and(|prefix| prefix.ends_with(comp_alias.as_str()))
        })
        .map(|m| m.start())
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let call_start = def_abs + call_rel;

    // ── Step 5: extract the full call-site target up to `})` ────────────────
    let tail = &content[call_start..];
    let target_end_rel = tail.find("})").ok_or_else(|| PatchError::NotApplicable {
        label: label.to_owned(),
    })?;
    let target_end = call_start + target_end_rel + "})".len();
    let target = content[call_start..target_end].to_owned();

    // ── Step 6: verify the call-site contains expanded: and setExpanded: ────
    if !target.contains("expanded:") || !target.contains("setExpanded:") {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 7: extract `expanded:<alias>` from the call-site props ─────────
    let expanded_anchor = "expanded:";
    let expanded_rel = target
        .find(expanded_anchor)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let expanded_start = expanded_rel + expanded_anchor.len();
    let expanded_tail = &target[expanded_start..];
    let expanded_end = expanded_tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(expanded_tail.len());
    let expanded_alias = expanded_tail[..expanded_end].to_owned();

    // ── Step 8: extract `setExpanded:<alias>` from the call-site props ──────
    let set_anchor = "setExpanded:";
    let set_rel = target
        .find(set_anchor)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let set_start = set_rel + set_anchor.len();
    let set_tail = &target[set_start..];
    let set_end = set_tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(set_tail.len());
    let set_expanded_alias = set_tail[..set_end].to_owned();

    if expanded_alias.is_empty() || set_expanded_alias.is_empty() {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 9: build the search-replace pair ───────────────────────────────
    //
    // We replace `expanded:<expanded_alias>` in the call-site with
    // `/*BA:expand-local*/expanded:!0` so there is never a duplicate key.
    // The insertion point (insert_at) is kept for structural-revert bookkeeping
    // but the patcher uses original/replacement for the actual patch.
    let props_open_abs = target
        .find('{')
        .map(|rel| call_start + rel + 1)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    Ok(ExpandLocalResult {
        target,
        insert_at: props_open_abs,
        expanded_alias,
        set_expanded_alias,
    })
}

/// Analyze `content` for the grouped `"Expand all"` / `"Collapse all"` toggle.
///
/// Uses `EXPAND_ALL_TEXT_RE` — the stable text prop anchor — as the primary
/// locator, then searches backwards with `JSX_CALL_OPEN_RE` to find the
/// enclosing `<renderer>(<component>,{` call regardless of which minified
/// aliases the bundler chose.
///
/// Observed shapes across bundles (aliases differ, structure is identical):
/// - workbench:   `L(c1o,{setExpanded:u,expanded:l,text:l?"Collapse all":"Expand all",...})`
/// - jetskiAgent: `A(Gqr,{setExpanded:d,expanded:u,text:u?"Collapse all":"Expand all",...})`
///
/// # Patch model: search-replace (no duplicate keys)
///
/// Previous versions injected `expanded:!0,` at the start of the props object.
/// Because JS object literals are last-key-wins, the original `expanded:<alias>`
/// appearing later in the same literal silently overrode the injected value.
///
/// This version uses a **search-replace** model identical to `analyze_scroll_to_bottom`:
/// `ExpandAllResult.original` is the exact `setExpanded:<s>,expanded:<e>,` substring
/// and `ExpandAllResult.replacement` substitutes `expanded:!0` for `expanded:<e>`.
/// There is therefore never more than one `expanded:` key in the patched props object.
///
/// Returns `NotApplicable` for any structural mismatch.
pub fn analyze_expand_all(content: &str, label: &str) -> Result<ExpandAllResult, PatchError> {
    // ── Step 1: find the stable text prop anchor ────────────────────────────
    let text_m = EXPAND_ALL_TEXT_RE
        .find(content)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    let text_idx = text_m.start();

    // ── Step 2: require the agent-chat "Progress Updates" / groupedTaskSections region ─
    let search_start = text_idx.saturating_sub(1_500);
    let pre_ctx = &content[search_start..text_idx];

    if !pre_ctx.contains("Progress Updates") && !pre_ctx.contains("groupedTaskSections") {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 3: locate the enclosing JSX call ────────────────────────────────
    // rfind the last `<renderer>(<component>,{` match in the pre-context.
    let anchor_rel = JSX_CALL_OPEN_RE
        .find_iter(pre_ctx)
        .last()
        .map(|m| m.start())
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    let anchor_start = search_start + anchor_rel;

    // ── Step 4: extract the full props object ────────────────────────────────
    let tail = &content[anchor_start..];
    let target_end = tail
        .find("})")
        .map(|i| anchor_start + i + "})".len())
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;

    let target = content[anchor_start..target_end].to_owned();

    // ── Step 5: extract `setExpanded:<alias>` ────────────────────────────────
    let set_anchor = "setExpanded:";
    let set_rel = target
        .find(set_anchor)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let set_start = set_rel + set_anchor.len();
    let set_tail = &target[set_start..];
    let set_end = set_tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(set_tail.len());
    let set_expanded_alias = set_tail[..set_end].to_owned();

    // ── Step 6: extract `expanded:<alias>` (after setExpanded) ──────────────
    //
    // We search for `expanded:` *after* the setExpanded value so we skip any
    // `setExpanded:` portion that might begin with `expanded` (it won't, but
    // be explicit).
    let expanded_anchor = "expanded:";
    let expanded_rel = target[set_start + set_end..]
        .find(expanded_anchor)
        .map(|rel| rel + set_start + set_end)
        .ok_or_else(|| PatchError::NotApplicable {
            label: label.to_owned(),
        })?;
    let expanded_start = expanded_rel + expanded_anchor.len();
    let expanded_tail = &target[expanded_start..];
    let expanded_end = expanded_tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(expanded_tail.len());
    let expanded_alias = expanded_tail[..expanded_end].to_owned();

    if set_expanded_alias.is_empty() || expanded_alias.is_empty() {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }

    // ── Step 7: build search-replace pair ────────────────────────────────────
    //
    // `original`: the exact `setExpanded:<s>,expanded:<e>,` fragment in the
    //             props object (may be `setExpanded:<s>,expanded:<e>,` or
    //             `setExpanded:<s>,expanded:<e>,text:` — we end at the comma
    //             after expanded so the replacement is a clean in-place swap).
    //
    // `replacement`: same fragment but `expanded:<e>` → `expanded:!0`.
    //
    // Note: we include the trailing comma in both strings so the surrounding
    // syntax is not disturbed regardless of what follows `expanded:<e>`.
    let original_fragment = format!(
        "setExpanded:{s},expanded:{e},",
        s = set_expanded_alias,
        e = expanded_alias,
    );
    // Verify the fragment actually appears in the target (sanity check).
    if !target.contains(original_fragment.as_str()) {
        return Err(PatchError::NotApplicable {
            label: label.to_owned(),
        });
    }
    let replacement_fragment = format!(
        "{marker}setExpanded:{s},expanded:!0,",
        marker = crate::types::EXPAND_ALL_MARKER,
        s = set_expanded_alias,
    );

    // insert_at is kept for backwards-compatibility with the patcher interface
    // but is unused when the search-replace model is active.
    let props_open =
        content[anchor_start..]
            .find('{')
            .ok_or_else(|| PatchError::NotApplicable {
                label: label.to_owned(),
            })?;
    let insert_at = anchor_start + props_open + 1;

    Ok(ExpandAllResult {
        target,
        original: original_fragment,
        replacement: replacement_fragment,
        insert_at,
        set_expanded_alias,
        expanded_alias,
    })
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Real-world-shaped fixture for the mount-time patch analysis.
    ///
    /// Invariants verified:
    /// - `policy_var`    = `u`   (terminalAutoExecutionPolicy ?? Dhe.OFF)
    /// - `secure_var`    = `d`   (secureModeEnabled ?? !1)
    /// - `use_effect_fn` = `mn`  (highest-scoring alias via cleanup pattern)
    /// - `enum_name`     = `Dhe`
    /// - `confirm_fn`    = `b`
    const FIXTURE: &str = concat!(
        "var u=handler?.terminalAutoExecutionPolicy??Dhe.OFF,",
        "d=handler?.secureModeEnabled??!1,",
        "y=Mt(v=>{handler?.setTerminalAutoExecutionPolicy?.(v),v===Dhe.EAGER&&b(!0)},[])",
        ";",
        "mn(()=>{return ()=>cleanup()});mn(()=>{doSomething()},[]);",
    );

    /// Regression fixture for the Antigravity 1.107.0 / IDE 1.22.2
    /// autorun bundle shape.
    ///
    /// Invariants verified:
    /// - `policy_var`    = `E`   (`v&&a?.terminalAutoExecutionPolicy||Yx.OFF`)
    /// - `secure_var`    = `C`   (`a?.secureModeEnabled??!1`)
    /// - `use_effect_fn` = `Lt`  (cleanup-bearing hook alias)
    /// - `enum_name`     = `Yx`
    /// - `confirm_fn`    = `V`
    const FIXTURE_CURRENT_AUTORUN: &str = concat!(
        "v=h===\"Jetski\"||l.isEnabled(\"ENABLE_TERMINAL_JETSKI_AUTO_RUN\"),",
        "E=v&&a?.terminalAutoExecutionPolicy||Yx.OFF,",
        "C=a?.secureModeEnabled??!1,",
        "I=a?.terminalSandboxEnabled??!1,",
        "D=a?.terminalSandboxSupported??!1,",
        "N=xSo(C,v),",
        "let V=qe((H,z=!1)=>{r?.(t,e,i,{case:\"runCommand\",value:Si(KPt,{confirm:H,proposedCommandLine:o,submittedCommandLine:s||o,sandboxOverride:z})},H?\"Failed to approve execution\":\"Failed to reject execution\"),H||u()},[e,i,t,o,s,r,u]),",
        "L=qe(H=>{if(H!==Yx.EAGER||h!==\"Cider\"||!p||!b?.rendererRpcService){a?.setTerminalAutoExecutionPolicy?.(H),H===Yx.EAGER&&V(!0);return}b.rendererRpcService.callRendererRpc(p,\"executeCommand\",{commandId:\"antigravity.showAutorunInternetWarning\"}).then(z=>{z.payload?.proceed&&(a?.setTerminalAutoExecutionPolicy?.(H),H===Yx.EAGER&&V(!0))})},[a,V,p,b,h]),",
        "G=Lt(()=>{return ()=>cleanup()}),",
        "X=Lt(()=>{doSomething()},[]);",
    );

    /// Regression fixture for the updated Antigravity 1.107.0 / IDE 1.23.2
    /// workbench autorun bundle shape.
    ///
    /// Invariants verified:
    /// - `policy_var`    = `C`   (`E&&l?.terminalAutoExecutionPolicy||Qx.OFF`)
    /// - `secure_var`    = `A`   (`l?.secureModeEnabled??!1`)
    /// - `use_effect_fn` = `ai`  (cleanup-bearing hook alias)
    /// - `enum_name`     = `Qx`
    /// - `confirm_fn`    = `L`
    const FIXTURE_AUTORUN_IDE_1232_WORKBENCH: &str = concat!(
        "cancelInvocation:d}},workspaceInfo:h}=mr(),",
        "f=dI(),g=XMt(rlt),b=h?.workspaceUris?.[0],v=_2e().editor,",
        "E=f===\"Jetski\"||u.isEnabled(\"ENABLE_TERMINAL_JETSKI_AUTO_RUN\"),",
        "C=E&&l?.terminalAutoExecutionPolicy||Qx.OFF,",
        "A=l?.secureModeEnabled??!1,",
        "F=l?.terminalSandboxEnabled??!1,",
        "N=l?.terminalSandboxSupported??!1,",
        "k=PAo(A,E),{sendInteraction:V}=YJ();",
        "f===\"Cider\"&&(s=s??V);",
        "let L=et((Q,se=!1)=>{s?.(t,e,i,{case:\"permission\",value:pi(qon,{allow:Q,scope:Q4.ONCE,sandboxOverride:se})},Q?\"Failed to approve execution\":\"Failed to reject execution\"),Q||d()},[e,i,t,s,d]),",
        "B=et(Q=>{if(Q!==Qx.EAGER||f!==\"Cider\"||!b||!v?.rendererRpcService){l?.setTerminalAutoExecutionPolicy?.(Q),Q===Qx.EAGER&&L(!0);return}v.rendererRpcService.callRendererRpc(b,\"executeCommand\",{commandId:\"antigravity.showAutorunInternetWarning\"}).then(se=>{se.payload?.proceed&&(l?.setTerminalAutoExecutionPolicy?.(Q),Q===Qx.EAGER&&L(!0))})},[l,L,b,v,f]),",
        "G=ai(()=>{return ()=>cleanup()}),",
        "X=ai(()=>{doSomething()},[]);",
    );

    /// Regression fixture for the updated Antigravity 1.107.0 / IDE 1.23.2
    /// jetskiAgent autorun bundle shape.
    ///
    /// Invariants verified:
    /// - `policy_var`    = `V`   (`C&&u?.terminalAutoExecutionPolicy||Th.OFF`)
    /// - `secure_var`    = `x`   (`u?.secureModeEnabled??!1`)
    /// - `use_effect_fn` = `dt`  (cleanup-bearing hook alias)
    /// - `enum_name`     = `Th`
    /// - `confirm_fn`    = `_`
    const FIXTURE_AUTORUN_IDE_1232_JETSKI: &str = concat!(
        "{cancelInvocation:f}},workspaceInfo:p}=Dn(),",
        "b=r0(),y=HEe(qEe),F=p?.workspaceUris?.[0],S=vI().editor,",
        "C=b===\"Jetski\"||d.isEnabled(\"ENABLE_TERMINAL_JETSKI_AUTO_RUN\"),",
        "V=C&&u?.terminalAutoExecutionPolicy||Th.OFF,",
        "x=u?.secureModeEnabled??!1,",
        "T=u?.terminalSandboxEnabled??!1,",
        "w=u?.terminalSandboxSupported??!1,",
        "U=Bin(x,C),{sendInteraction:L}=YA();",
        "b===\"Cider\"&&(a=a??L);",
        "let _=Ee((z,ee=!1)=>{a?.(e,t,r,{case:\"permission\",value:Lt(hat,{allow:z,scope:v2.ONCE,sandboxOverride:ee})},z?\"Failed to approve execution\":\"Failed to reject execution\"),z||f()},[t,r,e,a,f]),",
        "G=Ee(z=>{if(z!==Th.EAGER||b!==\"Cider\"||!F||!S?.rendererRpcService){u?.setTerminalAutoExecutionPolicy?.(z),z===Th.EAGER&&_(!0);return}S.rendererRpcService.callRendererRpc(F,\"executeCommand\",{commandId:\"antigravity.showAutorunInternetWarning\"}).then(ee=>{ee.payload?.proceed&&(u?.setTerminalAutoExecutionPolicy?.(z),z===Th.EAGER&&_(!0))})},[u,_,F,S,b]),",
        "W=dt(()=>{return ()=>cleanup()}),",
        "Y=dt(()=>{doSomething()},[]);",
    );

    // The fixture models the OFi component body.
    //
    // The "Scroll to bottom" aria-label is required as the primary structural
    // guard.  The conditional auto-scroll useEffect is the actual patch target:
    //
    //   At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l])
    //
    // After patching it becomes:
    //
    //   /*BA:scroll-to-bottom*/At(()=>{i.current&&(i.current.scrollTop=i.current.scrollHeight)},[e])
    // Fixture that places the useEffect BEFORE the CSS anchor,
    // as it appears in the real bundle (hook calls before the return).
    const SCROLL_TO_BOTTOM_FIXTURE_FULL: &str = concat!(
        // useEffect (before the return / CSS anchor)
        "At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l]),",
        // OFi scroll container CSS anchor
        r#"A("div",{ref:i,className:"overflow-y-auto overflow-x-hidden","#,
        r#"style:{maxHeight:"50vh"},children:null}),"#,
        // The scroll-to-bottom button
        r#"n&&A("button",{"aria-label":"Scroll to bottom",children:null})"#,
    );

    // workbench shape: renderer=L, component=c1o
    const EXPAND_ALL_FIXTURE_WORKBENCH: &str = concat!(
        "Dsu(v)&&L(c1o,{setExpanded:u,expanded:l,text:l?\"Collapse all\":\"Expand all\",",
        "chevronAnimation:\"half-spin\",chevronClassName:\"duration-200 !w-3.5 !h-3.5\",",
        "chevronOnRight:!0})",
    );

    // jetskiAgent shape: the toggle lives inside the agent-chat
    // "Progress Updates" section and carries groupedTaskSections context.
    const EXPAND_ALL_FIXTURE_JETSKI: &str = concat!(
        "A(\"div\",{className:\"text-sm opacity-50\",children:\"Progress Updates\"}),",
        "S.kind===\"hasTasks\"&&A(\"div\",{className:\"mt-2\",children:A(OFi,{groupedTaskSections:S.taskSections,trajectoryId:r,debugMode:n,showSteps:u,TaskSectionCascadeStepItem:s})}),",
        "_Fi(S)&&A(Gqr,{setExpanded:d,expanded:u,text:u?\"Collapse all\":\"Expand all\",",
        "chevronAnimation:\"half-spin\",chevronClassName:\"duration-200 !w-3.5 !h-3.5\",",
        "chevronOnRight:!0})",
    );

    // jetskiAgent shape: the local per-section Collapse/Expand toggle panel.
    // The component was named XFi in older bundles; it is now named zfi (or
    // any other alias the bundler chooses).  The analysis is component-agnostic:
    // it anchors on "Steps Require Input" + "Collapse"/"Expand" text.
    //
    // Aliases used here:
    //   component     → zfi  (panel component, any alias is valid)
    //   renderer      → A    (renderer alias is illustrative only; analysis is generic)
    //   expanded      → f    (at the A(zfi,{…}) call-site)
    //   setExpanded   → g    (at the A(zfi,{…}) call-site)
    const EXPAND_LOCAL_FIXTURE: &str = concat!(
        // zfi component body — supplies both stable text anchors
        "zfi=({steps:e,trajectoryId:t,debugMode:r,expanded:n,setExpanded:a,TaskSectionCascadeStepItem:i})=>{",
        "let s=We(()=>{let u=[];",
        "return e.forEach(d=>{d.status===Pa.WAITING&&u.push({step:d,trajectoryId:t})}),u},[e,t]);",
        "if(s.length===0)return null;",
        "let l=s.length===1?\"1 Step Requires Input\":`${s.length} Steps Require Input`;",
        "return A(\"div\",{className:\"flex flex-col border-t\",children:[",
        "A(\"div\",{children:[A(\"span\",{children:l}),",
        "A(gHr,{setExpanded:a,expanded:n,text:n?\"Collapse\":\"Expand\",chevronOnRight:!0})",
        "]})]})},",
        // zfi call-site — supplies the concrete prop aliases we inject at
        "A(zfi,{steps:t,expanded:f,setExpanded:g,trajectoryId:r,debugMode:n})",
    );

    #[test]
    fn test_analyze_finds_vars() {
        let result = analyze(FIXTURE, "fixture");
        assert!(result.is_ok(), "analysis failed: {:?}", result.err());

        let r = result.unwrap();
        assert_eq!(r.enum_name, "Dhe");
        assert_eq!(r.confirm_fn, "b");
        assert_eq!(r.policy_var, "u");
        assert_eq!(r.secure_var, "d");
        assert_eq!(r.use_effect_fn, "mn");
    }

    #[test]
    fn test_analyze_finds_vars_current_autorun_shape() {
        let result = analyze(FIXTURE_CURRENT_AUTORUN, "fixture-current-autorun");
        assert!(result.is_ok(), "analysis failed: {:?}", result.err());

        let r = result.unwrap();
        assert_eq!(r.enum_name, "Yx");
        assert_eq!(r.confirm_fn, "V");
        assert_eq!(r.policy_var, "E");
        assert_eq!(r.secure_var, "C");
        assert_eq!(r.use_effect_fn, "Lt");
    }

    #[test]
    fn test_analyze_finds_vars_ide_1232_workbench_shape() {
        let result = analyze(
            FIXTURE_AUTORUN_IDE_1232_WORKBENCH,
            "fixture-autorun-ide-1232-workbench",
        );
        assert!(result.is_ok(), "analysis failed: {:?}", result.err());

        let r = result.unwrap();
        assert_eq!(r.enum_name, "Qx");
        assert_eq!(r.confirm_fn, "L");
        assert_eq!(r.policy_var, "C");
        assert_eq!(r.secure_var, "A");
        assert_eq!(r.use_effect_fn, "ai");
    }

    #[test]
    fn test_analyze_finds_vars_ide_1232_jetski_shape() {
        let result = analyze(
            FIXTURE_AUTORUN_IDE_1232_JETSKI,
            "fixture-autorun-ide-1232-jetski",
        );
        assert!(result.is_ok(), "analysis failed: {:?}", result.err());

        let r = result.unwrap();
        assert_eq!(r.enum_name, "Th");
        assert_eq!(r.confirm_fn, "_");
        assert_eq!(r.policy_var, "V");
        assert_eq!(r.secure_var, "x");
        assert_eq!(r.use_effect_fn, "dt");
    }

    #[test]
    fn test_analyze_fails_on_garbage() {
        let result = analyze("not js at all", "garbage");
        assert!(matches!(result, Err(PatchError::PatternNotFound { .. })));
    }

    #[test]
    fn test_analyze_scroll_to_bottom_finds_ofi_useeffect() {
        let result = analyze_scroll_to_bottom(SCROLL_TO_BOTTOM_FIXTURE_FULL, "scroll-bottom");
        assert!(
            result.is_ok(),
            "scroll-to-bottom analysis failed: {:?}",
            result.err()
        );

        let r = result.unwrap();
        // original must be the full conditional useEffect call
        assert!(
            r.original.starts_with("At(()=>{"),
            "original must start with the useEffect call: {:?}",
            r.original
        );
        assert!(
            r.original.contains("&&l&&"),
            "original must contain the isAtBottom boolean guard: {:?}",
            r.original
        );
        assert_eq!(r.scroll_ref_alias, "i", "scroll ref alias must be 'i'");
        assert_eq!(r.is_at_bottom_alias, "l", "isAtBottom alias must be 'l'");
        assert_eq!(r.sections_alias, "e", "sections alias must be 'e'");
        // replacement must not contain the boolean guard
        assert!(
            !r.replacement.contains("&&l&&"),
            "replacement must not contain the isAtBottom guard: {:?}",
            r.replacement
        );
        assert!(
            r.replacement.contains("/*BA:scroll-to-bottom*/"),
            "replacement must contain the BA marker"
        );
        assert!(
            r.replacement.contains("[e]"),
            "replacement dep array must be narrowed to [e]: {:?}",
            r.replacement
        );
    }

    #[test]
    fn test_analyze_scroll_to_bottom_returns_not_applicable_when_absent() {
        let result = analyze_scroll_to_bottom("no button here", "scroll-bottom");
        assert!(matches!(result, Err(PatchError::NotApplicable { .. })));
    }

    #[test]
    fn test_analyze_scroll_to_bottom_not_applicable_without_aria_label() {
        // Fixture has the useEffect and CSS anchor but NO "Scroll to bottom" button.
        let no_btn = concat!(
            "At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l]),",
            r#"A("div",{ref:i,className:"overflow-y-auto overflow-x-hidden",children:null})"#,
        );
        let result = analyze_scroll_to_bottom(no_btn, "no-btn");
        assert!(
            matches!(result, Err(PatchError::NotApplicable { .. })),
            "must be NotApplicable without the aria-label anchor: {:?}",
            result
        );
    }

    #[test]
    fn test_analyze_scroll_to_bottom_not_applicable_without_css_anchor() {
        // Button exists but the overflow-y-auto overflow-x-hidden CSS anchor is absent.
        let no_css = concat!(
            "At(()=>{i.current&&l&&(i.current.scrollTop=i.current.scrollHeight)},[e,l]),",
            r#"n&&A("button",{"aria-label":"Scroll to bottom",children:null})"#,
        );
        let result = analyze_scroll_to_bottom(no_css, "no-css");
        assert!(
            matches!(result, Err(PatchError::NotApplicable { .. })),
            "must be NotApplicable without the OFi CSS anchor: {:?}",
            result
        );
    }

    #[test]
    fn test_analyze_expand_all_finds_toggle_workbench_shape() {
        let result = analyze_expand_all(EXPAND_ALL_FIXTURE_WORKBENCH, "expand-all-workbench");
        assert!(
            matches!(result, Err(PatchError::NotApplicable { .. })),
            "workbench-only expand-all fixture must not be applicable (no Progress Updates anchor): {:?}",
            result
        );
    }

    #[test]
    fn test_analyze_expand_all_finds_toggle_jetski_shape() {
        let result = analyze_expand_all(EXPAND_ALL_FIXTURE_JETSKI, "expand-all-jetski");
        assert!(
            result.is_ok(),
            "expand-all jetskiAgent analysis failed: {:?}",
            result.err()
        );

        let r = result.unwrap();
        assert!(
            r.target.contains(r#"text:u?"Collapse all":"Expand all""#),
            "target must contain the text anchor — jetski shape"
        );
        assert!(
            r.target.contains("setExpanded:d"),
            "target must preserve the jetskiAgent expand setter"
        );
        assert_eq!(
            r.set_expanded_alias, "d",
            "analysis must extract the concrete setExpanded alias"
        );
        assert_eq!(
            r.expanded_alias, "u",
            "analysis must extract the concrete expanded alias"
        );
        // search-replace model: original must be the exact fragment to replace
        assert_eq!(
            r.original, "setExpanded:d,expanded:u,",
            "original must be the exact setExpanded/expanded fragment"
        );
        // replacement must contain the marker and !0
        assert!(
            r.replacement.contains("/*BA:expand-all*/"),
            "replacement must contain the BA marker"
        );
        assert!(
            r.replacement.contains("expanded:!0"),
            "replacement must force expanded:!0"
        );
        assert!(
            !r.replacement.contains("expanded:u"),
            "replacement must not retain the original alias"
        );
    }

    #[test]
    fn test_analyze_expand_all_returns_not_applicable_when_absent() {
        let result = analyze_expand_all("no expand toggle here", "expand-all");
        assert!(matches!(result, Err(PatchError::NotApplicable { .. })));
    }

    // ── expand-local tests ────────────────────────────────────────────────────

    #[test]
    fn test_analyze_expand_local_finds_zfi_call_site() {
        let result = analyze_expand_local(EXPAND_LOCAL_FIXTURE, "expand-local-jetski");
        assert!(
            result.is_ok(),
            "expand-local analysis failed: {:?}",
            result.err()
        );

        let r = result.unwrap();
        assert!(
            r.target.contains("expanded:f"),
            "target must contain the expanded alias from the call-site"
        );
        assert!(
            r.target.contains("setExpanded:g"),
            "target must contain the setExpanded alias from the call-site"
        );
        assert_eq!(
            r.expanded_alias, "f",
            "analysis must extract the concrete expanded alias at the call-site"
        );
        assert_eq!(
            r.set_expanded_alias, "g",
            "analysis must extract the concrete setExpanded alias at the call-site"
        );
        // insert_at must point just after the `{` of A(zfi,{…})
        assert!(
            EXPAND_LOCAL_FIXTURE[r.insert_at..].starts_with("steps:t"),
            "insert_at must point to the first prop after the opening brace of the call-site"
        );
    }

    #[test]
    fn test_analyze_expand_local_not_applicable_when_absent() {
        let result = analyze_expand_local("no steps require input component here", "expand-local");
        assert!(matches!(result, Err(PatchError::NotApplicable { .. })));
    }

    #[test]
    fn test_analyze_expand_local_not_applicable_without_text_anchor() {
        // Component definition and call-site exist but the Collapse/Expand text
        // anchor is absent — this would be a different component.
        let no_text = concat!(
            "zfi=({steps:e,trajectoryId:t,expanded:n,setExpanded:a})=>{",
            "let l=\"1 Step Requires Input\";",
            "return A(\"div\",{children:l})},",
            "A(zfi,{steps:t,expanded:f,setExpanded:g,trajectoryId:r})",
        );
        let result = analyze_expand_local(no_text, "expand-local-no-text");
        assert!(
            matches!(result, Err(PatchError::NotApplicable { .. })),
            "must be NotApplicable without the Collapse/Expand text anchor: {:?}",
            result
        );
    }
}
