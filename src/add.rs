//! Helpers for `apkm add`: repository target parsing, APK candidate
//! filtering/ranking and asset glob derivation.

use std::sync::OnceLock;

use anyhow::{bail, Result};
use regex::Regex;

use crate::catalog::{self, Channel, Source};
use crate::model::AssetInfo;

/// Parsed `apkm add` target: where the app comes from and an optional asset
/// file name extracted from a direct release-asset URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddTarget {
    pub source: Source,
    pub repo: String,
    pub asset_hint: Option<String>,
}

fn strip_query_fragment(s: &str) -> &str {
    s.split(['?', '#']).next().unwrap_or(s)
}

fn check_segment(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".."
}

fn parse_github_path(path: &str, original: &str) -> Result<AddTarget> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("GitHub target '{}' must include owner/repo", original);
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.len() < 2 || segs.iter().any(|s| s.is_empty()) {
        bail!("GitHub target '{}' must include owner/repo", original);
    }
    let owner = segs[0];
    let mut repo_name = segs[1];
    if let Some(stripped) = repo_name.strip_suffix(".git") {
        repo_name = stripped;
    }
    if !check_segment(owner) || !check_segment(repo_name) || owner.contains('.') {
        bail!(
            "invalid GitHub repository in '{}' (expected owner/repo)",
            original
        );
    }
    let full = format!("{}/{}", owner, repo_name);
    let repo_re = catalog::repo_regex();
    if !repo_re.is_match(&full)
        || owner == "."
        || owner == ".."
        || repo_name == "."
        || repo_name == ".."
    {
        bail!("invalid GitHub repository '{}' (expected owner/repo)", full);
    }
    let mut asset_hint = None;
    if segs.len() > 2 && segs[2] == "releases" && segs.get(3) == Some(&"download") {
        if segs.len() < 6 {
            bail!(
                "GitHub asset URL '{}' must look like /owner/repo/releases/download/<tag>/<file>",
                original
            );
        }
        let file = segs[segs.len() - 1];
        if file.is_empty() {
            bail!("GitHub asset URL '{}' has an empty file name", original);
        }
        asset_hint = Some(file.to_string());
    }
    Ok(AddTarget {
        source: Source::Github,
        repo: full,
        asset_hint,
    })
}

fn parse_gitlab_path(path: &str, original: &str) -> Result<AddTarget> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        bail!(
            "GitLab target '{}' must include group/project (nested groups allowed)",
            original
        );
    }
    let raw: Vec<&str> = trimmed.split('/').collect();
    if raw.iter().any(|s| s.is_empty()) {
        bail!("invalid GitLab URL '{}' (empty path segment)", original);
    }
    let dash_pos = raw.iter().position(|s| *s == "-");
    let project_part = match dash_pos {
        Some(pos) => &raw[..pos],
        None => &raw[..],
    };
    if project_part.len() < 2 {
        bail!(
            "GitLab target '{}' must include group/project (nested groups allowed)",
            original
        );
    }
    let mut segs: Vec<String> = project_part.iter().map(|s| s.to_string()).collect();
    let last = segs.last_mut().expect("non-empty");
    if let Some(stripped) = last.strip_suffix(".git") {
        *last = stripped.to_string();
    }
    let repo = segs.join("/");
    if !catalog::valid_gitlab_project(&repo) {
        bail!(
            "invalid GitLab project '{}' (expected group[/sub...]/project with segments [A-Za-z0-9_.-])",
            repo
        );
    }
    let mut asset_hint = None;
    if let Some(pos) = dash_pos {
        let tail = &raw[pos + 1..];
        if tail.first() == Some(&"releases") && tail.len() >= 4 && tail.get(2) == Some(&"downloads")
        {
            let file = tail[tail.len() - 1];
            if !file.is_empty() {
                asset_hint = Some(file.to_string());
            }
        }
    }
    Ok(AddTarget {
        source: Source::Gitlab,
        repo,
        asset_hint,
    })
}

fn parse_host_path(host: &str, path: &str, original: &str) -> Result<AddTarget> {
    match host {
        "github.com" => parse_github_path(path, original),
        "gitlab.com" => parse_gitlab_path(path, original),
        other => bail!(
            "unsupported repository host '{}' in '{}' (only github.com and gitlab.com are supported)",
            other,
            original
        ),
    }
}

/// Parse an `apkm add` target.
///
/// Accepted forms:
/// * `owner/repo` (GitHub)
/// * `https://github.com/owner/repo[...]` (including `.git`, trailing `/`,
///   query/fragment, `/releases/...`, `/tree/...` and direct asset URLs)
/// * `https://gitlab.com/group[/sub...]/project[...]` (nested groups,
///   `/-/...` suffixes and `.git` stripped)
/// * `gitlab.com/group/...` (and `github.com/owner/repo`) without a scheme
pub fn parse_target(raw: &str) -> Result<AddTarget> {
    let input = raw.trim();
    if input.is_empty() {
        bail!("empty repository target (expected owner/repo or a GitHub/GitLab URL)");
    }
    if input.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("repository target must not contain whitespace or control characters");
    }
    if input.starts_with("git@") || input.to_ascii_lowercase().starts_with("ssh://") {
        bail!("SSH targets are not supported; use owner/repo or an https:// GitHub/GitLab URL");
    }

    let (is_url, rest) = match input.find("://") {
        Some(idx) => {
            let scheme = input[..idx].to_ascii_lowercase();
            if scheme == "http" {
                bail!("only https:// URLs are supported (got http://)");
            }
            if scheme != "https" {
                bail!(
                    "unsupported URL scheme '{}' (expected https://, owner/repo or gitlab.com/...)",
                    scheme
                );
            }
            (true, &input[idx + 3..])
        }
        None => (false, input),
    };
    let rest = strip_query_fragment(rest);

    if is_url {
        let Some((authority, path)) = rest.split_once('/') else {
            bail!("URL '{}' has no repository path", input);
        };
        if authority.contains('@') || authority.contains(':') {
            bail!("invalid URL authority '{}' in '{}'", authority, input);
        }
        let host = authority.to_ascii_lowercase();
        return parse_host_path(&host, path, input);
    }

    // Bare `gitlab.com/...` / `github.com/...` without scheme.
    if let Some((first, path)) = rest.split_once('/') {
        let host = first.to_ascii_lowercase();
        if host == "gitlab.com" || host == "github.com" {
            return parse_host_path(&host, path, input);
        }
    }

    // Bare `owner/repo` (GitHub).
    let trimmed = rest.trim_end_matches('/');
    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.len() != 2 {
        bail!(
            "invalid repository target '{}' (expected owner/repo or a GitHub/GitLab URL)",
            input
        );
    }
    let mut repo_seg = segs[1];
    if let Some(stripped) = repo_seg.strip_suffix(".git") {
        repo_seg = stripped;
    }
    if !check_segment(segs[0]) || !check_segment(repo_seg) || segs[0].contains('.') {
        bail!(
            "invalid GitHub repository '{}' (expected owner/repo)",
            input
        );
    }
    let full = format!("{}/{}", segs[0], repo_seg);
    if !catalog::repo_regex().is_match(&full) {
        bail!(
            "invalid GitHub repository '{}' (expected owner/repo)",
            input
        );
    }
    Ok(AddTarget {
        source: Source::Github,
        repo: full,
        asset_hint: None,
    })
}

/// Parse `--channel` value.
pub fn parse_channel(s: &str) -> Result<Channel> {
    match s.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok(Channel::Stable),
        "prerelease" => Ok(Channel::Prerelease),
        other => bail!(
            "invalid channel '{}' (expected stable or prerelease)",
            other
        ),
    }
}

// ---- ABI helpers ------------------------------------------------------

fn canonical_abi(s: &str) -> String {
    let lower = s.trim().to_ascii_lowercase();
    match lower.as_str() {
        "arm64-v8a" | "arm64_v8a" | "arm64" | "aarch64" => "arm64-v8a".to_string(),
        "armeabi-v7a" | "armeabi_v7a" | "armv7" | "armeabi" => "armeabi-v7a".to_string(),
        "x86_64" | "x86-64" => "x86_64".to_string(),
        "x86" => "x86".to_string(),
        "riscv64" | "riscv" => "riscv64".to_string(),
        "mips64" | "mips" => "mips64".to_string(),
        _ => lower.replace('-', "_"),
    }
}

/// ABI aliases found in asset names, longest/most specific first. Each entry
/// maps a name token to the canonical Android ABI.
const ABI_ALIASES: &[(&str, &str)] = &[
    ("arm64-v8a", "arm64-v8a"),
    ("arm64_v8a", "arm64-v8a"),
    ("armeabi-v7a", "armeabi-v7a"),
    ("armeabi_v7a", "armeabi-v7a"),
    ("x86_64", "x86_64"),
    ("aarch64", "arm64-v8a"),
    ("arm64", "arm64-v8a"),
    ("armv7", "armeabi-v7a"),
    ("armeabi", "armeabi-v7a"),
    ("riscv64", "riscv64"),
    ("mips64", "mips64"),
    ("riscv", "riscv64"),
    ("mips", "mips64"),
    ("x86", "x86"),
];

fn abi_matches(name: &str) -> Vec<(usize, usize, &'static str)> {
    let lower = name.to_ascii_lowercase();
    let mut found: Vec<(usize, usize, &'static str)> = Vec::new();
    for (alias, canonical) in ABI_ALIASES {
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(alias) {
            let start = from + rel;
            let end = start + alias.len();
            let before_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
            let after_ok = end >= lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
            if before_ok && after_ok {
                found.push((start, end, canonical));
            }
            from = end;
            if from >= lower.len() {
                break;
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then((b.1 - b.0).cmp(&(a.1 - a.0))));
    let mut out: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut last_end = 0usize;
    for (start, end, canonical) in found {
        if start < last_end {
            continue;
        }
        out.push((start, end, canonical));
        last_end = end;
    }
    out
}

/// All canonical ABI tokens found in an asset file name (unique, in order of
/// appearance). Matching is case-insensitive and requires non-alphanumeric
/// boundaries; overlapping shorter aliases (for example `x86` inside
/// `x86_64`) are ignored in favour of the longest match.
pub fn abi_tokens_in_name(name: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (_, _, canonical) in abi_matches(name) {
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

/// Canonical ABI token found in an asset file name, if any (first token).
pub fn abi_in_asset_name(name: &str) -> Option<&'static str> {
    abi_tokens_in_name(name).into_iter().next()
}

/// Replace ABI token spans with `#` (same byte offsets, not a version-token
/// separator) so version-token scanners never treat `x86_64`/`arm64` as a
/// version.
fn masked_abi_tokens(name: &str) -> String {
    let mut bytes = name.as_bytes().to_vec();
    for (start, end, _) in abi_matches(name) {
        for b in &mut bytes[start..end] {
            *b = b'#';
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| name.to_string())
}

fn name_has_token(lower: &str, token: &str) -> bool {
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(token) {
        let start = from + rel;
        let end = start + token.len();
        let before_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
        let after_ok = end >= lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        from = end;
        if from >= lower.len() {
            break;
        }
    }
    false
}

fn artifact_skip_reason(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.contains(".idsig") {
        return Some("signature sidecar");
    }
    if lower.contains(".aab") {
        return Some("bundle archive");
    }
    if !lower.ends_with(".apk") {
        return Some("not an APK asset");
    }
    for (tok, reason) in [
        ("debug", "debug build"),
        ("symbols", "symbols artifact"),
        ("mapping", "mapping file"),
        ("sources", "sources artifact"),
        ("sha256", "checksum artifact"),
        ("checksums", "checksum artifact"),
        ("checksum", "checksum artifact"),
    ] {
        if name_has_token(&lower, tok) {
            return Some(reason);
        }
    }
    None
}

/// Whether a release asset name looks like a single application APK (as
/// opposed to signatures, bundles, debug/symbol/source/checksum artifacts).
pub fn is_candidate_apk(name: &str) -> bool {
    artifact_skip_reason(name).is_none()
}

/// Why an asset is not an installable candidate on this device, or `None`
/// when it passes [`filter_device_candidates`]. This is the single source of
/// truth for auto-selection, `--asset` and URL hints.
pub fn skip_reason(name: &str, device_abis: &[String]) -> Option<String> {
    let artifact = artifact_skip_reason(name);
    let device_set: Vec<String> = device_abis.iter().map(|a| canonical_abi(a)).collect();
    let unsupported: Vec<&'static str> = abi_tokens_in_name(name)
        .into_iter()
        .filter(|t| !device_set.iter().any(|d| d == t))
        .collect();
    match (artifact, unsupported.is_empty()) {
        (Some(reason), true) => Some(reason.to_string()),
        (Some(reason), false) => Some(format!(
            "{} (unsupported ABI: {})",
            reason,
            unsupported.join(", ")
        )),
        (None, false) => Some(format!("unsupported ABI: {}", unsupported.join(", "))),
        (None, true) => None,
    }
}

fn abi_rank(name: &str, device_abis: &[String]) -> u8 {
    let tokens = abi_tokens_in_name(name);
    if tokens.is_empty() {
        return 0; // no ABI token: universal / unknown
    }
    let Some(primary) = device_abis.first().map(|s| canonical_abi(s)) else {
        return 3;
    };
    if tokens.iter().any(|t| *t == primary) {
        return 1;
    }
    if device_abis
        .iter()
        .skip(1)
        .any(|a| tokens.iter().any(|t| *t == canonical_abi(a)))
    {
        return 2;
    }
    3
}

/// Stable rank of assets for a device: (1) no ABI token, (2) primary ABI,
/// (3) secondary ABI, (4) other; within a rank names containing `universal`
/// come first, then original order.
pub fn rank_assets(assets: Vec<AssetInfo>, device_abis: &[String]) -> Vec<AssetInfo> {
    let mut indexed: Vec<(usize, AssetInfo)> = assets.into_iter().enumerate().collect();
    indexed.sort_by_key(|(idx, a)| {
        let rank = abi_rank(&a.name, device_abis);
        let universal = a.name.to_ascii_lowercase().contains("universal");
        (rank, if universal { 0u8 } else { 1u8 }, *idx)
    });
    indexed.into_iter().map(|(_, a)| a).collect()
}

/// Common candidate filter shared by auto-selection, `--asset` and URL asset
/// hints: only application APKs whose ABI tokens are all supported by the
/// device.
pub fn filter_device_candidates(assets: &[AssetInfo], device_abis: &[String]) -> Vec<AssetInfo> {
    assets
        .iter()
        .filter(|a| skip_reason(&a.name, device_abis).is_none())
        .cloned()
        .collect()
}

/// Filter release assets down to APK candidates compatible with the device's
/// ABI list and rank them with [`rank_assets`].
pub fn apk_candidates(assets: &[AssetInfo], device_abis: &[String]) -> Vec<AssetInfo> {
    rank_assets(filter_device_candidates(assets, device_abis), device_abis)
}

// ---- asset glob derivation -------------------------------------------

fn version_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Multi-part version-like token: `v?1.2.3`, including numeric suffixes
        // such as `.r1086.2650830c`; trailing suffix segments without a digit
        // (like `-release` or `.apk`) are deliberately not swallowed.
        Regex::new(r"(?i)v?[0-9]+(?:[._-][0-9]+)+(?:[._-][0-9A-Za-z]*[0-9][0-9A-Za-z]*)*").unwrap()
    })
}

fn is_version_separator(b: u8) -> bool {
    matches!(b, b'.' | b'_' | b'-')
}

/// Escape fnmatch metacharacters (`\`, `*`, `?`, `[`, `]`) so a literal
/// asset file name can be stored in a catalog glob.
pub fn escape_fnmatch_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Find the first multi-part version token in the ABI-masked name. Masking
/// already protects `x86_64`/`arm64`/`g990b`/`[1]`; glued prefixes are kept
/// (for example `miui14.2.1` -> `miui*.apk`). If the match starts with `v`/`V`
/// glued to a letter (`AV1.2.3`), the span starts at the digit so the prefix
/// stays `AV` (`AV*.apk`).
fn multi_version_match(file_name: &str) -> Option<(usize, usize)> {
    let masked = masked_abi_tokens(file_name);
    let m = version_token_regex().find(&masked)?;
    let end = m.end();
    let mut start = m.start();
    if start > 0
        && (masked.as_bytes()[start] == b'v' || masked.as_bytes()[start] == b'V')
        && !is_version_separator(masked.as_bytes()[start - 1])
    {
        start += 1;
    }
    Some((start, end))
}

/// Spans of standalone single-number version tokens (`v?\d+`, 1-8 digits)
/// bounded by start/end or `[._-]` characters. ABI tokens are masked first so
/// digits inside `x86_64`/`arm64` are never touched.
fn single_number_spans(file_name: &str) -> Vec<(usize, usize)> {
    let masked = masked_abi_tokens(file_name);
    let b = masked.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        let prev_ok = i == 0 || is_version_separator(b[i - 1]);
        if !prev_ok {
            i += 1;
            continue;
        }
        let mut j = i;
        if (b[j] == b'v' || b[j] == b'V') && j + 1 < b.len() && b[j + 1].is_ascii_digit() {
            j += 1;
        }
        let digits_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let ndigits = j - digits_start;
        if (1..=8).contains(&ndigits) {
            let after_ok = j == b.len() || is_version_separator(b[j]);
            if after_ok {
                out.push((i, j));
                i = j;
                continue;
            }
        }
        if ndigits > 0 {
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

struct GlobDerivation {
    result: String,
    raw: Option<String>,
    too_broad: bool,
}

fn derive_asset_glob_details(file_name: &str) -> GlobDerivation {
    let spans: Vec<(usize, usize)> = match multi_version_match(file_name) {
        Some(m) => vec![m],
        None => single_number_spans(file_name),
    };
    if spans.is_empty() {
        return GlobDerivation {
            result: escape_fnmatch_literal(file_name),
            raw: None,
            too_broad: false,
        };
    }
    let too_broad = !file_name[..spans[0].0].chars().any(|c| c.is_alphanumeric());
    let mut raw = String::new();
    let mut result = String::new();
    let mut last = 0usize;
    for (start, end) in &spans {
        let literal = &file_name[last..*start];
        raw.push_str(literal);
        raw.push('*');
        result.push_str(&escape_fnmatch_literal(literal));
        result.push('*');
        last = *end;
    }
    let tail = &file_name[last..];
    raw.push_str(tail);
    result.push_str(&escape_fnmatch_literal(tail));
    if too_broad {
        GlobDerivation {
            result: escape_fnmatch_literal(file_name),
            raw: Some(raw),
            too_broad: true,
        }
    } else {
        GlobDerivation {
            result,
            raw: Some(raw),
            too_broad: false,
        }
    }
}

/// Derive a release asset glob from the selected file name by replacing the
/// version-like token(s) with `*` (exact escaped name when there is no version
/// token or when the derived glob would be too broad).
pub fn derive_asset_glob(file_name: &str) -> String {
    derive_asset_glob_details(file_name).result
}

/// Derive the glob and verify it matches the selected asset and exactly one
/// asset in the current release. If it matches more than one asset (or is too
/// broad), fall back to the escaped exact file name and return a warning.
pub fn resolve_asset_glob(file_name: &str, release_names: &[String]) -> (String, Option<String>) {
    let explicit = escape_fnmatch_literal(file_name);
    let details = derive_asset_glob_details(file_name);
    if details.too_broad {
        let raw = details.raw.unwrap_or_else(|| file_name.to_string());
        let warn = format!(
            "derived asset glob '{}' is too broad (no literal prefix before '*'); using exact file name '{}'",
            raw, file_name
        );
        return (explicit, Some(warn));
    }
    let glob = details.result;
    let selected_matches = catalog::fnmatch(&glob, file_name);
    let count = release_names
        .iter()
        .filter(|n| catalog::fnmatch(&glob, n))
        .count();
    if selected_matches && count == 1 {
        return (glob, None);
    }
    let raw = details.raw.unwrap_or_else(|| glob.clone());
    if count > 1 {
        let warn = format!(
            "derived asset glob '{}' matches {} assets in this release; using exact file name '{}' (use --asset to choose a pattern)",
            raw, count, file_name
        );
        return (explicit, Some(warn));
    }
    let warn = format!(
        "derived asset glob '{}' does not uniquely match the selected asset; using exact file name '{}'",
        raw, file_name
    );
    (explicit, Some(warn))
}

/// Turn an application label (or repository name) into a local catalog id
/// (`[a-z0-9-]`, max 64 chars). Returns an empty string when nothing usable
/// remains.
pub fn slugify_id(s: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.truncate(64);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Validate an explicit or generated local catalog id.
pub fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .unwrap_or(false)
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!(
            "invalid app id '{}' (expected lowercase slug [a-z0-9][a-z0-9-]*, max 64 chars)",
            id
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_parsing_table() {
        let gh = parse_target("RikkaApps/Shizuku").unwrap();
        assert_eq!(gh.source, Source::Github);
        assert_eq!(gh.repo, "RikkaApps/Shizuku");
        assert_eq!(gh.asset_hint, None);

        for input in [
            "https://github.com/RikkaApps/Shizuku",
            "https://github.com/RikkaApps/Shizuku/",
            "https://github.com/RikkaApps/Shizuku.git",
            "https://github.com/RikkaApps/Shizuku?tab=readme#top",
            "https://github.com/RikkaApps/Shizuku/tree/master",
            "https://github.com/RikkaApps/Shizuku/releases/tag/v13.6.0",
            "https://github.com/RikkaApps/Shizuku/releases",
            "github.com/RikkaApps/Shizuku",
        ] {
            let t = parse_target(input).unwrap_or_else(|e| panic!("{input}: {e:#}"));
            assert_eq!(t.source, Source::Github, "{input}");
            assert_eq!(t.repo, "RikkaApps/Shizuku", "{input}");
            assert_eq!(t.asset_hint, None, "{input}");
        }

        let asset = parse_target(
            "https://github.com/RikkaApps/Shizuku/releases/download/v13.6.0/shizuku-v13.6.0-release.apk?x=1#frag",
        )
        .unwrap();
        assert_eq!(asset.repo, "RikkaApps/Shizuku");
        assert_eq!(
            asset.asset_hint.as_deref(),
            Some("shizuku-v13.6.0-release.apk")
        );

        for input in [
            "https://gitlab.com/AuroraOSS/AuroraStore",
            "gitlab.com/AuroraOSS/AuroraStore",
            "https://gitlab.com/AuroraOSS/AuroraStore.git",
            "https://gitlab.com/AuroraOSS/AuroraStore/-/releases/4.8.6",
            "https://gitlab.com/AuroraOSS/AuroraStore/-/tree/main?x=1",
        ] {
            let t = parse_target(input).unwrap_or_else(|e| panic!("{input}: {e:#}"));
            assert_eq!(t.source, Source::Gitlab, "{input}");
            assert_eq!(t.repo, "AuroraOSS/AuroraStore", "{input}");
        }

        let nested =
            parse_target("https://gitlab.com/group/sub/project.name/-/releases/v1.0?x=1#y")
                .unwrap();
        assert_eq!(nested.source, Source::Gitlab);
        assert_eq!(nested.repo, "group/sub/project.name");
        assert_eq!(nested.asset_hint, None);

        let gl_asset =
            parse_target("https://gitlab.com/group/sub/app/-/releases/v1.0/downloads/app-1.0.apk")
                .unwrap();
        assert_eq!(gl_asset.repo, "group/sub/app");
        assert_eq!(gl_asset.asset_hint.as_deref(), Some("app-1.0.apk"));

        for bad in [
            "",
            "git@github.com:RikkaApps/Shizuku.git",
            "ssh://git@github.com/RikkaApps/Shizuku",
            "http://github.com/RikkaApps/Shizuku",
            "ftp://github.com/RikkaApps/Shizuku",
            "https://example.com/RikkaApps/Shizuku",
            "https://gitlab.example.com/group/proj",
            "https://github.com/onlyowner",
            "https://gitlab.com/onlygroup",
            "https://github.com/owner/../evil",
            "https://gitlab.com/group/../evil",
            "owner/repo/extra",
            "example.com/owner/repo",
            "owner/repo with space",
            "https://github.com/owner/repo/releases/download/v1",
            "https://github.com/@owner/repo",
            "https://github.com:443/owner/repo",
        ] {
            let err = parse_target(bad).unwrap_err();
            assert!(!format!("{err:#}").is_empty(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn channel_parsing() {
        assert_eq!(parse_channel("stable").unwrap(), Channel::Stable);
        assert_eq!(parse_channel("PRERELEASE").unwrap(), Channel::Prerelease);
        assert!(parse_channel("beta").is_err());
    }

    fn asset(name: &str) -> AssetInfo {
        AssetInfo {
            name: name.to_string(),
            size: Some(10),
            url: format!("https://github.com/o/r/releases/download/v1/{}", name),
            digest: None,
            api_url: None,
        }
    }

    #[test]
    fn abi_token_detection() {
        let cases = [
            ("app-arm64-v8a.apk", Some("arm64-v8a")),
            ("app_arm64.apk", Some("arm64-v8a")),
            ("app-aarch64.apk", Some("arm64-v8a")),
            ("app-armeabi-v7a.apk", Some("armeabi-v7a")),
            ("app-armv7.apk", Some("armeabi-v7a")),
            ("app-armeabi.apk", Some("armeabi-v7a")),
            ("app-x86_64.apk", Some("x86_64")),
            ("app-x86.apk", Some("x86")),
            ("app-universal.apk", None),
            ("app-arm64-v8a-release.apk", Some("arm64-v8a")),
            ("app-arm64x.apk", None),
            ("app-x86x.apk", None),
        ];
        for (name, want) in cases {
            assert_eq!(abi_in_asset_name(name), want, "{name}");
        }
        assert_eq!(
            abi_tokens_in_name("app-arm64-v8a-x86.apk"),
            vec!["arm64-v8a", "x86"]
        );
        assert_eq!(abi_tokens_in_name("app-x86_64.apk"), vec!["x86_64"]);
        assert_eq!(abi_tokens_in_name("app-riscv64.apk"), vec!["riscv64"]);
        assert_eq!(abi_tokens_in_name("app-mips64.apk"), vec!["mips64"]);
    }

    #[test]
    fn candidate_filter_and_ranking() {
        let assets = vec![
            asset("app-x86_64.apk"),
            asset("app-debug.apk"),
            asset("app-armeabi-v7a.apk"),
            asset("app-arm64-v8a.apk"),
            asset("app-symbols.apk"),
            asset("app-universal.apk"),
            asset("app.apk.sha256"),
            asset("app.idsig"),
            asset("notes.apk"),
        ];
        let dev = vec!["arm64-v8a".to_string(), "armeabi-v7a".to_string()];
        let names: Vec<String> = apk_candidates(&assets, &dev)
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "app-universal.apk",
                "notes.apk",
                "app-arm64-v8a.apk",
                "app-armeabi-v7a.apk"
            ]
        );
        // Without a universal asset the primary ABI wins over secondary.
        let assets2 = vec![asset("app-armeabi-v7a.apk"), asset("app-arm64-v8a.apk")];
        let ranked = apk_candidates(&assets2, &dev);
        assert_eq!(ranked[0].name, "app-arm64-v8a.apk");
        // Any unsupported ABI token excludes the asset.
        let mixed = vec![asset("app-arm64-v8a-x86.apk"), asset("app-universal.apk")];
        let names: Vec<String> = filter_device_candidates(&mixed, &dev)
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, vec!["app-universal.apk"]);
        // riscv64/mips tokens are recognised and filtered on arm/x86.
        let exotic = vec![
            asset("app-arm64-v8a-1.0.0.apk"),
            asset("app-riscv64-1.0.0.apk"),
            asset("app-mips64-1.0.0.apk"),
        ];
        let names: Vec<String> = filter_device_candidates(&exotic, &dev)
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, vec!["app-arm64-v8a-1.0.0.apk"]);
        let only_riscv = vec![asset("app-riscv64-1.0.0.apk")];
        assert!(apk_candidates(&only_riscv, &dev).is_empty());
        // Stable order inside a rank, universal tie-break.
        let assets3 = vec![asset("b.apk"), asset("a.apk")];
        let ranked3 = apk_candidates(&assets3, &dev);
        assert_eq!(ranked3[0].name, "b.apk");
        assert_eq!(ranked3[1].name, "a.apk");
        let assets4 = vec![asset("a.apk"), asset("a-universal.apk")];
        let ranked4 = apk_candidates(&assets4, &dev);
        assert_eq!(ranked4[0].name, "a-universal.apk");
    }

    #[test]
    fn asset_glob_derivation_cases() {
        assert_eq!(
            derive_asset_glob("gem_wallet_universal_2.114.116.apk"),
            "gem_wallet_universal_*.apk"
        );
        assert_eq!(
            derive_asset_glob("shizuku-v13.6.0.r1086.2650830c-release.apk"),
            "shizuku-*-release.apk"
        );
        assert_eq!(
            derive_asset_glob("AuroraStore-4.8.6.apk"),
            "AuroraStore-*.apk"
        );
        assert_eq!(derive_asset_glob("app-universal.apk"), "app-universal.apk");
        assert_eq!(derive_asset_glob("app-2.apk"), "app-*.apk");
        // Too broad: no alphanumeric literal before `*` -> exact name.
        assert_eq!(derive_asset_glob("1.2.3.apk"), "1.2.3.apk");
        assert_eq!(derive_asset_glob("-1.2.3.apk"), "-1.2.3.apk");
        // fnmatch metacharacters are escaped in literal parts.
        assert_eq!(
            derive_asset_glob("weird[1]-1.2.3.apk"),
            "weird\\[1\\]-*.apk"
        );
        assert_eq!(derive_asset_glob("weird[1].apk"), "weird\\[1\\].apk");
        assert_eq!(derive_asset_glob("*-release.apk"), "\\*-release.apk");
    }

    #[test]
    fn asset_glob_single_number_version_tokens() {
        assert_eq!(
            derive_asset_glob("clock-10-foss-release.apk"),
            "clock-*-foss-release.apk"
        );
        assert_eq!(
            derive_asset_glob("messages-27-foss-release.apk"),
            "messages-*-foss-release.apk"
        );
        assert_eq!(derive_asset_glob("app-release-10.apk"), "app-release-*.apk");
        assert_eq!(derive_asset_glob("app-v10-arm64.apk"), "app-*-arm64.apk");
        assert_eq!(
            derive_asset_glob("app-x86_64-1.0.7.apk"),
            "app-x86_64-*.apk"
        );
        assert_eq!(derive_asset_glob("foo-1-bar-2.apk"), "foo-*-bar-*.apk");
        // Not version tokens: ABI/alphanumeric/bracketed digits stay literal.
        assert_eq!(derive_asset_glob("app-arm64-v8a.apk"), "app-arm64-v8a.apk");
        assert_eq!(derive_asset_glob("sm-g990b.apk"), "sm-g990b.apk");
        assert_eq!(derive_asset_glob("weird[1].apk"), "weird\\[1\\].apk");
        // 1-8 digits only.
        assert_eq!(derive_asset_glob("app-12345678.apk"), "app-*.apk");
        assert_eq!(derive_asset_glob("app-123456789.apk"), "app-123456789.apk");

        let (glob, warn) = resolve_asset_glob(
            "clock-10-foss-release.apk",
            &["clock-10-foss-release.apk".to_string()],
        );
        assert_eq!(glob, "clock-*-foss-release.apk");
        assert!(warn.is_none(), "{warn:?}");
        let (glob, warn) = resolve_asset_glob(
            "clock-10-foss-release.apk",
            &[
                "clock-10-foss-release.apk".to_string(),
                "clock-11-foss-release.apk".to_string(),
            ],
        );
        assert_eq!(glob, "clock-10-foss-release.apk");
        assert!(warn.unwrap().contains("matches 2 assets"));
    }

    #[test]
    fn skip_reasons_table() {
        let dev = vec!["arm64-v8a".to_string(), "armeabi-v7a".to_string()];
        assert_eq!(
            skip_reason("notes.txt", &dev).as_deref(),
            Some("not an APK asset")
        );
        assert_eq!(
            skip_reason("app.apk.idsig", &dev).as_deref(),
            Some("signature sidecar")
        );
        assert_eq!(
            skip_reason("app.aab", &dev).as_deref(),
            Some("bundle archive")
        );
        assert_eq!(
            skip_reason("app-debug.apk", &dev).as_deref(),
            Some("debug build")
        );
        assert_eq!(
            skip_reason("app-debug-x86_64.apk", &dev).as_deref(),
            Some("debug build (unsupported ABI: x86_64)")
        );
        assert_eq!(
            skip_reason("app-x86_64.apk", &dev).as_deref(),
            Some("unsupported ABI: x86_64")
        );
        assert_eq!(
            skip_reason("app-symbols.apk", &dev).as_deref(),
            Some("symbols artifact")
        );
        assert_eq!(
            skip_reason("app-mapping.apk", &dev).as_deref(),
            Some("mapping file")
        );
        assert_eq!(
            skip_reason("app-sources.apk", &dev).as_deref(),
            Some("sources artifact")
        );
        assert_eq!(
            skip_reason("app-sha256.apk", &dev).as_deref(),
            Some("checksum artifact")
        );
        assert_eq!(
            skip_reason("app-checksums.apk", &dev).as_deref(),
            Some("checksum artifact")
        );
        assert_eq!(skip_reason("app-release.apk", &dev), None);
        assert_eq!(skip_reason("app-arm64-v8a.apk", &dev), None);
    }

    #[test]
    fn asset_glob_glued_multi_part_and_unicode_prefix() {
        let cases = [
            ("miui14.2.1.apk", "miui*.apk"),
            ("app-r1.2.3.apk", "app-r*.apk"),
            ("app2.1.0.apk", "app*.apk"),
            ("AV1.2.3.apk", "AV*.apk"),
            (
                "shizuku-v13.6.0.r1086.2650830c-release.apk",
                "shizuku-*-release.apk",
            ),
            ("app-x86_64-1.0.7.apk", "app-x86_64-*.apk"),
            ("clock-10-foss-release.apk", "clock-*-foss-release.apk"),
            ("weird[1]-1.2.3.apk", "weird\\[1\\]-*.apk"),
            ("1.2.3.apk", "1.2.3.apk"),
            ("-1.2.3.apk", "-1.2.3.apk"),
            ("app-123456789.apk", "app-123456789.apk"),
            ("sm-g990b.apk", "sm-g990b.apk"),
            ("app-arm64-v8a.apk", "app-arm64-v8a.apk"),
            ("сборка-10-release.apk", "сборка-*-release.apk"),
            ("app-1.2.3-b-10.apk", "app-*-b-10.apk"),
        ];
        for (name, want) in cases {
            assert_eq!(derive_asset_glob(name), want, "{name}");
        }
        for (name, want) in [
            ("miui14.2.1.apk", "miui*.apk"),
            ("AV1.2.3.apk", "AV*.apk"),
            ("app-x86_64-1.0.7.apk", "app-x86_64-*.apk"),
            ("сборка-10-release.apk", "сборка-*-release.apk"),
        ] {
            let (glob, warn) = resolve_asset_glob(name, &[name.to_string()]);
            assert_eq!(glob, want, "{name}");
            assert!(warn.is_none(), "{name}: {warn:?}");
        }
        for name in ["1.2.3.apk", "-1.2.3.apk"] {
            let (glob, warn) = resolve_asset_glob(name, &[name.to_string()]);
            assert_eq!(glob, name);
            assert!(warn.unwrap().contains("too broad"), "{name}");
        }
    }

    #[test]
    fn asset_glob_resolution_ambiguous_falls_back_to_exact() {
        let (glob, warn) = resolve_asset_glob(
            "app-1.2.3.apk",
            &["app-1.2.3.apk".to_string(), "app-1.2.4.apk".to_string()],
        );
        assert_eq!(glob, "app-1.2.3.apk");
        assert!(warn.unwrap().contains("matches 2 assets"));
        let (glob, warn) = resolve_asset_glob(
            "app-1.2.3.apk",
            &[
                "app-1.2.3.apk".to_string(),
                "app-1.2.3.apk.idsig".to_string(),
            ],
        );
        // `.apk.idsig` is not matched by the `*.apk` glob.
        assert_eq!(glob, "app-*.apk");
        assert!(warn.is_none());
        // Too broad glob -> exact name + warning.
        let (glob, warn) = resolve_asset_glob("1.2.3.apk", &["1.2.3.apk".to_string()]);
        assert_eq!(glob, "1.2.3.apk");
        assert!(warn.unwrap().contains("too broad"));
    }

    #[test]
    fn asset_glob_escapes_literal_fnmatch_metacharacters() {
        let names = vec![
            "weird[1]-1.2.3.apk".to_string(),
            "weird1-9.9.9.apk".to_string(),
        ];
        let (glob, warn) = resolve_asset_glob("weird[1]-1.2.3.apk", &names);
        assert!(warn.is_none(), "{warn:?}");
        assert_eq!(glob, "weird\\[1\\]-*.apk");
        assert!(catalog::fnmatch(&glob, "weird[1]-1.2.3.apk"));
        assert!(!catalog::fnmatch(&glob, "weird1-9.9.9.apk"));

        // Ambiguous fallback keeps the literal name escaped.
        let names = vec![
            "weird[1]-1.2.3.apk".to_string(),
            "weird[1]-2.0.0.apk".to_string(),
            "weird1-1.2.3.apk".to_string(),
        ];
        let (glob, warn) = resolve_asset_glob("weird[1]-1.2.3.apk", &names);
        assert_eq!(glob, "weird\\[1\\]-1.2.3.apk");
        assert!(warn.unwrap().contains("matches 2 assets"));
        assert!(catalog::fnmatch(&glob, "weird[1]-1.2.3.apk"));
        assert!(!catalog::fnmatch(&glob, "weird[1]-2.0.0.apk"));
        assert!(!catalog::fnmatch(&glob, "weird1-1.2.3.apk"));

        // Plain exact fallback for a name without a version token.
        let names = vec!["weird[1].apk".to_string(), "weird1.apk".to_string()];
        let (glob, warn) = resolve_asset_glob("weird[1].apk", &names);
        assert_eq!(glob, "weird\\[1\\].apk");
        assert!(warn.is_none());
        assert!(catalog::fnmatch(&glob, "weird[1].apk"));
        assert!(!catalog::fnmatch(&glob, "weird1.apk"));
    }

    #[test]
    fn slug_and_id_validation() {
        assert_eq!(slugify_id("Gem Wallet"), "gem-wallet");
        assert_eq!(slugify_id("  Shizuku!!  "), "shizuku");
        assert_eq!(slugify_id("Яндекс"), "");
        assert_eq!(slugify_id("A_B"), "a-b");
        assert!(validate_id("my-app").is_ok());
        assert!(validate_id("my_app").is_err());
        assert!(validate_id("My-App").is_err());
        assert!(validate_id("-bad").is_err());
        assert!(validate_id("").is_err());
    }
}
