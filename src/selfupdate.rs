//! `apkm self-update`: replace the running apkm binary with the latest
//! GitHub release asset of `369arc/apkm`.

use std::cmp::Ordering;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::context::Ctx;
use crate::github;
use crate::http;
use crate::model::{AssetInfo, Release};
use crate::proc::{self, RunOpts};
use crate::ui::Ui;
use crate::util::{format_size, make_temp_dir};
use crate::version::{cmp_numeric, parse_numeric_version};

/// GitHub repository that publishes apkm itself.
pub const SELF_REPO: &str = "369arc/apkm";

/// Version compiled into this binary.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Options for [`self_update`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelfUpdateOpts {
    /// Only report what would happen; never download or replace anything.
    pub check: bool,
    /// Replace the binary even when the latest release is equal to or older
    /// than the running version.
    pub force: bool,
}

/// Target binary path: `APKM_SELF_EXE` (test-only seam) or the running binary.
///
/// `APKM_SELF_EXE` exists only so hermetic integration tests can point the
/// replacement at a scratch file instead of the test harness binary.
pub fn target_path() -> Result<PathBuf> {
    if let Some(v) = std::env::var_os("APKM_SELF_EXE") {
        if !v.is_empty() {
            return Ok(PathBuf::from(v));
        }
    }
    std::env::current_exe().context("resolve path of the running apkm binary")
}

/// Release asset suffix for a Rust target architecture.
pub fn arch_suffix_for(arch: &str) -> Option<&'static str> {
    match arch {
        "aarch64" => Some("aarch64-linux-android"),
        // Accepted so a hermetic test can run on an x86_64 desktop host; a
        // release without such an asset fails with the asset list.
        "x86_64" => Some("x86_64-linux-android"),
        _ => None,
    }
}

pub fn current_arch_suffix() -> Result<&'static str> {
    arch_suffix_for(std::env::consts::ARCH).ok_or_else(|| {
        anyhow!(
            "unsupported architecture '{}': no apkm release asset is published for it",
            std::env::consts::ARCH
        )
    })
}

/// Release version from a tag: strip one leading `v`/`V`.
pub fn release_version(tag: &str) -> Result<String> {
    let t = tag.trim();
    let t = t
        .strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t);
    if t.is_empty() || parse_numeric_version(t).is_none() {
        bail!("release tag '{}' has no numeric version", tag);
    }
    Ok(t.to_string())
}

/// Compare two version strings as numeric dotted tuples (like `version.rs`).
pub fn compare_versions(a: &str, b: &str) -> Result<Ordering> {
    let pa = parse_numeric_version(a).ok_or_else(|| anyhow!("cannot parse version '{}'", a))?;
    let pb = parse_numeric_version(b).ok_or_else(|| anyhow!("cannot parse version '{}'", b))?;
    Ok(cmp_numeric(&pa, &pb))
}

fn asset_matches(name: &str, suffix: &str) -> bool {
    if name == "SHA256SUMS" {
        return false;
    }
    let Some(rest) = name.strip_prefix("apkm-") else {
        return false;
    };
    let tail = format!("-{}", suffix);
    match rest.strip_suffix(&tail) {
        Some(ver) => !ver.is_empty(),
        None => false,
    }
}

fn select_asset<'a>(ctx: &Ctx, release: &'a Release, suffix: &str) -> Result<&'a AssetInfo> {
    if let Some(a) = release
        .assets
        .iter()
        .find(|a| asset_matches(&a.name, suffix))
    {
        return Ok(a);
    }
    let names: Vec<String> = release
        .assets
        .iter()
        .map(|a| ctx.redact(&a.name).replace(['\n', '\r'], " "))
        .collect();
    let list = if names.is_empty() {
        "release has no assets".to_string()
    } else {
        format!("assets: {}", names.join(", "))
    };
    bail!(
        "no release asset matching apkm-*-{} for {} in release {} ({})",
        suffix,
        SELF_REPO,
        release.tag_name,
        list
    )
}

/// Parse a `sha256sum`-style file and return the lowercase hex digest for
/// `asset_name`.
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Result<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let name = name.strip_prefix('*').unwrap_or(name);
        let name = name.strip_prefix("./").unwrap_or(name);
        if name != asset_name {
            continue;
        }
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "malformed sha256 entry for '{}' in SHA256SUMS: '{}'",
                asset_name,
                hash
            );
        }
        return Ok(hash.to_ascii_lowercase());
    }
    bail!("SHA256SUMS does not contain an entry for '{}'", asset_name)
}

/// Whether `--version` output reports `apkm <version>` (with a boundary after
/// the version so `0.3.1` does not match `0.3.10`).
pub fn version_output_matches(text: &str, version: &str) -> bool {
    let needle = format!("apkm {}", version);
    let mut rest = text;
    while let Some(pos) = rest.find(&needle) {
        let after = &rest[pos + needle.len()..];
        let boundary = after
            .chars()
            .next()
            .map(|c| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
            .unwrap_or(true);
        if boundary {
            return true;
        }
        rest = after;
    }
    false
}

fn replace_error(target: &Path, asset_name: &str, reason: &str) -> anyhow::Error {
    anyhow!(
        "cannot replace {}: {}; update manually by copying {} to {}",
        target.display(),
        reason,
        asset_name,
        target.display()
    )
}

/// Check that the replacement target and its directory are writable. Returns a
/// short human-readable failure reason.
fn writable_problem(target: &Path) -> std::result::Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let meta = fs::metadata(target).map_err(|e| match e.kind() {
        ErrorKind::NotFound => "target binary does not exist".to_string(),
        ErrorKind::PermissionDenied => format!("permission denied ({})", e),
        _ => format!("{}", e),
    })?;
    if !meta.is_file() {
        return Err("target is not a regular file".to_string());
    }
    if meta.permissions().readonly() {
        return Err("permission denied (target file is not writable)".to_string());
    }
    let pmeta = fs::metadata(parent)
        .map_err(|e| format!("cannot read directory {}: {}", parent.display(), e))?;
    if !pmeta.is_dir() {
        return Err(format!("parent {} is not a directory", parent.display()));
    }
    if pmeta.permissions().readonly() {
        return Err("permission denied (target directory is not writable)".to_string());
    }
    Ok(())
}

/// Whether `apkm doctor` should report the self-update target as writable.
pub fn target_writable(target: &Path) -> bool {
    writable_problem(target).is_ok()
}

fn require_writable(target: &Path, asset_name: &str) -> Result<()> {
    writable_problem(target).map_err(|why| replace_error(target, asset_name, &why))
}

fn take_ui(ctx: &mut Ctx) -> Ui {
    std::mem::replace(&mut ctx.ui, Ui::sink())
}

fn fetch_sha256sums(
    ctx: &mut Ctx,
    release: &Release,
    asset: &AssetInfo,
    tmp_dir: &Path,
) -> Result<String> {
    let sums = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| {
            anyhow!(
                "no sha256 digest in release metadata for '{}' and release {} has no SHA256SUMS asset; refusing to replace apkm without integrity verification",
                asset.name,
                release.tag_name
            )
        })?;
    let policy = http::DownloadPolicy::github();
    let dest = tmp_dir.join("SHA256SUMS");
    let mut ui = take_ui(ctx);
    let dl = http::download(
        ctx,
        &sums.url,
        &dest,
        sums.size.filter(|s| *s > 0),
        &mut ui,
        "SHA256SUMS",
        &release.tag_name,
        &policy,
    );
    ctx.ui = ui;
    let dl = dl.map_err(|e| anyhow!("{}", ctx.redact(&format!("{:#}", e))))?;
    if let Some(size) = sums.size.filter(|s| *s > 0) {
        if dl.size != size {
            bail!(
                "size mismatch for 'SHA256SUMS': release metadata says {} bytes, downloaded {} bytes",
                size,
                dl.size
            );
        }
    }
    let text = fs::read_to_string(&dest).with_context(|| format!("read {}", dest.display()))?;
    parse_sha256sums(&text, &asset.name)
}

fn replace_binary(
    ctx: &mut Ctx,
    target: &Path,
    current_version: &str,
    asset_name: &str,
    new_bin: &Path,
) -> Result<PathBuf> {
    let backup_dir = ctx.env.backups_dir().join("self");
    fs::create_dir_all(&backup_dir)
        .with_context(|| format!("create backup directory {}", backup_dir.display()))?;
    let backup = backup_dir.join(format!("apkm-{}", current_version));
    fs::copy(target, &backup)
        .with_context(|| format!("back up {} to {}", target.display(), backup.display()))?;
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod 755 {}", backup.display()))?;

    ctx.ui.step("Installing new binary");
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "apkm".to_string());
    let tmp = parent.join(format!(".{}.new.{}", name, std::process::id()));
    let result = (|| -> Result<()> {
        fs::copy(new_bin, &tmp).map_err(|e| {
            let why = if e.kind() == ErrorKind::PermissionDenied {
                format!("permission denied ({})", e)
            } else {
                format!("{}", e)
            };
            replace_error(target, asset_name, &why)
        })?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
            .map_err(|e| replace_error(target, asset_name, &format!("{}", e)))?;
        fs::rename(&tmp, target)
            .map_err(|e| replace_error(target, asset_name, &format!("{}", e)))?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(backup)
}

fn download_and_replace(
    ctx: &mut Ctx,
    target: &Path,
    current_version: &str,
    release: &Release,
    latest_version: &str,
    asset: &AssetInfo,
    tmp_dir: &Path,
) -> Result<u8> {
    let policy = http::DownloadPolicy::github();
    let dest = tmp_dir.join("apkm-download");
    let mut ui = take_ui(ctx);
    let dl = http::download(
        ctx,
        &asset.url,
        &dest,
        asset.size.filter(|s| *s > 0),
        &mut ui,
        "apkm",
        &release.tag_name,
        &policy,
    );
    ctx.ui = ui;
    let dl = dl.map_err(|e| anyhow!("{}", ctx.redact(&format!("{:#}", e))))?;

    ctx.ui.step("Verifying");
    let check = github::verify_asset_digest(
        &asset.name,
        asset.size.unwrap_or(0),
        asset.digest.as_deref(),
        &dl.sha256,
        dl.size,
    )
    .map_err(|e| anyhow!("{}", ctx.redact(&format!("{:#}", e))))?;
    match &check {
        github::DigestCheck::Verified => {
            ctx.ui.check(true, "digest sha256");
            ctx.log(&format!(
                "self-update: {} verified by release sha256 digest",
                asset.name
            ));
        }
        github::DigestCheck::NoDigest | github::DigestCheck::Unsupported(_) => {
            if let github::DigestCheck::Unsupported(d) = &check {
                ctx.log(&format!(
                    "self-update: unsupported release digest '{}' for {}; checking SHA256SUMS",
                    d, asset.name
                ));
            }
            let expected = fetch_sha256sums(ctx, release, asset, tmp_dir)?;
            if expected != dl.sha256.to_ascii_lowercase() {
                bail!(
                    "digest mismatch for '{}': SHA256SUMS says {}, downloaded sha256 is {}",
                    asset.name,
                    expected,
                    dl.sha256
                );
            }
            ctx.ui.check(true, "digest sha256 (SHA256SUMS)");
            ctx.log(&format!(
                "self-update: {} verified by SHA256SUMS",
                asset.name
            ));
        }
    }

    // Pre-replace sanity: the downloaded file must be executable and report
    // the expected version before the target binary is touched.
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod 755 {}", dest.display()))?;
    ctx.ui.step("Checking the new binary");
    let argv = vec![dest.to_string_lossy().into_owned(), "--version".to_string()];
    let out =
        proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(15))).map_err(|e| {
            anyhow!(
                "new binary --version check failed: {}; refusing to replace {}",
                ctx.redact(&format!("{:#}", e)),
                target.display()
            )
        })?;
    let text = out.combined_lossy();
    if out.timed_out {
        bail!(
            "new binary --version timed out; refusing to replace {}",
            target.display()
        );
    }
    if !out.success || !version_output_matches(&text, latest_version) {
        let got: String = ctx
            .redact(text.trim())
            .chars()
            .take(120)
            .collect::<String>();
        bail!(
            "new binary --version check failed: expected 'apkm {}', got '{}' (exit {:?}); refusing to replace {}",
            latest_version,
            got,
            out.code,
            target.display()
        );
    }
    ctx.ui
        .check(true, &format!("new binary reports apkm {}", latest_version));

    require_writable(target, &asset.name)?;
    let backup = replace_binary(ctx, target, current_version, &asset.name, &dest)?;
    ctx.ui
        .check(true, &format!("replaced {}", target.display()));
    ctx.ui.success(&format!(
        "Updated apkm {} → {}",
        current_version, latest_version
    ));
    ctx.ui.data(&format!("Backup: {}", backup.display()));
    ctx.log(&format!(
        "self-update: updated apkm {} -> {} from {} (backup {})",
        current_version,
        latest_version,
        asset.name,
        backup.display()
    ));
    Ok(0)
}

/// Check GitHub for the latest release and (unless `opts.check`) replace
/// `target` with the matching binary.
pub fn self_update(
    ctx: &mut Ctx,
    target: &Path,
    current_version: &str,
    opts: SelfUpdateOpts,
) -> Result<u8> {
    let suffix = current_arch_suffix()?;
    ctx.ui.step("Checking for apkm updates...");
    let release = github::fetch_latest_release(ctx, SELF_REPO)?;
    let latest_version = release_version(&release.tag_name)?;
    let ord = compare_versions(&latest_version, current_version)?;

    if opts.check {
        match ord {
            Ordering::Greater => {
                let asset = select_asset(ctx, &release, suffix)?;
                let size = asset
                    .size
                    .filter(|s| *s > 0)
                    .map(format_size)
                    .unwrap_or_else(|| "unknown size".to_string());
                ctx.ui.data(&format!(
                    "apkm {} → {} available ({}, {}, {})",
                    current_version, latest_version, release.tag_name, asset.name, size
                ));
            }
            Ordering::Equal => {
                ctx.ui
                    .data(&format!("apkm {} is up to date", current_version));
            }
            Ordering::Less => {
                ctx.ui.data(&format!(
                    "installed apkm {} is newer than the latest release {}; nothing to do",
                    current_version, release.tag_name
                ));
            }
        }
        ctx.log(&format!(
            "self-update: check: latest {} (installed {})",
            release.tag_name, current_version
        ));
        return Ok(0);
    }

    match ord {
        Ordering::Greater => {}
        Ordering::Equal if !opts.force => {
            ctx.ui
                .data(&format!("apkm {} is up to date", current_version));
            return Ok(0);
        }
        Ordering::Less if !opts.force => {
            ctx.ui.data(&format!(
                "installed apkm {} is newer than the latest release {}; nothing to do",
                current_version, release.tag_name
            ));
            return Ok(0);
        }
        Ordering::Less => {
            let msg = format!(
                "warning: installed apkm {} is newer than the latest release {}; forcing downgrade",
                current_version, release.tag_name
            );
            ctx.ui.warn(&msg);
            ctx.log(&msg);
        }
        Ordering::Equal => {}
    }

    let asset = select_asset(ctx, &release, suffix)?;
    require_writable(target, &asset.name)?;
    let tmp_dir = make_temp_dir(&ctx.env.cache_tmp_dir(), "self-update")?;
    let res = download_and_replace(
        ctx,
        target,
        current_version,
        &release,
        &latest_version,
        asset,
        &tmp_dir,
    );
    let _ = fs::remove_dir_all(&tmp_dir);
    res
}

/// CLI entry point for `apkm self-update`.
pub fn cmd_self_update(ctx: &mut Ctx, check: bool, force: bool) -> Result<u8> {
    let target = target_path()?;
    self_update(
        ctx,
        &target,
        CURRENT_VERSION,
        SelfUpdateOpts { check, force },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_tag_comparison() {
        assert_eq!(release_version("v0.3.1").unwrap(), "0.3.1");
        assert_eq!(release_version("0.3.0").unwrap(), "0.3.0");
        assert!(release_version("latest").is_err());
        assert_eq!(
            compare_versions("0.3.1", "0.2.2").unwrap(),
            Ordering::Greater
        );
        assert_eq!(compare_versions("0.3", "0.3.0").unwrap(), Ordering::Equal);
        assert_eq!(compare_versions("0.2.2", "0.3.0").unwrap(), Ordering::Less);
    }

    #[test]
    fn asset_glob_matches_only_binary() {
        assert!(asset_matches(
            "apkm-v0.3.1-aarch64-linux-android",
            "aarch64-linux-android"
        ));
        assert!(!asset_matches("SHA256SUMS", "aarch64-linux-android"));
        assert!(!asset_matches(
            "apkm-v0.3.1-aarch64-linux-android.sig",
            "aarch64-linux-android"
        ));
        assert!(!asset_matches(
            "apkm-v0.3.1-x86_64-linux-android",
            "aarch64-linux-android"
        ));
        assert!(!asset_matches(
            "apkm--aarch64-linux-android",
            "aarch64-linux-android"
        ));
    }

    #[test]
    fn sha256sums_parsing() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("# comment\n{a}  apkm-v0.3.1-aarch64-linux-android\n{b} *other\n");
        assert_eq!(
            parse_sha256sums(&text, "apkm-v0.3.1-aarch64-linux-android").unwrap(),
            a
        );
        assert_eq!(
            parse_sha256sums(&text, "other").unwrap(),
            b.to_ascii_lowercase()
        );
        let err = parse_sha256sums(&text, "missing").unwrap_err();
        assert!(err.to_string().contains("does not contain"), "{err}");
        let bad = "zz  apkm-v0.3.1-aarch64-linux-android\n";
        assert!(parse_sha256sums(bad, "apkm-v0.3.1-aarch64-linux-android").is_err());
    }

    #[test]
    fn version_output_boundary() {
        assert!(version_output_matches("apkm 0.3.1\n", "0.3.1"));
        assert!(version_output_matches("noise\napkm 0.3.1 (abc)\n", "0.3.1"));
        assert!(!version_output_matches("apkm 0.3.10\n", "0.3.1"));
        assert!(!version_output_matches("apkm 0.3.2\n", "0.3.1"));
        assert!(!version_output_matches("apkm 0.3.1\n", "0.3.10"));
    }
}
