mod common;

use std::fs;
use std::os::unix::io::AsRawFd;

use common::{
    app_json, badging_text, catalog_json, cert_sha256, fake_cert_der, make_apk, write_exec,
    MockPkg, TestEnv,
};
use serde_json::json;

struct Setup {
    env: TestEnv,
    #[allow(dead_code)]
    cert: Vec<u8>,
    #[allow(dead_code)]
    cert_hex: String,
}

fn setup(pin_catalog: bool, mock: &[MockPkg]) -> Setup {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);
    let pin = if pin_catalog {
        Some(cert_hex.as_str())
    } else {
        None
    };
    env.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "testapp",
            "com.example.testapp",
            "example/testapp",
            &["app.apk"],
            pin,
            false,
        )]),
    );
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

fn install_pkg(env: &TestEnv, cert: &[u8], cert_hex: &str, vc: i64, vname: &str) -> MockPkg {
    let dir = env.files_dir.join("installed");
    fs::create_dir_all(&dir).unwrap();
    let base = dir.join(format!("base-{}.apk", vc));
    fs::write(&base, make_apk(cert, "v2")).unwrap();
    let mut p = MockPkg::new("com.example.testapp", vc, vname);
    p.cert_sha256 = Some(cert_hex.to_string());
    p.base_apk = Some(base);
    p
}

#[test]
fn post_install_verification_failure_blocks_state() {
    let s = setup(false, &[]);
    let apk = make_apk(&s.cert, "v2");
    publish(&s.env, "v1.0.0", 10, "1.0.0", &apk, None);
    let out = s.env.run(&["update"]);
    assert!(TestEnv::stdout(&out).contains("failed: 0"));

    // Backend reports Success, but the device claims a different versionCode.
    let out = s
        .env
        .run_env(&["install", "testapp"], &[("APKM_MOCK_REPORTED_VC", "9")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("Installing\n  ✓ Success"), "{txt}");
    assert!(
        txt.contains("post-install verification failed: expected versionCode 10, device reports versionCode 9"),
        "{txt}"
    );
    assert!(txt.contains("Failed: 1"), "{txt}");
    assert!(!txt.contains("Complete!"), "{txt}");
    // State must not be recorded when verification fails.
    let state = s.env.read_state();
    assert!(
        state["installed"].get("com.example.testapp").is_none(),
        "state must not contain the app: {state}"
    );
    // The simulated device indeed reports the wrong versionCode.
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        9
    );
}

#[test]
fn runtime_gate_rejects_lower_vc_and_allow_downgrade_installs() {
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);
    let s = setup(true, &[]);
    let installed = install_pkg(&s.env, &cert, &cert_hex, 158, "1.0.0");
    s.env.write_mock(&[installed]);

    // Release looks newer by versionName (1.1.0 > 1.0.0) but its APK is vc 157 < 158.
    let apk157 = make_apk(&cert, "v3");
    publish(&s.env, "v1.1.0", 157, "1.1.0", &apk157, None);
    let out = s.env.run(&["update"]);
    assert!(TestEnv::stdout(&out).contains("failed: 0"));

    let out = s.env.run(&["upgrade", "testapp"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("versionCode 157 is older than installed 158 (use --allow-downgrade)"),
        "{txt}"
    );
    assert!(
        !txt.contains("Installing"),
        "backend must not be invoked: {txt}"
    );
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        158
    );
    assert!(
        !s.env.data.join("backups/com.example.testapp/158").exists(),
        "no backup should be made after the runtime gate refuses"
    );
    let state = s.env.read_state();
    assert!(state["installed"].get("com.example.testapp").is_none());

    // With --allow-downgrade the same APK installs.
    let out = s.env.run(&["upgrade", "testapp", "--allow-downgrade"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    // Plan was "upgrade" by versionName; runtime gate accepts because --allow-downgrade.
    assert!(txt.contains("✓ versionCode 158 -> 157"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        157
    );
    let state = s.env.read_state();
    assert_eq!(
        state["installed"]["com.example.testapp"]["version_code"],
        157
    );
    assert!(s
        .env
        .data
        .join("backups/com.example.testapp/158/meta.json")
        .is_file());
}

#[test]
fn runtime_gate_installs_higher_vc_with_equal_or_lower_versionname() {
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);

    // Equal versionName, --reinstall, APK vc 101 > installed vc 100 -> installs.
    let s = setup(true, &[]);
    let installed = install_pkg(&s.env, &cert, &cert_hex, 100, "1.0.0");
    s.env.write_mock(&[installed]);
    let apk101 = make_apk(&cert, "v3");
    publish(&s.env, "v1.0.0", 101, "1.0.0", &apk101, None);
    assert!(TestEnv::stdout(&s.env.run(&["update"])).contains("failed: 0"));
    let out = s.env.run(&["install", "testapp", "--reinstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✓ versionCode 100 -> 101"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        101
    );
    assert_eq!(
        s.env.read_state()["installed"]["com.example.testapp"]["version_code"],
        101
    );

    // Lower versionName (0.9.0 < 1.0.0), --allow-downgrade, APK vc 100 > installed 99 -> installs.
    let s2 = setup(true, &[]);
    let installed = install_pkg(&s2.env, &cert, &cert_hex, 99, "1.0.0");
    s2.env.write_mock(&[installed]);
    let apk100 = make_apk(&cert, "v2");
    publish(&s2.env, "v0.9.0", 100, "0.9.0", &apk100, None);
    assert!(TestEnv::stdout(&s2.env.run(&["update"])).contains("failed: 0"));
    let out = s2.env.run(&["upgrade", "testapp", "--dry-run"]);
    assert!(
        TestEnv::stdout(&out).contains(
            "skip testapp: installed versionName is newer than release; versionCode unknown until download (use --allow-downgrade)"
        ),
        "{}",
        TestEnv::stdout(&out)
    );
    let out = s2.env.run(&["upgrade", "testapp", "--allow-downgrade"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✓ versionCode 99 -> 100"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert_eq!(
        s2.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        100
    );
    assert_eq!(
        s2.env.read_state()["installed"]["com.example.testapp"]["version_code"],
        100
    );
}

#[test]
fn dry_run_takes_no_lock_and_held_lock_blocks_only_real_upgrade() {
    let env = TestEnv::new();
    // Fresh data dir: dry-run must not create the lock file (even without cache).
    let out = env.run(&["upgrade", "--dry-run"]);
    assert!(!env.data.join("lock").exists(), "dry-run created lock file");
    let _ = out;

    assert_eq!(env.run(&["update"]).status.code(), Some(0));
    fs::remove_file(env.data.join("lock")).unwrap();
    let out = env.run(&["upgrade", "--dry-run"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    assert!(!env.data.join("lock").exists(), "dry-run created lock file");

    // Hold an exclusive flock and verify dry-run still works while upgrade fails.
    let lock_path = env.data.join("lock");
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0);
    let out = env.run(&["upgrade", "--dry-run"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "dry-run must ignore lock: {}",
        TestEnv::stderr(&out)
    );
    let out = env.run(&["upgrade"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("another apkm process"),
        "{}",
        TestEnv::stderr(&out)
    );
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
    drop(f);
    let out = env.run(&["upgrade"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(TestEnv::stdout(&out).contains("Nothing to do."));
}

#[test]
fn quiet_shows_backup_failure_and_unsupported_digest() {
    // Backup failure is printed even with -q; install continues.
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);
    let s = setup(true, &[]);
    let installed = install_pkg(&s.env, &cert, &cert_hex, 10, "1.0.0");
    s.env.write_mock(&[installed]);
    let apk = make_apk(&cert, "v3");
    publish(&s.env, "v1.1.0", 11, "1.1.0", &apk, None);
    assert!(TestEnv::stdout(&s.env.run(&["update"])).contains("failed: 0"));
    fs::write(s.env.data.join("backups"), b"blocker").unwrap();
    let out = s.env.run(&["upgrade", "testapp", "-q"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✗ backup failed (continuing):"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert!(
        !txt.contains("Resolving apps"),
        "quiet must suppress step lines: {txt}"
    );
    assert_eq!(
        s.env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        11
    );

    // Unsupported digest is printed even with -q; install continues.
    let env2 = TestEnv::new();
    let cert2 = fake_cert_der(0x11);
    env2.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "testapp",
            "com.example.testapp",
            "example/testapp",
            &["app.apk"],
            None,
            false,
        )]),
    );
    let apk2 = make_apk(&cert2, "v2");
    publish(&env2, "v1.0.0", 10, "1.0.0", &apk2, Some("md5:abcd"));
    assert!(TestEnv::stdout(&env2.run(&["update"])).contains("failed: 0"));
    let out = env2.run(&["install", "testapp", "-q"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("✗ unsupported digest 'md5:abcd'"), "{txt}");
    assert!(txt.contains("Complete!"), "{txt}");
    assert_eq!(
        env2.read_mock()["packages"]["com.example.testapp"]["version_code"],
        10
    );
}

#[test]
fn repo_urls_must_be_https_and_bad_config_names_are_contained() {
    let env = TestEnv::new();
    let cat_path = env.write_repo_catalog(
        "extra",
        &catalog_json(&[app_json(
            "x",
            "com.example.x",
            "o/r",
            &["x.apk"],
            None,
            false,
        )]),
    );
    for bad in [
        "http://example.com/catalog.json",
        "HTTP://example.com/catalog.json",
        "Http://example.com/catalog.json",
    ] {
        let out = env.run(&["repo", "add", "bad", bad]);
        assert_eq!(out.status.code(), Some(1), "{bad}");
        assert!(
            TestEnv::stderr(&out).to_lowercase().contains("https"),
            "{}",
            TestEnv::stderr(&out)
        );
        assert!(!env.config.exists(), "config must not be written for {bad}");
    }
    let out = env.run(&["repo", "add", "bad", "ftp://example.com/catalog.json"]);
    assert_eq!(out.status.code(), Some(1));

    // Config with a traversal name: list/update warn, remove refuses, no files outside cache/repos touched.
    let cfg = json!({
        "repos": [{"name": "../evil", "url": cat_path.to_string_lossy()}],
    });
    fs::create_dir_all(env.config.parent().unwrap()).unwrap();
    fs::write(&env.config, cfg.to_string()).unwrap();
    fs::create_dir_all(env.data.join("cache")).unwrap();
    let sentinel = env.data.join("cache/evil.json");
    fs::write(&sentinel, "sentinel").unwrap();

    let out = env.run(&["repo", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let txt = TestEnv::stdout(&out);
    assert!(txt.contains("../evil"), "{txt}");
    assert!(txt.contains("error"), "{txt}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel");

    let out = env.run(&["repo", "remove", "../evil"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("invalid repository name"),
        "{}",
        TestEnv::stderr(&out)
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel");
    let cfg_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&env.config).unwrap()).unwrap();
    assert_eq!(cfg_after["repos"].as_array().unwrap().len(), 1);

    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {} stderr: {}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("repository '../evil' skipped: invalid repository name"),
        "{txt}"
    );
    assert!(txt.contains("failed: 0"), "{txt}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel");

    // Remote repo fetch passes --max-filesize on the curl argv.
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
    let out = env.run(&[
        "repo",
        "add",
        "remote",
        "https://github.com/example/catalog/releases/download/v1/catalog.json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let logs = env.fake_curl_logs().join("\n");
    assert!(logs.contains("--max-filesize 5242880"), "{logs}");
    assert!(logs.contains("--max-redirs 5"), "{logs}");
}

#[test]
fn doctor_su_probe_requires_cmd_package_list_packages() {
    let env = TestEnv::new();
    env.write_api_raw(
        "rate_limit",
        200,
        &[],
        r#"{"resources":{"core":{"limit":60,"remaining":55,"reset":1767000000}}}"#,
        None,
    );
    // Non-mock device queries go through fake getprop/pm.
    write_exec(
        &env.bin_dir.join("getprop"),
        "#!/bin/sh\ncase \"$1\" in\n  ro.build.version.sdk) echo 36 ;;\n  ro.product.cpu.abilist) echo 'arm64-v8a,armeabi-v7a' ;;\n  *) echo '' ;;\nesac\n",
    );
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.one versionCode:1'\n",
    );

    // su id works but `cmd package list packages` fails -> FAIL + backend fails.
    env.write_fake_su(false);
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "su")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("[FAIL] su: root shell via su works but `cmd package list packages` failed"),
        "{s}"
    );
    assert!(
        s.contains("[FAIL] backend: su (configured, probe failed)"),
        "{s}"
    );

    // Working su passes, and auto-detect selects su when rish/ghostlock are unavailable.
    env.write_fake_su(true);
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "su")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("[PASS] su: root shell via su works (cmd package list packages ok)"),
        "{s}"
    );
    assert!(s.contains("[PASS] backend: su (configured)"), "{s}");
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "auto")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    assert!(TestEnv::stdout(&out).contains("[PASS] backend: su (auto)"));

    // Auto-detect must not select su when the pm probe fails.
    env.write_fake_su(false);
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "auto")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stdout(&out)
        .contains("[FAIL] backend: none available (tried ghostlock, su, shizuku)"));
}

#[test]
fn uppercase_state_pin_and_backup_path_traversal() {
    let cert = fake_cert_der(0x11);
    let cert_hex = cert_sha256(&cert);
    let upper = cert_hex.to_uppercase();
    let env = TestEnv::new();
    env.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "testapp",
            "com.example.testapp",
            "example/testapp",
            &["app.apk"],
            Some(&cert_hex),
            false,
        )]),
    );
    let installed = install_pkg(&env, &cert, &cert_hex, 10, "1.0.0");
    env.write_mock(&[installed]);
    fs::write(
        env.data.join("state.json"),
        json!({
            "schema": 1,
            "installed": {
                "com.example.testapp": {
                    "cert_sha256": upper,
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
    // Valid backup vc 9.
    let dir9 = env.data.join("backups/com.example.testapp/9");
    fs::create_dir_all(&dir9).unwrap();
    fs::write(dir9.join("base.apk"), make_apk(&cert, "v2")).unwrap();
    fs::write(
        dir9.join("meta.json"),
        json!({
            "package": "com.example.testapp",
            "version_code": 9,
            "version_name": "0.9.0",
            "cert_sha256": cert_hex,
            "created_at": apkm::util::now_unix(),
            "files": ["base.apk"],
            "app_id": "testapp"
        })
        .to_string(),
    )
    .unwrap();
    // Malicious backup vc 8: meta.files escapes the backup directory.
    let dir8 = env.data.join("backups/com.example.testapp/8");
    fs::create_dir_all(&dir8).unwrap();
    fs::write(
        dir8.join("meta.json"),
        json!({
            "package": "com.example.testapp",
            "version_code": 8,
            "version_name": "0.8.0",
            "cert_sha256": cert_hex,
            "created_at": apkm::util::now_unix(),
            "files": ["../9/base.apk"],
            "app_id": "testapp"
        })
        .to_string(),
    )
    .unwrap();
    env.write_badging(
        "base.apk",
        &badging_text("com.example.testapp", 9, "0.9.0", 24, &["arm64-v8a"], None),
    );

    // info: uppercase state pin must not look like a conflict.
    let out = env.run(&["info", "testapp"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("(catalog+state)"), "{s}");
    assert!(!s.contains("CONFLICT"), "{s}");

    // rollback to 8 rejects the unsafe meta.files entry before reading files.
    let out = env.run(&["rollback", "testapp", "--to", "8"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("invalid backup file name"), "{err}");
    assert_eq!(
        env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        10
    );

    // rollback to 9 works with the uppercase state pin (no false PIN_CONFLICT).
    let out = env.run(&["rollback", "testapp", "--to", "9"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {} stderr: {}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Complete!"), "{s}");
    assert_eq!(
        env.read_mock()["packages"]["com.example.testapp"]["version_code"],
        9
    );
}

#[test]
fn auto_backend_failure_reports_rish_error_su_status_and_hint() {
    let env = TestEnv::new();
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.fake versionCode:1'\n",
    );
    write_exec(
        &env.home.join("rish"),
        "#!/bin/sh\necho 'Request timeout. The connection between Termux and Shizuku timed out.' >&2\nexit 0\n",
    );
    write_exec(
        &env.bin_dir.join("su"),
        "#!/bin/sh\necho 'su: denied' >&2\nexit 1\n",
    );
    let out = env.run_env(
        &["uninstall", "-y", "com.example.fake"],
        &[("APKM_BACKEND", "auto")],
    );
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("no working install backend found (tried ghostlock, su, shizuku)"),
        "{err}"
    );
    assert!(
        err.contains("  ghostlock: skipped (rish unavailable)"),
        "{err}"
    );
    assert!(err.contains("  su: su not available or not root"), "{err}");
    assert!(
        err.contains("  shizuku: rish ")
            && err.contains("did not answer as uid 2000: Request timeout."),
        "{err}"
    );
    assert!(
        err.contains("hint: the backend is how apkm runs `cmd package install`:"),
        "{err}"
    );
    assert!(err.contains("apkm doctor"), "{err}");
    assert!(err.contains("start it again"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
fn auto_backend_failure_reports_su_pm_failure_and_missing_rish() {
    let env = TestEnv::new();
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.fake versionCode:1'\n",
    );
    env.write_fake_su(false);
    let out = env.run_env(
        &["uninstall", "-y", "com.example.fake"],
        &[("APKM_BACKEND", "auto")],
    );
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("  ghostlock: skipped (rish unavailable)"),
        "{err}"
    );
    assert!(
        err.contains("  su: root shell via su works but `cmd package list packages` failed"),
        "{err}"
    );
    assert!(
        err.contains("  shizuku: rish ") && err.contains("not found"),
        "{err}"
    );
    assert!(err.contains("hint: the backend is how apkm runs"), "{err}");
}

#[test]
fn doctor_reports_ghostlock_probe_failure_and_selects_shizuku() {
    let env = TestEnv::new();
    write_exec(
        &env.bin_dir.join("getprop"),
        "#!/bin/sh\ncase \"$1\" in\n  ro.build.version.sdk) echo 36 ;;\n  ro.product.cpu.abilist) echo 'arm64-v8a,armeabi-v7a' ;;\n  *) echo '' ;;\nesac\n",
    );
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.one versionCode:1'\n",
    );
    write_exec(
        &env.home.join("rish"),
        "#!/bin/sh\ncase \"$2\" in\n  *ghostlock-root*) echo '1000' ;;\n  *) echo '2000' ;;\nesac\nexit 0\n",
    );
    write_exec(
        &env.bin_dir.join("su"),
        "#!/bin/sh\necho 'su: denied' >&2\nexit 1\n",
    );
    write_exec(
        &env.bin_dir.join("aapt2"),
        "#!/bin/sh\necho 'Android Asset Packaging Tool (aapt) 2.19-fake'\n",
    );
    let out = env.run_env(&["doctor"], &[("APKM_BACKEND", "auto")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("[FAIL] ghostlock: probe failed (/data/local/tmp/ghostlock-root -c 'id -u' did not return uid 0)"),
        "{s}"
    );
    assert!(s.contains("[PASS] shizuku: rish runs as uid 2000"), "{s}");
    assert!(s.contains("[PASS] backend: shizuku (auto)"), "{s}");
}

#[test]
fn auto_backend_failure_redacts_uid_like_rish_output() {
    let env = TestEnv::new();
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.fake versionCode:1'\n",
    );
    write_exec(
        &env.home.join("rish"),
        "#!/bin/sh\necho '123456789'\nexit 0\n",
    );
    write_exec(
        &env.bin_dir.join("su"),
        "#!/bin/sh\necho 'su: denied' >&2\nexit 1\n",
    );
    let out = env.run_env(
        &["uninstall", "-y", "com.example.fake"],
        &[("APKM_BACKEND", "auto"), ("GITHUB_TOKEN", "123456789")],
    );
    assert_eq!(out.status.code(), Some(1));
    let combined = format!("{}\n{}", TestEnv::stdout(&out), TestEnv::stderr(&out));
    assert!(!combined.contains("123456789"), "{combined}");
    assert!(
        combined.contains("did not answer as uid 2000"),
        "{combined}"
    );
    assert!(combined.contains("shizuku:"), "{combined}");
    assert!(!combined.contains("panicked"), "{combined}");
}
