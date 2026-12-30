//! HTTP(S) via the system `curl` binary (subprocess, argv list, no shell).
//!
//! - API requests use `curl -K -` so headers (including optional provider
//!   tokens) travel over stdin and never appear in argv or logs.
//! - Downloads stream the body to stdout (`-o -`), are read in 64 KiB chunks,
//!   hashed with SHA-256 on the fly and written to a temp file.
//! - Any download error closes the progress UI cleanly (final line + state
//!   reset) before returning `Err`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::context::Ctx;
use crate::proc::{self, RunOpts};
use crate::ui::Ui;
use crate::util::{hex_string, random_hex};

pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

const API_TIMEOUT_SECS: u64 = 20;
const DOWNLOAD_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Default)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// One HTTP response block from a curl `--dump-header` dump.
#[derive(Debug, Clone, Default)]
pub struct HeaderBlock {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
}

/// Parse all response header blocks from a curl `--dump-header` file in order.
/// Redirect chains produce one block per hop; all informational 1xx blocks
/// (`100 Continue`, `102 Processing`, `103 Early Hints`, ...) are skipped.
pub fn parse_header_chain(text: &str) -> Vec<HeaderBlock> {
    let mut raw_blocks: Vec<Vec<&str>> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            if !cur.is_empty() {
                raw_blocks.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(line);
        }
    }
    if !cur.is_empty() {
        raw_blocks.push(cur);
    }
    let mut out = Vec::new();
    for block in raw_blocks {
        let Some(first) = block.first() else { continue };
        if !first.to_ascii_uppercase().starts_with("HTTP/") {
            continue;
        }
        let mut parts = first.split_whitespace();
        let _proto = parts.next();
        let code = parts
            .next()
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        if (100..200).contains(&code) {
            continue;
        }
        let mut headers = BTreeMap::new();
        for line in block.iter().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                headers
                    .entry(key)
                    .and_modify(|e: &mut String| {
                        e.push_str(", ");
                        e.push_str(&val);
                    })
                    .or_insert(val);
            }
        }
        out.push(HeaderBlock {
            status: code,
            headers,
        });
    }
    out
}

/// Parse a curl `--dump-header` file. Returns the status code and the headers
/// of the last response block (last-wins; intermediate redirect blocks and all
/// informational 1xx blocks are skipped).
pub fn parse_header_blocks(text: &str) -> (u16, BTreeMap<String, String>) {
    match parse_header_chain(text).into_iter().last() {
        Some(b) => (b.status, b.headers),
        None => (0, BTreeMap::new()),
    }
}

/// Escape a value for a curl config file (`header = "..."`).
pub fn curl_config_quote(value: &str) -> String {
    let clean: String = value
        .chars()
        .filter(|c| *c != '\r' && *c != '\n' && *c != '\0')
        .collect();
    let mut out = String::with_capacity(clean.len() + 2);
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Case-insensitive URL scheme (lowercase), `None` when the string has no
/// valid `scheme://` prefix.
pub fn url_scheme(url: &str) -> Option<String> {
    let idx = url.find("://")?;
    let scheme = &url[..idx];
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// Raw authority part of a URL (everything between `scheme://` and the first
/// `/`, `?` or `#`).
fn url_authority(url: &str) -> Option<&str> {
    let scheme = url_scheme(url)?;
    let after = &url[scheme.len() + 3..];
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    Some(&after[..end])
}

fn build_curl_config(headers: &[(String, String)], etag: Option<&str>) -> String {
    let mut lines = vec![format!(
        "header = \"User-Agent: apkm/{}\"",
        curl_config_quote(CRATE_VERSION)
    )];
    for (k, v) in headers {
        lines.push(format!(
            "header = \"{}: {}\"",
            curl_config_quote(k),
            curl_config_quote(v)
        ));
    }
    if let Some(et) = etag {
        lines.push(format!(
            "header = \"If-None-Match: {}\"",
            curl_config_quote(et)
        ));
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

/// GET an API URL with the given headers passed via curl stdin config.
/// Only `https` is allowed, except plain `http` for loopback test servers.
pub fn api_request(
    ctx: &Ctx,
    url: &str,
    headers: &[(String, String)],
    etag: Option<&str>,
) -> Result<HttpResponse> {
    let scheme =
        url_scheme(url).ok_or_else(|| anyhow!("invalid API URL '{}' (missing scheme)", url))?;
    let proto: Vec<String> = if scheme == "https" {
        // Defense in depth: even if a redirect were ever followed it may not
        // downgrade https to http. `-L` is deliberately NOT passed: API
        // requests carry credentials and must never be re-sent to another
        // authority.
        vec![
            "--proto".into(),
            "=https".into(),
            "--proto-redir".into(),
            "=https".into(),
        ]
    } else if scheme == "http" {
        let authority = url_authority(url).unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = host.split(':').next().unwrap_or(host);
        if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            bail!(
                "refusing plain http API URL '{}' (only loopback test servers may use http)",
                url
            );
        }
        vec!["--proto".into(), "=http,https".into()]
    } else {
        bail!("unsupported API URL scheme '{}' in '{}'", scheme, url);
    };

    let mut argv: Vec<String> = vec![ctx.env.curl_bin.clone()];
    argv.extend(
        [
            "-sS",
            "--connect-timeout",
            &API_TIMEOUT_SECS.to_string(),
            "--max-time",
            &API_TIMEOUT_SECS.to_string(),
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    argv.extend(proto);
    let tmp_dir = ctx
        .env
        .cache_tmp_dir()
        .join(format!("api-{}", random_hex(6)));
    fs::create_dir_all(&tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let hdr_path = tmp_dir.join("headers.txt");
    let body_path = tmp_dir.join("body.bin");
    argv.push("-D".into());
    argv.push(hdr_path.to_string_lossy().into_owned());
    argv.push("-o".into());
    argv.push(body_path.to_string_lossy().into_owned());
    argv.push("-w".into());
    argv.push("%{http_code}".into());
    argv.push("-K".into());
    argv.push("-".into());
    argv.push("--url".into());
    argv.push(url.to_string());

    let config = build_curl_config(headers, etag);
    let opts = RunOpts::new()
        .stdin(Some(config.into_bytes()))
        .timeout(Duration::from_secs(API_TIMEOUT_SECS + 15));
    let out = proc::run_simple(&argv, &opts);
    let result = (|| -> Result<HttpResponse> {
        let out = out?;
        if out.timed_out {
            bail!("API request timed out after {}s", API_TIMEOUT_SECS);
        }
        if !out.success {
            bail!(
                "curl failed (exit {:?}): {}",
                out.code,
                ctx.redact(out.stderr_lossy().trim())
            );
        }
        let code_s = out.stdout_lossy().trim().to_string();
        let mut status: u16 = code_s.parse().unwrap_or(0);
        let hdr_text = fs::read_to_string(&hdr_path).unwrap_or_default();
        let (hdr_status, headers) = parse_header_blocks(&hdr_text);
        if status == 0 {
            status = hdr_status;
        }
        let body = fs::read(&body_path).unwrap_or_default();
        let resp = HttpResponse {
            status,
            headers,
            body,
        };
        if (300..400).contains(&resp.status) && resp.status != 304 {
            // Never follow redirects on authenticated API requests: report
            // only the status and the target host (never the full Location,
            // which may contain a signed query or token).
            let loc = resp.header("location").unwrap_or("");
            let host = location_host(loc).unwrap_or_else(|| url_host_only(url));
            bail!(
                "API request was redirected (HTTP {}) to host '{}'; redirects are not followed for API requests",
                resp.status,
                host
            );
        }
        Ok(resp)
    })();
    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

/// Host part of a `Location` header value (absolute or protocol-relative URL),
/// stripping any userinfo, port, path and query. `None` for relative locations.
fn location_host(loc: &str) -> Option<String> {
    // `parse_header_chain` joins repeated headers with ", ". When several
    // Location headers are present, inspect only the first value.
    let loc = loc.trim();
    let first = if loc.is_empty() {
        ""
    } else {
        loc.split(", ").next().unwrap_or(loc).trim()
    };
    if first.is_empty() || first.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let loc = first;
    let rest = if let Some(scheme) = url_scheme(loc) {
        &loc[scheme.len() + 3..]
    } else {
        loc.strip_prefix("//")?
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = hostport.split(':').next().unwrap_or(hostport);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn url_host_only(url: &str) -> String {
    let authority = url_authority(url).unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = hostport.split(':').next().unwrap_or(hostport);
    if host.is_empty() {
        "unknown".to_string()
    } else {
        host.to_string()
    }
}

/// GET a GitHub API path (e.g. `/repos/owner/name/releases/latest`).
/// Network/transport failures return `Err`; HTTP error statuses are returned
/// in `Ok(HttpResponse)` so callers can inspect headers and body.
pub fn api_get(ctx: &Ctx, path: &str, etag: Option<&str>) -> Result<HttpResponse> {
    if !path.starts_with('/') {
        bail!("API path must start with '/'");
    }
    let url = format!("{}{}", ctx.env.api_base, path);
    let mut headers = vec![
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
        ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
    ];
    if let Some(tok) = &ctx.token {
        headers.push(("Authorization".to_string(), format!("Bearer {}", tok)));
    }
    api_request(ctx, &url, &headers, etag)
}

/// Validate a download URL against the provider's host: https only, exact host
/// match (case-insensitive), no userinfo, only default port 443.
pub fn validate_download_url_for(url: &str, allowed_host: &str, label: &str) -> Result<()> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("download URL contains whitespace or control characters");
    }
    let scheme =
        url_scheme(url).ok_or_else(|| anyhow!("refusing download URL without scheme '{}'", url))?;
    if scheme != "https" {
        bail!("refusing non-https download URL '{}'", url);
    }
    let authority = url_authority(url).unwrap_or("");
    if authority.is_empty() {
        bail!("download URL has no host: '{}'", url);
    }
    if authority.contains('@') {
        bail!("download URL must not contain userinfo");
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if !host.eq_ignore_ascii_case(allowed_host) {
        bail!(
            "refusing to download from non-{} host '{}' (expected '{}')",
            label,
            host,
            allowed_host
        );
    }
    if let Some(p) = port {
        if p != "443" {
            bail!("refusing non-standard port '{}' on download URL", p);
        }
    }
    Ok(())
}

/// Validate a GitHub release asset URL (`https://github.com/...`).
pub fn validate_download_url(url: &str) -> Result<()> {
    validate_download_url_for(url, "github.com", "GitHub")
}

/// Exact hosts a GitHub asset download may be redirected to.
///
/// Empirically (2026-12-28) `https://github.com/<owner>/<repo>/releases/download/...`
/// answers `302` with `Location: https://release-assets.githubusercontent.com/...`
/// (one hop to that host). `objects.githubusercontent.com` is kept as the
/// historical GitHub asset CDN host. No wildcards are allowed.
pub const GITHUB_REDIRECT_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Which hosts a download may use. The starting URL must match `start_host`
/// exactly (CDN URLs in release metadata are rejected); each redirect hop must
/// match the exact `redirect_hosts` allowlist.
#[derive(Debug, Clone)]
pub struct DownloadPolicy {
    pub start_host: String,
    pub redirect_hosts: Vec<String>,
    pub label: &'static str,
}

impl DownloadPolicy {
    pub fn github() -> Self {
        DownloadPolicy {
            start_host: "github.com".to_string(),
            redirect_hosts: GITHUB_REDIRECT_HOSTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            label: "GitHub",
        }
    }
    /// GitLab uploads/downloads are served directly from the GitLab host
    /// (empirically the Aurora Store upload URL answers `200` without a
    /// redirect), so only `{gitlab_host}` is allowed.
    pub fn gitlab(host: &str) -> Self {
        DownloadPolicy {
            start_host: host.to_string(),
            redirect_hosts: vec![host.to_string()],
            label: "GitLab",
        }
    }
}

/// Validate one redirect hop target against the exact host allowlist.
fn validate_download_redirect(url: &str, policy: &DownloadPolicy) -> Result<()> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("download redirect URL contains whitespace or control characters");
    }
    let scheme = url_scheme(url).ok_or_else(|| anyhow!("download redirect without scheme"))?;
    let authority = url_authority(url).unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = hostport.split(':').next().unwrap_or(hostport);
    if scheme != "https" {
        bail!(
            "refusing non-https download redirect to host '{}'",
            if host.is_empty() { "unknown" } else { host }
        );
    }
    if authority.contains('@') {
        bail!(
            "refusing download redirect with userinfo (host '{}')",
            if host.is_empty() { "unknown" } else { host }
        );
    }
    if host.is_empty() {
        bail!("download redirect has no host");
    }
    if authority.matches(':').count() > 1 {
        bail!(
            "refusing download redirect with malformed authority (host '{}')",
            host
        );
    }
    if let Some((_, port)) = authority.split_once(':') {
        if port != "443" {
            bail!(
                "refusing non-standard port '{}' on download redirect to host '{}'",
                port,
                host
            );
        }
    }
    if !policy
        .redirect_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(host))
    {
        bail!(
            "refusing download redirect to disallowed host '{}' (allowed: {})",
            host,
            policy.redirect_hosts.join(", ")
        );
    }
    Ok(())
}

/// Resolve a `Location` header value against the current URL. Relative and
/// protocol-relative values are resolved against the previous scheme/authority.
fn resolve_redirect(base: &str, location: &str) -> Result<String> {
    let loc = location.trim();
    if loc.is_empty() || loc.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("download redirect has an empty or invalid Location header");
    }
    if url_scheme(loc).is_some() {
        return Ok(loc.to_string());
    }
    let scheme = url_scheme(base).ok_or_else(|| anyhow!("base URL has no scheme"))?;
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{}://{}", scheme, rest));
    }
    let authority = url_authority(base).ok_or_else(|| anyhow!("base URL has no authority"))?;
    if loc.starts_with('/') {
        Ok(format!("{}://{}{}", scheme, authority, loc))
    } else {
        // Relative path stays on the same scheme and authority; only the
        // authority matters for redirect validation.
        Ok(format!("{}://{}/{}", scheme, authority, loc))
    }
}

/// Validate every redirect hop recorded in a curl `-D` header dump before the
/// downloaded file is accepted.
pub fn validate_redirect_chain(
    start_url: &str,
    policy: &DownloadPolicy,
    header_dump: &str,
) -> Result<()> {
    let blocks = parse_header_chain(header_dump);
    let mut current = start_url.to_string();
    let mut hops = 0usize;
    // Scan the WHOLE dump: only the last block is the final response. Informational
    // 1xx blocks are ignored; an intermediate non-3xx block (for example a proxy
    // `HTTP/1.1 200 Connection established` block preceding the real response) does
    // not end the scan and does not change the current URL. Every 3xx block is
    // validated against the current validated URL, and `current` is updated only
    // after the hop passed validation.
    for block in &blocks {
        if (100..200).contains(&block.status) {
            continue;
        }
        if (300..400).contains(&block.status) {
            hops += 1;
            if hops > 10 {
                bail!("too many redirects in download chain");
            }
            let Some(loc) = block.headers.get("location") else {
                bail!(
                    "download redirect (HTTP {}) without Location header",
                    block.status
                );
            };
            let next = resolve_redirect(&current, loc)?;
            validate_download_redirect(&next, policy)?;
            current = next;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct DownloadOutput {
    pub sha256: String,
    pub size: u64,
}

/// Download `url` to `dest`, streaming with progress UI and hashing on the fly.
/// Any error after `download_begin` finishes the progress UI (final line +
/// state reset) before returning.
#[allow(clippy::too_many_arguments)]
pub fn download(
    ctx: &Ctx,
    url: &str,
    dest: &std::path::Path,
    total_hint: Option<u64>,
    ui: &mut Ui,
    app_label: &str,
    tag: &str,
    policy: &DownloadPolicy,
) -> Result<DownloadOutput> {
    validate_download_url_for(url, &policy.start_host, policy.label)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let hdr_path = dest.with_file_name(format!(
        ".{}.hdr-{}.txt",
        dest.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".into()),
        random_hex(4)
    ));
    let argv: Vec<String> = vec![
        ctx.env.curl_bin.clone(),
        "-sS".into(),
        "-L".into(),
        "--max-redirs".into(),
        "5".into(),
        "--proto-redir".into(),
        "=https".into(),
        "--proto".into(),
        "=https".into(),
        "--connect-timeout".into(),
        "20".into(),
        "--max-time".into(),
        DOWNLOAD_TIMEOUT_SECS.to_string(),
        "-D".into(),
        hdr_path.to_string_lossy().into_owned(),
        "-o".into(),
        "-".into(),
        "--url".into(),
        url.to_string(),
    ];
    let total_hint = total_hint.filter(|t| *t > 0);
    ui.download_begin(app_label, tag, total_hint);

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match proc::spawn_retrying(&mut cmd) {
        Ok(c) => c,
        Err(e) => {
            ui.download_abort(0, total_hint);
            return Err(e).with_context(|| format!("failed to spawn `{}`", argv[0]));
        }
    };
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    let mut file = match File::create(dest) {
        Ok(f) => f,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            drop(stdout);
            let _ = stderr_thread.join();
            let _ = fs::remove_file(&hdr_path);
            ui.download_abort(0, total_hint);
            return Err(e).with_context(|| format!("create {}", dest.display()));
        }
    };
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    let mut read_err: Option<std::io::Error> = None;
    loop {
        match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Err(e) = file.write_all(&buf[..n]) {
                    read_err = Some(e);
                    break;
                }
                hasher.update(&buf[..n]);
                done += n as u64;
                ui.download_progress(done, total_hint);
                if started.elapsed() > Duration::from_secs(DOWNLOAD_TIMEOUT_SECS + 5) {
                    let _ = child.kill();
                    read_err = Some(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "download timed out",
                    ));
                    break;
                }
            }
            Err(e) => {
                read_err = Some(e);
                break;
            }
        }
    }
    drop(file);
    let status = child.wait();
    drop(stdout);
    let stderr = stderr_thread.join().unwrap_or_default();
    let stderr_text = String::from_utf8_lossy(&stderr).trim().to_string();

    let cleanup = || {
        let _ = fs::remove_file(&hdr_path);
        let _ = fs::remove_file(dest);
    };

    if let Some(e) = read_err {
        cleanup();
        ui.download_abort(done, total_hint);
        bail!("download failed for {}: {}", url, e);
    }
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            cleanup();
            ui.download_abort(done, total_hint);
            return Err(e).context("wait for curl");
        }
    };
    let hdr_text = fs::read_to_string(&hdr_path).unwrap_or_default();
    let _ = fs::remove_file(&hdr_path);
    let (hdr_status, _) = parse_header_blocks(&hdr_text);
    if !status.success() {
        let code = status.code();
        cleanup();
        ui.download_abort(done, total_hint);
        bail!(
            "curl download failed (exit {:?}, http {}): {}",
            code,
            hdr_status,
            ctx.redact(&stderr_text)
        );
    }
    if let Err(e) = validate_redirect_chain(url, policy, &hdr_text) {
        cleanup();
        ui.download_abort(done, total_hint);
        return Err(e);
    }
    if hdr_status != 200 {
        cleanup();
        ui.download_abort(done, total_hint);
        bail!(
            "unexpected HTTP status {} while downloading {}",
            hdr_status,
            url
        );
    }
    ui.download_end(done, total_hint);
    Ok(DownloadOutput {
        sha256: hex_string(&hasher.finalize()),
        size: done,
    })
}

/// Fetch a small document (external catalog JSON) without any auth headers.
/// Only `https://` URLs are accepted; max 5 MiB.
pub fn fetch_url_bytes(ctx: &Ctx, url: &str) -> Result<Vec<u8>> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("repository URL contains whitespace or control characters");
    }
    match url_scheme(url).as_deref() {
        Some("https") => {}
        Some("http") => bail!(
            "repository URLs must use https; http is not allowed (use a local path or file:// URL for local catalogs): {}",
            url
        ),
        Some(other) => bail!(
            "unsupported repository URL scheme '{}' (expected https:// or a local path): {}",
            other,
            url
        ),
        None => bail!(
            "unsupported repository URL '{}' (expected https:// or a local path)",
            url
        ),
    }
    let tmp_dir = ctx
        .env
        .cache_tmp_dir()
        .join(format!("url-{}", random_hex(6)));
    fs::create_dir_all(&tmp_dir).with_context(|| format!("create {}", tmp_dir.display()))?;
    let body_path = tmp_dir.join("body.bin");
    let mut argv: Vec<String> = vec![
        ctx.env.curl_bin.clone(),
        "-sS".into(),
        "-L".into(),
        "--max-redirs".into(),
        "5".into(),
        "--max-filesize".into(),
        "5242880".into(),
        "--connect-timeout".into(),
        "20".into(),
        "--max-time".into(),
        "60".into(),
        "--proto".into(),
        "=https".into(),
        "--proto-redir".into(),
        "=https".into(),
        "-o".into(),
    ];
    argv.push(body_path.to_string_lossy().into_owned());
    argv.push("-w".into());
    argv.push("%{http_code}".into());
    argv.push("--url".into());
    argv.push(url.to_string());
    let res = proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(75)));
    let result = (|| -> Result<Vec<u8>> {
        let out = res?;
        if out.timed_out {
            bail!("timed out fetching {}", url);
        }
        if !out.success {
            bail!(
                "curl failed fetching {} (exit {:?}): {}",
                url,
                out.code,
                ctx.redact(out.stderr_lossy().trim())
            );
        }
        let status: u16 = out.stdout_lossy().trim().parse().unwrap_or(0);
        if status != 200 {
            bail!("HTTP {} while fetching {}", status, url);
        }
        let meta = fs::metadata(&body_path)?;
        if meta.len() > 5 * 1024 * 1024 {
            bail!("repository document {} is larger than 5 MiB", url);
        }
        Ok(fs::read(&body_path)?)
    })();
    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_blocks_last_wins_and_skips_continue() {
        let text = "HTTP/1.1 100 Continue\r\n\r\nHTTP/2 301\r\nLocation: https://x/\r\n\r\nHTTP/2 200\r\nETag: \"abc\"\r\nX-RateLimit-Remaining: 42\r\nContent-Type: application/json\r\n\r\n";
        let (status, headers) = parse_header_blocks(text);
        assert_eq!(status, 200);
        assert_eq!(headers.get("etag").map(String::as_str), Some("\"abc\""));
        assert_eq!(
            headers.get("x-ratelimit-remaining").map(String::as_str),
            Some("42")
        );
        assert!(!headers.contains_key("location"));
        let (s0, h0) = parse_header_blocks("");
        assert_eq!(s0, 0);
        assert!(h0.is_empty());
    }

    #[test]
    fn curl_config_quoting() {
        assert_eq!(curl_config_quote("Bearer abc"), "Bearer abc");
        assert_eq!(curl_config_quote("a\"b\\c\nd"), "a\\\"b\\\\cd");
    }

    #[test]
    fn scheme_detection_is_case_insensitive() {
        assert_eq!(
            url_scheme("https://example.com/x").as_deref(),
            Some("https")
        );
        assert_eq!(url_scheme("HTTP://example.com/x").as_deref(), Some("http"));
        assert_eq!(url_scheme("File:///tmp/x").as_deref(), Some("file"));
        assert_eq!(url_scheme("/local/path"), None);
        assert_eq!(url_scheme("not a url://x"), None);
    }

    #[test]
    fn download_url_validation() {
        assert!(validate_download_url(
            "https://github.com/owner/repo/releases/download/v1/app.apk"
        )
        .is_ok());
        assert!(validate_download_url("https://github.com:443/o/r/x.apk").is_ok());
        assert!(validate_download_url("http://github.com/o/r/x.apk").is_err());
        assert!(validate_download_url("https://evil.com/o/r/x.apk").is_err());
        assert!(validate_download_url("https://github.com.evil.com/x.apk").is_err());
        assert!(validate_download_url("https://user@github.com/x.apk").is_err());
        assert!(validate_download_url("https://github.com:8443/x.apk").is_err());
        assert!(validate_download_url("https://objects.githubusercontent.com/x.apk").is_err());
        assert!(validate_download_url("https://github.com/x y.apk").is_err());
        assert!(validate_download_url("file:///etc/passwd").is_err());
        assert!(validate_download_url("https://GITHUB.COM/o/r/x.apk").is_ok());
    }

    #[test]
    fn gitlab_url_validation() {
        assert!(validate_download_url_for(
            "https://gitlab.com/-/project/6922885/uploads/abc/AuroraStore-4.8.6.apk",
            "gitlab.com",
            "GitLab"
        )
        .is_ok());
        let err = validate_download_url_for("https://evil.example/x.apk", "gitlab.com", "GitLab")
            .unwrap_err();
        assert!(err.to_string().contains("non-GitLab host"), "{err}");
        assert!(
            validate_download_url_for("http://gitlab.com/x.apk", "gitlab.com", "GitLab").is_err()
        );
        assert!(
            validate_download_url_for("https://github.com/x.apk", "gitlab.com", "GitLab").is_err()
        );
    }

    #[test]
    fn download_error_closes_tty_progress_cleanly() {
        let base = std::env::temp_dir().join(format!(
            "apkm-http-dl-test-{}-{}",
            std::process::id(),
            random_hex(4)
        ));
        fs::create_dir_all(&base).unwrap();
        let fake_curl = base.join("fail-curl");
        crate::util::atomic_write_mode(
            &fake_curl,
            b"#!/bin/sh\necho 'curl: (7) simulated failure' >&2\nexit 7\n",
            Some(0o755),
        )
        .unwrap();
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui_ctx, _) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut ctx = Ctx::new(env, crate::config::Config::default(), ui_ctx);
        ctx.env.curl_bin = fake_curl.to_string_lossy().into_owned();
        let (mut ui, buf) = Ui::for_test(crate::ui::UiOpts {
            tty: true,
            color: true,
            width: 100,
            ..crate::ui::UiOpts::plain()
        });
        let dest = base.join("dl").join("app.apk");
        let err = download(
            &ctx,
            "https://github.com/o/r/releases/download/v1/app.apk",
            &dest,
            Some(1000),
            &mut ui,
            "app",
            "v1",
            &DownloadPolicy::github(),
        )
        .unwrap_err();
        assert!(
            format!("{:#}", err).contains("curl download failed"),
            "{err:#}"
        );
        let out = buf.contents();
        // Progress was finished: final line + newline, no dangling '\r' line.
        assert!(out.contains("download failed"), "{out:?}");
        assert!(out.ends_with('\n'), "{out:?}");
        assert!(!out.ends_with("\r\n"), "{out:?}");
        assert!(!out.trim_end_matches('\n').ends_with('\r'), "{out:?}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn header_chain_preserves_all_blocks_and_last_wins() {
        let dump = "HTTP/2 302\r\nLocation: https://cdn.example/a\r\n\r\nHTTP/2 200\r\nETag: \"v2\"\r\nX-Test: a\r\nX-Test: b\r\n\r\n";
        let chain = parse_header_chain(dump);
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].status, 302);
        assert_eq!(
            chain[0].headers.get("location").map(String::as_str),
            Some("https://cdn.example/a")
        );
        assert_eq!(chain[1].status, 200);
        assert_eq!(
            chain[1].headers.get("x-test").map(String::as_str),
            Some("a, b")
        );
        let (status, headers) = parse_header_blocks(dump);
        assert_eq!(status, 200);
        assert_eq!(headers.get("etag").map(String::as_str), Some("\"v2\""));
        assert!(!headers.contains_key("location"));
    }

    #[test]
    fn redirect_chain_validation_rules() {
        let gh = DownloadPolicy::github();
        let gl = DownloadPolicy::gitlab("gitlab.com");
        let start_gh = "https://github.com/o/r/releases/download/v1/app.apk";
        let start_gl = "https://gitlab.com/-/project/1/uploads/abc/app.apk";

        let ok_cdn = "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/a?token=1\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gh, &gh, ok_cdn).is_ok());
        let ok_objects = "HTTP/2 302\r\nLocation: https://objects.githubusercontent.com/a\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gh, &gh, ok_objects).is_ok());
        let ok_proto_rel = "HTTP/2 302\r\nLocation: //release-assets.githubusercontent.com/a\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gh, &gh, ok_proto_rel).is_ok());
        let ok_rel_gh = "HTTP/2 302\r\nLocation: /o/r/other.apk\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gh, &gh, ok_rel_gh).is_ok());

        for bad in [
            "HTTP/2 302\r\nLocation: https://evil.example/steal\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\nLocation: //evil.example/steal\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\nLocation: http://release-assets.githubusercontent.com/a\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\nLocation: https://user@release-assets.githubusercontent.com/a\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com:8443/a\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com.evil.example/a\r\n\r\nHTTP/2 200\r\n\r\n",
            "HTTP/2 302\r\n\r\nHTTP/2 200\r\n\r\n",
        ] {
            let err = validate_redirect_chain(start_gh, &gh, bad).unwrap_err();
            assert!(
                !err.to_string().contains("token="),
                "error must not contain full URL: {err}"
            );
        }
        // Second-hop validation: allowed first hop, disallowed second hop.
        let two_hops = "HTTP/2 302\r\nLocation: https://objects.githubusercontent.com/a\r\n\r\nHTTP/2 302\r\nLocation: https://evil.example/b\r\n\r\nHTTP/2 200\r\n\r\n";
        let err = validate_redirect_chain(start_gh, &gh, two_hops).unwrap_err();
        assert!(err.to_string().contains("evil.example"), "{err}");

        // GitLab: same-host relative and absolute are fine, anything else is not.
        let rel = "HTTP/2 302\r\nLocation: /uploads/def/app.apk\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gl, &gl, rel).is_ok());
        let abs = "HTTP/2 302\r\nLocation: https://gitlab.com/uploads/def/app.apk\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gl, &gl, abs).is_ok());
        let evil_gl =
            "HTTP/2 302\r\nLocation: https://evil.example/app.apk\r\n\r\nHTTP/2 200\r\n\r\n";
        let err = validate_redirect_chain(start_gl, &gl, evil_gl).unwrap_err();
        assert!(err.to_string().contains("evil.example"), "{err}");
        let cdn_gl = "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/app.apk\r\n\r\nHTTP/2 200\r\n\r\n";
        assert!(validate_redirect_chain(start_gl, &gl, cdn_gl).is_err());
        assert!(validate_redirect_chain(
            start_gl,
            &gl,
            "HTTP/2 302\r\nLocation: https://github.com/a\r\n\r\nHTTP/2 200\r\n\r\n"
        )
        .is_err());
    }

    fn write_text(path: &std::path::Path, data: &str, exec: bool) {
        crate::util::atomic_write_mode(
            path,
            data.as_bytes(),
            if exec { Some(0o755) } else { None },
        )
        .unwrap();
    }

    fn run_chain_download(
        chain: &str,
        url: &str,
        policy: &DownloadPolicy,
        body: &[u8],
    ) -> (Result<DownloadOutput>, String, bool, String) {
        let base = std::env::temp_dir().join(format!(
            "apkm-http-chain-{}-{}",
            std::process::id(),
            random_hex(5)
        ));
        fs::create_dir_all(&base).unwrap();
        let chain_file = base.join("chain.hdr");
        let body_file = base.join("body.bin");
        let args_log = base.join("args.log");
        write_text(&chain_file, chain, false);
        fs::write(&body_file, body).unwrap();
        let script = base.join("chain-curl");
        let content = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nout=\"\"; hdr=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -D) hdr=\"$2\"; shift 2 ;;\n    -o) out=\"$2\"; shift 2 ;;\n    --url) shift 2 ;;\n    *) shift ;;\n  esac\ndone\ncp '{chain}' \"$hdr\"\nif [ \"$out\" = \"-\" ]; then cat '{body}'; else cp '{body}' \"$out\"; fi\nexit 0\n",
            log = args_log.display(),
            chain = chain_file.display(),
            body = body_file.display()
        );
        write_text(&script, &content, true);
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui_ctx, _) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut ctx = Ctx::new(env, crate::config::Config::default(), ui_ctx);
        ctx.env.curl_bin = script.to_string_lossy().into_owned();
        let (mut ui, buf) = Ui::for_test(crate::ui::UiOpts::plain());
        let dest = base.join("dl").join("app.apk");
        let res = download(
            &ctx,
            url,
            &dest,
            Some(body.len() as u64),
            &mut ui,
            "app",
            "v1",
            policy,
        );
        let output = buf.contents();
        let exists = dest.exists();
        let args = fs::read_to_string(&args_log).unwrap_or_default();
        let _ = fs::remove_dir_all(&base);
        (res, output, exists, args)
    }

    #[test]
    fn download_redirect_chain_accepts_allowed_cdn_and_rejects_evil() {
        let gh = DownloadPolicy::github();
        let url = "https://github.com/o/r/releases/download/v1/app.apk";
        let body = b"real asset bytes for cdn test";
        let chain_ok = "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/signed/asset?token=SECRET\r\n\r\nHTTP/2 200\r\nContent-Length: 30\r\n\r\n";
        let (res, out, exists, args) = run_chain_download(chain_ok, url, &gh, body);
        let out_dl = res.expect("CDN redirect should be accepted");
        assert_eq!(out_dl.size, body.len() as u64);
        assert_eq!(out_dl.sha256, crate::util::sha256_hex(body));
        assert!(exists, "dest should exist after successful download");
        assert!(out.contains("Downloaded"), "{out:?}");
        assert!(args.contains("--max-redirs 5"), "{args}");
        assert!(args.contains("-o -"), "{args}");

        // github -> evil.example: rejected, dest removed, UI aborted.
        let chain_evil = "HTTP/2 302\r\nLocation: https://evil.example/steal?token=SECRET\r\n\r\nHTTP/2 200\r\nContent-Length: 4\r\n\r\n";
        let (res, out, exists, _) = run_chain_download(chain_evil, url, &gh, b"evil");
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("disallowed host 'evil.example'"), "{err}");
        assert!(!err.contains("SECRET"), "error leaked URL: {err}");
        assert!(!err.contains("/steal"), "error leaked path: {err}");
        assert!(!exists, "dest must be removed on rejected redirect");
        assert!(out.contains("download failed"), "{out:?}");
        assert!(out.ends_with('\n'), "{out:?}");

        // github -> //evil.example/... (protocol-relative): rejected.
        let chain_proto = "HTTP/2 302\r\nLocation: //evil.example/steal\r\n\r\nHTTP/2 200\r\n\r\n";
        let (res, _, exists, _) = run_chain_download(chain_proto, url, &gh, b"evil");
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("disallowed host 'evil.example'"), "{err}");
        assert!(!exists);

        // Starting URL must still be the exact host (CDN as start is rejected).
        let (res, _, _, args) = run_chain_download(
            "HTTP/2 200\r\n\r\n",
            "https://release-assets.githubusercontent.com/o/r/app.apk",
            &gh,
            b"x",
        );
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("non-GitHub host"), "{err}");
        assert!(args.is_empty(), "no curl call for invalid start URL");

        // GitLab: same-host relative redirect OK, foreign host rejected.
        let gl = DownloadPolicy::gitlab("gitlab.com");
        let gl_url = "https://gitlab.com/-/project/1/uploads/abc/app.apk";
        let (res, _, exists, _) = run_chain_download(
            "HTTP/2 302\r\nLocation: /uploads/def/app.apk\r\n\r\nHTTP/2 200\r\n\r\n",
            gl_url,
            &gl,
            b"gitlab bytes",
        );
        assert!(res.is_ok(), "{:?}", res.err().map(|e| format!("{:#}", e)));
        assert!(exists);
        let (res, _, exists, _) = run_chain_download(
            "HTTP/2 302\r\nLocation: https://evil.example/app.apk\r\n\r\nHTTP/2 200\r\n\r\n",
            gl_url,
            &gl,
            b"evil",
        );
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("disallowed host 'evil.example'"), "{err}");
        assert!(!exists);
    }

    #[test]
    fn api_request_never_follows_redirects_and_reports_host_only() {
        let base = std::env::temp_dir().join(format!(
            "apkm-http-api-302-{}-{}",
            std::process::id(),
            random_hex(5)
        ));
        fs::create_dir_all(&base).unwrap();
        let args_log = base.join("args.log");
        let script = base.join("redirect-curl");
        let content = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nout=\"\"; hdr=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -D) hdr=\"$2\"; shift 2 ;;\n    -o) out=\"$2\"; shift 2 ;;\n    -w) shift 2 ;;\n    --url) shift 2 ;;\n    -K) shift 2 ;;\n    *) shift ;;\n  esac\ndone\ncfg=$(cat)\nprintf '%s\\n' \"$cfg\" >> '{log}'\nprintf 'HTTP/2 302\\r\\nLocation: https://evil.example/steal?token=SECRET123\\r\\nContent-Length: 2\\r\\n\\r\\n' > \"$hdr\"\nprintf '{{}}' > \"$out\"\nprintf '302'\n",
            log = args_log.display()
        );
        write_text(&script, &content, true);
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui, _) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut ctx = Ctx::new(env, crate::config::Config::default(), ui);
        ctx.env.curl_bin = script.to_string_lossy().into_owned();
        let headers = vec![("PRIVATE-TOKEN".to_string(), "glpat-secret".to_string())];
        let err = api_request(
            &ctx,
            "https://gitlab.com/api/v4/projects/x/releases",
            &headers,
            None,
        )
        .unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("HTTP 302"), "{msg}");
        assert!(msg.contains("evil.example"), "{msg}");
        assert!(!msg.contains("SECRET123"), "full Location leaked: {msg}");
        assert!(!msg.contains("/steal"), "full Location leaked: {msg}");
        let log = fs::read_to_string(&args_log).unwrap_or_default();
        assert!(!log.contains(" -L "), "api_request must not pass -L: {log}");
        assert!(log.contains("--proto-redir =https"), "{log}");
        assert!(log.contains("PRIVATE-TOKEN: glpat-secret"), "{log}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_header_chain_skips_all_informational_1xx_blocks() {
        let dump = "HTTP/2 103\r\nLink: </a.css>; rel=preload\r\n\r\nHTTP/2 102\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/2 302\r\nLocation: https://cdn.example/a\r\n\r\nHTTP/2 200\r\nETag: \"z\"\r\n\r\n";
        let chain = parse_header_chain(dump);
        assert_eq!(chain.len(), 2, "{chain:?}");
        assert_eq!(chain[0].status, 302);
        assert_eq!(chain[1].status, 200);
        let (status, headers) = parse_header_blocks(dump);
        assert_eq!(status, 200);
        assert_eq!(headers.get("etag").map(String::as_str), Some("\"z\""));
    }

    #[test]
    fn redirect_chain_scans_whole_dump_past_1xx_and_proxy_blocks() {
        let gh = DownloadPolicy::github();
        let gl = DownloadPolicy::gitlab("gitlab.com");
        let start_gh = "https://github.com/o/r/releases/download/v1/app.apk";
        let start_gl = "https://gitlab.com/-/project/1/uploads/abc/app.apk";
        let evil302 = "HTTP/2 302\r\nLocation: https://evil.example/steal?token=SECRET\r\n\r\n";
        let evil_final = "HTTP/2 200\r\nContent-Length: 4\r\n\r\n";
        let cdn302 = "HTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/a?token=CDN\r\n\r\n";
        let c103 = "HTTP/2 103\r\nLink: </x.css>; rel=preload\r\n\r\n";
        let c102 = "HTTP/2 102\r\n\r\n";
        let c100 = "HTTP/1.1 100 Continue\r\n\r\n";
        let proxy = "HTTP/1.1 200 Connection established\r\n\r\n";

        let cases_err = [
            format!("{c103}{evil302}{evil_final}"),
            format!("{c100}{evil302}{evil_final}"),
            format!("{c102}{evil302}{evil_final}"),
            format!("{proxy}{evil302}{evil_final}"),
            format!("{cdn302}{c103}{evil302}{evil_final}"),
            format!("{cdn302}{proxy}{evil302}{evil_final}"),
        ];
        for dump in &cases_err {
            let err = validate_redirect_chain(start_gh, &gh, dump).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("evil.example"), "{msg} / {dump:?}");
            assert!(!msg.contains("SECRET"), "{msg}");
            assert!(!msg.contains("/steal"), "{msg}");
        }
        // Informational / proxy blocks before an allowed CDN redirect are fine.
        for dump in [
            format!("{c103}{cdn302}{evil_final}"),
            format!("{proxy}{cdn302}{evil_final}"),
            format!("{c103}{proxy}{cdn302}{c102}{evil_final}"),
        ] {
            assert!(
                validate_redirect_chain(start_gh, &gh, &dump).is_ok(),
                "{dump:?}"
            );
        }
        // GitLab: Early Hints / proxy blocks don't hide a foreign-host redirect.
        for dump in [
            format!("{c103}{evil302}{evil_final}"),
            format!("{proxy}{evil302}{evil_final}"),
            format!("{c103}{proxy}HTTP/2 302\r\nLocation: https://evil.example/app.apk\r\n\r\n{evil_final}"),
        ] {
            let err = validate_redirect_chain(start_gl, &gl, &dump).unwrap_err();
            assert!(format!("{err:#}").contains("evil.example"), "{err:#}");
        }
    }

    #[test]
    fn download_redirect_chain_handles_103_and_proxy_connect_blocks() {
        let gh = DownloadPolicy::github();
        let url = "https://github.com/o/r/releases/download/v1/app.apk";
        let evil_chain = "HTTP/2 103\r\nLink: </a.css>; rel=preload\r\n\r\nHTTP/2 302\r\nLocation: https://evil.example/steal?token=SECRET\r\n\r\nHTTP/2 200\r\nContent-Length: 4\r\n\r\n";
        let (res, out, exists, _) = run_chain_download(evil_chain, url, &gh, b"evil");
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("disallowed host 'evil.example'"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
        assert!(!err.contains("/steal"), "{err}");
        assert!(!exists, "dest must be removed");
        assert!(out.contains("download failed"), "{out:?}");
        assert!(out.ends_with('\n'), "{out:?}");

        let connect_chain = "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 302\r\nLocation: https://evil.example/steal?token=SECRET\r\n\r\nHTTP/2 200\r\nContent-Length: 4\r\n\r\n";
        let (res, out, exists, _) = run_chain_download(connect_chain, url, &gh, b"evil");
        let err = format!("{:#}", res.unwrap_err());
        assert!(err.contains("disallowed host 'evil.example'"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
        assert!(!exists, "dest must be removed");
        assert!(out.contains("download failed"), "{out:?}");
        assert!(out.ends_with('\n'), "{out:?}");

        // 103 before an allowed CDN redirect still succeeds with correct content.
        let body = b"cdn payload via early hints";
        let ok_chain = "HTTP/2 103\r\nLink: </a.css>; rel=preload\r\n\r\nHTTP/2 302\r\nLocation: https://release-assets.githubusercontent.com/signed/asset?token=SECRET\r\n\r\nHTTP/2 200\r\nContent-Length: 27\r\n\r\n";
        let (res, out, exists, _) = run_chain_download(ok_chain, url, &gh, body);
        let out_dl = res.expect("103 + allowed CDN redirect must be accepted");
        assert_eq!(out_dl.size, body.len() as u64);
        assert_eq!(out_dl.sha256, crate::util::sha256_hex(body));
        assert!(exists);
        assert!(out.contains("Downloaded"), "{out:?}");
    }

    #[test]
    fn api_request_multiple_location_headers_reports_first_host() {
        let base = std::env::temp_dir().join(format!(
            "apkm-http-api-multi-loc-{}-{}",
            std::process::id(),
            random_hex(5)
        ));
        fs::create_dir_all(&base).unwrap();
        let args_log = base.join("args.log");
        let script = base.join("multi-loc-curl");
        let content = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nout=\"\"; hdr=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -D) hdr=\"$2\"; shift 2 ;;\n    -o) out=\"$2\"; shift 2 ;;\n    -w) shift 2 ;;\n    --url) shift 2 ;;\n    -K) shift 2 ;;\n    *) shift ;;\n  esac\ndone\ncfg=$(cat)\nprintf '%s\\n' \"$cfg\" >> '{log}'\nprintf 'HTTP/2 302\\r\\nLocation: https://first.example/one?token=SECRET1\\r\\nLocation: https://second.example/two?token=SECRET2\\r\\nContent-Length: 2\\r\\n\\r\\n' > \"$hdr\"\nprintf '{{}}' > \"$out\"\nprintf '302'\n",
            log = args_log.display()
        );
        write_text(&script, &content, true);
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let (ui, _) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut ctx = Ctx::new(env, crate::config::Config::default(), ui);
        ctx.env.curl_bin = script.to_string_lossy().into_owned();
        let headers = vec![("PRIVATE-TOKEN".to_string(), "glpat-secret".to_string())];
        let err = api_request(
            &ctx,
            "https://original.example.test/api/v4/projects/x/releases",
            &headers,
            None,
        )
        .unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("HTTP 302"), "{msg}");
        assert!(msg.contains("first.example"), "{msg}");
        assert!(
            !msg.contains("second.example"),
            "must report only the first Location host: {msg}"
        );
        assert!(
            !msg.contains("original.example.test"),
            "must not fall back to the request host when Location is present: {msg}"
        );
        assert!(!msg.contains("SECRET"), "full Location leaked: {msg}");
        assert!(!msg.contains("/one") && !msg.contains("/two"), "{msg}");
        let log = fs::read_to_string(&args_log).unwrap_or_default();
        assert!(!log.contains(" -L "), "api_request must not pass -L: {log}");
        let _ = fs::remove_dir_all(&base);
    }
}
