//! Hermetic tests for `apkm self-update`.
//!
//! These tests require the debug profile (`cargo test`, not `--release`):
//! the `APKM_SELF_EXE` target-path seam is compiled only with
//! `cfg(debug_assertions)` so release binaries ignore it.

mod common;

use common::{AssetSpec, TestEnv};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

const REPO: &str = "369arc/apkm";

fn host_suffix() -> &'static str {
    apkm::selfupdate::arch_suffix_for(std::env::consts::ARCH).expect("host arch has a suffix")
}

fn asset_name(version: &str) -> String {
    format!("apkm-v{}-{}", version, host_suffix())
}

fn release_url(tag: &str, asset: &str) -> String {
    format!(
        "https://github.com/{}/releases/download/{}/{}",
        REPO, tag, asset
    )
}

fn sha_hex(bytes: &[u8]) -> String {
    apkm::util::sha256_hex(bytes)
}

fn script(version: &str) -> Vec<u8> {
    format!("#!/bin/sh\necho 'apkm {}'\n", version).into_bytes()
}

fn publish_release(env: &TestEnv, tag: &str, assets: &[(&str, Vec<u8>, Option<String>)]) {
    let mut prepared: Vec<(String, u64, String, Option<String>)> = Vec::new();
    for (name, bytes, digest) in assets {
        env.write_download(name, bytes);
        prepared.push((
            name.to_string(),
            bytes.len() as u64,
            release_url(tag, name),
            digest.clone(),
        ));
    }
    let refs: Vec<AssetSpec> = prepared
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env.write_latest(REPO, tag, &refs, None);
}

fn setup_target(env: &TestEnv) -> (PathBuf, Vec<u8>) {
    let dir = env.files_dir.join("prefix-bin");
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("apkm");
    let old = b"#!/bin/sh\necho 'old apkm'\n".to_vec();
    fs::write(&target, &old).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    (target, old)
}

fn run_self(env: &TestEnv, target: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut full = vec!["self-update"];
    full.extend_from_slice(args);
    let target_str = target.to_string_lossy().into_owned();
    let mut extra = vec![("APKM_SELF_EXE", target_str.as_str())];
    extra.extend_from_slice(envs);
    env.run_env(&full, &extra)
}

fn backup_path(env: &TestEnv, current_version: &str) -> PathBuf {
    env.data
        .join("backups/self")
        .join(format!("apkm-{}", current_version))
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn downloaded_any(logs: &[String]) -> bool {
    logs.iter().any(|l| l.contains("/releases/download/"))
}

struct RestoreMode(PathBuf, u32);

impl Drop for RestoreMode {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(self.1));
    }
}

#[test]
fn self_update_replaces_binary_and_creates_backup() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let new_bytes = script("0.3.1");
    let digest = format!("sha256:{}", sha_hex(&new_bytes));
    publish_release(&env, "v0.3.1", &[(&asset, new_bytes.clone(), Some(digest))]);

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated apkm 0.3.0 → 0.3.1"), "{s}");
    assert!(s.contains("digest sha256"), "{s}");
    assert!(s.contains("new binary reports apkm 0.3.1"), "{s}");

    assert_eq!(fs::read(&target).unwrap(), new_bytes);
    assert_eq!(mode_of(&target), 0o755);
    let backup = backup_path(&env, "0.3.0");
    assert!(s.contains(&format!("Backup: {}", backup.display())), "{s}");
    assert_eq!(fs::read(&backup).unwrap(), old);
    assert_eq!(mode_of(&backup), 0o755);
    // No leftover temp sibling in the target directory.
    let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(downloaded_any(&env.fake_curl_logs()));
}

#[test]
fn quiet_prints_only_summary() {
    let env = TestEnv::new();
    let (target, _) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let new_bytes = script("0.3.1");
    let digest = format!("sha256:{}", sha_hex(&new_bytes));
    publish_release(&env, "v0.3.1", &[(&asset, new_bytes, Some(digest))]);

    let out = run_self(&env, &target, &["-q"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated apkm 0.3.0 → 0.3.1"), "{s}");
    assert!(s.contains("Backup: "), "{s}");
    assert!(!s.contains("Checking for apkm updates"), "{s}");
    assert!(!s.contains("Downloading"), "{s}");
    assert!(!s.contains("Verifying"), "{s}");
    assert!(!s.contains('✓'), "{s}");
}

#[test]
fn already_latest_version_does_nothing() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.0");
    let bytes = script("0.3.0");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.0", &[(&asset, bytes, Some(digest))]);

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("apkm 0.3.0 is up to date"), "{s}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
    assert!(!downloaded_any(&env.fake_curl_logs()));
}

#[test]
fn check_reports_available_and_up_to_date_without_changes() {
    // Update available.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.1", &[(&asset, bytes.clone(), Some(digest))]);

    let out = run_self(&env, &target, &["--check"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    let expected = format!(
        "apkm 0.3.0 → 0.3.1 available (v0.3.1, {}, {})",
        asset,
        apkm::util::format_size(bytes.len() as u64)
    );
    assert!(s.contains(&expected), "expected {expected:?} in:\n{s}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
    assert!(!downloaded_any(&env.fake_curl_logs()));

    // Up to date.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.0");
    let bytes = script("0.3.0");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.0", &[(&asset, bytes, Some(digest))]);
    let out = run_self(&env, &target, &["--check"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("apkm 0.3.0 is up to date"), "{s}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!downloaded_any(&env.fake_curl_logs()));
}

#[test]
fn force_reinstalls_equal_version() {
    let env = TestEnv::new();
    let (target, _) = setup_target(&env);
    let asset = asset_name("0.3.0");
    let bytes = script("0.3.0");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.0", &[(&asset, bytes.clone(), Some(digest))]);

    let out = run_self(&env, &target, &["--force"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated apkm 0.3.0 → 0.3.0"), "{s}");
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert!(backup_path(&env, "0.3.0").exists());
}

#[test]
fn older_release_is_skipped_unless_forced() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.2.2");
    let bytes = script("0.2.2");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.2.2", &[(&asset, bytes.clone(), Some(digest))]);

    // --check reports the newer installed version and does not download.
    let out = run_self(&env, &target, &["--check"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("installed apkm 0.3.0 is newer than the latest release v0.2.2; nothing to do"),
        "{s}"
    );
    assert!(!downloaded_any(&env.fake_curl_logs()));

    // Plain self-update also skips without --force.
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("installed apkm 0.3.0 is newer than the latest release v0.2.2; nothing to do"),
        "{s}"
    );
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());

    // --force installs the older release with a downgrade warning.
    let out = run_self(&env, &target, &["--force"], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("downgrade"), "{s}");
    assert!(s.contains("Updated apkm 0.3.0 → 0.2.2"), "{s}");
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert_eq!(fs::read(backup_path(&env, "0.3.0")).unwrap(), old);
}

#[test]
fn digest_mismatch_refuses_and_leaves_target_untouched() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let wrong = format!("sha256:{}", "0".repeat(64));
    publish_release(&env, "v0.3.1", &[(&asset, bytes, Some(wrong))]);

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("digest mismatch"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn missing_digest_falls_back_to_sha256sums() {
    let env = TestEnv::new();
    let (target, _) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let sums = format!("{}  {}\n", sha_hex(&bytes), asset).into_bytes();
    publish_release(
        &env,
        "v0.3.1",
        &[(&asset, bytes.clone(), None), ("SHA256SUMS", sums, None)],
    );

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("digest sha256 (SHA256SUMS)"), "{s}");
    assert!(s.contains("Updated apkm 0.3.0 → 0.3.1"), "{s}");
    assert_eq!(fs::read(&target).unwrap(), bytes);
    assert!(backup_path(&env, "0.3.0").exists());
}

#[test]
fn sha256sums_mismatch_refuses_and_leaves_target_untouched() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let sums = format!("{}  {}\n", "f".repeat(64), asset).into_bytes();
    publish_release(
        &env,
        "v0.3.1",
        &[(&asset, bytes, None), ("SHA256SUMS", sums, None)],
    );

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("digest mismatch"), "{err}");
    assert!(err.contains("SHA256SUMS"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn missing_digest_and_missing_sha256sums_refuses() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    publish_release(&env, "v0.3.1", &[(&asset, bytes, None)]);

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("no sha256 digest"), "{err}");
    assert!(err.contains("SHA256SUMS"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn missing_asset_for_architecture_lists_release_assets() {
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let other = "apkm-v0.3.1-riscv64-linux-android";
    let bytes = script("0.3.1");
    publish_release(
        &env,
        "v0.3.1",
        &[
            (other, bytes.clone(), None),
            ("SHA256SUMS", b"deadbeef  x\n".to_vec(), None),
        ],
    );

    // `--check` also fails (exit 1) when no asset matches the architecture.
    let out = run_self(&env, &target, &["--check"], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("no release asset matching"), "{err}");
    assert!(err.contains(other), "{err}");
    assert!(err.contains("SHA256SUMS"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("no release asset matching"), "{err}");
    assert!(err.contains(other), "{err}");
    assert!(err.contains("SHA256SUMS"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn new_binary_version_mismatch_or_failure_refuses() {
    // Wrong version reported.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = script("9.9.9");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.1", &[(&asset, bytes, Some(digest))]);
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("--version check failed"), "{err}");
    assert!(err.contains("expected 'apkm 0.3.1'"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());

    // Binary exits non-zero even though the output looks right.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let asset = asset_name("0.3.1");
    let bytes = b"#!/bin/sh\necho 'apkm 0.3.1'\nexit 1\n".to_vec();
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.1", &[(&asset, bytes, Some(digest))]);
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("--version check failed"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn unwritable_directory_or_target_reports_manual_instruction() {
    // Read-only directory.
    let env = TestEnv::new();
    let dir = env.files_dir.join("ro-bin");
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("apkm");
    let old = b"#!/bin/sh\necho 'old apkm'\n".to_vec();
    fs::write(&target, &old).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let _restore = RestoreMode(dir.clone(), 0o755);
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.1", &[(&asset, bytes, Some(digest))]);

    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains(&format!(
            "cannot replace {}: permission denied",
            target.display()
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "update manually by copying {} to {}",
            asset,
            target.display()
        )),
        "{err}"
    );
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());

    // Read-only target file in a writable directory.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();
    let asset = asset_name("0.3.1");
    let bytes = script("0.3.1");
    let digest = format!("sha256:{}", sha_hex(&bytes));
    publish_release(&env, "v0.3.1", &[(&asset, bytes, Some(digest))]);
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("cannot replace"), "{err}");
    assert!(err.contains("permission denied"), "{err}");
    assert!(err.contains("update manually by copying"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
    assert!(!backup_path(&env, "0.3.0").exists());
}

#[test]
fn github_404_and_rate_limit_are_errors() {
    // 404: no release exists.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("404"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);

    // Rate limit.
    let env = TestEnv::new();
    let (target, old) = setup_target(&env);
    env.write_api_raw(
        &TestEnv::api_key(REPO, "latest"),
        403,
        &[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", "1767000000"),
        ],
        r#"{"message":"API rate limit exceeded"}"#,
        None,
    );
    let out = run_self(&env, &target, &[], &[]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("rate limit exceeded"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), old);
}
