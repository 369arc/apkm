//! Plain data models serialized to/from JSON in the data directory.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub fn schema_version() -> u32 {
    1
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AssetInfo {
    pub name: String,
    /// `None` when the provider does not report a size (GitLab links/uploads).
    #[serde(default)]
    pub size: Option<u64>,
    /// Download URL (`browser_download_url` is accepted as a legacy alias).
    #[serde(alias = "browser_download_url")]
    pub url: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub api_url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub assets: Vec<AssetInfo>,
}

/// Per-repo release cache (`cache/releases/<owner>__<name>.json`).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CachedRepo {
    pub repo: String,
    /// Which endpoint produced `etag`: "latest" or "list".
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub fetched_at: i64,
    /// GitLab project id (cached after the first project lookup).
    #[serde(default)]
    pub project_id: Option<u64>,
    pub release: Release,
}

/// `<data>/available.json`: cached release data per enabled catalog app.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Available {
    #[serde(default = "schema_version")]
    pub schema: u32,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub apps: BTreeMap<String, AvailableApp>,
}

impl Default for Available {
    fn default() -> Self {
        Available {
            schema: 1,
            updated_at: 0,
            apps: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AvailableApp {
    pub id: String,
    pub package: String,
    pub repo: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub release_name: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    /// Version extracted from the release tag (or name) with `version_regex`.
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub assets: Vec<AssetInfo>,
    #[serde(default)]
    pub selected: Vec<AssetInfo>,
    #[serde(default)]
    pub fetched_at: i64,
    #[serde(default)]
    pub error: Option<String>,
}

/// `<data>/state.json`: apkpm-managed state (pins, installed metadata).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct InstalledRecord {
    pub cert_sha256: String,
    pub version_code: i64,
    #[serde(default)]
    pub version_name: Option<String>,
    #[serde(default)]
    pub release_tag: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct State {
    #[serde(default = "schema_version")]
    pub schema: u32,
    #[serde(default)]
    pub installed: BTreeMap<String, InstalledRecord>,
}

impl Default for State {
    fn default() -> Self {
        State {
            schema: 1,
            installed: BTreeMap::new(),
        }
    }
}

/// `backups/<pkg>/<versionCode>/meta.json`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct BackupMeta {
    pub package: String,
    pub version_code: i64,
    #[serde(default)]
    pub version_name: Option<String>,
    #[serde(default)]
    pub cert_sha256: Option<String>,
    pub created_at: i64,
    pub files: Vec<String>,
    #[serde(default)]
    pub app_id: Option<String>,
}

/// Fake device state used by the `mock` backend in tests.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MockPackage {
    pub version_code: i64,
    #[serde(default)]
    pub version_name: Option<String>,
    #[serde(default)]
    pub cert_sha256: Option<String>,
    #[serde(default)]
    pub base_apk: Option<PathBuf>,
    #[serde(default)]
    pub splits: Vec<PathBuf>,
}

fn default_sdk() -> u32 {
    36
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MockDevice {
    #[serde(default = "default_sdk")]
    pub sdk: u32,
    #[serde(default)]
    pub abis: Vec<String>,
    #[serde(default)]
    pub packages: BTreeMap<String, MockPackage>,
}

impl Default for MockDevice {
    fn default() -> Self {
        MockDevice {
            sdk: 36,
            abis: vec!["arm64-v8a".to_string()],
            packages: BTreeMap::new(),
        }
    }
}
