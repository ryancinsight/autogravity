//! autogravity — Standalone CLI for the autogravity auto-run patcher.
//!
//! Usage:
//!   autogravity apply  [--path <dir>] [--scroll-to-bottom] [--expand-all]
//!   autogravity check  [--path <dir>] [--scroll-to-bottom] [--expand-all]
//!   autogravity revert [--path <dir>] [--scroll-to-bottom] [--expand-all]
//!
//! Feature flags (compile-time):
//!   scroll-to-bottom  — exposes --scroll-to-bottom flag
//!   expand-all        — exposes --expand-all flag

use std::process;

use ag_patcher::{
    auto_apply, check_all, find_antigravity_path, get_version, resolve_explicit_path, revert_all,
    PatchError, PatchStatus,
};
use clap::{Parser, Subcommand};
use log::{info, warn};

// ─── CLI definition ───────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "autogravity",
    about = "autogravity — community auto-run fix for Antigravity IDE",
    version,
    propagate_version = true
)]
struct Cli {
    /// Enable verbose logging (set RUST_LOG=debug for full detail)
    #[arg(long, short)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Apply the supported autorun patch to all target files.
    /// Optionally include experimental helper patches via feature flags.
    Apply {
        /// Explicit path to Antigravity install directory
        #[arg(long)]
        path: Option<String>,

        /// Also apply the scroll-to-bottom helper patch (requires feature flag)
        #[cfg(feature = "scroll-to-bottom")]
        #[arg(long, help = "Apply the scroll-to-bottom helper patch [experimental]")]
        scroll_to_bottom: bool,

        /// Also apply the expand-all helper patch (requires feature flag)
        #[cfg(feature = "expand-all")]
        #[arg(long, help = "Apply the expand-all helper patch [experimental]")]
        expand_all: bool,
    },

    /// Check whether patches are currently applied (no files are modified).
    Check {
        #[arg(long)]
        path: Option<String>,

        /// Also check the scroll-to-bottom helper patch status
        #[cfg(feature = "scroll-to-bottom")]
        #[arg(
            long,
            help = "Check scroll-to-bottom helper patch status [experimental]"
        )]
        scroll_to_bottom: bool,

        /// Also check the expand-all helper patch status
        #[cfg(feature = "expand-all")]
        #[arg(long, help = "Check expand-all helper patch status [experimental]")]
        expand_all: bool,
    },

    /// Revert files to the original from backup.
    Revert {
        #[arg(long)]
        path: Option<String>,

        /// Also revert the scroll-to-bottom helper patch
        #[cfg(feature = "scroll-to-bottom")]
        #[arg(long, help = "Revert the scroll-to-bottom helper patch [experimental]")]
        scroll_to_bottom: bool,

        /// Also revert the expand-all helper patch
        #[cfg(feature = "expand-all")]
        #[arg(long, help = "Revert the expand-all helper patch [experimental]")]
        expand_all: bool,
    },
}

// ─── Main ─────────────────────────────────────────────────────────────────────

fn main() {
    let cli = Cli::parse();

    let log_level = if cli.verbose { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(log_level))
        .format_timestamp_secs()
        .init();

    print_header();

    let explicit_path = match &cli.command {
        Command::Apply { path, .. } => path.as_deref(),
        Command::Check { path, .. } => path.as_deref(),
        Command::Revert { path, .. } => path.as_deref(),
    };

    let base = resolve_base(explicit_path);

    info!("Install root: {}", base.display());
    info!("Version:      {}", get_version(&base));
    println!();

    match &cli.command {
        Command::Apply {
            #[cfg(feature = "scroll-to-bottom")]
            scroll_to_bottom,
            #[cfg(feature = "expand-all")]
            expand_all,
            ..
        } => {
            run_apply(
                &base,
                #[cfg(feature = "scroll-to-bottom")]
                *scroll_to_bottom,
                #[cfg(feature = "expand-all")]
                *expand_all,
            );
        }

        Command::Check {
            #[cfg(feature = "scroll-to-bottom")]
            scroll_to_bottom,
            #[cfg(feature = "expand-all")]
            expand_all,
            ..
        } => {
            run_check(
                &base,
                #[cfg(feature = "scroll-to-bottom")]
                *scroll_to_bottom,
                #[cfg(feature = "expand-all")]
                *expand_all,
            );
        }

        Command::Revert {
            #[cfg(feature = "scroll-to-bottom")]
            scroll_to_bottom,
            #[cfg(feature = "expand-all")]
            expand_all,
            ..
        } => {
            run_revert(
                &base,
                #[cfg(feature = "scroll-to-bottom")]
                *scroll_to_bottom,
                #[cfg(feature = "expand-all")]
                *expand_all,
            );
        }
    }
}

// ─── Path resolution ──────────────────────────────────────────────────────────

fn resolve_base(explicit: Option<&str>) -> std::path::PathBuf {
    let result = match explicit {
        Some(p) => resolve_explicit_path(p),
        None => find_antigravity_path(),
    };

    match result {
        Ok(p) => p,
        Err(PatchError::InstallNotFound) => {
            eprintln!("\n❌ Antigravity installation not found!");
            eprintln!();
            eprintln!("   Try one of:");
            eprintln!("     1. Run from the install directory:");
            eprintln!("        cd \"C:\\Path\\To\\Antigravity\" && autogravity apply");
            eprintln!("     2. Specify explicitly:");
            eprintln!("        autogravity apply --path \"D:\\Antigravity\"");
            process::exit(1);
        }
        Err(e) => {
            eprintln!("\n❌ {e}");
            process::exit(1);
        }
    }
}

// ─── Apply ────────────────────────────────────────────────────────────────────

fn run_apply(
    base: &std::path::Path,
    #[cfg(feature = "scroll-to-bottom")] scroll_to_bottom: bool,
    #[cfg(feature = "expand-all")] expand_all: bool,
) {
    let mut all_ok = true;

    // Always run the core autorun patch.
    println!("── autorun ──────────────────────────────────────────");
    let (ok, _) = print_apply_results(auto_apply(base));
    if !ok {
        all_ok = false;
    }

    // Optional: scroll-to-bottom helper.
    #[cfg(feature = "scroll-to-bottom")]
    if scroll_to_bottom {
        println!("── scroll-to-bottom ─────────────────────────────────");
        let (ok, _) = print_apply_results(ag_patcher::scroll_to_bottom_apply(base));
        if !ok {
            all_ok = false;
        }
    }

    // Optional: expand-all helper.
    #[cfg(feature = "expand-all")]
    if expand_all {
        println!("── expand-all ───────────────────────────────────────");
        let (ok, _) = print_apply_results(ag_patcher::expand_all_apply(base));
        if !ok {
            all_ok = false;
        }
    }

    if all_ok {
        println!("\n✨ Done! Restart Antigravity.");
        println!("💡 Run 'autogravity revert' to undo.");
        println!("⚠️  Re-run after Antigravity updates.");
    } else {
        eprintln!("\n⚠️  Some patches failed. See errors above.");
        process::exit(2);
    }
}

/// Print per-file results for an apply operation.
///
/// Returns `(all_ok, already_up_to_date_count)`.
fn print_apply_results(results: Vec<Result<ag_patcher::PatchResult, PatchError>>) -> (bool, usize) {
    let mut all_ok = true;
    let mut already_count = 0usize;
    let mut patched_count = 0usize;

    for result in results {
        match result {
            Ok(r) => match &r.status {
                PatchStatus::Patched { bytes_added } => {
                    patched_count += 1;
                    println!("  ✅ [{}] Patched (+{bytes_added} bytes)", r.label);
                }
                PatchStatus::AlreadyPatched => {
                    already_count += 1;
                    println!("  ⏭️  [{}] Already up to date", r.label);
                }
                PatchStatus::NotApplicable => {
                    println!("  ➖ [{}] Not applicable for this bundle", r.label);
                }
                _ => {}
            },
            Err(PatchError::PatternNotFound { label }) => {
                warn!("[{label}] pattern not found");
                eprintln!(
                    "  ❌ [{label}] Pattern not found — may be incompatible with this AG version"
                );
                all_ok = false;
            }
            Err(e) => {
                eprintln!("  ❌ {e}");
                all_ok = false;
            }
        }
    }

    if already_count > 0 && patched_count == 0 {
        println!("  ✨ Already up to date — no changes needed.");
    }

    (all_ok, already_count)
}

// ─── Check ────────────────────────────────────────────────────────────────────

fn run_check(
    base: &std::path::Path,
    #[cfg(feature = "scroll-to-bottom")] scroll_to_bottom: bool,
    #[cfg(feature = "expand-all")] expand_all: bool,
) {
    let mut all_patched = true;

    println!("── autorun ──────────────────────────────────────────");
    if !print_check_results(check_all(base)) {
        all_patched = false;
    }

    #[cfg(feature = "scroll-to-bottom")]
    if scroll_to_bottom {
        println!("── scroll-to-bottom ─────────────────────────────────");
        if !print_check_results(ag_patcher::scroll_to_bottom_check(base)) {
            all_patched = false;
        }
    }

    #[cfg(feature = "expand-all")]
    if expand_all {
        println!("── expand-all ───────────────────────────────────────");
        if !print_check_results(ag_patcher::expand_all_check(base)) {
            all_patched = false;
        }
    }

    println!();
    if all_patched {
        println!("✨ All requested components are up to date.");
    } else {
        println!("💡 Run 'autogravity apply' to apply missing patches.");
    }
}

/// Print per-file results for a check operation.
///
/// Returns `true` if every checked file reports `patched = true` or
/// `NotApplicable` (both are non-actionable states).
fn print_check_results(results: Vec<Result<ag_patcher::PatchResult, PatchError>>) -> bool {
    let mut all_patched = true;

    for result in &results {
        match result {
            Ok(r) => match r.status {
                PatchStatus::CheckResult { patched, patchable } => {
                    let icon = if patched {
                        "✅"
                    } else if patchable {
                        "⬜"
                    } else {
                        "⚠️ "
                    };
                    let state = if patched {
                        "up to date"
                    } else if patchable {
                        "NOT PATCHED — ready to apply"
                    } else {
                        "NOT PATCHED — may be incompatible"
                    };
                    println!("  {icon} [{}] {state}", r.label);
                    if !patched {
                        all_patched = false;
                    }
                }
                PatchStatus::NotApplicable => {
                    println!(
                        "  ➖ [{}] not applicable (bundle has no anchor for this patch)",
                        r.label
                    );
                }
                _ => {}
            },
            Err(e) => {
                eprintln!("  ❌ {e}");
                all_patched = false;
            }
        }
    }

    all_patched
}

// ─── Revert ───────────────────────────────────────────────────────────────────

fn run_revert(
    base: &std::path::Path,
    #[cfg(feature = "scroll-to-bottom")] scroll_to_bottom: bool,
    #[cfg(feature = "expand-all")] expand_all: bool,
) {
    // Determine whether any helper-specific flag was passed.
    // If at least one helper flag is set, autorun is left untouched so that
    // reverting a single experimental patch does not clobber the core fix.
    // When no helper flags are passed, autorun is reverted as the safe default.
    let any_helper = false
        | {
            #[cfg(feature = "scroll-to-bottom")]
            {
                scroll_to_bottom
            }
            #[cfg(not(feature = "scroll-to-bottom"))]
            {
                false
            }
        }
        | {
            #[cfg(feature = "expand-all")]
            {
                expand_all
            }
            #[cfg(not(feature = "expand-all"))]
            {
                false
            }
        };

    if !any_helper {
        println!("── autorun ──────────────────────────────────────────");
        print_revert_results(revert_all(base));
    }

    #[cfg(feature = "scroll-to-bottom")]
    if scroll_to_bottom {
        println!("── scroll-to-bottom ─────────────────────────────────");
        print_revert_results(ag_patcher::scroll_to_bottom_revert(base));
    }

    #[cfg(feature = "expand-all")]
    if expand_all {
        println!("── expand-all ───────────────────────────────────────");
        print_revert_results(ag_patcher::expand_all_revert(base));
    }

    println!("\n✨ Restored! Restart Antigravity.");
}

fn print_revert_results(results: Vec<Result<ag_patcher::PatchResult, PatchError>>) {
    for result in results {
        match result {
            Ok(r) if r.status == PatchStatus::NotApplicable => {}
            Ok(r) => println!("  ✅ [{}] Restored", r.label),
            Err(PatchError::NoBackup { path }) => {
                println!("  ⏭️  No backup at '{path}', skipping")
            }
            Err(e) => eprintln!("  ❌ {e}"),
        }
    }
}

// ─── Header ───────────────────────────────────────────────────────────────────

fn print_header() {
    println!();
    println!("╔══════════════════════════════════════════════════╗");
    println!("║  Antigravity \"Always Proceed\" Auto-Run Fix      ║");
    println!("║  autogravity — Rust edition                     ║");
    println!("╚══════════════════════════════════════════════════╝");
}
