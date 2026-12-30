//! Install/uninstall backends: `ghostlock`, `su`, `shizuku` and the test-only
//! `mock` backend, plus POSIX-sh script generation.
//!
//! All scripts are run with `/system/bin/sh` (mksh). Because `ghostlock-root`
//! and `rish` always exit 0 and drop stderr, scripts redirect `2>&1` and end
//! with `printf '\n__APKM_RC=%s\n' "$rc"`. Package-manager success/failure is
//! determined from the command output (`Success` / `Failure [REASON]`), not
//! from exit codes alone.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::context::Ctx;
use crate::device;
use crate::proc::{self, CmdOutput, RunOpts};
use crate::ui::Ui;
use crate::util::{atomic_write_mode, is_executable, parse_rc_marker, random_hex, shell_quote};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Ghostlock,
    Su,
    Shizuku,
    Mock,
}

impl BackendKind {
    pub fn name(&self) -> &'static str {
        match self {
            BackendKind::Ghostlock => "ghostlock",
            BackendKind::Su => "su",
            BackendKind::Shizuku => "shizuku",
            BackendKind::Mock => "mock",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedBackend {
    pub kind: BackendKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PmResult {
    Success,
    Failure(String),
    Unknown(String),
}

impl PmResult {
    /// Short human detail for UI lines (`Success` / `Failure [reason]`).
    pub fn detail(&self) -> String {
        match self {
            PmResult::Success => "Success".to_string(),
            PmResult::Failure(reason) => format!("Failure [{}]", reason),
            PmResult::Unknown(text) => {
                let t = text.trim();
                if t.is_empty() {
                    "unknown result".to_string()
                } else {
                    t.lines().next().unwrap_or(t).chars().take(200).collect()
                }
            }
        }
    }
}

/// Parse `cmd package ...` output into Success / Failure(reason) / Unknown.
/// Failure takes precedence over Success (e.g. abandoned split sessions).
pub fn parse_pm_output(output: &str) -> PmResult {
    let mut failure: Option<String> = None;
    let mut success = false;
    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Failure") {
            let rest = rest.trim();
            let reason = if let Some(open) = rest.find('[') {
                if let Some(close) = rest.rfind(']') {
                    if close > open {
                        rest[open + 1..close].to_string()
                    } else {
                        rest.to_string()
                    }
                } else {
                    rest.to_string()
                }
            } else {
                rest.trim_start_matches(':').trim().to_string()
            };
            failure = Some(if reason.is_empty() {
                "unknown failure".to_string()
            } else {
                reason
            });
        } else if line.starts_with("Success") {
            success = true;
        } else if let Some(rest) = line.strip_prefix("Error:") {
            if failure.is_none() {
                failure = Some(rest.trim().to_string());
            }
        }
    }
    if let Some(f) = failure {
        PmResult::Failure(f)
    } else if success {
        PmResult::Success
    } else {
        PmResult::Unknown(output.trim().to_string())
    }
}

fn rc_desc(rc: Option<i32>) -> String {
    match rc {
        Some(c) => format!("script rc={}", c),
        None => "missing __APKM_RC marker".to_string(),
    }
}

/// Combine parsed package-manager output with the script's `__APKM_RC` marker.
///
/// `Success` is only accepted when `rc == Some(0)` and the output contains a
/// `Success` line. A `Failure` in the output always wins. A non-zero or missing
/// rc can never yield `Success`, even if the output text says `Success`.
pub fn pm_result_with_rc(clean: &str, rc: Option<i32>) -> PmResult {
    match (rc, parse_pm_output(clean)) {
        (Some(0), parsed) => parsed,
        (bad, PmResult::Failure(reason)) => {
            let _ = bad;
            PmResult::Failure(reason)
        }
        (bad, PmResult::Success) => {
            PmResult::Failure(format!("{} but output reported Success", rc_desc(bad)))
        }
        (bad, PmResult::Unknown(text)) => {
            let why = rc_desc(bad);
            if text.is_empty() {
                PmResult::Unknown(why)
            } else {
                PmResult::Unknown(format!("{}: {}", why, text))
            }
        }
    }
}

/// Strip the `__APKM_RC` marker from combined backend output and apply
/// [`pm_result_with_rc`].
pub fn pm_result_from_script(combined: &str) -> PmResult {
    let (clean, rc) = parse_rc_marker(combined);
    pm_result_with_rc(&clean, rc)
}

fn combine_output(out: &CmdOutput) -> String {
    let mut s = out.stdout_lossy();
    if !out.stderr.is_empty() {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&out.stderr_lossy());
    }
    s
}

fn excerpt_text(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        let cut: String = t.chars().take(max).collect();
        format!("{}…", cut)
    }
}

// ---- rish helpers ------------------------------------------------------

pub fn rish_argv(ctx: &Ctx, script: &str) -> Result<Vec<String>> {
    let rish = ctx.rish_path();
    if !is_executable(&rish) {
        bail!("rish not found or not executable at {}", rish.display());
    }
    Ok(vec![
        rish.to_string_lossy().into_owned(),
        "-c".to_string(),
        script.to_string(),
    ])
}

pub fn rish_opts(ctx: &Ctx) -> RunOpts {
    let mut opts = RunOpts::new().env("RISH_APPLICATION_ID", "com.termux");
    if ctx.env.home.is_dir() {
        opts = opts.cwd(ctx.env.home.clone());
    }
    opts
}

fn clip_reason(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn first_output_line(ctx: &Ctx, text: &str) -> Option<String> {
    let clean = ctx.redact(text);
    let line = clean.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(clip_reason(line, 120))
}

/// Result of probing `rish -c 'id -u'`, including a short redacted reason.
#[derive(Debug, Clone)]
pub struct RishProbe {
    pub path: PathBuf,
    pub uid: Option<u32>,
    pub not_found: bool,
    /// Short redacted failure detail (timeout/output/spawn error).
    pub detail: Option<String>,
}

impl RishProbe {
    pub fn ok(&self) -> bool {
        self.uid == Some(2000)
    }

    /// Detail used by `apkm doctor` for the `rish:` line.
    pub fn doctor_detail(&self) -> String {
        if self.not_found {
            format!("not found at {}", self.path.display())
        } else if self.ok() {
            format!("{} (uid 2000)", self.path.display())
        } else if let Some(detail) = &self.detail {
            format!(
                "{} did not answer as uid 2000: {}",
                self.path.display(),
                detail
            )
        } else if let Some(uid) = self.uid {
            format!(
                "{} answered uid {} (did not answer as uid 2000)",
                self.path.display(),
                uid
            )
        } else {
            format!("{} did not answer as uid 2000", self.path.display())
        }
    }

    /// Detail used in backend diagnostics (`shizuku: ...`).
    pub fn resolve_detail(&self) -> String {
        if self.not_found {
            format!("rish {} not found", self.path.display())
        } else if self.ok() {
            format!("rish {} runs as uid 2000", self.path.display())
        } else {
            format!("rish {}", self.doctor_detail())
        }
    }
}

/// Probe `rish -c 'id -u'` and keep the failure reason.
pub fn probe_rish_detailed(ctx: &Ctx) -> RishProbe {
    let path = ctx.rish_path();
    if !path.exists() {
        return RishProbe {
            path,
            uid: None,
            not_found: true,
            detail: None,
        };
    }
    let argv = match rish_argv(ctx, "id -u") {
        Ok(a) => a,
        Err(e) => {
            return RishProbe {
                path,
                uid: None,
                not_found: false,
                detail: Some(clip_reason(&ctx.redact(&format!("{:#}", e)), 120)),
            }
        }
    };
    let out = match proc::run_simple(&argv, &rish_opts(ctx).timeout(Duration::from_secs(20))) {
        Ok(o) => o,
        Err(e) => {
            return RishProbe {
                path,
                uid: None,
                not_found: false,
                detail: Some(clip_reason(&ctx.redact(&format!("{:#}", e)), 120)),
            }
        }
    };
    let text = combine_output(&out);
    let clean = ctx.redact(&text);
    let uid = if out.timed_out {
        None
    } else {
        // rish (ShizukuShellLoader) prints remote stdout/stderr on its own stderr.
        // Search the redacted text so a configured token can never leak via uid.
        clean.lines().find_map(|l| l.trim().parse::<u32>().ok())
    };
    let detail = if uid.is_some() {
        None
    } else if out.timed_out {
        Some(match first_output_line(ctx, &clean) {
            Some(line) => clip_reason(&format!("timed out: {}", line), 120),
            None => "timed out".to_string(),
        })
    } else {
        Some(match first_output_line(ctx, &clean) {
            Some(line) => line,
            None => format!("no uid in output (exit code {:?})", out.code),
        })
    };
    RishProbe {
        path,
        uid,
        not_found: false,
        detail,
    }
}

/// Probe `rish -c 'id -u'`; returns the remote uid on success.
pub fn probe_rish(ctx: &Ctx) -> Option<u32> {
    probe_rish_detailed(ctx).uid
}

/// Ghostlock shell command run through `rish -c`: `<ghostlock_root> -c '<inner>'`.
pub fn ghostlock_rish_command(ghostlock_root: &str, script_path: &Path) -> String {
    let inner = format!(
        "runcon u:r:shell:s0 /system/bin/sh {}",
        shell_quote(&script_path.to_string_lossy())
    );
    format!("{} -c {}", shell_quote(ghostlock_root), shell_quote(&inner))
}

/// Probe ghostlock (needs working rish): runs `ghostlock-root -c 'id -u'` and
/// expects uid 0.
pub fn probe_ghostlock(ctx: &Ctx) -> bool {
    let root = ctx.ghostlock_root();
    let cmd = format!("{} -c {}", shell_quote(&root), shell_quote("id -u"));
    let Ok(argv) = rish_argv(ctx, &cmd) else {
        return false;
    };
    let out = match proc::run_simple(&argv, &rish_opts(ctx).timeout(Duration::from_secs(25))) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if out.timed_out {
        return false;
    }
    combine_output(&out).lines().any(|l| l.trim() == "0")
}

/// Probe generic root `su -c "/system/bin/sh -c 'id -u'"`.
pub fn probe_su(_ctx: &Ctx) -> bool {
    let argv = vec![
        "su".to_string(),
        "-c".to_string(),
        "/system/bin/sh -c 'id -u'".to_string(),
    ];
    let out = match proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(15))) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if out.timed_out {
        return false;
    }
    combine_output(&out).lines().any(|l| l.trim() == "0")
}

/// Probe `su` root access *and* a read-only `cmd package list packages` using
/// the same runcon-aware mechanism as the su install scripts.
pub fn probe_su_pm(_ctx: &Ctx) -> bool {
    let script = format!(
        "{}\nOUT=$(pkgcmd list packages 2>&1)\nRC=$?\nprintf '%s\\n' \"$OUT\"\nprintf '\\n__APKM_RC=%s\\n' \"$RC\"\n",
        su_pkgcmd_prologue()
    );
    let argv = vec![
        "su".to_string(),
        "-c".to_string(),
        format!("/system/bin/sh -c {}", shell_quote(&script)),
    ];
    let out = match proc::run_simple(&argv, &RunOpts::new().timeout(Duration::from_secs(20))) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if out.timed_out {
        return false;
    }
    let combined = combine_output(&out);
    let (clean, rc) = parse_rc_marker(&combined);
    rc == Some(0)
        && clean
            .lines()
            .any(|l| l.trim_start().starts_with("package:"))
}

/// Collected probe results for the install backends, shared by auto-detection
/// diagnostics and `apkm doctor`.
#[derive(Debug, Clone)]
pub struct BackendDiagnostics {
    pub rish: RishProbe,
    pub ghostlock_ok: bool,
    pub su_root: bool,
    pub su_pm: bool,
}

impl BackendDiagnostics {
    pub fn new(rish: RishProbe, ghostlock_ok: bool, su_root: bool, su_pm: bool) -> Self {
        BackendDiagnostics {
            rish,
            ghostlock_ok,
            su_root,
            su_pm,
        }
    }

    pub fn rish_ok(&self) -> bool {
        self.rish.ok()
    }

    pub fn su_ok(&self) -> bool {
        self.su_root && self.su_pm
    }

    pub fn ghostlock_status(&self, ghostlock_root: &str) -> String {
        if !self.rish.ok() {
            "skipped (rish unavailable)".to_string()
        } else if self.ghostlock_ok {
            format!("root shell via {} works", ghostlock_root)
        } else {
            format!(
                "probe failed ({} -c 'id -u' did not return uid 0)",
                ghostlock_root
            )
        }
    }

    pub fn su_status(&self) -> String {
        if !self.su_root {
            "su not available or not root".to_string()
        } else if !self.su_pm {
            "root shell via su works but `cmd package list packages` failed".to_string()
        } else {
            "root shell via su works (cmd package list packages ok)".to_string()
        }
    }

    pub fn shizuku_status(&self) -> String {
        if self.rish.ok() {
            "rish runs as uid 2000".to_string()
        } else {
            format!("shizuku (rish) unavailable: {}", self.rish.doctor_detail())
        }
    }

    /// Auto-detection order: ghostlock, then su, then shizuku.
    pub fn auto_kind(&self) -> Option<BackendKind> {
        if self.rish.ok() && self.ghostlock_ok {
            Some(BackendKind::Ghostlock)
        } else if self.su_ok() {
            Some(BackendKind::Su)
        } else if self.rish.ok() {
            Some(BackendKind::Shizuku)
        } else {
            None
        }
    }

    pub fn failure_message(&self, ghostlock_root: &str) -> String {
        format!(
            "no working install backend found (tried ghostlock, su, shizuku)\n  \
             ghostlock: {}\n  su: {}\n  shizuku: {}\n  \
             hint: the backend is how apkm runs `cmd package install`: Shizuku/rish \
             (Shizuku app running and Termux authorized), a root helper (`ghostlock_root`), \
             or `su` — or configure `backend` in config.json / set `APKM_BACKEND`. Run \
             `apkm doctor` for details. If you uninstalled or reinstalled Shizuku, start \
             it again (or reinstall it via adb/root) so rish works.",
            self.ghostlock_status(ghostlock_root),
            self.su_status(),
            self.rish.resolve_detail(),
        )
    }
}

/// Resolve the backend: explicit config/env override or auto-detection
/// (ghostlock -> su -> shizuku).
pub fn resolve(ctx: &Ctx) -> Result<ResolvedBackend> {
    let setting = ctx.backend_setting();
    let kind = match setting.as_str() {
        "mock" => BackendKind::Mock,
        "ghostlock" => BackendKind::Ghostlock,
        "su" => BackendKind::Su,
        "shizuku" => BackendKind::Shizuku,
        "auto" => {
            let rish = probe_rish_detailed(ctx);
            let ghostlock_ok = if rish.ok() {
                probe_ghostlock(ctx)
            } else {
                false
            };
            let (su_root, su_pm) = if rish.ok() && ghostlock_ok {
                (false, false)
            } else {
                let root = probe_su(ctx);
                let pm = if root { probe_su_pm(ctx) } else { false };
                (root, pm)
            };
            let diag = BackendDiagnostics::new(rish, ghostlock_ok, su_root, su_pm);
            match diag.auto_kind() {
                Some(kind) => kind,
                None => bail!("{}", diag.failure_message(&ctx.ghostlock_root())),
            }
        }
        other => bail!("invalid backend '{}'", other),
    };
    Ok(ResolvedBackend { kind })
}

// ---- script generation -------------------------------------------------

#[derive(Debug, Clone)]
pub struct StageFile {
    pub src: PathBuf,
    pub name: String,
}

fn safe_stage_name(name: &str) -> bool {
    name.len() <= 120
        && name.ends_with(".apk")
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// Assign safe staging file names: base APK first (`base.apk`), splits keep
/// their sanitized basename (or `split-<i>.apk`).
pub fn staged_names_for(files: &[PathBuf]) -> Vec<StageFile> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let orig = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let candidate = if i == 0 {
            "base.apk".to_string()
        } else if safe_stage_name(&orig) {
            orig.clone()
        } else {
            format!("split-{}.apk", i)
        };
        let mut name = candidate.clone();
        let mut k = 1usize;
        while !used.insert(name.clone()) {
            name = format!("{}-{}.apk", candidate.trim_end_matches(".apk"), k);
            k += 1;
        }
        out.push(StageFile {
            src: f.clone(),
            name,
        });
    }
    out
}

/// Root staging script for the ghostlock backend. Copies files from Termux
/// paths into `/data/local/tmp/apkm-stage-<token>` and hands the staging dir
/// to uid 2000 (shell) so the Shizuku-side install script can read and clean
/// it up.
pub fn build_ghostlock_stage_script(stage_dir: &str, files: &[StageFile]) -> String {
    let mut s = String::new();
    s.push_str("#!/system/bin/sh\n# generated by apkm (ghostlock staging)\n");
    s.push_str(&format!("STAGE={}\n", shell_quote(stage_dir)));
    s.push_str("mkdir -p \"$STAGE\" || { echo 'apkm: cannot create staging directory'; printf '\\n__APKM_RC=1\\n'; exit 0; }\n");
    s.push_str("chown 2000:2000 \"$STAGE\" 2>/dev/null || true\n");
    s.push_str("chmod 700 \"$STAGE\" 2>/dev/null || true\n");
    for f in files {
        let src = shell_quote(&f.src.to_string_lossy());
        s.push_str(&format!(
            "cp {} \"$STAGE/{}\" || {{ echo 'apkm: failed to stage {}'; printf '\\n__APKM_RC=1\\n'; exit 0; }}\n",
            src, f.name, f.name
        ));
        s.push_str(&format!("chmod 644 \"$STAGE/{}\" || true\n", f.name));
    }
    s.push_str(&format!("echo 'STAGED {}'\n", files.len()));
    s.push_str("printf '\\n__APKM_RC=0\\n'\n");
    s.push_str("exit 0\n");
    s
}

/// Prologue for `su` scripts: package-manager commands must run in the shell
/// SELinux domain. Falls back to a direct `cmd package` call only when
/// `runcon` is absent.
fn su_pkgcmd_prologue() -> &'static str {
    "if command -v runcon >/dev/null 2>&1 || [ -x /system/bin/runcon ]; then\n  pkgcmd() { runcon u:r:shell:s0 /system/bin/sh -c 'cmd package \"$@\"' apkm \"$@\"; }\nelse\n  pkgcmd() { cmd package \"$@\"; }\nfi\n"
}

/// Package-manager commands shared by install scripts. Never uses `pm`.
/// `pkgcmd` is either `cmd package` (rish scripts) or the runcon-aware shell
/// function defined by [`su_pkgcmd_prologue`] (su scripts).
///
/// Every phase captures its own exit code right after the command; a phase
/// fails when its rc is non-zero or when its output has no line starting with
/// `Success` (line start, not a substring). `__APKM_INSTALL_RC` is never set
/// to 0 unconditionally and `abandon` can never produce a final rc of 0.
fn install_commands(stage_dir: &str, files: &[StageFile], downgrade: bool, pkgcmd: &str) -> String {
    let d = if downgrade { " -d" } else { "" };
    let mut s = String::new();
    s.push_str(&format!("STAGE={}\n", shell_quote(stage_dir)));
    if files.len() == 1 {
        s.push_str(&format!(
            "{} install -r --user 0{} \"$STAGE/{}\" 2>&1\n",
            pkgcmd, d, files[0].name
        ));
        s.push_str("__APKM_INSTALL_RC=$?\n");
    } else {
        s.push_str(&format!(
            "OUT=$({} install-create -r --user 0{} 2>&1)\n",
            pkgcmd, d
        ));
        s.push_str("CREATE_RC=$?\n");
        s.push_str("printf '%s\\n' \"$OUT\"\n");
        s.push_str("SID=$(printf '%s\\n' \"$OUT\" | sed -n 's/.*\\[\\([0-9][0-9]*\\)\\].*/\\1/p' | tail -n 1)\n");
        s.push_str("if [ \"$CREATE_RC\" != 0 ] || [ -z \"$SID\" ] || ! printf '%s\\n' \"$OUT\" | grep -q '^Success'; then\n");
        s.push_str("  echo 'apkm: install-create failed'\n");
        s.push_str("  __APKM_INSTALL_RC=1\n");
        s.push_str("else\n");
        s.push_str("  __APKM_INSTALL_RC=0\n");
        for f in files {
            s.push_str("  if [ \"$__APKM_INSTALL_RC\" = 0 ]; then\n");
            s.push_str(&format!("    F=\"$STAGE/{}\"\n", f.name));
            s.push_str("    SZ=$(wc -c < \"$F\" | tr -d ' ')\n");
            s.push_str(&format!(
                "    O=$({} install-write -S \"$SZ\" \"$SID\" \"{}\" \"$F\" 2>&1)\n",
                pkgcmd, f.name
            ));
            s.push_str("    WRITE_RC=$?\n");
            s.push_str("    printf '%s\\n' \"$O\"\n");
            s.push_str("    if [ \"$WRITE_RC\" != 0 ] || ! printf '%s\\n' \"$O\" | grep -q '^Success'; then\n");
            s.push_str("      __APKM_INSTALL_RC=1\n");
            s.push_str("    fi\n");
            s.push_str("  fi\n");
        }
        s.push_str("  if [ \"$__APKM_INSTALL_RC\" = 0 ]; then\n");
        s.push_str(&format!(
            "    O=$({} install-commit \"$SID\" 2>&1)\n",
            pkgcmd
        ));
        s.push_str("    COMMIT_RC=$?\n");
        s.push_str("    printf '%s\\n' \"$O\"\n");
        s.push_str("    if [ \"$COMMIT_RC\" != 0 ] || ! printf '%s\\n' \"$O\" | grep -q '^Success'; then\n");
        s.push_str("      __APKM_INSTALL_RC=1\n");
        s.push_str("    fi\n");
        s.push_str("  fi\n");
        s.push_str("  if [ \"$__APKM_INSTALL_RC\" != 0 ]; then\n");
        s.push_str(&format!(
            "    O=$({} install-abandon \"$SID\" 2>&1)\n",
            pkgcmd
        ));
        s.push_str("    printf '%s\\n' \"$O\"\n");
        s.push_str("    __APKM_INSTALL_RC=1\n");
        s.push_str("  fi\n");
        s.push_str("fi\n");
    }
    s
}

/// Install script executed via `rish -c` (uid 2000) for ghostlock/shizuku.
pub fn build_install_script(stage_dir: &str, files: &[StageFile], downgrade: bool) -> String {
    let mut s = String::from("# generated by apkm (install)\n");
    s.push_str(&install_commands(
        stage_dir,
        files,
        downgrade,
        "cmd package",
    ));
    s.push_str("printf '\\n__APKM_RC=%s\\n' \"$__APKM_INSTALL_RC\"\n");
    s
}

/// Single root script for the (unverified) `su` backend: stage, install, clean.
/// `cmd package` runs through `runcon u:r:shell:s0` when runcon is available.
pub fn build_su_script(stage_dir: &str, files: &[StageFile], downgrade: bool) -> String {
    let mut s = String::from("#!/system/bin/sh\n# generated by apkm (su backend)\n");
    s.push_str(su_pkgcmd_prologue());
    s.push_str(&format!("STAGE={}\n", shell_quote(stage_dir)));
    s.push_str("mkdir -p \"$STAGE\" || { echo 'apkm: cannot create staging directory'; printf '\\n__APKM_RC=1\\n'; exit 0; }\n");
    for f in files {
        let src = shell_quote(&f.src.to_string_lossy());
        s.push_str(&format!(
            "cp {} \"$STAGE/{}\" || {{ echo 'apkm: failed to stage {}'; printf '\\n__APKM_RC=1\\n'; exit 0; }}\n",
            src, f.name, f.name
        ));
        s.push_str(&format!("chmod 644 \"$STAGE/{}\" || true\n", f.name));
    }
    s.push_str(&install_commands(stage_dir, files, downgrade, "pkgcmd"));
    s.push_str("__APKM_RESULT_RC=$__APKM_INSTALL_RC\n");
    s.push_str("rm -rf \"$STAGE\" 2>/dev/null || true\n");
    s.push_str("printf '\\n__APKM_RC=%s\\n' \"$__APKM_RESULT_RC\"\n");
    s.push_str("exit 0\n");
    s
}

pub fn build_cleanup_script(stage_dir: &str) -> String {
    format!(
        "rm -rf {} 2>&1\nprintf '\\n__APKM_RC=%s\\n' \"$?\"\n",
        shell_quote(stage_dir)
    )
}

/// Uninstall script for rish-based backends (uid 2000, no runcon wrapper).
pub fn build_uninstall_script(pkg: &str, keep_data: bool) -> String {
    let k = if keep_data { " -k" } else { "" };
    format!(
        "cmd package uninstall --user 0{} {} 2>&1\nprintf '\\n__APKM_RC=%s\\n' \"$?\"\n",
        k,
        shell_quote(pkg)
    )
}

/// Uninstall script for the `su` backend (runcon-aware, captures its own rc).
pub fn build_su_uninstall_script(pkg: &str, keep_data: bool) -> String {
    let k = if keep_data { " -k" } else { "" };
    let mut s = String::from("#!/system/bin/sh\n# generated by apkm (su uninstall)\n");
    s.push_str(su_pkgcmd_prologue());
    s.push_str(&format!(
        "pkgcmd uninstall --user 0{} {} 2>&1\n",
        k,
        shell_quote(pkg)
    ));
    s.push_str("__APKM_UNINSTALL_RC=$?\n");
    s.push_str("printf '\\n__APKM_RC=%s\\n' \"$__APKM_UNINSTALL_RC\"\n");
    s.push_str("exit 0\n");
    s
}

// ---- install / uninstall execution ------------------------------------

pub struct InstallParams<'a> {
    pub package: &'a str,
    pub version_code: i64,
    pub version_name: Option<&'a str>,
    pub cert_sha256: &'a str,
    /// Files in installation order (base first).
    pub files: &'a [PathBuf],
    pub staged: &'a [StageFile],
    pub downgrade: bool,
}

fn cleanup_stage(ctx: &Ctx, stage_dir: &str) -> Result<()> {
    let script = build_cleanup_script(stage_dir);
    let argv = rish_argv(ctx, &script)?;
    let out = proc::run_simple(&argv, &rish_opts(ctx).timeout(Duration::from_secs(30)))?;
    let combined = combine_output(&out);
    let (clean, rc) = parse_rc_marker(&combined);
    if rc != Some(0) {
        bail!("staging cleanup failed: {}", excerpt_text(&clean, 200));
    }
    Ok(())
}

fn run_rish_install(ctx: &Ctx, ui: &mut Ui, script: &str, stage_dir: &str) -> Result<PmResult> {
    let argv = rish_argv(ctx, script)?;
    let opts = rish_opts(ctx).timeout(Duration::from_secs(300)).spin(true);
    let res = proc::run(&argv, &opts, Some(ui));
    let cleaned = cleanup_stage(ctx, stage_dir);
    if let Err(e) = &cleaned {
        ctx.log(&format!("warning: staging cleanup failed: {:#}", e));
    }
    let out = res?;
    let combined = combine_output(&out);
    Ok(pm_result_from_script(&combined))
}

fn ghostlock_install(ctx: &Ctx, ui: &mut Ui, p: &InstallParams) -> Result<PmResult> {
    let token = random_hex(8);
    let stage_dir = format!("/data/local/tmp/apkm-stage-{}", token);
    let script_path = ctx.env.run_dir().join(format!("{}.sh", random_hex(8)));
    let stage_script = build_ghostlock_stage_script(&stage_dir, p.staged);
    atomic_write_mode(&script_path, stage_script.as_bytes(), Some(0o700))
        .with_context(|| format!("write staging script {}", script_path.display()))?;
    let root_cmd = ghostlock_rish_command(&ctx.ghostlock_root(), &script_path);
    let argv = rish_argv(ctx, &root_cmd);
    let argv = match argv {
        Ok(a) => a,
        Err(e) => {
            let _ = fs::remove_file(&script_path);
            return Err(e);
        }
    };
    let opts = rish_opts(ctx).timeout(Duration::from_secs(60)).spin(true);
    let stage_res = proc::run(&argv, &opts, Some(ui));
    let _ = fs::remove_file(&script_path);
    let stage_out = match stage_res {
        Ok(o) => o,
        Err(e) => {
            let _ = cleanup_stage(ctx, &stage_dir);
            return Err(e);
        }
    };
    let combined = combine_output(&stage_out);
    let (clean, rc) = parse_rc_marker(&combined);
    if rc != Some(0) || !clean.lines().any(|l| l.trim().starts_with("STAGED")) {
        let _ = cleanup_stage(ctx, &stage_dir);
        bail!(
            "ghostlock staging failed: {}",
            ctx.redact(&excerpt_text(&clean, 300))
        );
    }
    let install_script = build_install_script(&stage_dir, p.staged, p.downgrade);
    run_rish_install(ctx, ui, &install_script, &stage_dir)
}

fn shizuku_install(ctx: &Ctx, ui: &mut Ui, p: &InstallParams) -> Result<PmResult> {
    let token = random_hex(8);
    let ext = ctx
        .env
        .external_storage
        .clone()
        .unwrap_or_else(|| "/storage/emulated/0".to_string());
    let stage_dir = format!(
        "{}/Android/data/com.termux/files/apkm-stage-{}",
        ext.trim_end_matches('/'),
        token
    );
    let stage_path = Path::new(&stage_dir);
    fs::create_dir_all(stage_path)
        .with_context(|| format!("create external staging dir {}", stage_dir))?;
    let stage_result = (|| -> Result<()> {
        for (src, st) in p.files.iter().zip(p.staged.iter()) {
            let dst = stage_path.join(&st.name);
            fs::copy(src, &dst)
                .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o644));
        }
        Ok(())
    })();
    if let Err(e) = stage_result {
        let _ = fs::remove_dir_all(stage_path);
        return Err(e);
    }
    let install_script = build_install_script(&stage_dir, p.staged, p.downgrade);
    let argv = rish_argv(ctx, &install_script)?;
    let opts = rish_opts(ctx).timeout(Duration::from_secs(300)).spin(true);
    let res = proc::run(&argv, &opts, Some(ui));
    let _ = fs::remove_dir_all(stage_path);
    let out = res?;
    let combined = combine_output(&out);
    Ok(pm_result_from_script(&combined))
}

fn su_install(ctx: &Ctx, ui: &mut Ui, p: &InstallParams) -> Result<PmResult> {
    let token = random_hex(8);
    let stage_dir = format!("/data/local/tmp/apkm-stage-{}", token);
    let script = build_su_script(&stage_dir, p.staged, p.downgrade);
    let script_path = ctx.env.run_dir().join(format!("{}.sh", random_hex(8)));
    atomic_write_mode(&script_path, script.as_bytes(), Some(0o700))
        .with_context(|| format!("write su script {}", script_path.display()))?;
    let su_cmd = format!(
        "/system/bin/sh {}",
        shell_quote(&script_path.to_string_lossy())
    );
    let argv = vec!["su".to_string(), "-c".to_string(), su_cmd];
    let opts = RunOpts::new().timeout(Duration::from_secs(300)).spin(true);
    let res = proc::run(&argv, &opts, Some(ui));
    let _ = fs::remove_file(&script_path);
    let out = res?;
    let combined = combine_output(&out);
    Ok(pm_result_from_script(&combined))
}

/// Install APKs through the selected backend. Caller wraps this in
/// `ui.step_start("Installing")` / `ui.step_finish(...)`.
pub fn install(
    ctx: &Ctx,
    backend: &ResolvedBackend,
    ui: &mut Ui,
    p: &InstallParams,
) -> Result<PmResult> {
    match backend.kind {
        BackendKind::Mock => {
            if p.files.len() != p.staged.len() {
                bail!("internal error: staged files mismatch");
            }
            device::mock_install(
                ctx,
                p.package,
                p.version_code,
                p.version_name.map(|s| s.to_string()),
                p.cert_sha256.to_string(),
                p.files,
            )?;
            // Test seam: make the simulated device report a different installed
            // versionCode to exercise the post-install verification gate.
            if let Some(v) = std::env::var("APKM_MOCK_REPORTED_VC")
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
            {
                device::mock_override_version(ctx, p.package, v)?;
            }
            Ok(PmResult::Success)
        }
        BackendKind::Ghostlock => ghostlock_install(ctx, ui, p),
        BackendKind::Su => su_install(ctx, ui, p),
        BackendKind::Shizuku => shizuku_install(ctx, ui, p),
    }
}

fn run_su_script(ctx: &Ctx, ui: &mut Ui, script: &str, timeout_secs: u64) -> Result<PmResult> {
    let script_path = ctx.env.run_dir().join(format!("{}.sh", random_hex(8)));
    atomic_write_mode(&script_path, script.as_bytes(), Some(0o700))
        .with_context(|| format!("write su script {}", script_path.display()))?;
    let su_cmd = format!(
        "/system/bin/sh {}",
        shell_quote(&script_path.to_string_lossy())
    );
    let argv = vec!["su".to_string(), "-c".to_string(), su_cmd];
    let opts = RunOpts::new()
        .timeout(Duration::from_secs(timeout_secs))
        .spin(true);
    let res = proc::run(&argv, &opts, Some(ui));
    let _ = fs::remove_file(&script_path);
    let out = res?;
    let combined = combine_output(&out);
    Ok(pm_result_from_script(&combined))
}

/// Uninstall a package through the selected backend.
pub fn uninstall(
    ctx: &Ctx,
    backend: &ResolvedBackend,
    ui: &mut Ui,
    pkg: &str,
    keep_data: bool,
) -> Result<PmResult> {
    match backend.kind {
        BackendKind::Mock => {
            device::mock_uninstall(ctx, pkg)?;
            Ok(PmResult::Success)
        }
        BackendKind::Ghostlock | BackendKind::Shizuku => {
            let script = build_uninstall_script(pkg, keep_data);
            let argv = rish_argv(ctx, &script)?;
            let opts = rish_opts(ctx).timeout(Duration::from_secs(120)).spin(true);
            let out = proc::run(&argv, &opts, Some(ui))?;
            let combined = combine_output(&out);
            Ok(pm_result_from_script(&combined))
        }
        BackendKind::Su => {
            let script = build_su_uninstall_script(pkg, keep_data);
            run_su_script(ctx, ui, &script, 120)
        }
    }
}

/// Remove staging directories/scripts left behind (used by tests and cleanup).
pub fn cleanup_generated_scripts(ctx: &Ctx) {
    if let Ok(rd) = fs::read_dir(ctx.env.run_dir()) {
        for e in rd.flatten() {
            if e.path().extension().map(|x| x == "sh").unwrap_or(false) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// Removes a ghostlock/shizuku staging dir via rish (exposed for tests/doctor).
#[allow(dead_code)]
pub fn cleanup_stage_for(ctx: &Ctx, stage_dir: &str) -> Result<()> {
    cleanup_stage(ctx, stage_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage_files(pairs: &[(&str, &str)]) -> Vec<StageFile> {
        pairs
            .iter()
            .map(|(n, src)| StageFile {
                src: PathBuf::from(src),
                name: n.to_string(),
            })
            .collect()
    }

    #[test]
    fn parse_success_cases() {
        assert_eq!(parse_pm_output("Success\n"), PmResult::Success);
        assert_eq!(
            parse_pm_output("Performing Streamed Install\nSuccess\n"),
            PmResult::Success
        );
        assert_eq!(
            parse_pm_output("Success: created install session [123456]\nSuccess\n"),
            PmResult::Success
        );
    }

    #[test]
    fn parse_failure_cases() {
        let r = parse_pm_output(
            "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: signatures do not match]\n",
        );
        match r {
            PmResult::Failure(reason) => {
                assert!(
                    reason.starts_with("INSTALL_FAILED_UPDATE_INCOMPATIBLE"),
                    "{reason}"
                )
            }
            other => panic!("expected failure, got {other:?}"),
        }
        // Failure wins over an earlier Success (e.g. abandon after failed write).
        let r = parse_pm_output(
            "Success: created install session [1]\nFailure [INSTALL_FAILED_INVALID_APK]\nSuccess\n",
        );
        assert_eq!(
            r,
            PmResult::Failure("INSTALL_FAILED_INVALID_APK".to_string())
        );
        let r = parse_pm_output("Failure: version downgrade\n");
        assert_eq!(r, PmResult::Failure("version downgrade".to_string()));
        let r = parse_pm_output("Error: Unable to open file: /x\n");
        match r {
            PmResult::Failure(m) => assert!(m.contains("Unable to open file")),
            other => panic!("expected failure, got {other:?}"),
        }
        let r = parse_pm_output("something weird\n");
        assert!(matches!(r, PmResult::Unknown(_)));
        assert!(matches!(parse_pm_output(""), PmResult::Unknown(_)));
    }

    #[test]
    fn detail_formatting() {
        assert_eq!(PmResult::Success.detail(), "Success");
        assert_eq!(
            PmResult::Failure("INSTALL_FAILED_X".into()).detail(),
            "Failure [INSTALL_FAILED_X]"
        );
    }

    #[test]
    fn staged_names_sanitize_injection_and_keep_split_names() {
        let files = vec![
            PathBuf::from("/tmp/dl/base.apk"),
            PathBuf::from("/tmp/dl/split_config.arm64_v8a.apk"),
            PathBuf::from("/tmp/dl/evil; rm -rf /.apk"),
            PathBuf::from("/tmp/dl/split_config.arm64_v8a.apk"),
        ];
        let staged = staged_names_for(&files);
        assert_eq!(staged[0].name, "base.apk");
        assert_eq!(staged[1].name, "split_config.arm64_v8a.apk");
        assert_eq!(staged[2].name, "split-2.apk");
        assert_eq!(staged[3].name, "split_config.arm64_v8a-1.apk");
        for s in &staged {
            assert!(safe_stage_name(&s.name), "unsafe name {}", s.name);
        }
        // `..` and leading dots are rejected.
        assert!(!safe_stage_name("..apk"));
        assert!(!safe_stage_name(".hidden.apk"));
        assert!(!safe_stage_name("a b.apk"));
        assert!(!safe_stage_name("noext"));
        assert!(!safe_stage_name("x.apk;id"));
    }

    #[test]
    fn ghostlock_command_quotes_paths() {
        let cmd = ghostlock_rish_command(
            "/data/local/tmp/ghostlock-root",
            Path::new("/data/data/com.termux/files/home/a b's.sh"),
        );
        assert!(cmd.starts_with("'/data/local/tmp/ghostlock-root' -c "));
        // Layer 1: what /system/bin/sh on the device parses for `rish -c`.
        let split_cmd = format!(
            "set -- {}; for a in \"$@\"; do printf '%s\\n' \"$a\"; done",
            cmd
        );
        let out =
            proc::run_simple(&["/bin/sh".into(), "-c".into(), split_cmd], &RunOpts::new()).unwrap();
        let out_text = out.stdout_lossy();
        let argv: Vec<&str> = out_text.lines().collect();
        assert_eq!(argv.len(), 3, "{argv:?}");
        assert_eq!(argv[0], "/data/local/tmp/ghostlock-root");
        assert_eq!(argv[1], "-c");
        let path = "/data/data/com.termux/files/home/a b's.sh";
        let expected_inner = format!("runcon u:r:shell:s0 /system/bin/sh {}", shell_quote(path));
        assert_eq!(argv[2], expected_inner);
        // Layer 2: the inner string parsed by ghostlock-root's sh -c.
        let split_inner = format!(
            "set -- {}; for a in \"$@\"; do printf '%s\\n' \"$a\"; done",
            argv[2]
        );
        let out = proc::run_simple(
            &["/bin/sh".into(), "-c".into(), split_inner],
            &RunOpts::new(),
        )
        .unwrap();
        let inner_text = out.stdout_lossy();
        let inner_argv: Vec<&str> = inner_text.lines().collect();
        assert_eq!(
            inner_argv,
            vec!["runcon", "u:r:shell:s0", "/system/bin/sh", path]
        );
    }

    #[test]
    fn stage_script_copies_and_hands_to_shell() {
        let files = stage_files(&[
            (
                "base.apk",
                "/data/data/com.termux/files/home/dl/my app's base.apk",
            ),
            ("split_config.arm64_v8a.apk", "/tmp/x/split.apk"),
            ("split-2.apk", "/tmp/x/evil;rm -rf"),
        ]);
        let s = build_ghostlock_stage_script("/data/local/tmp/apkm-stage-abc123", &files);
        assert!(s.starts_with("#!/system/bin/sh\n"));
        assert!(s.contains("STAGE='/data/local/tmp/apkm-stage-abc123'\n"));
        assert!(s.contains("mkdir -p \"$STAGE\""));
        assert!(s.contains("chown 2000:2000 \"$STAGE\""));
        assert!(s.contains("chmod 700 \"$STAGE\""));
        assert!(s.contains(
            "cp '/data/data/com.termux/files/home/dl/my app'\\''s base.apk' \"$STAGE/base.apk\""
        ));
        assert!(s.contains("cp '/tmp/x/evil;rm -rf' \"$STAGE/split-2.apk\""));
        assert!(s.contains("chmod 644 \"$STAGE/base.apk\""));
        assert!(s.contains("STAGED 3"));
        assert!(s.contains("__APKM_RC=0"));
        assert_no_injection(&s);
        assert_sh_syntax(&s);
    }

    fn assert_no_injection(script: &str) {
        // User-controlled strings must never appear unquoted as commands.
        assert!(!script
            .lines()
            .any(|l| l.trim_start().starts_with("rm -rf /")));
        assert!(
            !script.contains("; rm -rf")
                || script.contains("'; rm -rf")
                || script.contains(";rm -rf'")
                || script.contains("evil;rm -rf'")
        );
    }

    fn assert_sh_syntax(script: &str) {
        let dir = std::env::temp_dir().join(format!(
            "apkm-shsyntax-{}-{}",
            std::process::id(),
            random_hex(4)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sh");
        fs::write(&path, script).unwrap();
        let out = proc::run_simple(
            &[
                "/bin/sh".into(),
                "-n".into(),
                path.to_string_lossy().into_owned(),
            ],
            &RunOpts::new(),
        )
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            out.success,
            "script has sh syntax errors: {}\n--- script ---\n{}",
            out.excerpt(500),
            script
        );
    }

    #[test]
    fn install_script_single_uses_cmd_package_not_pm() {
        let files = stage_files(&[("base.apk", "/tmp/x/base.apk")]);
        let s = build_install_script("/data/local/tmp/apkm-stage-abc", &files, false);
        assert!(s.contains("cmd package install -r --user 0 \"$STAGE/base.apk\" 2>&1"));
        assert!(!s.contains("-d "));
        assert!(s.contains("__APKM_RC=%s"));
        assert!(!s.lines().any(|l| l.trim_start().starts_with("pm ")));
        assert!(!s.contains("pm install"));
        assert_sh_syntax(&s);
        let d = build_install_script("/data/local/tmp/apkm-stage-abc", &files, true);
        assert!(d.contains("cmd package install -r --user 0 -d \"$STAGE/base.apk\" 2>&1"));
    }

    #[test]
    fn install_script_splits_uses_session_and_abandon() {
        let files = stage_files(&[
            ("base.apk", "/tmp/x/base.apk"),
            ("split_config.arm64_v8a.apk", "/tmp/x/split.apk"),
            ("split_config.xxhdpi.apk", "/tmp/x/dpi.apk"),
        ]);
        let s = build_install_script("/data/local/tmp/apkm-stage-abc", &files, false);
        assert!(s.contains("cmd package install-create -r --user 0 2>&1"));
        assert!(s.contains("SID=$(printf '%s\\n' \"$OUT\" | sed -n 's/.*\\[\\([0-9][0-9]*\\)\\].*/\\1/p' | tail -n 1)"));
        assert!(
            s.contains("cmd package install-write -S \"$SZ\" \"$SID\" \"base.apk\" \"$F\" 2>&1")
        );
        assert!(s.contains("cmd package install-write -S \"$SZ\" \"$SID\" \"split_config.arm64_v8a.apk\" \"$F\" 2>&1"));
        assert!(s.contains(
            "cmd package install-write -S \"$SZ\" \"$SID\" \"split_config.xxhdpi.apk\" \"$F\" 2>&1"
        ));
        assert!(s.contains("cmd package install-commit \"$SID\" 2>&1"));
        assert!(s.contains("cmd package install-abandon \"$SID\" 2>&1"));
        assert!(!s.lines().any(|l| l.trim_start().starts_with("pm ")));
        assert_sh_syntax(&s);
    }

    #[test]
    fn su_script_stages_installs_and_cleans() {
        let files = stage_files(&[
            ("base.apk", "/tmp/x/base's.apk"),
            ("split-1.apk", "/tmp/x/s.apk"),
        ]);
        let s = build_su_script("/data/local/tmp/apkm-stage-tok", &files, true);
        assert!(s.contains("cp '/tmp/x/base'\\''s.apk' \"$STAGE/base.apk\""));
        assert!(s.contains("pkgcmd install-create -r --user 0 -d 2>&1"));
        assert!(s.contains("rm -rf \"$STAGE\""));
        assert!(s.contains("__APKM_RC=%s"));
        assert_sh_syntax(&s);
    }

    #[test]
    fn pm_result_requires_zero_rc_for_success() {
        assert_eq!(pm_result_with_rc("Success\n", Some(0)), PmResult::Success);
        // Write error followed by Success from abandon with rc=1 -> never Success.
        let write_error_then_abandon_success =
            "Error: java.io.IOException: write failed\nSuccess\n";
        let r = pm_result_with_rc(write_error_then_abandon_success, Some(1));
        assert!(matches!(r, PmResult::Failure(_)), "{r:?}");
        // Silent write failure: only abandon printed Success, rc=1.
        let silent = "Success: created install session [1]\nSuccess\n";
        let r = pm_result_with_rc(silent, Some(1));
        assert!(
            matches!(&r, PmResult::Failure(m) if m.contains("script rc=1")),
            "{r:?}"
        );
        // Commit Failure while script rc=0 -> Failure.
        let r = pm_result_with_rc(
            "Success: created install session [1]\nFailure [INSTALL_FAILED_TEST]\n",
            Some(0),
        );
        assert_eq!(r, PmResult::Failure("INSTALL_FAILED_TEST".into()));
        // Success text with rc=1 -> not Success.
        let r = pm_result_with_rc("Success\n", Some(1));
        assert!(matches!(r, PmResult::Failure(_)), "{r:?}");
        // Success without __APKM_RC marker -> not Success.
        let r = pm_result_from_script("Success\n");
        assert!(
            matches!(&r, PmResult::Failure(m) if m.contains("missing __APKM_RC")),
            "{r:?}"
        );
        // Uninstall: rc=1 + Success -> not Success.
        let r = pm_result_from_script("Success\n\n__APKM_RC=1\n");
        assert!(matches!(r, PmResult::Failure(_)), "{r:?}");
        // Failure in output always wins and keeps its reason.
        let r =
            pm_result_from_script("Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]\n\n__APKM_RC=1\n");
        assert_eq!(
            r,
            PmResult::Failure("INSTALL_FAILED_UPDATE_INCOMPATIBLE".into())
        );
        // rc=1 with no Success/Failure text -> Unknown carrying the rc info.
        let r = pm_result_from_script("something broke\n\n__APKM_RC=1\n");
        assert!(
            matches!(&r, PmResult::Unknown(m) if m.contains("script rc=1")),
            "{r:?}"
        );
        // End-to-end marker parsing: rc=0 + Success -> Success.
        assert_eq!(
            pm_result_from_script("Success\n\n__APKM_RC=0\n"),
            PmResult::Success
        );
    }

    #[test]
    fn split_script_captures_each_phase_rc_without_unconditional_success() {
        let files = stage_files(&[
            ("base.apk", "/tmp/x/base.apk"),
            ("split-1.apk", "/tmp/x/s1.apk"),
        ]);
        let s = build_install_script("/data/local/tmp/apkm-stage-abc", &files, false);
        assert!(s.contains("CREATE_RC=$?"));
        assert!(s.contains("WRITE_RC=$?"));
        assert!(s.contains("COMMIT_RC=$?"));
        assert!(s.contains("grep -q '^Success'"));
        assert!(!s.contains("*Success*"), "no substring Success matching");
        // Commit is guarded by its own rc and Success-line check (no unconditional 0).
        assert!(s.contains(
            "if [ \"$COMMIT_RC\" != 0 ] || ! printf '%s\\n' \"$O\" | grep -q '^Success'; then\n      __APKM_INSTALL_RC=1"
        ));
        // Abandon branch keeps rc=1 regardless of abandon's own output.
        assert!(s.contains("__APKM_INSTALL_RC=1\n  fi\nfi\n"));
        // Single APK install captures rc directly after the command.
        let single = build_install_script(
            "/data/local/tmp/apkm-stage-abc",
            &stage_files(&[("base.apk", "/tmp/x/base.apk")]),
            false,
        );
        assert!(single.contains(
            "cmd package install -r --user 0 \"$STAGE/base.apk\" 2>&1\n__APKM_INSTALL_RC=$?\n"
        ));
        assert_sh_syntax(&s);
        assert_sh_syntax(&single);
    }

    #[test]
    fn rish_scripts_do_not_use_runcon_or_pkgcmd() {
        let files = stage_files(&[("base.apk", "/tmp/x/base.apk")]);
        let install = build_install_script("/data/local/tmp/apkm-stage-abc", &files, false);
        assert!(!install.contains("runcon"));
        assert!(!install.contains("pkgcmd"));
        let uninstall = build_uninstall_script("com.example.app", false);
        assert!(!uninstall.contains("runcon"));
        assert!(!uninstall.contains("pkgcmd"));
        assert!(uninstall.contains("cmd package uninstall --user 0 'com.example.app' 2>&1"));
    }

    #[test]
    fn su_scripts_use_runcon_with_direct_fallback() {
        let files = stage_files(&[
            ("base.apk", "/tmp/x/base.apk"),
            ("split-1.apk", "/tmp/x/s1.apk"),
        ]);
        let s = build_su_script("/data/local/tmp/apkm-stage-tok", &files, false);
        assert!(
            s.contains("if command -v runcon >/dev/null 2>&1 || [ -x /system/bin/runcon ]; then")
        );
        assert!(s.contains(
            "pkgcmd() { runcon u:r:shell:s0 /system/bin/sh -c 'cmd package \"$@\"' apkm \"$@\"; }"
        ));
        assert!(s.contains("pkgcmd() { cmd package \"$@\"; }"));
        assert!(s.contains("else\n  pkgcmd() { cmd package \"$@\"; }\nfi\n"));
        assert!(s.contains("pkgcmd install-create -r --user 0 2>&1"));
        assert!(s.contains("pkgcmd install-write -S \"$SZ\" \"$SID\" \"base.apk\" \"$F\" 2>&1"));
        assert!(s.contains("pkgcmd install-commit \"$SID\" 2>&1"));
        assert!(s.contains("pkgcmd install-abandon \"$SID\" 2>&1"));
        // The fallback is selected only by runcon absence, never retried after a pm failure.
        assert_eq!(s.matches("pkgcmd() { cmd package").count(), 1);
        assert_eq!(
            s.matches(" install -r ").count(),
            0,
            "no bare install call in su script"
        );
        assert_eq!(s.matches("pkgcmd install-create").count(), 1);
        let single = build_su_script(
            "/data/local/tmp/apkm-stage-tok",
            &stage_files(&[("base.apk", "/tmp/x/base.apk")]),
            true,
        );
        assert!(single.contains("pkgcmd install -r --user 0 -d \"$STAGE/base.apk\" 2>&1"));
        let un = build_su_uninstall_script("com.example.app", true);
        assert!(un.contains(
            "pkgcmd() { runcon u:r:shell:s0 /system/bin/sh -c 'cmd package \"$@\"' apkm \"$@\"; }"
        ));
        assert!(un.contains("pkgcmd uninstall --user 0 -k 'com.example.app' 2>&1"));
        assert_sh_syntax(&s);
        assert_sh_syntax(&single);
        assert_sh_syntax(&un);
    }

    #[test]
    fn cleanup_and_uninstall_scripts() {
        let c = build_cleanup_script("/data/local/tmp/apkm-stage-x");
        assert_eq!(
            c,
            "rm -rf '/data/local/tmp/apkm-stage-x' 2>&1\nprintf '\\n__APKM_RC=%s\\n' \"$?\"\n"
        );
        assert_sh_syntax(&c);
        let u = build_uninstall_script("com.example.app", false);
        assert!(u.contains("cmd package uninstall --user 0 'com.example.app' 2>&1"));
        assert_sh_syntax(&u);
        let k = build_uninstall_script("com.example.app", true);
        assert!(k.contains("cmd package uninstall --user 0 -k 'com.example.app' 2>&1"));
        assert_sh_syntax(&k);
    }

    #[test]
    fn injection_attempt_via_package_name_is_quoted() {
        let u = build_uninstall_script("com.x; rm -rf /data; echo '", false);
        assert!(u.contains("'com.x; rm -rf /data; echo '\\'''"));
        // Verify the shell sees the malicious package as a single literal word.
        let test_cmd = format!(
            "set -- {} ; printf '%s' \"$1\"",
            shell_quote("com.x; rm -rf /data; echo '")
        );
        let out =
            proc::run_simple(&["/bin/sh".into(), "-c".into(), test_cmd], &RunOpts::new()).unwrap();
        assert_eq!(out.stdout_lossy(), "com.x; rm -rf /data; echo '");
    }

    #[test]
    fn marker_parsing_strips_script_markers() {
        let out = "Success: created install session [99]\nSuccess\n__APKM_RC=0\n";
        let (clean, rc) = parse_rc_marker(out);
        assert_eq!(rc, Some(0));
        assert_eq!(parse_pm_output(&clean), PmResult::Success);
    }

    #[test]
    fn mock_backend_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "apkm-backend-test-{}-{}",
            std::process::id(),
            random_hex(4)
        ));
        let mut env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        env.backend_override = Some("mock".into());
        let (ui_ctx, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui_ctx);
        let (mut ui, _) = crate::ui::Ui::for_test(crate::ui::UiOpts::plain());
        fs::create_dir_all(ctx.env.data_dir.clone()).unwrap();
        fs::write(
            ctx.env.mock_device_path(),
            r#"{"sdk":36,"abis":["arm64-v8a"],"packages":{}}"#,
        )
        .unwrap();
        let dl = base.join("downloads");
        fs::create_dir_all(&dl).unwrap();
        let a = dl.join("base.apk");
        let b = dl.join("split_config.arm64_v8a.apk");
        fs::write(&a, b"base-bytes").unwrap();
        fs::write(&b, b"split-bytes").unwrap();
        let files = vec![a, b];
        let staged = staged_names_for(&files);
        let params = InstallParams {
            package: "com.example.app",
            version_code: 7,
            version_name: Some("1.2.3"),
            cert_sha256: "aa",
            files: &files,
            staged: &staged,
            downgrade: false,
        };
        let backend = ResolvedBackend {
            kind: BackendKind::Mock,
        };
        let res = install(&ctx, &backend, &mut ui, &params).unwrap();
        assert_eq!(res, PmResult::Success);
        let paths = device::package_paths(&ctx, "com.example.app").unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths[0].ends_with("base.apk"));
        assert_eq!(
            device::installed_version(&ctx, "com.example.app")
                .unwrap()
                .0,
            7
        );
        let un = uninstall(&ctx, &backend, &mut ui, "com.example.app", false).unwrap();
        assert_eq!(un, PmResult::Success);
        assert!(device::package_paths(&ctx, "com.example.app").is_err());
        let _ = fs::remove_dir_all(&base);
    }

    fn diagnostics_test_ctx(token: Option<&str>) -> Ctx {
        let base = std::env::temp_dir().join(format!(
            "apkm-backend-diag-test-{}-{}",
            std::process::id(),
            random_hex(4)
        ));
        let env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        let cfg = crate::config::Config {
            github_token: token.map(|s| s.to_string()),
            ..crate::config::Config::default()
        };
        let (ui, _) = Ui::for_test(crate::ui::UiOpts::plain());
        Ctx::new(env, cfg, ui)
    }

    fn rish_probe(uid: Option<u32>, detail: Option<&str>, not_found: bool) -> RishProbe {
        RishProbe {
            path: PathBuf::from("/data/local/tmp/rish"),
            uid,
            not_found,
            detail: detail.map(|s| s.to_string()),
        }
    }

    #[test]
    fn clip_reason_limits_and_first_output_line_redacts() {
        let long = "x".repeat(500);
        let clipped = clip_reason(&long, 120);
        assert_eq!(clipped.chars().count(), 120);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip_reason("short", 120), "short");

        let token = "ghp_supersecrettoken123";
        let ctx = diagnostics_test_ctx(Some(token));
        let raw = format!(
            "  error with {} and {}\nsecond line\n",
            token,
            "y".repeat(300)
        );
        let line = first_output_line(&ctx, &raw).unwrap();
        assert!(line.contains("***"), "{line}");
        assert!(!line.contains(token), "{line}");
        assert!(line.chars().count() <= 120, "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn auto_kind_precedence_matrix() {
        let ok_rish = rish_probe(Some(2000), None, false);
        let bad_rish = rish_probe(None, Some("Request timeout"), false);
        assert_eq!(
            BackendDiagnostics::new(ok_rish.clone(), true, true, true).auto_kind(),
            Some(BackendKind::Ghostlock)
        );
        assert_eq!(
            BackendDiagnostics::new(ok_rish.clone(), false, true, true).auto_kind(),
            Some(BackendKind::Su)
        );
        assert_eq!(
            BackendDiagnostics::new(ok_rish, false, false, false).auto_kind(),
            Some(BackendKind::Shizuku)
        );
        assert_eq!(
            BackendDiagnostics::new(bad_rish.clone(), false, true, true).auto_kind(),
            Some(BackendKind::Su)
        );
        assert_eq!(
            BackendDiagnostics::new(bad_rish, false, false, false).auto_kind(),
            None
        );
    }

    #[test]
    fn failure_message_lists_backends_and_hint() {
        let diag = BackendDiagnostics::new(
            rish_probe(None, Some("Request timeout"), false),
            false,
            false,
            false,
        );
        let msg = diag.failure_message("/data/local/tmp/ghostlock-root");
        assert!(msg.contains("ghostlock:"), "{msg}");
        assert!(msg.contains("su:"), "{msg}");
        assert!(msg.contains("shizuku:"), "{msg}");
        assert!(msg.contains("config.json"), "{msg}");
        assert!(msg.contains("APKM_BACKEND"), "{msg}");
        assert!(msg.contains("apkm doctor"), "{msg}");
    }
}
