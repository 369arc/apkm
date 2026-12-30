mod common;

use common::{
    app_json, badging_text, build_zip, catalog_json, cert_sha256, fake_cert_der, make_apk, MockPkg,
    TestEnv,
};
use std::fs;

struct Setup {
    env: TestEnv,
    cert: Vec<u8>,
    cert_hex: String,
}

fn setup(pin: Option<&str>, mock: &[MockPkg]) -> Setup {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);
    let cat = catalog_json(&[app_json(
        "testapp",
        "com.example.testapp",
        "example/testapp",
        &["app.apk"],
        pin,
        false,
    )]);
    env.add_local_repo("extra", &cat);
    env.write_mock(mock);
    Setup {
        env,
        cert,
        cert_hex,
    }
}

fn publish(
    env: &TestEnv,
    tag: &str,
    vc: i64,
    vname: &str,
    apk: &[u8],
    digest_override: Option<&str>,
) -> String {
    let file_sha = env.write_download("app.apk", apk);
    let url = format!(
        "https://github.com/example/testapp/releases/download/{}/app.apk",
        tag
    );
    let digest = digest_override
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("sha256:{}", file_sha));
    env.write_latest(
        "example/testapp",
        tag,
        &[("app.apk", apk.len() as u64, &url, Some(&digest))],
        Some(&format!("\"etag-{}\"", tag)),
    );
    env.write_badging(
        "app.apk",
        &badging_text("com.example.testapp", vc, vname, 24, &["arm64-v8a"], None),
    );
    file_sha
}

#[test]
fn install_reinstall_upgrade_downgrade_and_signature_mismatch() {
    let mut s = setup(None, &[]);
    let apk10 = make_apk(&s.cert, "v2");
    publish(&s.env, "v1.0.0", 10, "1.0.0", &apk10, None);

    // Update catalog data.
    let out = s.env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    assert!(TestEnv::stdout(&out).contains("Updated: 1, not modified: 0, failed: 0"));

    // Dry run for an app that is not installed.
    let out = s.env.run(&["upgrade", "testapp", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("skip testapp: not installed (use apkm install testapp)"),
        "{txt}"
    );
    assert!(txt.contains("Dry run: no changes made."), "{txt}");
    assert!(!txt.contains('\u{1b}') && !txt.contains('\r'));

    // Fresh install (non-interactive, no prompt).
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(!txt.contains("Proceed?"), "non-TTY must not ask: {txt}");
    assert!(
        !txt.contains('\u{1b}'),
        "plain output must not contain ANSI"
    );
    assert!(!txt.contains('\r'));
    assert!(txt.contains("Resolving apps..."), "{txt}");
    assert!(
        txt.contains("Transaction summary: 0 upgrade, 1 install, 0 skip"),
        "{txt}"
    );
    assert!(txt.contains("[1/1] testapp (com.example.testapp)"), "{txt}");
    assert!(txt.contains("Downloading testapp v1.0.0"), "{txt}");
    assert!(txt.contains("Downloaded "), "{txt}");
    assert!(txt.contains("Verifying\n"), "{txt}");
    assert!(txt.contains("  ✓ digest sha256"), "{txt}");
    assert!(txt.contains("  ✓ package com.example.testapp"), "{txt}");
    assert!(txt.contains("  ✓ versionCode 10"), "{txt}");
    assert!(txt.contains("  ✓ minSdk 24 <= 36"), "{txt}");
    assert!(txt.contains("  ✓ ABI arm64-v8a"), "{txt}");
    assert!(
        txt.contains("  ✓ signature cert pinned on first install (TOFU)"),
        "{txt}"
    );
    assert!(txt.contains("Installing\n  ✓ Success"), "{txt}");
    assert!(
        txt.contains("Verifying installed\n  ✓ versionCode 10"),
        "{txt}"
    );
    assert!(
        !txt.contains("Backing up"),
        "fresh install has no backup: {txt}"
    );
    assert!(txt.contains("Complete!"), "{txt}");
    // No temp download dirs left behind.
    if let Ok(rd) = fs::read_dir(s.env.data.join("cache/tmp")) {
        let leftovers: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
        assert!(leftovers.is_empty(), "leftover temp entries: {leftovers:?}");
    }
    // Mock device + state.
    let mock = s.env.read_mock();
    assert_eq!(mock["packages"]["com.example.testapp"]["version_code"], 10);
    assert_eq!(
        mock["packages"]["com.example.testapp"]["cert_sha256"],
        s.cert_hex.as_str()
    );
    let base_path = mock["packages"]["com.example.testapp"]["base_apk"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(std::path::Path::new(&base_path).is_file());
    let state = s.env.read_state();
    assert_eq!(
        state["installed"]["com.example.testapp"]["cert_sha256"],
        s.cert_hex.as_str()
    );
    assert_eq!(
        state["installed"]["com.example.testapp"]["version_code"],
        10
    );
    assert_eq!(
        state["installed"]["com.example.testapp"]["release_tag"],
        "v1.0.0"
    );

    // check + info now see testapp as installed and current.
    let out = s.env.run(&["check"]);
    let txt = TestEnv::stdout(&out);
    let row = txt.lines().find(|l| l.starts_with("testapp ")).unwrap();
    assert!(
        row.contains("10") && row.contains("v1.0.0") && row.contains("current"),
        "{row}"
    );
    let out = s.env.run(&["info", "testapp"]);
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("Installed:      1.0.0 (versionCode 10)"),
        "{txt}"
    );
    assert!(txt.contains("Status:         current"), "{txt}");
    assert!(txt.contains("(state)"), "state pin shown: {txt}");

    // Installing again without --reinstall: skipped, nothing to do.
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(0));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("skip testapp: versionName matches release; versionCode unknown until download (use --reinstall to reinstall)"),
        "{txt}"
    );
    assert!(txt.contains("Nothing to do."), "{txt}");
    assert!(!txt.contains("Downloading"), "{txt}");

    // Reinstall with --reinstall: backup created, install succeeds.
    let out = s.env.run(&["install", "testapp", "--reinstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("  ✓ versionCode 10 (same as installed)"),
        "{txt}"
    );
    assert!(
        txt.contains("  ✓ signature cert matches installed and pin"),
        "{txt}"
    );
    assert!(txt.contains("Backing up"), "{txt}");
    assert!(
        txt.contains("  ✓ saved to backups/com.example.testapp/10"),
        "{txt}"
    );
    assert!(txt.contains("Complete!"), "{txt}");
    let backup = s.env.data.join("backups/com.example.testapp/10");
    assert!(backup.join("base.apk").is_file());
    let meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(backup.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["package"], "com.example.testapp");
    assert_eq!(meta["version_code"], 10);
    assert_eq!(meta["cert_sha256"], s.cert_hex.as_str());
    assert_eq!(meta["files"], serde_json::json!(["base.apk"]));
    assert!(meta["created_at"].as_i64().unwrap() > 0);

    // Upgrade to v1.1.0 (versionCode 11).
    let apk11 = make_apk(&s.cert, "v3");
    publish(&s.env, "v1.1.0", 11, "1.1.0", &apk11, None);
    let out = s.env.run(&["update"]);
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("Updated: 1, not modified: 0, failed: 0"),
        "{txt}"
    );

    let out = s.env.run(&["upgrade", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("would upgrade testapp 1.0.0 -> v1.1.0"),
        "{txt}"
    );
    assert!(!txt.contains("would upgrade clock"), "{txt}");
    assert!(
        txt.contains("Transaction summary: 1 upgrade, 0 install, 0 skip"),
        "{txt}"
    );
    assert!(txt.contains("Dry run: no changes made."), "{txt}");
    assert!(!txt.contains('\u{1b}') && !txt.contains('\r'));

    let out = s.env.run(&["upgrade", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("[1/1] testapp (com.example.testapp)"), "{txt}");
    assert!(txt.contains("  ✓ versionCode 10 -> 11"), "{txt}");
    assert!(
        txt.contains("  ✓ signature cert matches installed and pin"),
        "{txt}"
    );
    assert!(txt.contains("Backing up"), "{txt}");
    assert!(txt.contains("Installing\n  ✓ Success"), "{txt}");
    assert!(
        txt.contains("Verifying installed\n  ✓ versionCode 11"),
        "{txt}"
    );
    assert!(txt.contains("Complete!"), "{txt}");
    let mock = s.env.read_mock();
    assert_eq!(mock["packages"]["com.example.testapp"]["version_code"], 11);
    let state = s.env.read_state();
    assert_eq!(
        state["installed"]["com.example.testapp"]["version_code"],
        11
    );
    assert_eq!(
        state["installed"]["com.example.testapp"]["release_tag"],
        "v1.1.0"
    );
    // Backup for the previous version was refreshed before the upgrade.
    assert!(s
        .env
        .data
        .join("backups/com.example.testapp/10/meta.json")
        .is_file());

    // Older release: skip by default, allowed with --allow-downgrade.
    let apk9 = make_apk(&s.cert, "v2");
    publish(&s.env, "v0.9.0", 9, "0.9.0", &apk9, None);
    let out = s.env.run(&["update"]);
    assert!(TestEnv::stdout(&out).contains("Updated: 1, not modified: 0, failed: 0"));
    let out = s.env.run(&["upgrade", "testapp", "--dry-run"]);
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains(
            "skip testapp: installed versionName is newer than release; versionCode unknown until download (use --allow-downgrade)"
        ),
        "{txt}"
    );
    let out = s.env.run(&["upgrade", "testapp"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(TestEnv::stdout(&out).contains("Nothing to do."));
    let out = s.env.run(&["upgrade", "testapp", "--allow-downgrade"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("downgrade"), "{txt}");
    assert!(txt.contains("  ✓ versionCode 11 -> 9"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        9
    );

    // Release signed with a different key -> SIGNATURE_MISMATCH, no install, no uninstall.
    let cert_b = fake_cert_der(0x22);
    let apk12b = make_apk(&cert_b, "v3");
    publish(&s.env, "v2.0.0", 12, "2.0.0", &apk12b, None);
    let out = s.env.run(&["update"]);
    assert!(TestEnv::stdout(&out).contains("Updated: 1, not modified: 0, failed: 0"));
    let out = s.env.run(&["upgrade", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✗ SIGNATURE_MISMATCH"), "{txt}");
    assert!(txt.contains("Failed: 1"), "{txt}");
    assert!(!txt.contains("Installing"), "must not reach install: {txt}");
    assert!(
        txt.contains("✓ versionCode 9 -> 12"),
        "verification output: {txt}"
    );
    let mock = s.env.read_mock();
    assert_eq!(mock["packages"]["com.example.testapp"]["version_code"], 9);
    assert_eq!(
        mock["packages"]["com.example.testapp"]["cert_sha256"],
        s.cert_hex.as_str()
    );
    assert!(
        !s.env.data.join("backups/com.example.testapp/9").exists(),
        "no backup after policy failure"
    );
    // Nothing to uninstall: installed APK still in place.
    assert!(std::path::Path::new(
        mock["packages"]["com.example.testapp"]["base_apk"]
            .as_str()
            .unwrap()
    )
    .is_file());
    let _ = &mut s.cert;
}

#[test]
fn stale_state_pin_is_reconciled_when_installed_matches_catalog() {
    let cert_b = fake_cert_der(0x11);
    let cert_b_hex = cert_sha256(&cert_b);
    let cert_a = fake_cert_der(0x22);
    let cert_a_hex = cert_sha256(&cert_a);

    let env = TestEnv::new();
    let cat = catalog_json(&[app_json(
        "testapp",
        "com.example.testapp",
        "example/testapp",
        &["app.apk"],
        Some(&cert_b_hex),
        false,
    )]);
    env.add_local_repo("extra", &cat);
    let dir = env.files_dir.join("installed");
    fs::create_dir_all(&dir).unwrap();
    let base = dir.join("base.apk");
    fs::write(&base, make_apk(&cert_b, "v3")).unwrap();
    let mut pkg = MockPkg::new("com.example.testapp", 10, "1.0.0");
    pkg.cert_sha256 = Some(cert_b_hex.clone());
    pkg.base_apk = Some(base);
    env.write_mock(&[pkg]);

    let apk = make_apk(&cert_b, "v3");
    publish(&env, "v1.0.0", 10, "1.0.0", &apk, None);
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));

    // Stale state pin from the old signer (A); installed/catalog are B.
    fs::write(
        env.data.join("state.json"),
        serde_json::json!({
            "schema": 1,
            "installed": {
                "com.example.testapp": {
                    "cert_sha256": cert_a_hex,
                    "version_code": 10,
                    "version_name": "1.0.0",
                    "release_tag": "v1.0.0",
                    "app_id": "testapp",
                    "updated_at": 1
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = env.run(&["install", "testapp", "--reinstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    let warning = format!(
        "state pin {} for com.example.testapp is stale; installed certificate matches catalog pin {} — will update state pin after a successful install",
        cert_a_hex, cert_b_hex
    );
    assert!(s.contains(&warning), "{s}");
    assert!(
        s.contains("signature cert matches installed and pin"),
        "{s}"
    );
    assert!(!s.contains("PIN_CONFLICT"), "{s}");
    let state = env.read_state();
    assert_eq!(
        state["installed"]["com.example.testapp"]["cert_sha256"],
        cert_b_hex
    );
    let log = fs::read_to_string(env.data.join("logs/apkm.log")).unwrap_or_default();
    assert!(log.contains(&warning), "{log}");
}

#[test]
fn stale_state_pin_is_updated_when_already_current() {
    let cert_b = fake_cert_der(0x11);
    let cert_b_hex = cert_sha256(&cert_b);
    let cert_a = fake_cert_der(0x22);
    let cert_a_hex = cert_sha256(&cert_a);

    let env = TestEnv::new();
    let cat = catalog_json(&[app_json(
        "testapp",
        "com.example.testapp",
        "example/testapp",
        &["app.apk"],
        Some(&cert_b_hex),
        false,
    )]);
    env.add_local_repo("extra", &cat);
    let mut pkg = MockPkg::new("com.example.testapp", 10, "1.0.0");
    pkg.cert_sha256 = Some(cert_b_hex.clone());
    env.write_mock(&[pkg]);

    // Release versionName is newer than installed, but its APK has the same
    // versionCode 10 -> plan runs, download verifies, runtime hits AlreadyCurrent.
    let apk = make_apk(&cert_b, "v3");
    publish(&env, "v1.0.1", 10, "1.0.1", &apk, None);
    assert_eq!(env.run(&["update"]).status.code(), Some(0));

    // Stale state pin from the old signer; version fields intentionally stale
    // to prove AlreadyCurrent only refreshes cert_sha256/updated_at.
    fs::write(
        env.data.join("state.json"),
        serde_json::json!({
            "schema": 1,
            "installed": {
                "com.example.testapp": {
                    "cert_sha256": cert_a_hex,
                    "version_code": 1,
                    "version_name": "old",
                    "release_tag": "v0-old",
                    "app_id": "testapp",
                    "updated_at": 1
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = env.run(&["install", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains(&format!(
            "state pin {} for com.example.testapp is stale; installed certificate matches catalog pin {} — will update state pin after a successful install",
            cert_a_hex, cert_b_hex
        )),
        "{s}"
    );
    assert!(
        s.contains(&format!(
            "state pin updated to catalog pin {} (already current; no install needed)",
            cert_b_hex
        )),
        "{s}"
    );
    assert!(s.contains("Already current."), "{s}");
    let state = env.read_state();
    let rec = &state["installed"]["com.example.testapp"];
    assert_eq!(rec["cert_sha256"], cert_b_hex);
    assert_eq!(rec["version_code"], 1);
    assert_eq!(rec["version_name"], "old");
    assert_eq!(rec["release_tag"], "v0-old");
    assert!(rec["updated_at"].as_i64().unwrap() > 1);

    let out = env.run(&["info", "testapp"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(!s.contains("CONFLICT"), "{s}");
    assert!(
        s.contains(&format!("{} (catalog+state)", cert_b_hex)),
        "{s}"
    );

    // The next install no longer reports a stale pin.
    let out = env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(!s.contains("is stale"), "{s}");
}

#[test]
fn fresh_install_cert_pin_mismatch_refuses_to_install() {
    let wrong_pin = cert_sha256(&fake_cert_der(0x33));
    let s = setup(Some(&wrong_pin), &[]);
    let apk = make_apk(&s.cert, "v2");
    publish(&s.env, "v1.0.0", 10, "1.0.0", &apk, None);
    let out = s.env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("CERT_PIN_MISMATCH"), "{txt}");
    assert!(txt.contains("Failed: 1"), "{txt}");
    assert!(!txt.contains("Installing"));
    assert!(s.env.read_mock()["packages"]
        .as_object()
        .unwrap()
        .is_empty());
    assert!(!s.env.data.join("state.json").exists());
}

#[test]
fn pin_conflict_between_catalog_and_state_is_reported() {
    let cert_a = fake_cert_der(0x11);
    let cert_a_hex = cert_sha256(&cert_a);
    let pin_b = cert_sha256(&fake_cert_der(0x44));
    // Installed mock device has cert A, state pins A, catalog pins B.
    let mut mock_pkg = MockPkg::new("com.example.testapp", 5, "0.9.0");
    mock_pkg.cert_sha256 = Some(cert_a_hex.clone());
    let s = setup(Some(&pin_b), &[mock_pkg]);
    fs::write(
        s.env.data.join("state.json"),
        serde_json::json!({
            "schema": 1,
            "installed": {
                "com.example.testapp": {
                    "cert_sha256": cert_a_hex,
                    "version_code": 5,
                    "version_name": "0.9.0",
                    "release_tag": "v0.9.0",
                    "app_id": "testapp",
                    "updated_at": 1
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let apk = make_apk(&cert_a, "v2");
    publish(&s.env, "v1.0.0", 10, "1.0.0", &apk, None);
    let out = s.env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let out = s.env.run(&["upgrade", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("PIN_CONFLICT"), "{txt}");
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        5
    );
}

#[test]
fn digest_mismatch_package_mismatch_min_sdk_and_abi_failures() {
    // Digest mismatch.
    let s = setup(None, &[]);
    let apk = make_apk(&s.cert, "v2");
    let wrong = format!("sha256:{}", "0".repeat(64));
    publish(&s.env, "v1.0.0", 10, "1.0.0", &apk, Some(&wrong));
    assert_eq!(s.env.run(&["update"]).status.code(), Some(0));
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("digest mismatch"), "{txt}");
    assert!(!txt.contains("Installing"), "{txt}");
    assert!(s.env.read_mock()["packages"]
        .as_object()
        .unwrap()
        .is_empty());
    if let Ok(rd) = fs::read_dir(s.env.data.join("cache/tmp")) {
        let leftovers: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
        assert!(leftovers.is_empty(), "leftover temp entries: {leftovers:?}");
    }

    // Package mismatch.
    let s = setup(None, &[]);
    let apk = make_apk(&s.cert, "v2");
    let sha = s.env.write_download("app.apk", &apk);
    let url = "https://github.com/example/testapp/releases/download/v1.0.0/app.apk";
    s.env.write_latest(
        "example/testapp",
        "v1.0.0",
        &[(
            "app.apk",
            apk.len() as u64,
            url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    s.env.write_badging(
        "app.apk",
        &badging_text("com.other.package", 10, "1.0.0", 24, &[], None),
    );
    assert_eq!(s.env.run(&["update"]).status.code(), Some(0));
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("package mismatch"), "{txt}");
    assert!(s.env.read_mock()["packages"]
        .as_object()
        .unwrap()
        .is_empty());

    // minSdk too high.
    let s = setup(None, &[]);
    let apk = make_apk(&s.cert, "v2");
    let sha = s.env.write_download("app.apk", &apk);
    let url = "https://github.com/example/testapp/releases/download/v1.0.0/app.apk";
    s.env.write_latest(
        "example/testapp",
        "v1.0.0",
        &[(
            "app.apk",
            apk.len() as u64,
            url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    s.env.write_badging(
        "app.apk",
        &badging_text("com.example.testapp", 10, "1.0.0", 99, &[], None),
    );
    assert_eq!(s.env.run(&["update"]).status.code(), Some(0));
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("requires Android SDK 99 but device is SDK 36"),
        "{txt}"
    );

    // Incompatible ABI.
    let s = setup(None, &[]);
    let apk = make_apk(&s.cert, "v2");
    let sha = s.env.write_download("app.apk", &apk);
    let url = "https://github.com/example/testapp/releases/download/v1.0.0/app.apk";
    s.env.write_latest(
        "example/testapp",
        "v1.0.0",
        &[(
            "app.apk",
            apk.len() as u64,
            url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    s.env.write_badging(
        "app.apk",
        &badging_text("com.example.testapp", 10, "1.0.0", 24, &["x86_64"], None),
    );
    assert_eq!(s.env.run(&["update"]).status.code(), Some(0));
    let out = s.env.run(&["install", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("no compatible ABI"), "{txt}");
}

#[test]
fn splits_multi_asset_session_on_mock() {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x55);
    let cat = catalog_json(&[app_json(
        "splitapp",
        "com.example.splitapp",
        "example/splitapp",
        &["splitapp-*.apk"],
        None,
        true,
    )]);
    env.add_local_repo("extra", &cat);
    let base_apk = make_apk(&cert, "v3");
    let arm_apk = make_apk(&cert, "v2");
    let dpi_apk = make_apk(&cert, "v2");
    let assets = [
        (
            "splitapp-config.xxhdpi.apk",
            dpi_apk.as_slice(),
            "split='config.xxhdpi'",
        ),
        (
            "splitapp-config.arm64_v8a.apk",
            arm_apk.as_slice(),
            "split='config.arm64_v8a'",
        ),
        ("splitapp-base.apk", base_apk.as_slice(), ""),
    ];
    let mut rel_assets = Vec::new();
    for (name, bytes, _) in &assets {
        let sha = env.write_download(name, bytes);
        let url = format!(
            "https://github.com/example/splitapp/releases/download/v1.0.0/{}",
            name
        );
        rel_assets.push((
            name.to_string(),
            bytes.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<common::AssetSpec> = rel_assets
        .iter()
        .map(|(n, sz, u, d)| (n.as_str(), *sz, u.as_str(), d.as_deref()))
        .collect();
    env.write_latest("example/splitapp", "v1.0.0", &refs, None);
    env.write_badging(
        "splitapp-base.apk",
        &badging_text(
            "com.example.splitapp",
            20,
            "1.0.0",
            24,
            &["arm64-v8a"],
            None,
        ),
    );
    env.write_badging(
        "splitapp-config.arm64_v8a.apk",
        &badging_text(
            "com.example.splitapp",
            20,
            "1.0.0",
            24,
            &["arm64-v8a"],
            Some("config.arm64_v8a"),
        ),
    );
    env.write_badging(
        "splitapp-config.xxhdpi.apk",
        &badging_text(
            "com.example.splitapp",
            20,
            "1.0.0",
            24,
            &[],
            Some("config.xxhdpi"),
        ),
    );
    assert_eq!(env.run(&["update"]).status.code(), Some(0));
    let out = env.run(&["install", "splitapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("Transaction summary: 0 upgrade, 1 install, 0 skip"),
        "{txt}"
    );
    assert!(txt.contains("Complete!"), "{txt}");
    let mock = env.read_mock();
    let pkg = &mock["packages"]["com.example.splitapp"];
    assert_eq!(pkg["version_code"], 20);
    let base = pkg["base_apk"].as_str().unwrap();
    assert!(base.ends_with("/base.apk"), "{base}");
    assert_eq!(pkg["splits"].as_array().unwrap().len(), 2);
    assert!(std::path::Path::new(base).is_file());
}

#[test]
fn xapk_archive_filters_incompatible_abi_splits() {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x66);
    let badging_base = badging_text("com.example.archapp", 3, "3.0", 24, &["arm64-v8a"], None);
    let badging_arm = badging_text(
        "com.example.archapp",
        3,
        "3.0",
        24,
        &["arm64-v8a"],
        Some("config.arm64_v8a"),
    );
    let base_apk = make_apk(&cert, "v3");
    let arm_apk = make_apk(&cert, "v2");
    let x86_apk = make_apk(&cert, "v2");
    let xapk = build_zip(&[
        ("manifest.json", b"{}"),
        ("split_config.x86_64.apk", &x86_apk),
        ("split_config.arm64_v8a.apk", &arm_apk),
        ("base.apk", &base_apk),
        ("icon.png", b"png"),
    ]);
    let sha = env.write_download("archapp.xapk", &xapk);
    let url = "https://github.com/example/archapp/releases/download/v3.0/archapp.xapk";
    env.write_latest(
        "example/archapp",
        "v3.0",
        &[(
            "archapp.xapk",
            xapk.len() as u64,
            url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    env.write_badging("base.apk", &badging_base);
    env.write_badging("split_config.arm64_v8a.apk", &badging_arm);
    env.write_badging("split_config.x86_64.apk", &badging_base);
    let cat = catalog_json(&[app_json(
        "archapp",
        "com.example.archapp",
        "example/archapp",
        &["archapp.xapk"],
        None,
        false,
    )]);
    env.add_local_repo("extra", &cat);
    assert_eq!(env.run(&["update"]).status.code(), Some(0));
    let out = env.run(&["install", "archapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✓ package com.example.archapp"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    let mock = env.read_mock();
    let pkg = &mock["packages"]["com.example.archapp"];
    assert_eq!(pkg["version_code"], 3);
    let base = pkg["base_apk"].as_str().unwrap();
    assert!(base.ends_with("/base.apk"));
    let splits = pkg["splits"].as_array().unwrap();
    assert_eq!(
        splits.len(),
        1,
        "x86_64 split must be filtered out: {splits:?}"
    );
    assert!(splits[0].as_str().unwrap().contains("arm64_v8a"));
    // The stored base APK is the original base bytes, not the x86 split.
    let stored = fs::read(base).unwrap();
    assert_eq!(stored, base_apk);
}
