mod common;

use common::{
    app_json, badging_text, catalog_json, cert_sha256, fake_cert_der, make_apk, release_json,
    MockPkg, TestEnv,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[test]
fn repo_add_list_remove_local_and_remote_with_duplicates() {
    let env = TestEnv::new();
    let base = catalog_json(&[app_json(
        "shizuku",
        "moe.shizuku.privileged.api",
        "example/base",
        &["base.apk"],
        None,
        false,
    )]);
    env.add_local_repo("base", &base);
    let cat = catalog_json(&[
        app_json(
            "shizuku",
            "com.duplicate.id",
            "x/y",
            &["a.apk"],
            None,
            false,
        ),
        app_json(
            "dupe",
            "moe.shizuku.privileged.api",
            "x/y",
            &["b.apk"],
            None,
            false,
        ),
        app_json(
            "extraapp",
            "com.example.extraapp",
            "example/extraapp",
            &["x.apk"],
            None,
            false,
        ),
    ]);
    let path = env.write_repo_catalog("extra", &cat);
    let out = env.run(&["repo", "add", "extra", path.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Added repository extra ("), "{s}");
    assert!(s.contains("): 3 apps."), "{s}");
    assert!(
        s.contains("duplicate app id 'shizuku' in repository 'extra' ignored (kept from 'base')"),
        "{s}"
    );
    assert!(
        s.contains("duplicate package 'moe.shizuku.privileged.api' (app 'dupe') in repository 'extra' ignored (kept from 'base')"),
        "{s}"
    );
    // Config is written with mode 600 and stores the repos in order.
    let meta = fs::metadata(&env.config).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&env.config).unwrap()).unwrap();
    assert_eq!(cfg["repos"][0]["name"], "base");
    assert_eq!(cfg["repos"][1]["name"], "extra");

    // Re-add updates the entry.
    let out = env.run(&["repo", "add", "extra", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0));
    assert!(TestEnv::stdout(&out).contains("Updated repository extra"));

    // repo list shows the empty builtin + external repos.
    let out = env.run(&["repo", "list"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("NAME"), "{s}");
    let builtin_row = s.lines().find(|l| l.starts_with("builtin ")).unwrap();
    assert!(
        builtin_row.contains("(embedded)") && builtin_row.contains(" 0"),
        "{builtin_row}"
    );
    let base_row = s.lines().find(|l| l.starts_with("base ")).unwrap();
    assert!(base_row.contains(" 1"), "{base_row}");
    let extra_row = s.lines().find(|l| l.starts_with("extra ")).unwrap();
    assert!(extra_row.contains(" 3"), "{extra_row}");

    // Remote repo (URL) is fetched through curl, cached and shown offline.
    let remote_cat = catalog_json(&[app_json(
        "remoteapp",
        "com.example.remoteapp",
        "example/remoteapp",
        &["r.apk"],
        None,
        false,
    )]);
    fs::write(
        env.downloads_dir.join("catalog.json"),
        serde_json::to_vec(&remote_cat).unwrap(),
    )
    .unwrap();
    let url = "https://github.com/example/catalog/releases/download/v1/catalog.json";
    let out = env.run(&["repo", "add", "remote", url]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    assert!(TestEnv::stdout(&out).contains(&format!("Added repository remote ({}): 1 apps.", url)));
    assert!(env.data.join("cache/repos/remote.json").is_file());
    fs::remove_file(env.downloads_dir.join("catalog.json")).unwrap();
    let out = env.run(&["repo", "list"]);
    let s = TestEnv::stdout(&out);
    let remote_row = s.lines().find(|l| l.starts_with("remote ")).unwrap();
    assert!(remote_row.contains(" 1"), "{remote_row}");
    // Catalog fetch must not send an Authorization header.
    let logs = env.fake_curl_logs().join("\n");
    assert!(
        !logs.contains("Authorization:"),
        "no auth for external catalog: {logs}"
    );

    // Errors.
    let out = env.run(&["repo", "add", "builtin", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stderr(&out).contains("builtin"));
    let out = env.run(&["repo", "add", "Bad_Name", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stderr(&out).contains("invalid repository name"));
    let out = env.run(&["repo", "add", "missing", "/nonexistent/catalog.json"]);
    assert_eq!(out.status.code(), Some(1));
    let out = env.run(&["repo", "remove", "builtin"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stderr(&out).contains("builtin"));
    let out = env.run(&["repo", "remove", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stderr(&out).contains("unknown repository"));

    // Remove remote + local.
    let out = env.run(&["repo", "remove", "remote"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(TestEnv::stdout(&out).contains("Removed repository remote."));
    assert!(!env.data.join("cache/repos/remote.json").exists());
    let out = env.run(&["repo", "remove", "extra"]);
    assert_eq!(out.status.code(), Some(0));
    let out = env.run(&["repo", "list"]);
    let s = TestEnv::stdout(&out);
    assert!(!s.contains("extra"), "{s}");
    assert!(!s.contains("remote"), "{s}");
}

#[test]
fn prerelease_channel_reads_releases_list_directly() {
    let env = TestEnv::new();
    let mut app = app_json(
        "preapp",
        "com.example.preapp",
        "example/preapp",
        &["pre.apk"],
        None,
        false,
    );
    app["channel"] = serde_json::json!("prerelease");
    env.add_local_repo("extra", &catalog_json(&[app]));
    let a1 = "https://github.com/example/preapp/releases/download/v2.0.0-beta/pre.apk";
    env.write_list(
        "example/preapp",
        &[
            ("v2.0.0-beta", true, &[("pre.apk", 10, a1, None)]),
            ("v1.0.0", false, &[("pre.apk", 10, a1, None)]),
        ],
        Some("\"pre-list-etag\""),
    );
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let av = env.read_available();
    assert_eq!(av["apps"]["preapp"]["tag"], "v2.0.0-beta");
    assert_eq!(av["apps"]["preapp"]["version"], "2.0.0");
    let logs = env.fake_curl_logs().join("\n");
    assert!(
        !logs.contains("/repos/example/preapp/releases/latest"),
        "{logs}"
    );
    assert!(
        logs.contains("/repos/example/preapp/releases?per_page=20"),
        "{logs}"
    );
    // Second update uses the list ETag.
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 0, not modified: 1, failed: 0"), "{s}");
}

#[test]
fn doctor_on_fakes_and_failure_modes() {
    let env = TestEnv::new();
    env.write_mock(&[MockPkg::new("com.example.one", 1, "1.0")]);
    env.write_api_raw(
        "rate_limit",
        200,
        &[],
        r#"{"resources":{"core":{"limit":60,"remaining":55,"reset":1767000000}}}"#,
        None,
    );
    let out = env.run(&["doctor"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("[PASS] version: apkm 0.3.0"), "{s}");
    assert!(s.contains("[PASS] self-update: "), "{s}");
    assert!(s.contains("[PASS] aapt2: "), "{s}");
    assert!(
        s.contains("Android Asset Packaging Tool (aapt) 2.19-fake"),
        "{s}"
    );
    assert!(
        s.contains("[PASS] device: sdk 36, abis arm64-v8a, armeabi-v7a"),
        "{s}"
    );
    assert!(s.contains("[PASS] pm: 1 packages reported"), "{s}");
    assert!(
        s.contains("[PASS] backend: mock (configured, test backend)"),
        "{s}"
    );
    assert!(
        s.contains("[PASS] github: anonymous, rate limit 55/60"),
        "{s}"
    );
    assert!(
        s.contains("[PASS] catalog: builtin 0 apps, local 0 apps, 0 repositories, 0 apps total"),
        "{s}"
    );
    assert!(
        s.contains("No apps in catalog. Built-in catalog is empty; add your own: apkm repo add <name> <file|https-url>"),
        "{s}"
    );
    assert!(!s.contains('\u{1b}') && !s.contains('\r'));

    // GitHub failure is non-critical.
    env.remove_api("rate_limit");
    let out = env.run(&["doctor"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("[FAIL] github:"), "{s}");
    assert!(s.contains("(non-critical)"), "{s}");

    // Missing aapt2 is critical.
    let out = env.run_env(&["doctor"], &[("APKM_AAPT2", "/nonexistent/aapt2")]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("[FAIL] aapt2:"), "{s}");
    assert!(!s
        .lines()
        .any(|l| l.starts_with("[FAIL] aapt2:") && l.contains("non-critical")));

    // Auto backend with no rish/su -> critical backend failure.
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "auto")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("[FAIL] rish: not found at"), "{s}");
    assert!(
        s.contains("[FAIL] backend: none available (tried ghostlock, su, shizuku)"),
        "{s}"
    );
    assert!(
        s.contains("[FAIL] ghostlock: skipped (rish unavailable)"),
        "{s}"
    );
}

#[test]
fn quiet_version_usage_and_no_color() {
    let env = TestEnv::new();
    env.seed_fixture();
    // update -q: only the final summary line.
    let out = env.run(&["update", "-q"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert_eq!(s, "Updated: 5, not modified: 0, failed: 0\n");
    // update -q with a failure shows the error and the summary only.
    env.write_api_raw(
        &TestEnv::api_key("FossifyOrg/Clock", "latest"),
        403,
        &[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", "1767000000"),
        ],
        r#"{"message":"API rate limit exceeded"}"#,
        None,
    );
    let out = env.run(&["update", "-q"]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(!s.contains("Refreshing catalog data"), "{s}");
    assert!(!s.contains("[1/5]"), "{s}");
    assert!(s.contains("Updated: 0, not modified: 4, failed: 1"), "{s}");
    assert!(s.contains("Failed:"), "{s}");
    assert!(s.contains("FossifyOrg/Clock (clock)"), "{s}");

    // --version / --help / usage error exit codes.
    let out = env.run(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        TestEnv::stdout(&out).starts_with("apkm 0.3.0"),
        "{}",
        TestEnv::stdout(&out)
    );
    let out = env.run(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(TestEnv::stdout(&out).contains("Commands:"));
    let out = env.run(&["install"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        TestEnv::stderr(&out).contains("Usage:"),
        "{}",
        TestEnv::stderr(&out)
    );

    // --no-color on a pipe stays plain; NO_COLOR accepted.
    let out = env.run(&["--no-color", "list"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(!TestEnv::stdout(&out).contains('\u{1b}'));
    let out = env.run_env(&["list"], &[("NO_COLOR", "1")]);
    assert_eq!(out.status.code(), Some(0));
    assert!(!TestEnv::stdout(&out).contains('\u{1b}'));
}

fn backup_fixture(
    env: &TestEnv,
    cert: &[u8],
    cert_hex: &str,
    version_code: i64,
) -> std::path::PathBuf {
    let dir = env
        .data
        .join("backups/com.example.testapp")
        .join(version_code.to_string());
    fs::create_dir_all(&dir).unwrap();
    let apk = make_apk(cert, "v2");
    fs::write(dir.join("base.apk"), &apk).unwrap();
    let meta = serde_json::json!({
        "package": "com.example.testapp",
        "version_code": version_code,
        "version_name": format!("0.{}.0", version_code),
        "cert_sha256": cert_hex,
        "created_at": apkm::util::now_unix(),
        "files": ["base.apk"],
        "app_id": "testapp"
    });
    fs::write(
        dir.join("meta.json"),
        serde_json::to_vec_pretty(&meta).unwrap(),
    )
    .unwrap();
    dir
}

#[test]
fn rollback_and_uninstall_on_mock() {
    let env = TestEnv::new();
    let cert_a = fake_cert_der(0x11);
    let cert_a_hex = cert_sha256(&cert_a);
    // Catalog with pinned cert A.
    env.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "testapp",
            "com.example.testapp",
            "example/testapp",
            &["app.apk"],
            Some(&cert_a_hex),
            false,
        )]),
    );
    // Installed app: versionCode 10.
    let installed_dir = env.files_dir.join("installed-current");
    fs::create_dir_all(&installed_dir).unwrap();
    let current_apk = installed_dir.join("base.apk");
    fs::write(&current_apk, make_apk(&cert_a, "v3")).unwrap();
    let mut pkg = MockPkg::new("com.example.testapp", 10, "1.0.0");
    pkg.cert_sha256 = Some(cert_a_hex.clone());
    pkg.base_apk = Some(current_apk.clone());
    env.write_mock(&[pkg]);
    env.write_badging(
        "app.apk",
        &badging_text("com.example.testapp", 10, "1.0.0", 24, &["arm64-v8a"], None),
    );
    // Backup of versionCode 9 with matching cert.
    backup_fixture(&env, &cert_a, &cert_a_hex, 9);
    env.write_badging(
        "base.apk",
        &badging_text("com.example.testapp", 9, "0.9.0", 24, &["arm64-v8a"], None),
    );

    // uninstall: app is in an external catalog, mock backend removes it.
    let out = env.run(&["uninstall", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Uninstall testapp (com.example.testapp)"), "{s}");
    assert!(!s.contains("Proceed?"), "non-TTY must not ask: {s}");
    assert!(s.contains("Uninstalling\n  ✓ Success"), "{s}");
    assert!(s.contains("Verifying removal"), "{s}");
    assert!(s.contains("  ✓ com.example.testapp removed"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    assert!(env.read_mock()["packages"].as_object().unwrap().is_empty());
    // Uninstalling again fails ("not installed").
    let out = env.run(&["uninstall", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("not installed"),
        "{}",
        TestEnv::stderr(&out)
    );
    // `remove` only handles local-catalog entries: external repo hint.
    let out = env.run(&["remove", "testapp"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("provided by repository 'extra'") && err.contains("apkm repo remove extra"),
        "{err}"
    );

    // Restore installed state for rollback.
    env.write_mock(&[MockPkg {
        package: "com.example.testapp".into(),
        version_code: 10,
        version_name: Some("1.0.0".into()),
        cert_sha256: Some(cert_a_hex.clone()),
        base_apk: Some(current_apk.clone()),
        splits: vec![],
    }]);
    // Missing explicit --to target.
    let out = env.run(&["rollback", "testapp", "--to", "999"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("no backup"),
        "{}",
        TestEnv::stderr(&out)
    );

    // Rollback to the latest backup (versionCode 9).
    let out = env.run(&["rollback", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Rollback testapp (com.example.testapp): versionCode 10 -> 9"),
        "{s}"
    );
    assert!(s.contains("rolling back"), "{s}");
    assert!(s.contains("Backing up"), "{s}");
    assert!(s.contains("Installing\n  ✓ Success"), "{s}");
    assert!(s.contains("Verifying installed\n  ✓ versionCode 9"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    let mock = env.read_mock();
    assert_eq!(mock["packages"]["com.example.testapp"]["version_code"], 9);
    let state = env.read_state();
    assert_eq!(state["installed"]["com.example.testapp"]["version_code"], 9);
    assert_eq!(
        state["installed"]["com.example.testapp"]["cert_sha256"],
        cert_a_hex.as_str()
    );

    // Rollback with a tampered backup (different cert) must be refused.
    let cert_b = fake_cert_der(0x77);
    let dir_b = backup_fixture(&env, &cert_b, &cert_sha256(&cert_b), 7);
    assert!(Path::new(&dir_b).is_dir());
    let out = env.run(&["rollback", "testapp", "--to", "7"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("CERT_PIN_MISMATCH"), "{err}");
    assert!(!err.contains("Installing"), "{err}");
    assert!(
        TestEnv::stdout(&out).is_empty(),
        "{}",
        TestEnv::stdout(&out)
    );
    assert_eq!(
        env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        9
    );
}

#[test]
fn release_json_helper_smoke() {
    // Keep the helper honest: parseable release object with digest.
    let j = release_json(
        "v1.0.0",
        &[("a.apk", 5, "https://github.com/o/r/x", Some("sha256:aa"))],
    );
    let v: serde_json::Value = serde_json::from_str(&j).unwrap();
    assert_eq!(v["tag_name"], "v1.0.0");
    assert_eq!(v["assets"][0]["digest"], "sha256:aa");
}

#[test]
fn rollback_reconciles_stale_state_pin() {
    let cert_b = fake_cert_der(0x11);
    let cert_b_hex = cert_sha256(&cert_b);
    let cert_a = fake_cert_der(0x22);
    let cert_a_hex = cert_sha256(&cert_a);
    let env = TestEnv::new();
    env.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "testapp",
            "com.example.testapp",
            "example/testapp",
            &["app.apk"],
            Some(&cert_b_hex),
            false,
        )]),
    );
    let installed_dir = env.files_dir.join("installed-current");
    fs::create_dir_all(&installed_dir).unwrap();
    let current_apk = installed_dir.join("base.apk");
    fs::write(&current_apk, make_apk(&cert_b, "v3")).unwrap();
    let mut pkg = MockPkg::new("com.example.testapp", 10, "1.0.0");
    pkg.cert_sha256 = Some(cert_b_hex.clone());
    pkg.base_apk = Some(current_apk);
    env.write_mock(&[pkg]);
    let _ = backup_fixture(&env, &cert_b, &cert_b_hex, 9);
    env.write_badging(
        "base.apk",
        &badging_text("com.example.testapp", 9, "0.9.0", 24, &["arm64-v8a"], None),
    );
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

    let out = env.run(&["rollback", "testapp", "--to", "9"]);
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
            "state pin {} for com.example.testapp is stale; installed certificate matches catalog pin {} — will update state pin after a successful rollback",
            cert_a_hex, cert_b_hex
        )),
        "{s}"
    );
    assert_eq!(
        env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        9
    );
    let state = env.read_state();
    assert_eq!(
        state["installed"]["com.example.testapp"]["cert_sha256"],
        cert_b_hex
    );
    assert_eq!(state["installed"]["com.example.testapp"]["version_code"], 9);
    let log = fs::read_to_string(env.data.join("logs/apkm.log")).unwrap_or_default();
    assert!(
        log.contains(&format!(
            "state pin updated to catalog pin {} after rollback",
            cert_b_hex
        )),
        "{log}"
    );
}
