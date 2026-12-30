mod common;

use common::{MockPkg, TestEnv};
use std::fs;

#[test]
fn check_without_cache_errors_with_hint() {
    let env = TestEnv::new();
    env.add_fixture_repo();
    let out = env.run(&["check"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("apkpm update"), "stderr: {err}");
    assert!(TestEnv::stdout(&out).is_empty());
    // list does not require a cache.
    let out = env.run(&["list"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("APP") && s.contains("shizuku"), "{s}");
}

#[test]
fn empty_catalog_check_list_update_and_doctor() {
    let env = TestEnv::new();
    let hint = "No apps in catalog. Built-in catalog is empty; add your own: apkpm repo add <name> <file|https-url>";

    // check/list work without a cache or device access when no apps exist.
    for cmd in ["check", "list"] {
        let out = env.run(&[cmd]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{} stderr: {}",
            cmd,
            TestEnv::stderr(&out)
        );
        let s = TestEnv::stdout(&out);
        assert!(s.contains(hint), "{cmd}: {s}");
        assert!(!s.contains("run `apkpm update`"), "{cmd}: {s}");
    }

    // update with zero apps does not hit the network and still prints a summary.
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 0, not modified: 0, failed: 0"), "{s}");
    assert!(s.contains(hint), "{s}");
    assert!(
        env.fake_curl_logs().is_empty(),
        "empty catalog update must not make network requests"
    );

    // doctor passes on the empty catalog and prints the hint.
    let out = env.run(&["doctor"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr: {}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("[PASS] catalog: builtin 0 apps, local 0 apps, 0 repositories, 0 apps total"),
        "{s}"
    );
    assert!(s.contains(hint), "{s}");
}

#[test]
fn update_check_list_info_dry_run_flow() {
    let env = TestEnv::new();
    env.seed_fixture();
    env.write_mock(&[MockPkg::new("moe.shizuku.privileged.api", 10, "1.0.0")]);

    // 1. First update fetches all fixture apps (4 GitHub + 1 GitLab).
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Refreshing catalog data..."), "{s}");
    assert!(s.contains("[1/5] RikkaApps/Shizuku"), "{s}");
    assert!(s.contains("[2/5] MetrolistGroup/Metrolist"), "{s}");
    assert!(s.contains("[5/5] AuroraOSS/AuroraStore"), "{s}");
    assert!(s.contains("Updated: 5, not modified: 0, failed: 0"), "{s}");
    assert!(!s.contains('\u{1b}'));
    assert!(!s.contains('\r'));
    let av = env.read_available();
    assert_eq!(av["apps"]["shizuku"]["tag"], "v1.0.0");
    assert_eq!(av["apps"]["metrolist"]["version"], "1.0.0");
    assert!(av["apps"]["shizuku"]["selected"].is_array());
    assert_eq!(av["apps"]["aurora"]["origin"], "fixtures");

    // 2. Second update hits ETag/304 for every repo.
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 0, not modified: 5, failed: 0"), "{s}");
    assert!(s.contains("(not modified)"), "{s}");

    // 3. check table.
    let out = env.run(&["check"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("APP"), "{s}");
    assert!(s.contains("PACKAGE"), "{s}");
    assert!(s.contains("INSTALLED"), "{s}");
    assert!(s.contains("AVAILABLE"), "{s}");
    assert!(s.contains("STATUS"), "{s}");
    let shizuku_row = s.lines().find(|l| l.starts_with("shizuku ")).unwrap_or("");
    if shizuku_row.is_empty() {
        panic!("no shizuku row in:\n{s}");
    }
    assert!(shizuku_row.contains("moe.shizuku.privileged.api"));
    assert!(shizuku_row.contains("v1.0.0"));
    assert!(shizuku_row.contains("current"));
    let metro_row = s.lines().find(|l| l.starts_with("metrolist ")).unwrap();
    assert!(metro_row.contains("not-installed"), "{metro_row}");
    assert!(!s.contains('\u{1b}'));
    assert!(!s.contains('\r'));

    // 4. list works the same way.
    let out = env.run(&["list"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("shizuku") && s.contains("current"));
    assert!(s.contains("metrolist") && s.contains("not-installed"));

    // 5. info.
    let out = env.run(&["info", "shizuku"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Repo:           RikkaApps/Shizuku"), "{s}");
    assert!(
        s.contains("Package:        moe.shizuku.privileged.api"),
        "{s}"
    );
    assert!(s.contains("Installed:      1.0.0 (versionCode 10)"), "{s}");
    assert!(s.contains("Available:      v1.0.0"), "{s}");
    assert!(s.contains("Status:         current"), "{s}");
    assert!(s.contains("Pin:"), "{s}");
    assert!(s.contains("Backups:        none"), "{s}");
    let out = env.run(&["info", "moe.shizuku.privileged.api"]);
    assert_eq!(out.status.code(), Some(0));
    let out = env.run(&["info", "no-such-app"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(TestEnv::stderr(&out).contains("unknown app"));

    // 6. upgrade --dry-run: plain, no downloads, plan lines, no prompt.
    let before_logs = env.fake_curl_logs().len();
    let out = env.run(&["upgrade", "--dry-run"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Resolving apps..."), "{s}");
    assert!(
        s.contains("Transaction summary: 0 upgrade, 0 install, 5 skip"),
        "{s}"
    );
    assert!(
        s.contains("skip shizuku: versionName matches release; versionCode unknown until download (use --reinstall to reinstall)"),
        "{s}"
    );
    assert!(
        s.contains("skip metrolist: not installed (use apkpm install metrolist)"),
        "{s}"
    );
    assert!(s.contains("Dry run: no changes made."), "{s}");
    assert!(!s.contains("Proceed?"), "{s}");
    assert!(
        !s.contains('\u{1b}'),
        "dry run must not contain ANSI: {:?}",
        s
    );
    assert!(!s.contains('\r'), "dry run must not contain CR");
    assert_eq!(
        env.fake_curl_logs().len(),
        before_logs,
        "dry-run must not hit network"
    );
}

#[test]
fn update_404_falls_back_to_releases_list_and_caches_etag() {
    let env = TestEnv::new();
    env.seed_fixture();
    let repo = "RikkaApps/Shizuku";
    env.remove_api(&TestEnv::api_key(repo, "latest"));
    env.write_api_raw(
        &TestEnv::api_key(repo, "latest"),
        404,
        &[],
        r#"{"message":"Not Found"}"#,
        None,
    );
    let asset_url =
        "https://github.com/RikkaApps/Shizuku/releases/download/v2.0.0/shizuku-2-release.apk";
    env.write_list(
        repo,
        &[(
            "v2.0.0",
            false,
            &[("shizuku-2-release.apk", 100, asset_url, None)],
        )],
        Some("\"list-etag-1\""),
    );
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 5, not modified: 0, failed: 0"), "{s}");
    assert_eq!(env.read_available()["apps"]["shizuku"]["tag"], "v2.0.0");
    let logs = env.fake_curl_logs().join("\n");
    assert!(
        logs.contains("https://api.github.com/repos/RikkaApps/Shizuku/releases?per_page=20"),
        "{logs}"
    );
    // Second update: latest 404 again, list returns 304 via cached etag.
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 0, not modified: 5, failed: 0"), "{s}");
    let shizuku_line = s
        .lines()
        .find(|l| l.contains("RikkaApps/Shizuku "))
        .unwrap();
    assert!(shizuku_line.contains("(not modified)"), "{shizuku_line}");
}

#[test]
fn update_rate_limit_failure_is_reported_and_stored() {
    let env = TestEnv::new();
    env.seed_fixture();
    let repo = "FossifyOrg/Clock";
    let reset = apkpm::util::now_unix() + 125;
    env.write_api_raw(
        &TestEnv::api_key(repo, "latest"),
        403,
        &[
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", &reset.to_string()),
        ],
        r#"{"message":"API rate limit exceeded"}"#,
        None,
    );
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("FAILED (GitHub API rate limit exceeded"), "{s}");
    assert!(s.contains("Updated: 4, not modified: 0, failed: 1"), "{s}");
    assert!(s.contains("Failed:"), "{s}");
    assert!(s.contains("FossifyOrg/Clock (clock)"), "{s}");
    assert!(s.contains("GITHUB_TOKEN"), "{s}");
    assert!(s.contains("resets at"), "{s}");
    let av = env.read_available();
    let err = av["apps"]["clock"]["error"].as_str().unwrap();
    assert!(err.contains("rate limit exceeded"), "{err}");
    assert!(av["apps"]["shizuku"]["error"].is_null());

    // check shows error status for clock, everything else current/not-installed.
    let out = env.run(&["check"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    let clock_row = s.lines().find(|l| l.starts_with("clock ")).unwrap();
    assert!(clock_row.contains("error"), "{clock_row}");
    let out = env.run(&["info", "clock"]);
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Update error:"), "{s}");
    assert!(s.contains("Status:         error"), "{s}");
}

#[test]
fn update_retries_500_without_real_backoff() {
    let env = TestEnv::new();
    env.seed_fixture();
    let key = TestEnv::api_key("FossifyOrg/Notes", "latest");
    fs::write(env.api_dir.join(format!("{}.fail500", key)), "2").unwrap();
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 5, not modified: 0, failed: 0"), "{s}");
    let attempts = env
        .fake_curl_logs()
        .iter()
        .filter(|l| l.contains("FossifyOrg/Notes/releases/latest"))
        .count();
    assert_eq!(attempts, 3, "expected 3 attempts (2 failures + success)");
}

#[test]
fn update_token_sent_via_stdin_config_and_never_logged() {
    let env = TestEnv::new();
    env.seed_fixture();
    // Keep the configured fixture repo and add the token to the config.
    let mut cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&env.config).unwrap()).unwrap();
    cfg["github_token"] = "ghp_cfg_secret_123".into();
    fs::write(&env.config, serde_json::to_vec(&cfg).unwrap()).unwrap();
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    let e = TestEnv::stderr(&out);
    assert!(!s.contains("ghp_cfg_secret_123"));
    assert!(!e.contains("ghp_cfg_secret_123"));
    let logs = env.fake_curl_logs().join("\n");
    assert!(
        logs.contains("Authorization: Bearer ghp_cfg_secret_123"),
        "token must be sent via curl stdin config: {logs}"
    );
    assert!(
        !logs.contains("ghp_cfg_secret_123 --url") && !logs.contains("--header"),
        "token must not be passed in argv"
    );
    let data_log = fs::read_to_string(env.data.join("logs/apkpm.log")).unwrap_or_default();
    assert!(
        !data_log.contains("ghp_cfg_secret_123"),
        "token leaked to log"
    );

    // Env token takes priority over config.
    let before = env.fake_curl_logs().len();
    let out = env.run_env(&["update"], &[("GITHUB_TOKEN", "ghp_env_secret_456")]);
    assert_eq!(out.status.code(), Some(0));
    let new_logs = env.fake_curl_logs()[before..].join("\n");
    assert!(
        new_logs.contains("Authorization: Bearer ghp_env_secret_456"),
        "{new_logs}"
    );
    assert!(
        !new_logs.contains("Authorization: Bearer ghp_cfg_secret_123"),
        "{new_logs}"
    );
    assert!(!TestEnv::stdout(&out).contains("ghp_env_secret_456"));
}

#[test]
fn update_404_repo_reports_failure() {
    let env = TestEnv::new();
    env.seed_fixture();
    let repo = "example/missing";
    env.write_api_raw(
        &TestEnv::api_key(repo, "latest"),
        404,
        &[],
        r#"{"message":"Not Found"}"#,
        None,
    );
    env.write_api_raw(
        &TestEnv::api_key(repo, "list"),
        404,
        &[],
        r#"{"message":"Not Found"}"#,
        None,
    );
    let cat = common::catalog_json(&[common::app_json(
        "missing-app",
        "com.example.missing",
        repo,
        &["missing.apk"],
        None,
        false,
    )]);
    env.add_local_repo("extra", &cat);
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("FAILED (repository 'example/missing' not found on GitHub (HTTP 404))"),
        "{s}"
    );
    assert!(s.contains("Updated: 5, not modified: 0, failed: 1"), "{s}");
    let av = env.read_available();
    assert!(av["apps"]["missing-app"]["error"]
        .as_str()
        .unwrap()
        .contains("not found on GitHub"));
}
