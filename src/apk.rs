//! `aapt2 dump badging` parsing, APK-set validation, archive (`.apks`/`.xapk`)
//! extraction and ABI filtering.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::catalog::App;
use crate::context::Ctx;
use crate::device::DeviceInfo;
use crate::proc::{self, RunOpts};
use crate::signing;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Badging {
    pub package: String,
    pub version_code: i64,
    pub version_name: Option<String>,
    pub min_sdk: Option<u32>,
    pub target_sdk: Option<u32>,
    pub native_codes: Vec<String>,
    pub split: Option<String>,
    pub label: Option<String>,
}

fn attr_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"([A-Za-z0-9_]+)='([^']*)'").unwrap())
}

fn quoted_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"'([^']*)'").unwrap())
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    attr_regex()
        .captures_iter(s)
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect()
}

fn first_int(s: &str) -> Option<u32> {
    let cap = Regex::new(r"(\d+)").ok()?.captures(s)?;
    cap[1].parse::<u32>().ok()
}

/// Parse the textual output of `aapt2 dump badging`.
pub fn parse_badging(text: &str) -> Result<Badging> {
    let mut package: Option<String> = None;
    let mut version_code: Option<i64> = None;
    let mut version_name: Option<String> = None;
    let mut min_sdk: Option<u32> = None;
    let mut target_sdk: Option<u32> = None;
    let mut native_codes: Vec<String> = Vec::new();
    let mut split: Option<String> = None;
    let mut label: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if let Some(rest) = line.strip_prefix("package:") {
            for (k, v) in parse_attrs(rest) {
                match k.as_str() {
                    "name" => package = Some(v),
                    "versionCode" => {
                        version_code = Some(
                            v.parse::<i64>()
                                .with_context(|| format!("invalid versionCode '{}'", v))?,
                        )
                    }
                    "versionName" if !v.is_empty() => version_name = Some(v),
                    "split" if !v.is_empty() => split = Some(v),
                    _ => {}
                }
            }
        } else if let Some(rest) = line.strip_prefix("minSdkVersion:") {
            min_sdk = first_int(rest);
        } else if let Some(rest) = line.strip_prefix("targetSdkVersion:") {
            target_sdk = first_int(rest);
        } else if let Some(rest) = line.strip_prefix("native-code:") {
            native_codes = quoted_regex()
                .captures_iter(rest)
                .map(|c| c[1].to_string())
                .filter(|s| !s.is_empty())
                .collect();
        } else if let Some(rest) = line.strip_prefix("application-label:") {
            label = quoted_regex().captures(rest).map(|c| c[1].to_string());
        }
    }

    let package = package.ok_or_else(|| anyhow!("badging has no package name"))?;
    let version_code = version_code.ok_or_else(|| anyhow!("badging has no versionCode"))?;
    Ok(Badging {
        package,
        version_code,
        version_name,
        min_sdk,
        target_sdk,
        native_codes,
        split,
        label,
    })
}

/// Run `aapt2 dump badging <apk>` through the system `aapt2`.
pub fn run_aapt2_badging(ctx: &Ctx, apk: &Path) -> Result<Badging> {
    let bin = ctx.aapt2().ok_or_else(|| {
        anyhow!("aapt2 not found in PATH (install the Termux `aapt2` package or set APKPM_AAPT2)")
    })?;
    let argv = vec![
        bin.to_string_lossy().into_owned(),
        "dump".to_string(),
        "badging".to_string(),
        apk.to_string_lossy().into_owned(),
    ];
    let out = proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(60)))?;
    if !out.success {
        let excerpt = ctx.redact(&out.excerpt(300));
        bail!(
            "aapt2 dump badging failed for {}: {}",
            apk.display(),
            excerpt
        );
    }
    parse_badging(&out.stdout_lossy())
        .with_context(|| format!("parse aapt2 badging for {}", apk.display()))
}

/// Normalize an ABI string for split-name matching (`arm64-v8a` -> `arm64_v8a`).
pub fn normalize_abi(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace('-', "_")
}

const ABI_TOKENS: [&str; 4] = ["arm64_v8a", "armeabi_v7a", "x86_64", "x86"];

/// Return the ABI token found in an entry name, if any (longest token first).
pub fn abi_token_in_name(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase().replace('-', "_");
    // Check longer tokens first so `x86_64` is not reported as `x86`.
    for tok in ABI_TOKENS {
        if let Some(pos) = lower.find(tok) {
            let before_ok = pos == 0 || !lower.as_bytes()[pos - 1].is_ascii_alphanumeric();
            let after_idx = pos + tok.len();
            let after_ok =
                after_idx >= lower.len() || !lower.as_bytes()[after_idx].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return Some(tok);
            }
        }
    }
    None
}

/// Extract APKs from a `.apks`/`.xapk` archive, dropping ABI splits that do not
/// match the device ABIs (and keeping base + non-ABI splits).
pub fn extract_apk_archive(
    archive: &Path,
    out_dir: &Path,
    device_abis: &[String],
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(out_dir).with_context(|| format!("create dir {}", out_dir.display()))?;
    let file =
        File::open(archive).with_context(|| format!("open archive {}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| anyhow!("cannot open archive {} as zip: {}", archive.display(), e))?;
    let supported: BTreeSet<String> = device_abis.iter().map(|a| normalize_abi(a)).collect();
    let mut out = Vec::new();
    let mut skipped_abi = Vec::new();
    let mut total_written: u64 = 0;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| anyhow!("zip entry {}: {}", i, e))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let base = name.rsplit('/').next().unwrap_or(&name).to_string();
        if !base.to_ascii_lowercase().ends_with(".apk") {
            continue;
        }
        if let Some(tok) = abi_token_in_name(&base) {
            if !supported.contains(tok) {
                skipped_abi.push(base);
                continue;
            }
        }
        let safe = base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        if safe.is_empty() || safe.starts_with('.') {
            bail!("unsafe archive entry name '{}'", base);
        }
        let dest = out_dir.join(&safe);
        if dest.exists() {
            bail!(
                "duplicate APK name '{}' in archive {}",
                base,
                archive.display()
            );
        }
        let mut f = File::create(&dest).with_context(|| format!("create {}", dest.display()))?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_written += n as u64;
            if total_written > 1024 * 1024 * 1024 {
                bail!("archive {} expands to more than 1 GiB", archive.display());
            }
            f.write_all(&buf[..n])?;
        }
        out.push(dest);
    }
    if out.is_empty() {
        bail!(
            "archive {} contains no installable APK files{}",
            archive.display(),
            if skipped_abi.is_empty() {
                String::new()
            } else {
                format!(" (skipped ABI splits: {})", skipped_abi.join(", "))
            }
        );
    }
    Ok(out)
}

/// One downloaded asset ready for verification.
#[derive(Debug, Clone)]
pub struct DownloadedAsset {
    pub asset_name: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
    /// True when the release asset digest (`sha256:...`) was present and matched.
    pub digest_verified: bool,
}

#[derive(Debug, Clone)]
pub struct VerifiedSet {
    /// Installation order: base APK first, then splits.
    pub files: Vec<PathBuf>,
    pub badgings: Vec<Badging>,
    /// Badging of the base APK.
    pub base: Badging,
    pub cert_sha256: String,
}

/// Validate downloaded assets as an installable APK set for `app` on `device`:
/// package name, split set consistency, common certificate, minSdk and ABI.
pub fn verify_apk_set(
    ctx: &Ctx,
    app: &App,
    downloads: &[DownloadedAsset],
    device: &DeviceInfo,
) -> Result<VerifiedSet> {
    if downloads.is_empty() {
        bail!("no downloaded assets for app '{}'", app.id);
    }
    let mut apk_files: Vec<PathBuf> = Vec::new();
    for d in downloads {
        let lower = d.asset_name.to_ascii_lowercase();
        if lower.ends_with(".apks") || lower.ends_with(".xapk") {
            let dir = d
                .path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."))
                .join(format!(
                    "extracted-{}",
                    d.path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "archive".into())
                ));
            let extracted = extract_apk_archive(&d.path, &dir, &device.abis)?;
            apk_files.extend(extracted);
        } else if lower.ends_with(".apk") {
            apk_files.push(d.path.clone());
        } else {
            bail!(
                "asset '{}' is not an APK or APK archive (.apk/.apks/.xapk)",
                d.asset_name
            );
        }
    }

    let mut parsed: Vec<(PathBuf, Badging, String)> = Vec::new();
    for f in &apk_files {
        let badging = run_aapt2_badging(ctx, f)?;
        let cert = signing::cert_sha256_from_file(f)
            .with_context(|| format!("read signature of {}", f.display()))?;
        parsed.push((f.clone(), badging, cert));
    }

    // Package name must match the catalog for every APK.
    for (f, b, _) in &parsed {
        if b.package != app.package {
            bail!(
                "package mismatch for {}: catalog expects '{}', APK contains '{}'",
                f.display(),
                app.package,
                b.package
            );
        }
    }
    // Common signing certificate across the whole set.
    let cert_sha256 = parsed[0].2.clone();
    for (_, _, c) in &parsed {
        if *c != cert_sha256 {
            bail!(
                "split APKs have different signing certificates ({} vs {})",
                cert_sha256,
                c
            );
        }
    }
    // Locate the base APK (no `split=` attribute in badging).
    let bases: Vec<usize> = parsed
        .iter()
        .enumerate()
        .filter(|(_, (_, b, _))| b.split.is_none())
        .map(|(i, _)| i)
        .collect();
    if bases.is_empty() {
        bail!(
            "APK set for '{}' has no base APK (all APKs are splits)",
            app.id
        );
    }
    if bases.len() > 1 {
        let names: Vec<String> = bases
            .iter()
            .map(|&i| {
                parsed[i]
                    .0
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        bail!(
            "APK set for '{}' contains multiple base APKs: {}",
            app.id,
            names.join(", ")
        );
    }
    let base_idx = bases[0];
    // Reorder base first (stable for the rest).
    let mut order: Vec<usize> = vec![base_idx];
    order.extend((0..parsed.len()).filter(|i| *i != base_idx));

    let base = parsed[base_idx].1.clone();
    let mut files = Vec::new();
    let mut badgings = Vec::new();
    let mut native_union: BTreeSet<String> = BTreeSet::new();
    for &i in &order {
        let (_, b, _) = &parsed[i];
        for nc in &b.native_codes {
            native_union.insert(nc.clone());
        }
        files.push(parsed[i].0.clone());
        badgings.push(b.clone());
    }

    // minSdk check.
    if let Some(min_sdk) = base.min_sdk {
        if min_sdk > device.sdk {
            bail!(
                "APK requires Android SDK {} but device is SDK {}",
                min_sdk,
                device.sdk
            );
        }
    }
    // ABI check: if any APK carries native code, it must match the device ABI list.
    let device_norm: BTreeSet<String> = device.abis.iter().map(|a| normalize_abi(a)).collect();
    for (_, b, _) in &parsed {
        if !b.native_codes.is_empty() {
            let ok = b
                .native_codes
                .iter()
                .any(|nc| device_norm.contains(&normalize_abi(nc)));
            if !ok {
                bail!(
                    "no compatible ABI: APK supports [{}], device supports [{}]",
                    b.native_codes.join(", "),
                    device.abis.join(", ")
                );
            }
        }
    }

    Ok(VerifiedSet {
        files,
        badgings,
        base,
        cert_sha256,
    })
}

/// ABIs supported by both the APK set (union of native-code entries) and device.
pub fn matched_abis(set: &VerifiedSet, device: &DeviceInfo) -> Vec<String> {
    let device_norm: BTreeSet<String> = device.abis.iter().map(|a| normalize_abi(a)).collect();
    let mut out = Vec::new();
    for b in &set.badgings {
        for nc in &b.native_codes {
            if device_norm.contains(&normalize_abi(nc)) && !out.contains(nc) {
                out.push(nc.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SHIZUKU_BADGING: &str = "package: name='moe.shizuku.privileged.api' versionCode='1086' versionName='13.6.0.r1086.2650830c' platformBuildVersionName='16' platformBuildVersionCode='36' compileSdkVersion='36' compileSdkVersionCodename='16'\n\
sdkVersion:'24'\n\
minSdkVersion:'24'\n\
targetSdkVersion:'36'\n\
uses-permission: name='android.permission.RECEIVE_BOOT_COMPLETED'\n\
application-label:'Shizuku'\n\
application-icon-160:'res/drawable-anydpi-v26/ic_launcher.xml'\n\
launchable-activity: name='moe.shizuku.privileged.api.MainActivity'  label='' icon=''\n\
native-code: 'arm64-v8a' 'armeabi-v7a' 'x86' 'x86_64'\n";

    const SPLIT_BADGING: &str = "package: name='com.example.app' versionCode='5' versionName='1.2.3' split='config.arm64_v8a'\n\
minSdkVersion:'24'\n\
targetSdkVersion:'34'\n\
native-code: 'arm64-v8a'\n";

    const BASE_BADGING: &str =
        "package: name='com.example.app' versionCode='5' versionName='1.2.3'\n\
minSdkVersion:'24'\n\
targetSdkVersion:'34'\n\
application-label:'Example'\n";

    const NODPI_BADGING: &str =
        "package: name='com.example.nodpi' versionCode='7' versionName='0.1'\n\
minSdkVersion:'21'\n\
targetSdkVersion:'33'\n";

    #[test]
    fn parses_full_badging() {
        let b = parse_badging(SHIZUKU_BADGING).unwrap();
        assert_eq!(b.package, "moe.shizuku.privileged.api");
        assert_eq!(b.version_code, 1086);
        assert_eq!(b.version_name.as_deref(), Some("13.6.0.r1086.2650830c"));
        assert_eq!(b.min_sdk, Some(24));
        assert_eq!(b.target_sdk, Some(36));
        assert_eq!(b.label.as_deref(), Some("Shizuku"));
        assert_eq!(b.split, None);
        assert_eq!(
            b.native_codes,
            vec!["arm64-v8a", "armeabi-v7a", "x86", "x86_64"]
        );
    }

    #[test]
    fn parses_split_badging() {
        let b = parse_badging(SPLIT_BADGING).unwrap();
        assert_eq!(b.split.as_deref(), Some("config.arm64_v8a"));
        assert_eq!(b.native_codes, vec!["arm64-v8a"]);
        assert_eq!(b.version_code, 5);
    }

    #[test]
    fn parses_no_native_code() {
        let b = parse_badging(NODPI_BADGING).unwrap();
        assert!(b.native_codes.is_empty());
        assert_eq!(b.min_sdk, Some(21));
        assert_eq!(b.label, None);
        assert_eq!(b.split, None);
    }

    #[test]
    fn badging_errors() {
        assert!(parse_badging("").is_err());
        assert!(parse_badging("minSdkVersion:'24'\n").is_err());
        assert!(parse_badging("package: name='a.b' versionCode='xx'\n").is_err());
        assert!(parse_badging("package: versionCode='1'\n").is_err());
    }

    #[test]
    fn abi_token_detection() {
        assert_eq!(
            abi_token_in_name("split_config.arm64_v8a.apk"),
            Some("arm64_v8a")
        );
        assert_eq!(
            abi_token_in_name("split_config.arm64-v8a.apk"),
            Some("arm64_v8a")
        );
        assert_eq!(
            abi_token_in_name("split_config.armeabi_v7a.apk"),
            Some("armeabi_v7a")
        );
        assert_eq!(abi_token_in_name("split_config.x86_64.apk"), Some("x86_64"));
        assert_eq!(abi_token_in_name("split_config.x86.apk"), Some("x86"));
        assert_eq!(abi_token_in_name("base.apk"), None);
        assert_eq!(abi_token_in_name("split_config.xxhdpi.apk"), None);
        assert_eq!(abi_token_in_name("split_config.en.apk"), None);
        assert_eq!(abi_token_in_name("myx86app.apk"), None);
    }

    #[test]
    fn archive_extraction_filters_abi_and_keeps_base_and_dpi() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "apkpm-arch-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("app.apks");
        {
            let f = File::create(&archive).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for name in [
                "base-master.apk",
                "split_config.arm64_v8a.apk",
                "split_config.x86_64.apk",
                "split_config.xxhdpi.apk",
                "split_config.en.apk",
                "manifest.json",
                "toc.pb",
            ] {
                zw.start_file(name, opts).unwrap();
                zw.write_all(name.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let out_dir = dir.join("out");
        let files = extract_apk_archive(&archive, &out_dir, &["arm64-v8a".into()]).unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "base-master.apk",
                "split_config.arm64_v8a.apk",
                "split_config.xxhdpi.apk",
                "split_config.en.apk"
            ]
        );
        // No matching ABI -> error but base/non-abi kept (so not empty here).
        let out2 = dir.join("out2");
        let files2 = extract_apk_archive(&archive, &out2, &["x86".into()]).unwrap();
        let names2: Vec<String> = files2
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names2.contains(&"base-master.apk".to_string()));
        assert!(!names2
            .iter()
            .any(|n| n.contains("arm64") || n.contains("x86_64")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mock_ctx_needs_no_aapt2_for_badging_parts() {
        // Verify parse_badging is fully offline (no aapt2 dependency).
        let b = parse_badging(BASE_BADGING).unwrap();
        assert_eq!(b.package, "com.example.app");
        assert_eq!(b.version_code, 5);
    }
}
