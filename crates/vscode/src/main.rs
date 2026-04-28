//! ag-vscode — WASI extension worker for autogravity.
//!
//! # Protocol
//!
//! The VS Code extension JS shim boots this binary as a WASM process via the
//! VS Code-bundled `@vscode/wasm-wasi` runtime. Communication is newline-delimited
//! JSON over WASI stdio:
//!
//! - **stdin**  : one `Request` JSON object per line
//! - **stdout** : one `Response` JSON object per line (always, even on error)
//! - **stderr** : human-readable log/trace output (written to VS Code OutputChannel)
//!
//! # Request / Response shape
//!
//! ```json
//! // Request
//! { "id": 1, "method": "auto_apply", "params": { "base_path": "/path/to/ag" } }
//! { "id": 2, "method": "revert_all", "params": { "base_path": "/path/to/ag" } }
//! { "id": 3, "method": "check_all",  "params": { "base_path": "/path/to/ag" } }
//! { "id": 4, "method": "find_path",  "params": {} }
//! { "id": 5, "method": "get_version","params": { "base_path": "/path/to/ag" } }
//! { "id": 6, "method": "shutdown",   "params": {} }
//!
//! // Success response
//! { "id": 1, "ok": true, "result": [ ... ] }
//!
//! // Error response
//! { "id": 1, "ok": false, "error": "human-readable message" }
//! ```
//!
//! # Architectural invariants
//!
//! - One request in → one response out, always.  The JS shim must never
//!   issue a second request before receiving the response (single-threaded WASI).
//! - `shutdown` causes a clean `process::exit(0)`.
//! - Any malformed line produces an error response with `id: null`.
//! - stderr output is UTF-8 and line-buffered for OutputChannel consumption.

use std::io::{self, BufRead, Write};

use std::process;

use ag_patcher::{
    auto_apply, check_all, find_antigravity_path, get_version, resolve_explicit_path, revert_all,
    PatchError, PatchResult, PatchStatus,
};
use serde::Deserialize;
use serde_json::{json, Value};

// ── Wire types ────────────────────────────────────────────────────────────────

/// Inbound request from the JS shim.
#[derive(Debug, Deserialize)]
struct Request {
    /// Caller-supplied correlation id; echoed back verbatim in the response.
    id: Value,
    /// Method name (see protocol doc above).
    method: String,
    /// Method-specific parameters object (may be `{}`).
    #[serde(default)]
    params: Value,
}

// ── Entry point ───────────────────────────────────────────────────────────────

fn main() {
    // Initialise stderr logging — VS Code OutputChannel reads from stderr.
    init_log();

    let stdin = io::stdin().lock();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    log::info!("ag-vscode worker started (WASI)");

    for line in stdin.lines() {
        let line = match line {
            Ok(l) if l.trim().is_empty() => continue,
            Ok(l) => l,
            Err(e) => {
                write_response(
                    &mut out,
                    &json!(null),
                    Err(format!("stdin read error: {e}")),
                );
                break;
            }
        };

        let request: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                write_response(
                    &mut out,
                    &json!(null),
                    Err(format!("malformed request JSON: {e}")),
                );
                continue;
            }
        };

        let id = request.id.clone();
        log::debug!("← request id={} method={}", id, request.method);

        let result = dispatch(request);
        write_response(&mut out, &id, result);
    }

    log::info!("ag-vscode worker: stdin closed, exiting");
    process::exit(0);
}

// ── Dispatcher ────────────────────────────────────────────────────────────────

/// Route a parsed [`Request`] to the appropriate `ag-patcher` function and
/// return a serialisable [`Value`] or a human-readable error string.
fn dispatch(req: Request) -> Result<Value, String> {
    match req.method.as_str() {
        "find_path" => {
            let path = find_antigravity_path().map_err(|e| e.to_string())?;
            Ok(json!({ "path": path.display().to_string() }))
        }

        "get_version" => {
            let base = extract_base_path(&req.params)?;
            Ok(json!({ "version": get_version(&base) }))
        }

        "auto_apply" => {
            let base = extract_base_path(&req.params)?;
            let results = auto_apply(&base);
            Ok(json!(results
                .into_iter()
                .map(serialize_result)
                .collect::<Vec<_>>()))
        }

        "revert_all" => {
            let base = extract_base_path(&req.params)?;
            let results = revert_all(&base);
            Ok(json!(results
                .into_iter()
                .map(serialize_result)
                .collect::<Vec<_>>()))
        }

        "check_all" => {
            let base = extract_base_path(&req.params)?;
            let results = check_all(&base);
            Ok(json!(results
                .into_iter()
                .map(serialize_result)
                .collect::<Vec<_>>()))
        }

        "shutdown" => {
            log::info!("shutdown requested");
            process::exit(0);
        }

        other => Err(format!("unknown method: {other}")),
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Extract and validate the `base_path` string from a params object, then
/// resolve it to a `PathBuf` using either the patcher's explicit-path resolver
/// (when provided) or the auto-discovery chain.
fn extract_base_path(params: &Value) -> Result<std::path::PathBuf, String> {
    match params.get("base_path").and_then(Value::as_str) {
        Some(p) if !p.is_empty() => resolve_explicit_path(p).map_err(|e| e.to_string()),
        _ => find_antigravity_path().map_err(|e| e.to_string()),
    }
}

/// Serialise a `Result<PatchResult, PatchError>` into a JSON object matching
/// the `JsPatchResult` shape the JS shim expects:
///
/// ```json
/// {
///   "label": "workbench",
///   "path": "/path/to/workbench.desktop.main.js",
///   "status": "patched",          // "patched" | "already-patched" | "reverted"
///                                  // | "check-patched" | "check-unpatched" | "error"
///   "bytes_added": 62,             // present only for "patched"
///   "message": "human-readable",
///   "error": null                  // present only for "error"
/// }
/// ```
fn serialize_result(r: Result<PatchResult, PatchError>) -> Value {
    match r {
        Ok(pr) => {
            let (status, bytes_added, message) = format_ok_result(&pr);
            json!({
                "label":       pr.label,
                "path":        pr.path,
                "status":      status,
                "bytes_added": bytes_added,
                "message":     message,
                "error":       Value::Null,
            })
        }
        Err(e) => {
            let msg = e.to_string();
            log::warn!("patch error: {msg}");
            json!({
                "label":       "",
                "path":        "",
                "status":      "error",
                "bytes_added": Value::Null,
                "message":     format!("error: {msg}"),
                "error":       msg,
            })
        }
    }
}

/// Destructure a successful [`PatchResult`] into `(status_str, bytes_added, message)`.
fn format_ok_result(pr: &PatchResult) -> (&'static str, Value, String) {
    match &pr.status {
        PatchStatus::Patched { bytes_added } => (
            "patched",
            json!(bytes_added),
            format!("[{}] patched successfully (+{bytes_added} bytes)", pr.label),
        ),
        PatchStatus::AlreadyPatched => (
            "already-patched",
            Value::Null,
            format!("[{}] already up to date — no changes needed", pr.label),
        ),
        PatchStatus::Reverted => (
            "reverted",
            Value::Null,
            format!("[{}] restored from backup", pr.label),
        ),
        PatchStatus::NotApplicable => (
            "not-applicable",
            Value::Null,
            format!(
                "[{}] scroll-fix not applicable to this bundle — skipped",
                pr.label
            ),
        ),
        PatchStatus::CheckResult { patched, patchable } => {
            let (status, msg) = if *patched {
                ("check-patched", format!("[{}] up to date ✓", pr.label))
            } else if *patchable {
                (
                    "check-unpatched",
                    format!("[{}] not patched — ready to apply", pr.label),
                )
            } else {
                (
                    "check-unpatched",
                    format!("[{}] not patched — may be incompatible", pr.label),
                )
            };
            (status, Value::Null, msg)
        }
    }
}

/// Write a single newline-delimited JSON response to `out`.
///
/// # Invariant
///
/// One response is written for every request, unconditionally.  The flush
/// call ensures the JS shim receives the line immediately.
fn write_response(out: &mut impl Write, id: &Value, result: Result<Value, String>) {
    let envelope = match result {
        Ok(payload) => {
            log::debug!("→ response id={id} ok=true");
            json!({ "id": id, "ok": true, "result": payload })
        }
        Err(msg) => {
            log::warn!("→ response id={id} ok=false error={msg}");
            json!({ "id": id, "ok": false, "error": msg })
        }
    };

    let mut line = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"id":null,"ok":false,"error":"serialise error: {e}"}}"#));
    line.push('\n');

    // Write and flush are best-effort: if stdout is broken the process should
    // terminate on the next stdin read anyway.
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

// ── Logging ───────────────────────────────────────────────────────────────────

/// Initialise the `log` façade to write structured lines to **stderr**.
///
/// Under WASI stderr is the only side-channel available (stdout is reserved
/// for the JSON response stream).  VS Code's WASM-WASI host surfaces stderr
/// as a string stream that the JS shim can redirect to an OutputChannel.
fn init_log() {
    // WASI does not support `RUST_LOG` env reads in all runtimes, but
    // `env_logger` falls back gracefully — default filter is `info`.
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Stderr)
        .try_init();
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ── serialize_result ──────────────────────────────────────────────────────

    #[test]
    fn serialize_patched_result_contains_bytes_added() {
        let pr = PatchResult::new(
            "workbench",
            "/some/path.js",
            PatchStatus::Patched { bytes_added: 62 },
        );
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "patched");
        assert_eq!(v["bytes_added"], 62);
        assert_eq!(v["label"], "workbench");
        assert_eq!(v["error"], Value::Null);
        assert!(v["message"].as_str().unwrap().contains("+62 bytes"));
    }

    #[test]
    fn serialize_already_patched_result_has_null_bytes() {
        let pr = PatchResult::new("jetskiAgent", "/other/main.js", PatchStatus::AlreadyPatched);
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "already-patched");
        assert_eq!(v["bytes_added"], Value::Null);
        assert_eq!(v["error"], Value::Null);
    }

    #[test]
    fn serialize_reverted_result() {
        let pr = PatchResult::new("workbench", "/path.js", PatchStatus::Reverted);
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "reverted");
        assert_eq!(v["bytes_added"], Value::Null);
        assert_eq!(v["error"], Value::Null);
        assert!(v["message"]
            .as_str()
            .unwrap()
            .contains("restored from backup"));
    }

    #[test]
    fn serialize_check_patched_result() {
        let pr = PatchResult::new(
            "workbench",
            "/path.js",
            PatchStatus::CheckResult {
                patched: true,
                patchable: true,
            },
        );
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "check-patched");
        assert!(v["message"].as_str().unwrap().contains("up to date"));
    }

    #[test]
    fn serialize_check_unpatched_patchable_result() {
        let pr = PatchResult::new(
            "workbench",
            "/path.js",
            PatchStatus::CheckResult {
                patched: false,
                patchable: true,
            },
        );
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "check-unpatched");
        assert!(v["message"].as_str().unwrap().contains("ready to apply"));
    }

    #[test]
    fn serialize_check_unpatched_incompatible_result() {
        let pr = PatchResult::new(
            "workbench",
            "/path.js",
            PatchStatus::CheckResult {
                patched: false,
                patchable: false,
            },
        );
        let v = serialize_result(Ok(pr));
        assert_eq!(v["status"], "check-unpatched");
        assert!(v["message"].as_str().unwrap().contains("incompatible"));
    }

    #[test]
    fn serialize_error_result_has_error_field() {
        let err = PatchError::PatternNotFound {
            label: "workbench".to_owned(),
        };
        let v = serialize_result(Err(err));
        assert_eq!(v["status"], "error");
        assert!(v["error"].as_str().is_some());
        assert!(v["message"].as_str().unwrap().starts_with("error:"));
    }

    // ── write_response ────────────────────────────────────────────────────────

    #[test]
    fn write_response_ok_is_newline_terminated_valid_json() {
        let mut buf: Vec<u8> = Vec::new();
        write_response(&mut buf, &json!(42), Ok(json!({ "path": "/ag" })));
        let s = String::from_utf8(buf).unwrap();
        assert!(s.ends_with('\n'));
        let v: Value = serde_json::from_str(s.trim()).unwrap();
        assert_eq!(v["id"], 42);
        assert_eq!(v["ok"], true);
        assert_eq!(v["result"]["path"], "/ag");
    }

    #[test]
    fn write_response_error_is_newline_terminated_valid_json() {
        let mut buf: Vec<u8> = Vec::new();
        write_response(
            &mut buf,
            &json!("req-1"),
            Err("something went wrong".into()),
        );
        let s = String::from_utf8(buf).unwrap();
        assert!(s.ends_with('\n'));
        let v: Value = serde_json::from_str(s.trim()).unwrap();
        assert_eq!(v["id"], "req-1");
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"], "something went wrong");
    }

    #[test]
    fn write_response_null_id_on_malformed_request() {
        let mut buf: Vec<u8> = Vec::new();
        write_response(
            &mut buf,
            &json!(null),
            Err("malformed request JSON: ...".into()),
        );
        let v: Value = serde_json::from_str(String::from_utf8(buf).unwrap().trim()).unwrap();
        assert_eq!(v["id"], Value::Null);
        assert_eq!(v["ok"], false);
    }

    // ── format_ok_result ──────────────────────────────────────────────────────

    #[test]
    fn format_ok_result_patched_bytes_matches() {
        let pr = PatchResult::new(
            "workbench",
            "/p.js",
            PatchStatus::Patched { bytes_added: 128 },
        );
        let (status, bytes, msg) = format_ok_result(&pr);
        assert_eq!(status, "patched");
        assert_eq!(bytes, json!(128usize));
        assert!(msg.contains("+128 bytes"));
    }

    #[test]
    fn format_ok_result_reverted_null_bytes() {
        let pr = PatchResult::new("workbench", "/p.js", PatchStatus::Reverted);
        let (status, bytes, _msg) = format_ok_result(&pr);
        assert_eq!(status, "reverted");
        assert_eq!(bytes, Value::Null);
    }

    /// # Invariant: NotApplicable serialises as "not-applicable" with null bytes_added.
    ///
    /// The JS shim must never treat a scroll-fix not-applicable result as an error.
    /// Verifies that `serialize_result` and `format_ok_result` produce the correct
    /// wire shape for bundles where the scroll-fix anchor is absent (e.g. `jetskiAgent`).
    #[test]
    fn serialize_not_applicable_result_has_correct_status() {
        let pr = PatchResult::new(
            "jetskiAgent",
            "/path/to/main.js",
            PatchStatus::NotApplicable,
        );
        let v = serialize_result(Ok(pr));
        assert_eq!(
            v["status"], "not-applicable",
            "status must be 'not-applicable'; got: {}",
            v["status"]
        );
        assert_eq!(
            v["bytes_added"],
            Value::Null,
            "bytes_added must be null for not-applicable"
        );
        assert_eq!(
            v["error"],
            Value::Null,
            "error must be null — not-applicable is not an error"
        );
        assert!(
            v["message"]
                .as_str()
                .unwrap_or("")
                .contains("not applicable"),
            "message must mention 'not applicable'; got: {}",
            v["message"]
        );
    }

    /// # Invariant: format_ok_result returns ("not-applicable", Null, …) for NotApplicable.
    #[test]
    fn format_ok_result_not_applicable_returns_correct_tuple() {
        let pr = PatchResult::new(
            "jetskiAgent",
            "/path/to/main.js",
            PatchStatus::NotApplicable,
        );
        let (status, bytes, msg) = format_ok_result(&pr);
        assert_eq!(status, "not-applicable");
        assert_eq!(bytes, Value::Null);
        assert!(
            msg.contains("not applicable"),
            "message must describe not-applicable; got: {msg:?}"
        );
    }
}
