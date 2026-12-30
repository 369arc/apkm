//! Persistent files in the data directory: `state.json`, `available.json`,
//! release cache and APK backups.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::context::Ctx;
use crate::device;
use crate::model::{Available, BackupMeta, CachedRepo, InstalledRecord, State};
use crate::util::{atomic_write, now_unix};

pub fn load_state(ctx: &Ctx) -> Result<State> {
    let path = ctx.env.state_path();
    match fs::read_to_string(&path) {
        Ok(text) => {
            let st: State = serde_json::from_str(&text)
                .with_context(|| format!("invalid state JSON {}", path.display()))?;
            if st.schema != 1 {
                bail!(
                    "unsupported state schema {} in {}",
                    st.schema,
                    path.display()
                );
            }
            Ok(st)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e).with_context(|| format!("read state {}", path.display())),
    }
}

pub fn save_state(ctx: &Ctx, state: &State) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(state)?;
    data.push(b'\n');
    atomic_write(&ctx.env.state_path(), &data)
}

/// Returns `None` when `<data>/available.json` does not exist yet.
pub fn load_available(ctx: &Ctx) -> Result<Option<Available>> {
    let path = ctx.env.available_path();
    match fs::read_to_string(&path) {
        Ok(text) => {
            let av: Available = serde_json::from_str(&text).with_context(|| {
                format!(
                    "invalid available cache JSON {}; delete or restore this file and rerun `apkm update`",
                    path.display()
                )
            })?;
            if av.schema != 1 {
                bail!(
                    "unsupported available cache schema {} in {}",
                    av.schema,
                    path.display()
                );
            }
            Ok(Some(av))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read available cache {}", path.display())),
    }
}

/// Like [`load_available`] but errors with a hint when the cache is missing.
pub fn load_available_required(ctx: &Ctx) -> Result<Available> {
    load_available(ctx)?.ok_or_else(|| {
        anyhow!(
            "no release cache found ({}); run `apkm update` first",
            ctx.env.available_path().display()
        )
    })
}

pub fn save_available(ctx: &Ctx, av: &Available) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(av)?;
    data.push(b'\n');
    atomic_write(&ctx.env.available_path(), &data)
}

pub fn load_release_cache(ctx: &Ctx, repo: &str) -> Result<Option<CachedRepo>> {
    let path = ctx.env.release_cache_path(repo);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let c: CachedRepo = serde_json::from_str(&text)
                .with_context(|| format!("invalid release cache {}", path.display()))?;
            Ok(Some(c))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read release cache {}", path.display())),
    }
}

pub fn save_release_cache(ctx: &Ctx, cache: &CachedRepo) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(cache)?;
    data.push(b'\n');
    atomic_write(&ctx.env.release_cache_path(&cache.repo), &data)
}

pub fn record_installed(
    state: &mut State,
    pkg: &str,
    cert_sha256: &str,
    version_code: i64,
    version_name: Option<&str>,
    release_tag: Option<&str>,
    app_id: Option<&str>,
) {
    state.installed.insert(
        pkg.to_string(),
        InstalledRecord {
            cert_sha256: cert_sha256.to_string(),
            version_code,
            version_name: version_name.map(|s| s.to_string()),
            release_tag: release_tag.map(|s| s.to_string()),
            app_id: app_id.map(|s| s.to_string()),
            updated_at: now_unix(),
        },
    );
}

// ---- backups -----------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BackupEntry {
    pub version_code: i64,
    pub dir: PathBuf,
    pub meta: BackupMeta,
}

pub fn backup_dir(ctx: &Ctx, pkg: &str, version_code: i64) -> PathBuf {
    ctx.env
        .backups_dir()
        .join(pkg)
        .join(version_code.to_string())
}

/// Copy installed base + split APKs and write `meta.json`.
pub fn create_backup(ctx: &Ctx, pkg: &str, app_id: Option<&str>) -> Result<BackupMeta> {
    let paths = device::package_paths(ctx, pkg)?;
    let (version_code, version_name) = device::installed_version(ctx, pkg)?;
    let cert_sha256 = device::installed_cert(ctx, pkg).ok();
    let dir = backup_dir(ctx, pkg, version_code);
    fs::create_dir_all(&dir).with_context(|| format!("create backup dir {}", dir.display()))?;
    let mut files = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    for (i, src) in paths.iter().enumerate() {
        let base_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("apk-{}.apk", i));
        let mut name = base_name.clone();
        if used.contains(&name) {
            name = format!("{}-{}", i, base_name);
        }
        used.insert(name.clone());
        let dst = dir.join(&name);
        fs::copy(src, &dst)
            .with_context(|| format!("copy backup {} -> {}", src.display(), dst.display()))?;
        files.push(name);
    }
    let meta = BackupMeta {
        package: pkg.to_string(),
        version_code,
        version_name,
        cert_sha256,
        created_at: now_unix(),
        files,
        app_id: app_id.map(|s| s.to_string()),
    };
    let mut data = serde_json::to_vec_pretty(&meta)?;
    data.push(b'\n');
    atomic_write(&dir.join("meta.json"), &data)?;
    Ok(meta)
}

/// List valid backups for a package sorted by versionCode ascending.
pub fn list_backups(ctx: &Ctx, pkg: &str) -> Result<Vec<BackupEntry>> {
    let root = ctx.env.backups_dir().join(pkg);
    let mut out = Vec::new();
    let rd = match fs::read_dir(&root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e).with_context(|| format!("read backup dir {}", root.display())),
    };
    for entry in rd {
        let entry = entry?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(vc) = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.parse::<i64>().ok())
        else {
            continue;
        };
        let meta_path = dir.join("meta.json");
        let text = match fs::read_to_string(&meta_path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let meta: BackupMeta = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(_) => continue,
        };
        out.push(BackupEntry {
            version_code: vc,
            dir,
            meta,
        });
    }
    out.sort_by_key(|b| b.version_code);
    Ok(out)
}

/// Resolve backup APK paths (base first). Every `meta.files` entry must be a
/// flat relative file name: absolute paths, `..`, `.`, backslashes and nested
/// separators are rejected before any file is read.
pub fn backup_apk_paths(entry: &BackupEntry) -> Result<Vec<PathBuf>> {
    let mut base = Vec::new();
    let mut others = Vec::new();
    for f in &entry.meta.files {
        let flat = !f.is_empty()
            && f != "."
            && f != ".."
            && !f.contains('/')
            && !f.contains('\\')
            && !f.contains('\0')
            && Path::new(f).components().count() == 1;
        if !flat {
            bail!(
                "invalid backup file name '{}' in {} (must be a flat file name)",
                f,
                entry.dir.join("meta.json").display()
            );
        }
        let p = entry.dir.join(f);
        if Path::new(f)
            .file_name()
            .map(|n| n == "base.apk")
            .unwrap_or(false)
        {
            base.push(p);
        } else {
            others.push(p);
        }
    }
    base.extend(others);
    Ok(base)
}

/// Lookup helpers shared by commands.
pub fn find_backup(ctx: &Ctx, pkg: &str, version_code: Option<i64>) -> Result<BackupEntry> {
    let backups = list_backups(ctx, pkg)?;
    if backups.is_empty() {
        bail!("no backups found for {}", pkg);
    }
    if let Some(vc) = version_code {
        return backups
            .into_iter()
            .find(|b| b.version_code == vc)
            .ok_or_else(|| anyhow!("no backup for {} with versionCode {}", pkg, vc));
    }
    let installed_vc = device::installed_version(ctx, pkg).ok().map(|(v, _)| v);
    // Most recently created backup that is not the currently installed version.
    let mut candidates: Vec<&BackupEntry> = backups
        .iter()
        .filter(|b| Some(b.version_code) != installed_vc)
        .collect();
    if candidates.is_empty() {
        candidates = backups.iter().collect();
    }
    candidates
        .into_iter()
        .max_by_key(|b| b.meta.created_at)
        .cloned()
        .ok_or_else(|| anyhow!("no backups found for {}", pkg))
}

pub fn installed_map(state: &State) -> &BTreeMap<String, InstalledRecord> {
    &state.installed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup_entry(files: &[&str]) -> BackupEntry {
        BackupEntry {
            version_code: 1,
            dir: PathBuf::from("/tmp/backup-pkg/1"),
            meta: BackupMeta {
                package: "com.example".into(),
                version_code: 1,
                version_name: None,
                cert_sha256: None,
                created_at: 1,
                files: files.iter().map(|s| s.to_string()).collect(),
                app_id: None,
            },
        }
    }

    #[test]
    fn backup_paths_reject_traversal_and_nested_paths() {
        for bad in [
            &["../x.apk"][..],
            &["/abs/base.apk"][..],
            &["sub/x.apk"][..],
            &["."][..],
            &[".."][..],
            &[""][..],
            &["a\\b.apk"][..],
            &["base.apk", "../evil.apk"][..],
        ] {
            let e = backup_entry(bad);
            assert!(backup_apk_paths(&e).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn backup_paths_are_base_first_and_valid() {
        let e = backup_entry(&[
            "split_config.arm64_v8a.apk",
            "base.apk",
            "split_config.xxhdpi.apk",
        ]);
        let paths = backup_apk_paths(&e).unwrap();
        let names: Vec<String> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "base.apk",
                "split_config.arm64_v8a.apk",
                "split_config.xxhdpi.apk"
            ]
        );
    }

    #[test]
    fn state_roundtrip_and_schema() {
        let base = std::env::temp_dir().join(format!(
            "apkm-state-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let mut env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        env.backend_override = Some("mock".into());
        let (ui, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui);
        let mut st = load_state(&ctx).unwrap();
        assert!(st.installed.is_empty());
        record_installed(
            &mut st,
            "com.example",
            "ab".repeat(32).as_str(),
            5,
            Some("1.0"),
            Some("v1.0"),
            Some("ex"),
        );
        save_state(&ctx, &st).unwrap();
        let st2 = load_state(&ctx).unwrap();
        assert_eq!(st2.installed["com.example"].version_code, 5);
        assert_eq!(st2.installed["com.example"].cert_sha256, "ab".repeat(32));
        assert!(ctx.env.state_path().exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn available_missing_vs_present() {
        let base = std::env::temp_dir().join(format!(
            "apkm-avail-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui);
        assert!(load_available(&ctx).unwrap().is_none());
        let msg = format!("{:#}", load_available_required(&ctx).unwrap_err());
        assert!(msg.contains("apkm update"), "{msg}");
        let av = Available::default();
        save_available(&ctx, &av).unwrap();
        assert!(load_available_required(&ctx).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn release_cache_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "apkm-rc-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui);
        assert!(load_release_cache(&ctx, "o/r").unwrap().is_none());
        let cache = CachedRepo {
            repo: "o/r".into(),
            source: "latest".into(),
            etag: Some("\"abc\"".into()),
            fetched_at: 1,
            project_id: None,
            release: crate::model::Release {
                tag_name: "v1.0.0".into(),
                name: None,
                published_at: None,
                prerelease: false,
                html_url: None,
                assets: vec![],
            },
        };
        save_release_cache(&ctx, &cache).unwrap();
        let loaded = load_release_cache(&ctx, "o/r").unwrap().unwrap();
        assert_eq!(loaded.etag.as_deref(), Some("\"abc\""));
        assert!(ctx.env.release_cache_path("o/r").ends_with("o__r.json"));
        let _ = fs::remove_dir_all(&base);
    }
}
