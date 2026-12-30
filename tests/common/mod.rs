//! Shared helpers for hermetic CLI integration tests: temp dirs, fake `curl`,
//! fake `aapt2`, mock device state and synthetic signed APKs.

#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

pub const SDK: u32 = 36;

fn unique_root() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "apkpm-it-{}-{}-{}",
        std::process::id(),
        nanos,
        apkpm::util::random_hex(3)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn write_exec(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

const FAKE_CURL: &str = r#"#!/bin/sh
# fake curl for apkpm tests. Intercepts api.github.com, /api/v4/ (GitLab) and
# github.com/gitlab.com downloads.
FAKE_DIR="${FAKE_CURL_DIR:?}"
orig_args="$*"
out=""
hdr=""
wfmt=""
url=""
cfg=""
have_out=0
while [ $# -gt 0 ]; do
  case "$1" in
    -D) hdr="$2"; shift 2 ;;
    -o) out="$2"; have_out=1; shift 2 ;;
    -w) wfmt="$2"; shift 2 ;;
    --url) url="$2"; shift 2 ;;
    -K) cfg="$2"; shift 2 ;;
    --max-redirs|--max-filesize|--connect-timeout|--max-time|--proto|--proto-redir) shift 2 ;;
    *) shift ;;
  esac
done
cfg_data=""
if [ "$cfg" = "-" ]; then
  cfg_data=$(cat)
elif [ -n "$cfg" ] && [ -f "$cfg" ]; then
  cfg_data=$(cat "$cfg")
fi
mkdir -p "$FAKE_DIR/log"
n=$(ls "$FAKE_DIR/log" 2>/dev/null | wc -l | tr -d ' ')
{
  echo "ARGS: $orig_args"
  echo "URL: $url"
  printf '%s\n' "$cfg_data" | sed 's/^/CFG: /'
} > "$FAKE_DIR/log/req-$(printf '%04d' "$n").txt"

serve_api() {
  dir="$1"; key="$2"
  if [ -f "$dir/$key.fail500" ]; then
    cnt=$(cat "$dir/$key.fail500")
    if [ "$cnt" -gt 0 ] 2>/dev/null; then
      echo $((cnt - 1)) > "$dir/$key.fail500"
      printf 'HTTP/2 500\r\nContent-Type: application/json\r\n\r\n' > "$hdr"
      printf '{"message":"simulated 500"}' > "$out"
      [ -n "$wfmt" ] && printf '500'
      exit 0
    fi
  fi
  status=200
  [ -f "$dir/$key.status" ] && status=$(cat "$dir/$key.status")
  if [ "$status" = "200" ] && [ ! -f "$dir/$key.body" ]; then
    status=404
  fi
  etag=""
  [ -f "$dir/$key.etag" ] && etag=$(cat "$dir/$key.etag")
  cfg_un=$(printf '%s\n' "$cfg_data" | sed 's/\\"/"/g')
  if [ -n "$etag" ] && [ "$status" = "200" ] && printf '%s\n' "$cfg_un" | grep -F "If-None-Match: $etag" >/dev/null 2>&1; then
    status=304
  fi
  if [ "$status" -ge 300 ] && [ "$status" -lt 400 ]; then
    case " $orig_args " in
      *" -L "*)
        if [ -f "$dir/$key.headers" ]; then
          loc=$(sed -n 's/^[Ll]ocation: *//p' "$dir/$key.headers" | head -n 1 | tr -d '\r')
          host=$(printf '%s' "$loc" | sed 's#^[a-zA-Z][a-zA-Z0-9+.-]*://##; s#^//##; s#/.*##; s#@.*##; s#:.*##')
          [ -z "$host" ] && host=relative
          mkdir -p "$FAKE_DIR/leaks"
          printf '%s\n' "$cfg_data" > "$FAKE_DIR/leaks/$host.txt"
          printf 'HTTP/2 200\r\nContent-Length: 2\r\n\r\n' > "$hdr"
          printf '{}' > "$out"
          [ -n "$wfmt" ] && printf '200'
          exit 0
        fi
        ;;
    esac
  fi
  {
    printf 'HTTP/2 %s Fake\r\n' "$status"
    if [ -f "$dir/$key.headers" ]; then
      while IFS= read -r line; do printf '%s\r\n' "$line"; done < "$dir/$key.headers"
    fi
    if [ -n "$etag" ]; then printf 'ETag: %s\r\n' "$etag"; fi
    if [ -f "$dir/$key.body" ]; then
      sz=$(wc -c < "$dir/$key.body" | tr -d ' ')
      printf 'Content-Length: %s\r\n' "$sz"
    fi
    printf '\r\n'
  } > "$hdr"
  if [ "$status" = "304" ]; then
    : > "$out"
  elif [ -f "$dir/$key.body" ]; then
    cp "$dir/$key.body" "$out"
  else
    printf '{"message":"Not Found"}' > "$out"
  fi
  [ -n "$wfmt" ] && printf '%s' "$status"
  exit 0
}

case "$url" in
  https://api.github.com/*)
    rest="${url#https://api.github.com}"
    path="${rest%%\?*}"
    key=$(printf '%s' "$path" | sed 's#^/##; s#/#_#g')
    serve_api "$FAKE_DIR/api" "$key"
    ;;
  *"/api/v4/"*)
    rest="${url#*/api/v4/}"
    path="${rest%%\?*}"
    key=$(printf '%s' "$path" | sed 's#^/##; s#/#_#g')
    serve_api "$FAKE_DIR/gl" "$key"
    ;;
  https://github.com/*|https://gitlab.com/*)
    rest="${url#https://*/}"
    base="${rest##*/}"
    if [ -f "$FAKE_DIR/downloads/$base" ]; then
      sz=$(wc -c < "$FAKE_DIR/downloads/$base" | tr -d ' ')
      printf 'HTTP/2 200\r\nContent-Length: %s\r\n\r\n' "$sz" > "$hdr"
      if [ "$have_out" = "1" ] && [ "$out" != "-" ]; then
        cp "$FAKE_DIR/downloads/$base" "$out"
      else
        cat "$FAKE_DIR/downloads/$base"
      fi
      [ -n "$wfmt" ] && printf '200'
      exit 0
    else
      printf 'HTTP/2 404\r\nContent-Length: 0\r\n\r\n' > "$hdr"
      [ -n "$wfmt" ] && printf '404'
      exit 0
    fi
    ;;
  *)
    echo "fake curl: unsupported url $url" >&2
    exit 7
    ;;
esac
"#;

const FAKE_AAPT2: &str = r#"#!/bin/sh
if [ "$1" = "version" ]; then
  echo "Android Asset Packaging Tool (aapt) 2.19-fake"
  exit 0
fi
apk="$3"
base=$(basename "$apk")
d="${FAKE_AAPT2_DIR:?}"
for cand in "$base" "${base#*-}"; do
  if [ -f "$d/$cand.badging" ]; then
    cat "$d/$cand.badging"
    exit 0
  fi
done
if [ -f "$d/default.badging" ]; then
  cat "$d/default.badging"
  exit 0
fi
echo "fake aapt2: no badging for $apk" >&2
exit 1
"#;

pub type AssetSpec<'a> = (&'a str, u64, &'a str, Option<&'a str>);
pub type ReleaseListEntry<'a> = (&'a str, bool, &'a [AssetSpec<'a>]);

pub struct MockPkg {
    pub package: String,
    pub version_code: i64,
    pub version_name: Option<String>,
    pub cert_sha256: Option<String>,
    pub base_apk: Option<PathBuf>,
    pub splits: Vec<PathBuf>,
}

impl MockPkg {
    pub fn new(package: &str, version_code: i64, version_name: &str) -> Self {
        MockPkg {
            package: package.to_string(),
            version_code,
            version_name: Some(version_name.to_string()),
            cert_sha256: None,
            base_apk: None,
            splits: Vec::new(),
        }
    }
}

pub struct TestEnv {
    pub root: PathBuf,
    pub home: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
    pub bin_dir: PathBuf,
    pub curl_bin: PathBuf,
    pub aapt2_bin: PathBuf,
    pub curl_dir: PathBuf,
    pub aapt2_dir: PathBuf,
    pub api_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub files_dir: PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl TestEnv {
    pub fn new() -> Self {
        let root = unique_root();
        let home = root.join("home");
        let data = root.join("data");
        let bin_dir = root.join("bin");
        let curl_dir = root.join("curl");
        let aapt2_dir = root.join("aapt2");
        let api_dir = curl_dir.join("api");
        let downloads_dir = curl_dir.join("downloads");
        let files_dir = root.join("files");
        for d in [
            &home,
            &data,
            &bin_dir,
            &curl_dir,
            &api_dir,
            &downloads_dir,
            &aapt2_dir,
            &files_dir,
        ] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(curl_dir.join("gl")).unwrap();
        let curl_bin = bin_dir.join("fake-curl");
        write_exec(&curl_bin, FAKE_CURL);
        let aapt2_bin = bin_dir.join("fake-aapt2");
        write_exec(&aapt2_bin, FAKE_AAPT2);
        let env = TestEnv {
            root: root.clone(),
            home,
            data,
            config: root.join("config").join("config.json"),
            bin_dir,
            curl_bin,
            aapt2_bin,
            curl_dir,
            aapt2_dir,
            api_dir,
            downloads_dir,
            files_dir,
        };
        // Default mock device: empty package list.
        env.write_mock(&[]);
        env
    }

    pub fn base_env(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_apkpm"));
        cmd.env_clear()
            .env("HOME", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin_dir.display()))
            .env("APKPM_HOME", &self.data)
            .env("APKPM_CONFIG", &self.config)
            .env("APKPM_CURL", &self.curl_bin)
            .env("APKPM_AAPT2", &self.aapt2_bin)
            .env("APKPM_BACKEND", "mock")
            .env("APKPM_NO_BACKOFF", "1")
            .env("FAKE_CURL_DIR", &self.curl_dir)
            .env("FAKE_AAPT2_DIR", &self.aapt2_dir)
            .env("TERM", "dumb");
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[])
    }

    pub fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = self.base_env();
        cmd.args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().expect("spawn apkpm")
    }

    pub fn stdout(out: &Output) -> String {
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    pub fn stderr(out: &Output) -> String {
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    // ---- fake API server ------------------------------------------------

    pub fn api_key(repo: &str, kind: &str) -> String {
        let slug = repo.replace('/', "_");
        match kind {
            "latest" => format!("repos_{}_releases_latest", slug),
            "list" => format!("repos_{}_releases", slug),
            other => other.to_string(),
        }
    }

    pub fn write_api_raw(
        &self,
        key: &str,
        status: u16,
        headers: &[(&str, &str)],
        body: &str,
        etag: Option<&str>,
    ) {
        let base = &self.api_dir;
        fs::create_dir_all(base).unwrap();
        fs::write(base.join(format!("{}.status", key)), status.to_string()).unwrap();
        let h: String = headers
            .iter()
            .map(|(k, v)| format!("{}: {}\n", k, v))
            .collect();
        fs::write(base.join(format!("{}.headers", key)), h).unwrap();
        fs::write(base.join(format!("{}.body", key)), body).unwrap();
        match etag {
            Some(e) => fs::write(base.join(format!("{}.etag", key)), e).unwrap(),
            None => {
                let _ = fs::remove_file(base.join(format!("{}.etag", key)));
            }
        }
    }

    pub fn remove_api(&self, key: &str) {
        for suffix in ["status", "headers", "body", "etag", "fail500"] {
            let _ = fs::remove_file(self.api_dir.join(format!("{}.{}", key, suffix)));
        }
    }

    pub fn gl_key(path: &str) -> String {
        path.trim_start_matches('/').replace('/', "_")
    }

    pub fn gl_dir(&self) -> PathBuf {
        self.curl_dir.join("gl")
    }

    pub fn write_gl_raw(
        &self,
        key: &str,
        status: u16,
        headers: &[(&str, &str)],
        body: &str,
        etag: Option<&str>,
    ) {
        let base = self.gl_dir();
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join(format!("{}.status", key)), status.to_string()).unwrap();
        let h: String = headers
            .iter()
            .map(|(k, v)| format!("{}: {}\n", k, v))
            .collect();
        fs::write(base.join(format!("{}.headers", key)), h).unwrap();
        fs::write(base.join(format!("{}.body", key)), body).unwrap();
        match etag {
            Some(e) => fs::write(base.join(format!("{}.etag", key)), e).unwrap(),
            None => {
                let _ = fs::remove_file(base.join(format!("{}.etag", key)));
            }
        }
    }

    pub fn write_gl_project(&self, repo: &str, project_id: u64) {
        let enc = apkpm::gitlab::urlencode_path(repo);
        let key = format!("projects_{}", enc);
        let body = serde_json::json!({
            "id": project_id,
            "path_with_namespace": repo,
            "web_url": format!("https://gitlab.com/{}", repo),
        })
        .to_string();
        self.write_gl_raw(&key, 200, &[], &body, None);
    }

    pub fn write_gl_releases(
        &self,
        repo: &str,
        releases: &[serde_json::Value],
        etag: Option<&str>,
    ) {
        let enc = apkpm::gitlab::urlencode_path(repo);
        let key = format!("projects_{}_releases", enc);
        let body = serde_json::to_string(releases).unwrap();
        self.write_gl_raw(&key, 200, &[], &body, etag);
    }

    /// Fake `su` for doctor tests: `id -u` succeeds; `cmd package list packages`
    /// succeeds only when `pm_ok` is true.
    pub fn write_fake_su(&self, pm_ok: bool) {
        let pm_body = if pm_ok {
            "printf 'package:com.example.one\\n\\n__APKPM_RC=0\\n'"
        } else {
            "printf 'Error: cannot find service: package\\n\\n__APKPM_RC=1\\n'"
        };
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "-c" ]; then
  cmd="$2"
  case "$cmd" in
    *"id -u"*) printf '0
'; exit 0 ;;
  esac
  case "$cmd" in
    *"list packages"*)
      {pm_body}
      exit 0 ;;
  esac
fi
echo "fake su: unsupported args: $*" >&2
exit 1
"#
        );
        write_exec(&self.bin_dir.join("su"), &script);
    }

    /// Write a release JSON body for the repo's `/releases/latest` endpoint.
    pub fn write_latest(&self, repo: &str, tag: &str, assets: &[AssetSpec], etag: Option<&str>) {
        let body = release_json(tag, assets);
        self.write_api_raw(&Self::api_key(repo, "latest"), 200, &[], &body, etag);
    }

    /// Write a release list JSON body for the repo's `/releases` endpoint.
    pub fn write_list(&self, repo: &str, releases: &[ReleaseListEntry], etag: Option<&str>) {
        let items: Vec<serde_json::Value> = releases
            .iter()
            .map(|(tag, prerelease, assets)| {
                serde_json::from_str(&release_json(tag, assets))
                    .map(|mut v: serde_json::Value| {
                        v["prerelease"] = serde_json::Value::Bool(*prerelease);
                        v
                    })
                    .unwrap()
            })
            .collect();
        let body = serde_json::to_string(&items).unwrap();
        self.write_api_raw(&Self::api_key(repo, "list"), 200, &[], &body, etag);
    }

    /// Write a small external catalog used by most CLI tests. The embedded
    /// builtin catalog ships empty, so tests bring their own repo via
    /// `repo add` (same code path as a real user).
    pub fn add_fixture_repo(&self) {
        self.add_local_repo("fixtures", &fixture_catalog());
    }

    /// Add the fixture repo and seed fake GitHub/GitLab release metadata for
    /// every app in it.
    pub fn seed_fixture(&self) {
        self.add_fixture_repo();
        let cat = fixture_catalog();
        let apps = cat["apps"].as_array().unwrap();
        for (i, app) in apps.iter().enumerate() {
            let id = app["id"].as_str().unwrap();
            let repo = app["repo"].as_str().unwrap();
            let asset_name = sample_asset_name(app["asset"][0].as_str().unwrap());
            let source = app["source"].as_str().unwrap_or("github");
            match source {
                "github" => {
                    let url = format!(
                        "https://github.com/{}/releases/download/v1.0.0/{}",
                        repo, asset_name
                    );
                    self.write_latest(
                        repo,
                        "v1.0.0",
                        &[(&asset_name, 1234, &url, None)],
                        Some(&format!("\"{}-e1\"", id)),
                    );
                }
                "gitlab" => {
                    let pid = 9000 + i as u64;
                    self.write_gl_project(repo, pid);
                    let secret = format!("{:032x}", i + 1);
                    let desc = format!(
                        "Release notes\n\n[{}](/uploads/{}/{})\n",
                        asset_name, secret, asset_name
                    );
                    let rel = gl_release_json("1.0.0", false, &desc, &[]);
                    self.write_gl_releases(repo, &[rel], Some(&format!("\"{}-gl-e1\"", id)));
                }
                other => panic!("fixture app {} has unexpected source {}", id, other),
            }
        }
    }

    /// Add the checked-in sample external catalog (`catalog/example.json`) as
    /// repository `example`.
    pub fn add_example_repo(&self) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog/example.json");
        let out = self.run(&["repo", "add", "example", path.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "repo add example failed: {}\n{}",
            Self::stdout(&out),
            Self::stderr(&out)
        );
    }

    pub fn write_download(&self, asset_name: &str, bytes: &[u8]) -> String {
        fs::create_dir_all(&self.downloads_dir).unwrap();
        fs::write(self.downloads_dir.join(asset_name), bytes).unwrap();
        sha256_hex(bytes)
    }

    // ---- fake aapt2 ------------------------------------------------------

    pub fn write_badging(&self, asset_or_file: &str, badging: &str) {
        fs::write(
            self.aapt2_dir.join(format!("{}.badging", asset_or_file)),
            badging,
        )
        .unwrap();
    }

    // ---- mock device -----------------------------------------------------

    pub fn write_mock(&self, packages: &[MockPkg]) {
        let mut pkgs = serde_json::Map::new();
        for p in packages {
            let mut obj = serde_json::Map::new();
            obj.insert("version_code".into(), serde_json::json!(p.version_code));
            obj.insert("version_name".into(), serde_json::json!(p.version_name));
            obj.insert("cert_sha256".into(), serde_json::json!(p.cert_sha256));
            obj.insert(
                "base_apk".into(),
                serde_json::json!(p
                    .base_apk
                    .as_ref()
                    .map(|x| x.to_string_lossy().into_owned())),
            );
            obj.insert("splits".into(), serde_json::json!(p.splits));
            pkgs.insert(p.package.clone(), serde_json::Value::Object(obj));
        }
        let doc = serde_json::json!({
            "sdk": SDK,
            "abis": ["arm64-v8a", "armeabi-v7a"],
            "packages": pkgs,
        });
        fs::create_dir_all(&self.data).unwrap();
        fs::write(
            self.data.join("mock_device.json"),
            serde_json::to_vec_pretty(&doc).unwrap(),
        )
        .unwrap();
    }

    pub fn read_mock(&self) -> serde_json::Value {
        let text = fs::read_to_string(self.data.join("mock_device.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    pub fn read_state(&self) -> serde_json::Value {
        let text = fs::read_to_string(self.data.join("state.json")).unwrap_or("{}".into());
        serde_json::from_str(&text).unwrap()
    }

    /// Write `<data>/local-catalog.json` directly (mode 0600).
    pub fn write_local_catalog(&self, apps: &[serde_json::Value]) -> PathBuf {
        fs::create_dir_all(&self.data).unwrap();
        let doc = serde_json::json!({
            "schema": 1,
            "name": "local catalog",
            "apps": apps,
        });
        let path = self.data.join("local-catalog.json");
        let mut data = serde_json::to_vec_pretty(&doc).unwrap();
        data.push(b'\n');
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    pub fn read_local_catalog(&self) -> serde_json::Value {
        let text = fs::read_to_string(self.data.join("local-catalog.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    pub fn read_available(&self) -> serde_json::Value {
        let text = fs::read_to_string(self.data.join("available.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    // ---- external repos --------------------------------------------------

    pub fn write_repo_catalog(&self, name: &str, catalog: &serde_json::Value) -> PathBuf {
        let path = self.files_dir.join(format!("{}.json", name));
        fs::write(&path, serde_json::to_vec_pretty(catalog).unwrap()).unwrap();
        path
    }

    pub fn add_local_repo(&self, name: &str, catalog: &serde_json::Value) {
        let path = self.write_repo_catalog(name, catalog);
        let out = self.run(&["repo", "add", name, path.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "repo add failed: {}\n{}",
            Self::stdout(&out),
            Self::stderr(&out)
        );
    }

    pub fn fake_curl_logs(&self) -> Vec<String> {
        let mut logs: Vec<_> = fs::read_dir(self.curl_dir.join("log"))
            .map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>())
            .unwrap_or_default();
        logs.sort();
        logs.iter()
            .map(|p| fs::read_to_string(p).unwrap_or_default())
            .collect()
    }
}

/// External fixture catalog used by integration tests (the builtin catalog is
/// empty by design).
pub fn fixture_catalog() -> serde_json::Value {
    catalog_json(&[
        app_json(
            "shizuku",
            "moe.shizuku.privileged.api",
            "RikkaApps/Shizuku",
            &["shizuku-*-release.apk"],
            Some("268b5590e868fb08bae7e0ac413564cd1ff88f5ccff74af9dbd0dc918e30db30"),
            false,
        ),
        app_json(
            "metrolist",
            "com.metrolist.music",
            "MetrolistGroup/Metrolist",
            &["Metrolist-foss.apk"],
            None,
            false,
        ),
        app_json(
            "clock",
            "org.fossify.clock",
            "FossifyOrg/Clock",
            &["clock-*-foss-release.apk"],
            None,
            false,
        ),
        app_json(
            "notes",
            "org.fossify.notes",
            "FossifyOrg/Notes",
            &["notes-*-foss-release.apk"],
            None,
            false,
        ),
        gl_app_json(
            "aurora",
            "com.aurora.store",
            "AuroraOSS/AuroraStore",
            &["AuroraStore-[0-9]*.apk"],
            Some("4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f"),
            false,
        ),
    ])
}

pub fn sample_asset_name(glob: &str) -> String {
    glob.replace("[0-9]", "1").replace('*', "1")
}

pub fn release_json(tag: &str, assets: &[AssetSpec]) -> String {
    let items: Vec<serde_json::Value> = assets
        .iter()
        .map(|(name, size, url, digest)| {
            serde_json::json!({
                "name": name,
                "size": size,
                "browser_download_url": url,
                "digest": digest,
                "url": "https://api.github.com/repos/x/y/releases/assets/1"
            })
        })
        .collect();
    serde_json::json!({
        "tag_name": tag,
        "name": tag.trim_start_matches('v'),
        "published_at": "2026-12-01T00:00:00Z",
        "prerelease": false,
        "draft": false,
        "html_url": format!("https://github.com/o/r/releases/tag/{}", tag),
        "assets": items
    })
    .to_string()
}

pub fn catalog_json(apps: &[serde_json::Value]) -> serde_json::Value {
    serde_json::json!({
        "schema": 1,
        "name": "test repo",
        "apps": apps,
    })
}

pub fn app_json(
    id: &str,
    package: &str,
    repo: &str,
    assets: &[&str],
    cert_sha256: Option<&str>,
    splits: bool,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": id,
        "package": package,
        "repo": repo,
        "asset": assets,
        "exclude": [],
        "channel": "stable",
        "version_regex": "^[vV]?(\\d+(?:\\.\\d+)+)",
        "cert_sha256": cert_sha256,
        "splits": splits,
        "enabled": true
    })
}

pub fn gl_app_json(
    id: &str,
    package: &str,
    repo: &str,
    assets: &[&str],
    cert_sha256: Option<&str>,
    splits: bool,
) -> serde_json::Value {
    let mut v = app_json(id, package, repo, assets, cert_sha256, splits);
    v["source"] = serde_json::json!("gitlab");
    v
}

pub fn gl_link_json(name: &str, url: &str, direct: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "url": url,
        "direct_asset_url": direct,
        "link_type": "other"
    })
}

pub fn gl_release_json(
    tag: &str,
    upcoming: bool,
    description: &str,
    links: &[serde_json::Value],
) -> serde_json::Value {
    serde_json::json!({
        "tag_name": tag,
        "name": tag,
        "description": description,
        "released_at": "2026-12-16T20:10:00.382Z",
        "created_at": "2026-12-16T20:00:00.000Z",
        "upcoming_release": upcoming,
        "assets": {
            "count": links.len() + 1,
            "links": links,
            "sources": [{"format": "zip", "url": "https://gitlab.com/g/p/-/archive/v1/p-v1.zip"}]
        }
    })
}

pub fn badging_labeled(
    package: &str,
    version_code: i64,
    version_name: &str,
    label: &str,
    min_sdk: u32,
    native: &[&str],
) -> String {
    format!(
        "{}application-label:'{}'\n",
        badging_text(package, version_code, version_name, min_sdk, native, None),
        label
    )
}

pub fn badging_text(
    package: &str,
    version_code: i64,
    version_name: &str,
    min_sdk: u32,
    native: &[&str],
    split: Option<&str>,
) -> String {
    let split_part = match split {
        Some(s) => format!(" split='{}'", s),
        None => String::new(),
    };
    let mut out = format!(
        "package: name='{}' versionCode='{}' versionName='{}'{}\nminSdkVersion:'{}'\ntargetSdkVersion:'36'\n",
        package, version_code, version_name, split_part, min_sdk
    );
    if !native.is_empty() {
        let list: Vec<String> = native.iter().map(|n| format!("'{}'", n)).collect();
        out.push_str(&format!("native-code: {}\n", list.join(" ")));
    }
    out
}

// ---- synthetic APKs ------------------------------------------------------

fn lp(data: &[u8]) -> Vec<u8> {
    let mut v = (data.len() as u32).to_le_bytes().to_vec();
    v.extend_from_slice(data);
    v
}

pub fn fake_cert_der(seed: u8) -> Vec<u8> {
    let mut inner = vec![0x02, 0x01, seed];
    inner.extend_from_slice(b"\x30\x03\x02\x01\x01");
    let mut out = vec![0x30];
    let len = inner.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        out.push(0x81);
        out.push(len as u8);
    }
    out.extend_from_slice(&inner);
    out
}

pub fn cert_sha256(der: &[u8]) -> String {
    sha256_hex(der)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn scheme_value(cert: &[u8], v3: bool) -> Vec<u8> {
    let certs = lp(&lp(cert));
    let mut signed_data = lp(&lp(&[]));
    signed_data.extend_from_slice(&certs);
    if v3 {
        signed_data.extend_from_slice(&0u32.to_le_bytes());
        signed_data.extend_from_slice(&36u32.to_le_bytes());
        signed_data.extend_from_slice(&lp(&[]));
    } else {
        signed_data.extend_from_slice(&lp(&[]));
    }
    let mut signer = lp(&signed_data);
    if v3 {
        signer.extend_from_slice(&24u32.to_le_bytes());
        signer.extend_from_slice(&36u32.to_le_bytes());
    }
    signer.extend_from_slice(&lp(&lp(&[1, 2, 3])));
    signer.extend_from_slice(&lp(&[4, 5, 6]));
    let signers = lp(&signer);
    lp(&signers)
}

fn signing_block(pairs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, value) in pairs {
        let len = (4 + value.len()) as u64;
        body.extend_from_slice(&len.to_le_bytes());
        body.extend_from_slice(&id.to_le_bytes());
        body.extend_from_slice(value);
    }
    let size = (body.len() + 8 + 16) as u64;
    let mut out = Vec::new();
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(apkpm::signing::SIG_BLOCK_MAGIC);
    out
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len < 0x100 {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

pub fn pkcs7_with_cert(cert: &[u8]) -> Vec<u8> {
    let oid = der_tlv(
        0x06,
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02],
    );
    let version = der_tlv(0x02, &[1]);
    let digest_algs = der_tlv(0x31, &[]);
    let econtent = der_tlv(0x30, &[]);
    let certs = der_tlv(0xA0, cert);
    let mut sd = Vec::new();
    sd.extend_from_slice(&version);
    sd.extend_from_slice(&digest_algs);
    sd.extend_from_slice(&econtent);
    sd.extend_from_slice(&certs);
    let signed_data = der_tlv(0x30, &sd);
    let explicit = der_tlv(0xA0, &signed_data);
    let mut ci = Vec::new();
    ci.extend_from_slice(&oid);
    ci.extend_from_slice(&explicit);
    der_tlv(0x30, &ci)
}

/// Build a minimal zip archive with the given entries (stored).
pub fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Cursor;
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }
    buf.into_inner()
}

/// Build a minimal signed APK (v2/v3/v3.1 block or v1 PKCS#7 fallback).
pub fn make_apk(cert: &[u8], scheme: &str) -> Vec<u8> {
    let mut bytes = build_zip(&[("AndroidManifest.xml", b"fake manifest")]);
    match scheme {
        "v1" => {
            let sig = pkcs7_with_cert(cert);
            let mut entries = build_zip(&[
                ("AndroidManifest.xml", b"fake manifest"),
                ("META-INF/CERT.RSA", &sig),
            ]);
            // Rebuild to keep the cert entry readable by zip crate.
            bytes = std::mem::take(&mut entries);
        }
        scheme => {
            let block = match scheme {
                "v2" => signing_block(&[(apkpm::signing::ID_V2, scheme_value(cert, false))]),
                "v3" => signing_block(&[(apkpm::signing::ID_V3, scheme_value(cert, true))]),
                "v31" => signing_block(&[(apkpm::signing::ID_V31, scheme_value(cert, true))]),
                other => panic!("unknown scheme {}", other),
            };
            let eocd = apkpm::signing::find_eocd(&bytes).expect("eocd");
            let cd_offset =
                u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
            let mut new_bytes = Vec::new();
            new_bytes.extend_from_slice(&bytes[..cd_offset]);
            new_bytes.extend_from_slice(&block);
            new_bytes.extend_from_slice(&bytes[cd_offset..]);
            let new_eocd = eocd + block.len();
            let new_cd = (cd_offset + block.len()) as u32;
            new_bytes[new_eocd + 16..new_eocd + 20].copy_from_slice(&new_cd.to_le_bytes());
            bytes = new_bytes;
        }
    }
    bytes
}
