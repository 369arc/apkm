mod common;

use common::{
    app_json, badging_text, catalog_json, cert_sha256, fake_cert_der, gl_app_json, gl_link_json,
    gl_release_json, make_apk, MockPkg, TestEnv,
};
use serde_json::json;
use std::fs;

fn has_url(logs: &[String], url: &str) -> bool {
    logs.iter()
        .any(|l| l.lines().any(|line| line == format!("URL: {}", url)))
}

#[test]
fn gitlab_aurora_style_update_etag_info_and_status() {
    // Add the checked-in example catalog (Shizuku from GitHub + Aurora Store
    // from GitLab) as an external repo, like a user would, then plug in the
    // real Aurora release layout.
    let env = TestEnv::new();
    env.add_example_repo();
    let shizuku_url =
        "https://github.com/RikkaApps/Shizuku/releases/download/v1.0.0/shizuku-1-release.apk";
    env.write_latest(
        "RikkaApps/Shizuku",
        "v1.0.0",
        &[("shizuku-1-release.apk", 1234, shizuku_url, None)],
        Some("\"shizuku-e1\""),
    );
    let pin = "4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f";
    env.write_gl_project("AuroraOSS/AuroraStore", 6922885);
    let desc = "Changelog : v4.8.6 (78)\n\n[AuroraStore-4.8.6.apk](/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk)\n\n[AuroraStore-hw-4.8.6.apk](/uploads/06a9c43e6c4c33e6d2e190a398af2b7c/AuroraStore-hw-4.8.6.apk)\n\n[AuroraStore-preload-4.8.6.apk](/uploads/a8461360d187245d0c100a3a7d63b025/AuroraStore-preload-4.8.6.apk)\n";
    let releases = vec![
        gl_release_json("4.8.6", false, desc, &[]),
        gl_release_json("4.8.5", false, "old", &[]),
    ];
    env.write_gl_releases("AuroraOSS/AuroraStore", &releases, Some("W/\"gl-etag-1\""));

    let total = 2;
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains(&format!("Updated: {}, not modified: 0, failed: 0", total)),
        "{s}"
    );
    assert!(s.contains("AuroraOSS/AuroraStore"), "{s}");

    let av = env.read_available();
    let a = &av["apps"]["aurora"];
    assert_eq!(a["tag"], "4.8.6");
    assert_eq!(a["version"], "4.8.6");
    let selected = a["selected"].as_array().unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0]["name"], "AuroraStore-4.8.6.apk");
    assert_eq!(
        selected[0]["url"],
        "https://gitlab.com/-/project/6922885/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk"
    );
    assert!(selected[0]["size"].is_null());
    assert!(selected[0]["digest"].is_null());
    assert_eq!(a["assets"].as_array().unwrap().len(), 3);
    assert_eq!(a["error"], serde_json::Value::Null);

    let logs = env.fake_curl_logs();
    let proj = logs.iter().position(|l| {
        l.lines()
            .any(|line| line == "URL: https://gitlab.com/api/v4/projects/AuroraOSS%2FAuroraStore")
    });
    let rel = logs.iter().position(|l| {
        l.lines().any(|line| {
            line == "URL: https://gitlab.com/api/v4/projects/AuroraOSS%2FAuroraStore/releases?per_page=20"
        })
    });
    assert!(proj.is_some(), "project lookup missing: {logs:?}");
    assert!(rel.is_some(), "releases lookup missing: {logs:?}");
    assert!(
        proj.unwrap() < rel.unwrap(),
        "project must be fetched before releases"
    );
    let logs_text = logs.join("\n");
    assert!(
        !logs_text.contains("PRIVATE-TOKEN"),
        "no token header without token"
    );
    assert!(!logs_text.contains("Authorization:"));

    // Second update: ETag -> 304 and the cached project_id avoids the project lookup.
    let before = env.fake_curl_logs().len();
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains(&format!("Updated: 0, not modified: {}, failed: 0", total)),
        "{s}"
    );
    let new_logs = env.fake_curl_logs()[before..].join("\n");
    // curl config escaping is visible in the fake curl log: W/\"gl-etag-1\"
    assert!(new_logs.contains("If-None-Match:"), "{new_logs}");
    assert!(new_logs.contains("gl-etag-1"), "{new_logs}");
    assert!(!has_url(
        &env.fake_curl_logs()[before..],
        "https://gitlab.com/api/v4/projects/AuroraOSS%2FAuroraStore"
    ));
    assert!(has_url(
        &env.fake_curl_logs()[before..],
        "https://gitlab.com/api/v4/projects/AuroraOSS%2FAuroraStore/releases?per_page=20"
    ));

    // info shows the GitLab provider and the upload asset.
    let out = env.run(&["info", "aurora"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Source:         example (gitlab)"), "{s}");
    assert!(s.contains("Repo:           AuroraOSS/AuroraStore"), "{s}");
    assert!(s.contains("Available:      4.8.6"), "{s}");
    assert!(s.contains("Version:        4.8.6"), "{s}");
    assert!(
        s.contains("  - AuroraStore-4.8.6.apk (unknown size, digest: none) [selected]"),
        "{s}"
    );
    assert!(s.contains("Status:         not-installed"), "{s}");

    // Installed 4.8.6/78 with the pinned cert -> current.
    let mut pkg = MockPkg::new("com.aurora.store", 78, "4.8.6");
    pkg.cert_sha256 = Some(pin.to_string());
    env.write_mock(&[pkg]);
    let out = env.run(&["check"]);
    let s = TestEnv::stdout(&out);
    let row = s.lines().find(|l| l.starts_with("aurora ")).unwrap();
    assert!(
        row.contains("78") && row.contains("4.8.6") && row.contains("current"),
        "{row}"
    );
    let out = env.run(&["list"]);
    let s = TestEnv::stdout(&out);
    assert!(
        s.lines()
            .any(|l| l.starts_with("shizuku ") && l.contains("not-installed")),
        "{s}"
    );
}

#[test]
fn gitlab_token_api_override_external_host_and_install() {
    let env = TestEnv::new();
    env.add_local_repo(
        "extra",
        &catalog_json(&[gl_app_json(
            "glapp",
            "com.example.glapp",
            "group/sub/glapp",
            &["glapp-*.apk"],
            None,
            false,
        )]),
    );
    env.write_gl_project("group/sub/glapp", 4242);
    let link = gl_link_json(
        "glapp-1.0.0.apk",
        "https://gitlab.com/group/sub/glapp/-/releases/v1.0.0/downloads/glapp-1.0.0.apk",
        None,
    );
    let releases = vec![
        gl_release_json("v9.9.9", true, "", &[]), // upcoming: skipped for stable
        gl_release_json(
            "v1.0.0",
            false,
            "[extra.apk](/uploads/cccccccccccccccccccccccccccccccc/extra.apk)",
            &[link],
        ),
    ];
    env.write_gl_releases("group/sub/glapp", &releases, Some("\"sub-etag-1\""));

    // Custom API base (test seam) + token via env, sent through curl stdin config.
    let out = env.run_env(
        &["update"],
        &[
            ("GITLAB_TOKEN", "glpat-secret-token-123"),
            ("APKPM_GITLAB_API", "https://gl.example.test/api/v4"),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let logs = env.fake_curl_logs();
    assert!(
        has_url(
            &logs,
            "https://gl.example.test/api/v4/projects/group%2Fsub%2Fglapp"
        ),
        "{logs:?}"
    );
    assert!(
        has_url(
            &logs,
            "https://gl.example.test/api/v4/projects/group%2Fsub%2Fglapp/releases?per_page=20"
        ),
        "{logs:?}"
    );
    let logs_text = logs.join("\n");
    assert!(
        logs_text.contains("PRIVATE-TOKEN: glpat-secret-token-123"),
        "{logs_text}"
    );
    assert!(
        !logs_text.contains("glpat-secret-token-123 --url"),
        "token must not be in argv"
    );
    assert!(!TestEnv::stdout(&out).contains("glpat-secret-token-123"));
    assert!(!TestEnv::stderr(&out).contains("glpat-secret-token-123"));
    let dlog = fs::read_to_string(env.data.join("logs/apkpm.log")).unwrap_or_default();
    assert!(
        !dlog.contains("glpat-secret-token-123"),
        "token leaked into log"
    );

    let av = env.read_available();
    let a = &av["apps"]["glapp"];
    assert_eq!(a["tag"], "v1.0.0");
    assert_eq!(a["version"], "1.0.0");
    let selected = a["selected"].as_array().unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0]["name"], "glapp-1.0.0.apk");
    assert_eq!(
        selected[0]["url"],
        "https://gitlab.com/group/sub/glapp/-/releases/v1.0.0/downloads/glapp-1.0.0.apk"
    );
    assert_eq!(a["assets"].as_array().unwrap().len(), 2); // link + description upload

    // Selected link on a foreign host is refused with a clear error.
    let evil = gl_link_json(
        "glapp-1.0.0.apk",
        "https://evil.example/glapp-1.0.0.apk",
        None,
    );
    env.write_gl_releases(
        "group/sub/glapp",
        &[gl_release_json("v1.0.0", false, "", &[evil])],
        Some("\"sub-etag-2\""),
    );
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let out = env.run(&["install", "glapp"]);
    assert_eq!(out.status.code(), Some(1));
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains(
            "refusing to download from non-GitLab host 'evil.example' (expected 'gitlab.com')"
        ),
        "{s}"
    );
    assert!(!s.contains("Installing"), "{s}");
    assert!(env.read_mock()["packages"].as_object().unwrap().is_empty());

    // Good link: download without size/digest metadata, verify, install through mock.
    let cert = fake_cert_der(0x33);
    let apk = make_apk(&cert, "v2");
    env.write_download("glapp-1.0.0.apk", &apk);
    env.write_badging(
        "glapp-1.0.0.apk",
        &badging_text("com.example.glapp", 5, "1.0.0", 24, &["arm64-v8a"], None),
    );
    let good = gl_link_json(
        "glapp-1.0.0.apk",
        "https://gitlab.com/group/sub/glapp/-/releases/v1.0.0/downloads/glapp-1.0.0.apk",
        None,
    );
    env.write_gl_releases(
        "group/sub/glapp",
        &[gl_release_json("v1.0.0", false, "", &[good])],
        Some("\"sub-etag-3\""),
    );
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let out = env.run(&["install", "glapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Downloading glapp v1.0.0\n"),
        "no size hint for GitLab: {s}"
    );
    assert!(s.contains("(no digest in release metadata)"), "{s}");
    assert!(s.contains("✓ package com.example.glapp"), "{s}");
    assert!(
        s.contains("✓ signature cert pinned on first install (TOFU)"),
        "{s}"
    );
    assert!(s.contains("Complete!"), "{s}");
    let mock = env.read_mock();
    assert_eq!(mock["packages"]["com.example.glapp"]["version_code"], 5);
    assert_eq!(
        mock["packages"]["com.example.glapp"]["cert_sha256"],
        cert_sha256(&cert).as_str()
    );
    // Download curl argv includes --max-redirs.
    let logs_text = env.fake_curl_logs().join("\n");
    assert!(logs_text.contains("--max-redirs 5"), "{logs_text}");
}

#[test]
fn gitlab_errors_404_empty_releases_and_prerelease_channel() {
    let env = TestEnv::new();
    let mut pre = gl_app_json(
        "glpre",
        "com.example.glpre",
        "group/pre",
        &["a.apk"],
        None,
        false,
    );
    pre["channel"] = json!("prerelease");
    let cat = catalog_json(&[
        gl_app_json(
            "gl404",
            "com.example.gl404",
            "group/missing",
            &["a.apk"],
            None,
            false,
        ),
        gl_app_json(
            "glempty",
            "com.example.glempty",
            "group/empty",
            &["a.apk"],
            None,
            false,
        ),
        pre,
    ]);
    env.add_local_repo("extra", &cat);
    env.write_gl_raw(
        "projects_group%2Fmissing",
        404,
        &[],
        r#"{"message":"404 Project Not Found"}"#,
        None,
    );
    env.write_gl_project("group/empty", 7);
    env.write_gl_releases("group/empty", &[], None);
    env.write_gl_project("group/pre", 8);
    env.write_gl_releases(
        "group/pre",
        &[gl_release_json(
            "v2.0.0-rc1",
            true,
            "[a.apk](/uploads/dddddddddddddddddddddddddddddddd/a.apk)",
            &[],
        )],
        None,
    );

    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("FAILED (GitLab project 'group/missing' not found (HTTP 404))"),
        "{s}"
    );
    assert!(
        s.contains("FAILED (no suitable release found for GitLab project 'group/empty'"),
        "{s}"
    );
    assert!(s.contains("Updated: 1, not modified: 0, failed: 2"), "{s}");
    assert!(s.contains("Failed:"), "{s}");
    let av = env.read_available();
    assert_eq!(av["apps"]["glpre"]["tag"], "v2.0.0-rc1");
    assert_eq!(av["apps"]["glpre"]["version"], "2.0.0");
    assert!(av["apps"]["gl404"]["error"]
        .as_str()
        .unwrap()
        .contains("not found"));
    assert!(av["apps"]["glempty"]["error"]
        .as_str()
        .unwrap()
        .contains("no suitable release"));
    assert!(av["apps"]["glpre"]["error"].is_null());
}

#[test]
fn github_path_still_works_alongside_gitlab() {
    // Sanity: catalog entries without `source` remain GitHub-backed.
    let env = TestEnv::new();
    env.add_local_repo(
        "extra",
        &catalog_json(&[app_json(
            "ghapp",
            "com.example.ghapp",
            "example/ghapp",
            &["ghapp.apk"],
            None,
            false,
        )]),
    );
    let url = "https://github.com/example/ghapp/releases/download/v1.0.0/ghapp.apk";
    env.write_latest(
        "example/ghapp",
        "v1.0.0",
        &[("ghapp.apk", 10, url, None)],
        None,
    );
    let out = env.run(&["update"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Updated: 1, not modified: 0, failed: 0"), "{s}");
    let av = env.read_available();
    assert_eq!(av["apps"]["ghapp"]["tag"], "v1.0.0");
    assert_eq!(av["apps"]["ghapp"]["selected"][0]["url"], url);
    // GitHub release cache keeps its historical key/filename.
    assert!(env
        .data
        .join("cache/releases/example__ghapp.json")
        .is_file());
}

#[test]
fn api_redirects_never_forward_credentials_to_other_host() {
    let env = TestEnv::new();
    env.seed_fixture();
    // GitHub API redirects "latest" to another authority.
    env.write_api_raw(
        &TestEnv::api_key("FossifyOrg/Clock", "latest"),
        302,
        &[("Location", "https://evil.example/gh-steal?token=SECRET")],
        "",
        None,
    );
    // GitLab API redirects the project lookup to another authority.
    env.write_gl_raw(
        "projects_AuroraOSS%2FAuroraStore",
        302,
        &[("Location", "https://evil.example/gl-steal?token=SECRET")],
        "",
        None,
    );
    let before = env.fake_curl_logs().len();
    let out = env.run_env(
        &["update"],
        &[
            ("GITHUB_TOKEN", "ghp_it_secret_123"),
            ("GITLAB_TOKEN", "glpat_it_secret_456"),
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
    let err = TestEnv::stderr(&out);
    assert!(
        txt.contains("FAILED (API request was redirected (HTTP 302) to host 'evil.example'"),
        "{txt}"
    );
    assert!(
        txt.contains(
            "✗ FossifyOrg/Clock (clock): API request was redirected (HTTP 302) to host 'evil.example'"
        ),
        "{txt}"
    );
    assert!(
        txt.contains(
            "✗ AuroraOSS/AuroraStore (aurora): API request was redirected (HTTP 302) to host 'evil.example'"
        ),
        "{txt}"
    );
    assert!(!txt.contains("SECRET"), "{txt}");
    assert!(
        !txt.contains("/gh-steal") && !txt.contains("/gl-steal"),
        "{txt}"
    );
    assert!(
        !txt.contains("ghp_it_secret_123") && !txt.contains("glpat_it_secret_456"),
        "{txt}"
    );
    assert!(!err.contains("ghp_it_secret_123") && !err.contains("glpat_it_secret_456"));
    // The second authority never received a request (and thus no credentials).
    assert!(
        !env.curl_dir.join("leaks").exists(),
        "credentials/requests must not reach the redirect target"
    );
    let all_logs = env.fake_curl_logs();
    let new_logs = all_logs[before..].join("\n");
    assert!(
        !new_logs.contains("evil.example"),
        "no request may be sent to the second host: {new_logs}"
    );
    assert!(
        !new_logs
            .lines()
            .any(|l| l.starts_with("ARGS:") && l.contains(" -L ")),
        "API requests with credentials must not pass -L: {new_logs}"
    );
    assert!(new_logs.contains("Authorization: Bearer ghp_it_secret_123"));
    assert!(new_logs.contains("PRIVATE-TOKEN: glpat_it_secret_456"));
    let dlog = fs::read_to_string(env.data.join("logs/apkpm.log")).unwrap_or_default();
    assert!(!dlog.contains("ghp_it_secret_123") && !dlog.contains("glpat_it_secret_456"));
    // The two failing apps were not marked updated; the rest refreshed fine.
    let av = env.read_available();
    assert!(av["apps"]["clock"]["error"]
        .as_str()
        .unwrap()
        .contains("redirected (HTTP 302) to host 'evil.example'"));
    assert!(av["apps"]["aurora"]["error"]
        .as_str()
        .unwrap()
        .contains("redirected (HTTP 302) to host 'evil.example'"));
    assert!(av["apps"]["shizuku"]["error"].is_null());
}

#[test]
fn invalid_env_gitlab_host_fails_before_network() {
    let env = TestEnv::new();
    let out = env.run_env(
        &["update"],
        &[
            ("APKPM_GITLAB_HOST", "gitlab.com@evil.example"),
            ("GITLAB_TOKEN", "glpat-test"),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("invalid APKPM_GITLAB_HOST"), "{err}");
    assert!(!err.contains("glpat"), "token must not be printed: {err}");
    assert!(!TestEnv::stdout(&out).contains("glpat"));
    assert!(
        env.fake_curl_logs().is_empty(),
        "no network calls before host validation"
    );

    // Empty env value is ignored (falls back to config/default gitlab.com).
    let out = env.run_env(&["update"], &[("APKPM_GITLAB_HOST", "")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
}

#[test]
fn invalid_config_gitlab_host_rejected_on_load() {
    let env = TestEnv::new();
    std::fs::create_dir_all(env.config.parent().unwrap()).unwrap();
    std::fs::write(&env.config, r#"{"gitlab_host":"gitlab.com:8443"}"#).unwrap();
    let out = env.run(&["list"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("invalid gitlab_host"), "{err}");
}
