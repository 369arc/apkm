mod common;

use common::{app_json, catalog_json, cert_sha256, fake_cert_der, write_exec, MockPkg, TestEnv};
use serde_json::json;
use std::fs;

fn state_with_pin(pkg: &str, app_id: &str, cert_hex: &str) -> String {
    let doc = json!({
        "schema": 1,
        "installed": {
            pkg: {
                "cert_sha256": cert_hex,
                "version_code": 10,
                "version_name": "1.0.0",
                "release_tag": "v1.0.0",
                "app_id": app_id,
                "updated_at": 1
            }
        }
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap();
    s.push('\n');
    s
}

fn mock_installed(env: &TestEnv, pkg: &str, cert_hex: &str) {
    let mut p = MockPkg::new(pkg, 10, "1.0.0");
    p.cert_sha256 = Some(cert_hex.to_string());
    env.write_mock(&[p]);
}

#[test]
fn remove_local_not_installed_removes_entry_and_keeps_state() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x11));
    env.write_local_catalog(&[
        app_json(
            "localapp",
            "com.example.localapp",
            "example/localapp",
            &["app-*.apk"],
            Some(&cert_hex),
            false,
        ),
        app_json(
            "otherapp",
            "com.example.otherapp",
            "example/otherapp",
            &["other-*.apk"],
            None,
            false,
        ),
    ]);
    let state = state_with_pin("com.example.localapp", "localapp", &cert_hex);
    fs::write(env.data.join("state.json"), &state).unwrap();

    // Remove by id.
    let out = env.run(&["remove", "localapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Removed 'localapp' from local catalog."), "{s}");
    assert!(s.contains("not installed"), "{s}");
    assert!(!s.contains("Uninstalling"), "{s}");
    assert!(!s.contains('\u{1b}') && !s.contains('\r'));
    let local = env.read_local_catalog();
    let apps = local["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0]["id"], "otherapp");
    assert_eq!(
        fs::read_to_string(env.data.join("state.json")).unwrap(),
        state
    );

    // Remove the last entry by package name; the file stays with apps: [].
    let out = env.run(&["remove", "com.example.otherapp"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Removed 'otherapp' from local catalog."), "{s}");
    let local = env.read_local_catalog();
    assert!(local["apps"].as_array().unwrap().is_empty());
    assert!(env.data.join("local-catalog.json").is_file());
    assert_eq!(
        fs::read_to_string(env.data.join("state.json")).unwrap(),
        state
    );
}

#[test]
fn remove_local_installed_non_tty_leaves_installed_with_hint() {
    for args in [vec!["remove", "localapp"], vec!["remove", "localapp", "-y"]] {
        let env = TestEnv::new();
        let cert_hex = cert_sha256(&fake_cert_der(0x12));
        env.write_local_catalog(&[app_json(
            "localapp",
            "com.example.localapp",
            "example/localapp",
            &["app-*.apk"],
            Some(&cert_hex),
            false,
        )]);
        mock_installed(&env, "com.example.localapp", &cert_hex);

        let out = env.run(&args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: stdout:\n{}\nstderr:\n{}",
            TestEnv::stdout(&out),
            TestEnv::stderr(&out)
        );
        let s = TestEnv::stdout(&out);
        assert!(s.contains("Removed 'localapp' from local catalog."), "{s}");
        assert!(
            s.contains("app left installed (use --uninstall or 'apkpm uninstall localapp')"),
            "{s}"
        );
        assert!(!s.contains("Uninstalling"), "{s}");
        assert!(!s.contains("Proceed?"), "{s}");
        assert!(env.read_local_catalog()["apps"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(env.read_mock()["packages"]
            .as_object()
            .unwrap()
            .contains_key("com.example.localapp"));
    }
}

#[test]
fn remove_local_uninstall_flag_removes_record_and_uninstalls() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x13));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    mock_installed(&env, "com.example.localapp", &cert_hex);
    let state = state_with_pin("com.example.localapp", "localapp", &cert_hex);
    fs::write(env.data.join("state.json"), &state).unwrap();

    let out = env.run(&["remove", "localapp", "--uninstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(!s.contains("Proceed?"), "{s}");
    assert!(s.contains("Uninstalling\n  ✓ Success"), "{s}");
    assert!(s.contains("Verifying removal"), "{s}");
    assert!(s.contains("  ✓ com.example.localapp removed"), "{s}");
    assert!(s.contains("Removed 'localapp' from local catalog."), "{s}");
    assert!(s.contains("Uninstalled com.example.localapp."), "{s}");
    assert!(env.read_local_catalog()["apps"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(env.read_mock()["packages"].as_object().unwrap().is_empty());
    // State/pin is preserved.
    assert_eq!(
        fs::read_to_string(env.data.join("state.json")).unwrap(),
        state
    );
}

#[test]
fn remove_uninstall_keep_data_passes_k_to_backend_argv() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x14));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    let log = env.files_dir.join("su.log");
    let marker = env.files_dir.join("uninstalled");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
p="$2"
p="${{p#/system/bin/sh }}"
p="${{p#\'}}"
p="${{p%\'}}"
cat "$p" >> '{log}'
: > '{marker}'
printf 'Success\n\n__APKPM_RC=0\n'
"#,
        log = log.display(),
        marker = marker.display()
    );
    write_exec(&env.bin_dir.join("su"), &script);
    write_exec(
        &env.bin_dir.join("pm"),
        &format!(
            "#!/bin/sh\nif [ -f '{marker}' ]; then echo 'package:com.android.settings versionCode:1'; else printf 'package:com.android.settings versionCode:1\\npackage:com.example.localapp versionCode:10\\n'; fi\n",
            marker = marker.display()
        ),
    );

    let out = env.run_env(
        &["remove", "localapp", "--uninstall", "--keep-data"],
        &[("APKPM_BACKEND", "su")],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Keeping app data (-k)."), "{s}");
    assert!(s.contains("Removed 'localapp' from local catalog."), "{s}");
    assert!(s.contains("Uninstalled com.example.localapp."), "{s}");
    let log_txt = fs::read_to_string(&log).unwrap();
    assert!(
        log_txt.contains("pkgcmd uninstall --user 0 -k 'com.example.localapp'"),
        "{log_txt}"
    );
    assert!(env.read_local_catalog()["apps"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn remove_uninstall_failure_exits_1_but_entry_is_removed() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x15));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.localapp versionCode:10'\n",
    );
    write_exec(
        &env.bin_dir.join("su"),
        "#!/bin/sh\nprintf 'Success\\n\\n__APKPM_RC=1\\n'\nexit 0\n",
    );
    let out = env.run_env(
        &["remove", "localapp", "--uninstall"],
        &[("APKPM_BACKEND", "su")],
    );
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Uninstalling"), "{s}");
    assert!(s.contains("uninstall failed"), "{s}");
    assert!(s.contains("Removed 'localapp' from local catalog."), "{s}");
    assert!(
        s.contains("Catalog entry was removed, but uninstalling com.example.localapp failed."),
        "{s}"
    );
    assert!(s.contains("Failed: 1"), "{s}");
    assert!(env.read_local_catalog()["apps"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn remove_external_repo_and_unknown_app_errors() {
    let env = TestEnv::new();
    env.add_local_repo(
        "ext",
        &catalog_json(&[app_json(
            "extapp",
            "com.example.extapp",
            "example/extapp",
            &["x.apk"],
            None,
            false,
        )]),
    );
    let out = env.run(&["remove", "extapp"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains(
            "'extapp' is provided by repository 'ext'; remove the repository with 'apkpm repo remove ext'"
        ),
        "{err}"
    );
    assert!(!env.data.join("local-catalog.json").exists());

    let out = env.run(&["remove", "unknown-app"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("unknown app 'unknown-app'"), "{err}");
    assert!(
        err.contains("use 'apkpm uninstall unknown-app' to uninstall an installed app"),
        "{err}"
    );

    // The local catalog cannot be removed/added as an external repository.
    let out = env.run(&["repo", "remove", "local"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("apkpm remove <app>"), "{err}");
    let cfg = env.write_repo_catalog("dummy", &catalog_json(&[]));
    let out = env.run(&["repo", "add", "local", cfg.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("reserved for the local catalog"),
        "{}",
        TestEnv::stderr(&out)
    );
}

#[test]
fn uninstall_command_success_keep_data_and_not_installed() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x16));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    let mut p = MockPkg::new("com.example.localapp", 10, "1.0.0");
    p.cert_sha256 = Some(cert_hex.clone());
    let mut raw = MockPkg::new("com.example.raw", 3, "0.3.0");
    raw.cert_sha256 = Some(cert_hex.clone());
    env.write_mock(&[p, raw]);
    let state = state_with_pin("com.example.localapp", "localapp", &cert_hex);
    fs::write(env.data.join("state.json"), &state).unwrap();

    // By catalog id, with --keep-data and -y (non-TTY proceeds without prompt).
    let out = env.run(&["uninstall", "localapp", "--keep-data", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Keeping app data (-k)."), "{s}");
    assert!(
        s.contains("Uninstall localapp (com.example.localapp)"),
        "{s}"
    );
    assert!(s.contains("Uninstalling\n  ✓ Success"), "{s}");
    assert!(s.contains("  ✓ com.example.localapp removed"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    assert!(!s.contains("Proceed?"), "{s}");
    assert!(!env.read_mock()["packages"]
        .as_object()
        .unwrap()
        .contains_key("com.example.localapp"));
    // Catalog and state are untouched.
    assert_eq!(
        env.read_local_catalog()["apps"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        fs::read_to_string(env.data.join("state.json")).unwrap(),
        state
    );

    // Uninstall by raw package name (not in catalog) requires -y in non-TTY.
    let out = env.run(&["uninstall", "com.example.raw", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Uninstall com.example.raw"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    assert!(env.read_mock()["packages"].as_object().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(env.data.join("state.json")).unwrap(),
        state
    );

    // Not installed (catalog app or raw package) -> error.
    let out = env.run(&["uninstall", "localapp"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("not installed"),
        "{}",
        TestEnv::stderr(&out)
    );
    let out = env.run(&["uninstall", "com.example.missing"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("not installed"),
        "{}",
        TestEnv::stderr(&out)
    );
    let out = env.run(&["uninstall", "not-an-app"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("unknown app 'not-an-app'"),
        "{}",
        TestEnv::stderr(&out)
    );
}

#[test]
fn uninstall_failure_exits_1() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x17));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'package:com.example.localapp versionCode:10'\n",
    );
    write_exec(
        &env.bin_dir.join("su"),
        "#!/bin/sh\nprintf 'Failure [DELETE_FAILED_INTERNAL_ERROR]\\n\\n__APKPM_RC=1\\n'\nexit 0\n",
    );
    let out = env.run_env(&["uninstall", "localapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Uninstalling"), "{s}");
    assert!(s.contains("uninstall failed"), "{s}");
    assert!(s.contains("Failed: 1"), "{s}");
    assert!(!s.contains("Complete!"), "{s}");
    // Uninstall never touches the catalog or state.
    assert_eq!(
        env.read_local_catalog()["apps"].as_array().unwrap().len(),
        1
    );
}

fn setup_su_uninstall(env: &TestEnv, package: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = env.files_dir.join("su.log");
    let marker = env.files_dir.join("uninstalled");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
p="$2"
p="${{p#/system/bin/sh }}"
p="${{p#\'}}"
p="${{p%\'}}"
cat "$p" >> '{log}'
: > '{marker}'
printf 'Success\n\n__APKPM_RC=0\n'
"#,
        log = log.display(),
        marker = marker.display()
    );
    write_exec(&env.bin_dir.join("su"), &script);
    write_exec(
        &env.bin_dir.join("pm"),
        &format!(
            "#!/bin/sh\nif [ -f '{marker}' ]; then echo 'package:com.android.settings versionCode:1'; else printf 'package:com.android.settings versionCode:1\\npackage:{pkg} versionCode:10\\n'; fi\n",
            marker = marker.display(),
            pkg = package
        ),
    );
    (log, marker)
}

#[test]
fn uninstall_and_remove_data_handling_defaults_and_flags() {
    // (args, expect -k, expect Keeping line, expect package removed)
    let cases: &[(&[&str], bool, bool, bool)] = &[
        (&["uninstall", "localapp", "-y"], true, true, true),
        (
            &["uninstall", "localapp", "--delete-data"],
            false,
            false,
            true,
        ),
        (&["uninstall", "localapp", "--keep-data"], true, true, true),
        (&["remove", "localapp", "--uninstall"], true, true, true),
        (
            &["remove", "localapp", "--uninstall", "--delete-data"],
            false,
            false,
            true,
        ),
        (&["remove", "localapp"], false, false, false),
    ];
    for (args, expect_k, expect_keep_line, expect_removed) in cases {
        let env = TestEnv::new();
        let cert_hex = cert_sha256(&fake_cert_der(0x21));
        env.write_local_catalog(&[app_json(
            "localapp",
            "com.example.localapp",
            "example/localapp",
            &["app-*.apk"],
            Some(&cert_hex),
            false,
        )]);
        let (log, marker) = setup_su_uninstall(&env, "com.example.localapp");
        let out = env.run_env(args, &[("APKPM_BACKEND", "su")]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: stdout:\n{}\nstderr:\n{}",
            TestEnv::stdout(&out),
            TestEnv::stderr(&out)
        );
        let s = TestEnv::stdout(&out);
        if *expect_keep_line {
            assert!(s.contains("Keeping app data (-k)."), "{args:?}: {s}");
        } else {
            assert!(!s.contains("Keeping app data (-k)."), "{args:?}: {s}");
        }
        if *expect_removed {
            assert!(marker.exists(), "{args:?}: uninstall did not run");
            let log_txt = fs::read_to_string(&log).unwrap();
            if *expect_k {
                assert!(
                    log_txt.contains("pkgcmd uninstall --user 0 -k 'com.example.localapp'"),
                    "{args:?}: {log_txt}"
                );
            } else {
                assert!(
                    log_txt.contains("pkgcmd uninstall --user 0 'com.example.localapp'"),
                    "{args:?}: {log_txt}"
                );
                assert!(
                    !log_txt.contains("pkgcmd uninstall --user 0 -k 'com.example.localapp'"),
                    "{args:?}: {log_txt}"
                );
            }
        } else {
            assert!(!marker.exists(), "{args:?}: package must stay installed");
            assert!(s.contains("app left installed"), "{args:?}: {s}");
        }
        let local = env.read_local_catalog();
        let apps = local["apps"].as_array().unwrap();
        if args[0] == "remove" {
            assert!(apps.is_empty(), "{args:?}: {local}");
        } else {
            assert_eq!(apps.len(), 1, "{args:?}: {local}");
        }
    }
}

#[test]
fn keep_and_delete_data_flags_conflict_with_clap_exit_2() {
    for args in [
        &["remove", "localapp", "--keep-data", "--delete-data"][..],
        &["uninstall", "localapp", "--delete-data", "--keep-data"][..],
    ] {
        let env = TestEnv::new();
        let out = env.run(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: stdout:\n{}\nstderr:\n{}",
            TestEnv::stdout(&out),
            TestEnv::stderr(&out)
        );
        let err = TestEnv::stderr(&out);
        assert!(err.contains("cannot be used with"), "{args:?}: {err}");
    }
}

#[test]
fn uninstall_raw_package_requires_yes_in_non_tty() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x22));
    let mut p = MockPkg::new("com.example.raw", 3, "0.3.0");
    p.cert_sha256 = Some(cert_hex);
    env.write_mock(&[p]);

    for args in [
        &["uninstall", "com.example.raw"][..],
        &["uninstall", "com.example.raw", "--delete-data"][..],
    ] {
        let out = env.run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = TestEnv::stderr(&out);
        assert!(err.contains("re-run with -y"), "{args:?}: {err}");
        assert!(env.read_mock()["packages"]
            .as_object()
            .unwrap()
            .contains_key("com.example.raw"));
    }
    let out = env.run(&["uninstall", "com.example.raw", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    assert!(env.read_mock()["packages"].as_object().unwrap().is_empty());
}

#[test]
fn remove_list_packages_failure_reports_entry_already_removed() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x23));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    write_exec(
        &env.bin_dir.join("pm"),
        "#!/bin/sh\necho 'pm service unavailable' >&2\nexit 1\n",
    );
    let out = env.run_env(&["remove", "localapp"], &[("APKPM_BACKEND", "su")]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains(
            "catalog entry 'localapp' was already removed, but checking installed packages failed:"
        ),
        "{err}"
    );
    assert!(env.read_local_catalog()["apps"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn repo_remove_local_legacy_config_entry_is_removed_without_touching_local_catalog() {
    let env = TestEnv::new();
    let cert_hex = cert_sha256(&fake_cert_der(0x24));
    env.write_local_catalog(&[app_json(
        "localapp",
        "com.example.localapp",
        "example/localapp",
        &["app-*.apk"],
        Some(&cert_hex),
        false,
    )]);
    let local_before = fs::read(env.data.join("local-catalog.json")).unwrap();
    fs::create_dir_all(env.config.parent().unwrap()).unwrap();
    fs::write(
        &env.config,
        r#"{"repos":[{"name":"local","url":"/tmp/legacy-local.json"}]}"#,
    )
    .unwrap();
    fs::create_dir_all(env.data.join("cache/repos")).unwrap();
    let cache = env.data.join("cache/repos/local.json");
    fs::write(&cache, "cached").unwrap();

    let out = env.run(&["repo", "remove", "local"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    assert!(TestEnv::stdout(&out).contains("Removed repository local."));
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&env.config).unwrap()).unwrap();
    assert!(cfg["repos"].as_array().unwrap().is_empty());
    assert!(!cache.exists());
    assert_eq!(
        fs::read(env.data.join("local-catalog.json")).unwrap(),
        local_before
    );

    // Without a config entry `repo remove local` still refuses with the hint.
    let out = env.run(&["repo", "remove", "local"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("apkpm remove <app>"),
        "{}",
        TestEnv::stderr(&out)
    );
}
