//! xtask — Pure-Rust build orchestrator for autogravity.
//!
//! Replaces `build.mjs`, `publish-ovsx.mjs`, and all `npm run …` scripts.
//!
//! # Commands
//!
//! ```text
//! cargo xtask build              Build WASM worker + copy to dist/
//! cargo xtask build --release    Release-optimised WASM build
//! cargo xtask build-cli          Build the standalone autogravity CLI binary
//! cargo xtask package            Produce out/autogravity.vsix
//! cargo xtask test               Run all workspace tests (native target)
//! cargo xtask clean              Remove dist/ and out/
//! ```
//!
//! # Architectural invariants
//!
//! - Zero npm / Node.js dependency at build time.
//! - All paths are derived from `CARGO_MANIFEST_DIR` of this crate, which
//!   lives at `crates/xtask/` inside the workspace root, so the task is
//!   relocatable regardless of the caller's working directory.
//! - Errors are reported via `anyhow` — every operation carries context.
//! - VSIX packaging is implemented natively (ZIP with correct structure) so
//!   `vsce` is not required.

use std::{
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};

// ── CLI definition ────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "xtask",
    about = "autogravity build orchestrator — replaces npm scripts",
    version,
    propagate_version = true
)]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Build the WASM worker and copy it to dist/
    Build {
        /// Build with --release optimisations
        #[arg(long)]
        release: bool,
    },
    /// Build the standalone autogravity CLI binary
    BuildCli {
        /// Build with --release optimisations (default: true)
        #[arg(long, default_value_t = true)]
        release: bool,
    },
    /// Package the extension into out/autogravity.vsix (implies `build --release`)
    Package,
    /// Run all workspace tests on the native host target
    Test,
    /// Remove dist/ and out/ artefact directories
    Clean,
}

// ── Entry point ───────────────────────────────────────────────────────────────

fn main() -> Result<()> {
    let cli = Cli::parse();

    // Workspace root = two levels above this crate's manifest dir:
    //   crates/xtask  →  crates/  →  workspace root (repo root)
    let xtask_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = xtask_manifest
        .parent() // crates/
        .and_then(Path::parent) // workspace root (repo root)
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            anyhow!(
                "cannot resolve workspace root from {}",
                xtask_manifest.display()
            )
        })?;

    match cli.command {
        Task::Build { release } => build_wasm(&workspace_root, release),
        Task::BuildCli { release } => build_cli(&workspace_root, release),
        Task::Package => package(&workspace_root),
        Task::Test => test(&workspace_root),
        Task::Clean => clean(&workspace_root),
    }
}

// ── Build WASM worker ─────────────────────────────────────────────────────────

/// Compile `ag-vscode` to `wasm32-wasip1` and copy the `.wasm` artefact into
/// `<workspace_root>/dist/ag_vscode.wasm`.
///
/// # Invariant
///
/// The dist/ directory is the only artefact consumed by the extension at
/// runtime.  Its contents after a successful build are:
///
/// ```text
/// dist/
/// └── ag_vscode.wasm   — WASI binary loaded by extension.js
/// ```
fn build_wasm(workspace_root: &Path, release: bool) -> Result<()> {
    println!(
        "→ Building ag-vscode (wasm32-wasip1){}…",
        if release { " [release]" } else { "" }
    );

    let mut cmd = cargo_cmd();
    cmd.args([
        "build",
        "--package",
        "ag-vscode",
        "--target",
        "wasm32-wasip1",
    ]);
    if release {
        cmd.arg("--release");
    }
    cmd.current_dir(workspace_root);
    run_cmd(&mut cmd).context("cargo build ag-vscode failed")?;

    let profile = if release { "release" } else { "debug" };
    let wasm_src = workspace_root
        .join("target")
        .join("wasm32-wasip1")
        .join(profile)
        .join("ag_vscode.wasm");

    if !wasm_src.exists() {
        bail!(
            "expected WASM artefact at {} — check cargo output above",
            wasm_src.display()
        );
    }

    let dist = workspace_root.join("dist");
    fs::create_dir_all(&dist).context("create dist/")?;

    let wasm_dst = dist.join("ag_vscode.wasm");
    fs::copy(&wasm_src, &wasm_dst)
        .with_context(|| format!("copy {} → {}", wasm_src.display(), wasm_dst.display()))?;

    println!(
        "✅ dist/ag_vscode.wasm ({} KB)",
        wasm_dst.metadata().map(|m| m.len() / 1024).unwrap_or(0)
    );
    Ok(())
}

// ── Build CLI ─────────────────────────────────────────────────────────────────

/// Compile the standalone `autogravity` CLI binary for the native host target.
fn build_cli(workspace_root: &Path, release: bool) -> Result<()> {
    println!(
        "→ Building autogravity CLI{}…",
        if release { " [release]" } else { "" }
    );

    let mut cmd = cargo_cmd();
    cmd.args(["build", "--package", "autogravity-cli"]);
    if release {
        cmd.arg("--release");
    }
    cmd.current_dir(workspace_root);
    run_cmd(&mut cmd).context("cargo build autogravity-cli failed")?;

    let profile = if release { "release" } else { "debug" };
    let exe = if cfg!(windows) {
        "autogravity.exe"
    } else {
        "autogravity"
    };
    let bin = workspace_root.join("target").join(profile).join(exe);

    println!(
        "✅ {} ({} KB)",
        bin.display(),
        bin.metadata().map(|m| m.len() / 1024).unwrap_or(0)
    );
    Ok(())
}

// ── Package VSIX ──────────────────────────────────────────────────────────────

/// Build a release WASM, then assemble a VSIX archive at `out/autogravity.vsix`.
///
/// A VSIX file is a ZIP archive with this required layout:
///
/// ```text
/// [Content_Types].xml
/// extension.vsixmanifest
/// extension/
///   package.json
///   extension.js          ← static JS shim (committed to repo)
///   dist/
///     ag_vscode.wasm
///   static/
///     BA-background.png
/// ```
fn package(workspace_root: &Path) -> Result<()> {
    println!("→ Building release WASM for packaging…");
    build_wasm(workspace_root, true)?;

    let out_dir = workspace_root.join("out");
    fs::create_dir_all(&out_dir).context("create out/")?;

    let vsix_path = out_dir.join("autogravity.vsix");
    println!("→ Assembling {}…", vsix_path.display());

    let entries = collect_vsix_entries(workspace_root)?;

    write_zip(&vsix_path, entries).context("write VSIX zip")?;

    println!(
        "✅ {} ({} KB)",
        vsix_path.display(),
        vsix_path.metadata().map(|m| m.len() / 1024).unwrap_or(0)
    );
    Ok(())
}

/// Collect all files that belong in the VSIX, returning `(archive_path, bytes)` pairs.
fn collect_vsix_entries(workspace_root: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();

    // ── [Content_Types].xml ───────────────────────────────────────────────────
    entries.push((
        "[Content_Types].xml".into(),
        content_types_xml().into_bytes(),
    ));

    // ── extension.vsixmanifest ────────────────────────────────────────────────
    let pkg_json_bytes = read_file(workspace_root, "package.json")?;
    let pkg: serde_json_minimal::PackageManifest =
        serde_json_minimal::parse_package_json(&pkg_json_bytes)?;
    entries.push((
        "extension.vsixmanifest".into(),
        vsix_manifest(&pkg).into_bytes(),
    ));

    // ── extension/package.json ────────────────────────────────────────────────
    entries.push(("extension/package.json".into(), pkg_json_bytes));

    // ── extension/extension.js (static shim) ─────────────────────────────────
    entries.push((
        "extension/extension.js".into(),
        read_file(workspace_root, "extension.js")?,
    ));

    // ── extension/dist/ag_vscode.wasm ─────────────────────────────────────────
    entries.push((
        "extension/dist/ag_vscode.wasm".into(),
        read_file(workspace_root, "dist/ag_vscode.wasm")?,
    ));

    // ── extension/static/ ────────────────────────────────────────────────────
    let static_dir = workspace_root.join("static");
    for entry in
        fs::read_dir(&static_dir).with_context(|| format!("read {}", static_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            let name = path
                .file_name()
                .ok_or_else(|| anyhow!("invalid file name in static/"))?
                .to_string_lossy()
                .into_owned();
            let bytes = fs::read(&path).with_context(|| format!("read static/{name}"))?;
            entries.push((format!("extension/static/{name}"), bytes));
        }
    }

    Ok(entries)
}

// ── Test ──────────────────────────────────────────────────────────────────────

fn test(workspace_root: &Path) -> Result<()> {
    println!("→ Running workspace tests…");
    let mut cmd = cargo_cmd();
    cmd.args(["test", "--workspace", "--", "--nocapture"]);
    cmd.current_dir(workspace_root);
    run_cmd(&mut cmd).context("cargo test failed")
}

// ── Clean ─────────────────────────────────────────────────────────────────────

fn clean(workspace_root: &Path) -> Result<()> {
    for dir in &["dist", "out"] {
        let p = workspace_root.join(dir);
        if p.exists() {
            fs::remove_dir_all(&p).with_context(|| format!("remove {}/", dir))?;
            println!("🗑  removed {}/", dir);
        }
    }
    Ok(())
}

// ── ZIP writer ────────────────────────────────────────────────────────────────

/// Write entries as an uncompressed (Stored) ZIP file.
///
/// # Why uncompressed?
///
/// `.wasm` files are already compressed by `lto = true` + `opt-level = "z"`.
/// Stored entries allow the VS Code extension host to mmap the WASM directly
/// from the VSIX without decompression, matching the behaviour of native VSIX
/// tooling for binary assets.
///
/// # ZIP format invariants enforced
///
/// - All strings are UTF-8; the UTF-8 flag (bit 11) is set in general-purpose
///   flags.
/// - Offsets and sizes are 32-bit (files < 4 GB; VSIX extensions never exceed
///   this in practice).
/// - Data descriptor records are NOT used — sizes are written up-front.
fn write_zip(dest: &Path, entries: Vec<(String, Vec<u8>)>) -> Result<()> {
    let mut file = File::create(dest).with_context(|| format!("create {}", dest.display()))?;

    let mut central_dir: Vec<u8> = Vec::new();
    let mut local_offsets: Vec<u32> = Vec::new();
    let mut cursor: u32 = 0;

    for (name, data) in &entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;

        local_offsets.push(cursor);

        // Local file header (signature 0x04034b50)
        let mut local = Vec::with_capacity(30 + name_bytes.len() + data.len());
        local.extend_from_slice(b"PK\x03\x04"); // signature
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        local.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8
        local.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes()); // CRC-32
        local.extend_from_slice(&size.to_le_bytes()); // compressed size
        local.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes()); // name length
        local.extend_from_slice(&0u16.to_le_bytes()); // extra length
        local.extend_from_slice(name_bytes);
        local.extend_from_slice(data);

        file.write_all(&local)
            .with_context(|| format!("write local entry '{name}'"))?;

        let entry_len = local.len() as u32;
        cursor = cursor
            .checked_add(entry_len)
            .ok_or_else(|| anyhow!("VSIX exceeds 4 GB ZIP limit — this should never happen"))?;

        // Central directory entry (signature 0x02014b50)
        central_dir.extend_from_slice(b"PK\x01\x02"); // signature
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by: 2.0
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes()); // CRC-32
        central_dir.extend_from_slice(&size.to_le_bytes()); // compressed size
        central_dir.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes()); // name length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offsets[local_offsets.len() - 1].to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = cursor;
    let cd_size = central_dir.len() as u32;
    let entry_count = entries.len() as u16;

    file.write_all(&central_dir)
        .context("write central directory")?;

    // End of central directory record (signature 0x06054b50)
    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(b"PK\x05\x06"); // signature
    eocd.extend_from_slice(&0u16.to_le_bytes()); // disk number
    eocd.extend_from_slice(&0u16.to_le_bytes()); // disk with CD start
    eocd.extend_from_slice(&entry_count.to_le_bytes()); // entries on disk
    eocd.extend_from_slice(&entry_count.to_le_bytes()); // total entries
    eocd.extend_from_slice(&cd_size.to_le_bytes()); // CD size
    eocd.extend_from_slice(&cd_offset.to_le_bytes()); // CD offset
    eocd.extend_from_slice(&0u16.to_le_bytes()); // comment length
    file.write_all(&eocd).context("write EOCD")?;

    Ok(())
}

/// CRC-32 (ISO 3309 / ITU-T V.42) — required by the ZIP format.
///
/// Uses the standard 0xEDB88320 (reflected) polynomial.
fn crc32(data: &[u8]) -> u32 {
    // Table computed from the reflected CRC-32 polynomial 0xEDB88320.
    // Invariant: TABLE[i] == crc32_of_single_byte(i as u8) for all i.
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB88320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    });

    data.iter().fold(!0u32, |crc, &byte| {
        table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8)
    }) ^ !0u32
}

// ── VSIX manifest generation ──────────────────────────────────────────────────

/// Minimal parsed fields from `package.json` needed for manifest generation.
mod serde_json_minimal {
    use anyhow::{anyhow, Result};

    #[derive(Debug)]
    pub struct PackageManifest {
        pub name: String,
        pub version: String,
        pub display_name: String,
        pub description: String,
        pub publisher: String,
    }

    /// Extract the five string fields needed for the VSIX manifest from the raw
    /// `package.json` bytes using a minimal JSON field scanner.
    ///
    /// This avoids adding a `serde_json` dependency to xtask — the full
    /// `serde_json` dep lives in `ag-patcher` which is not linked here.
    pub fn parse_package_json(bytes: &[u8]) -> Result<PackageManifest> {
        let text =
            std::str::from_utf8(bytes).map_err(|_| anyhow!("package.json is not valid UTF-8"))?;
        Ok(PackageManifest {
            name: extract(text, "name").ok_or_else(|| anyhow!("package.json missing 'name'"))?,
            version: extract(text, "version")
                .ok_or_else(|| anyhow!("package.json missing 'version'"))?,
            display_name: extract(text, "displayName")
                .ok_or_else(|| anyhow!("package.json missing 'displayName'"))?,
            description: extract(text, "description")
                .ok_or_else(|| anyhow!("package.json missing 'description'"))?,
            publisher: extract(text, "publisher")
                .ok_or_else(|| anyhow!("package.json missing 'publisher'"))?,
        })
    }

    /// Extract the first string value for `"key": "..."` in a JSON document.
    fn extract(text: &str, key: &str) -> Option<String> {
        let needle = format!("\"{}\"", key);
        let idx = text.find(&needle)?;
        let after = text[idx + needle.len()..].trim_start();
        let after = after.trim_start_matches(':').trim_start();
        let value = after.trim_start_matches('"');
        let end = value.find('"')?;
        Some(value[..end].to_owned())
    }
}

/// Generate a minimal `extension.vsixmanifest` XML compatible with VS Code /
/// Open VSX.
fn vsix_manifest(pkg: &serde_json_minimal::PackageManifest) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0"
  xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011"
  xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Description xml:space="preserve">{description}</Description>
    <DisplayName>{display_name}</DisplayName>
    <Identity Id="{name}" Version="{version}" Language="en-US"
              Publisher="{publisher}" />
    <Tags/>
    <GalleryFlags>Public</GalleryFlags>
    <License>extension/LICENSE</License>
    <Icon>extension/static/BA-background.png</Icon>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code"/>
  </Installation>
  <Dependencies/>
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest"
           Path="extension/package.json" Addressable="true"/>
  </Assets>
</PackageManifest>
"#,
        description = xml_escape(&pkg.description),
        display_name = xml_escape(&pkg.display_name),
        name = xml_escape(&pkg.name),
        version = xml_escape(&pkg.version),
        publisher = xml_escape(&pkg.publisher),
    )
}

/// Minimal XML attribute/text escaping (only the five required characters).
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Generate the `[Content_Types].xml` required by the Open Packaging Convention
/// used by VSIX.
fn content_types_xml() -> String {
    r#"<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension=".vsixmanifest"
    ContentType="text/xml"/>
  <Default Extension=".json"
    ContentType="application/json"/>
  <Default Extension=".js"
    ContentType="application/javascript"/>
  <Default Extension=".wasm"
    ContentType="application/wasm"/>
  <Default Extension=".png"
    ContentType="image/png"/>
  <Default Extension=".xml"
    ContentType="text/xml"/>
  <Default Extension=".md"
    ContentType="text/markdown"/>
</Types>
"#
    .into()
}

// ── Utility helpers ───────────────────────────────────────────────────────────

/// Read a file relative to `base` into a `Vec<u8>`.
fn read_file(base: &Path, rel: &str) -> Result<Vec<u8>> {
    let path = base.join(rel);
    fs::read(&path).with_context(|| format!("read {}", path.display()))
}

/// Build a `cargo` [`Command`] that inherits the current environment and
/// forwards `CARGO_TERM_COLOR=always` for readable output.
fn cargo_cmd() -> Command {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.env("CARGO_TERM_COLOR", "always");
    cmd
}

/// Run a [`Command`], streaming its output to the parent's stdout/stderr, and
/// return `Ok(())` on success or a descriptive error on failure.
fn run_cmd(cmd: &mut Command) -> Result<()> {
    let status: ExitStatus = cmd
        .status()
        .with_context(|| format!("failed to spawn {:?}", cmd.get_program()))?;

    if status.success() {
        Ok(())
    } else {
        bail!(
            "command {:?} exited with status {}",
            cmd.get_program(),
            status
        )
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── crc32 ─────────────────────────────────────────────────────────────────

    #[test]
    fn crc32_empty_is_known_constant() {
        // CRC-32 of zero bytes is always 0x00000000.
        assert_eq!(crc32(&[]), 0x00000000);
    }

    #[test]
    fn crc32_hello_matches_reference() {
        // Verified against Python: zlib.crc32(b"hello") == 0x3610a686 (signed → unsigned)
        assert_eq!(crc32(b"hello"), 0x3610a686);
    }

    #[test]
    fn crc32_single_byte_a() {
        // zlib.crc32(b"a") == 0xe8b7be43
        assert_eq!(crc32(b"a"), 0xe8b7be43);
    }

    #[test]
    fn crc32_is_deterministic() {
        let data = b"autogravity WASM extension";
        assert_eq!(crc32(data), crc32(data));
    }

    // ── xml_escape ────────────────────────────────────────────────────────────

    #[test]
    fn xml_escape_all_five_characters() {
        let input = "a&b<c>d\"e'f";
        let output = xml_escape(input);
        assert_eq!(output, "a&amp;b&lt;c&gt;d&quot;e&apos;f");
    }

    #[test]
    fn xml_escape_plain_text_unchanged() {
        let s = "Autogravity community fixes";
        assert_eq!(xml_escape(s), s);
    }

    // ── parse_package_json ────────────────────────────────────────────────────

    #[test]
    fn parse_package_json_extracts_all_fields() {
        let json = br#"
{
  "name": "autogravity",
  "displayName": "Autogravity",
  "description": "Community fixes for Antigravity IDE",
  "version": "0.7.0",
  "publisher": "ryancinsight"
}
"#;
        let pkg = serde_json_minimal::parse_package_json(json).unwrap();
        assert_eq!(pkg.name, "autogravity");
        assert_eq!(pkg.display_name, "Autogravity");
        assert_eq!(pkg.description, "Community fixes for Antigravity IDE");
        assert_eq!(pkg.version, "0.7.0");
        assert_eq!(pkg.publisher, "ryancinsight");
    }

    #[test]
    fn parse_package_json_missing_field_returns_error() {
        let json = br#"{ "name": "autogravity" }"#;
        let result = serde_json_minimal::parse_package_json(json);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("version"));
    }

    // ── vsix_manifest ─────────────────────────────────────────────────────────

    #[test]
    fn vsix_manifest_contains_required_elements() {
        let pkg = serde_json_minimal::PackageManifest {
            name: "autogravity".into(),
            version: "0.7.0".into(),
            display_name: "Autogravity".into(),
            description: "Community fixes".into(),
            publisher: "ryancinsight".into(),
        };
        let xml = vsix_manifest(&pkg);
        assert!(xml.contains("PackageManifest"));
        assert!(xml.contains("autogravity"));
        assert!(xml.contains("0.7.0"));
        assert!(xml.contains("ryancinsight"));
        assert!(xml.contains("Microsoft.VisualStudio.Code"));
    }

    #[test]
    fn vsix_manifest_escapes_special_chars_in_description() {
        let pkg = serde_json_minimal::PackageManifest {
            name: "autogravity".into(),
            version: "0.7.0".into(),
            display_name: "Autogravity".into(),
            description: "Fixes & <improvements>".into(),
            publisher: "ryancinsight".into(),
        };
        let xml = vsix_manifest(&pkg);
        assert!(xml.contains("Fixes &amp; &lt;improvements&gt;"));
    }

    // ── write_zip ─────────────────────────────────────────────────────────────

    #[test]
    fn write_zip_produces_valid_zip_with_correct_eocd_signature() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.zip");
        let entries = vec![
            ("hello.txt".to_string(), b"hello world".to_vec()),
            ("sub/data.bin".to_string(), vec![0u8, 1, 2, 3]),
        ];
        write_zip(&path, entries).unwrap();

        let bytes = fs::read(&path).unwrap();

        // ZIP EOCD signature must appear near the end.
        let eocd_sig = b"PK\x05\x06";
        assert!(
            bytes.windows(4).any(|w| w == eocd_sig),
            "EOCD signature not found in ZIP output"
        );

        // Local file header signatures must appear.
        let lfh_sig = b"PK\x03\x04";
        let lfh_count = bytes.windows(4).filter(|w| *w == lfh_sig).count();
        assert_eq!(lfh_count, 2, "expected 2 local file headers");

        // Central directory signature must appear.
        let cd_sig = b"PK\x01\x02";
        let cd_count = bytes.windows(4).filter(|w| *w == cd_sig).count();
        assert_eq!(cd_count, 2, "expected 2 central directory entries");
    }

    #[test]
    fn write_zip_empty_entries_produces_minimal_valid_zip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.zip");
        write_zip(&path, vec![]).unwrap();

        let bytes = fs::read(&path).unwrap();
        // Minimum valid ZIP = 22 bytes (EOCD only, no entries)
        assert_eq!(bytes.len(), 22);
        assert_eq!(&bytes[0..4], b"PK\x05\x06");
    }

    #[test]
    fn crc32_roundtrip_in_zip_is_consistent() {
        // The CRC stored in the local header must match what crc32() computes.
        let data = b"roundtrip test data";
        let expected_crc = crc32(data);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crc.zip");
        write_zip(&path, vec![("file.txt".into(), data.to_vec())]).unwrap();

        let bytes = fs::read(&path).unwrap();
        // In a local file header, CRC-32 is at offset 14 (after 14 bytes of fixed fields).
        // Offset 0: PK\x03\x04 (4) + version needed (2) + flags (2) + compression (2)
        //         + mod time (2) + mod date (2) = 14 bytes before CRC
        let crc_bytes = &bytes[14..18];
        let stored_crc = u32::from_le_bytes(crc_bytes.try_into().unwrap());
        assert_eq!(stored_crc, expected_crc);
    }
}
