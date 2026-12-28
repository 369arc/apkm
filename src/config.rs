//! Config file (`~/.config/apkpm/config.json` or `$APKPM_CONFIG`, mode 0600).

use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::util::{atomic_write_mode, expand_tilde};

pub const DEFAULT_BACKEND: &str = "auto";
pub const DEFAULT_RISH_PATH: &str = "~/rish";
pub const DEFAULT_GHOSTLOCK_ROOT: &str = "/data/local/tmp/ghostlock-root";
pub const DEFAULT_GITLAB_HOST: &str = "gitlab.com";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RepoCfg {
    pub name: String,
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default)]
    pub github_token: Option<String>,
    #[serde(default = "default_backend")]
    pub backend: String,
    #[serde(default = "default_rish")]
    pub rish_path: String,
    #[serde(default = "default_ghostlock")]
    pub ghostlock_root: String,
    #[serde(default)]
    pub repos: Vec<RepoCfg>,
    #[serde(default = "default_gitlab_host")]
    pub gitlab_host: String,
    #[serde(default)]
    pub gitlab_token: Option<String>,
}

fn default_backend() -> String {
    DEFAULT_BACKEND.to_string()
}
fn default_rish() -> String {
    DEFAULT_RISH_PATH.to_string()
}
fn default_ghostlock() -> String {
    DEFAULT_GHOSTLOCK_ROOT.to_string()
}
fn default_gitlab_host() -> String {
    DEFAULT_GITLAB_HOST.to_string()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            github_token: None,
            backend: default_backend(),
            rish_path: default_rish(),
            ghostlock_root: default_ghostlock(),
            repos: Vec::new(),
            gitlab_host: default_gitlab_host(),
            gitlab_token: None,
        }
    }
}

pub fn valid_backend(s: &str) -> bool {
    matches!(s, "auto" | "ghostlock" | "su" | "shizuku" | "mock")
}

/// Validate and normalize a bare hostname (used for `gitlab_host` and
/// `APKPM_GITLAB_HOST`). Accepts surrounding whitespace and trailing `/`,
/// returns the lowercase host. Rejects schemes, ports, paths, userinfo,
/// whitespace/control characters, empty labels, `..`, leading/trailing dots
/// or hyphens, and non-ASCII characters. Ports are not allowed in the host
/// (use `APKPM_GITLAB_API` as the test seam instead).
pub fn normalize_hostname(raw: &str) -> Option<String> {
    let t = raw.trim();
    let t = t.strip_suffix('/').unwrap_or(t);
    if t.is_empty() || t.len() > 253 || !t.is_ascii() {
        return None;
    }
    if t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with('.') || lower.ends_with('.') || lower.contains("..") {
        return None;
    }
    for label in lower.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
    }
    Some(lower)
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(e).with_context(|| format!("read config {}", path.display())),
        };
        let cfg: Config = serde_json::from_str(&text)
            .with_context(|| format!("invalid config JSON in {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if !valid_backend(&self.backend) {
            bail!(
                "invalid backend '{}' in config (expected auto, ghostlock, su, shizuku or mock)",
                self.backend
            );
        }
        if self.rish_path.trim().is_empty() {
            bail!("rish_path must not be empty");
        }
        if self.ghostlock_root.trim().is_empty() {
            bail!("ghostlock_root must not be empty");
        }
        if normalize_hostname(&self.gitlab_host).is_none() {
            bail!(
                "invalid gitlab_host '{}' (expected a bare hostname like gitlab.com: DNS labels only, no scheme/port/path)",
                self.gitlab_host
            );
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut data = serde_json::to_vec_pretty(self)?;
        data.push(b'\n');
        atomic_write_mode(path, &data, Some(0o600))
    }

    pub fn token_from_config(&self) -> Option<String> {
        self.github_token
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn token_from_gitlab_config(&self) -> Option<String> {
        self.gitlab_token
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn rish_path(&self, home: &Path) -> std::path::PathBuf {
        expand_tilde(self.rish_path.trim(), home)
    }

    pub fn rish_dex_path(&self, home: &Path) -> std::path::PathBuf {
        let rish = self.rish_path(home);
        let dex = rish
            .file_name()
            .map(|n| n.to_string_lossy().replace("rish", "rish_shizuku.dex"))
            .unwrap_or_else(|| "rish_shizuku.dex".to_string());
        rish.with_file_name(dex)
    }

    #[allow(dead_code)]
    pub fn expand_path(&self, s: &str, home: &Path) -> std::path::PathBuf {
        expand_tilde(s, home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn missing_config_gives_defaults() {
        let dir = std::env::temp_dir().join(format!("apkpm-cfg-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.backend, "auto");
        assert_eq!(cfg.rish_path, "~/rish");
        assert_eq!(cfg.ghostlock_root, "/data/local/tmp/ghostlock-root");
        assert!(cfg.repos.is_empty());
    }

    #[test]
    fn save_sets_mode_600_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!(
            "apkpm-cfg-test-save-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let path = dir.join("config.json");
        let cfg = Config {
            github_token: Some("ghp_secret".into()),
            backend: "ghostlock".into(),
            repos: vec![RepoCfg {
                name: "extra".into(),
                url: "https://example.com/repo.json".into(),
            }],
            ..Config::default()
        };
        cfg.save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.github_token.as_deref(), Some("ghp_secret"));
        assert_eq!(loaded.repos.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gitlab_config_defaults_and_host_validation() {
        let cfg = Config::default();
        assert_eq!(cfg.gitlab_host, "gitlab.com");
        assert!(cfg.validate().is_ok());
        for bad in [
            "",
            "https://gitlab.com",
            "gitlab.com/path",
            "bad host",
            "gitlab.com:8443",
        ] {
            let c = Config {
                gitlab_host: bad.into(),
                ..Config::default()
            };
            assert!(
                c.validate().is_err(),
                "gitlab_host should be invalid: {bad:?}"
            );
        }
    }

    #[test]
    fn hostname_validator_table() {
        for good in [
            "gitlab.com",
            "GL.Example.Test/",
            "  gitlab.example.test  ",
            "sub.gitlab.example",
            "a-b.c-d.example",
            "localhost",
        ] {
            assert!(normalize_hostname(good).is_some(), "should accept {good:?}");
        }
        assert_eq!(
            normalize_hostname("GL.Example.Test/").as_deref(),
            Some("gl.example.test")
        );
        for bad in [
            "gitlab.com@evil.example",
            "gitlab.com/path",
            "gitlab.com:8443",
            ".gitlab.com",
            "-x.com",
            "x-.com",
            "a..b",
            "a b.com",
            "https://gitlab.com",
            "gitlab.com\\evil",
            "git\u{0000}lab.com",
            "gitlab.\ncom",
            "gitlab.com//",
            "ex\u{e4}mple.com",
            "",
            "   ",
            "/",
        ] {
            assert!(normalize_hostname(bad).is_none(), "should reject {bad:?}");
        }
    }

    #[test]
    fn invalid_backend_rejected() {
        let cfg = Config {
            backend: "nope".into(),
            ..Config::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rish_dex_path_derived() {
        let cfg = Config::default();
        let home = Path::new("/home/u");
        assert_eq!(cfg.rish_path(home), Path::new("/home/u/rish"));
        assert_eq!(
            cfg.rish_dex_path(home),
            Path::new("/home/u/rish_shizuku.dex")
        );
    }
}
