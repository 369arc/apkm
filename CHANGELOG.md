# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Rewrote `README.md` for first-time users (no personal setup details):
  neutral examples, fresh-user quick start, troubleshooting/FAQ, and
  project-status notes.
- `catalog/example.json` now uses Fossify Clock instead of Shizuku (Aurora
  Store unchanged); README examples were aligned with the actual Clock release
  (tag `1.6.0`, 8.7 MB, minSdk 26).

## [0.3.0] - 2026-12-30

### Added

- `apkm self-update [--check] [--force]`: updates the apkm binary itself from
  the latest stable GitHub release of `369arc/apkm` (through the existing
  GitHub API client, so `APKM_GITHUB_API` works for tests), with no root or
  install backend required.
  - Asset selection by architecture (`aarch64` → `apkm-*-aarch64-linux-android`;
    `SHA256SUMS` excluded); a missing asset error lists the release assets.
  - Numeric version comparison: newer release installs; equal version reports
    `apkm <version> is up to date`; an older release reports
    `installed apkm <version> is newer than the latest release <tag>; nothing
    to do`. `--force` replaces on equal versions and downgrades with a warning.
    `--check` only fetches the release and prints the status, downloading and
    changing nothing.
  - Download via `http::download` (GitHub allowlist, redirect validation,
    progress, temp file in the cache); integrity from the release
    `sha256:<hex>` digest (strict), falling back to the release's `SHA256SUMS`
    asset when the digest is absent/unsupported; refuses when neither exists or
    the digest differs; size is checked as usual.
  - Pre-replace sanity: the downloaded binary is chmod 755 and run with
    `--version`, and must report `apkm <release-version>`.
  - Backup of the current binary at `<data>/backups/self/apkm-<current-version>`
    (mode 755) and atomic replacement via `.<name>.new.<pid>` in the target
    directory + `fs::rename`; the backup is created only after verification.
    Unwritable target/directory fails with `cannot replace <path>: permission
    denied ...; update manually by copying <asset> to <path>`.
  - Plain non-TTY output, `-q` shows only errors and the final
    `Updated apkm <old> → <new>` plus the backup path; no confirmation prompt.
  - Strict numeric validation: release tags must be `vX.Y.Z` / `X.Y.Z`
    (suffixes like `-rc.1`, `-stable`, `0.3.0foo` and empty segments are
    rejected); the current compiled version is validated the same way before
    any request. `--check` exits 0 when a status was obtained and 1 when the
    check failed (API/404/rate-limit, invalid tag, missing architecture asset).
  - Replaceability checks also use `access(2)` (`R_OK|W_OK` for the target,
    `W_OK|X_OK` for its directory), so permission problems are reported before
    any download.
  - `apkm doctor` gained a non-critical `self-update` check for target
    writability. Test-only seam: in debug builds only, `APKM_SELF_EXE`
    overrides the target path in hermetic tests; release builds ignore it.
- Test suite now 260 tests (163 unit + 97 integration, including 14 new
  `self-update` integration tests).

## [0.2.2] - 2026-12-30

### Fixed

- Stale state pin reconciliation: when the catalog pin and `state.json` pin
  differ but the installed certificate already matches the catalog pin (for
  example after manually reinstalling an app with a new signer), the state pin
  is treated as stale instead of failing with `PIN_CONFLICT`. A warning is
  printed and logged (`... — will update state pin after a successful
  install`, or `... after a successful rollback` for rollback), the check
  continues with the catalog pin, and a successful install/rollback updates
  the state pin. If the app is already current (same versionCode, no
  `--reinstall`), nothing is installed: only `cert_sha256` and `updated_at` of
  the existing state record are refreshed (version fields are preserved) and
  a `state pin updated to catalog pin <new> (already current; no install
  needed)` notice is printed/logged. All other combinations keep the previous
  `PIN_CONFLICT` / `SIGNATURE_MISMATCH` / `CERT_PIN_MISMATCH` behavior.
- Clearer backend auto-detection errors: `no working install backend found`
  now includes a line per backend with the concrete reason (missing or
  unresponsive `rish` with a short redacted output line and uid parsing from
  the redacted text, `ghostlock` probe failure, `su` root/`cmd package list
  packages` failure) and a hint to run `apkm doctor`, configure `backend` in
  `config.json` / set `APKM_BACKEND`, and restart/reinstall Shizuku if needed.
  `doctor` shares the same probe diagnostics.
- Test suite now 240 tests.

## [0.2.1] - 2026-12-30

### Fixed

- Asset glob derivation for single-number version tokens: names such as
  `clock-10-foss-release.apk` and `messages-27-foss-release.apk` now produce
  `clock-*-foss-release.apk` / `messages-*-foss-release.apk` (1–8 digit tokens
  bounded by `[._-]`/string edges; digits inside ABI/alphanumeric tokens like
  `x86_64`, `arm64`, `v8a`, `g990b`, or bracketed `[1]` stay literal).
  Previously the exact file name was saved and the next release was not found
  by `update`.
- Restored multi-part version globs for glued prefixes (`miui14.2.1.apk` →
  `miui*.apk`, `app-r1.2.3.apk` → `app-r*.apk`, `app2.1.0.apk` → `app*.apk`,
  `AV1.2.3.apk` → `AV*.apk`) after ABI masking, and accept Unicode literal
  prefixes (`сборка-10-release.apk` → `сборка-*-release.apk`) when checking that
  a derived glob is not too broad.
- `apkm add` now explains why release assets were skipped (`not an APK asset`,
  `signature sidecar`, `bundle archive`, `debug build`, `symbols artifact`,
  `mapping file`, `sources artifact`, `checksum artifact`,
  `unsupported ABI: …`, including combinations like
  `debug build (unsupported ABI: x86_64)`) in auto-selection, `--asset` and URL
  hint warnings, with a hint that debug builds are never auto-selected and
  upstream builds may use a different signing key.
- Download `curl` spawns now use the same narrow ETXTBSY retry as
  `proc::run` (5 attempts, 15 ms apart), fixing the rare `Text file busy`
  CI flake during download tests. Test suite now 229 tests.

## [0.2.0] - 2026-12-30

### Added

- `apkm add <owner/repo|url>`: fetch the latest GitHub/GitLab release, filter
  and rank APK assets for the device ABI, select one (interactive numbered menu
  on a TTY, `--asset`, or `-y` for the top-ranked), download and verify it
  (digest/size, `aapt2` package/versionCode/minSdk/ABI, signing certificate),
  compare with the installed app (`current`/`upgrade`/`downgrade`/certificate
  mismatch with `--force`), derive the asset glob from the file name, pin the
  certificate and save a complete entry to the local catalog. Flags: `--asset`,
  `--id`, `--name`, `--channel`, `--install`, `--force`, `--reinstall`,
  `--allow-downgrade`.
- Local catalog (`<data>/local-catalog.json`, schema 1, mode 600, atomic
  writes), loaded after `builtin` and before external `repos`, shown as
  `local (user)` in `repo list` and counted by `doctor`. `repo add local` is
  rejected; `repo remove local` only removes a legacy config entry named
  `local` (and its cache) without touching `local-catalog.json`.
- `apkm uninstall APP [--keep-data | --delete-data] [-y]`: uninstall-only
  command (catalog id/package, or raw package name in a TTY/with `-y`),
  verifying removal and leaving catalogs and state pins untouched. Default is
  to keep app data (`-k`); `--keep-data`/`--delete-data` conflict (clap exit 2).
- `check`/`list` warn with `SIGNATURE_MISMATCH` when an installed certificate
  differs from the catalog pin.
- Interactive data-handling menu on a TTY when uninstalling without
  `--keep-data`/`--delete-data`/`-y`: `Choose [1-2] [2]` (1 deletes data,
  2/Enter keeps data); `-y` and non-TTY default to keep.

### Changed

- `apkm remove APP [--uninstall] [--keep-data | --delete-data] [--yes]` is now
  the reverse of `add`: it removes the entry from the local catalog and, if the
  package is installed, asks on a TTY whether to uninstall it (`--uninstall`
  does so without asking; `-y` accepts the default No). `--delete-data` requires
  `--uninstall` to take effect. It refuses apps from external repositories with
  a `repo remove` hint.
- Version bumped to 0.2.0; test suite now 221 tests.

## [0.1.0] - 2026-12-28

Initial release.

### Added

- CLI commands: `update`, `check`, `list`, `info`, `upgrade`, `install`,
  `remove`, `rollback`, `repo add/list/remove`, `doctor`.
- Built-in catalog ships empty (clean start; `check`/`list`/`update` explain how
  to add a catalog). External catalog repositories via `apkm repo add`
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
