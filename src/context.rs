//! Process environment, resolved paths and logging context.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};

use crate::config::Config;
use crate::ui::Ui;
use crate::util::{expand_tilde, find_in_path, iso8601, now_unix};

#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub api_base: String,
    pub curl_bin: String,
    pub no_backoff: bool,
    pub aapt2_override: Option<String>,
    pub backend_override: Option<String>,
    pub external_storage: Option<String>,
    pub path_env: String,
    pub github_token_env: Option<String>,
    pub gitlab_token_env: Option<String>,
    pub gitlab_api_override: Option<String>,
    pub gitlab_host_override: Option<String>,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl Env {
    pub fn from_process() -> Result<Env> {
        let home = env_nonempty("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME is not set"))?;
        let data_dir = if let Some(d) = env_nonempty("APKPM_HOME") {
            PathBuf::from(d)
        } else if let Some(x) = env_nonempty("XDG_DATA_HOME") {
            PathBuf::from(x).join("apkpm")
        } else {
            home.join(".local/share/apkpm")
        };
        let config_path = if let Some(c) = env_nonempty("APKPM_CONFIG") {
            PathBuf::from(c)
        } else if let Some(x) = env_nonempty("XDG_CONFIG_HOME") {
            PathBuf::from(x).join("apkpm/config.json")
        } else {
            home.join(".config/apkpm/config.json")
        };
        let api_base = env_nonempty("APKPM_GITHUB_API")
            .unwrap_or_else(|| "https://api.github.com".to_string())
            .trim_end_matches('/')
            .to_string();
        let curl_bin = env_nonempty("APKPM_CURL").unwrap_or_else(|| "curl".to_string());
        let no_backoff = env_nonempty("APKPM_NO_BACKOFF")
            .map(|v| v != "0")
            .unwrap_or(false)
            || env_nonempty("APKPM_BACKOFF")
                .map(|v| v == "0")
                .unwrap_or(false);
        let aapt2_override = env_nonempty("APKPM_AAPT2");
        let backend_override = env_nonempty("APKPM_BACKEND");
        let external_storage = env_nonempty("EXTERNAL_STORAGE");
        let path_env = std::env::var("PATH").unwrap_or_default();
        let github_token_env = env_nonempty("GITHUB_TOKEN").or_else(|| env_nonempty("GH_TOKEN"));
        let gitlab_token_env = env_nonempty("GITLAB_TOKEN");
        let gitlab_api_override = env_nonempty("APKPM_GITLAB_API");
        let gitlab_host_override = match env_nonempty("APKPM_GITLAB_HOST") {
            Some(raw) => {
                let host = crate::config::normalize_hostname(&raw).ok_or_else(|| {
                    anyhow!(
                        "invalid APKPM_GITLAB_HOST '{}' (expected a bare hostname like gitlab.com: DNS labels only, no scheme/port/path)",
                        raw
                    )
                })?;
                Some(host)
            }
            None => None,
        };
        Ok(Env {
            home,
            data_dir,
            config_path,
            api_base,
            curl_bin,
            no_backoff,
            aapt2_override,
            backend_override,
            external_storage,
            path_env,
            github_token_env,
            gitlab_token_env,
            gitlab_api_override,
            gitlab_host_override,
        })
    }

    /// Convenience constructor for tests.
    #[allow(clippy::too_many_arguments)]
    pub fn for_test(home: PathBuf, data_dir: PathBuf, config_path: PathBuf) -> Env {
        Env {
            home,
            data_dir,
            config_path,
            api_base: "https://api.github.com".to_string(),
            curl_bin: "curl".to_string(),
            no_backoff: true,
            aapt2_override: None,
            backend_override: None,
            external_storage: None,
            path_env: "/usr/bin:/bin".to_string(),
            github_token_env: None,
            gitlab_token_env: None,
            gitlab_api_override: None,
            gitlab_host_override: None,
        }
    }

    pub fn available_path(&self) -> PathBuf {
        self.data_dir.join("available.json")
    }
    pub fn state_path(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }
    pub fn local_catalog_path(&self) -> PathBuf {
        self.data_dir.join("local-catalog.json")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache")
    }
    pub fn cache_tmp_dir(&self) -> PathBuf {
        self.cache_dir().join("tmp")
    }
    pub fn releases_cache_dir(&self) -> PathBuf {
        self.cache_dir().join("releases")
    }
    pub fn repos_cache_dir(&self) -> PathBuf {
        self.cache_dir().join("repos")
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }
    pub fn run_dir(&self) -> PathBuf {
        self.data_dir.join("run")
    }
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("logs/apkpm.log")
    }
    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("lock")
    }
    pub fn mock_device_path(&self) -> PathBuf {
        self.data_dir.join("mock_device.json")
    }
    pub fn mock_apk_dir(&self) -> PathBuf {
        self.data_dir.join("mock_apks")
    }
    /// Cache path for a release cache key. GitHub keys (`owner/repo`) keep the
    /// historical `owner__repo.json` naming; GitLab keys are prefixed with
    /// `gitlab:` (e.g. `gitlab:AuroraOSS/AuroraStore`) and map to
    /// `gitlab__AuroraOSS__AuroraStore.json`.
    pub fn release_cache_path(&self, key: &str) -> PathBuf {
        let safe = if let Some(rest) = key.strip_prefix("gitlab:") {
            format!("gitlab__{}", rest.replace('/', "__"))
        } else {
            key.replace('/', "__")
        };
        self.releases_cache_dir().join(format!("{}.json", safe))
    }
    pub fn repo_cache_path(&self, name: &str) -> PathBuf {
        self.repos_cache_dir().join(format!("{}.json", name))
    }
}

pub struct Ctx {
    pub env: Env,
    pub config: Config,
    pub token: Option<String>,
    /// GitLab token (env `GITLAB_TOKEN` or config `gitlab_token`).
    pub gitlab_token: Option<String>,
    pub ui: Ui,
    /// `--yes`: skip interactive confirmation.
    pub assume_yes: bool,
}

impl Ctx {
    pub fn new(env: Env, config: Config, ui: Ui) -> Ctx {
        let token = env
            .github_token_env
            .clone()
            .or_else(|| config.token_from_config());
        let gitlab_token = env
            .gitlab_token_env
            .clone()
            .or_else(|| config.token_from_gitlab_config());
        Ctx {
            env,
            config,
            token,
            gitlab_token,
            ui,
            assume_yes: false,
        }
    }

    /// Remove the GitHub token (and anything token-like passed in) from text.
    pub fn redact(&self, s: &str) -> String {
        let mut out = s.to_string();
        for tok in [&self.token, &self.gitlab_token].into_iter().flatten() {
            if tok.len() >= 4 && out.contains(tok.as_str()) {
                out = out.replace(tok.as_str(), "***");
            }
        }
        out
    }

    /// Effective GitLab host (env `APKPM_GITLAB_HOST` overrides config). Both
    /// sources are validated by [`crate::config::normalize_hostname`] on load;
    /// an invalid env override is a hard error in `Env::from_process`.
    pub fn gitlab_host(&self) -> String {
        let raw = self
            .env
            .gitlab_host_override
            .clone()
            .unwrap_or_else(|| self.config.gitlab_host.clone());
        crate::config::normalize_hostname(&raw)
            .unwrap_or_else(|| crate::config::DEFAULT_GITLAB_HOST.to_string())
    }

    /// Effective GitLab API base (env `APKPM_GITLAB_API` or
    /// `https://<gitlab_host>/api/v4`).
    pub fn gitlab_api_base(&self) -> String {
        match &self.env.gitlab_api_override {
            Some(api) => api.trim().trim_end_matches('/').to_string(),
            None => format!("https://{}/api/v4", self.gitlab_host()),
        }
    }

    pub fn log(&self, msg: &str) {
        let path = self.env.log_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let clean: String = self
            .redact(msg)
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "[{}] {}", iso8601(now_unix()), clean);
        }
    }

    pub fn debug(&mut self, msg: &str) {
        let clean = self.redact(msg);
        if self.ui.verbose {
            self.ui.debug(&clean);
        }
        self.log(&format!("debug: {}", clean));
    }

    pub fn backend_setting(&self) -> String {
        self.env
            .backend_override
            .clone()
            .unwrap_or_else(|| self.config.backend.clone())
    }

    pub fn is_mock(&self) -> bool {
        self.backend_setting() == "mock"
    }

    pub fn rish_path(&self) -> PathBuf {
        self.config.rish_path(&self.env.home)
    }

    pub fn ghostlock_root(&self) -> String {
        self.config.ghostlock_root.clone()
    }

    pub fn aapt2(&self) -> Option<PathBuf> {
        if let Some(p) = &self.env.aapt2_override {
            return find_in_path(p, &self.env.path_env);
        }
        find_in_path("aapt2", &self.env.path_env)
    }

    pub fn expand_home(&self, s: &str) -> PathBuf {
        expand_tilde(s, &self.env.home)
    }

    pub fn data_join(&self, p: &str) -> PathBuf {
        self.env.data_dir.join(p)
    }
}

/// Ensure a directory exists, with a contextual error.
pub fn ensure_dir(p: &Path) -> Result<()> {
    std::fs::create_dir_all(p).with_context(|| format!("create directory {}", p.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::UiOpts;

    #[test]
    fn redacts_token_in_logs_and_messages() {
        let base = std::env::temp_dir().join(format!(
            "apkpm-ctx-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        let env = Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let cfg = Config {
            github_token: Some("ghp_supersecrettoken123".into()),
            ..Config::default()
        };
        let (ui, _) = Ui::for_test(UiOpts::plain());
        let ctx = Ctx::new(env, cfg, ui);
        assert_eq!(ctx.token.as_deref(), Some("ghp_supersecrettoken123"));
        ctx.log("failed with Authorization: ghp_supersecrettoken123 in header");
        let log = std::fs::read_to_string(ctx.env.log_path()).unwrap();
        assert!(!log.contains("ghp_supersecrettoken123"));
        assert!(log.contains("***"));
        assert_eq!(ctx.redact("token=ghp_supersecrettoken123"), "token=***");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn gitlab_token_redaction_and_priority() {
        let mut env = Env {
            gitlab_token_env: Some("glpat-env-token".into()),
            gitlab_api_override: Some("https://gl.example.test/api/v4/".into()),
            gitlab_host_override: Some("GL.Example.Test/".into()),
            ..Env::for_test(
                PathBuf::from("/tmp/h"),
                PathBuf::from("/tmp/d"),
                PathBuf::from("/tmp/c"),
            )
        };
        let cfg = Config {
            gitlab_token: Some("glpat-cfg-token".into()),
            ..Config::default()
        };
        let (ui, _) = Ui::for_test(UiOpts::plain());
        let ctx = Ctx::new(env.clone(), cfg, ui);
        assert_eq!(ctx.gitlab_token.as_deref(), Some("glpat-env-token"));
        assert_eq!(ctx.gitlab_host(), "gl.example.test");
        assert_eq!(ctx.gitlab_api_base(), "https://gl.example.test/api/v4");
        assert!(!ctx
            .redact("x glpat-env-token y")
            .contains("glpat-env-token"));
        // Without env override: config token + default host/API base.
        env.gitlab_token_env = None;
        env.gitlab_api_override = None;
        env.gitlab_host_override = None;
        let cfg = Config {
            gitlab_token: Some("glpat-cfg-token".into()),
            ..Config::default()
        };
        let (ui, _) = Ui::for_test(UiOpts::plain());
        let ctx = Ctx::new(env, cfg, ui);
        assert_eq!(ctx.gitlab_token.as_deref(), Some("glpat-cfg-token"));
        assert_eq!(ctx.gitlab_host(), "gitlab.com");
        assert_eq!(ctx.gitlab_api_base(), "https://gitlab.com/api/v4");
        assert_eq!(ctx.redact("glpat-cfg-token"), "***");
    }

    #[test]
    fn env_token_has_priority_over_config() {
        let env = Env {
            github_token_env: Some("ghp_env".into()),
            ..Env::for_test(
                PathBuf::from("/tmp/h"),
                PathBuf::from("/tmp/d"),
                PathBuf::from("/tmp/c"),
            )
        };
        let cfg = Config {
            github_token: Some("ghp_cfg".into()),
            ..Config::default()
        };
        let (ui, _) = Ui::for_test(UiOpts::plain());
        let ctx = Ctx::new(env, cfg, ui);
        assert_eq!(ctx.token.as_deref(), Some("ghp_env"));
    }
}
