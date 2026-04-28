<div align="center">

# Autogravity

**Community-driven fixes and improvements for [Antigravity IDE](https://antigravity.dev)**

[![Open VSX](https://img.shields.io/open-vsx/v/ryancinsight/autogravity)](https://open-vsx.org/extension/ryancinsight/autogravity)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](LICENSE)
[![Antigravity](https://img.shields.io/badge/Antigravity-v1.107.0+-blue.svg)](https://antigravity.dev)
[![Sponsor](https://img.shields.io/badge/Sponsor-Support%20this%20project-ff69b4?logo=githubsponsors&logoColor=white)](https://github.com/ryancinsight/autogravity#support)

*Antigravity is great. We just make it a little better.*

</div>

---

## What is this?

Autogravity is a **pure-Rust VS Code extension** and **standalone CLI tool** that fixes known bugs and adds quality-of-life features to Antigravity IDE.

| Channel | What it does | Install |
|---------|-------------|---------|
| **Extension** | Auto-applies fixes on startup, status command, revert command | [Open VSX](https://open-vsx.org/extension/ryancinsight/autogravity) |
| **CLI** | Quick one-off patching via the compiled binary | `cargo run -p autogravity-cli -- apply` |
| **CLI (experimental)** | Scroll-to-bottom and expand-all helper patches | `cargo run -p autogravity-cli --features scroll-to-bottom,expand-all -- apply --scroll-to-bottom --expand-all` |

> [!NOTE]
> There is **no Node.js, no npm, no TypeScript** in this project. The entire implementation is Rust. The extension entry point is a single ~200-line static JavaScript shim (`extension.js`) whose only job is to boot a WASI binary and forward JSON messages — all logic lives in Rust.

---

## Architecture

```
autogravity/
├── Cargo.toml                ← Workspace root
├── Cargo.lock
├── .cargo/config.toml        ← cargo xtask alias
├── extension.js              ← ONLY JS file. Boots WASM worker, zero logic.
├── package.json              ← Extension manifest. No dependencies field.
├── static/
│   └── BA-background.png
└── crates/
    ├── patcher/              ← ag-patcher: core engine (analysis, patching, checksums)
    ├── cli/                  ← autogravity-cli: standalone binary (apply/check/revert)
    ├── vscode/               ← ag-vscode: wasm32-wasip1 worker (JSON-RPC over stdio)
    └── xtask/                ← xtask: build orchestrator (replaces build.mjs + npm scripts)
```

### Runtime data flow

```
VS Code Extension Host (Node/Electron)
  └── extension.js  [~200 lines, zero npm deps]
        └── spawn ag_vscode.wasm  via Node built-in WASI
              └── ag-patcher  [statically linked Rust]
                    ├── analysis/   structural regex on minified JS
                    ├── patcher/    patch / revert / check + backup
                    └── installer/  auto-discovery (CWD, PATH, Registry, defaults)
```

IPC: newline-delimited JSON over WASI stdio.
- `stdin`  → `{ id, method, params }`
- `stdout` ← `{ id, ok, result | error }`
- `stderr` → VS Code OutputChannel (human-readable logs)

---

## Install (Extension)

Search for **"Autogravity"** in the Extensions panel, or install from [Open VSX](https://open-vsx.org/extension/ryancinsight/autogravity).

Manual install:

```bash
antigravity --install-extension autogravity-0.7.0.vsix --force
```

On activation the extension will:
1. **Auto-apply the auto-run fix** (silent, no prompt)
2. Register status and revert commands

---

## Install (CLI)

Build the CLI binary and run it directly — no npm, no npx:

```powershell
# Run directly without a separate install step
cargo run -p autogravity-cli -- apply

# Or build first, then run the compiled binary
cargo xtask build-cli
.\target\release\autogravity.exe apply
```

```bash
# Linux / macOS — run directly
cargo run -p autogravity-cli -- apply

# Or build first
cargo xtask build-cli
./target/release/autogravity apply
```

Custom install path (if Antigravity is not in the default location):

```bash
cargo run -p autogravity-cli -- apply --path "D:\Antigravity"
```

---

## Features

### Auto-Run Fix

**The problem:** You set **Settings -> Agent -> Terminal Execution -> "Always Proceed"**, but Antigravity **still asks you to click "Run"** on every terminal command.

**Root cause:** The `run_command` step renderer has an `onChange` handler that auto-confirms when you switch the dropdown, but there's **no `useEffect`** that checks the saved policy at mount time.

```javascript
// What exists (only fires on dropdown CHANGE):
onChange = useCallback(_ => {
    setPolicy(_), _ === EAGER && confirm(true)
}, [])

// What's MISSING (should fire on mount):
useEffect(() => {
    if (policy === EAGER && !secureMode) confirm(true)
}, [])
```

**The fix:** The patcher adds the missing `useEffect`. It uses **structural regex matching** (not hardcoded variable names) so it works across Antigravity versions.

> For the full root cause analysis, pattern matching explanation, and example output, see **[FIXES.md](FIXES.md)**.

### Status Command (Extension)

`Ctrl+Shift+P` → **"Autogravity: Show Status"** — shows install root, version, and patch status per file.

### Revert Command (Extension)

`Ctrl+Shift+P` → **"Autogravity: Revert Auto-Run Fix"** — restores original files from `.ba-backup`.

---

## Patching

### Apply

Inject the auto-run fix into all target bundles. Creates `.ba-backup` files before touching anything.

**CLI:**
```powershell
# Auto-detect Antigravity install location
cargo run -p autogravity-cli -- apply

# Explicit install path
cargo run -p autogravity-cli -- apply --path "D:\Antigravity"
```

**Extension:** Patches are applied automatically on activation. No manual step required.

Expected output:
```
╔══════════════════════════════════════════════════╗
║  Antigravity "Always Proceed" Auto-Run Fix      ║
║  autogravity — Rust edition                     ║
╚══════════════════════════════════════════════════╝
[INFO] Install root: D:\Antigravity
[INFO] Version:      1.107.0 (IDE 1.19.6)

── autorun ──────────────────────────────────────────
  ✅ [workbench] Patched (+56 bytes)
  ✅ [jetskiAgent] Patched (+55 bytes)

✨ Done! Restart Antigravity.
💡 Run 'autogravity revert' to undo.
⚠️  Re-run after Antigravity updates.
```

If a file is already patched, apply is idempotent:
```
── autorun ──────────────────────────────────────────
  ⏭️  [workbench]   Already up to date
  ⏭️  [jetskiAgent] Already up to date
  ✨ Already up to date — no changes needed.
```

#### Experimental patches

Two additional helper patches are available behind Cargo feature flags for iterative testing. They are **off by default** and must be explicitly opted into at both compile time (feature flag) and runtime (CLI flag).

| Feature flag | CLI flag | What it does |
|---|---|---|
| `scroll-to-bottom` | `--scroll-to-bottom` | Injects a `queueMicrotask` into the "Scroll to bottom" button handler that keeps the chat pinned to the end of the stream |
| `expand-all` | `--expand-all` | Injects a `queueMicrotask` into the "Expand all" / "Collapse all" progress toggle so hidden sections open automatically |

Enable one or both by passing `--features` to `cargo run`:

```powershell
# scroll-to-bottom only
cargo run -p autogravity-cli --features scroll-to-bottom -- apply --scroll-to-bottom

# expand-all only
cargo run -p autogravity-cli --features expand-all -- apply --expand-all

# both together
cargo run -p autogravity-cli --features scroll-to-bottom,expand-all -- apply --scroll-to-bottom --expand-all

# with an explicit install path
cargo run -p autogravity-cli --features scroll-to-bottom,expand-all -- apply --scroll-to-bottom --expand-all --path "D:\Antigravity"
```

Expected output with both flags active:
```
── autorun ──────────────────────────────────────────
  ✅ [workbench]   Patched (+56 bytes)
  ✅ [jetskiAgent] Patched (+55 bytes)
── scroll-to-bottom ─────────────────────────────────
  ✅ [workbench:scroll-to-bottom] Patched (+189 bytes)
  ➖ [jetskiAgent:scroll-to-bottom] Not applicable for this bundle
── expand-all ───────────────────────────────────────
  ✅ [workbench:expand-all] Patched (+247 bytes)
  ➖ [jetskiAgent:expand-all] Not applicable for this bundle

✨ Done! Restart Antigravity.
```

> [!NOTE]
> `➖ Not applicable` is not an error. Some bundles simply do not contain the structural anchor for a given helper patch (e.g. `jetskiAgent.js` has no "Scroll to bottom" button).

---

### Check

Inspect patch status without modifying any files.

**CLI:**
```powershell
# Autorun patch only (default)
cargo run -p autogravity-cli -- check

# Include experimental patch status
cargo run -p autogravity-cli --features scroll-to-bottom,expand-all -- check --scroll-to-bottom --expand-all

# With explicit path
cargo run -p autogravity-cli -- check --path "D:\Antigravity"
```

**Extension:** `Ctrl+Shift+P` → **"Autogravity: Show Status"**

Status icons:

| Icon | Meaning |
|------|---------|
| ✅ | Patch is applied — up to date |
| ⬜ | Pattern found, patch NOT applied — ready to apply |
| ⚠️ | Pattern not found — may be incompatible with this version |
| ➖ | Not applicable — bundle does not contain this patch's anchor |

Example output:
```
── autorun ──────────────────────────────────────────
  ✅ [workbench]   up to date
  ⬜ [jetskiAgent] NOT PATCHED — ready to apply
── scroll-to-bottom ─────────────────────────────────
  ✅ [workbench:scroll-to-bottom]   up to date
  ➖ [jetskiAgent:scroll-to-bottom] not applicable (bundle has no anchor for this patch)

💡 Run 'autogravity apply' to apply missing patches.
```

---

### Revert

Restore all target files from their `.ba-backup` originals. Safe to run at any time; if no backup exists the file is skipped.

**CLI:**
```powershell
# Autorun patch only (default)
cargo run -p autogravity-cli -- revert

# Include experimental patches
cargo run -p autogravity-cli --features scroll-to-bottom,expand-all -- revert --scroll-to-bottom --expand-all

# With explicit path
cargo run -p autogravity-cli -- revert --path "D:\Antigravity"
```

**Extension:** `Ctrl+Shift+P` → **"Autogravity: Revert Auto-Run Fix"**

Expected output:
```
── autorun ──────────────────────────────────────────
  ✅ [workbench]   Restored
  ✅ [jetskiAgent] Restored

✨ Restored! Restart Antigravity.
```

If no backup is present (patch was never applied, or backup was already cleaned up):
```
  ⏭️  No backup at 'workbench.desktop.main.js.ba-backup', skipping
```

> [!TIP]
> Always revert before updating Antigravity. After the update finishes, run `apply` again to re-patch the new bundles.

---

## Commands

| Command | Description |
|---------|-------------|
| `Autogravity: Show Status` | Show extension and fix status (equivalent to `cargo run -p autogravity-cli -- check`) |
| `Autogravity: Revert Auto-Run Fix` | Restore original files from backup (equivalent to `cargo run -p autogravity-cli -- revert`) |

---

## Safety

- **Automatic backups** — original files saved as `.ba-backup` before patching
- **One-command revert** — `cargo run -p autogravity-cli -- revert` or extension command
- **Non-destructive** — patches only add code, never remove existing logic
- **Version-resilient** — structural regex matching, not hardcoded variable names
- **Atomic writes** — all file operations use tmp-rename for crash safety
- **Checksum sync** — `product.json` SHA-256 updated after patch to suppress integrity warnings

---

## Compatibility

| Antigravity Version | Status |
|---------------------|--------|
| 1.107.0 | Tested |
| Other versions | Should work (dynamic pattern matching) |

---

## Development

**Prerequisites:** Rust stable toolchain with `wasm32-wasip1` target.

```powershell
rustup target add wasm32-wasip1
```

**Build commands** (all pure Rust, run from the repo root):

```powershell
# Build WASM worker → dist/ag_vscode.wasm
cargo xtask build

# Release-optimised WASM (smaller binary)
cargo xtask build --release

# Build standalone CLI binary
cargo xtask build-cli

# Run all workspace tests
cargo xtask test

# Produce out/autogravity.vsix (no vsce required)
cargo xtask package

# Remove dist/ and out/
cargo xtask clean
```

The `package.json` `scripts` field mirrors these for editor tooling convenience:

```powershell
# These all delegate to cargo xtask — no npm install required
npm run build
npm run build:release
npm run package
npm run test
```

---

## Contributing

Found another Antigravity bug? Have a fix? PRs are welcome.

### Adding a new fix

All patch logic lives in the Rust `ag-patcher` crate — there is no JS patch layer.

1. Add structural regex patterns to `crates/patcher/src/analysis/patterns.rs`
2. Implement `patch_file` / `revert_file` / `check_file` variants in `crates/patcher/src/patcher/`
3. Expose via `autogravity` subcommand in `crates/cli/src/main.rs`
4. Add method dispatch in `crates/vscode/src/main.rs` for extension use
5. Use structural pattern matching, not hardcoded variable names
6. Write property tests first — see existing tests in `patcher/src/patcher/mod.rs`

### Why Rust + WASM instead of N-API?

| Concern | N-API (.node binding) | WASM (ag_vscode.wasm) |
|---------|----------------------|----------------------|
| Build toolchain | `napi-build` + Node headers | `cargo build --target wasm32-wasip1` |
| Runtime requirement | Node.js FFI host | Node ≥ 22 built-in WASI (no deps) |
| Cross-platform | Separate `.node` per platform | Single `.wasm` runs everywhere |
| npm publish | Required (binary package) | Not required |
| Sandbox | Full OS access via FFI | WASI capability model |
| File access | Unrestricted | Explicit preopens only |

---

## Disclaimer

> [!WARNING]
> This project is not affiliated with Google or the Antigravity team. These are community patches and improvements. If Antigravity updates and the patches break, simply revert and re-apply (or wait for an updated patch).

**Always report bugs officially** at [antigravity.google/support](https://antigravity.google/support) — community patches are temporary solutions, not replacements for official fixes.

---

## License

[AGPL-3.0-or-later](LICENSE)