# apkm

[![CI](https://github.com/369arc/apkm/actions/workflows/ci.yml/badge.svg)](https://github.com/369arc/apkm/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

An APK package manager for Android/Termux: add an app from a GitHub or GitLab repository with one command, track it in a local catalog (or bring your own full catalog), and install/update it with signature, digest and versionCode checks, backups and rollback.

## Overview / Why

Android has no `apt` or `flatpak` for apps installed outside a store. `apkm` fills that gap for Termux users who want reproducible, upstream-signed builds: it tracks release assets in a catalog of repositories that you provide, downloads the APK, verifies what it can on-device (SHA-256 digest, package name, versionCode, minSdk, ABI, signing certificate), backs up the installed APK, installs through root or Shizuku, and verifies the installed versionCode afterwards.

It is a single small Rust binary (no Python, no TLS crates — it shells out to the system `curl` and `aapt2`), designed to work inside Termux without `jq`, `unzip`, `flock` or other extra tooling.

## Features

- **Commands**: `add`, `update`, `check`, `list`, `info`, `upgrade`, `install`, `remove`, `uninstall`, `rollback`, `repo add/list/remove`, `doctor`, `self-update`.
- **Self-update (`apkm self-update`)**: downloads the latest `369arc/apkm` GitHub release binary for the device architecture, verifies it (release `sha256:` digest or the `SHA256SUMS` asset, plus `--version`), backs up the current binary to `backups/self/`, and atomically replaces it without root or an install backend.
- **Two release providers**: GitHub Releases (`releases/latest` with 404 fallback to the releases list) and GitLab Releases (API v4, `assets.links` and markdown `/uploads/...` attachments rewritten to the project upload URL).
- **Easy onboarding (`apkm add`)**: give an `owner/repo`, a GitHub/GitLab URL or a release-asset URL; apkm finds the release, picks an APK for the device (ABI filtering/ranking or interactive choice), downloads and verifies it, extracts package/versionCode/certificate, compares with the installed app and saves a complete entry (with certificate pin) to the local catalog. `apkm remove` is the reverse flow.
- **Local catalog + external catalogs**: apps added with `apkm add` live in `local-catalog.json`. The built-in catalog ships empty; full catalogs can be added as local files, `file://` URLs or `https://` URLs with `apkm repo add`. A sample external catalog is in `catalog/example.json`.
- **Verification**: APK signing certificate extracted from the APK Signing Block (v3.1 / v3 / v2, v1 PKCS#7 fallback), SHA-256 digest and size checks when provided by the release, package/versionCode/minSdk/ABI validation, split/`.apks`/`.xapk` handling.
- **versionCode policy**: versionName is only a preliminary hint; the final decision is made from the downloaded APK's versionCode.
- **Backups and rollback**: `backups/<pkg>/<versionCode>/` keeps the installed base APK and splits; `rollback` reinstalls a backup with `-d`.
- **Install backends**: `ghostlock` (root helper launched through Shizuku `rish`), generic `su`, `shizuku` (rish only), and `mock` for tests; auto-detection with manual override.
- **UX**: colors, progress bar and spinner on a TTY; stable plain lines when piped or run via `run-as`; interactive numbered asset menu for `apkm add`; `--quiet`, `--yes`, `--no-color`, `--dry-run` (always plain, no lock).
- **Robust HTTP**: tokens only via curl stdin config, never in argv or logs; API requests never follow redirects; downloads validate every redirect hop against a strict host allowlist.
- **Idempotent state**: flock-protected mutating commands, atomic JSON writes, ETag caching, release data stored separately from state and backups.

## Requirements

- Android 7+ (binary targets API 24), Termux (`com.termux`).
- `pkg install aapt2 curl` in Termux.
- An install backend: root (`su`, or a root helper configured via `ghostlock_root`) or Shizuku with `rish` and `rish_shizuku.dex`.
- For building: Rust (stable) and, for Android, the Android NDK r29.

## Install

### From a GitHub Release

```sh
pkg install aapt2 curl
# download apkm-v0.3.0-aarch64-linux-android and SHA256SUMS from the release page, then:
sha256sum -c SHA256SUMS      # if SHA256SUMS is in the current directory next to the binary
chmod +x apkm-v0.3.0-aarch64-linux-android
mv apkm-v0.3.0-aarch64-linux-android "$PREFIX/bin/apkm"
apkm --version
```

A GitHub token (`GITHUB_TOKEN` or `github_token` in the config) is recommended for `update`/`doctor` if you hit the anonymous API limit of 60 requests/hour; both commands work anonymously as well, and downloading release assets never requires a token.

### From source

Host build and tests:

```sh
cargo build --release
cargo test --locked
```

Android (aarch64) build — needs Rust target `aarch64-linux-android` and Android NDK r29:

```sh
rustup target add aarch64-linux-android
# unpack NDK r29 so that this exists:
#   ~/Android/Sdk/ndk/r29/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang
# or point ANDROID_NDK_HOME at the NDK root
./scripts/build-android.sh          # the script adds --locked; do not pass it yourself
```

The script looks for the NDK in `ANDROID_NDK_HOME`, then `~/Android/Sdk/ndk/r29`, `~/Android/Sdk/ndk/r28c` (fallback) and `~/Android/Sdk/ndk/29.*`, and sets the linker/CC/AR environment variables. Copy the result to the device, e.g. through `adb` and Termux `run-as`:

```sh
adb shell 'run-as com.termux sh -c "cat > /data/data/com.termux/files/usr/bin/apkm && chmod 755 /data/data/com.termux/files/usr/bin/apkm"' \
  < target/aarch64-linux-android/release/apkm
```

or simply `cp target/aarch64-linux-android/release/apkm "$PREFIX/bin/apkm"` if you built on-device. `$PREFIX/bin` is already in Termux's `PATH`.

## Quick start

The built-in catalog is empty, so start by adding the app(s) you want. The
shortest path is `apkm add <owner/repo|url>`; it creates the local catalog entry
for you (see [Adding an app from a repository](#adding-an-app-from-a-repository)).
The sample catalog (`catalog/example.json`) tracks Shizuku from GitHub and Aurora
Store from GitLab if you prefer a ready-made catalog (see
[Bring your own catalog](#bring-your-own-catalog)).

```sh
apkm doctor                                     # check tools, device access, backend, GitHub, catalog
apkm add RikkaApps/Shizuku                      # find release, verify APK, save local catalog entry
apkm check                                      # table: installed vs available + status
apkm install shizuku                            # install the app (or: apkm add ... --install)
apkm upgrade --dry-run                          # preliminary plan, no downloads, no lock
apkm upgrade                                    # upgrade all enabled catalog apps
apkm remove shizuku                             # remove local entry (asks before uninstalling)
apkm remove shizuku --uninstall                 # remove local entry and uninstall the app
apkm uninstall shizuku                          # uninstall only, keep the catalog entry
```

The catalog-only path also works unchanged:

```sh
apkm repo add example ./catalog/example.json    # add the sample external catalog
apkm update                                     # refresh release data for all enabled catalog apps
apkm check
apkm info aurora                                # repository, assets, certificate pins, backups
apkm install shizuku
```

Example output of an upgrade from a catalog app (plain mode, as seen through `run-as`):

```
Resolving apps...
App        Installed     Available  Size     Action
metrolist  156 (14.1.0)  v14.2.1    15.5 MB  upgrade
Transaction summary: 1 upgrade, 0 install, 0 skip
[1/1] metrolist (com.metrolist.music)
Downloading metrolist v14.2.1 (15.5 MB)
Downloaded 15.5 MB
Verifying
  ✓ digest sha256
  ✓ package com.metrolist.music
  ✓ versionCode 156 -> 158
  ✓ minSdk 24 <= 36
  ✓ ABI arm64-v8a, armeabi-v7a
  ✓ signature cert matches installed and pin
Backing up
  ✓ saved to backups/com.metrolist.music/156
Installing
  ✓ Success
Verifying installed
  ✓ versionCode 158
Complete!
```

Typical `apkm update` output (for the sample catalog, with one failing entry):

```
Refreshing catalog data...
[1/3] RikkaApps/Shizuku ................. v13.6.0
[2/3] AuroraOSS/AuroraStore ............. 4.8.6 (not modified)
[3/3] owner/repo ........................ FAILED (reason)
Updated: 1, not modified: 1, failed: 1
Failed:
✗ owner/repo (app): reason
```

With no apps configured at all, `update` makes no network requests and prints:

```
No apps in catalog. Built-in catalog is empty; add your own: apkm repo add <name> <file|https-url>
Updated: 0, not modified: 0, failed: 0
```

## Adding an app from a repository

`apkm add` builds a catalog entry from a repository release without requiring a
hand-written JSON entry:

```sh
apkm add RikkaApps/Shizuku                          # owner/repo (GitHub)
apkm add gemwalletcom/wallet                        # owner/repo (GitHub)
apkm add https://gitlab.com/AuroraOSS/AuroraStore   # GitLab project URL (nested groups allowed)
apkm add https://github.com/RikkaApps/Shizuku/releases/download/v13.6.0/shizuku-v13.6.0-release.apk
```

### Targets

- `owner/repo` — GitHub repository.
- `https://github.com/owner/repo[...]` — GitHub URLs with `.git`, trailing `/`,
  query/fragment, `/tree/...` or `/releases/...` are accepted. A direct asset URL
  (`/releases/download/<tag>/<file>.apk`) remembers the file name as the asset
  hint.
- `https://gitlab.com/<group[/sub...]>/project[...]` or `gitlab.com/...` without
  a scheme — nested groups allowed; `/-/...` suffixes and `.git` are stripped.
- Other hosts, SSH targets and non-`https` URLs are rejected with an error.

### What happens

1. apkm fetches the latest release with the same GitHub/GitLab client as
   `update` (honouring `--channel`: `stable` skips prereleases/upcoming releases,
   `prerelease` allows them) and caches the release data in `available.json`, so
   `check` works immediately without a separate `update`.
2. **Candidate filtering/ranking**: only `*.apk` files are considered;
   `.idsig`/`.aab` and debug/symbols/mapping/sources/sha256/checksum(s)
   artifacts are ignored. APKs whose name carries an ABI absent from the device
   (`arm64-v8a`/`arm64`/`aarch64`, `armeabi-v7a`/`armv7`/`armeabi`, `x86_64`,
   `x86`) are dropped. Remaining candidates are ranked: no ABI token
   (universal), primary device ABI, secondary ABI, other; names containing
   `universal` win ties, then release order.
3. **Selection**: one candidate is selected automatically. With multiple
   candidates, a TTY shows a numbered menu (Enter = 1; invalid input repeats);
   `-y/--yes` takes the top-ranked asset; in non-TTY mode without `--asset` it
   errors with the candidate list and an `--asset '<glob>'` hint. `--asset GLOB`
   selects from the release assets with the same fnmatch glob rules.
4. **Download and verification**: the asset is downloaded through the normal
   progress/digest/size/redirect-validated path, then verified with `aapt2`
   (package, versionCode/versionName, minSdk, native ABI) and its signing
   certificate is extracted. Package names must be valid; minSdk must fit the
   device; native code (when present) must match a device ABI. Failures during
   download, verification and entry preparation happen before the catalog entry
   is written; temporary files are removed. (The local-catalog, release-cache
   and available-cache writes themselves are separate atomic file writes, not a
   single transaction.)
5. **Compare with installed**: not installed → `not installed (fresh install)`;
   same certificate → `current`, `upgrade <old> -> <new>` or `downgrade <old> ->
   <new>` (installing a downgrade needs `--allow-downgrade`); different
   certificate (for example an F-Droid/Play build) → the add is refused with an
   explanation because the app would have to be reinstalled manually. `--force`
   adds the entry anyway with a warning; `check` then reports
   `SIGNATURE_MISMATCH` and installs/upgrades will fail until the app is
   reinstalled with the new signer.
6. **Generated entry**: `id` from `--id` or a slug of the APK label (fallback:
   repository name); `name` from `--name`, APK label or repo; `package`/`repo`/
   `source` from the APK and target; `asset` derived from the selected file name
   by replacing the version-like token with `*` (for example
   `shizuku-v13.6.0.r1086.2650830c-release.apk` → `shizuku-*-release.apk`,
   `clock-10-foss-release.apk` → `clock-*-foss-release.apk`). Only the first
   multi-part token is generalized; subsequent standalone numbers stay literal
   (`app-1.2.3-b-10.apk` → `app-*-b-10.apk`), so re-run `add` if the tail
   changes. fnmatch metacharacters in the literal parts are escaped; if the derived glob
   has no alphanumeric literal before `*` (for example `*.apk` from
   `1.2.3.apk`) or matches more than one asset in the release (or none
   uniquely), the exact escaped file name is used and a warning is printed;
   `--asset` can be used to choose a pattern. `exclude: []`, `channel` from the flag,
   default `version_regex` (omitted), `splits: false`, `enabled: true`, and
   `cert_sha256` from the downloaded APK.
7. The entry is written to the **local catalog**
   (`~/.local/share/apkm/local-catalog.json`, or `$APKM_HOME/local-catalog.json`,
   mode 600, atomic write), the release/available caches are updated, and a
   summary with `next: apkm install <id>` (or `apkm upgrade <id>`) is printed.
   Re-adding the same package updates the existing local entry (its id is
   kept); id/package conflicts with other local or external apps are errors.

Flags: `--asset GLOB`, `--id ID`, `--name NAME`, `--channel stable|prerelease`,
`--install` (run the normal install/upgrade transaction immediately; a current
app is only reinstalled with `--reinstall`), `--force`, `--reinstall`,
`--allow-downgrade`, `-y/--yes`, `-q/--quiet`, `--no-color`.

### Removing an app: `remove` vs `uninstall`

`apkm remove APP [--uninstall] [--keep-data | --delete-data] [--yes]` is the
reverse of `add`:

- If APP (id or package) is in the **local catalog**, its entry is deleted from
  `local-catalog.json` (the file stays with `apps: []` when the last entry is
  removed). Catalog pins in `state.json` are not touched.
- If the package is installed on the device: `--uninstall` uninstalls it without
  asking; otherwise a TTY asks `Also uninstall <pkg> from the device? [y/N]`
  (default No). `-y/--yes` chooses the default (No: remove the entry only). In
  non-TTY mode without `--uninstall` the app is left installed and a hint is
  printed: `app left installed (use --uninstall or 'apkm uninstall <app>')`.
  `--delete-data` does **not** imply `--uninstall` (same as `--keep-data`):
  use `--uninstall --delete-data` together.
- When uninstalling, data handling defaults to **keep** (`-k`): `--keep-data`
  and `--delete-data` are mutually exclusive (both together is a clap usage
  error, exit 2). On a real TTY without either flag or `-y`, a menu is shown:

  ```
  Uninstall <package>
    1) Uninstall the app and delete its data
    2) Uninstall the app only, keep its data
  Choose [1-2] [2]:
  ```

  Enter (or `2`) keeps data, `1` deletes it, invalid input repeats. `-y/--yes`
  and non-TTY mode choose the default (keep). With `--uninstall` on a TTY
  without `-y` there is no separate uninstall question, only this data menu
  (unless a flag was given). If selecting data handling fails (for example EOF),
  the command exits 1 and reports that the catalog entry was already removed.
- If uninstalling fails, the command exits 1 and explicitly reports that the
  catalog entry was already removed.
- If the app belongs to an external repository, `remove` refuses with
  `'<id>' is provided by repository '<repo>'; remove the repository with
  'apkm repo remove <repo>'`. Unknown apps get a hint to use
  `apkm uninstall <app>`.

`apkm uninstall APP [--keep-data | --delete-data] [-y]` only uninstalls an
installed package (APP may be a catalog id/package or a raw package name). On a
TTY without `-y` it asks `Proceed? [y/N]` first (default No: `Aborted.`, exit 0),
then asks the data-handling question above unless a flag was given; `-y` and
non-TTY mode skip prompts and default to keeping data. A raw package name that
is not in any catalog is accepted only in a TTY or with `-y`; in non-TTY mode
without `-y` the command fails before any uninstall/state change (after
read-only catalog and package-list resolution) and asks to re-run with `-y`.
Uninstall verifies the package is gone and never touches local or external
catalogs or state pins.

## Commands

| Command | Description |
|---|---|
| `apkm add TARGET [flags]` | Add a GitHub/GitLab repository app to the local catalog: fetch release, select/verify/download an APK, compare with the installed app, save the entry with certificate pin. Flags: `--asset GLOB`, `--id ID`, `--name NAME`, `--channel stable\|prerelease`, `--install`, `--force`, `--reinstall`, `--allow-downgrade`. |
| `apkm update` | Refresh release data for all enabled catalog apps (ETag/304). Prints `Updated: X, not modified: Y, failed: Z`; exit 1 if any failed. With an empty catalog it makes no network requests, prints the empty-catalog hint and exits 0. |
| `apkm check` | Table of catalog apps from the cache: `APP PACKAGE INSTALLED AVAILABLE STATUS`. Errors with a hint to run `apkm update` when no cache exists. With an empty catalog it prints the empty-catalog hint and exits 0. |
| `apkm list` | Same table without requiring a cache (same empty-catalog behavior as `check`). |
| `apkm info APP` | Source/repository, package, installed version and certificate, available tag/assets/digests, pin (catalog/state), backups, status. |
| `apkm upgrade [APP ...]` | Upgrade all enabled apps (or the named ids/packages). Flags: `--dry-run`, `--allow-downgrade`, `--reinstall`. |
| `apkm install APP` | Install a catalog app, or upgrade it when already installed. Flags: `--reinstall`, `--allow-downgrade`. |
| `apkm remove APP [--uninstall] [--keep-data \| --delete-data] [--yes]` | Remove the local catalog entry (reverse of `add`); if installed, ask whether to uninstall (or `--uninstall` without asking) and then choose keep/delete data (default keep; `--delete-data` requires `--uninstall` to take effect). External-repo and unknown apps are refused with hints. |
| `apkm uninstall APP [--keep-data \| --delete-data] [-y]` | Uninstall an installed app only (catalog id/package, or raw package name in TTY/with `-y`); default keep data; leaves catalogs and state pins untouched. |
| `apkm rollback APP` | Reinstall an APK from `backups/` (certificate must match the pin, installs with `-r -d`). Flag: `--to VERSIONCODE`. |
| `apkm repo add NAME URL\|PATH` | Add or refresh an external catalog (`https://`, `file://` or a local path). `repo list` shows `builtin`, `local` (user) and configured repositories; `repo remove NAME` removes an external one (`builtin` cannot be removed; `local` cannot be added, and `repo remove local` removes only a legacy config entry named `local` — see Catalog). |
| `apkm doctor` | PASS/FAIL checks: version, self-update target writability, aapt2, device SDK/ABIs, `pm` queries, rish+dex, ghostlock/su/shizuku probes, selected backend, GitHub token/rate limit, catalog. Exit 1 on critical failures. |
| `apkm self-update [--check] [--force]` | Replace the running `apkm` binary with the latest stable `369arc/apkm` GitHub release (no root/backend needed). `--check` only reports whether an update is available; `--force` reinstalls the latest even when its version equals/older than the running one. See [Self-update](#self-update). |

`APP` is a catalog `id` or a package name. Statuses: `upgrade`, `current`, `unknown`, `not-installed`, `error`.

Global flags: `-v/--verbose`, `-q/--quiet` (suppresses progress and step lines; data tables and final summaries remain), `-y/--yes`, `--no-color`, `--version`, `--help`.

Exit codes: `0` success, `1` runtime failure, `2` usage error (clap).

Interactive confirmation: on a real TTY (stdin+stdout), mutating transactions ask `Proceed? [y/N]` (default No) unless `-y/--yes` is given; in non-TTY contexts (pipes, `run-as` scripts) no prompt is shown and the command proceeds. Exceptions: `apkm add` may show a numbered asset menu for multiple candidates on a TTY (non-TTY without `--asset`/`-y` errors with a hint); `apkm remove` asks `Also uninstall <pkg> from the device? [y/N]` (default No) only when uninstalling a local-catalog app without `--uninstall`/`-y`; when an uninstall proceeds, `remove`/`uninstall` ask the data-handling menu `Choose [1-2] [2]` unless `--keep-data`/`--delete-data`/`-y` is given (non-TTY defaults to keep); `apkm uninstall` first asks `Proceed? [y/N]` on a TTY without `-y` and refuses raw non-catalog packages in non-TTY mode unless `-y` is given. `--dry-run` never prompts, never downloads, never takes the lock, and always prints plain text.

## Semantics

`upgrade`/`install` build a plan from the cached release data and show a transaction table (`App`, `Installed`, `Available`, `Size`, `Action`) with `Transaction summary: N upgrade, M install, K skip`.

**Before download**, statuses and the plan are preliminary and heuristic: `check`/`list`/`info` and the plan compare the installed versionName with the release version extracted from the tag. The APK's versionCode is not known until it is downloaded (true for GitHub and GitLab). Skip reasons say so explicitly, e.g. `versionName matches release; versionCode unknown until download (use --reinstall to reinstall)` or `installed versionName is newer than release; versionCode unknown until download (use --allow-downgrade)`. Dry-run labels upgrade/downgrade actions as `(preliminary, based on versionName; versionCode verified after download)` or `unknown version; will verify after download`. When all apps are `current`, `check`/`list` print `All match by versionName; versionCode is verified after download.`

**After download**, the downloaded APK's versionCode is authoritative:

- `versionCode > installed` → install (with backend `-r`).
- `versionCode == installed` → skip unless `--reinstall` (otherwise `Already current.`).
- `versionCode < installed` → refuse unless `--allow-downgrade` is given, then install with `-d`.

Because of this, a release with a higher versionName but lower versionCode is refused after download unless `--allow-downgrade` is passed; a release with an equal or lower versionName but higher versionCode installs with `--reinstall`/`--allow-downgrade`. To resolve a divergence explicitly, run `apkm upgrade <id> --allow-downgrade` (or `--reinstall`): apkm downloads the APK and decides by versionCode.

Before installing over an existing app, apkm backs up the installed base APK and splits to `backups/<pkg>/<versionCode>/` with a `meta.json` (backup failures are reported as visible `✗ backup failed (continuing): ...` lines but do not abort the install). After the backend reports success, apkm polls `pm list packages --show-versioncode` (up to 3 attempts, 0.5 s apart) and only records `state.json` if the installed versionCode matches the downloaded one. A failure on one app does not stop the remaining apps; the command exits 1 and prints `Failed: N` with reasons if anything failed, otherwise `Complete!`.

## Self-update

`apkm self-update` updates the apkm binary itself from the latest stable GitHub release of `369arc/apkm` (via the same GitHub API client, including `APKM_GITHUB_API` for tests):

- **Asset selection**: the release asset name must match `apkm-*-<arch-suffix>`, where `aarch64` maps to `aarch64-linux-android` (`x86_64` is mapped for desktop/test hosts); `SHA256SUMS` is never selected. If no asset matches, the error lists the release's assets.
- **Version decision**: the release tag is stripped of a leading `v` and compared as a numeric dotted tuple with the compiled version. A newer release installs; an equal version prints `apkm <version> is up to date` and does nothing; an older release prints `installed apkm <version> is newer than the latest release <tag>; nothing to do`. `--force` replaces the binary even when versions are equal (or downgrades to an older release, with a warning). `--check` only fetches the release and prints the status (`apkm 0.3.0 → 0.3.1 available (...)` / up to date), downloading and changing nothing.
- **Tag format and exit codes**: release tags must be a strict numeric dotted version (`vX.Y.Z` or `X.Y.Z`; suffixes such as `-rc.1`, `-stable` or `0.3.0foo`, and empty segments like `1..2`, are rejected as invalid). The compiled current version is validated with the same strict parser before any network request. `--check` exits `0` when it obtained a status (update available, up to date, or installed newer than latest); it exits `1` when the check could not be completed (GitHub API/404/rate-limit error, invalid tag, or no asset for the device architecture).
- **Download and verification**: the binary is downloaded into the cache tmp directory through the regular `http::download` path (GitHub host allowlist, redirect-hop validation, progress UI). `sha256:<hex>` from the GitHub release metadata is checked strictly (size also checked when the release reports it). If the release has no sha256 digest (or an unsupported digest algorithm), apkm downloads the release's `SHA256SUMS` asset and matches the line for the selected binary; if neither is available or the digest differs, the update is refused.
- **Pre-replace sanity**: the downloaded binary is chmod 755 and run with `--version`; its output must contain `apkm <release-version>`. A wrong version, non-zero exit or failed spawn aborts without touching the target.
- **Backup and atomic replace**: the current binary is copied to `<data>/backups/self/apkm-<current-version>` (mode 755), then the new binary is copied to `.<name>.new.<pid>` in the same directory as the target, chmod 755, and moved over the target with `fs::rename` (atomic on the same filesystem). The backup is only created after verification succeeds. If the target file or directory is not writable, the error says `cannot replace <path>: permission denied ...; update manually by copying <asset> to <path>` and nothing is changed.
- **Output**: plain/non-TTY output is stable; `-q` keeps only errors and the final `Updated apkm <old> → <new>` plus the backup path. No prompt is shown, so `--yes` is accepted but not required.
- **Limitations**: there is no signature/GPG verification of the release binary — trust is GitHub release integrity plus the `sha256` digest or `SHA256SUMS` asset; the command only replaces the single binary (it needs write access to the directory containing the running `apkm`, normally `$PREFIX/bin`, and works as a normal Termux uid without root or a backend). The first update from v0.2.2 (or older) to v0.3.0 must be done manually because those versions do not have `self-update` yet. In debug builds only (hermetic tests), the `APKM_SELF_EXE` environment variable overrides the target path; release builds ignore it and always use the running binary.

## Security model

- **Digest / size**: when a release asset carries `sha256:<64 hex>` (GitHub API), it must match the downloaded file (case-insensitive hex; a malformed `sha256:` value or a mismatch is a hard error). If no digest is provided, apkm prints `size ... (no digest in release metadata)` and checks size only if the release reports one. GitLab assets have no size or digest; integrity relies on the pinned certificate, package/versionCode checks and Android's own signature verification at install time. Unknown digest algorithms produce a visible `✗ unsupported digest ...` warning and a size check when size is known.
- **Signature certificate**: full cryptographic signature verification is **not** performed by apkm — Android's package manager verifies signatures during install. apkm extracts the first signer certificate (APK Signing Block v3.1 → v3 → v2, fallback v1 `META-INF/*.RSA|DSA|EC` via a minimal PKCS#7 DER walk) and compares its SHA-256.
- **Pins**: the expected certificate is the catalog `cert_sha256` or `state.installed[pkg].cert_sha256` (both normalized). If the installed certificate differs from the download → `SIGNATURE_MISMATCH`; if the pin differs → `CERT_PIN_MISMATCH`; if the catalog and state pins differ → `PIN_CONFLICT`. Exception: when the catalog and state pins differ **and the installed certificate already matches the catalog pin** (for example after manually reinstalling an app with a new signer), the state pin is treated as stale: a warning is printed/logged, the check continues with the catalog pin, and a successful install updates the state pin. If the app is already current (no install needed), the state pin is reconciled in place by refreshing only `cert_sha256`/`updated_at` (version fields are kept, no reinstall happens). apkm never uninstalls or replaces an app automatically on a mismatch. A fresh install without any pin records the certificate after success (TOFU); `remove` and `uninstall` intentionally do not touch state pins, so a later reinstall is still verified against them. Apps signed by F-Droid/Play cannot be updated from upstream-signed releases — Android will reject the install; reinstall manually or use a catalog matching your signer.
- **API requests with tokens** (`Authorization: Bearer` for GitHub, `PRIVATE-TOKEN` for GitLab) never follow redirects: curl runs without `-L` (plus `--proto-redir =https` as defense in depth), and any 3xx response (except 304) is an error naming only the status and target host. Tokens are passed via curl stdin config (`-K -`), never in argv, and are redacted from logs and error messages.
- **Downloads**: the starting URL must be `https` with the exact provider host (`github.com` or `gitlab_host`), no userinfo, default port only. Redirects (`-L --proto-redir =https --max-redirs 5`) are validated hop-by-hop from curl's header dump before the file is accepted; the allowlist is exact (no wildcards): GitHub `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`; GitLab only `gitlab_host`. Relative and protocol-relative `Location` values are resolved against the previous URL. Every redirect block is checked, including chains preceded by `1xx` informational blocks or proxy `200 Connection established` blocks; informational and proxy blocks neither end validation nor change the current URL. A disallowed hop removes the temporary file, aborts the progress UI and returns an error naming the host (never the full URL/query).
- **Repositories**: `apkm repo add` accepts `https://` URLs, `file://` URLs or local paths (plain `http` is rejected), and repository names must be lowercase slugs `[a-z0-9][a-z0-9_-]*`. External catalogs are trusted as authored — they choose repositories, asset globs, version regexes and certificate pins.
- **Self-update**: the downloaded apkm binary is verified against the release `sha256:` digest (or the release's `SHA256SUMS` asset) and its `--version` output before atomic replacement; there is no signing key or GPG signature on apkm releases.
- **Hostnames**: `gitlab_host` and `APKM_GITLAB_HOST` are validated as bare DNS hostnames (no scheme, port, path, userinfo or whitespace); an invalid `APKM_GITLAB_HOST` is a hard error before any network request. The only plain-http exception is a loopback API base for local tests (`APKM_GITHUB_API`/`APKM_GITLAB_API`).

## Catalog

**The built-in catalog ships empty.** `catalog/repositories.json` (JSON schema 1) is compiled into the binary and contains no apps, so apkm starts clean: every user decides which apps to track. With no apps configured, `check`, `list` and `update` print a hint and exit 0 (`update` makes no network requests); `doctor` reports `builtin 0 apps, local 0 apps, 0 repositories, 0 apps total`.

Catalogs are resolved in order **builtin → local → external `repos`**: `local` is
`<data>/local-catalog.json` (schema 1, name `local catalog`, written by
`apkm add` with mode 600 and atomic replacement; `apkm remove` deletes its
entries while keeping the file with `apps: []`). External repositories added
with `apkm repo add` come after it. Duplicate ids/packages from later sources
are ignored with a warning (the first, local or builtin entry wins).
`repo list` shows `local (user) N` when the local catalog exists; `local` is
reserved and `repo add local` is rejected. `repo remove local` refuses with a
pointer to `apkm remove <app>` unless a legacy config entry named `local`
exists (then only that config entry and its cache are removed, and
`local-catalog.json` is untouched). Use `apkm add` for one app at a time,
`apkm remove` / `apkm uninstall` for the reverse flow, and `apkm repo add` /
`repo remove` for full external catalogs.

### Bring your own catalog

A catalog is a JSON document listing apps and where their release APKs come from. The same schema is used for external catalogs and the embedded one. `catalog/example.json` is a small external catalog you can add as-is; it tracks Shizuku from GitHub Releases and Aurora Store from GitLab Releases:

```sh
apkm repo add example ./catalog/example.json          # local file
apkm update                                           # fetch release metadata (GitHub + GitLab)
apkm check                                            # installed vs available table
apkm info aurora                                      # repository, assets, pin, backups, status
apkm install shizuku                                  # or: apkm upgrade / upgrade --dry-run
apkm repo list                                        # builtin + configured repositories
apkm repo remove example                              # remove an external repository
```

`apkm repo add NAME SOURCE` accepts:

- a local file path (`./my-catalog.json`, `~/catalog.json`);
- a `file://` URL;
- an `https://` URL — fetched once and cached under `cache/repos/<name>.json`; plain `http://` is rejected.

`NAME` must be a lowercase slug `[a-z0-9][a-z0-9_-]*`; `builtin` and `local` are reserved and cannot be replaced or removed. Re-adding the same name updates its source. Removed repositories are also removed from `cache/repos/`.

Typical flow: `apkm repo add NAME <file|https-url>` → `apkm update` → `apkm check` (or `list`) → `apkm install APP` / `apkm upgrade` (`--dry-run` first to inspect the plan). `upgrade` and `install` use the cached release data written by `update`.

Duplicate `id` or `package` entries from later repositories are ignored with a warning; the first one wins (builtin first, then config order).

### Catalog format (schema 1)

The checked-in [`catalog/example.json`](catalog/example.json):

```json
{
  "schema": 1,
  "name": "apkm example catalog",
  "apps": [
    {
      "id": "shizuku",
      "name": "Shizuku",
      "package": "moe.shizuku.privileged.api",
      "repo": "RikkaApps/Shizuku",
      "asset": ["shizuku-*-release.apk"],
      "exclude": [],
      "channel": "stable",
      "version_regex": "^[vV]?(\\d+(?:\\.\\d+)+)",
      "cert_sha256": "268b5590e868fb08bae7e0ac413564cd1ff88f5ccff74af9dbd0dc918e30db30",
      "splits": false,
      "enabled": true
    },
    {
      "id": "aurora",
      "name": "Aurora Store",
      "package": "com.aurora.store",
      "repo": "AuroraOSS/AuroraStore",
      "source": "gitlab",
      "asset": ["AuroraStore-[0-9]*.apk"],
      "exclude": ["AuroraStore-hw-*", "AuroraStore-preload-*"],
      "channel": "stable",
      "version_regex": "^[vV]?(\\d+(?:\\.\\d+)+)",
      "cert_sha256": "4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f",
      "splits": false,
      "enabled": true
    }
  ]
}
```

Fields:

- `id` (lowercase slug, unique), `name`, `package` (Android package name, unique), `repo` (`owner/name` for GitHub; full project path including optional subgroups for GitLab), `source` (`github` default when omitted, or `gitlab`).
- `asset`: non-empty list of fnmatch globs (`*`, `?`, `[...]`, `\`) tried in order; `exclude`: globs removed before selection.
- `channel`: `stable` or `prerelease` (GitHub: skips prereleases for stable; GitLab: skips `upcoming_release` for stable).
- `version_regex`: optional regex applied to the release tag (then release name), capture group 1 or full match; default `^[vV]?(\d+(?:\.\d+)*)`.
- `cert_sha256`: 64 hex digits pinning the APK signing certificate, or `null`/omitted for TOFU on first install.
- `splits`: if true, multiple matches of the first matching glob form one split APK set.
- `enabled`: default `true`; disabled entries stay in the catalog but are not updated or upgraded.

### Asset selection

Asset globs are tried in order; the first glob with matches decides. One match selects that asset; multiple matches form a split APK set when `splits: true`, otherwise an `ambiguous` error lists the candidates (add `exclude` patterns or narrow the glob). If no glob matches, the error lists all assets in the release.

`.apks`/`.xapk` archives are unpacked, ABI splits for unsupported ABIs (`arm64_v8a`, `armeabi_v7a`, `x86_64`, `x86`) are filtered out, base and non-ABI splits are kept.

### Certificate pins

`cert_sha256` is the SHA-256 of the APK signing certificate (DER). To get it for an APK:

```sh
cargo run --example cert -- app.apk                  # prints cert_sha256 (+ package/versionCode with aapt2)
aapt2 dump badging app.apk                           # package, versionCode, versionName, minSdk, ABI
pm path <package>                                    # installed base.apk path (back it up and inspect it)
```

Pin the certificate of the **upstream release APK you intend to install**. If your installed app is signed with a different key (for example an F-Droid or Play build), Android rejects the update; the catalog entry must match the signing key already installed on the device. Without a pin, the certificate is recorded on first install (TOFU) and checked on later updates.

### GitLab specifics

- `source: "gitlab"` uses GitLab API v4; `repo` may be a nested project path (`group/sub/project`).
- Release assets can come from `assets.links` or from markdown `/uploads/...` attachments in the release description; attachments are resolved through the cached project id to `https://<gitlab_host>/-/project/<id>/uploads/...`.
- GitLab release metadata has no asset size or digest; verification relies on the certificate pin, package/versionCode checks and Android's signature check at install time.
- `gitlab_host` (default `gitlab.com`, override in config or with `APKM_GITLAB_HOST`) selects a self-hosted GitLab instance.

## Backends

Install/uninstall commands are generated as POSIX sh scripts and executed through the selected backend. Because `ghostlock-root` and `rish` always exit 0 and lose stderr, scripts merge `2>&1`, end with `printf '\n__APKM_RC=%s\n' "$rc"`, and capture the exit code of each install phase (create/write/commit); success requires rc=0 **and** a line starting with `Success`, and a `Failure` line always wins. In root context `pm` is never used — scripts call `cmd package` directly.

- **`ghostlock`**: root helper launched through Shizuku's `rish` (uid 2000). The helper runs the staging script as root from the configurable `ghostlock_root` path, copying APKs into `/data/local/tmp/apkm-stage-<token>` (handed to uid 2000 for cleanup); the install script then runs through `rish` (uid 2000) using `cmd package install -r --user 0 [-d]` or the `install-create`/`install-write`/`install-commit` session (Android 16 has no `install-multiple`). The helper itself is not shipped by apkm; on devices without one use `su` or `shizuku`.
- **`su`**: generic root via `su -c '/system/bin/sh <script>'`, staging in `/data/local/tmp`; `cmd package` runs under `runcon u:r:shell:s0` when `runcon` is available, falling back to a direct call only if `runcon` is absent. Not verified on a live device in this release.
- **`shizuku`**: rish-only (uid 2000); APKs are staged under `$EXTERNAL_STORAGE/Android/data/com.termux/files/apkm-stage-<token>/`, installed with `cmd package`, cleaned up by Termux. Not verified on a live device in this release.
- **`mock`**: test backend that mutates `<data>/mock_device.json` instead of touching a device.

Auto-detection (`backend: "auto"`): `ghostlock` (rish answers uid 2000 and `ghostlock-root -c 'id -u'` → 0) → `su` (`id -u` → 0 and a read-only `cmd package list packages` probe succeeds) → `shizuku` (rish → uid 2000). Override with `backend` in the config or `APKM_BACKEND`. `apkm doctor` runs the same probes; `su` is reported as FAIL if `id -u` works but `cmd package list packages` does not. When auto-detection finds no usable backend, the error lists each backend with its concrete reason (missing/unresponsive `rish` with a short redacted output line, `ghostlock` probe failure, `su` root/`cmd package list packages` failure) plus a hint to run `apkm doctor` and to restart/reinstall Shizuku if it was just reinstalled. The same diagnostics back the `apkm doctor` lines.

## Configuration & paths

Config: `$APKM_CONFIG`, else `$XDG_CONFIG_HOME/apkm/config.json`, else `~/.config/apkm/config.json` (written with mode 600):

```json
{
  "github_token": "ghp_...",
  "gitlab_token": "glpat-...",
  "gitlab_host": "gitlab.com",
  "backend": "auto",
  "rish_path": "~/rish",
  "ghostlock_root": "/data/local/tmp/ghostlock-root",
  "repos": [{"name": "myrepo", "url": "https://example.com/catalog.json"}]
}
```

Data directory: `$APKM_HOME`, else `$XDG_DATA_HOME/apkm`, else `~/.local/share/apkm/`:

- `local-catalog.json` — apps added with `apkm add` (schema 1, mode 600);
- `available.json` — cached release data for catalog apps;
- `state.json` — certificate pins and install metadata (`state.installed[pkg]`);
- `cache/releases/<key>.json` — ETag + last release per repository (GitHub key `owner/repo` → `owner__repo.json`; GitLab key `gitlab:owner/repo` → `gitlab__owner__repo.json`, including cached `project_id`);
- `cache/repos/<name>.json` — cached https external catalogs; `cache/tmp/` — transient downloads;
- `backups/<pkg>/<versionCode>/` — `base.apk`, splits, `meta.json`;
- `run/` — transient backend scripts; `logs/apkm.log` — log (tokens redacted);
- `lock` — `flock` file for mutating commands.

Environment: `GITHUB_TOKEN` / `GH_TOKEN`, `GITLAB_TOKEN`, `APKM_HOME`, `APKM_CONFIG`, `APKM_BACKEND` (`auto|ghostlock|su|shizuku|mock`), `APKM_AAPT2`, `APKM_CURL`, `APKM_GITHUB_API`, `APKM_GITLAB_API`, `APKM_GITLAB_HOST`, `APKM_NO_BACKOFF` (`APKM_BACKOFF=0` alias), `APKM_SELF_EXE` (debug/test builds only; release ignores it), `NO_COLOR`, `TERM=dumb`.

## UX

- **TTY**: ANSI colors (`✓` green, `✗` red, `!` yellow, bold/cyan headings, dim secondary), download progress bar updated in place (`[####----] 5.2 MB / 16.2 MB 34% 3.1 MB/s ETA 00:04`), spinner with elapsed time for `Installing`, width from `ioctl(TIOCGWINSZ)` (fallback 80), truncation by visible width.
- **Non-TTY** (pipes, logs, `run-as`): no ANSI, no `\r`; stable line-oriented output. Downloads print `Downloading <app> <tag> (<size>)` (no size suffix when unknown) and `Downloaded <size>`.
- **Plain output**: `--no-color`, non-empty `NO_COLOR`, `TERM=dumb` (no ANSI colors, no carriage returns).
- **`-q/--quiet`**: suppresses progress and step lines, but data tables and final summaries remain and may still be colored on a TTY; combine with `--no-color`/`NO_COLOR`/`TERM=dumb` for plain output.
- Progress, spinners and colors are never written to `logs/apkm.log`.

## Testing / Development

```sh
cargo test --locked                         # 260 tests: 163 unit + 97 integration, hermetic
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
./scripts/build-android.sh                  # release build for aarch64-linux-android (NDK r29, --locked)
cargo run --example cert -- app.apk         # print cert_sha256 (+ package/versionCode with aapt2)
```

Integration tests (`tests/cli_*.rs`) use a fake `curl`, a fake `aapt2`, fake `rish`/`su`/`pm`/`getprop` scripts and synthetic signed APKs; no network or device is needed. The signing parser was cross-checked against `androguard 4.1.4` on 32 real APKs (release and installed base APKs) with matching certificate SHA-256 values. GitHub Actions CI (`.github/workflows/ci.yml`) runs `cargo fmt --check`, clippy and `cargo test --locked` on ubuntu-latest; the Android cross-build is not part of CI.

## Repository layout

```
src/                 library + binary (cli, add, catalog, github, gitlab, http, apk, signing,
                     policy, device, backend, state, ops, ui, proc, config, context, ...)
catalog/             repositories.json (empty built-in catalog) + example.json (sample external catalog)
examples/cert.rs     certificate printer for computing catalog pins
scripts/             build-android.sh (NDK cross-build)
tests/               CLI integration tests with hermetic fakes (cli_*.rs, common/)
.github/workflows/   ci.yml
```

## Verified on a real device

Tested on a real arm64 Android 16 (SDK 36) device with Termux and Shizuku/rish:

- v0.1.0: `doctor`, `update` (GitHub + GitLab with ETag/304), `check`/`list`/`info`, `upgrade --dry-run`, `install --reinstall` and `upgrade` (including backup and post-install verification), real downloads through the GitHub redirect chain, and TTY/plain output modes.
- v0.2.0/v0.2.1 (30.12): `add` (including single-number version globs such as `clock-10-foss-release.apk` and clear skipped-asset errors), the local catalog, and `remove`/`uninstall` including the interactive data-handling menu and `--keep-data`/`--delete-data`/`-y`/non-TTY defaults.
- v0.2.2 (30.12): `doctor` and `check` on a populated local catalog; stale state-pin reconciliation is covered by hermetic install/rollback tests.
- v0.3.0 (30.12): `self-update` (update, `--check`, `--force`, digest/SHA256SUMS verification, version sanity, backup, atomic replace, permission errors) is covered by hermetic tests; live `apkm self-update --check` reports the installed 0.3.0 as newer than the latest published release until v0.3.0 is published.

Not verified live yet: `su` backend, Shizuku-only staging, multi-APK split sets and `.apks`/`.xapk` archives, `rollback`, and the interactive asset-selection menu with multiple candidates (covered by hermetic tests/fakes).

## Limitations & caveats

- Statuses and dry-run plans are heuristic (versionName) until download; versionCode is authoritative only after the APK is fetched.
- Renamed or transferred repositories that answer a same-authority `301` on the API are not followed; update the catalog entry (`repo`/`source`).
- GitLab release assets carry no size or digest; verification relies on the cert pin, package/versionCode checks and Android's signature check.
- Apps originally installed from F-Droid/Play (different signing key) cannot be updated with upstream-signed builds; Android rejects them — reinstall manually.
- The anonymous GitHub API limit is 60 requests/hour; set a token for regular use.
- Android 16 has no `cmd package install-multiple` (splits use install sessions); in root context `pm` does not work and scripts use `cmd package` under `runcon` (or the ghostlock helper).
- The `ghostlock` backend requires an external root helper reachable via Shizuku `rish`; on devices without one use `su`/`shizuku`.
- `--allow-downgrade` and `rollback` do not migrate app data; data may be incompatible after a downgrade.
- External catalogs are trusted as authored and are not validated beyond schema/slug/glob checks.
- `.apks` bundles are handled on a best-effort basis (ABI splits filtered by name); complex bundles with multiple standalone variants may need an explicit catalog glob.
- `apkm self-update` replaces only the binary and needs write access to its directory (normally `$PREFIX/bin`); it has no signature verification (trusts GitHub release + `sha256` digest/`SHA256SUMS`) and the first upgrade from v0.2.2 or older to v0.3.0 must be done manually.
- `apkm add` does not discover apps by package name or search GitHub/GitLab; give a repository (`owner/repo` or URL) or a direct release-asset URL. It adds one base APK (`splits: false`); split APK sets, `.apks`/`.xapk` archives and non-APK release assets still require a hand-written catalog entry.
- `apkm add` in non-TTY mode with multiple candidate assets requires `--asset '<glob>'` or `-y` (top-ranked asset); interactive selection needs a real TTY.
- The generated catalog entry pins the signing certificate of the downloaded APK. If that differs from the installed app, `add` refuses unless `--force` is given, and later installs/upgrades fail with `SIGNATURE_MISMATCH` until the app is reinstalled with the new signer.
- `apkm remove` only removes entries from the local catalog; apps from external repositories are managed through `apkm repo remove <repo>`.
- Data handling (`--keep-data`/`--delete-data`, default keep) and interactive prompts require a TTY; scripts should pass the flags explicitly. A raw package name in `apkm uninstall` (not present in any catalog) requires a TTY or `-y`.

## License

MIT — see [LICENSE](LICENSE).
