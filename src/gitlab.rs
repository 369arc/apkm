//! GitLab Releases provider (API v4) via the system `curl`.
//!
//! Flow:
//! 1. `GET {api}/projects/{urlencode(full_path)}` -> `id` (cached in the
//!    release cache as `project_id`, needed to resolve `/uploads/...` links).
//! 2. `GET {api}/projects/{enc}/releases?per_page=20` (ETag/304 supported).
//! 3. Release assets are normalized into [`crate::model::AssetInfo`]:
//!    * `assets.links[]` (name / direct_asset_url or url),
//!    * attachments referenced in the release `description` as
//!      `](/uploads/<secret>/<file>)`, rewritten to
//!      `https://{gitlab_host}/-/project/{project_id}/uploads/{secret}/{file}`,
//!    * `assets.sources` are ignored.
//!
//! Links win over description uploads; duplicates by URL or name are dropped.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::Deserialize;

use crate::catalog::{App, Channel};
use crate::context::Ctx;
use crate::github::RefreshOutcome;
use crate::http::{self, HttpResponse};
use crate::model::{AssetInfo, CachedRepo, Release};
use crate::util::{iso8601, now_unix};

#[derive(Debug, Deserialize)]
struct GlProject {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct GlLink {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    direct_asset_url: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct GlAssets {
    #[serde(default)]
    links: Vec<GlLink>,
}

#[derive(Debug, Deserialize)]
struct GlRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    upcoming_release: bool,
    #[serde(default)]
    assets: GlAssets,
}

/// Percent-encode a GitLab project path for `/projects/:id` (slashes become
/// `%2F`, nested groups are encoded as a single path segment).
pub fn urlencode_path(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn gl_headers(ctx: &Ctx) -> Vec<(String, String)> {
    let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
    if let Some(tok) = &ctx.gitlab_token {
        headers.push(("PRIVATE-TOKEN".to_string(), tok.clone()));
    }
    headers
}

fn gl_get(ctx: &Ctx, url: &str, etag: Option<&str>) -> Result<HttpResponse> {
    http::api_request(ctx, url, &gl_headers(ctx), etag)
}

/// GET with up to 2 retries (3 attempts) on network errors and 5xx responses.
fn gl_get_retry(ctx: &Ctx, url: &str, etag: Option<&str>) -> Result<HttpResponse> {
    const ATTEMPTS: usize = 3;
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=ATTEMPTS {
        match gl_get(ctx, url, etag) {
            Ok(resp) if resp.status >= 500 && attempt < ATTEMPTS => {
                ctx.log(&format!(
                    "gitlab: GET {} -> HTTP {} (attempt {}/{}), retrying",
                    redact_url(url),
                    resp.status,
                    attempt,
                    ATTEMPTS
                ));
                if !ctx.env.no_backoff {
                    thread::sleep(Duration::from_millis(500 * attempt as u64));
                }
            }
            Ok(resp) => return Ok(resp),
            Err(e) if attempt < ATTEMPTS => {
                ctx.log(&format!(
                    "gitlab: GET {} failed (attempt {}/{}): {:#}, retrying",
                    redact_url(url),
                    attempt,
                    ATTEMPTS,
                    e
                ));
                last_err = Some(e);
                if !ctx.env.no_backoff {
                    thread::sleep(Duration::from_millis(500 * attempt as u64));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("GitLab API request failed")))
}

/// URLs only contain project paths (already public in the catalog), never
/// tokens; kept short for log lines.
fn redact_url(url: &str) -> String {
    let clean: String = url
        .chars()
        .filter(|c| !c.is_control() && *c != ' ')
        .collect();
    clean.chars().take(160).collect()
}

fn body_message(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    for key in ["message", "error", "error_description"] {
        if let Some(val) = v.get(key) {
            if let Some(s) = val.as_str() {
                return Some(s.to_string());
            }
            if !val.is_null() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// User-facing error for a non-success GitLab API response.
pub fn gl_error(ctx: &Ctx, resp: &HttpResponse, what: &str) -> anyhow::Error {
    let status = resp.status;
    let rate_limited = status == 429
        || ((status == 403)
            && (resp.header("ratelimit-remaining") == Some("0")
                || resp.body_text().to_ascii_lowercase().contains("rate limit")));
    if rate_limited {
        let reset = resp
            .header("ratelimit-reset")
            .and_then(|s| s.parse::<i64>().ok());
        let when = match reset {
            Some(r) => {
                let delta = r - now_unix();
                if delta > 0 {
                    format!("{} (in {}m {}s)", iso8601(r), delta / 60, delta % 60)
                } else {
                    iso8601(r)
                }
            }
            None => "unknown time".to_string(),
        };
        return anyhow!(
            "GitLab API rate limit exceeded while trying to {}; resets at {}; \
             set GITLAB_TOKEN or gitlab_token in the config",
            what,
            when
        );
    }
    let msg = body_message(&resp.body)
        .map(|m| ctx.redact(&m))
        .unwrap_or_else(|| {
            ctx.redact(
                &String::from_utf8_lossy(&resp.body)
                    .trim()
                    .chars()
                    .take(200)
                    .collect::<String>(),
            )
        });
    match status {
        401 => anyhow!(
            "GitLab API authentication failed (HTTP 401) while trying to {}: {}",
            what,
            msg
        ),
        404 => anyhow!(
            "GitLab API returned 404 Not Found while trying to {}: {}",
            what,
            msg
        ),
        _ => anyhow!(
            "GitLab API returned HTTP {} while trying to {}: {}",
            status,
            what,
            msg
        ),
    }
}

/// Parse a GitLab project JSON object and return its numeric id.
pub fn parse_project_id(body: &[u8]) -> Result<u64> {
    let p: GlProject = serde_json::from_slice(body).context("invalid GitLab project JSON")?;
    Ok(p.id)
}

fn parse_releases(body: &[u8]) -> Result<Vec<GlRelease>> {
    let list: Vec<GlRelease> =
        serde_json::from_slice(body).context("invalid GitLab release list JSON")?;
    Ok(list)
}

fn uploads_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\[([^\]]*)\]\(([^)\s]*uploads/([0-9a-fA-F]{32})/([^)\s?#]+))\)").unwrap()
    })
}

fn basename_from_url(url: &str) -> String {
    let no_frag = url.split(['?', '#']).next().unwrap_or(url);
    let base = no_frag.rsplit('/').next().unwrap_or("").trim();
    if base.is_empty() {
        "asset".to_string()
    } else {
        base.to_string()
    }
}

/// Extract `/uploads/<secret>/<file>` attachments from a release description
/// and rewrite them to the working absolute project upload URL.
fn extract_uploads(description: &str, host: &str, project_id: u64) -> Vec<AssetInfo> {
    let mut out = Vec::new();
    for caps in uploads_regex().captures_iter(description) {
        let label = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        let secret = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        let file = caps.get(4).map(|m| m.as_str()).unwrap_or("");
        if secret.is_empty() || file.is_empty() {
            continue;
        }
        let name = basename_from_url(file);
        let name = if name == "asset" && !label.is_empty() {
            label.to_string()
        } else {
            name
        };
        let url = format!(
            "https://{}/-/project/{}/uploads/{}/{}",
            host, project_id, secret, file
        );
        out.push(AssetInfo {
            name,
            size: None,
            url,
            digest: None,
            api_url: None,
        });
    }
    out
}

/// Normalize a GitLab release's assets (links first, then description uploads).
fn resolve_assets(raw: &GlRelease, host: &str, project_id: u64) -> Vec<AssetInfo> {
    let mut out: Vec<AssetInfo> = Vec::new();
    let mut seen_urls: BTreeSet<String> = BTreeSet::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    for link in &raw.assets.links {
        let url = link
            .direct_asset_url
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| link.url.clone().filter(|s| !s.trim().is_empty()));
        let Some(url) = url else { continue };
        let url = url.trim().to_string();
        let name = link
            .name
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| basename_from_url(&url));
        if seen_urls.contains(&url) || seen_names.contains(&name) {
            continue;
        }
        seen_urls.insert(url.clone());
        seen_names.insert(name.clone());
        out.push(AssetInfo {
            name,
            size: None,
            url,
            digest: None,
            api_url: None,
        });
    }
    if let Some(desc) = &raw.description {
        for a in extract_uploads(desc, host, project_id) {
            if seen_urls.contains(&a.url) || seen_names.contains(&a.name) {
                continue;
            }
            seen_urls.insert(a.url.clone());
            seen_names.insert(a.name.clone());
            out.push(a);
        }
    }
    out
}

fn fetch_project_id(ctx: &Ctx, repo: &str, enc: &str, api: &str) -> Result<u64> {
    let url = format!("{}/projects/{}", api, enc);
    let resp = gl_get_retry(ctx, &url, None)?;
    match resp.status {
        200 => {
            parse_project_id(&resp.body).with_context(|| format!("parse GitLab project '{}'", repo))
        }
        404 => bail!("GitLab project '{}' not found (HTTP 404)", repo),
        _ => Err(gl_error(ctx, &resp, &format!("fetch project {}", repo))),
    }
}

/// Fetch the newest matching release for a GitLab-backed catalog app,
/// honouring ETag/304 from `cached`.
pub fn fetch_release(ctx: &Ctx, app: &App, cached: Option<&CachedRepo>) -> Result<RefreshOutcome> {
    let host = ctx.gitlab_host();
    let repo = app.repo.as_str();
    let cache_key = format!("gitlab:{}", repo);
    let cached = cached.filter(|c| c.repo == cache_key);
    let enc = urlencode_path(repo);
    let api = ctx.gitlab_api_base();

    // Resolve the project id once (cached in the release cache); needed to
    // rewrite `/uploads/...` attachments into working download URLs.
    let known_project_id = cached.and_then(|c| c.project_id);
    let fresh_project_id = if known_project_id.is_none() {
        Some(fetch_project_id(ctx, repo, &enc, &api)?)
    } else {
        None
    };

    let list_url = format!("{}/projects/{}/releases?per_page=20", api, enc);
    let list_etag = cached
        .filter(|c| c.source == "list" && c.project_id.is_some())
        .and_then(|c| c.etag.as_deref());
    let resp = gl_get_retry(ctx, &list_url, list_etag)?;
    match resp.status {
        304 => {
            let c = cached.ok_or_else(|| {
                anyhow!("GitLab returned 304 Not Modified but no cached release exists")
            })?;
            ctx.log(&format!("gitlab: {} releases -> 304 not modified", repo));
            Ok(RefreshOutcome::NotModified {
                release: c.release.clone(),
                cache: c.clone(),
            })
        }
        200 => {
            let project_id = known_project_id
                .or(fresh_project_id)
                .ok_or_else(|| anyhow!("internal error: missing GitLab project id"))?;
            let raw_list = parse_releases(&resp.body)
                .with_context(|| format!("parse GitLab releases for {}", repo))?;
            let raw = raw_list
                .into_iter()
                .find(|r| match app.channel {
                    Channel::Stable => !r.upcoming_release,
                    Channel::Prerelease => true,
                })
                .ok_or_else(|| {
                    anyhow!(
                        "no suitable release found for GitLab project '{}' (channel={:?})",
                        repo,
                        app.channel
                    )
                })?;
            let tag = raw.tag_name.clone();
            let assets = resolve_assets(&raw, &host, project_id);
            let release = Release {
                tag_name: tag.clone(),
                name: raw.name.clone(),
                published_at: raw.released_at.clone().or_else(|| raw.created_at.clone()),
                prerelease: raw.upcoming_release,
                html_url: Some(format!("https://{}/{}/-/releases/{}", host, repo, tag)),
                assets,
            };
            let etag = resp.header("etag").map(|s| s.to_string());
            ctx.log(&format!(
                "gitlab: {} releases -> {} (updated, project_id {})",
                repo, release.tag_name, project_id
            ));
            let cache = CachedRepo {
                repo: cache_key,
                source: "list".to_string(),
                etag,
                fetched_at: now_unix(),
                project_id: Some(project_id),
                release: release.clone(),
            };
            Ok(RefreshOutcome::Updated { release, cache })
        }
        404 => Err(anyhow!("GitLab project '{}' not found (HTTP 404)", repo)),
        _ => Err(gl_error(ctx, &resp, &format!("list releases of {}", repo))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_release(json: &str) -> GlRelease {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn urlencode_nested_groups() {
        assert_eq!(
            urlencode_path("AuroraOSS/AuroraStore"),
            "AuroraOSS%2FAuroraStore"
        );
        assert_eq!(
            urlencode_path("group/sub/project.name"),
            "group%2Fsub%2Fproject.name"
        );
        assert_eq!(urlencode_path("a b"), "a%20b");
    }

    #[test]
    fn project_and_release_parsing() {
        assert_eq!(
            parse_project_id(br#"{"id":6922885,"path_with_namespace":"AuroraOSS/AuroraStore"}"#)
                .unwrap(),
            6922885
        );
        assert!(parse_project_id(b"not json").is_err());
        let list = parse_releases(
            br#"[
              {"tag_name":"4.8.6","name":"4.8.6","upcoming_release":false,"assets":{"links":[]}},
              {"tag_name":"4.9.0-rc1","name":"4.9.0-rc1","upcoming_release":true,"assets":{"links":[]}}
            ]"#,
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert!(!list[0].upcoming_release);
        assert!(list[1].upcoming_release);
    }

    #[test]
    fn uploads_from_description_rewritten_to_project_url() {
        let desc = "Changelog\n\n[AuroraStore-4.8.6.apk](/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk)\n\n[AuroraStore-hw-4.8.6.apk](/uploads/06a9c43e6c4c33e6d2e190a398af2b7c/AuroraStore-hw-4.8.6.apk)\n";
        let assets = extract_uploads(desc, "gitlab.com", 6922885);
        assert_eq!(assets.len(), 2);
        assert_eq!(assets[0].name, "AuroraStore-4.8.6.apk");
        assert_eq!(
            assets[0].url,
            "https://gitlab.com/-/project/6922885/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk"
        );
        assert_eq!(assets[0].size, None);
        assert_eq!(assets[0].digest, None);
        assert_eq!(assets[1].name, "AuroraStore-hw-4.8.6.apk");
        // Non-upload links in the description are ignored.
        let desc2 = "[site](https://example.com/page) [file](/uploads/notasecret/x.apk)";
        assert!(extract_uploads(desc2, "gitlab.com", 1).is_empty());
    }

    #[test]
    fn links_priority_dedupe_and_sources_ignored() {
        let raw = raw_release(
            r#"{
              "tag_name": "v1.0",
              "description": "[dup.apk](/uploads/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/dup.apk)\n[only-upload.apk](/uploads/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/only-upload.apk)",
              "assets": {
                "links": [
                  {"name": "dup.apk", "url": "https://gitlab.com/g/p/-/releases/v1.0/downloads/dup.apk", "direct_asset_url": "https://gitlab.com/g/p/-/releases/v1.0/downloads/dup-direct.apk"},
                  {"name": "tool.bin", "url": "https://gitlab.com/g/p/-/releases/v1.0/downloads/tool.bin"},
                  {"name": "tool.bin", "url": "https://gitlab.com/g/p/-/releases/v1.0/downloads/tool2.bin"},
                  {"url": "https://gitlab.com/g/p/-/releases/v1.0/downloads/from-url.apk"}
                ],
                "sources": [
                  {"format": "zip", "url": "https://gitlab.com/g/p/-/archive/v1.0/p-v1.0.zip"}
                ]
              }
            }"#,
        );
        let assets = resolve_assets(&raw, "gitlab.com", 42);
        let names: Vec<&str> = assets.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["dup.apk", "tool.bin", "from-url.apk", "only-upload.apk"]
        );
        // direct_asset_url preferred over url for links.
        assert_eq!(
            assets[0].url,
            "https://gitlab.com/g/p/-/releases/v1.0/downloads/dup-direct.apk"
        );
        // Sources (zip/tar archives) are ignored.
        assert!(!assets.iter().any(|a| a.url.ends_with(".zip")));
        // Description duplicate was dropped; only the unique upload was added with project URL.
        assert_eq!(
            assets[3].url,
            "https://gitlab.com/-/project/42/uploads/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/only-upload.apk"
        );
        // External-host link is kept as-is (download step rejects it with a clear error).
        let raw_ext = raw_release(
            r#"{"tag_name":"v1","assets":{"links":[{"name":"evil.apk","url":"https://evil.example/evil.apk"}]}}"#,
        );
        let ext = resolve_assets(&raw_ext, "gitlab.com", 1);
        assert_eq!(ext[0].url, "https://evil.example/evil.apk");
    }

    #[test]
    fn gl_error_messages() {
        let base = std::env::temp_dir().join(format!(
            "apkpm-gl-err-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui);
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("ratelimit-remaining".into(), "0".into());
        headers.insert("ratelimit-reset".into(), (now_unix() + 65).to_string());
        let resp = HttpResponse {
            status: 429,
            headers,
            body: br#"{"message":"Too many requests"}"#.to_vec(),
        };
        let msg = format!("{:#}", gl_error(&ctx, &resp, "list releases"));
        assert!(msg.contains("GitLab API rate limit exceeded"), "{msg}");
        assert!(msg.contains("GITLAB_TOKEN"), "{msg}");
        let resp404 = HttpResponse {
            status: 404,
            headers: Default::default(),
            body: br#"{"message":"404 Project Not Found"}"#.to_vec(),
        };
        let msg = format!("{:#}", gl_error(&ctx, &resp404, "list releases"));
        assert!(msg.contains("404"), "{msg}");
        assert!(msg.contains("404 Project Not Found"), "{msg}");
    }
}
