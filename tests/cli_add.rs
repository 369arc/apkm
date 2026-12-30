mod common;

use common::{
    app_json, badging_labeled, catalog_json, cert_sha256, fake_cert_der, gl_release_json, make_apk,
    MockPkg, TestEnv,
};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn gh_url(repo: &str, tag: &str, asset: &str) -> String {
    format!(
        "https://github.com/{}/releases/download/{}/{}",
        repo, tag, asset
    )
}

#[allow(clippy::too_many_arguments)]
fn apk_fixture(
    env: &TestEnv,
    asset_name: &str,
    package: &str,
    vc: i64,
    vn: &str,
    label: &str,
    cert_seed: u8,
    native: &[&str],
    min_sdk: u32,
) -> (Vec<u8>, String, String) {
    let cert = fake_cert_der(cert_seed);
    let apk = make_apk(&cert, "v2");
    let sha = env.write_download(asset_name, &apk);
    env.write_badging(
        asset_name,
        &badging_labeled(package, vc, vn, label, min_sdk, native),
    );
    (apk, sha, cert_sha256(&cert))
}

fn setup_shizuku(env: &TestEnv, vc: i64) -> String {
    let asset = "shizuku-v13.6.0-release.apk";
    let (apk, sha, cert_hex) = apk_fixture(
        env,
        asset,
        "moe.shizuku.privileged.api",
        vc,
        "13.6.0",
        "Shizuku",
        0x11,
        &["arm64-v8a", "armeabi-v7a"],
        24,
    );
    let url = gh_url("RikkaApps/Shizuku", "v13.6.0", asset);
    env.write_latest(
        "RikkaApps/Shizuku",
        "v13.6.0",
        &[(
            asset,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        Some("\"shizuku-e1\""),
    );
    cert_hex
}

#[test]
fn add_happy_path_creates_local_catalog_and_check_works() {
    let env = TestEnv::new();
    let cert_hex = setup_shizuku(&env, 1086);

    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(!s.contains('\u{1b}') && !s.contains('\r'), "{s:?}");
    assert!(s.contains("Added app 'shizuku' in local catalog."), "{s}");
    assert!(s.contains("Package:   moe.shizuku.privileged.api"), "{s}");
    assert!(s.contains("Source:    github RikkaApps/Shizuku"), "{s}");
    assert!(
        s.contains("Release:   v13.6.0 (version 13.6.0, versionCode 1086)"),
        "{s}"
    );
    assert!(
        s.contains("Asset:     shizuku-*-release.apk (selected shizuku-v13.6.0-release.apk)"),
        "{s}"
    );
    assert!(s.contains(&format!("Pin:       {}", cert_hex)), "{s}");
    assert!(
        s.contains("Installed: not installed (fresh install)"),
        "{s}"
    );
    assert!(s.contains("next: apkm install shizuku"), "{s}");

    // Local catalog: schema 1, mode 0600, expected entry.
    let local_path = env.data.join("local-catalog.json");
    let mode = fs::metadata(&local_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let cat = env.read_local_catalog();
    assert_eq!(cat["schema"], 1);
    assert_eq!(cat["name"], "local catalog");
    let apps = cat["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1);
    let a = &apps[0];
    assert_eq!(a["id"], "shizuku");
    assert_eq!(a["name"], "Shizuku");
    assert_eq!(a["package"], "moe.shizuku.privileged.api");
    assert_eq!(a["repo"], "RikkaApps/Shizuku");
    assert_eq!(a["source"], "github");
    assert_eq!(a["asset"], json!(["shizuku-*-release.apk"]));
    assert_eq!(a["exclude"], json!([]));
    assert_eq!(a["channel"], "stable");
    assert_eq!(a["splits"], false);
    assert_eq!(a["enabled"], true);
    assert_eq!(a["cert_sha256"], cert_hex);
    assert!(
        a.get("version_regex").is_none(),
        "version_regex must be omitted: {a}"
    );

    // available.json and release cache are filled.
    let av = env.read_available();
    assert_eq!(av["apps"]["shizuku"]["tag"], "v13.6.0");
    assert_eq!(av["apps"]["shizuku"]["version"], "13.6.0");
    assert_eq!(av["apps"]["shizuku"]["origin"], "local");
    assert_eq!(
        av["apps"]["shizuku"]["selected"][0]["name"],
        "shizuku-v13.6.0-release.apk"
    );
    assert!(env
        .data
        .join("cache/releases/RikkaApps__Shizuku.json")
        .is_file());

    // The release cache saved by `add` lets `update` reuse the ETag (304).
    let out = env.run(&["update"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("not modified: 1"), "{s}");

    // check works immediately without `update`.
    let out = env.run(&["check"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    let row = s.lines().find(|l| l.starts_with("shizuku ")).unwrap_or("");
    assert!(
        row.contains("not-installed") && row.contains("v13.6.0"),
        "{s}"
    );

    // repo list and doctor include the local catalog.
    let out = env.run(&["repo", "list"]);
    assert_eq!(out.status.code(), Some(0));
    let s = TestEnv::stdout(&out);
    let row = s.lines().find(|l| l.starts_with("local ")).unwrap_or("");
    assert!(
        row.contains("(user)") && row.contains(" 1"),
        "local row: {s}"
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
    assert!(
        s.contains("[PASS] catalog: builtin 0 apps, local 1 apps, 0 repositories, 1 apps total"),
        "{s}"
    );

    // No temp download directories left behind.
    let leftovers: Vec<_> = fs::read_dir(env.data.join("cache/tmp"))
        .map(|rd| rd.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
}

fn mock_installed(env: &TestEnv, vc: i64, vn: &str, cert_hex: &str) {
    let mut pkg = MockPkg::new("moe.shizuku.privileged.api", vc, vn);
    pkg.cert_sha256 = Some(cert_hex.to_string());
    env.write_mock(&[pkg]);
}

#[test]
fn add_quiet_prints_only_the_summary() {
    let env = TestEnv::new();
    let _cert_hex = setup_shizuku(&env, 1086);
    let out = env.run(&["add", "RikkaApps/Shizuku", "-q"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Added app 'shizuku' in local catalog."), "{s}");
    assert!(s.contains("next: apkm install shizuku"), "{s}");
    assert!(!s.contains("Fetching release"), "{s}");
    assert!(!s.contains("Downloading"), "{s}");
    assert!(!s.contains("Verifying"), "{s}");
    assert!(!s.contains('\u{1b}') && !s.contains('\r'));
}

#[test]
fn add_installed_same_cert_current_upgrade_and_downgrade() {
    // Current.
    let env = TestEnv::new();
    let cert_hex = setup_shizuku(&env, 1086);
    mock_installed(&env, 1086, "13.6.0", &cert_hex);
    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Installed: current (versionCode 1086)"), "{s}");
    assert!(s.contains("next: apkm install shizuku"), "{s}");

    // Upgrade.
    let env = TestEnv::new();
    let cert_hex = setup_shizuku(&env, 1086);
    mock_installed(&env, 1000, "1.0.0", &cert_hex);
    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Installed: upgrade (versionCode 1000 -> 1086)"),
        "{s}"
    );
    assert!(s.contains("next: apkm upgrade shizuku"), "{s}");

    // Downgrade (allowed to add; install needs --allow-downgrade).
    let env = TestEnv::new();
    let cert_hex = setup_shizuku(&env, 1086);
    mock_installed(&env, 2000, "14.0.0", &cert_hex);
    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Installed: downgrade (versionCode 2000 -> 1086)"),
        "{s}"
    );
    assert!(s.contains("--allow-downgrade"), "{s}");
    assert!(s.contains("next: apkm install shizuku"), "{s}");
}

#[test]
fn add_installed_different_cert_requires_force() {
    let env = TestEnv::new();
    let new_cert = setup_shizuku(&env, 1086);
    let old_cert = cert_sha256(&fake_cert_der(0x22));
    assert_ne!(new_cert, old_cert);
    mock_installed(&env, 1086, "13.6.0", &old_cert);

    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("different certificate"), "{err}");
    assert!(err.contains("--force"), "{err}");
    assert!(!env.data.join("local-catalog.json").exists());
    assert!(!env.data.join("available.json").exists());
    assert!(!env
        .data
        .join("cache/releases/RikkaApps__Shizuku.json")
        .exists());

    let out = env.run(&["add", "RikkaApps/Shizuku", "--force"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("certificate mismatch"), "{s}");
    assert!(s.contains("SIGNATURE_MISMATCH"), "{s}");
    assert!(
        s.contains(
            "next: reinstall shizuku manually from the new signer, then apkm install shizuku"
        ),
        "{s}"
    );
    assert!(
        !s.contains("next: apkm install shizuku"),
        "cert mismatch must not suggest plain install: {s}"
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["cert_sha256"], new_cert);
    assert!(env.data.join("local-catalog.json").is_file());

    // `check` reports the mismatch to the user.
    let out = env.run(&["check"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("SIGNATURE_MISMATCH"), "{s}");
}

#[test]
fn add_asset_selection_non_tty_glob_and_yes() {
    let env = TestEnv::new();
    let files = [
        "Example-arm64-v8a-1.0.0.apk",
        "Example-armeabi-v7a-1.0.0.apk",
        "Example-x86_64-1.0.0.apk",
        "Example-debug-1.0.0.apk",
    ];
    let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
    for name in files {
        let (apk, sha, _) = apk_fixture(
            &env,
            name,
            "com.example.app",
            10,
            "1.0.0",
            "Example",
            0x31,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url("example/app", "v1.0.0", name);
        specs.push((
            name.to_string(),
            apk.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env.write_latest("example/app", "v1.0.0", &refs, None);

    // Non-TTY with multiple candidates and no --asset/-y -> error + hint.
    let out = env.run(&["add", "example/app"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("multiple APK assets found"), "{err}");
    assert!(
        err.contains("Example-arm64-v8a-1.0.0.apk")
            && err.contains("Example-armeabi-v7a-1.0.0.apk"),
        "{err}"
    );
    assert!(err.contains("--asset '"), "{err}");
    assert!(!err.contains("Example-x86_64"), "{err}");
    assert!(!err.contains("Example-debug"), "{err}");
    assert!(!env.data.join("local-catalog.json").exists());

    // A broad --asset glob matching >1 asset also errors in non-TTY mode.
    let out = env.run(&["add", "example/app", "--asset", "Example-*-1.0.0.apk"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("multiple release assets match"), "{err}");
    assert!(err.contains("--asset"), "{err}");

    // A specific --asset glob selects one asset.
    let out = env.run(&["add", "example/app", "--asset", "Example-arm64-v8a-*.apk"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["id"], "example");
    assert_eq!(
        local["apps"][0]["asset"],
        json!(["Example-arm64-v8a-*.apk"])
    );
    let av = env.read_available();
    assert_eq!(
        av["apps"]["example"]["selected"][0]["name"],
        "Example-arm64-v8a-1.0.0.apk"
    );

    // -y takes the top-ranked asset (primary ABI) in non-TTY mode.
    let env2 = TestEnv::new();
    let files = ["app-armeabi-v7a-1.0.0.apk", "app-arm64-v8a-1.0.0.apk"];
    let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
    for name in files {
        let (apk, sha, _) = apk_fixture(
            &env2,
            name,
            "com.example.top",
            10,
            "1.0.0",
            "Top",
            0x32,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url("example/top", "v1.0.0", name);
        specs.push((
            name.to_string(),
            apk.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env2.write_latest("example/top", "v1.0.0", &refs, None);
    let out = env2.run(&["add", "example/top", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let av = env2.read_available();
    assert_eq!(
        av["apps"]["top"]["selected"][0]["name"],
        "app-arm64-v8a-1.0.0.apk"
    );
}

#[test]
fn add_channel_prerelease_and_url_asset_hint() {
    let env = TestEnv::new();
    let name = "app-v2.0.0-rc1.apk";
    let (apk, sha, _) = apk_fixture(
        &env,
        name,
        "com.example.pre",
        200,
        "2.0.0-rc1",
        "Pre App",
        0x41,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/pre", "v2.0.0-rc1", name);
    env.write_list(
        "example/pre",
        &[(
            "v2.0.0-rc1",
            true,
            &[(
                name,
                apk.len() as u64,
                &url,
                Some(&format!("sha256:{}", sha)),
            )],
        )],
        Some("\"pre-etag\""),
    );
    let out = env.run(&["add", "example/pre", "--channel", "prerelease"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["channel"], "prerelease");
    let av = env.read_available();
    assert_eq!(av["apps"]["pre-app"]["tag"], "v2.0.0-rc1");
    assert_eq!(av["apps"]["pre-app"]["version"], "2.0.0");
    let logs = env.fake_curl_logs().join("\n");
    assert!(
        logs.contains("/repos/example/pre/releases?per_page=20"),
        "{logs}"
    );
    assert!(
        !logs.contains("/repos/example/pre/releases/latest"),
        "{logs}"
    );

    // Direct asset URL: the file name from /releases/download/... selects it.
    let env2 = TestEnv::new();
    let files = ["tool-arm64-v8a-1.0.0.apk", "tool-armeabi-v7a-1.0.0.apk"];
    let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
    for name in files {
        let (apk, sha, _) = apk_fixture(
            &env2,
            name,
            "com.example.tool",
            10,
            "1.0.0",
            "Tool",
            0x42,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url("example/tool", "v1.0.0", name);
        specs.push((
            name.to_string(),
            apk.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env2.write_latest("example/tool", "v1.0.0", &refs, None);
    let target = "https://github.com/example/tool/releases/download/v1.0.0/tool-arm64-v8a-1.0.0.apk?download=1";
    let out = env2.run(&["add", target]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Using asset from URL: tool-arm64-v8a-1.0.0.apk"),
        "{s}"
    );
    let av = env2.read_available();
    assert_eq!(
        av["apps"]["tool"]["selected"][0]["name"],
        "tool-arm64-v8a-1.0.0.apk"
    );
}

#[test]
fn add_gitlab_target() {
    let env = TestEnv::new();
    env.write_gl_project("group/sub/glapp", 4242);
    let name = "glapp-1.0.0.apk";
    let (_apk, _sha, cert_hex) = apk_fixture(
        &env,
        name,
        "com.example.glapp",
        5,
        "1.0.0",
        "GL App",
        0x51,
        &["arm64-v8a"],
        24,
    );
    let desc = "[glapp-1.0.0.apk](/uploads/cccccccccccccccccccccccccccccccc/glapp-1.0.0.apk)\n";
    let rel = gl_release_json("v1.0.0", false, desc, &[]);
    env.write_gl_releases("group/sub/glapp", &[rel], Some("\"gl-e1\""));

    let out = env.run(&["add", "gitlab.com/group/sub/glapp"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Source:    gitlab group/sub/glapp"), "{s}");
    let local = env.read_local_catalog();
    let a = &local["apps"][0];
    assert_eq!(a["id"], "gl-app");
    assert_eq!(a["package"], "com.example.glapp");
    assert_eq!(a["repo"], "group/sub/glapp");
    assert_eq!(a["source"], "gitlab");
    assert_eq!(a["asset"], json!(["glapp-*.apk"]));
    assert_eq!(a["cert_sha256"], cert_hex);
    let av = env.read_available();
    assert_eq!(av["apps"]["gl-app"]["origin"], "local");
    assert_eq!(av["apps"]["gl-app"]["selected"][0]["name"], name);

    let out = env.run(&["check"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(
        s.lines()
            .any(|l| l.starts_with("gl-app ") && l.contains("v1.0.0")),
        "{s}"
    );
}

#[test]
fn add_duplicate_package_or_id_in_external_repo_is_error() {
    let ext = catalog_json(&[
        app_json(
            "extapp",
            "com.example.dup",
            "ext/repo",
            &["x.apk"],
            None,
            false,
        ),
        app_json(
            "custom",
            "com.example.other",
            "ext/repo2",
            &["y.apk"],
            None,
            false,
        ),
    ]);
    // Duplicate package.
    let env = TestEnv::new();
    env.add_local_repo("ext", &ext);
    let name = "dup-1.0.0.apk";
    let (apk, sha, _) = apk_fixture(
        &env,
        name,
        "com.example.dup",
        10,
        "1.0.0",
        "Dup App",
        0x61,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/new", "v1.0.0", name);
    env.write_latest(
        "example/new",
        "v1.0.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "example/new"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains(
            "package 'com.example.dup' is already provided by app 'extapp' from repository 'ext'"
        ),
        "{err}"
    );
    assert!(!env.data.join("local-catalog.json").exists());
    assert!(!env.data.join("available.json").exists());

    // Duplicate generated id ("Custom" -> "custom").
    let env2 = TestEnv::new();
    env2.add_local_repo("ext", &ext);
    let name = "new-1.0.0.apk";
    let (apk, sha, _) = apk_fixture(
        &env2,
        name,
        "com.example.brandnew",
        10,
        "1.0.0",
        "Custom",
        0x62,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/brandnew", "v1.0.0", name);
    env2.write_latest(
        "example/brandnew",
        "v1.0.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env2.run(&["add", "example/brandnew"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("id 'custom' is already used") && err.contains("repository 'ext'"),
        "{err}"
    );
    assert!(!env2.data.join("local-catalog.json").exists());
    // --id resolves the conflict.
    let out = env2.run(&["add", "example/brandnew", "--id", "brand-new"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let local = env2.read_local_catalog();
    assert_eq!(local["apps"][0]["id"], "brand-new");
}

#[test]
fn local_catalog_wins_over_external_duplicates_with_warnings() {
    let env = TestEnv::new();
    let cert = cert_sha256(&fake_cert_der(0x65));
    env.write_local_catalog(&[app_json(
        "shared",
        "com.example.shared",
        "example/local",
        &["a.apk"],
        Some(&cert),
        false,
    )]);
    let ext = catalog_json(&[
        app_json(
            "shared",
            "com.example.other",
            "example/ext",
            &["b.apk"],
            None,
            false,
        ),
        app_json(
            "other",
            "com.example.shared",
            "example/ext2",
            &["c.apk"],
            None,
            false,
        ),
    ]);
    let path = env.write_repo_catalog("ext", &ext);
    let out = env.run(&["repo", "add", "ext", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("duplicate app id 'shared' in repository 'ext' ignored (kept from 'local')"),
        "{s}"
    );
    assert!(
        s.contains("duplicate package 'com.example.shared' (app 'other') in repository 'ext' ignored (kept from 'local')"),
        "{s}"
    );
    let out = env.run(&["info", "shared"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Source:         local (github)"), "{s}");
    let out = env.run(&["repo", "list"]);
    let s = TestEnv::stdout(&out);
    let local_row = s.lines().find(|l| l.starts_with("local ")).unwrap();
    assert!(
        local_row.contains("(user)") && local_row.contains(" 1"),
        "{s}"
    );
}

#[test]
fn add_repeat_updates_local_entry_and_preserves_id() {
    let env = TestEnv::new();
    for (tag, vn, vc) in [("v1.0.0", "1.0.0", 1), ("v1.1.0", "1.1.0", 2)] {
        let name = format!("app-{}.apk", vn);
        let label = if vn == "1.0.0" { "My-App" } else { "My App" };
        let (apk, sha, _) = apk_fixture(
            &env,
            &name,
            "com.example.myapp",
            vc,
            vn,
            label,
            0x71,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url("example/myapp", tag, &name);
        env.write_latest(
            "example/myapp",
            tag,
            &[(
                &name,
                apk.len() as u64,
                &url,
                Some(&format!("sha256:{}", sha)),
            )],
            Some(&format!("\"etag-{}\"", vn)),
        );
        if vn == "1.0.0" {
            let out = env.run(&["add", "example/myapp", "--name", "My App"]);
            assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
            let local = env.read_local_catalog();
            assert_eq!(local["apps"][0]["id"], "my-app");
            assert_eq!(local["apps"][0]["name"], "My App");
        } else {
            let out = env.run(&["add", "example/myapp", "--id", "other-id"]);
            assert_eq!(
                out.status.code(),
                Some(0),
                "stdout:\n{}\nstderr:\n{}",
                TestEnv::stdout(&out),
                TestEnv::stderr(&out)
            );
            let s = TestEnv::stdout(&out);
            assert!(s.contains("Updated app 'my-app' in local catalog."), "{s}");
            assert!(s.contains("keeping existing local id 'my-app'"), "{s}");
        }
    }
    let local = env.read_local_catalog();
    let apps = local["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0]["id"], "my-app");
    assert_eq!(apps[0]["name"], "My App");
    assert_eq!(apps[0]["asset"], json!(["app-*.apk"]));
    let av = env.read_available();
    assert_eq!(av["apps"]["my-app"]["tag"], "v1.1.0");
    let out = env.run(&["check"]);
    let s = TestEnv::stdout(&out);
    let row = s.lines().find(|l| l.starts_with("my-app ")).unwrap_or("");
    assert!(row.contains("v1.1.0"), "{s}");
}

#[test]
fn add_install_option_on_mock_and_reinstall() {
    let env = TestEnv::new();
    let cert_hex = setup_shizuku(&env, 1086);

    let out = env.run(&["add", "RikkaApps/Shizuku", "--install"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Added app 'shizuku' in local catalog."), "{s}");
    assert!(
        s.contains("[1/1] shizuku (moe.shizuku.privileged.api)"),
        "{s}"
    );
    assert!(s.contains("Installing\n  ✓ Success"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    let mock = env.read_mock();
    assert_eq!(
        mock["packages"]["moe.shizuku.privileged.api"]["version_code"],
        1086
    );
    assert_eq!(
        mock["packages"]["moe.shizuku.privileged.api"]["cert_sha256"],
        cert_hex.as_str()
    );
    let state = env.read_state();
    assert_eq!(
        state["installed"]["moe.shizuku.privileged.api"]["cert_sha256"],
        cert_hex.as_str()
    );

    // --install on an already current app: message, no install without --reinstall.
    let out = env.run(&["add", "RikkaApps/Shizuku", "--install"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Nothing to do."), "{s}");
    assert!(!s.contains("Installing"), "{s}");

    // --reinstall is forwarded to the install transaction.
    let out = env.run(&["add", "RikkaApps/Shizuku", "--install", "--reinstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("Complete!"), "{s}");
    assert!(s.contains("Installing\n  ✓ Success"), "{s}");
}

#[test]
fn add_install_allow_downgrade_is_forwarded() {
    let env = TestEnv::new();
    let cert = fake_cert_der(0x19);
    let cert_hex = cert_sha256(&cert);
    let base = env.files_dir.join("installed-base.apk");
    fs::write(&base, make_apk(&cert, "v2")).unwrap();
    let mut pkg = MockPkg::new("moe.shizuku.privileged.api", 2000, "14.0.0");
    pkg.cert_sha256 = Some(cert_hex.clone());
    pkg.base_apk = Some(base);
    env.write_mock(&[pkg]);

    let name = "shizuku-v1.0.0-release.apk";
    let (apk, sha, _) = apk_fixture(
        &env,
        name,
        "moe.shizuku.privileged.api",
        100,
        "1.0.0",
        "Shizuku",
        0x19,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("RikkaApps/Shizuku", "v1.0.0", name);
    env.write_latest(
        "RikkaApps/Shizuku",
        "v1.0.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "RikkaApps/Shizuku", "--install", "--allow-downgrade"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("downgrade (versionCode 2000 -> 100)"), "{s}");
    assert!(s.contains("✓ versionCode 2000 -> 100"), "{s}");
    assert!(s.contains("Complete!"), "{s}");
    assert_eq!(
        env.read_mock()["packages"]["moe.shizuku.privileged.api"]["version_code"],
        100
    );
}

#[test]
fn add_validation_and_target_errors_leave_nothing_saved() {
    // Unsupported target host.
    let env = TestEnv::new();
    let out = env.run(&["add", "https://example.com/o/r"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("unsupported repository host"),
        "{}",
        TestEnv::stderr(&out)
    );

    // Release without assets.
    let env = TestEnv::new();
    env.write_latest("example/empty", "v1.0.0", &[], None);
    let out = env.run(&["add", "example/empty"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("has no assets"),
        "{}",
        TestEnv::stderr(&out)
    );
    assert!(!env.data.join("local-catalog.json").exists());
    assert!(!env.data.join("available.json").exists());

    // Only filtered-out APK assets.
    let env = TestEnv::new();
    let dummy = "https://github.com/example/none/releases/download/v1/x.apk";
    env.write_latest(
        "example/none",
        "v1.0.0",
        &[
            ("app-x86_64-1.0.0.apk", 10, dummy, None),
            ("app-debug-1.0.0.apk", 10, dummy, None),
        ],
        None,
    );
    let out = env.run(&["add", "example/none"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("no compatible APK assets"), "{err}");
    assert!(
        err.contains("app-x86_64-1.0.0.apk") && err.contains("app-debug-1.0.0.apk"),
        "{err}"
    );

    // minSdk too high.
    let env = TestEnv::new();
    let (apk, sha, _) = apk_fixture(
        &env,
        "app-1.0.0.apk",
        "com.example.high",
        10,
        "1.0.0",
        "High",
        0x81,
        &["arm64-v8a"],
        99,
    );
    let url = gh_url("example/high", "v1.0.0", "app-1.0.0.apk");
    env.write_latest(
        "example/high",
        "v1.0.0",
        &[(
            "app-1.0.0.apk",
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "example/high"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("requires Android SDK 99"), "{err}");
    assert!(!env.data.join("local-catalog.json").exists());
    assert!(!env.data.join("available.json").exists());

    // Incompatible native ABI inside the APK.
    let env = TestEnv::new();
    let (apk, sha, _) = apk_fixture(
        &env,
        "app-1.0.0.apk",
        "com.example.abi",
        10,
        "1.0.0",
        "ABI",
        0x82,
        &["x86_64"],
        24,
    );
    let url = gh_url("example/abi", "v1.0.0", "app-1.0.0.apk");
    env.write_latest(
        "example/abi",
        "v1.0.0",
        &[(
            "app-1.0.0.apk",
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "example/abi"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("no compatible ABI"),
        "{}",
        TestEnv::stderr(&out)
    );
    assert!(!env.data.join("local-catalog.json").exists());

    // Invalid package name.
    let env = TestEnv::new();
    let (apk, sha, _) = apk_fixture(
        &env,
        "app-1.0.0.apk",
        "bad package",
        10,
        "1.0.0",
        "Bad",
        0x83,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/badpkg", "v1.0.0", "app-1.0.0.apk");
    env.write_latest(
        "example/badpkg",
        "v1.0.0",
        &[(
            "app-1.0.0.apk",
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "example/badpkg"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("not a valid Android package name"),
        "{}",
        TestEnv::stderr(&out)
    );
    assert!(!env.data.join("local-catalog.json").exists());

    // Digest mismatch.
    let env = TestEnv::new();
    let (apk, _sha, _) = apk_fixture(
        &env,
        "app-1.0.0.apk",
        "com.example.badsha",
        10,
        "1.0.0",
        "Bad SHA",
        0x84,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/badsha", "v1.0.0", "app-1.0.0.apk");
    let wrong = format!("sha256:{}", "0".repeat(64));
    env.write_latest(
        "example/badsha",
        "v1.0.0",
        &[("app-1.0.0.apk", apk.len() as u64, &url, Some(&wrong))],
        None,
    );
    let out = env.run(&["add", "example/badsha"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        TestEnv::stderr(&out).contains("digest mismatch"),
        "{}",
        TestEnv::stderr(&out)
    );
    assert!(!env.data.join("local-catalog.json").exists());
    assert!(!env.data.join("available.json").exists());
}

#[test]
fn add_asset_glob_applies_common_candidate_filter() {
    let env = TestEnv::new();
    let files = [
        ("app-debug-1.0.0.apk", 0x91u8),
        ("app-release-1.0.0.apk", 0x92u8),
    ];
    let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
    let mut certs = Vec::new();
    for (name, seed) in files {
        let (apk, sha, cert) = apk_fixture(
            &env,
            name,
            "com.example.filter",
            10,
            "1.0.0",
            "Filter",
            seed,
            &["arm64-v8a"],
            24,
        );
        certs.push(cert);
        let url = gh_url("example/filter", "v1.0.0", name);
        specs.push((
            name.to_string(),
            apk.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env.write_latest("example/filter", "v1.0.0", &refs, None);

    // `*.apk` matches debug + release, the common filter keeps only release.
    let out = env.run(&["add", "example/filter", "--asset", "*.apk", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let av = env.read_available();
    assert_eq!(
        av["apps"]["filter"]["selected"][0]["name"],
        "app-release-1.0.0.apk"
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["cert_sha256"], certs[1]);
    assert_ne!(certs[0], certs[1]);

    // A glob that only matches filtered-out assets errors with those names.
    for (repo, name, seed) in [
        ("example/dbg", "app-debug-1.0.0.apk", 0x93u8),
        ("example/x86", "app-x86_64-1.0.0.apk", 0x94u8),
    ] {
        let env = TestEnv::new();
        let (apk, sha, _) = apk_fixture(
            &env,
            name,
            "com.example.filtered",
            10,
            "1.0.0",
            "Filtered",
            seed,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url(repo, "v1.0.0", name);
        env.write_latest(
            repo,
            "v1.0.0",
            &[(
                name,
                apk.len() as u64,
                &url,
                Some(&format!("sha256:{}", sha)),
            )],
            None,
        );
        let glob = if name.contains("debug") {
            "*debug*.apk"
        } else {
            "*x86*.apk"
        };
        let out = env.run(&["add", repo, "--asset", glob, "-y"]);
        assert_eq!(out.status.code(), Some(1), "{}", TestEnv::stdout(&out));
        let err = TestEnv::stderr(&out);
        assert!(err.contains("no installable APK matched"), "{err}");
        let reason = if name.contains("debug") {
            "debug build"
        } else {
            "unsupported ABI: x86_64"
        };
        assert!(
            err.contains(&format!("skipped {}: {}", name, reason)),
            "{err}"
        );
        assert!(
            err.contains("hint: debug builds are never auto-selected"),
            "{err}"
        );
        assert!(!env.data.join("local-catalog.json").exists());
    }
}

#[test]
fn add_url_hint_on_filtered_asset_warns_and_falls_back() {
    for hint in [
        "app-debug-1.0.0.apk",
        "app-x86_64-1.0.0.apk",
        "app-arm64-v8a-1.0.0.apk",
    ] {
        let env = TestEnv::new();
        let files = [
            ("app-debug-1.0.0.apk", 0xA1u8),
            ("app-x86_64-1.0.0.apk", 0xA2u8),
            ("app-arm64-v8a-1.0.0.apk", 0xA3u8),
        ];
        let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
        let mut arm_cert = String::new();
        for (name, seed) in files {
            let (apk, sha, cert) = apk_fixture(
                &env,
                name,
                "com.example.hint",
                10,
                "1.0.0",
                "Hint",
                seed,
                &["arm64-v8a"],
                24,
            );
            if name.contains("arm64") {
                arm_cert = cert;
            }
            let url = gh_url("example/hint", "v1.0.0", name);
            specs.push((
                name.to_string(),
                apk.len() as u64,
                url,
                Some(format!("sha256:{}", sha)),
            ));
        }
        let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
            .iter()
            .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
            .collect();
        env.write_latest("example/hint", "v1.0.0", &refs, None);
        let target = format!(
            "https://github.com/example/hint/releases/download/v1.0.0/{}",
            hint
        );
        let out = env.run(&["add", &target]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "hint {hint}: stdout:\n{}\nstderr:\n{}",
            TestEnv::stdout(&out),
            TestEnv::stderr(&out)
        );
        let s = TestEnv::stdout(&out);
        if hint == "app-debug-1.0.0.apk" {
            assert!(
                s.contains("from the URL skipped: debug build; choosing from other APK assets"),
                "{hint}: {s}"
            );
        } else if hint == "app-x86_64-1.0.0.apk" {
            assert!(
                s.contains(
                    "from the URL skipped: unsupported ABI: x86_64; choosing from other APK assets"
                ),
                "{hint}: {s}"
            );
        } else {
            assert!(s.contains("Using asset from URL"), "{hint}: {s}");
        }
        let av = env.read_available();
        assert_eq!(
            av["apps"]["hint"]["selected"][0]["name"], "app-arm64-v8a-1.0.0.apk",
            "{hint}"
        );
        let local = env.read_local_catalog();
        assert_eq!(local["apps"][0]["cert_sha256"], arm_cert, "{hint}");
    }
}

#[test]
fn add_riscv64_assets_are_filtered_and_ranked_after_arm() {
    let env = TestEnv::new();
    let files = [
        ("app-riscv64-1.0.0.apk", 0xB1u8),
        ("app-arm64-v8a-1.0.0.apk", 0xB2u8),
    ];
    let mut specs: Vec<(String, u64, String, Option<String>)> = Vec::new();
    let mut arm_cert = String::new();
    for (name, seed) in files {
        let (apk, sha, cert) = apk_fixture(
            &env,
            name,
            "com.example.riscv",
            10,
            "1.0.0",
            "Riscv",
            seed,
            &["arm64-v8a"],
            24,
        );
        if name.contains("arm64") {
            arm_cert = cert;
        }
        let url = gh_url("example/riscv", "v1.0.0", name);
        specs.push((
            name.to_string(),
            apk.len() as u64,
            url,
            Some(format!("sha256:{}", sha)),
        ));
    }
    let refs: Vec<(&str, u64, &str, Option<&str>)> = specs
        .iter()
        .map(|(n, s, u, d)| (n.as_str(), *s, u.as_str(), d.as_deref()))
        .collect();
    env.write_latest("example/riscv", "v1.0.0", &refs, None);
    let out = env.run(&["add", "example/riscv", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let av = env.read_available();
    assert_eq!(
        av["apps"]["riscv"]["selected"][0]["name"],
        "app-arm64-v8a-1.0.0.apk"
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["cert_sha256"], arm_cert);

    // Only riscv64 -> no compatible APK.
    let env = TestEnv::new();
    let name = "app-riscv64-1.0.0.apk";
    let (apk, sha, _) = apk_fixture(
        &env,
        name,
        "com.example.onlyriscv",
        10,
        "1.0.0",
        "OnlyRiscv",
        0xB3,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("example/onlyriscv", "v1.0.0", name);
    env.write_latest(
        "example/onlyriscv",
        "v1.0.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "example/onlyriscv"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("no compatible APK assets"), "{err}");
    assert!(err.contains(name), "{err}");
    assert!(!env.data.join("local-catalog.json").exists());
}

#[test]
fn add_readd_cert_change_requires_force_and_repo_change_warns() {
    let env = TestEnv::new();
    let publish = |repo: &str, seed: u8| -> String {
        let name = "repin-1.0.0.apk";
        let (apk, sha, cert) = apk_fixture(
            &env,
            name,
            "com.example.repin",
            10,
            "1.0.0",
            "Repin",
            seed,
            &["arm64-v8a"],
            24,
        );
        let url = gh_url(repo, "v1.0.0", name);
        env.write_latest(
            repo,
            "v1.0.0",
            &[(
                name,
                apk.len() as u64,
                &url,
                Some(&format!("sha256:{}", sha)),
            )],
            None,
        );
        cert
    };
    let cert_old = publish("example/one", 0xC1);
    let out = env.run(&["add", "example/one"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let local_before = fs::read(env.data.join("local-catalog.json")).unwrap();
    let avail_before = fs::read(env.data.join("available.json")).unwrap();

    // Same package, different certificate pin, different repo, not installed.
    let cert_new = publish("example/two", 0xC2);
    assert_ne!(cert_old, cert_new);
    let out = env.run(&["add", "example/two"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("different certificate pin"), "{err}");
    assert!(err.contains(&cert_old) && err.contains(&cert_new), "{err}");
    assert!(err.contains("example/one"), "{err}");
    assert_eq!(
        fs::read(env.data.join("local-catalog.json")).unwrap(),
        local_before
    );
    assert_eq!(
        fs::read(env.data.join("available.json")).unwrap(),
        avail_before
    );

    // --force replaces the pin and warns about both pin and repo changes.
    let out = env.run(&["add", "example/two", "--force"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("replacing local certificate pin"), "{s}");
    assert!(s.contains("changes repository"), "{s}");
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["cert_sha256"], cert_new);
    assert_eq!(local["apps"][0]["repo"], "example/two");

    // Same certificate, different repo -> warning, success.
    let env2 = TestEnv::new();
    let cert = {
        let name = "same-1.0.0.apk";
        let (apk, sha, cert) = apk_fixture(
            &env2,
            name,
            "com.example.samecert",
            10,
            "1.0.0",
            "SameCert",
            0xC3,
            &["arm64-v8a"],
            24,
        );
        for repo in ["example/one", "example/two"] {
            let url = gh_url(repo, "v1.0.0", name);
            env2.write_latest(
                repo,
                "v1.0.0",
                &[(
                    name,
                    apk.len() as u64,
                    &url,
                    Some(&format!("sha256:{}", sha)),
                )],
                None,
            );
        }
        cert
    };
    let out = env2.run(&["add", "example/one"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let out = env2.run(&["add", "example/two"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(s.contains("changes repository"), "{s}");
    let local = env2.read_local_catalog();
    assert_eq!(local["apps"][0]["repo"], "example/two");
    assert_eq!(local["apps"][0]["cert_sha256"], cert);
}

#[test]
fn add_corrupt_available_fails_before_local_or_release_cache_writes() {
    let env = TestEnv::new();
    let _cert = setup_shizuku(&env, 1086);
    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(0), "{}", TestEnv::stderr(&out));
    let local_path = env.data.join("local-catalog.json");
    let cache_path = env.data.join("cache/releases/RikkaApps__Shizuku.json");
    let local_before = fs::read(&local_path).unwrap();
    let cache_before = fs::read(&cache_path).unwrap();

    // Publish a newer release, then corrupt available.json.
    let name = "shizuku-v13.7.0-release.apk";
    let (apk, sha, _) = apk_fixture(
        &env,
        name,
        "moe.shizuku.privileged.api",
        1087,
        "13.7.0",
        "Shizuku",
        0x11,
        &["arm64-v8a", "armeabi-v7a"],
        24,
    );
    let url = gh_url("RikkaApps/Shizuku", "v13.7.0", name);
    env.write_latest(
        "RikkaApps/Shizuku",
        "v13.7.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        Some("\"shizuku-e2\""),
    );
    fs::write(env.data.join("available.json"), b"{not valid json").unwrap();

    let out = env.run(&["add", "RikkaApps/Shizuku"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(err.contains("invalid available cache JSON"), "{err}");
    assert!(err.contains("delete or restore"), "{err}");
    assert!(err.contains("apkm update"), "{err}");
    assert_eq!(fs::read(&local_path).unwrap(), local_before);
    assert_eq!(fs::read(&cache_path).unwrap(), cache_before);
}

#[test]
fn add_single_number_version_token_derives_clock_glob() {
    let env = TestEnv::new();
    let name = "clock-10-foss-release.apk";
    let (apk, sha, cert) = apk_fixture(
        &env,
        name,
        "org.fossify.clock",
        10,
        "1.6.0",
        "Clock",
        0xD1,
        &["arm64-v8a"],
        24,
    );
    let url = gh_url("FossifyOrg/Clock", "1.6.0", name);
    env.write_latest(
        "FossifyOrg/Clock",
        "1.6.0",
        &[(
            name,
            apk.len() as u64,
            &url,
            Some(&format!("sha256:{}", sha)),
        )],
        None,
    );
    let out = env.run(&["add", "FossifyOrg/Clock", "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        TestEnv::stdout(&out),
        TestEnv::stderr(&out)
    );
    let s = TestEnv::stdout(&out);
    assert!(
        s.contains("Asset:     clock-*-foss-release.apk (selected clock-10-foss-release.apk)"),
        "{s}"
    );
    let local = env.read_local_catalog();
    assert_eq!(local["apps"][0]["id"], "clock");
    assert_eq!(
        local["apps"][0]["asset"],
        json!(["clock-*-foss-release.apk"])
    );
    assert_eq!(local["apps"][0]["cert_sha256"], cert);
    let av = env.read_available();
    assert_eq!(
        av["apps"]["clock"]["selected"][0]["name"],
        "clock-10-foss-release.apk"
    );
}

#[test]
fn add_termux_style_debug_only_release_explains_skipped_assets() {
    let env = TestEnv::new();
    let repo = "termux/termux-app";
    let names = [
        "termux-app_v0.118.3+github-debug_arm64-v8a.apk",
        "termux-app_v0.118.3+github-debug_universal.apk",
        "termux-app_v0.118.3+github-debug_x86_64.apk",
        "termux-app_v0.118.3+github-debug_sha256sums",
    ];
    let urls: Vec<String> = names.iter().map(|n| gh_url(repo, "v0.118.3", n)).collect();
    let specs_arr: Vec<(&str, u64, &str, Option<&str>)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (*n, 10u64, urls[i].as_str(), None))
        .collect();
    env.write_latest(repo, "v0.118.3", &specs_arr, None);

    let out = env.run(&["add", repo]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {}",
        TestEnv::stdout(&out)
    );
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("no compatible APK assets in release 'v0.118.3' of termux/termux-app"),
        "{err}"
    );
    assert!(
        err.contains("skipped termux-app_v0.118.3+github-debug_arm64-v8a.apk: debug build"),
        "{err}"
    );
    assert!(
        err.contains("skipped termux-app_v0.118.3+github-debug_universal.apk: debug build"),
        "{err}"
    );
    assert!(
        err.contains(
            "skipped termux-app_v0.118.3+github-debug_x86_64.apk: debug build (unsupported ABI: x86_64)"
        ),
        "{err}"
    );
    assert!(
        err.contains("(non-APK assets ignored: termux-app_v0.118.3+github-debug_sha256sums)"),
        "{err}"
    );
    assert!(
        err.contains("hint: debug builds are never auto-selected; upstream builds may be signed with a different key than F-Droid/Play builds"),
        "{err}"
    );
    assert!(!env.data.join("local-catalog.json").exists());
}

#[test]
fn add_asset_glob_debug_reports_reason_and_hint() {
    let env = TestEnv::new();
    let repo = "example/rels";
    let names = ["app-debug-1.0.0.apk", "app-release-1.0.0.apk"];
    let urls: Vec<String> = names.iter().map(|n| gh_url(repo, "v1.0.0", n)).collect();
    let specs: Vec<(&str, u64, &str, Option<&str>)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (*n, 10u64, urls[i].as_str(), None))
        .collect();
    env.write_latest(repo, "v1.0.0", &specs, None);

    let out = env.run(&["add", repo, "--asset", "*debug*.apk", "-y"]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("no installable APK matched '*debug*.apk' in example/rels v1.0.0"),
        "{err}"
    );
    assert!(
        err.contains("skipped app-debug-1.0.0.apk: debug build"),
        "{err}"
    );
    assert!(
        err.contains("hint: debug builds are never auto-selected"),
        "{err}"
    );
    assert!(err.contains("different key"), "{err}");
    assert!(!err.contains("app-release-1.0.0.apk"), "{err}");
    assert!(!env.data.join("local-catalog.json").exists());
}

#[test]
fn add_release_without_apk_assets_lists_assets() {
    let env = TestEnv::new();
    let repo = "example/noapk";
    let names = ["notes.txt", "app.aab"];
    let urls: Vec<String> = names.iter().map(|n| gh_url(repo, "v1.0.0", n)).collect();
    let specs: Vec<(&str, u64, &str, Option<&str>)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (*n, 10u64, urls[i].as_str(), None))
        .collect();
    env.write_latest(repo, "v1.0.0", &specs, None);

    let out = env.run(&["add", repo]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("no compatible APK assets in release 'v1.0.0' of example/noapk"),
        "{err}"
    );
    assert!(
        err.contains("(no .apk assets in this release; assets: notes.txt, app.aab)"),
        "{err}"
    );
    assert!(!err.contains("skipped "), "{err}");
    assert!(
        err.contains("hint: debug builds are never auto-selected"),
        "{err}"
    );
    assert!(!env.data.join("local-catalog.json").exists());
}

#[test]
fn add_only_x86_64_apk_reports_unsupported_abi() {
    let env = TestEnv::new();
    let repo = "example/x86only";
    let name = "app-x86_64.apk";
    let url = gh_url(repo, "v1.0.0", name);
    env.write_latest(repo, "v1.0.0", &[(name, 10u64, &url, None)], None);
    let out = env.run(&["add", repo]);
    assert_eq!(out.status.code(), Some(1));
    let err = TestEnv::stderr(&out);
    assert!(
        err.contains("skipped app-x86_64.apk: unsupported ABI: x86_64"),
        "{err}"
    );
    assert!(
        err.contains("hint: debug builds are never auto-selected"),
        "{err}"
    );
    assert!(!env.data.join("local-catalog.json").exists());
}
