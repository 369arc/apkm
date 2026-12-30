mod common;

use common::{
    app_json, badging_text, catalog_json, cert_sha256, fake_cert_der, make_apk, write_exec, TestEnv,
};
use std::fs;
use std::path::{Path, PathBuf};

fn setup_install_env() -> TestEnv {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x11);
    let _ = cert_sha256(&cert);
    env.add_local_repo(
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
    publish_app(
        &env,
        "testapp",
        "example/testapp",
        "com.example.testapp",
        10,
        "1.0.0",
        &cert,
    );
    let out = env.run(&["update"]);
    assert!(
        TestEnv::stdout(&out).contains("failed: 0"),
        "{}",
        TestEnv::stdout(&out)
    );
    // Sentinel: appears in available cache. mock_device.json must stay untouched
    // by non-mock backends.
    env.write_mock(&[]);
    env
}

fn publish_app(
    env: &TestEnv,
    _app: &str,
    repo: &str,
    package: &str,
    vc: i64,
    vname: &str,
    cert: &[u8],
) {
    let apk = make_apk(cert, "v2");
    let sha = test_sha(&apk);
    let asset = format!("{}.apk", package.rsplit('.').next().unwrap_or("app"));
    let asset = if package == "com.example.testapp" {
        "app.apk".to_string()
    } else {
        asset
    };
    env.write_download(&asset, &apk);
    let url = format!(
        "https://github.com/{}/releases/download/v1.0.0/{}",
        repo, asset
    );
    env.write_latest(
        repo,
        "v1.0.0",
        &[(
            &asset,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    env.write_badging(
        &asset,
        &badging_text(package, vc, vname, 24, &["arm64-v8a"], None),
    );
}

fn test_sha(bytes: &[u8]) -> String {
    // common::sha256_hex is public
    common::sha256_hex(bytes)
}

fn write_fake_device(env: &TestEnv, testapp_installed: bool) {
    write_exec(
        &env.bin_dir.join("getprop"),
        "#!/bin/sh\ncase \"$1\" in\n  ro.build.version.sdk) echo 36 ;;\n  ro.product.cpu.abilist) echo 'arm64-v8a' ;;\n  *) echo '' ;;\nesac\n",
    );
    let pm = if testapp_installed {
        "#!/bin/sh\ncase \"$1\" in\n  list) printf 'package:com.android.settings versionCode:1\\npackage:com.example.testapp versionCode:10\\n' ;;\n  *) : ;;\nesac\n"
    } else {
        "#!/bin/sh\ncase \"$1\" in\n  list) printf 'package:com.android.settings versionCode:1\\n' ;;\n  *) : ;;\nesac\n"
    };
    write_exec(&env.bin_dir.join("pm"), pm);
}

fn write_fake_rish(env: &TestEnv, install_out: &str, uninstall_out: &str) -> PathBuf {
    let log = env.files_dir.join("rish.log");
    let inst = env.files_dir.join("rish_install_out.txt");
    let uninst = env.files_dir.join("rish_uninstall_out.txt");
    fs::write(&inst, install_out).unwrap();
    fs::write(&uninst, uninstall_out).unwrap();
    let script = format!(
        r#"#!/bin/sh
cmd="$2"
printf '%s\n===\n' "$cmd" >> '{log}'
case "$cmd" in
  *ghostlock-root*)
    printf 'STAGED 1\n\n__APKPM_RC=0\n' ;;
  *"rm -rf"*)
    printf '\n__APKPM_RC=0\n' ;;
  *"cmd package uninstall"*)
    cat '{uninst}' ;;
  *)
    cat '{inst}' ;;
esac
exit 0
"#,
        log = log.display(),
        inst = inst.display(),
        uninst = uninst.display()
    );
    let path = env.home.join("rish");
    write_exec(&path, &script);
    path
}

fn write_fake_su(env: &TestEnv, out: &str) -> PathBuf {
    let log = env.files_dir.join("su.log");
    let outf = env.files_dir.join("su_out.txt");
    fs::write(&outf, out).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat '{}'\nexit 0\n",
        log.display(),
        outf.display()
    );
    let path = env.bin_dir.join("su");
    write_exec(&path, &script);
    path
}

fn assert_state_untouched(env: &TestEnv, mock_before: &str) {
    let state = env.read_state();
    assert!(
        state["installed"].get("com.example.testapp").is_none(),
        "state must not record the failed install: {state}"
    );
    assert_eq!(
        fs::read_to_string(env.data.join("mock_device.json")).unwrap(),
        mock_before,
        "mock_device.json must stay untouched"
    );
}

fn staging_dirs_left(env: &TestEnv) -> usize {
    let root = env.root.join("ext/Android/data/com.termux/files");
    match fs::read_dir(&root) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("apkpm-stage-"))
            .count(),
        Err(_) => 0,
    }
}

#[test]
fn ghostlock_rish_install_rejects_success_with_bad_rc_and_missing_marker() {
    let env = setup_install_env();
    write_fake_device(&env, false);
    let mock_before = fs::read_to_string(env.data.join("mock_device.json")).unwrap();

    // Staging succeeds (STAGED + RC=0), install script says Success but rc=1.
    write_fake_rish(&env, "Success\n\n__APKPM_RC=1\n", "");
    let out = env.run_env(&["install", "testapp"], &[("APKPM_BACKEND", "ghostlock")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("install failed: Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert!(txt.contains("Failed: 1"), "{txt}");
    assert!(!txt.contains("Complete!"), "{txt}");
    assert_state_untouched(&env, &mock_before);
    let log = fs::read_to_string(env.files_dir.join("rish.log")).unwrap();
    assert!(
        log.contains("ghostlock-root"),
        "staging via ghostlock-root expected: {log}"
    );
    assert!(log.contains("rm -rf"), "cleanup must run: {log}");
    assert!(log.contains("cmd package install -r --user 0"), "{log}");
    assert_eq!(
        fs::read_dir(env.data.join("run"))
            .map(|rd| rd.count())
            .unwrap_or(0),
        0,
        "run/ must be cleaned up"
    );

    // Output without __APKPM_RC marker must not be accepted either.
    write_fake_rish(&env, "Success\n", "");
    let out = env.run_env(&["install", "testapp"], &[("APKPM_BACKEND", "ghostlock")]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains(
            "install failed: Failure [missing __APKPM_RC marker but output reported Success]"
        ),
        "{txt}"
    );
    assert_state_untouched(&env, &mock_before);
}

#[test]
fn shizuku_install_single_and_split_reject_success_with_bad_rc() {
    // Single APK via shizuku.
    let env = setup_install_env();
    write_fake_device(&env, false);
    let mock_before = fs::read_to_string(env.data.join("mock_device.json")).unwrap();
    write_fake_rish(&env, "Success\n\n__APKPM_RC=1\n", "");
    let ext = env.root.join("ext");
    let out = env.run_env(
        &["install", "testapp"],
        &[
            ("APKPM_BACKEND", "shizuku"),
            ("EXTERNAL_STORAGE", ext.to_str().unwrap()),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("install failed: Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert_state_untouched(&env, &mock_before);
    let log = fs::read_to_string(env.files_dir.join("rish.log")).unwrap();
    assert!(log.contains("cmd package install -r --user 0"), "{log}");
    assert_eq!(
        staging_dirs_left(&env),
        0,
        "external staging must be removed"
    );

    // Split APK set via shizuku: base + 2 splits.
    let env2 = TestEnv::new();
    let cert = fake_cert_der(0x22);
    env2.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "splitapp",
            "com.example.splitapp",
            "example/splitapp",
            &["splitapp-*.apk"],
            None,
            true,
        )]),
    );
    let base_apk = make_apk(&cert, "v3");
    let arm_apk = make_apk(&cert, "v2");
    let dpi_apk = make_apk(&cert, "v2");
    let assets: [(&str, &[u8], Option<&str>); 3] = [
        ("splitapp-base.apk", &base_apk, None),
        (
            "splitapp-config.arm64_v8a.apk",
            &arm_apk,
            Some("config.arm64_v8a"),
        ),
        (
            "splitapp-config.xxhdpi.apk",
            &dpi_apk,
            Some("config.xxhdpi"),
        ),
    ];
    let mut rel = Vec::new();
    for (name, bytes, split) in assets {
        let sha = env2.write_download(name, bytes);
        let url = format!(
            "https://github.com/example/splitapp/releases/download/v1.0.0/{}",
            name
        );
        rel.push((
            name.to_string(),
            bytes.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
        env2.write_badging(
            name,
            &badging_text(
                "com.example.splitapp",
                20,
                "1.0.0",
                24,
                &["arm64-v8a"],
                split,
            ),
        );
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = rel
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env2.write_latest("example/splitapp", "v1.0.0", &refs, None);
    let out = env2.run(&["update"]);
    assert!(
        TestEnv::stdout(&out).contains("failed: 0"),
        "{}",
        TestEnv::stdout(&out)
    );
    env2.write_mock(&[]);
    write_fake_device(&env2, false);
    let mock_before = fs::read_to_string(env2.data.join("mock_device.json")).unwrap();
    let split_out =
        "Success: created install session [123]\nSuccess\nSuccess\nSuccess\n\n__APKPM_RC=1\n";
    write_fake_rish(&env2, split_out, "");
    let ext2 = env2.root.join("ext");
    let out = env2.run_env(
        &["install", "splitapp"],
        &[
            ("APKPM_BACKEND", "shizuku"),
            ("EXTERNAL_STORAGE", ext2.to_str().unwrap()),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("install failed: Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    let mock_after = fs::read_to_string(env2.data.join("mock_device.json")).unwrap();
    assert_eq!(mock_after, mock_before);
    let state = env2.read_state();
    assert!(state["installed"].get("com.example.splitapp").is_none());
    let log = fs::read_to_string(env2.files_dir.join("rish.log")).unwrap();
    assert!(log.contains("install-create"), "{log}");
    assert!(log.contains("install-write"), "{log}");
    assert!(log.contains("install-commit"), "{log}");
    assert_eq!(staging_dirs_left(&env2), 0);
}

#[test]
fn su_install_rejects_success_with_bad_rc_and_missing_marker() {
    let env = setup_install_env();
    write_fake_device(&env, false);
    let mock_before = fs::read_to_string(env.data.join("mock_device.json")).unwrap();

    write_fake_su(&env, "Success\n\n__APKPM_RC=1\n");
    let out = env.run_env(&["install", "testapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("install failed: Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert_state_untouched(&env, &mock_before);
    let log = fs::read_to_string(env.files_dir.join("su.log")).unwrap();
    assert!(log.contains("/system/bin/sh"), "{log}");
    assert!(log.contains(".sh"), "{log}");
    assert_eq!(
        fs::read_dir(env.data.join("run"))
            .map(|rd| rd.count())
            .unwrap_or(0),
        0
    );

    // No marker -> still failure.
    write_fake_su(&env, "Success\n");
    let out = env.run_env(&["install", "testapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(out.status.code(), Some(1));
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains(
            "install failed: Failure [missing __APKPM_RC marker but output reported Success]"
        ),
        "{txt}"
    );
    assert_state_untouched(&env, &mock_before);
}

#[test]
fn su_uninstall_rejects_success_with_bad_rc() {
    let env = TestEnv::new();
    env.add_local_repo(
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
    write_fake_device(&env, true);
    write_fake_su(&env, "Success\n\n__APKPM_RC=1\n");
    env.write_mock(&[]);
    let mock_before = fs::read_to_string(env.data.join("mock_device.json")).unwrap();
    let out = env.run_env(&["uninstall", "testapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("Uninstalling\n  ✗ Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert!(
        txt.contains("uninstall failed: Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert!(!txt.contains("Complete!"), "{txt}");
    assert!(!txt.contains("removed"), "{txt}");
    assert_state_untouched(&env, &mock_before);
    // Package still present on the simulated device (fake pm still lists it).
    let out = env.run_env(&["uninstall", "testapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(out.status.code(), Some(1), "still installed as before");
}

#[test]
fn rish_uninstall_rejects_success_with_bad_rc() {
    let env = TestEnv::new();
    env.add_local_repo(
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
    write_fake_device(&env, true);
    write_fake_rish(&env, "", "Success\n\n__APKPM_RC=1\n");
    env.write_mock(&[]);
    let mock_before = fs::read_to_string(env.data.join("mock_device.json")).unwrap();
    let out = env.run_env(&["uninstall", "testapp"], &[("APKPM_BACKEND", "ghostlock")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let txt = TestEnv::stdout(&out);
    assert!(
        txt.contains("Uninstalling\n  ✗ Failure [script rc=1 but output reported Success]"),
        "{txt}"
    );
    assert!(!txt.contains("Complete!"), "{txt}");
    assert_state_untouched(&env, &mock_before);
    let log = fs::read_to_string(env.files_dir.join("rish.log")).unwrap();
    assert!(
        log.contains("cmd package uninstall --user 0 -k 'com.example.testapp'"),
        "{log}"
    );
    // Still installed: removing again still reaches the backend (not "not installed").
    let out = env.run_env(&["uninstall", "testapp"], &[("APKPM_BACKEND", "ghostlock")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stdout(&out).contains("Uninstalling"),
        "{}",
        TestEnv::stdout(&out)
    );
}

#[allow(dead_code)]
fn _unused(_p: &Path) {}
