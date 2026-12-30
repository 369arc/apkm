//! GitHub Releases client (via `curl`), ETag caching, rate-limit errors and
//! retry/backoff handling.

use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use crate::catalog::{App, Channel};
use crate::context::Ctx;
use crate::http::{self, HttpResponse};
use crate::model::{AssetInfo, CachedRepo, Release};
use crate::util::{iso8601, now_unix};

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    #[serde(default)]
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

fn convert_release(g: GhRelease) -> (Release, bool) {
    let draft = g.draft;
    let rel = Release {
        tag_name: g.tag_name,
        name: g.name,
        published_at: g.published_at,
        prerelease: g.prerelease,
        html_url: g.html_url,
        assets: g
            .assets
            .into_iter()
            .map(|a| AssetInfo {
                name: a.name,
                size: if a.size > 0 { Some(a.size) } else { None },
                url: a.browser_download_url,
                digest: a.digest,
                api_url: a.url,
            })
            .collect(),
    };
    (rel, draft)
}

/// Parse a single GitHub release JSON object.
pub fn parse_release(body: &[u8]) -> Result<Release> {
    let g: GhRelease = serde_json::from_slice(body).context("invalid GitHub release JSON")?;
    if g.draft {
        bail!("GitHub returned a draft release");
    }
    Ok(convert_release(g).0)
}

/// Parse a GitHub release list JSON array, dropping drafts (order kept).
pub fn parse_release_list(body: &[u8]) -> Result<Vec<Release>> {
    let list: Vec<GhRelease> =
        serde_json::from_slice(body).context("invalid GitHub release list JSON")?;
    Ok(list
        .into_iter()
        .filter_map(|g| {
            let (rel, draft) = convert_release(g);
            if draft {
                None
            } else {
                Some(rel)
            }
        })
        .collect())
}

fn body_message(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    v.get("message")
        .and_then(|m| m.as_str())
        .map(|s| s.to_string())
}

/// Build a user-facing error for a non-success GitHub API response.
pub fn api_error(ctx: &Ctx, resp: &HttpResponse, what: &str) -> anyhow::Error {
    let status = resp.status;
    if status == 403 || status == 429 {
        let remaining = resp.header("x-ratelimit-remaining");
        let limited =
            remaining == Some("0") || resp.body_text().to_ascii_lowercase().contains("rate limit");
        if limited {
            let reset = resp
                .header("x-ratelimit-reset")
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
                "GitHub API rate limit exceeded while trying to {}; resets at {}; \
                 set GITHUB_TOKEN / GH_TOKEN or github_token in the config",
                what,
                when
            );
        }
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
            "GitHub API authentication failed (HTTP 401) while trying to {}: {}",
            what,
            msg
        ),
        404 => anyhow!(
            "GitHub API returned 404 Not Found while trying to {}: {}",
            what,
            msg
        ),
        _ => anyhow!(
            "GitHub API returned HTTP {} while trying to {}: {}",
            status,
            what,
            msg
        ),
    }
}

fn backoff_delay(ctx: &Ctx, attempt: usize) -> Duration {
    if ctx.env.no_backoff {
        Duration::from_millis(0)
    } else {
        Duration::from_millis(500 * attempt as u64)
    }
}

/// GET with up to 2 retries (3 attempts) on network errors and 5xx responses.
fn api_get_retry(ctx: &Ctx, path: &str, etag: Option<&str>) -> Result<HttpResponse> {
    const ATTEMPTS: usize = 3;
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=ATTEMPTS {
        match http::api_get(ctx, path, etag) {
            Ok(resp) if resp.status >= 500 && attempt < ATTEMPTS => {
                ctx.log(&format!(
                    "github: GET {} -> HTTP {} (attempt {}/{}), retrying",
                    path, resp.status, attempt, ATTEMPTS
                ));
                thread::sleep(backoff_delay(ctx, attempt));
            }
            Ok(resp) => return Ok(resp),
            Err(e) if attempt < ATTEMPTS => {
                ctx.log(&format!(
                    "github: GET {} failed (attempt {}/{}): {:#}, retrying",
                    path, attempt, ATTEMPTS, e
                ));
                last_err = Some(e);
                thread::sleep(backoff_delay(ctx, attempt));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("GitHub API request failed")))
}

pub enum RefreshOutcome {
    Updated { release: Release, cache: CachedRepo },
    NotModified { release: Release, cache: CachedRepo },
}

impl RefreshOutcome {
    pub fn not_modified(&self) -> bool {
        matches!(self, RefreshOutcome::NotModified { .. })
    }
    pub fn release(&self) -> &Release {
        match self {
            RefreshOutcome::Updated { release, .. } => release,
            RefreshOutcome::NotModified { release, .. } => release,
        }
    }
    pub fn cache(&self) -> &CachedRepo {
        match self {
            RefreshOutcome::Updated { cache, .. } => cache,
            RefreshOutcome::NotModified { cache, .. } => cache,
        }
    }
}

fn make_cache(repo: &str, source: &str, etag: Option<String>, release: Release) -> CachedRepo {
    CachedRepo {
        repo: repo.to_string(),
        source: source.to_string(),
        etag,
        fetched_at: now_unix(),
        project_id: None,
        release,
    }
}

fn pick_from_list(releases: Vec<Release>, channel: Channel) -> Option<Release> {
    releases.into_iter().find(|r| match channel {
        Channel::Stable => !r.prerelease,
        Channel::Prerelease => true,
    })
}

/// Fetch the latest stable (non-prerelease, non-draft) release of `repo`.
///
/// Uses `/releases/latest`; a 404 falls back to the releases list and picks
/// the first stable non-draft release (mirrors the catalog refresh path).
pub fn fetch_latest_release(ctx: &Ctx, repo: &str) -> Result<Release> {
    let path = format!("/repos/{}/releases/latest", repo);
    let resp = api_get_retry(ctx, &path, None)?;
    match resp.status {
        200 => {
            let release =
                parse_release(&resp.body).with_context(|| format!("parse release for {}", repo))?;
            ctx.log(&format!("github: {} latest -> {}", repo, release.tag_name));
            Ok(release)
        }
        404 => {
            let list_path = format!("/repos/{}/releases?per_page=20", repo);
            let lresp = api_get_retry(ctx, &list_path, None)?;
            match lresp.status {
                200 => {
                    let items = parse_release_list(&lresp.body)
                        .with_context(|| format!("parse release list for {}", repo))?;
                    pick_from_list(items, Channel::Stable).ok_or_else(|| {
                        anyhow!(
                            "no stable non-draft release found for {} (no matching release)",
                            repo
                        )
                    })
                }
                404 => Err(anyhow!(
                    "repository '{}' not found on GitHub (HTTP 404)",
                    repo
                )),
                _ => Err(api_error(
                    ctx,
                    &lresp,
                    &format!("list releases of {}", repo),
                )),
            }
        }
        _ => Err(api_error(
            ctx,
            &resp,
            &format!("fetch latest release of {}", repo),
        )),
    }
}

/// Fetch release data for `app`, honouring ETag/304 from `cached`.
pub fn fetch_release(ctx: &Ctx, app: &App, cached: Option<&CachedRepo>) -> Result<RefreshOutcome> {
    let repo = app.repo.as_str();
    let cached = cached.filter(|c| c.repo == repo);

    if app.channel == Channel::Stable {
        let latest_etag = cached
            .filter(|c| c.source == "latest")
            .and_then(|c| c.etag.as_deref());
        let latest_path = format!("/repos/{}/releases/latest", repo);
        let resp = api_get_retry(ctx, &latest_path, latest_etag)?;
        match resp.status {
            304 => {
                let c = cached.ok_or_else(|| {
                    anyhow!("GitHub returned 304 Not Modified but no cached release exists")
                })?;
                ctx.log(&format!("github: {} latest -> 304 not modified", repo));
                return Ok(RefreshOutcome::NotModified {
                    release: c.release.clone(),
                    cache: c.clone(),
                });
            }
            200 => {
                let release = parse_release(&resp.body)
                    .with_context(|| format!("parse release for {}", repo))?;
                let etag = resp.header("etag").map(|s| s.to_string());
                ctx.log(&format!(
                    "github: {} latest -> {} (updated)",
                    repo, release.tag_name
                ));
                return Ok(RefreshOutcome::Updated {
                    cache: make_cache(repo, "latest", etag, release.clone()),
                    release,
                });
            }
            404 => {
                // Fall through to the releases list (no "latest" release).
            }
            _ => {
                return Err(api_error(
                    ctx,
                    &resp,
                    &format!("fetch latest release of {}", repo),
                ))
            }
        }
    }

    // Releases list path (channel=prerelease or fallback after latest 404).
    let list_etag = cached
        .filter(|c| c.source == "list")
        .and_then(|c| c.etag.as_deref());
    let list_path = format!("/repos/{}/releases?per_page=20", repo);
    let resp = api_get_retry(ctx, &list_path, list_etag)?;
    match resp.status {
        304 => {
            let c = cached.ok_or_else(|| {
                anyhow!("GitHub returned 304 Not Modified but no cached release exists")
            })?;
            ctx.log(&format!(
                "github: {} releases list -> 304 not modified",
                repo
            ));
            Ok(RefreshOutcome::NotModified {
                release: c.release.clone(),
                cache: c.clone(),
            })
        }
        200 => {
            let items = parse_release_list(&resp.body)
                .with_context(|| format!("parse release list for {}", repo))?;
            let release = pick_from_list(items, app.channel).ok_or_else(|| {
                anyhow!(
                    "no suitable release found for {} (channel={:?}, no matching non-draft release)",
                    repo,
                    app.channel
                )
            })?;
            let etag = resp.header("etag").map(|s| s.to_string());
            ctx.log(&format!(
                "github: {} releases list -> {} (updated)",
                repo, release.tag_name
            ));
            Ok(RefreshOutcome::Updated {
                cache: make_cache(repo, "list", etag, release.clone()),
                release,
            })
        }
        404 => Err(anyhow!(
            "repository '{}' not found on GitHub (HTTP 404)",
            repo
        )),
        _ => Err(api_error(ctx, &resp, &format!("list releases of {}", repo))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestCheck {
    Verified,
    NoDigest,
    Unsupported(String),
}

/// Verify downloaded size and (when present) the `sha256:<hex>` release digest.
pub fn verify_asset_digest(
    asset_name: &str,
    expected_size: u64,
    expected_digest: Option<&str>,
    actual_sha256: &str,
    actual_size: u64,
) -> Result<DigestCheck> {
    if expected_size > 0 && actual_size != expected_size {
        bail!(
            "size mismatch for '{}': release metadata says {} bytes, downloaded {} bytes",
            asset_name,
            expected_size,
            actual_size
        );
    }
    match expected_digest.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(DigestCheck::NoDigest),
        Some(d) => {
            if let Some((alg, hexpart)) = d.split_once(':') {
                if alg.eq_ignore_ascii_case("sha256") {
                    let h = hexpart.to_ascii_lowercase();
                    if h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
                        bail!(
                            "malformed sha256 digest for '{}': '{}' (expected sha256:<64 hex>)",
                            asset_name,
                            d
                        );
                    }
                    if h == actual_sha256.to_ascii_lowercase() {
                        return Ok(DigestCheck::Verified);
                    }
                    bail!(
                        "digest mismatch for '{}': release metadata says {}, downloaded sha256 is {}",
                        asset_name,
                        d,
                        actual_sha256
                    );
                }
            }
            Ok(DigestCheck::Unsupported(d.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE_JSON: &str = r#"{
      "tag_name": "v14.2.1",
      "name": "Metrolist v14.2.1",
      "published_at": "2026-06-01T10:00:00Z",
      "prerelease": false,
      "draft": false,
      "html_url": "https://github.com/MetrolistGroup/Metrolist/releases/tag/v14.2.1",
      "assets": [
        {"name": "Metrolist-foss.apk", "size": 17000000,
         "browser_download_url": "https://github.com/MetrolistGroup/Metrolist/releases/download/v14.2.1/Metrolist-foss.apk",
         "digest": "sha256:abcd", "url": "https://api.github.com/repos/x/y/releases/assets/1"},
        {"name": "source.zip", "size": 100, "browser_download_url": "https://github.com/x/y/archive.zip"}
      ]
    }"#;

    #[test]
    fn parse_release_fields() {
        let r = parse_release(RELEASE_JSON.as_bytes()).unwrap();
        assert_eq!(r.tag_name, "v14.2.1");
        assert_eq!(r.name.as_deref(), Some("Metrolist v14.2.1"));
        assert!(!r.prerelease);
        assert_eq!(r.assets.len(), 2);
        assert_eq!(r.assets[0].name, "Metrolist-foss.apk");
        assert_eq!(r.assets[0].size, Some(17_000_000));
        assert_eq!(
            r.assets[0].url,
            "https://github.com/MetrolistGroup/Metrolist/releases/download/v14.2.1/Metrolist-foss.apk"
        );
        assert_eq!(r.assets[0].digest.as_deref(), Some("sha256:abcd"));
        assert_eq!(
            r.assets[0].api_url.as_deref(),
            Some("https://api.github.com/repos/x/y/releases/assets/1")
        );
        assert!(r.assets[1].digest.is_none());
    }

    #[test]
    fn draft_single_release_rejected() {
        let j = r#"{"tag_name":"v1","draft":true,"assets":[]}"#;
        assert!(parse_release(j.as_bytes()).is_err());
    }

    #[test]
    fn release_list_drops_drafts_and_picks_channel() {
        let j = r#"[
            {"tag_name":"v3-pre","prerelease":true,"draft":false,"assets":[]},
            {"tag_name":"v2","prerelease":false,"draft":false,"assets":[]},
            {"tag_name":"v1","prerelease":false,"draft":true,"assets":[]}
        ]"#;
        let list = parse_release_list(j.as_bytes()).unwrap();
        assert_eq!(list.len(), 2);
        let stable = pick_from_list(list.clone(), Channel::Stable).unwrap();
        assert_eq!(stable.tag_name, "v2");
        let pre = pick_from_list(list, Channel::Prerelease).unwrap();
        assert_eq!(pre.tag_name, "v3-pre");
        assert!(parse_release_list(b"not json").is_err());
    }

    #[test]
    fn rate_limit_error_message() {
        let base = std::env::temp_dir().join(format!(
            "apkm-gh-test-{}-{}",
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
        headers.insert("x-ratelimit-remaining".into(), "0".into());
        headers.insert("x-ratelimit-reset".into(), (now_unix() + 125).to_string());
        let resp = HttpResponse {
            status: 403,
            headers,
            body: br#"{"message":"API rate limit exceeded"}"#.to_vec(),
        };
        let msg = format!("{:#}", api_error(&ctx, &resp, "fetch"));
        assert!(msg.contains("rate limit exceeded"), "{msg}");
        assert!(msg.contains("resets at"), "{msg}");
        assert!(msg.contains("in 2m"), "{msg}");
        assert!(msg.contains("GITHUB_TOKEN"), "{msg}");

        let resp404 = HttpResponse {
            status: 404,
            headers: Default::default(),
            body: br#"{"message":"Not Found"}"#.to_vec(),
        };
        let msg = format!("{:#}", api_error(&ctx, &resp404, "fetch"));
        assert!(msg.contains("404"), "{msg}");
        assert!(msg.contains("Not Found"), "{msg}");
    }

    #[test]
    fn digest_verification_rules() {
        let sha = "a".repeat(64);
        assert_eq!(
            verify_asset_digest("x.apk", 10, None, &sha, 10).unwrap(),
            DigestCheck::NoDigest
        );
        assert_eq!(
            verify_asset_digest("x.apk", 10, Some(&format!("sha256:{}", sha)), &sha, 10).unwrap(),
            DigestCheck::Verified
        );
        let err = verify_asset_digest(
            "x.apk",
            10,
            Some(&format!("sha256:{}", "b".repeat(64))),
            &sha,
            10,
        )
        .unwrap_err();
        assert!(err.to_string().contains("digest mismatch"), "{err}");
        // Size mismatch without digest.
        let err = verify_asset_digest("x.apk", 11, None, &sha, 10).unwrap_err();
        assert!(err.to_string().contains("size mismatch"), "{err}");
        // Unsupported digest algorithm -> warning path, size still checked.
        assert!(matches!(
            verify_asset_digest("x.apk", 10, Some("md5:abcd"), &sha, 10).unwrap(),
            DigestCheck::Unsupported(_)
        ));
        // Case-insensitive sha256 prefix with valid uppercase hex -> Verified.
        let upper = format!("SHA256:{}", "A".repeat(64));
        assert_eq!(
            verify_asset_digest("x.apk", 10, Some(&upper), &sha, 10).unwrap(),
            DigestCheck::Verified
        );
        // Malformed sha256 digests are hard errors, never Unsupported.
        let bad63 = format!("sha256:{}", "a".repeat(63));
        let bad65 = format!("sha256:{}", "a".repeat(65));
        let bad_hex = format!("sha256:{}", "g".repeat(64));
        let bad_mixed = format!("sha256:{}", "a".repeat(63) + "z");
        for bad in ["sha256:zz", &bad63, &bad65, &bad_hex, &bad_mixed] {
            let err = verify_asset_digest("x.apk", 10, Some(bad), &sha, 10).unwrap_err();
            assert!(
                err.to_string().contains("malformed sha256 digest"),
                "{bad}: {err}"
            );
        }
        // Zero expected size is unknown, not an error.
        assert_eq!(
            verify_asset_digest("x.apk", 0, None, &sha, 12345).unwrap(),
            DigestCheck::NoDigest
        );
    }
}
