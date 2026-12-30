//! Curated catalog + external repositories: validation, fnmatch globs,
//! asset selection and resolution with first-wins duplicate handling.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::model::AssetInfo;
use crate::util::atomic_write_mode;
use crate::version::{extract_release_version, parse_numeric_version, DEFAULT_VERSION_REGEX};

pub const BUILTIN_REPO_NAME: &str = "builtin";
pub const LOCAL_REPO_NAME: &str = "local";
pub const LOCAL_CATALOG_NAME: &str = "local catalog";
pub const BUILTIN_CATALOG_JSON: &str = include_str!("../catalog/repositories.json");

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Prerelease,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Catalog {
    pub schema: u32,
    pub name: String,
    pub apps: Vec<App>,
}

/// Release provider for a catalog app.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Github,
    Gitlab,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::Github => "github",
            Source::Gitlab => "gitlab",
        }
    }
}

/// Cache key for per-repository release data: GitHub keeps `owner/repo`,
/// GitLab uses the `gitlab:` prefix so the two providers never collide.
pub fn release_cache_key(app: &App) -> String {
    match app.source {
        Source::Github => app.repo.clone(),
        Source::Gitlab => format!("gitlab:{}", app.repo),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct App {
    pub id: String,
    pub name: String,
    pub package: String,
    pub repo: String,
    /// Release provider (`github` default, or `gitlab`).
    #[serde(default)]
    pub source: Source,
    pub asset: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    pub channel: Channel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_regex: Option<String>,
    #[serde(default)]
    pub cert_sha256: Option<String>,
    #[serde(default)]
    pub splits: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

pub fn package_regex() -> Regex {
    Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$").unwrap()
}
pub fn id_regex() -> Regex {
    Regex::new(r"^[a-z0-9][a-z0-9_-]*$").unwrap()
}
pub fn repo_regex() -> Regex {
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*$").unwrap()
}

/// GitLab project path: at least `group/project`, nested groups allowed;
/// each segment uses `[A-Za-z0-9_.-]`, no `.`/`..` segments, no leading dot.
pub fn valid_gitlab_project(repo: &str) -> bool {
    if repo.is_empty() || repo.len() > 200 {
        return false;
    }
    let segs: Vec<&str> = repo.split('/').collect();
    if segs.len() < 2 {
        return false;
    }
    segs.iter().all(|seg| {
        !seg.is_empty()
            && *seg != "."
            && *seg != ".."
            && !seg.starts_with('.')
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

fn valid_glob(g: &str) -> bool {
    !g.is_empty()
        && g != "."
        && g != ".."
        && !g.contains('/')
        && !g.chars().any(|c| c.is_control() || c == '\0')
}

impl App {
    pub fn version_regex_str(&self) -> &str {
        self.version_regex
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_VERSION_REGEX)
    }

    pub fn compiled_version_regex(&self) -> Result<Regex> {
        Regex::new(self.version_regex_str())
            .with_context(|| format!("app '{}': invalid version_regex", self.id))
    }

    /// Extract + validate the release version from a tag (fallback: release name).
    pub fn release_version(&self, tag: &str, name: Option<&str>) -> Option<String> {
        let re = self.compiled_version_regex().ok()?;
        for text in [Some(tag), name].into_iter().flatten() {
            if let Some(raw) = extract_release_version(&re, text) {
                if parse_numeric_version(&raw).is_some() {
                    return Some(raw);
                }
            }
        }
        None
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        let id_re = id_regex();
        if !id_re.is_match(&self.id) || self.id.len() > 64 {
            return Err(format!(
                "id '{}' is not a lowercase slug ([a-z0-9][a-z0-9_-]*)",
                self.id
            ));
        }
        if self.name.trim().is_empty() || self.name.chars().any(|c| c.is_control()) {
            return Err(format!("app '{}': invalid name", self.id));
        }
        if !package_regex().is_match(&self.package) {
            return Err(format!(
                "app '{}': invalid package '{}'",
                self.id, self.package
            ));
        }
        match self.source {
            Source::Github => {
                let repo_re = repo_regex();
                if !repo_re.is_match(&self.repo)
                    || self.repo.split('/').any(|p| p == "." || p == "..")
                    || self.repo.len() > 140
                {
                    return Err(format!(
                        "app '{}': invalid GitHub repo '{}' (expected owner/name)",
                        self.id, self.repo
                    ));
                }
            }
            Source::Gitlab => {
                if !valid_gitlab_project(&self.repo) {
                    return Err(format!(
                        "app '{}': invalid GitLab project '{}' (expected group[/sub...]/project with segments [A-Za-z0-9_.-])",
                        self.id, self.repo
                    ));
                }
            }
        }
        if self.asset.is_empty() {
            return Err(format!(
                "app '{}': asset patterns must not be empty",
                self.id
            ));
        }
        for g in self.asset.iter().chain(self.exclude.iter()) {
            if !valid_glob(g) {
                return Err(format!("app '{}': invalid asset glob '{}'", self.id, g));
            }
        }
        if let Some(re_s) = &self.version_regex {
            if re_s.is_empty() {
                return Err(format!("app '{}': version_regex is empty", self.id));
            }
            if let Err(e) = Regex::new(re_s) {
                return Err(format!(
                    "app '{}': invalid version_regex '{}': {}",
                    self.id, re_s, e
                ));
            }
        }
        if let Some(cert) = &self.cert_sha256 {
            if cert.len() != 64 || !cert.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!(
                    "app '{}': cert_sha256 must be 64 hex characters",
                    self.id
                ));
            }
        }
        Ok(())
    }

    pub fn normalized_cert(&self) -> Option<String> {
        self.cert_sha256
            .as_deref()
            .and_then(crate::policy::normalize_pin)
    }
}

impl Catalog {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.schema != 1 {
            return Err(format!(
                "unsupported catalog schema {} (expected 1)",
                self.schema
            ));
        }
        if self.name.trim().is_empty() {
            return Err("catalog name is empty".to_string());
        }
        let mut ids = BTreeSet::new();
        let mut pkgs = BTreeSet::new();
        for app in &self.apps {
            app.validate()?;
            if !ids.insert(app.id.clone()) {
                return Err(format!("duplicate app id '{}' in catalog", app.id));
            }
            if !pkgs.insert(app.package.clone()) {
                return Err(format!("duplicate package '{}' in catalog", app.package));
            }
        }
        Ok(())
    }
}

pub fn parse_catalog(text: &str) -> Result<Catalog> {
    let cat: Catalog = serde_json::from_str(text).context("invalid catalog JSON")?;
    cat.validate()
        .map_err(|e| anyhow!("catalog validation failed: {}", e))?;
    Ok(cat)
}

pub fn load_builtin() -> Result<Catalog> {
    parse_catalog(BUILTIN_CATALOG_JSON).map_err(|e| anyhow!("builtin catalog is invalid: {}", e))
}

/// Load `<data>/local-catalog.json` (`None` when the file does not exist yet).
pub fn load_local_catalog(path: &Path) -> Result<Option<Catalog>> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read local catalog {}", path.display())),
    };
    let cat = parse_catalog(&text)
        .with_context(|| format!("invalid local catalog {}", path.display()))?;
    Ok(Some(cat))
}

/// Atomically write the local catalog with mode 0600 (tmp file + rename).
pub fn save_local_catalog(path: &Path, cat: &Catalog) -> Result<()> {
    cat.validate()
        .map_err(|e| anyhow!("local catalog validation failed: {}", e))?;
    let mut data = serde_json::to_vec_pretty(cat)?;
    data.push(b'\n');
    atomic_write_mode(path, &data, Some(0o600))
}

/// `fnmatch`-style glob match supporting `*`, `?`, `[...]` (with `!`/`^`
/// negation and ranges) and backslash escapes.
pub fn fnmatch(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Memoized recursion: states are (pi, ti).
    let mut memo = vec![vec![None; t.len() + 1]; p.len() + 1];
    fn rec(
        p: &[char],
        t: &[char],
        pi: usize,
        ti: usize,
        memo: &mut Vec<Vec<Option<bool>>>,
    ) -> bool {
        if let Some(v) = memo[pi][ti] {
            return v;
        }
        let res = if pi == p.len() {
            ti == t.len()
        } else {
            match p[pi] {
                '*' => {
                    // Collapse consecutive '*'.
                    let mut next = pi + 1;
                    while next < p.len() && p[next] == '*' {
                        next += 1;
                    }
                    // Match zero chars, or consume one char and stay at '*'.
                    rec(p, t, next, ti, memo) || (ti < t.len() && rec(p, t, pi, ti + 1, memo))
                }
                '?' => ti < t.len() && rec(p, t, pi + 1, ti + 1, memo),
                '[' => {
                    if let Some((matched, next_pi)) = match_class(p, pi, t.get(ti).copied()) {
                        matched && ti < t.len() && rec(p, t, next_pi, ti + 1, memo)
                    } else {
                        // Unclosed '[': treat literally.
                        ti < t.len() && t[ti] == '[' && rec(p, t, pi + 1, ti + 1, memo)
                    }
                }
                '\\' => {
                    let ch = if pi + 1 < p.len() { p[pi + 1] } else { '\\' };
                    let next_pi = if pi + 1 < p.len() { pi + 2 } else { pi + 1 };
                    ti < t.len() && t[ti] == ch && rec(p, t, next_pi, ti + 1, memo)
                }
                c => ti < t.len() && t[ti] == c && rec(p, t, pi + 1, ti + 1, memo),
            }
        };
        memo[pi][ti] = Some(res);
        res
    }
    rec(&p, &t, 0, 0, &mut memo)
}

/// Parse a `[...]` class starting at `p[pi] == '['`. Returns (matches_char, next_pattern_index)
/// or None when the class is not closed.
fn match_class(p: &[char], pi: usize, ch: Option<char>) -> Option<(bool, usize)> {
    let mut i = pi + 1;
    let mut negate = false;
    if i < p.len() && (p[i] == '!' || p[i] == '^') {
        negate = true;
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            let res = if negate { !matched } else { matched };
            return Some((ch.is_some() && res, i + 1));
        }
        first = false;
        let lo = if p[i] == '\\' && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            p[i]
        };
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let hi = p[i + 2];
            if let Some(c) = ch {
                if lo <= c && c <= hi {
                    matched = true;
                }
            }
            i += 3;
        } else {
            if ch == Some(lo) {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    Ambiguous {
        pattern: String,
        matches: Vec<String>,
    },
    NoMatch {
        available: Vec<String>,
    },
}

impl std::fmt::Display for SelectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SelectError::Ambiguous { pattern, matches } => write!(
                f,
                "ambiguous asset selection: pattern '{}' matched {} assets [{}]; \
                 set splits: true for split APK sets or narrow the asset globs",
                pattern,
                matches.len(),
                matches.join(", ")
            ),
            SelectError::NoMatch { available } => write!(
                f,
                "no release asset matches the catalog globs; release assets: [{}]",
                available.join(", ")
            ),
        }
    }
}

impl std::error::Error for SelectError {}

/// Pick release assets according to the app's globs.
///
/// Patterns are tried in order; `exclude` globs always remove assets. The first
/// pattern with matches decides: one match -> that asset; multiple -> the whole
/// set when `splits: true`, otherwise an `Ambiguous` error listing candidates.
pub fn select_assets(
    app: &App,
    assets: &[AssetInfo],
) -> std::result::Result<Vec<AssetInfo>, SelectError> {
    let eligible: Vec<&AssetInfo> = assets
        .iter()
        .filter(|a| !app.exclude.iter().any(|ex| fnmatch(ex, &a.name)))
        .collect();
    for glob in &app.asset {
        let matches: Vec<AssetInfo> = eligible
            .iter()
            .filter(|a| fnmatch(glob, &a.name))
            .map(|a| (*a).clone())
            .collect();
        if matches.is_empty() {
            continue;
        }
        if matches.len() == 1 {
            return Ok(matches);
        }
        if app.splits {
            return Ok(matches);
        }
        return Err(SelectError::Ambiguous {
            pattern: glob.clone(),
            matches: matches.into_iter().map(|a| a.name).collect(),
        });
    }
    Err(SelectError::NoMatch {
        available: assets.iter().map(|a| a.name.clone()).collect(),
    })
}

/// An app resolved from the builtin catalog or an external repository.
#[derive(Clone, Debug)]
pub struct ResolvedApp {
    pub app: App,
    pub origin: String,
}

#[derive(Debug)]
pub struct CatalogSet {
    pub builtin: Catalog,
    /// `<data>/local-catalog.json` when present.
    pub local: Option<Catalog>,
    pub apps: Vec<ResolvedApp>,
    pub warnings: Vec<String>,
    /// Repository names in resolution order: `builtin` first, then valid
    /// external repositories (the local catalog is tracked separately in `local`).
    pub repo_names: Vec<String>,
}

impl CatalogSet {
    pub fn find(&self, id_or_pkg: &str) -> Option<&ResolvedApp> {
        self.apps
            .iter()
            .find(|r| r.app.id == id_or_pkg || r.app.package == id_or_pkg)
    }
    pub fn enabled(&self) -> impl Iterator<Item = &ResolvedApp> {
        self.apps.iter().filter(|r| r.app.enabled)
    }
}

/// Load an external repo's catalog from its cached copy.
pub fn load_external_catalog(name: &str, source: &str, cache_dir: &Path) -> Result<Catalog> {
    if name == BUILTIN_REPO_NAME || name == LOCAL_REPO_NAME || !id_regex().is_match(name) {
        bail!(
            "invalid repository name '{}' (expected lowercase slug [a-z0-9][a-z0-9_-]*)",
            name
        );
    }
    let text = match crate::http::url_scheme(source) {
        Some(scheme) if scheme == "https" => {
            let cache = cache_dir.join(format!("{}.json", name));
            fs::read_to_string(&cache).with_context(|| {
                format!(
                    "repository '{}' is not cached at {} (re-run `apkm repo add {} {}`)",
                    name,
                    cache.display(),
                    name,
                    source
                )
            })?
        }
        Some(scheme) if scheme == "http" => {
            bail!(
                "repository '{}' uses an insecure http URL; only https URLs or local paths are allowed",
                name
            );
        }
        Some(scheme) if scheme == "file" => {
            let idx = source.find("://").unwrap_or(0);
            let rest = &source[idx + 3..];
            let raw = rest.strip_prefix("localhost").unwrap_or(rest);
            fs::read_to_string(raw).with_context(|| format!("read repository catalog {}", raw))?
        }
        Some(other) => bail!(
            "repository '{}' has unsupported URL scheme '{}' (expected https:// or a local path)",
            name,
            other
        ),
        None => fs::read_to_string(source)
            .with_context(|| format!("read repository catalog {}", source))?,
    };
    parse_catalog(&text).with_context(|| format!("repository '{}'", name))
}

/// Resolve builtin + local + configured external repos, in that order. Later
/// duplicates (by id or package) are ignored with a warning; the first wins.
pub fn resolve(
    config: &crate::config::Config,
    repos_cache_dir: &Path,
    local_catalog_path: &Path,
) -> Result<CatalogSet> {
    let builtin = load_builtin()?;
    let local = load_local_catalog(local_catalog_path)?;
    let mut apps: Vec<ResolvedApp> = Vec::new();
    let mut warnings = Vec::new();
    let mut repo_names = vec![BUILTIN_REPO_NAME.to_string()];
    for app in &builtin.apps {
        apps.push(ResolvedApp {
            app: app.clone(),
            origin: BUILTIN_REPO_NAME.to_string(),
        });
    }
    if let Some(local_cat) = &local {
        for app in &local_cat.apps {
            let dup_id = apps.iter().find(|r| r.app.id == app.id);
            if let Some(existing) = dup_id {
                warnings.push(format!(
                    "duplicate app id '{}' in the local catalog ignored (kept from '{}')",
                    app.id, existing.origin
                ));
                continue;
            }
            let dup_pkg = apps.iter().find(|r| r.app.package == app.package);
            if let Some(existing) = dup_pkg {
                warnings.push(format!(
                    "duplicate package '{}' (app '{}') in the local catalog ignored (kept from '{}')",
                    app.package, app.id, existing.origin
                ));
                continue;
            }
            apps.push(ResolvedApp {
                app: app.clone(),
                origin: LOCAL_REPO_NAME.to_string(),
            });
        }
    }
    for repo in &config.repos {
        if repo.name == LOCAL_REPO_NAME {
            warnings.push(format!(
                "repository '{}' skipped: reserved for the local catalog",
                repo.name
            ));
            continue;
        }
        if repo.name == BUILTIN_REPO_NAME || !id_regex().is_match(&repo.name) {
            warnings.push(format!(
                "repository '{}' skipped: invalid repository name (expected lowercase slug [a-z0-9][a-z0-9_-]*)",
                repo.name
            ));
            continue;
        }
        repo_names.push(repo.name.clone());
        let cat = match load_external_catalog(&repo.name, &repo.url, repos_cache_dir) {
            Ok(c) => c,
            Err(e) => {
                warnings.push(format!("repository '{}' skipped: {:#}", repo.name, e));
                continue;
            }
        };
        for app in cat.apps {
            let dup_id = apps.iter().find(|r| r.app.id == app.id);
            if let Some(existing) = dup_id {
                warnings.push(format!(
                    "duplicate app id '{}' in repository '{}' ignored (kept from '{}')",
                    app.id, repo.name, existing.origin
                ));
                continue;
            }
            let dup_pkg = apps.iter().find(|r| r.app.package == app.package);
            if let Some(existing) = dup_pkg {
                warnings.push(format!(
                    "duplicate package '{}' (app '{}') in repository '{}' ignored (kept from '{}')",
                    app.package, app.id, repo.name, existing.origin
                ));
                continue;
            }
            apps.push(ResolvedApp {
                app,
                origin: repo.name.clone(),
            });
        }
    }
    Ok(CatalogSet {
        builtin,
        local,
        apps,
        warnings,
        repo_names,
    })
}

/// Parse + validate an external catalog file/bytes (used by `repo add`).
pub fn parse_external_catalog(text: &str) -> Result<Catalog> {
    parse_catalog(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> AssetInfo {
        AssetInfo {
            name: name.to_string(),
            size: Some(10),
            url: format!("https://github.com/o/r/releases/download/v1/{}", name),
            digest: None,
            api_url: None,
        }
    }

    fn app(id: &str, asset_globs: &[&str]) -> App {
        App {
            id: id.to_string(),
            name: "Test App".to_string(),
            package: format!("com.example.{}", id),
            repo: "owner/repo".to_string(),
            source: Source::Github,
            asset: asset_globs.iter().map(|s| s.to_string()).collect(),
            exclude: vec![],
            channel: Channel::Stable,
            version_regex: None,
            cert_sha256: None,
            splits: false,
            enabled: true,
        }
    }

    #[test]
    fn fnmatch_basics() {
        assert!(fnmatch(
            "shizuku-*-release.apk",
            "shizuku-v13.6.0.r1086-release.apk"
        ));
        assert!(!fnmatch("shizuku-*-release.apk", "shizuku-release.apk"));
        assert!(fnmatch("*.apk", "a.apk"));
        assert!(!fnmatch("*.apk", "a.apks"));
        assert!(fnmatch("app-?.apk", "app-1.apk"));
        assert!(!fnmatch("app-?.apk", "app-12.apk"));
        assert!(fnmatch("a[bc]d", "abd"));
        assert!(!fnmatch("a[bc]d", "aed"));
        assert!(fnmatch("a[!bc]d", "aed"));
        assert!(fnmatch("a[a-c]d", "abd"));
        assert!(fnmatch("a\\*b", "a*b"));
        assert!(!fnmatch("a\\*b", "axb"));
        assert!(fnmatch("", ""));
        assert!(!fnmatch("", "x"));
        assert!(fnmatch("*", "anything"));
        assert!(fnmatch("a**b", "ab"));
        assert!(fnmatch("a**b", "axxxb"));
        // Unclosed class treated literally.
        assert!(fnmatch("a[b", "a[b"));
        // Long names don't blow up.
        let long = format!("{}.apk", "x".repeat(300));
        assert!(fnmatch("x*.apk", &long));
        assert!(!fnmatch("x*y*.apk", &long));
    }

    #[test]
    fn selection_single() {
        let a = app("x", &["x-*-release.apk"]);
        let assets = vec![
            asset("x-1.0-release.apk"),
            asset("x-1.0-debug.apk"),
            asset("other.apk"),
        ];
        let sel = select_assets(&a, &assets).unwrap();
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].name, "x-1.0-release.apk");
    }

    #[test]
    fn selection_first_glob_wins_and_exclude_applies() {
        let mut a = app("x", &["x-*.apk", "*.apk"]);
        a.exclude = vec!["*-debug.apk".to_string()];
        let assets = vec![asset("x-1.0-debug.apk"), asset("x-1.0.apk"), asset("y.apk")];
        let sel = select_assets(&a, &assets).unwrap();
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].name, "x-1.0.apk");
    }

    #[test]
    fn selection_falls_through_empty_glob() {
        let a = app("x", &["nomatch-*.apk", "real-*.apk"]);
        let assets = vec![asset("real-1.apk")];
        let sel = select_assets(&a, &assets).unwrap();
        assert_eq!(sel[0].name, "real-1.apk");
    }

    #[test]
    fn selection_ambiguous_lists_candidates() {
        let a = app("x", &["x-*.apk"]);
        let assets = vec![asset("x-arm64.apk"), asset("x-armeabi.apk")];
        let err = select_assets(&a, &assets).unwrap_err();
        match err {
            SelectError::Ambiguous { ref matches, .. } => {
                assert_eq!(
                    matches,
                    &vec!["x-arm64.apk".to_string(), "x-armeabi.apk".to_string()]
                )
            }
            _ => panic!("expected ambiguous"),
        }
        assert!(err.to_string().contains("x-arm64.apk, x-armeabi.apk"));
    }

    #[test]
    fn selection_splits_takes_whole_set() {
        let mut a = app("x", &["x-*.apk"]);
        a.splits = true;
        let assets = vec![
            asset("x-base.apk"),
            asset("x-config.arm64.apk"),
            asset("readme.txt"),
        ];
        let sel = select_assets(&a, &assets).unwrap();
        assert_eq!(sel.len(), 2);
    }

    #[test]
    fn selection_no_match_lists_all_assets() {
        let a = app("x", &["nothing-*.apk"]);
        let assets = vec![asset("a.apk"), asset("b.apk")];
        let err = select_assets(&a, &assets).unwrap_err();
        assert!(matches!(err, SelectError::NoMatch { .. }));
        assert!(err.to_string().contains("a.apk, b.apk"));
    }

    #[test]
    fn validation_rejects_bad_fields() {
        let good = app("good", &["*.apk"]);
        assert!(good.validate().is_ok());

        let mut a = app("Bad ID", &["*.apk"]);
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.package = "nodots".into();
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.package = "com.ex;rm -rf".into();
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.repo = "not-a-repo".into();
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.repo = "owner/../evil".into();
        assert!(a.validate().is_err());
        a = app("x", &[]);
        assert!(a.validate().is_err());
        a = app("x", &["bad/glob"]);
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.cert_sha256 = Some("abc".into());
        assert!(a.validate().is_err());
        a.cert_sha256 = Some("A".repeat(64));
        assert!(a.validate().is_ok());
        assert_eq!(a.normalized_cert(), Some("a".repeat(64)));
        a = app("x", &["*.apk"]);
        a.version_regex = Some("(".into());
        assert!(a.validate().is_err());
        a = app("x", &["*.apk"]);
        a.asset = vec!["".into()];
        assert!(a.validate().is_err());
    }

    #[test]
    fn catalog_validation_duplicates() {
        let mut cat = Catalog {
            schema: 1,
            name: "test".into(),
            apps: vec![app("a", &["*.apk"])],
        };
        assert!(cat.validate().is_ok());
        let mut dup = app("a", &["*.apk"]);
        dup.package = "com.example.other".into();
        cat.apps.push(dup);
        assert!(cat.validate().unwrap_err().contains("duplicate app id"));
        let mut cat2 = Catalog {
            schema: 2,
            name: "t".into(),
            apps: vec![],
        };
        assert!(cat2.validate().is_err());
        cat2.schema = 1;
        cat2.name = " ".into();
        assert!(cat2.validate().is_err());
    }

    #[test]
    fn source_default_and_gitlab_project_validation() {
        // Backward compatibility: missing `source` defaults to github.
        let j = r#"{"id":"x","name":"X","package":"com.example.x","repo":"owner/repo","asset":["*.apk"],"channel":"stable"}"#;
        let a: App = serde_json::from_str(j).unwrap();
        assert_eq!(a.source, Source::Github);
        assert_eq!(release_cache_key(&a), "owner/repo");

        let mut g = app("gl", &["*.apk"]);
        g.source = Source::Gitlab;
        g.repo = "AuroraOSS/AuroraStore".into();
        assert!(g.validate().is_ok());
        assert_eq!(release_cache_key(&g), "gitlab:AuroraOSS/AuroraStore");
        g.repo = "group/sub/project.name".into();
        assert!(g.validate().is_ok());
        for bad in [
            "single",
            "a//b",
            "/a/b",
            "a/b/",
            "a/../b",
            "a/./b",
            "a/.hidden",
            "a/b c",
            "a/b;rm",
            "a/b:c",
        ] {
            let mut x = app("gl", &["*.apk"]);
            x.source = Source::Gitlab;
            x.repo = bad.into();
            assert!(
                x.validate().is_err(),
                "gitlab repo should be invalid: {bad}"
            );
        }
        // GitHub repo validation is unchanged.
        let mut gh = app("gh", &["*.apk"]);
        gh.repo = "group/sub/project".into();
        assert!(gh.validate().is_err());
        // source parses case-insensitively per serde rename_all lowercase only.
        let j = r#"{"id":"x","name":"X","package":"com.example.x","repo":"g/p","source":"gitlab","asset":["*.apk"],"channel":"stable"}"#;
        let a: App = serde_json::from_str(j).unwrap();
        assert_eq!(a.source, Source::Gitlab);
        assert!(a.validate().is_ok());
    }

    #[test]
    fn external_catalog_rejects_bad_names_and_http() {
        let dir = std::env::temp_dir().join(format!(
            "apkm-cat-ext-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let cache_dir = dir.join("repos");
        fs::create_dir_all(&cache_dir).unwrap();
        let cat = Catalog {
            schema: 1,
            name: "test".into(),
            apps: vec![],
        };
        let cat_json = serde_json::to_string(&cat).unwrap();
        fs::write(cache_dir.join("ok.json"), &cat_json).unwrap();
        assert!(load_external_catalog("ok", "https://example.com/c.json", &cache_dir).is_ok());
        assert!(load_external_catalog("ok", "HTTPS://example.com/c.json", &cache_dir).is_ok());
        for bad in ["../evil", "a/b", "Bad", ".hidden", "", "builtin", "local"] {
            let err =
                load_external_catalog(bad, "https://example.com/c.json", &cache_dir).unwrap_err();
            assert!(
                format!("{err:#}").contains("invalid repository name"),
                "{bad}: {err:#}"
            );
        }
        for http in [
            "http://example.com/c.json",
            "HTTP://example.com/c.json",
            "Http://example.com/c.json",
        ] {
            let err = load_external_catalog("ok", http, &cache_dir).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("insecure http"), "{http}: {msg}");
        }
        let local = dir.join("local.json");
        fs::write(&local, &cat_json).unwrap();
        assert!(load_external_catalog("localrepo", local.to_str().unwrap(), &cache_dir).is_ok());
        let file_url = format!("file://{}", local.display());
        assert!(load_external_catalog("localrepo", &file_url, &cache_dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_catalog_is_empty_and_valid() {
        let cat = load_builtin().unwrap();
        assert_eq!(cat.schema, 1);
        assert_eq!(cat.name, "apkm builtin catalog");
        assert!(cat.apps.is_empty(), "builtin catalog must ship empty");
    }

    #[test]
    fn example_catalog_is_valid_with_clock_and_aurora() {
        let text = include_str!("../catalog/example.json");
        let cat = parse_catalog(text).unwrap();
        assert_eq!(cat.schema, 1);
        assert_eq!(cat.name, "apkm example catalog");
        assert_eq!(cat.apps.len(), 2);
        let clock = cat.apps.iter().find(|a| a.id == "clock").unwrap();
        assert_eq!(clock.name, "Clock");
        assert_eq!(clock.package, "org.fossify.clock");
        assert_eq!(clock.repo, "FossifyOrg/Clock");
        assert_eq!(clock.source, Source::Github);
        assert_eq!(clock.asset, vec!["clock-*-foss-release.apk".to_string()]);
        assert!(clock.exclude.is_empty());
        assert_eq!(clock.channel, Channel::Stable);
        assert_eq!(
            clock.cert_sha256.as_deref(),
            Some("affdb124d3f4720c2f98dbca9eacba0514fba4306e20a2786c861c3c0d6ff292")
        );
        let aurora = cat.apps.iter().find(|a| a.id == "aurora").unwrap();
        assert_eq!(aurora.package, "com.aurora.store");
        assert_eq!(aurora.repo, "AuroraOSS/AuroraStore");
        assert_eq!(aurora.source, Source::Gitlab);
        assert_eq!(aurora.asset, vec!["AuroraStore-[0-9]*.apk".to_string()]);
        assert_eq!(
            aurora.exclude,
            vec![
                "AuroraStore-hw-*".to_string(),
                "AuroraStore-preload-*".to_string()
            ]
        );
        assert_eq!(
            aurora.cert_sha256.as_deref(),
            Some("4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f")
        );
        assert!(clock.validate().is_ok());
        assert!(aurora.validate().is_ok());
    }

    #[test]
    fn release_version_extraction() {
        let a = app("x", &["*.apk"]);
        assert_eq!(
            a.release_version("v14.2.1", None).as_deref(),
            Some("14.2.1")
        );
        assert_eq!(a.release_version("1.3.3", None).as_deref(), Some("1.3.3"));
        assert_eq!(
            a.release_version("nightly", Some("v2.0.0")),
            Some("2.0.0".into())
        );
        assert_eq!(a.release_version("nightly", None), None);
        let mut b = app("y", &["*.apk"]);
        b.version_regex = Some(r"release-(\d+\.\d+)".into());
        assert_eq!(
            b.release_version("release-2.5", None).as_deref(),
            Some("2.5")
        );
    }

    #[test]
    fn select_error_display() {
        let e = SelectError::NoMatch {
            available: vec!["a".into(), "b".into()],
        };
        assert!(e.to_string().contains("[a, b]"));
    }
}
