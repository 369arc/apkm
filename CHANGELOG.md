# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-28

Initial release.

### Added

- CLI commands: `update`, `check`, `list`, `info`, `upgrade`, `install`,
  `remove`, `rollback`, `repo add/list/remove`, `doctor`.
- Built-in catalog ships empty (clean start; `check`/`list`/`update` explain how
  to add a catalog). External catalog repositories via `apkpm repo add`
  (`https://`, `file://` URLs or local paths, duplicate handling), plus a sample
  catalog (`catalog/example.json`) with GitHub and GitLab entries.
- GitHub Releases and GitLab Releases providers with ETag/304 caching,
  rate-limit reporting, retries, and redirect-safe API requests.
- Verification pipeline: SHA-256 digest and size checks, `aapt2` badging checks
  (package, versionCode, minSdk, ABI), APK signing certificate extraction
  (APK Signing Block v3.1/v3/v2, v1 PKCS#7 fallback) and certificate pin policy
  (installed certificate, catalog pin, state pin, TOFU).
- Install backends: `ghostlock` (root helper via Shizuku `rish`), `su`
  (`runcon`-aware), `shizuku` (rish-only) and `mock` for tests, with
  auto-detection and configuration override; split APK support via install
  sessions and `.apks`/`.xapk` archive handling.
- Backups before installation and rollback from backups; runtime versionCode
  gate with `--reinstall` and `--allow-downgrade`.
- Terminal UX: colors, download progress bar, spinner, plain non-TTY mode,
  `--quiet`, `--yes`, `--no-color`, `--dry-run`.
- `flock` locking, atomic JSON writes, token redaction, redirect allowlist
  validation for downloads.
- Android aarch64 cross-build script (NDK r29, `--locked`), certificate
  example (`examples/cert.rs`), hermetic test suite (178 tests), GitHub Actions
  CI workflow, MIT license.
