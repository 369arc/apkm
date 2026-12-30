# apkpm

[![CI](https://github.com/369arc/apkpm/actions/workflows/ci.yml/badge.svg)](https://github.com/369arc/apkpm/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

An APK package manager for Android/Termux: add an app from a GitHub or GitLab repository with one command, track it in a local catalog (or bring your own full catalog), and install/update it with signature, digest and versionCode checks, backups and rollback.

## Overview / Why

Android has no `apt` or `flatpak` for apps installed outside a store. `apkpm` fills that gap for Termux users who want reproducible, upstream-signed builds: it tracks release assets in a catalog of repositories that you provide, downloads the APK, verifies what it can on-device (SHA-256 digest, package name, versionCode, minSdk, ABI, signing certificate), backs up the installed APK, installs through root or Shizuku, and verifies the installed versionCode afterwards.

It is a single small Rust binary (no Python, no TLS crates — it shells out to the system `curl` and `aapt2`), designed to work inside Termux without `jq`, `unzip`, `flock` or other extra tooling.

## Features

- **Commands**: `add`, `update`, `check`, `list`, `info`, `upgrade`, `install`, `remove`, `uninstall`, `rollback`, `repo add/list/remove`, `doctor`.
- **Two release providers**: GitHub Releases (`releases/latest` with 404 fallback to the releases list) and GitLab Releases (API v4, `assets.links` and markdown `/uploads/...` attachments rewritten to the project upload URL).
- **Easy onboarding (`apkpm add`)**: give an `owner/repo`, a GitHub/GitLab URL or a release-asset URL; apkpm finds the release, picks an APK for the device (ABI filtering/ranking or interactive choice), downloads and verifies it, extracts package/versionCode/certificate, compares with the installed app and saves a complete entry (with certificate pin) to the local catalog. `apkpm remove` is the reverse flow.
- **Local catalog + external catalogs**: apps added with `apkpm add` live in `local-catalog.json`. The built-in catalog ships empty; full catalogs can be added as local files, `file://` URLs or `https://` URLs with `apkpm repo add`. A sample external catalog is in `catalog/example.json`.
- **Verification**: APK signing certificate extracted from the APK Signing Block (v3.1 / v3 / v2, v1 PKCS#7 fallback), SHA-256 digest and size checks when provided by the release, package/versionCode/minSdk/ABI validation, split/`.apks`/`.xapk` handling.
- **versionCode policy**: versionName is only a preliminary hint; the final decision is made from the downloaded APK's versionCode.
- **Backups and rollback**: `backups/<pkg>/<versionCode>/` keeps the installed base APK and splits; `rollback` reinstalls a backup with `-d`.
- **Install backends**: `ghostlock` (root helper launched through Shizuku `rish`), generic `su`, `shizuku` (rish only), and `mock` for tests; auto-detection with manual override.
- **UX**: colors, progress bar and spinner on a TTY; stable plain lines when piped or run via `run-as`; interactive numbered asset menu for `apkpm add`; `--quiet`, `--yes`, `--no-color`, `--dry-run` (always plain, no lock).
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
# download apkpm-v0.2.0-aarch64-linux-android from the release page, then:
chmod +x apkpm-v0.2.0-aarch64-linux-android
mv apkpm-v0.2.0-aarch64-linux-android "$PREFIX/bin/apkpm"
apkpm --version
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
./scripts/build-android.sh          # runs cargo build --target aarch64-linux-android --release --locked
```

The script looks for the NDK in `ANDROID_NDK_HOME`, then `~/Android/Sdk/ndk/r29`, `~/Android/Sdk/ndk/r28c` (fallback) and `~/Android/Sdk/ndk/29.*`, and sets the linker/CC/AR environment variables. Copy the result to the device, e.g. through `adb` and Termux `run-as`:

```sh
adb shell 'run-as com.termux sh -c "cat > /data/data/com.termux/files/usr/bin/apkpm && chmod 755 /data/data/com.termux/files/usr/bin/apkpm"' \
  < target/aarch64-linux-android/release/apkpm
```

or simply `cp target/aarch64-linux-android/release/apkpm "$PREFIX/bin/apkpm"` if you built on-device. `$PREFIX/bin` is already in Termux's `PATH`.

## Quick start

The built-in catalog is empty, so start by adding the app(s) you want. The
shortest path is `apkpm add <owner/repo|url>`; it creates the local catalog entry
for you (see [Adding an app from a repository](#adding-an-app-from-a-repository)).
The sample catalog (`catalog/example.json`) tracks Shizuku from GitHub and Aurora
Store from GitLab if you prefer a ready-made catalog (see
[Bring your own catalog](#bring-your-own-catalog)).

```sh
apkpm doctor                                     # check tools, device access, backend, GitHub, catalog
apkpm add RikkaApps/Shizuku                      # find release, verify APK, save local catalog entry
apkpm check                                      # table: installed vs available + status
apkpm install shizuku                            # install the app (or: apkpm add ... --install)
apkpm upgrade --dry-run                          # preliminary plan, no downloads, no lock
apkpm upgrade                                    # upgrade all enabled catalog apps
apkpm remove shizuku                             # remove local entry (asks before uninstalling)
apkpm remove shizuku --uninstall                 # remove local entry and uninstall the app
apkpm uninstall shizuku                          # uninstall only, keep the catalog entry
```

The catalog-only path also works unchanged:

```sh
apkpm repo add example ./catalog/example.json    # add the sample external catalog
apkpm update                                     # refresh release data for all enabled catalog apps
apkpm check
apkpm info aurora                                # repository, assets, certificate pins, backups
apkpm install shizuku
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

Typical `apkpm update` output (for the sample catalog, with one failing entry):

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
No apps in catalog. Built-in catalog is empty; add your own: apkpm repo add <name> <file|https-url>
Updated: 0, not modified: 0, failed: 0
```

## Adding an app from a repository

`apkpm add` builds a catalog entry from a repository release without requiring a
hand-written JSON entry:

```sh
apkpm add RikkaApps/Shizuku                          # owner/repo (GitHub)
apkpm add gemwalletcom/wallet                        # owner/repo (GitHub)
apkpm add https://gitlab.com/AuroraOSS/AuroraStore   # GitLab project URL (nested groups allowed)
apkpm add https://github.com/RikkaApps/Shizuku/releases/download/v13.6.0/shizuku-v13.6.0-release.apk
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

1. apkpm fetches the latest release with the same GitHub/GitLab client as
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
   `shizuku-v13.6.0.r1086.2650830c-release.apk` → `shizuku-*-release.apk`).
   fnmatch metacharacters in the literal parts are escaped; if the derived glob
   has no alphanumeric literal before `*` (for example `*.apk` from
   `1.2.3.apk`) or matches more than one asset in the release (or none
   uniquely), the exact escaped file name is used and a warning is printed;
   `--asset` can be used to choose a pattern. `exclude: []`, `channel` from the flag,
   default `version_regex` (omitted), `splits: false`, `enabled: true`, and
   `cert_sha256` from the downloaded APK.
7. The entry is written to the **local catalog**
   (`~/.local/share/apkpm/local-catalog.json`, or `$APKPM_HOME/local-catalog.json`,
   mode 600, atomic write), the release/available caches are updated, and a
   summary with `next: apkpm install <id>` (or `apkpm upgrade <id>`) is printed.
   Re-adding the same package updates the existing local entry (its id is
   kept); id/package conflicts with other local or external apps are errors.

Flags: `--asset GLOB`, `--id ID`, `--name NAME`, `--channel stable|prerelease`,
`--install` (run the normal install/upgrade transaction immediately; a current
app is only reinstalled with `--reinstall`), `--force`, `--reinstall`,
`--allow-downgrade`, `-y/--yes`, `-q/--quiet`, `--no-color`.

### Removing an app: `remove` vs `uninstall`

`apkpm remove APP [--uninstall] [--keep-data | --delete-data] [--yes]` is the
reverse of `add`:

- If APP (id or package) is in the **local catalog**, its entry is deleted from
  `local-catalog.json` (the file stays with `apps: []` when the last entry is
  removed). Catalog pins in `state.json` are not touched.
- If the package is installed on the device: `--uninstall` uninstalls it without
  asking; otherwise a TTY asks `Also uninstall <pkg> from the device? [y/N]`
  (default No). `-y/--yes` chooses the default (No: remove the entry only). In
  non-TTY mode without `--uninstall` the app is left installed and a hint is
  printed: `app left installed (use --uninstall or 'apkpm uninstall <app>')`.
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
  'apkpm repo remove <repo>'`. Unknown apps get a hint to use
  `apkpm uninstall <app>`.

`apkpm uninstall APP [--keep-data | --delete-data] [-y]` only uninstalls an
installed package (APP may be a catalog id/package or a raw package name). On a
TTY without `-y` it asks `Proceed? [y/N]` first (default No: `Aborted.`, exit 0),
then asks the data-handling question above unless a flag was given; `-y` and
non-TTY mode skip prompts and default to keeping data. A raw package name that
is not in any catalog is accepted only in a TTY or with `-y`; in non-TTY mode
without `-y` the command fails before touching the backend and asks to re-run
with `-y`. Uninstall verifies the package is gone and never touches local or
external catalogs or state pins.

## Commands

| Command | Description |
|---|---|
| `apkpm add TARGET [flags]` | Add a GitHub/GitLab repository app to the local catalog: fetch release, select/verify/download an APK, compare with the installed app, save the entry with certificate pin. Flags: `--asset GLOB`, `--id ID`, `--name NAME`, `--channel stable\|prerelease`, `--install`, `--force`, `--reinstall`, `--allow-downgrade`. |
| `apkpm update` | Refresh release data for all enabled catalog apps (ETag/304). Prints `Updated: X, not modified: Y, failed: Z`; exit 1 if any failed. With an empty catalog it makes no network requests, prints the empty-catalog hint and exits 0. |
| `apkpm check` | Table of catalog apps from the cache: `APP PACKAGE INSTALLED AVAILABLE STATUS`. Errors with a hint to run `apkpm update` when no cache exists. With an empty catalog it prints the empty-catalog hint and exits 0. |
| `apkpm list` | Same table without requiring a cache (same empty-catalog behavior as `check`). |
| `apkpm info APP` | Source/repository, package, installed version and certificate, available tag/assets/digests, pin (catalog/state), backups, status. |
| `apkpm upgrade [APP ...]` | Upgrade all enabled apps (or the named ids/packages). Flags: `--dry-run`, `--allow-downgrade`, `--reinstall`. |
| `apkpm install APP` | Install a catalog app, or upgrade it when already installed. Flags: `--reinstall`, `--allow-downgrade`. |
| `apkpm remove APP [--uninstall] [--keep-data \| --delete-data] [--yes]` | Remove the local catalog entry (reverse of `add`); if installed, ask whether to uninstall (or `--uninstall` without asking) and then choose keep/delete data (default keep; `--delete-data` requires `--uninstall` to take effect). External-repo and unknown apps are refused with hints. |
| `apkpm uninstall APP [--keep-data \| --delete-data] [-y]` | Uninstall an installed app only (catalog id/package, or raw package name in TTY/with `-y`); default keep data; leaves catalogs and state pins untouched. |
| `apkpm rollback APP` | Reinstall an APK from `backups/` (certificate must match the pin, installs with `-r -d`). Flag: `--to VERSIONCODE`. |
| `apkpm repo add NAME URL\|PATH` | Add or refresh an external catalog (`https://`, `file://` or a local path). `repo list` shows `builtin`, `local` (user) and configured repositories; `repo remove NAME` removes an external one (`builtin` and `local` cannot be removed). |
| `apkpm doctor` | PASS/FAIL checks: version, aapt2, device SDK/ABIs, `pm` queries, rish+dex, ghostlock/su/shizuku probes, selected backend, GitHub token/rate limit, catalog. Exit 1 on critical failures. |

`APP` is a catalog `id` or a package name. Statuses: `upgrade`, `current`, `unknown`, `not-installed`, `error`.

Global flags: `-v/--verbose`, `-q/--quiet` (suppresses progress and step lines; data tables and final summaries remain), `-y/--yes`, `--no-color`, `--version`, `--help`.

Exit codes: `0` success, `1` runtime failure, `2` usage error (clap).

Interactive confirmation: on a real TTY (stdin+stdout), mutating transactions ask `Proceed? [y/N]` (default No) unless `-y/--yes` is given; in non-TTY contexts (pipes, `run-as` scripts) no prompt is shown and the command proceeds. Exceptions: `apkpm add` may show a numbered asset menu for multiple candidates on a TTY (non-TTY without `--asset`/`-y` errors with a hint); `apkpm remove` asks `Also uninstall <pkg> from the device? [y/N]` (default No) only when uninstalling a local-catalog app without `--uninstall`/`-y`; when an uninstall proceeds, `remove`/`uninstall` ask the data-handling menu `Choose [1-2] [2]` unless `--keep-data`/`--delete-data`/`-y` is given (non-TTY defaults to keep); `apkpm uninstall` first asks `Proceed? [y/N]` on a TTY without `-y` and refuses raw non-catalog packages in non-TTY mode unless `-y` is given. `--dry-run` never prompts, never downloads, never takes the lock, and always prints plain text.

## Semantics

`upgrade`/`install` build a plan from the cached release data and show a transaction table (`App`, `Installed`, `Available`, `Size`, `Action`) with `Transaction summary: N upgrade, M install, K skip`.

**Before download**, statuses and the plan are preliminary and heuristic: `check`/`list`/`info` and the plan compare the installed versionName with the release version extracted from the tag. The APK's versionCode is not known until it is downloaded (true for GitHub and GitLab). Skip reasons say so explicitly, e.g. `versionName matches release; versionCode unknown until download (use --reinstall to reinstall)` or `installed versionName is newer than release; versionCode unknown until download (use --allow-downgrade)`. Dry-run labels upgrade/downgrade actions as `(preliminary, based on versionName; versionCode verified after download)` or `unknown version; will verify after download`. When all apps are `current`, `check`/`list` print `All match by versionName; versionCode is verified after download.`

**After download**, the downloaded APK's versionCode is authoritative:

- `versionCode > installed` → install (with backend `-r`).
- `versionCode == installed` → skip unless `--reinstall` (otherwise `Already current.`).
- `versionCode < installed` → refuse unless `--allow-downgrade` is given, then install with `-d`.

Because of this, a release with a higher versionName but lower versionCode is refused after download unless `--allow-downgrade` is passed; a release with an equal or lower versionName but higher versionCode installs with `--reinstall`/`--allow-downgrade`. To resolve a divergence explicitly, run `apkpm upgrade <id> --allow-downgrade` (or `--reinstall`): apkpm downloads the APK and decides by versionCode.

Before installing over an existing app, apkpm backs up the installed base APK and splits to `backups/<pkg>/<versionCode>/` with a `meta.json` (backup failures are reported as visible `✗ backup failed (continuing): ...` lines but do not abort the install). After the backend reports success, apkpm polls `pm list packages --show-versioncode` (up to 3 attempts, 0.5 s apart) and only records `state.json` if the installed versionCode matches the downloaded one. A failure on one app does not stop the remaining apps; the command exits 1 and prints `Failed: N` with reasons if anything failed, otherwise `Complete!`.

## Security model

- **Digest / size**: when a release asset carries `sha256:<64 hex>` (GitHub API), it must match the downloaded file (case-insensitive hex; a malformed `sha256:` value or a mismatch is a hard error). If no digest is provided, apkpm prints `size ... (no digest in release metadata)` and checks size only if the release reports one. GitLab assets have no size or digest; integrity relies on the pinned certificate, package/versionCode checks and Android's own signature verification at install time. Unknown digest algorithms produce a visible `✗ unsupported digest ...` warning and a size check when size is known.
- **Signature certificate**: full cryptographic signature verification is **not** performed by apkpm — Android's package manager verifies signatures during install. apkpm extracts the first signer certificate (APK Signing Block v3.1 → v3 → v2, fallback v1 `META-INF/*.RSA|DSA|EC` via a minimal PKCS#7 DER walk) and compares its SHA-256.
- **Pins**: the expected certificate is the catalog `cert_sha256` or `state.installed[pkg].cert_sha256` (both normalized). If the installed certificate differs from the download → `SIGNATURE_MISMATCH`; if the pin differs → `CERT_PIN_MISMATCH`. apkpm never uninstalls or replaces an app automatically on a mismatch. A fresh install without any pin records the certificate after success (TOFU); `remove` and `uninstall` intentionally do not touch state pins, so a later reinstall is still verified against them. Apps signed by F-Droid/Play cannot be updated from upstream-signed releases — Android will reject the install; reinstall manually or use a catalog matching your signer.
- **API requests with tokens** (`Authorization: Bearer` for GitHub, `PRIVATE-TOKEN` for GitLab) never follow redirects: curl runs without `-L` (plus `--proto-redir =https` as defense in depth), and any 3xx response (except 304) is an error naming only the status and target host. Tokens are passed via curl stdin config (`-K -`), never in argv, and are redacted from logs and error messages.
- **Downloads**: the starting URL must be `https` with the exact provider host (`github.com` or `gitlab_host`), no userinfo, default port only. Redirects (`-L --proto-redir =https --max-redirs 5`) are validated hop-by-hop from curl's header dump before the file is accepted; the allowlist is exact (no wildcards): GitHub `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`; GitLab only `gitlab_host`. Relative and protocol-relative `Location` values are resolved against the previous URL. Every redirect block is checked, including chains preceded by `1xx` informational blocks or proxy `200 Connection established` blocks; informational and proxy blocks neither end validation nor change the current URL. A disallowed hop removes the temporary file, aborts the progress UI and returns an error naming the host (never the full URL/query).
- **Repositories**: `apkpm repo add` accepts `https://` URLs, `file://` URLs or local paths (plain `http` is rejected), and repository names must be lowercase slugs `[a-z0-9][a-z0-9_-]*`. External catalogs are trusted as authored — they choose repositories, asset globs, version regexes and certificate pins.
- **Hostnames**: `gitlab_host` and `APKPM_GITLAB_HOST` are validated as bare DNS hostnames (no scheme, port, path, userinfo or whitespace); an invalid `APKPM_GITLAB_HOST` is a hard error before any network request. The only plain-http exception is a loopback API base for local tests (`APKPM_GITHUB_API`/`APKPM_GITLAB_API`).

## Catalog

**The built-in catalog ships empty.** `catalog/repositories.json` (JSON schema 1) is compiled into the binary and contains no apps, so apkpm starts clean: every user decides which apps to track. With no apps configured, `check`, `list` and `update` print a hint and exit 0 (`update` makes no network requests); `doctor` reports `builtin 0 apps, local 0 apps, 0 repositories, 0 apps total`.

Catalogs are resolved in order **builtin → local → external `repos`**: `local` is
`<data>/local-catalog.json` (schema 1, name `local catalog`, written by
`apkpm add` with mode 600 and atomic replacement; `apkpm remove` deletes its
entries while keeping the file with `apps: []`). External repositories added
with `apkpm repo add` come after it. Duplicate ids/packages from later sources
are ignored with a warning (the first, local or builtin entry wins).
`repo list` shows `local (user) N` when the local catalog exists; `local` is
reserved and `repo add local` is rejected. `repo remove local` refuses with a
pointer to `apkpm remove <app>` unless a legacy config entry named `local`
exists (then only that config entry and its cache are removed, and
`local-catalog.json` is untouched). Use `apkpm add` for one app at a time,
`apkpm remove` / `apkpm uninstall` for the reverse flow, and `apkpm repo add` /
`repo remove` for full external catalogs.

### Bring your own catalog

A catalog is a JSON document listing apps and where their release APKs come from. The same schema is used for external catalogs and the embedded one. `catalog/example.json` is a small external catalog you can add as-is; it tracks Shizuku from GitHub Releases and Aurora Store from GitLab Releases:

```sh
apkpm repo add example ./catalog/example.json          # local file
apkpm update                                           # fetch release metadata (GitHub + GitLab)
apkpm check                                            # installed vs available table
apkpm info aurora                                      # repository, assets, pin, backups, status
apkpm install shizuku                                  # or: apkpm upgrade / upgrade --dry-run
apkpm repo list                                        # builtin + configured repositories
apkpm repo remove example                              # remove an external repository
```

`apkpm repo add NAME SOURCE` accepts:

- a local file path (`./my-catalog.json`, `~/catalog.json`);
- a `file://` URL;
- an `https://` URL — fetched once and cached under `cache/repos/<name>.json`; plain `http://` is rejected.

`NAME` must be a lowercase slug `[a-z0-9][a-z0-9_-]*`; `builtin` and `local` are reserved and cannot be replaced or removed. Re-adding the same name updates its source. Removed repositories are also removed from `cache/repos/`.

Typical flow: `apkpm repo add NAME <file|https-url>` → `apkpm update` → `apkpm check` (or `list`) → `apkpm install APP` / `apkpm upgrade` (`--dry-run` first to inspect the plan). `upgrade` and `install` use the cached release data written by `update`.

Duplicate `id` or `package` entries from later repositories are ignored with a warning; the first one wins (builtin first, then config order).

### Catalog format (schema 1)

The checked-in [`catalog/example.json`](catalog/example.json):

```json
{
  "schema": 1,
  "name": "apkpm example catalog",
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
- `gitlab_host` (default `gitlab.com`, override in config or with `APKPM_GITLAB_HOST`) selects a self-hosted GitLab instance.

## Backends

Install/uninstall commands are generated as POSIX sh scripts and executed through the selected backend. Because `ghostlock-root` and `rish` always exit 0 and lose stderr, scripts merge `2>&1`, end with `printf '\n__APKPM_RC=%s\n' "$rc"`, and capture the exit code of each install phase (create/write/commit); success requires rc=0 **and** a line starting with `Success`, and a `Failure` line always wins. In root context `pm` is never used — scripts call `cmd package` directly.

- **`ghostlock`**: root helper launched through Shizuku's `rish` (uid 2000). The helper runs the staging script as root from the configurable `ghostlock_root` path, copying APKs into `/data/local/tmp/apkpm-stage-<token>` (handed to uid 2000 for cleanup); the install script then runs through `rish` (uid 2000) using `cmd package install -r --user 0 [-d]` or the `install-create`/`install-write`/`install-commit` session (Android 16 has no `install-multiple`). The helper itself is not shipped by apkpm; on devices without one use `su` or `shizuku`.
- **`su`**: generic root via `su -c '/system/bin/sh <script>'`, staging in `/data/local/tmp`; `cmd package` runs under `runcon u:r:shell:s0` when `runcon` is available, falling back to a direct call only if `runcon` is absent. Not verified on a live device in this release.
- **`shizuku`**: rish-only (uid 2000); APKs are staged under `$EXTERNAL_STORAGE/Android/data/com.termux/files/apkpm-stage-<token>/`, installed with `cmd package`, cleaned up by Termux. Not verified on a live device in this release.
- **`mock`**: test backend that mutates `<data>/mock_device.json` instead of touching a device.

Auto-detection (`backend: "auto"`): `ghostlock` (rish answers uid 2000 and `ghostlock-root -c 'id -u'` → 0) → `su` (`id -u` → 0 and a read-only `cmd package list packages` probe succeeds) → `shizuku` (rish → uid 2000). Override with `backend` in the config or `APKPM_BACKEND`. `apkpm doctor` runs the same probes; `su` is reported as FAIL if `id -u` works but `cmd package list packages` does not.

## Configuration & paths

Config: `$APKPM_CONFIG`, else `$XDG_CONFIG_HOME/apkpm/config.json`, else `~/.config/apkpm/config.json` (written with mode 600):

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

Data directory: `$APKPM_HOME`, else `$XDG_DATA_HOME/apkpm`, else `~/.local/share/apkpm/`:

- `local-catalog.json` — apps added with `apkpm add` (schema 1, mode 600);
- `available.json` — cached release data for catalog apps;
- `state.json` — certificate pins and install metadata (`state.installed[pkg]`);
- `cache/releases/<key>.json` — ETag + last release per repository (GitHub key `owner/repo` → `owner__repo.json`; GitLab key `gitlab:owner/repo` → `gitlab__owner__repo.json`, including cached `project_id`);
- `cache/repos/<name>.json` — cached https external catalogs; `cache/tmp/` — transient downloads;
- `backups/<pkg>/<versionCode>/` — `base.apk`, splits, `meta.json`;
- `run/` — transient backend scripts; `logs/apkpm.log` — log (tokens redacted);
- `lock` — `flock` file for mutating commands.

Environment: `GITHUB_TOKEN` / `GH_TOKEN`, `GITLAB_TOKEN`, `APKPM_HOME`, `APKPM_CONFIG`, `APKPM_BACKEND` (`auto|ghostlock|su|shizuku|mock`), `APKPM_AAPT2`, `APKPM_CURL`, `APKPM_GITHUB_API`, `APKPM_GITLAB_API`, `APKPM_GITLAB_HOST`, `APKPM_NO_BACKOFF` (`APKPM_BACKOFF=0` alias), `NO_COLOR`, `TERM=dumb`.

## UX

- **TTY**: ANSI colors (`✓` green, `✗` red, `!` yellow, bold/cyan headings, dim secondary), download progress bar updated in place (`[####----] 5.2 MB / 16.2 MB 34% 3.1 MB/s ETA 00:04`), spinner with elapsed time for `Installing`, width from `ioctl(TIOCGWINSZ)` (fallback 80), truncation by visible width.
- **Non-TTY** (pipes, logs, `run-as`): no ANSI, no `\r`; stable line-oriented output. Downloads print `Downloading <app> <tag> (<size>)` (no size suffix when unknown) and `Downloaded <size>`.
- **Plain output**: `--no-color`, non-empty `NO_COLOR`, `TERM=dumb` (no ANSI colors, no carriage returns).
- **`-q/--quiet`**: suppresses progress and step lines, but data tables and final summaries remain and may still be colored on a TTY; combine with `--no-color`/`NO_COLOR`/`TERM=dumb` for plain output.
- Progress, spinners and colors are never written to `logs/apkpm.log`.

## Testing / Development

```sh
cargo test --locked                         # 208 tests: 147 unit + 61 integration, hermetic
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

Tested on a real arm64 Android 16 (SDK 36) device with Termux and Shizuku/rish in v0.1.0: `doctor`, `update` (GitHub + GitLab with ETag/304), `check`/`list`/`info`, `upgrade --dry-run`, `install --reinstall` and `upgrade` (including backup and post-install verification), real downloads through the GitHub redirect chain, and TTY/plain output modes. Not verified live yet: `su` backend, Shizuku-only staging, multi-APK split sets and `.apks`/`.xapk` archives, `rollback`, interactive prompts, and the v0.2.0 `add` / local-catalog / `remove` / `uninstall` flows (covered by hermetic tests/fakes).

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
- `apkpm add` does not discover apps by package name or search GitHub/GitLab; give a repository (`owner/repo` or URL) or a direct release-asset URL. It adds one base APK (`splits: false`); split APK sets, `.apks`/`.xapk` archives and non-APK release assets still require a hand-written catalog entry.
- `apkpm add` in non-TTY mode with multiple candidate assets requires `--asset '<glob>'` or `-y` (top-ranked asset); interactive selection needs a real TTY.
- The generated catalog entry pins the signing certificate of the downloaded APK. If that differs from the installed app, `add` refuses unless `--force` is given, and later installs/upgrades fail with `SIGNATURE_MISMATCH` until the app is reinstalled with the new signer.
- `apkpm remove` only removes entries from the local catalog; apps from external repositories are managed through `apkpm repo remove <repo>`.
- Data handling (`--keep-data`/`--delete-data`, default keep) and interactive prompts require a TTY; scripts should pass the flags explicitly. A raw package name in `apkpm uninstall` (not present in any catalog) requires a TTY or `-y`.

## License

MIT — see [LICENSE](LICENSE).
