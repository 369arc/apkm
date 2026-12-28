//! Device queries: SDK/ABIs, installed packages, APK paths, installed version
//! and certificate. With the `mock` backend all queries are served from
//! `<data>/mock_device.json` so tests stay hermetic.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::apk::{run_aapt2_badging, Badging};
use crate::context::Ctx;
use crate::model::{MockDevice, MockPackage};
use crate::proc::{self, RunOpts};
use crate::signing;
use crate::util::atomic_write;

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub sdk: u32,
    pub abis: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstalledPkg {
    pub version_code: Option<i64>,
}

pub fn load_mock(ctx: &Ctx) -> Result<MockDevice> {
    let path = ctx.env.mock_device_path();
    let text = std::fs::read_to_string(&path).map_err(|e| {
        anyhow!(
            "mock backend: cannot read mock device state {}: {}",
            path.display(),
            e
        )
    })?;
    let dev: MockDevice = serde_json::from_str(&text)
        .with_context(|| format!("invalid mock device JSON {}", path.display()))?;
    Ok(dev)
}

pub fn save_mock(ctx: &Ctx, dev: &MockDevice) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(dev)?;
    data.push(b'\n');
    atomic_write(&ctx.env.mock_device_path(), &data)
}

fn getprop(_ctx: &Ctx, prop: &str) -> Result<String> {
    let argv = vec!["getprop".to_string(), prop.to_string()];
    let out = proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(10)))?;
    if !out.success || out.timed_out {
        bail!("getprop {} failed: {}", prop, out.excerpt(200));
    }
    Ok(out.stdout_lossy().trim().to_string())
}

pub fn device_info(ctx: &Ctx) -> Result<DeviceInfo> {
    if ctx.is_mock() {
        let m = load_mock(ctx)?;
        return Ok(DeviceInfo {
            sdk: m.sdk,
            abis: m.abis,
        });
    }
    let sdk_s = getprop(ctx, "ro.build.version.sdk")?;
    let sdk: u32 = sdk_s
        .trim()
        .parse()
        .with_context(|| format!("unexpected ro.build.version.sdk value '{}'", sdk_s))?;
    let abilist = getprop(ctx, "ro.product.cpu.abilist")?;
    let abis: Vec<String> = abilist
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if abis.is_empty() {
        bail!("ro.product.cpu.abilist is empty");
    }
    Ok(DeviceInfo { sdk, abis })
}

/// Parse `pm list packages --show-versioncode` output.
pub fn parse_pm_list(output: &str) -> BTreeMap<String, InstalledPkg> {
    let mut out = BTreeMap::new();
    for line in output.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("package:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let mut version_code = None;
        for p in parts {
            if let Some(v) = p.strip_prefix("versionCode:") {
                version_code = v.parse::<i64>().ok();
            }
        }
        out.insert(name.to_string(), InstalledPkg { version_code });
    }
    out
}

/// List installed packages (`pm list packages --show-versioncode`).
pub fn list_packages(ctx: &Ctx) -> Result<BTreeMap<String, InstalledPkg>> {
    if ctx.is_mock() {
        let m = load_mock(ctx)?;
        return Ok(m
            .packages
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    InstalledPkg {
                        version_code: Some(v.version_code),
                    },
                )
            })
            .collect());
    }
    let argv = vec![
        "pm".to_string(),
        "list".to_string(),
        "packages".to_string(),
        "--show-versioncode".to_string(),
    ];
    let out = proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(60)))?;
    if !out.success || out.timed_out {
        bail!(
            "`pm list packages --show-versioncode` failed: {}",
            out.excerpt(300)
        );
    }
    let text = out.stdout_lossy();
    let map = parse_pm_list(&text);
    if map.is_empty() {
        bail!(
            "`pm list packages` returned no packages: {}",
            out.excerpt(200)
        );
    }
    Ok(map)
}

/// Parse `pm path <pkg>` output; base.apk first, then splits.
pub fn parse_pm_paths(output: &str) -> Vec<PathBuf> {
    let mut base: Option<PathBuf> = None;
    let mut others: Vec<PathBuf> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("package:") {
            let p = PathBuf::from(path);
            if p.file_name().map(|n| n == "base.apk").unwrap_or(false) {
                if base.is_none() {
                    base = Some(p);
                } else {
                    others.push(p);
                }
            } else {
                others.push(p);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(b) = base {
        out.push(b);
    }
    out.extend(others);
    out
}

/// Paths of installed APKs (base first, splits after).
pub fn package_paths(ctx: &Ctx, pkg: &str) -> Result<Vec<PathBuf>> {
    if ctx.is_mock() {
        let m = load_mock(ctx)?;
        let Some(p) = m.packages.get(pkg) else {
            bail!("package '{}' is not installed", pkg);
        };
        let mut out = Vec::new();
        if let Some(b) = &p.base_apk {
            out.push(b.clone());
        }
        out.extend(p.splits.iter().cloned());
        if out.is_empty() {
            bail!("mock package '{}' has no APK files", pkg);
        }
        return Ok(out);
    }
    let argv = vec!["pm".to_string(), "path".to_string(), pkg.to_string()];
    let out = proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(60)))?;
    let paths = parse_pm_paths(&out.stdout_lossy());
    if paths.is_empty() {
        bail!(
            "package '{}' is not installed ({})",
            pkg,
            ctx.redact(&out.excerpt(200))
        );
    }
    Ok(paths)
}

/// Installed (versionCode, versionName) for a package.
pub fn installed_version(ctx: &Ctx, pkg: &str) -> Result<(i64, Option<String>)> {
    if ctx.is_mock() {
        let m = load_mock(ctx)?;
        let Some(p) = m.packages.get(pkg) else {
            bail!("package '{}' is not installed", pkg);
        };
        return Ok((p.version_code, p.version_name.clone()));
    }
    let paths = package_paths(ctx, pkg)?;
    let b: Badging = run_aapt2_badging(ctx, &paths[0])?;
    Ok((b.version_code, b.version_name))
}

/// SHA-256 of the signing certificate of the installed base APK.
pub fn installed_cert(ctx: &Ctx, pkg: &str) -> Result<String> {
    if ctx.is_mock() {
        let m = load_mock(ctx)?;
        let Some(p) = m.packages.get(pkg) else {
            bail!("package '{}' is not installed", pkg);
        };
        return p
            .cert_sha256
            .clone()
            .ok_or_else(|| anyhow!("mock package '{}' has no cert_sha256", pkg));
    }
    let paths = package_paths(ctx, pkg)?;
    signing::cert_sha256_from_file(&paths[0])
        .with_context(|| format!("read installed APK signature for {}", pkg))
}

/// Update mock device state for a simulated install (used by the mock backend).
pub fn mock_install(
    ctx: &Ctx,
    pkg: &str,
    version_code: i64,
    version_name: Option<String>,
    cert_sha256: String,
    files: &[PathBuf],
) -> Result<()> {
    let mut dev = load_mock(ctx)?;
    let dir = ctx
        .env
        .mock_apk_dir()
        .join(pkg)
        .join(version_code.to_string());
    std::fs::create_dir_all(&dir)?;
    let mut copied = Vec::new();
    for (i, src) in files.iter().enumerate() {
        let name = if i == 0 {
            "base.apk".to_string()
        } else {
            src.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("split_{}.apk", i))
        };
        let dst = dir.join(name);
        std::fs::copy(src, &dst)
            .with_context(|| format!("mock copy {} -> {}", src.display(), dst.display()))?;
        copied.push(dst);
    }
    let base = copied.first().cloned();
    let splits = copied.into_iter().skip(1).collect();
    dev.packages.insert(
        pkg.to_string(),
        MockPackage {
            version_code,
            version_name,
            cert_sha256: Some(cert_sha256),
            base_apk: base,
            splits,
        },
    );
    save_mock(ctx, &dev)
}

/// Test seam: override the versionCode reported by the simulated device after
/// a mock install (used to exercise post-install verification failures).
pub fn mock_override_version(ctx: &Ctx, pkg: &str, version_code: i64) -> Result<()> {
    let mut dev = load_mock(ctx)?;
    if let Some(p) = dev.packages.get_mut(pkg) {
        p.version_code = version_code;
        save_mock(ctx, &dev)?;
    }
    Ok(())
}

/// Remove a package from mock device state (used by the mock backend).
pub fn mock_uninstall(ctx: &Ctx, pkg: &str) -> Result<()> {
    let mut dev = load_mock(ctx)?;
    dev.packages.remove(pkg);
    save_mock(ctx, &dev)?;
    let dir = ctx.env.mock_apk_dir().join(pkg);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pm_list_parsing() {
        let out = "package:com.termux versionCode:1002\n\
package:moe.shizuku.privileged.api versionCode:1086\n\
package:com.example.noversion\n";
        let map = parse_pm_list(out);
        assert_eq!(map.len(), 3);
        assert_eq!(map["com.termux"].version_code, Some(1002));
        assert_eq!(map["moe.shizuku.privileged.api"].version_code, Some(1086));
        assert_eq!(map["com.example.noversion"].version_code, None);
    }

    #[test]
    fn pm_path_parsing_orders_base_first() {
        let out = "package:/data/app/x/split_config.arm64_v8a.apk\n\
package:/data/app/x/base.apk\n\
package:/data/app/x/split_config.xxhdpi.apk\n";
        let paths = parse_pm_paths(out);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/data/app/x/base.apk"),
                PathBuf::from("/data/app/x/split_config.arm64_v8a.apk"),
                PathBuf::from("/data/app/x/split_config.xxhdpi.apk")
            ]
        );
        let only_split = parse_pm_paths("package:/data/app/x/foo.apk\n");
        assert_eq!(only_split, vec![PathBuf::from("/data/app/x/foo.apk")]);
        assert!(parse_pm_paths("").is_empty());
    }
}
