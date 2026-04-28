/**
 * autogravity — VS Code extension entry point.
 *
 * This is the ONLY JavaScript file in the project. It contains no business
 * logic — all patch engine logic lives in dist/ag_vscode.wasm (Rust/WASI).
 *
 * Architecture:
 *   extension.js  (this file, ~80 lines, zero deps)
 *       └── dist/ag_vscode.wasm  (Rust ag-vscode crate, wasm32-wasip1)
 *               └── ag-patcher  (Rust core engine, statically linked)
 *
 * IPC protocol: newline-delimited JSON over WASI stdio.
 *   stdin  → { id, method, params }
 *   stdout ← { id, ok, result | error }
 *   stderr → VS Code OutputChannel (human-readable logs)
 *
 * @module extension
 */

"use strict";

const vscode = require("vscode");
const path = require("path");
const { spawn } = require("child_process");

// ── WASI runner ───────────────────────────────────────────────────────────────

/** @type {import("child_process").ChildProcess | null} */
let worker = null;
let nextId = 1;
/** @type {Map<number, { resolve: Function, reject: Function }>} */
const pending = new Map();
let stderrBuf = "";

/**
 * Lazily start the WASM worker process using the Node.js-bundled WASI runner.
 * The worker is a persistent process; requests are pipelined over stdio.
 *
 * spawn() is always called with stdio:["pipe","pipe","pipe"], so stdout/stderr/stdin
 * are guaranteed non-null. The casts via @type {any} below communicate this
 * invariant to the TypeScript checker without nested JSDoc syntax.
 *
 * @param {vscode.OutputChannel} output
 * @returns {object}
 */
function getWorker(output) {
  if (worker && !worker.killed) return worker;

  const wasmPath = path.join(__dirname, "dist", "ag_vscode.wasm");

  // Node ≥ 22 ships `--experimental-wasi-unstable-preview1` built-in.
  // Antigravity IDE bundles Electron which includes a recent Node.
  worker = spawn(
    process.execPath,
    [
      "--experimental-wasi-unstable-preview1",
      "--no-warnings",
      "-e",
      `
const { WASI } = require("wasi");
const fs = require("fs");
const wasi = new WASI({ version: "preview1", args: [], env: process.env,
  preopens: Object.fromEntries(
    ["C:\\\\", "D:\\\\", "E:\\\\", "/"].filter(p => { try { fs.statSync(p); return true; } catch { return false; } })
    .map(p => [p, p])
  )
});
const buf = fs.readFileSync(${JSON.stringify(wasmPath)});
WebAssembly.compile(buf).then(mod => {
  const inst = new WebAssembly.Instance(mod, wasi.getImportObject());
  wasi.start(inst);
});
`,
    ],
    { stdio: ["pipe", "pipe", "pipe"] },
  );

  // stdout, stderr, and stdin are always non-null when stdio is ["pipe","pipe","pipe"].
  // We cast through /** @type {any} */ to satisfy @ts-check without lying about the type.
  const stdout = /** @type {import("stream").Readable} */ (
    /** @type {any} */ (worker.stdout)
  );
  const stderr = /** @type {import("stream").Readable} */ (
    /** @type {any} */ (worker.stderr)
  );
  const stdin = /** @type {import("stream").Writable} */ (
    /** @type {any} */ (worker.stdin)
  );

  let outBuf = "";
  stdout.on("data", (/** @type {Buffer} */ chunk) => {
    outBuf += chunk.toString("utf8");
    let nl;
    while ((nl = outBuf.indexOf("\n")) !== -1) {
      const line = outBuf.slice(0, nl).trim();
      outBuf = outBuf.slice(nl + 1);
      if (!line) continue;
      try {
        const msg = JSON.parse(line);
        const p = pending.get(msg.id);
        if (p) {
          pending.delete(msg.id);
          msg.ok ? p.resolve(msg.result) : p.reject(new Error(msg.error));
        }
      } catch (_e) {
        output.appendLine(`[worker] bad JSON: ${line}`);
      }
    }
  });

  stderr.on("data", (/** @type {Buffer} */ chunk) => {
    stderrBuf += chunk.toString("utf8");
    let nl;
    while ((nl = stderrBuf.indexOf("\n")) !== -1) {
      output.appendLine(`[ag] ${stderrBuf.slice(0, nl).trim()}`);
      stderrBuf = stderrBuf.slice(nl + 1);
    }
  });

  worker.on("exit", (code) => {
    output.appendLine(`[worker] exited (code ${code})`);
    for (const p of pending.values()) p.reject(new Error("worker exited"));
    pending.clear();
    worker = null;
  });

  // Stash the non-null stdin reference on the worker object so call() can use it.
  // We use a WeakMap keyed on the worker to avoid mutating the ChildProcess object.
  _stdinMap.set(worker, stdin);

  return worker;
}

/** @type {WeakMap<import("child_process").ChildProcess, import("stream").Writable>} */
const _stdinMap = new WeakMap();

/**
 * Send a JSON-RPC request to the WASM worker and await the response.
 *
 * @param {vscode.OutputChannel} output
 * @param {string} method
 * @param {Record<string, unknown>} params
 * @returns {Promise<unknown>}
 */
function call(output, method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    const w = getWorker(output);
    const stdin = /** @type {import("stream").Writable} */ (_stdinMap.get(w));
    stdin.write(JSON.stringify({ id, method, params }) + "\n");
  });
}

// ── Extension lifecycle ───────────────────────────────────────────────────────

/** @type {vscode.OutputChannel} */
let output;

/**
 * @param {vscode.ExtensionContext} context
 */
async function activate(context) {
  output = vscode.window.createOutputChannel("Autogravity");
  context.subscriptions.push(output);
  output.appendLine("[autogravity] activating…");

  context.subscriptions.push(
    vscode.commands.registerCommand("autogravity.status", () => cmdStatus()),
    vscode.commands.registerCommand("autogravity.revertAutoRun", () =>
      cmdRevert(),
    ),
    vscode.commands.registerCommand("autogravity.forceScrollToEnd", () =>
      cmdForceScrollToEnd(),
    ),
  );

  // Auto-apply on startup — fire-and-forget, errors are logged not surfaced.
  autoApply().catch((e) => {
    const msg = e instanceof Error ? e.message : String(e);
    output.appendLine(`[auto-run] error: ${msg}`);
  });
}

function deactivate() {
  if (worker && !worker.killed) {
    try {
      const stdin = _stdinMap.get(worker);
      if (stdin) {
        stdin.write(
          JSON.stringify({ id: nextId++, method: "shutdown", params: {} }) +
            "\n",
        );
      }
    } catch (_e) {
      // stdin may already be closed; ignore
    }
  }
}

// ── Commands ──────────────────────────────────────────────────────────────────

async function autoApply() {
  const pathResult = /** @type {any} */ (await call(output, "find_path", {}));
  if (!pathResult?.path) {
    output.appendLine("[auto-run] Antigravity not found");
    return;
  }
  const results = /** @type {any[]} */ (
    await call(output, "auto_apply", { base_path: pathResult.path })
  );
  for (const r of results) output.appendLine(`[auto-run] ${r.message}`);
}

async function cmdStatus() {
  const lines = ["=== Autogravity ===", ""];
  try {
    const pathResult = /** @type {any} */ (await call(output, "find_path", {}));
    const root = pathResult?.path ?? null;
    lines.push(`Install: ${root ?? "not detected"}`);
    if (root) {
      const ver = /** @type {any} */ (
        await call(output, "get_version", { base_path: root })
      );
      lines.push(`Version: ${ver?.version ?? "unknown"}`);
      lines.push("");
      const checks = /** @type {any[]} */ (
        await call(output, "check_all", { base_path: root })
      );
      for (const r of checks) {
        const state =
          r.status === "check-patched"
            ? "fixed ✓"
            : r.status === "check-unpatched"
              ? "not patched"
              : r.status === "not-applicable"
                ? "n/a (bundle lacks anchor)"
                : r.status;
        lines.push(`AutoRun: ${r.label} = ${state}`);
      }
    } else {
      lines.push("AutoRun: Antigravity installation not found");
    }
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    lines.push(`Error: ${msg}`);
  }
  output.appendLine(lines.join("\n"));
  output.show(true);
}

async function cmdRevert() {
  try {
    const pathResult = /** @type {any} */ (await call(output, "find_path", {}));
    if (!pathResult?.path) {
      vscode.window.showInformationMessage("Antigravity not found.");
      return;
    }
    const results = /** @type {any[]} */ (
      await call(output, "revert_all", { base_path: pathResult.path })
    );
    const reverted = results.filter((r) => r.status === "reverted").length;
    if (reverted > 0) {
      const action = await vscode.window.showInformationMessage(
        `Auto-run fix reverted (${reverted} file(s)). Reload to apply.`,
        "Reload Now",
      );
      if (action === "Reload Now")
        vscode.commands.executeCommand("workbench.action.reloadWindow");
    } else {
      vscode.window.showInformationMessage(
        "No backups found — nothing to revert.",
      );
    }
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    vscode.window.showErrorMessage(`Revert failed: ${msg}`);
  }
}

async function cmdForceScrollToEnd() {
  try {
    await vscode.commands.executeCommand(
      "workbench.action.webview.openDeveloperTools",
    );
  } catch (_e) {
    // Best effort only; some hosts may not expose this command.
  }

  const js = `
(() => {
  const isVisible = (el) => {
    if (!el || !el.isConnected) return false;
    const style = window.getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    return style.display !== "none" &&
      style.visibility !== "hidden" &&
      style.pointerEvents !== "none" &&
      rect.width > 0 &&
      rect.height > 0;
  };

  const scoreScrollable = (el) => {
    if (!isVisible(el)) return -1;
    const text = ((el.className && String(el.className)) || "") + " " +
      ((el.getAttribute && el.getAttribute("aria-label")) || "");
    const lower = text.toLowerCase();
    let score = 0;

    if (el.scrollHeight > el.clientHeight + 24) score += 5;
    if (lower.includes("overflow-y-auto")) score += 4;
    if (lower.includes("chat")) score += 4;
    if (lower.includes("conversation")) score += 4;
    if (lower.includes("agent")) score += 3;
    if (lower.includes("scroll")) score += 2;
    if (lower.includes("overflow")) score += 2;

    const panel = el.closest?.("#antigravity\\.agentPanel, #workbench\\.parts\\.auxiliarybar, [class*='agent'], [class*='chat'], [class*='conversation']");
    if (panel) score += 6;

    return score;
  };

  const scrollables = Array.from(document.querySelectorAll("div, section, main"))
    .filter((el) => el.scrollHeight > el.clientHeight + 24)
    .map((el) => ({ el, score: scoreScrollable(el) }))
    .filter((entry) => entry.score >= 0)
    .sort((a, b) => b.score - a.score);

  let scrolled = 0;
  for (const { el } of scrollables.slice(0, 6)) {
    el.scrollTop = el.scrollHeight;
    el.dispatchEvent(new Event("scroll", { bubbles: true }));
    scrolled++;
  }

  const buttons = Array.from(document.querySelectorAll("button, [role='button'], a"))
    .filter(isVisible)
    .filter((el) => {
      const text = (el.textContent || "").trim().toLowerCase();
      const aria = (el.getAttribute("aria-label") || "").trim().toLowerCase();
      return text === "scroll to bottom" ||
        aria === "scroll to bottom" ||
        text === "scroll to end" ||
        aria === "scroll to end";
    });

  for (const btn of buttons) {
    btn.dispatchEvent(new MouseEvent("click", { view: window, bubbles: true, cancelable: true }));
  }

  queueMicrotask(() => {
    for (const { el } of scrollables.slice(0, 6)) {
      el.scrollTop = el.scrollHeight;
      el.dispatchEvent(new Event("scroll", { bubbles: true }));
    }
  });

  return { scrolled, buttonClicks: buttons.length };
})()
`;

  await vscode.env.clipboard.writeText(js);
  output.appendLine(
    "[scroll-fallback] DOM fallback script copied to clipboard. Paste it into the active webview devtools console to force scroll-to-end.",
  );
  vscode.window.showInformationMessage(
    "Autogravity: DOM scroll-to-end fallback copied to clipboard. Paste into the active webview devtools console.",
  );
}

module.exports = { activate, deactivate };
