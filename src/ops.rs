//! Command implementations.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::add::{self, AddTarget};
use crate::apk::{self, DownloadedAsset};
use crate::backend::{self, InstallParams, PmResult, ResolvedBackend};
use crate::catalog::{self, CatalogSet, ResolvedApp};
use crate::config::RepoCfg;
use crate::context::Ctx;
use crate::device::{self, InstalledPkg};
use crate::github;
use crate::gitlab;
use crate::http;
use crate::model::{Available, AvailableApp, Release};
use crate::policy;
use crate::signing;
use crate::state;
use crate::ui::{Cell, Style, Ui};
use crate::util::{format_size, iso8601, make_temp_dir, now_unix};
use crate::version::{cmp_numeric, parse_numeric_version};

pub const EMPTY_CATALOG_HINT: &str =
    "No apps in catalog. Built-in catalog is empty; add your own: apkm repo add <name> <file|https-url>";

fn brief(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let t = one.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        let cut: String = t.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut)
    }
}

/// Temporarily move the UI out of the context so backend calls can receive
/// `&Ctx` (for env/config) and `&mut Ui` (for spinner updates) separately.
fn take_ui(ctx: &mut Ctx) -> Ui {
    std::mem::replace(&mut ctx.ui, Ui::sink())
}

fn resolve_catalog(ctx: &mut Ctx) -> Result<CatalogSet> {
    let set = catalog::resolve(
        &ctx.config,
        &ctx.env.repos_cache_dir(),
        &ctx.env.local_catalog_path(),
    )?;
    for w in &set.warnings {
        ctx.ui.warn(w);
    }
    Ok(set)
}

// ======================================================================
// update
// ======================================================================

fn build_available_entry(
    app: &catalog::App,
    origin: &str,
    release: &Release,
    fetched_at: i64,
) -> (AvailableApp, Option<String>) {
    let version = app.release_version(&release.tag_name, release.name.as_deref());
    let mut entry = AvailableApp {
        id: app.id.clone(),
        package: app.package.clone(),
        repo: app.repo.clone(),
        origin: origin.to_string(),
        tag: release.tag_name.clone(),
        release_name: release.name.clone(),
        published_at: release.published_at.clone(),
        html_url: release.html_url.clone(),
        version,
        assets: release.assets.clone(),
        selected: Vec::new(),
        fetched_at,
        error: None,
    };
    match catalog::select_assets(app, &release.assets) {
        Ok(sel) => {
            entry.selected = sel;
            (entry, None)
        }
        Err(e) => {
            let msg = e.to_string();
            entry.error = Some(msg.clone());
            (entry, Some(msg))
        }
    }
}

pub fn cmd_update(ctx: &mut Ctx) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    let targets: Vec<&ResolvedApp> = set.enabled().collect();
    let total = targets.len();
    if total == 0 {
        if set.apps.is_empty() {
            ctx.ui.data(EMPTY_CATALOG_HINT);
        }
        ctx.ui.summary("Updated: 0, not modified: 0, failed: 0");
        ctx.log("update summary: updated 0, not modified 0, failed 0");
        return Ok(0);
    }
    let mut av = state::load_available(ctx)?.unwrap_or_default();
    let old = av.clone();
    let labels: Vec<String> = targets
        .iter()
        .enumerate()
        .map(|(i, r)| format!("[{}/{}] {}", i + 1, total, r.app.repo))
        .collect();
    let max_len = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0);

    ctx.ui.step("Refreshing catalog data...");

    let mut updated = 0usize;
    let mut not_modified = 0usize;
    let mut failed = 0usize;
    let mut failures: Vec<(String, String, String)> = Vec::new(); // repo, app id, reason

    for (i, r) in targets.iter().enumerate() {
        let app = &r.app;
        let label = &labels[i];
        let dots = max_len - label.chars().count() + 3;
        let cache_key = catalog::release_cache_key(app);
        let cached = match state::load_release_cache(ctx, &cache_key) {
            Ok(c) => c,
            Err(e) => {
                ctx.log(&format!(
                    "warning: ignoring release cache for {}: {:#}",
                    cache_key, e
                ));
                None
            }
        };
        let fetched = match app.source {
            catalog::Source::Github => github::fetch_release(ctx, app, cached.as_ref()),
            catalog::Source::Gitlab => gitlab::fetch_release(ctx, app, cached.as_ref()),
        };
        match fetched {
            Ok(outcome) => {
                if !outcome.not_modified() {
                    if let Err(e) = state::save_release_cache(ctx, outcome.cache()) {
                        ctx.log(&format!(
                            "warning: cannot save release cache for {}: {:#}",
                            app.repo, e
                        ));
                    }
                }
                let release = outcome.release();
                let (mut entry, sel_err) =
                    build_available_entry(app, &r.origin, release, now_unix());
                if let Some(err) = sel_err {
                    failed += 1;
                    let msg = format!("asset selection failed: {}", err);
                    entry.error = Some(msg.clone());
                    ctx.log(&format!(
                        "update: {} ({}): FAILED: {}",
                        app.repo, app.id, msg
                    ));
                    ctx.ui.update_line(
                        label,
                        dots,
                        &format!("FAILED ({})", brief(&msg, 90)),
                        true,
                        false,
                    );
                    failures.push((app.repo.clone(), app.id.clone(), msg));
                } else if outcome.not_modified() {
                    not_modified += 1;
                    ctx.ui.update_line(
                        label,
                        dots,
                        &format!("{} (not modified)", release.tag_name),
                        false,
                        true,
                    );
                } else {
                    updated += 1;
                    ctx.log(&format!(
                        "update: {} ({}): {}",
                        app.repo, app.id, release.tag_name
                    ));
                    ctx.ui
                        .update_line(label, dots, &release.tag_name, false, false);
                }
                av.apps.insert(app.id.clone(), entry);
            }
            Err(e) => {
                failed += 1;
                let reason = ctx.redact(&format!("{:#}", e));
                let mut entry = old
                    .apps
                    .get(&app.id)
                    .cloned()
                    .unwrap_or_else(|| AvailableApp {
                        id: app.id.clone(),
                        package: app.package.clone(),
                        repo: app.repo.clone(),
                        origin: r.origin.clone(),
                        tag: String::new(),
                        release_name: None,
                        published_at: None,
                        html_url: None,
                        version: None,
                        assets: Vec::new(),
                        selected: Vec::new(),
                        fetched_at: 0,
                        error: None,
                    });
                entry.error = Some(reason.clone());
                entry.fetched_at = now_unix();
                av.apps.insert(app.id.clone(), entry);
                ctx.log(&format!(
                    "update: {} ({}): FAILED: {}",
                    app.repo, app.id, reason
                ));
                ctx.ui.update_line(
                    label,
                    dots,
                    &format!("FAILED ({})", brief(&reason, 90)),
                    true,
                    false,
                );
                failures.push((app.repo.clone(), app.id.clone(), reason));
            }
        }
    }

    av.updated_at = now_unix();
    state::save_available(ctx, &av)?;

    ctx.ui.summary(&format!(
        "Updated: {}, not modified: {}, failed: {}",
        updated, not_modified, failed
    ));
    if !failures.is_empty() {
        ctx.ui.summary("Failed:");
        for (repo, id, reason) in &failures {
            ctx.ui.fail(&format!("{} ({}): {}", repo, id, reason));
        }
    }
    ctx.log(&format!(
        "update summary: updated {}, not modified {}, failed {}",
        updated, not_modified, failed
    ));
    Ok(if failed > 0 { 1 } else { 0 })
}

// ======================================================================
// check / list / info
// ======================================================================

#[derive(Clone, Debug)]
pub struct InstalledStatus {
    pub version_code: i64,
    pub version_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppStatus {
    Upgrade,
    Current,
    Unknown,
    NotInstalled,
    Error,
}

impl AppStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            AppStatus::Upgrade => "upgrade",
            AppStatus::Current => "current",
            AppStatus::Unknown => "unknown",
            AppStatus::NotInstalled => "not-installed",
            AppStatus::Error => "error",
        }
    }
    pub fn style(&self) -> Style {
        match self {
            AppStatus::Upgrade => Style::Cyan,
            AppStatus::Current => Style::Green,
            AppStatus::Unknown => Style::Yellow,
            AppStatus::NotInstalled => Style::Dim,
            AppStatus::Error => Style::Red,
        }
    }
}

pub fn compute_status(
    entry: Option<&AvailableApp>,
    installed: Option<&InstalledStatus>,
) -> AppStatus {
    if let Some(e) = entry {
        if e.error.is_some() {
            return AppStatus::Error;
        }
    }
    let Some(inst) = installed else {
        return AppStatus::NotInstalled;
    };
    let Some(e) = entry else {
        return AppStatus::Unknown;
    };
    let Some(rel) = e.version.as_deref().and_then(parse_numeric_version) else {
        return AppStatus::Unknown;
    };
    let Some(inst_v) = inst.version_name.as_deref().and_then(parse_numeric_version) else {
        return AppStatus::Unknown;
    };
    if cmp_numeric(&rel, &inst_v) == std::cmp::Ordering::Greater {
        AppStatus::Upgrade
    } else {
        AppStatus::Current
    }
}

fn gather_installed(
    ctx: &mut Ctx,
    set: &CatalogSet,
    packages: &BTreeMap<String, InstalledPkg>,
) -> BTreeMap<String, InstalledStatus> {
    let mut map = BTreeMap::new();
    for r in &set.apps {
        if let Some(p) = packages.get(&r.app.package) {
            let st = match device::installed_version(ctx, &r.app.package) {
                Ok((vc, vn)) => InstalledStatus {
                    version_code: vc,
                    version_name: vn,
                },
                Err(e) => {
                    ctx.log(&format!(
                        "warning: cannot read installed version of {}: {:#}",
                        r.app.package, e
                    ));
                    InstalledStatus {
                        version_code: p.version_code.unwrap_or(0),
                        version_name: None,
                    }
                }
            };
            map.insert(r.app.package.clone(), st);
        }
    }
    map
}

fn status_table(
    ctx: &mut Ctx,
    set: &CatalogSet,
    av: Option<&Available>,
    installed: &BTreeMap<String, InstalledStatus>,
) -> Vec<AppStatus> {
    let headers = ["APP", "PACKAGE", "INSTALLED", "AVAILABLE", "STATUS"];
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut statuses = Vec::new();
    for r in &set.apps {
        let entry = av.and_then(|a| a.apps.get(&r.app.id));
        let inst = installed.get(&r.app.package);
        let status = compute_status(entry, inst);
        statuses.push(status);
        let installed_cell = inst
            .map(|i| i.version_code.to_string())
            .unwrap_or_else(|| "-".to_string());
        let avail_cell = entry
            .map(|e| {
                if e.tag.is_empty() {
                    "-".to_string()
                } else {
                    e.tag.clone()
                }
            })
            .unwrap_or_else(|| "-".to_string());
        rows.push(vec![
            Cell::new(r.app.id.as_str()),
            Cell::new(r.app.package.as_str()),
            Cell::new(installed_cell),
            Cell::new(avail_cell),
            Cell::styled(status.as_str(), status.style()),
        ]);
    }
    ctx.ui.data_table(&headers, &rows);
    statuses
}

pub fn cmd_check(ctx: &mut Ctx) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    if set.apps.is_empty() {
        ctx.ui.data(EMPTY_CATALOG_HINT);
        return Ok(0);
    }
    let av = state::load_available_required(ctx)?;
    let packages = device::list_packages(ctx)?;
    let installed = gather_installed(ctx, &set, &packages);
    let statuses = status_table(ctx, &set, Some(&av), &installed);
    if statuses.iter().all(|s| *s == AppStatus::Current) {
        ctx.ui
            .data("All match by versionName; versionCode is verified after download.");
    }
    for w in signature_mismatch_warnings(ctx, &set, &packages) {
        ctx.ui.warn(&w);
    }
    Ok(0)
}

fn signature_mismatch_warnings(
    ctx: &Ctx,
    set: &CatalogSet,
    packages: &BTreeMap<String, InstalledPkg>,
) -> Vec<String> {
    let mut out = Vec::new();
    for r in &set.apps {
        let Some(pin) = r.app.normalized_cert() else {
            continue;
        };
        if !packages.contains_key(&r.app.package) {
            continue;
        }
        let installed = match device::installed_cert(ctx, &r.app.package) {
            Ok(c) => c,
            Err(e) => {
                ctx.log(&format!(
                    "warning: cannot read installed certificate for {}: {}",
                    r.app.package,
                    ctx.redact(&format!("{:#}", e))
                ));
                continue;
            }
        };
        let installed = installed.to_ascii_lowercase();
        if installed != pin {
            out.push(format!(
                "SIGNATURE_MISMATCH: '{}' ({}) installed certificate {} differs from catalog pin {}; reinstall the app to update from this source",
                r.app.id, r.app.package, installed, pin
            ));
        }
    }
    out
}

pub fn cmd_list(ctx: &mut Ctx) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    if set.apps.is_empty() {
        ctx.ui.data(EMPTY_CATALOG_HINT);
        return Ok(0);
    }
    let av = state::load_available(ctx)?;
    let packages = device::list_packages(ctx)?;
    let installed = gather_installed(ctx, &set, &packages);
    let statuses = status_table(ctx, &set, av.as_ref(), &installed);
    if statuses.iter().all(|s| *s == AppStatus::Current) {
        ctx.ui
            .data("All match by versionName; versionCode is verified after download.");
    }
    for w in signature_mismatch_warnings(ctx, &set, &packages) {
        ctx.ui.warn(&w);
    }
    Ok(0)
}

pub fn cmd_info(ctx: &mut Ctx, app_arg: &str) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    let r = set
        .find(app_arg)
        .ok_or_else(|| anyhow!("unknown app '{}' (not found in catalog)", app_arg))?;
    let app = &r.app;
    let st = state::load_state(ctx)?;
    let av = state::load_available(ctx)?;
    let entry = av.as_ref().and_then(|a| a.apps.get(&app.id));
    let packages = device::list_packages(ctx)?;
    let is_installed = packages.contains_key(&app.package);

    let mut installed_status: Option<InstalledStatus> = None;
    let mut installed_cert: Option<String> = None;
    let mut installed_err: Option<String> = None;
    if is_installed {
        match device::installed_version(ctx, &app.package) {
            Ok((vc, vn)) => {
                installed_status = Some(InstalledStatus {
                    version_code: vc,
                    version_name: vn,
                });
            }
            Err(e) => {
                installed_err = Some(ctx.redact(&format!("{:#}", e)));
                installed_status = Some(InstalledStatus {
                    version_code: packages[&app.package].version_code.unwrap_or(0),
                    version_name: None,
                });
            }
        }
        installed_cert = device::installed_cert(ctx, &app.package).ok();
    }
    let status = compute_status(entry, installed_status.as_ref());

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("App:            {} ({})", app.id, app.name));
    lines.push(format!("Repo:           {}", app.repo));
    lines.push(format!(
        "Source:         {} ({})",
        r.origin,
        app.source.as_str()
    ));
    lines.push(format!("Package:        {}", app.package));
    lines.push(format!(
        "Enabled:        {}",
        if app.enabled { "yes" } else { "no" }
    ));
    if let Some(inst) = &installed_status {
        lines.push(format!(
            "Installed:      {} (versionCode {})",
            inst.version_name.as_deref().unwrap_or("unknown"),
            inst.version_code
        ));
        lines.push(format!(
            "Installed cert: {}",
            installed_cert.as_deref().unwrap_or("-")
        ));
        if let Some(e) = &installed_err {
            lines.push(format!("Installed note: {}", e));
        }
    } else {
        lines.push("Installed:      not installed".to_string());
    }
    match entry {
        Some(e) if !e.tag.is_empty() => {
            lines.push(format!("Available:      {}", e.tag));
            lines.push(format!(
                "Version:        {}",
                e.version.as_deref().unwrap_or("unknown")
            ));
            lines.push(format!(
                "Published:      {}",
                e.published_at.as_deref().unwrap_or("-")
            ));
            lines.push(format!(
                "Release URL:    {}",
                e.html_url.as_deref().unwrap_or("-")
            ));
            if let Some(n) = &e.release_name {
                lines.push(format!("Release name:   {}", n));
            }
            if let Some(err) = &e.error {
                lines.push(format!("Update error:   {}", err));
            }
            lines.push("Assets:".to_string());
            for a in &e.assets {
                let sel = if e.selected.iter().any(|s| s.name == a.name) {
                    " [selected]"
                } else {
                    ""
                };
                let size_s = a
                    .size
                    .map(format_size)
                    .unwrap_or_else(|| "unknown size".to_string());
                lines.push(format!(
                    "  - {} ({}, digest: {}){}",
                    a.name,
                    size_s,
                    a.digest.as_deref().unwrap_or("none"),
                    sel
                ));
            }
            if !e.selected.is_empty() {
                lines.push(format!(
                    "Selected:       {}",
                    e.selected
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        Some(e) if e.error.is_some() => {
            lines.push("Available:      unavailable (update failed)".to_string());
            lines.push(format!(
                "Update error:   {}",
                e.error.as_deref().unwrap_or("")
            ));
        }
        _ => {
            lines.push("Available:      no cached release data (run apkm update)".to_string());
        }
    }
    let cp = app.normalized_cert();
    let sp = st
        .installed
        .get(&app.package)
        .map(|r| r.cert_sha256.as_str())
        .and_then(policy::normalize_pin);
    let pin = match (cp, sp) {
        (Some(c), Some(s)) if c == s => format!("{} (catalog+state)", c),
        (Some(c), Some(s)) => format!("CONFLICT: catalog={} state={}", c, s),
        (Some(c), None) => format!("{} (catalog)", c),
        (None, Some(s)) => format!("{} (state)", s),
        (None, None) => "none (TOFU on first install)".to_string(),
    };
    lines.push(format!("Pin:            {}", pin));
    let backups = state::list_backups(ctx, &app.package)?;
    if backups.is_empty() {
        lines.push("Backups:        none".to_string());
    } else {
        lines.push("Backups:".to_string());
        for b in &backups {
            lines.push(format!(
                "  - {} (created {}, files: {})",
                b.version_code,
                iso8601(b.meta.created_at),
                b.meta.files.join(", ")
            ));
        }
    }
    lines.push(format!("Status:         {}", status.as_str()));
    for l in lines {
        ctx.ui.data(&l);
    }
    Ok(0)
}

// ======================================================================
// upgrade / install transaction
// ======================================================================

#[derive(Clone, Debug)]
enum TargetSpec {
    AllEnabled,
    Names(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionKind {
    Install,
    Upgrade,
    Downgrade,
    Reinstall,
    Verify,
}

impl ActionKind {
    fn as_str(&self) -> &'static str {
        match self {
            ActionKind::Install => "install",
            ActionKind::Upgrade => "upgrade",
            ActionKind::Downgrade => "downgrade",
            ActionKind::Reinstall => "reinstall",
            ActionKind::Verify => "verify",
        }
    }
}

struct PlanItem {
    app: ResolvedApp,
    installed: Option<InstalledStatus>,
    available: Option<AvailableApp>,
    action: Option<ActionKind>,
    skip_reason: Option<String>,
    error: Option<String>,
}

struct Plan {
    items: Vec<PlanItem>,
    unknown_errors: Vec<(String, String)>,
}

fn build_plan(
    set: &CatalogSet,
    av: Option<&Available>,
    installed_cat: &BTreeMap<String, InstalledStatus>,
    spec: &TargetSpec,
    install_cmd: bool,
    allow_downgrade: bool,
    reinstall: bool,
) -> Plan {
    let mut unknown_errors = Vec::new();
    let mut chosen: Vec<ResolvedApp> = Vec::new();
    match spec {
        TargetSpec::AllEnabled => {
            for r in set.enabled() {
                chosen.push(r.clone());
            }
        }
        TargetSpec::Names(names) => {
            let mut seen = BTreeSet::new();
            for name in names {
                match set.find(name) {
                    Some(r) => {
                        if seen.insert(r.app.id.clone()) {
                            chosen.push(r.clone());
                        }
                    }
                    None => unknown_errors.push((
                        name.clone(),
                        format!("unknown app '{}' (not found in catalog)", name),
                    )),
                }
            }
        }
    }
    let mut items = Vec::new();
    for r in chosen {
        let entry = av.and_then(|a| a.apps.get(&r.app.id)).cloned();
        let inst = installed_cat.get(&r.app.package).cloned();
        let mut item = PlanItem {
            app: r,
            installed: inst.clone(),
            available: entry.clone(),
            action: None,
            skip_reason: None,
            error: None,
        };
        if av.is_none() {
            item.error = Some("no release cache found (run apkm update)".to_string());
            items.push(item);
            continue;
        }
        let Some(e) = entry.as_ref() else {
            item.error = Some("no cached release data for this app (run apkm update)".to_string());
            items.push(item);
            continue;
        };
        if let Some(err) = &e.error {
            item.error = Some(format!("update failed: {}", err));
            items.push(item);
            continue;
        }
        if e.selected.is_empty() {
            item.error = Some("no selected assets in cache (run apkm update)".to_string());
            items.push(item);
            continue;
        }
        if let Some(inst) = &inst {
            let rel_v = e.version.as_deref().and_then(parse_numeric_version);
            let inst_v = inst.version_name.as_deref().and_then(parse_numeric_version);
            match (rel_v, inst_v) {
                (Some(rv), Some(iv)) => match cmp_numeric(&rv, &iv) {
                    std::cmp::Ordering::Greater => item.action = Some(ActionKind::Upgrade),
                    std::cmp::Ordering::Equal => {
                        if reinstall {
                            item.action = Some(ActionKind::Reinstall);
                        } else {
                            item.skip_reason = Some(
                                "versionName matches release; versionCode unknown until download (use --reinstall to reinstall)"
                                    .to_string(),
                            );
                        }
                    }
                    std::cmp::Ordering::Less => {
                        if allow_downgrade {
                            item.action = Some(ActionKind::Downgrade);
                        } else {
                            item.skip_reason = Some(
                                "installed versionName is newer than release; versionCode unknown until download (use --allow-downgrade)"
                                    .to_string(),
                            );
                        }
                    }
                },
                _ => item.action = Some(ActionKind::Verify),
            }
        } else if install_cmd {
            item.action = Some(ActionKind::Install);
        } else {
            item.skip_reason = Some(format!(
                "not installed (use apkm install {})",
                item.app.app.id
            ));
        }
        items.push(item);
    }
    Plan {
        items,
        unknown_errors,
    }
}

fn installed_display(inst: &InstalledStatus) -> String {
    match &inst.version_name {
        Some(v) if !v.is_empty() => v.clone(),
        _ => format!("versionCode {}", inst.version_code),
    }
}

fn dry_run_line(item: &PlanItem) -> Option<String> {
    let action = item.action?;
    let e = item.available.as_ref()?;
    let tag = &e.tag;
    let id = &item.app.app.id;
    Some(match action {
        ActionKind::Install => format!("would install {} {}", id, tag),
        ActionKind::Upgrade => format!(
            "would upgrade {} {} -> {} (preliminary, based on versionName; versionCode verified after download)",
            id,
            item.installed
                .as_ref()
                .map(installed_display)
                .unwrap_or_default(),
            tag
        ),
        ActionKind::Downgrade => format!(
            "would downgrade {} {} -> {} (preliminary, based on versionName; versionCode verified after download)",
            id,
            item.installed
                .as_ref()
                .map(installed_display)
                .unwrap_or_default(),
            tag
        ),
        ActionKind::Reinstall => format!(
            "would reinstall {} {} -> {}",
            id,
            item.installed
                .as_ref()
                .map(installed_display)
                .unwrap_or_default(),
            tag
        ),
        ActionKind::Verify => {
            if item.installed.is_some() {
                format!(
                    "would upgrade {} {} -> {}: unknown version; will verify after download",
                    id,
                    item.installed
                        .as_ref()
                        .map(installed_display)
                        .unwrap_or_default(),
                    tag
                )
            } else {
                format!(
                    "would install {} {}: unknown version; will verify after download",
                    id, tag
                )
            }
        }
    })
}

fn sanitize_asset_filename(name: &str, idx: usize) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let mut s: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while s.starts_with('.') {
        s.remove(0);
    }
    if s.is_empty() {
        s = "asset.apk".to_string();
    }
    format!("{}-{}", idx, s)
}

pub fn cmd_upgrade(
    ctx: &mut Ctx,
    args: &[String],
    dry_run: bool,
    allow_downgrade: bool,
    reinstall: bool,
) -> Result<u8> {
    let spec = if args.is_empty() {
        TargetSpec::AllEnabled
    } else {
        TargetSpec::Names(args.to_vec())
    };
    run_transaction(ctx, spec, false, dry_run, allow_downgrade, reinstall)
}

pub fn cmd_install(ctx: &mut Ctx, app: &str, reinstall: bool, allow_downgrade: bool) -> Result<u8> {
    run_transaction(
        ctx,
        TargetSpec::Names(vec![app.to_string()]),
        true,
        false,
        allow_downgrade,
        reinstall,
    )
}

fn run_transaction(
    ctx: &mut Ctx,
    spec: TargetSpec,
    install_cmd: bool,
    dry_run: bool,
    allow_downgrade: bool,
    reinstall: bool,
) -> Result<u8> {
    if dry_run {
        // No colors, spinners or carriage returns in --dry-run output.
        ctx.ui.force_plain();
    }
    let set = resolve_catalog(ctx)?;
    let av = state::load_available(ctx)?;
    let packages = device::list_packages(ctx)?;
    let installed_cat = gather_installed(ctx, &set, &packages);

    ctx.ui.step("Resolving apps...");
    let plan = build_plan(
        &set,
        av.as_ref(),
        &installed_cat,
        &spec,
        install_cmd,
        allow_downgrade,
        reinstall,
    );

    let mut failures: Vec<(String, String)> = plan.unknown_errors.clone();
    let mut table_rows: Vec<Vec<Cell>> = Vec::new();
    let mut actions: Vec<usize> = Vec::new();
    let mut upgrade_count = 0usize;
    let mut install_count = 0usize;
    let mut skip_count = 0usize;
    for (idx, item) in plan.items.iter().enumerate() {
        if let Some(err) = &item.error {
            failures.push((item.app.app.id.clone(), err.clone()));
        }
        let inst_cell = item
            .installed
            .as_ref()
            .map(|i| {
                format!(
                    "{} ({})",
                    i.version_code,
                    i.version_name.as_deref().unwrap_or("?")
                )
            })
            .unwrap_or_else(|| "-".to_string());
        let avail_cell = item
            .available
            .as_ref()
            .map(|e| {
                if e.tag.is_empty() {
                    "-".to_string()
                } else {
                    e.tag.clone()
                }
            })
            .unwrap_or_else(|| "-".to_string());
        let size_cell = match &item.available {
            Some(e) if !e.selected.is_empty() => {
                let sizes: Vec<u64> = e.selected.iter().filter_map(|a| a.size).collect();
                let sum: u64 = sizes.iter().sum();
                if sum > 0 {
                    format_size(sum)
                } else {
                    "-".to_string()
                }
            }
            _ => "-".to_string(),
        };
        let action_cell = if item.error.is_some() {
            Cell::styled("error", Style::Red)
        } else if item.action.is_some() {
            actions.push(idx);
            if item.action == Some(ActionKind::Install) {
                install_count += 1;
            } else {
                upgrade_count += 1;
            }
            Cell::new(item.action.unwrap().as_str())
        } else {
            skip_count += 1;
            Cell::styled("skip", Style::Dim)
        };
        table_rows.push(vec![
            Cell::new(item.app.app.id.as_str()),
            Cell::new(inst_cell),
            Cell::new(avail_cell),
            Cell::new(size_cell),
            action_cell,
        ]);
    }

    if plan.items.is_empty() && plan.unknown_errors.is_empty() {
        ctx.ui.summary("Nothing to do.");
        return Ok(0);
    }

    let headers = ["App", "Installed", "Available", "Size", "Action"];
    ctx.ui.table(&headers, &table_rows);
    for item in &plan.items {
        if let Some(reason) = &item.skip_reason {
            ctx.ui
                .line(&format!("skip {}: {}", item.app.app.id, reason));
        }
    }
    let err_count = plan.items.iter().filter(|i| i.error.is_some()).count();
    let mut summary = format!(
        "Transaction summary: {} upgrade, {} install, {} skip",
        upgrade_count, install_count, skip_count
    );
    if err_count > 0 {
        summary.push_str(&format!(", {} error", err_count));
    }
    ctx.ui.summary(&summary);

    if dry_run {
        for &idx in &actions {
            if let Some(line) = dry_run_line(&plan.items[idx]) {
                ctx.ui.data(&line);
            }
        }
        ctx.ui.data("Dry run: no changes made.");
        if !failures.is_empty() {
            ctx.ui.summary(&format!("Failed: {}", failures.len()));
            for (id, msg) in &failures {
                ctx.ui.fail(&format!("{}: {}", id, msg));
            }
            return Ok(1);
        }
        return Ok(0);
    }

    if actions.is_empty() {
        if failures.is_empty() {
            ctx.ui.summary("Nothing to do.");
            return Ok(0);
        }
        ctx.ui.summary(&format!("Failed: {}", failures.len()));
        for (id, msg) in &failures {
            ctx.ui.fail(&format!("{}: {}", id, msg));
        }
        return Ok(1);
    }

    if ctx.ui.is_interactive() && !ctx.assume_yes {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        let proceed = ctx.ui.confirm("Proceed? [y/N] ", &mut lock);
        if !proceed {
            ctx.ui.summary("Aborted.");
            return Ok(0);
        }
    }

    let backend = backend::resolve(ctx)?;
    let total_actions = actions.len();
    let mut installed_count = 0usize;
    for (n, &idx) in actions.iter().enumerate() {
        let item = &plan.items[idx];
        ctx.ui.heading(&format!(
            "[{}/{}] {} ({})",
            n + 1,
            total_actions,
            item.app.app.id,
            item.app.app.package
        ));
        match execute_item(ctx, &backend, item, allow_downgrade, reinstall) {
            Ok(ExecOutcome::Installed) => installed_count += 1,
            Ok(ExecOutcome::AlreadyCurrent) => {}
            Err(e) => {
                let msg = ctx.redact(&format!("{:#}", e));
                ctx.ui.fail(&msg);
                ctx.log(&format!("{}: failed: {}", item.app.app.id, msg));
                failures.push((item.app.app.id.clone(), msg));
            }
        }
    }

    ctx.log(&format!(
        "transaction finished: {} installed, {} failed",
        installed_count,
        failures.len()
    ));
    if !failures.is_empty() {
        ctx.ui.summary(&format!("Failed: {}", failures.len()));
        for (id, msg) in &failures {
            ctx.ui.fail(&format!("{}: {}", id, msg));
        }
        return Ok(1);
    }
    if installed_count == 0 {
        ctx.ui.summary("Nothing to do.");
        return Ok(0);
    }
    ctx.ui.success("Complete!");
    Ok(0)
}

enum ExecOutcome {
    Installed,
    AlreadyCurrent,
}

fn execute_item(
    ctx: &mut Ctx,
    backend: &ResolvedBackend,
    item: &PlanItem,
    allow_downgrade: bool,
    reinstall: bool,
) -> Result<ExecOutcome> {
    let tmp_dir = make_temp_dir(&ctx.env.cache_tmp_dir(), "dl")?;
    let res = execute_item_inner(ctx, backend, item, allow_downgrade, reinstall, &tmp_dir);
    let _ = fs::remove_dir_all(&tmp_dir);
    res
}

#[allow(clippy::too_many_arguments)]
fn execute_item_inner(
    ctx: &mut Ctx,
    backend: &ResolvedBackend,
    item: &PlanItem,
    allow_downgrade: bool,
    reinstall: bool,
    tmp_dir: &std::path::Path,
) -> Result<ExecOutcome> {
    let app = &item.app.app;
    let entry = item
        .available
        .as_ref()
        .ok_or_else(|| anyhow!("no cached release data for {}", app.id))?;

    // 1. Download selected assets.
    let download_policy = match app.source {
        catalog::Source::Github => http::DownloadPolicy::github(),
        catalog::Source::Gitlab => http::DownloadPolicy::gitlab(&ctx.gitlab_host()),
    };
    let mut downloads: Vec<DownloadedAsset> = Vec::new();
    let mut digest_results: Vec<(String, github::DigestCheck, u64, u64)> = Vec::new();
    for (i, asset) in entry.selected.iter().enumerate() {
        let dest = tmp_dir.join(sanitize_asset_filename(&asset.name, i));
        let total_hint = asset.size.filter(|s| *s > 0);
        let expected_size = asset.size.unwrap_or(0);
        let mut ui = take_ui(ctx);
        let dl = http::download(
            ctx,
            &asset.url,
            &dest,
            total_hint,
            &mut ui,
            &app.id,
            &entry.tag,
            &download_policy,
        );
        ctx.ui = ui;
        let out = dl?;
        let check = github::verify_asset_digest(
            &asset.name,
            expected_size,
            asset.digest.as_deref(),
            &out.sha256,
            out.size,
        )
        .map_err(|e| anyhow!("{}", ctx.redact(&format!("{:#}", e))))?;
        digest_results.push((asset.name.clone(), check.clone(), out.size, expected_size));
        downloads.push(DownloadedAsset {
            asset_name: asset.name.clone(),
            path: dest,
            sha256: out.sha256,
            size: out.size,
            digest_verified: matches!(check, github::DigestCheck::Verified),
        });
    }

    // 2. Verify.
    ctx.ui.step("Verifying");
    for (name, check, size, _expected) in &digest_results {
        match check {
            github::DigestCheck::Verified => ctx.ui.check(true, "digest sha256"),
            github::DigestCheck::NoDigest => {
                ctx.log(&format!(
                    "warning: no digest in release metadata for {}; verified size only",
                    name
                ));
                ctx.ui.check(
                    true,
                    &format!(
                        "size {} (no digest in release metadata)",
                        format_size(*size)
                    ),
                );
            }
            github::DigestCheck::Unsupported(d) => {
                let msg = format!(
                    "unsupported digest '{}' for {}; verified size only",
                    d, name
                );
                ctx.ui.check(false, &msg);
                ctx.log(&format!("warning: {}", msg));
                ctx.ui.check(true, &format!("size {}", format_size(*size)));
            }
        }
    }
    let device = device::device_info(ctx)?;
    let set = apk::verify_apk_set(ctx, app, &downloads, &device)?;
    ctx.ui.check(true, &format!("package {}", app.package));
    let new_vc = set.base.version_code;
    match &item.installed {
        Some(inst) if inst.version_code != new_vc => {
            ctx.ui.check(
                true,
                &format!("versionCode {} -> {}", inst.version_code, new_vc),
            );
        }
        Some(_) => ctx
            .ui
            .check(true, &format!("versionCode {} (same as installed)", new_vc)),
        None => ctx.ui.check(true, &format!("versionCode {}", new_vc)),
    }
    if let Some(min) = set.base.min_sdk {
        ctx.ui
            .check(true, &format!("minSdk {} <= {}", min, device.sdk));
    }
    let abis = apk::matched_abis(&set, &device);
    if !abis.is_empty() {
        ctx.ui.check(true, &format!("ABI {}", abis.join(", ")));
    }

    // 3. Signature policy.
    let installed_cert = match &item.installed {
        Some(_) => Some(device::installed_cert(ctx, &app.package)?),
        None => None,
    };
    let st = state::load_state(ctx)?;
    let catalog_pin = app.normalized_cert();
    let state_pin = st
        .installed
        .get(&app.package)
        .map(|r| r.cert_sha256.as_str())
        .and_then(policy::normalize_pin);
    let policy_check = policy::check_signature_policy_reconciled(
        installed_cert.as_deref(),
        catalog_pin.as_deref(),
        state_pin.as_deref(),
        &set.cert_sha256,
    )
    .map_err(|msg| anyhow!("{}", msg))?;
    if let Some(stale) = &policy_check.stale_state_pin {
        let msg = format!(
            "warning: state pin {} for {} is stale; installed certificate matches catalog pin {} — will update state pin after a successful install",
            stale.old, app.package, stale.new
        );
        ctx.ui.warn(&msg);
        ctx.log(&msg);
    }
    ctx.ui.check(true, policy_check.verdict.message());

    // 4. versionCode vs installed.
    if let Some(inst) = &item.installed {
        if new_vc == inst.version_code && !reinstall {
            ctx.ui.check(
                true,
                &format!("versionCode {} is already installed", new_vc),
            );
            if let Some(stale) = &policy_check.stale_state_pin {
                let mut st = state::load_state(ctx)?;
                if let Some(rec) = st.installed.get_mut(&app.package) {
                    // Only the pin timestamp/identity are refreshed; version
                    // fields stay untouched because no install happened.
                    rec.cert_sha256 = stale.new.clone();
                    rec.updated_at = now_unix();
                    state::save_state(ctx, &st)?;
                    let msg = format!(
                        "state pin updated to catalog pin {} (already current; no install needed)",
                        stale.new
                    );
                    ctx.ui.warn(&msg);
                    ctx.log(&msg);
                }
            }
            ctx.ui.line("Already current.");
            return Ok(ExecOutcome::AlreadyCurrent);
        }
        if new_vc < inst.version_code && !allow_downgrade {
            bail!(
                "versionCode {} is older than installed {} (use --allow-downgrade)",
                new_vc,
                inst.version_code
            );
        }
    }
    let downgrade = item
        .installed
        .as_ref()
        .map(|i| new_vc < i.version_code)
        .unwrap_or(false);

    // 5. Backup installed APKs.
    if item.installed.is_some() {
        ctx.ui.step("Backing up");
        match state::create_backup(ctx, &app.package, Some(&app.id)) {
            Ok(meta) => ctx.ui.check(
                true,
                &format!("saved to backups/{}/{}", app.package, meta.version_code),
            ),
            Err(e) => {
                let msg = ctx.redact(&format!("{:#}", e));
                ctx.ui
                    .check(false, &format!("backup failed (continuing): {}", msg));
                ctx.log(&format!("backup failed for {}: {}", app.package, msg));
            }
        }
    }

    // 6. Install through the backend.
    let staged = backend::staged_names_for(&set.files);
    let params = InstallParams {
        package: &app.package,
        version_code: new_vc,
        version_name: set.base.version_name.as_deref(),
        cert_sha256: &set.cert_sha256,
        files: &set.files,
        staged: &staged,
        downgrade,
    };
    ctx.ui.step_start("Installing");
    let mut ui = take_ui(ctx);
    let inst = backend::install(ctx, backend, &mut ui, &params);
    ctx.ui = ui;
    let pm = match inst {
        Ok(pm) => pm,
        Err(e) => {
            let msg = ctx.redact(&format!("{:#}", e));
            ctx.ui.step_finish(false, &msg);
            bail!("install failed: {}", msg);
        }
    };
    match &pm {
        PmResult::Success => ctx.ui.step_finish(true, "Success"),
        PmResult::Failure(reason) => {
            let detail = format!("Failure [{}]", reason);
            ctx.ui.step_finish(false, &detail);
            bail!("install failed: {}", detail);
        }
        PmResult::Unknown(_) => {
            let msg = format!("install failed: {}", pm.detail());
            ctx.ui.step_finish(false, &msg);
            bail!("{}", msg);
        }
    }

    // 7. Post-install verification (up to 3 attempts, 0.5s apart).
    verify_installed_version(ctx, &app.package, new_vc)?;
    ctx.ui.step("Verifying installed");
    ctx.ui.check(true, &format!("versionCode {}", new_vc));

    // 8. Record state (pin via TOFU or keep existing).
    let mut st = state::load_state(ctx)?;
    state::record_installed(
        &mut st,
        &app.package,
        &set.cert_sha256,
        new_vc,
        set.base.version_name.as_deref(),
        Some(&entry.tag),
        Some(&app.id),
    );
    state::save_state(ctx, &st)?;
    Ok(ExecOutcome::Installed)
}

/// Poll `pm list packages --show-versioncode` up to 3 times (0.5s apart).
fn verify_installed_version(ctx: &Ctx, pkg: &str, expected: i64) -> Result<()> {
    let mut last: Option<i64> = None;
    let mut present = false;
    for attempt in 0..3 {
        let pkgs = device::list_packages(ctx)?;
        if let Some(p) = pkgs.get(pkg) {
            present = true;
            last = p.version_code;
            if p.version_code == Some(expected) {
                return Ok(());
            }
        } else {
            present = false;
            last = None;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    let got = if !present {
        "package not installed".to_string()
    } else {
        match last {
            Some(v) => format!("versionCode {}", v),
            None => "versionCode unknown".to_string(),
        }
    };
    bail!(
        "post-install verification failed: expected versionCode {}, device reports {}",
        expected,
        got
    );
}

// ======================================================================
// add
// ======================================================================

pub struct AddOptions<'a> {
    pub asset: Option<&'a str>,
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub channel: &'a str,
    pub install: bool,
    pub force: bool,
    pub reinstall: bool,
    pub allow_downgrade: bool,
}

pub fn cmd_add(ctx: &mut Ctx, target_raw: &str, opts: &AddOptions<'_>) -> Result<u8> {
    let target = add::parse_target(target_raw)?;
    let channel = add::parse_channel(opts.channel)?;
    if let Some(id) = opts.id {
        add::validate_id(id).map_err(|e| anyhow!("--id: {}", e))?;
    }
    if let Some(name) = opts.name {
        if name.trim().is_empty() || name.chars().any(|c| c.is_control()) {
            bail!(
                "invalid --name '{}': must be non-empty and contain no control characters",
                name
            );
        }
    }
    let tmp_dir = make_temp_dir(&ctx.env.cache_tmp_dir(), "add")?;
    let res = cmd_add_inner(ctx, &target, opts, channel, &tmp_dir);
    let _ = fs::remove_dir_all(&tmp_dir);
    res
}

fn cmd_add_inner(
    ctx: &mut Ctx,
    target: &AddTarget,
    opts: &AddOptions<'_>,
    channel: catalog::Channel,
    tmp_dir: &std::path::Path,
) -> Result<u8> {
    // 1. Fetch the latest release with the same provider client as `update`.
    ctx.ui
        .step(&format!("Fetching release for {}...", target.repo));
    let placeholder = catalog::App {
        id: "add".to_string(),
        name: "add".to_string(),
        package: "com.example.placeholder".to_string(),
        repo: target.repo.clone(),
        source: target.source,
        asset: vec!["*.apk".to_string()],
        exclude: Vec::new(),
        channel,
        version_regex: None,
        cert_sha256: None,
        splits: false,
        enabled: true,
    };
    let cache_key = catalog::release_cache_key(&placeholder);
    let cached = match state::load_release_cache(ctx, &cache_key) {
        Ok(c) => c,
        Err(e) => {
            ctx.log(&format!(
                "warning: ignoring release cache for {}: {:#}",
                cache_key, e
            ));
            None
        }
    };
    let outcome = match target.source {
        catalog::Source::Github => github::fetch_release(ctx, &placeholder, cached.as_ref())?,
        catalog::Source::Gitlab => gitlab::fetch_release(ctx, &placeholder, cached.as_ref())?,
    };
    let release = outcome.release().clone();
    if release.assets.is_empty() {
        bail!(
            "release '{}' of {} has no assets",
            release.tag_name,
            target.repo
        );
    }
    let device = device::device_info(ctx)?;

    // 2-3. Pick an APK asset.
    let selected = choose_release_asset(ctx, target, &release, &device, opts.asset)?;
    if !selected.name.to_ascii_lowercase().ends_with(".apk") {
        bail!(
            "selected asset '{}' is not an .apk file (split APK sets/archives are not supported by `apkm add`)",
            selected.name
        );
    }

    // 4. Download into a temporary directory and verify.
    let download_policy = match target.source {
        catalog::Source::Github => http::DownloadPolicy::github(),
        catalog::Source::Gitlab => http::DownloadPolicy::gitlab(&ctx.gitlab_host()),
    };
    let dest = tmp_dir.join(sanitize_asset_filename(&selected.name, 0));
    let total_hint = selected.size.filter(|s| *s > 0);
    let expected_size = selected.size.unwrap_or(0);
    let mut ui = take_ui(ctx);
    let dl = http::download(
        ctx,
        &selected.url,
        &dest,
        total_hint,
        &mut ui,
        &target.repo,
        &release.tag_name,
        &download_policy,
    );
    ctx.ui = ui;
    let dl = dl?;
    let digest_check = github::verify_asset_digest(
        &selected.name,
        expected_size,
        selected.digest.as_deref(),
        &dl.sha256,
        dl.size,
    )
    .map_err(|e| anyhow!("{}", ctx.redact(&format!("{:#}", e))))?;
    ctx.ui.step("Verifying");
    match &digest_check {
        github::DigestCheck::Verified => ctx.ui.check(true, "digest sha256"),
        github::DigestCheck::NoDigest => {
            ctx.log(&format!(
                "warning: no digest in release metadata for {}; verified size only",
                selected.name
            ));
            ctx.ui.check(
                true,
                &format!(
                    "size {} (no digest in release metadata)",
                    format_size(dl.size)
                ),
            );
        }
        github::DigestCheck::Unsupported(d) => {
            let msg = format!(
                "unsupported digest '{}' for {}; verified size only",
                d, selected.name
            );
            ctx.ui.check(false, &msg);
            ctx.log(&format!("warning: {}", msg));
            ctx.ui
                .check(true, &format!("size {}", format_size(dl.size)));
        }
    }

    let badging = apk::run_aapt2_badging(ctx, &dest)
        .with_context(|| format!("read APK badging for '{}'", selected.name))?;
    if let Some(split) = &badging.split {
        bail!(
            "selected APK '{}' is a split APK (split='{}'), not a base APK; split APK sets are not supported by `apkm add`",
            selected.name,
            split
        );
    }
    if !catalog::package_regex().is_match(&badging.package) {
        bail!(
            "APK package name '{}' is not a valid Android package name",
            badging.package
        );
    }
    if let Some(min_sdk) = badging.min_sdk {
        if min_sdk > device.sdk {
            bail!(
                "APK requires Android SDK {} but device is SDK {}",
                min_sdk,
                device.sdk
            );
        }
    }
    let device_norm: BTreeSet<String> = device.abis.iter().map(|a| apk::normalize_abi(a)).collect();
    let mut matched_abis: Vec<String> = Vec::new();
    for nc in &badging.native_codes {
        if device_norm.contains(&apk::normalize_abi(nc)) && !matched_abis.contains(nc) {
            matched_abis.push(nc.clone());
        }
    }
    if !badging.native_codes.is_empty() && matched_abis.is_empty() {
        bail!(
            "no compatible ABI: APK supports [{}], device supports [{}]",
            badging.native_codes.join(", "),
            device.abis.join(", ")
        );
    }
    let cert = signing::cert_sha256_from_file(&dest)
        .with_context(|| format!("read signing certificate from '{}'", selected.name))?
        .to_ascii_lowercase();
    let cert_norm = policy::normalize_pin(&cert)
        .ok_or_else(|| anyhow!("APK signing certificate fingerprint is malformed: {}", cert))?;

    ctx.ui.check(true, &format!("package {}", badging.package));
    let mut vc_line = format!("versionCode {}", badging.version_code);
    if let Some(vn) = badging.version_name.as_deref().filter(|s| !s.is_empty()) {
        vc_line.push_str(&format!(" ({})", vn));
    }
    ctx.ui.check(true, &vc_line);
    if let Some(min_sdk) = badging.min_sdk {
        ctx.ui
            .check(true, &format!("minSdk {} <= {}", min_sdk, device.sdk));
    }
    if !matched_abis.is_empty() {
        ctx.ui
            .check(true, &format!("ABI {}", matched_abis.join(", ")));
    }
    ctx.ui.check(true, &format!("signature cert {}", cert_norm));

    // 5. Compare with the installed app.
    let packages = device::list_packages(ctx)?;
    let installed = packages.contains_key(&badging.package);
    let mut installed_vc: Option<i64> = None;
    let mut same_cert = true;
    let mut cert_mismatch = false;
    let mut installed_cert_value: Option<String> = None;
    if installed {
        let (vc, _vn) = device::installed_version(ctx, &badging.package)?;
        installed_vc = Some(vc);
        let inst_cert = device::installed_cert(ctx, &badging.package)
            .with_context(|| format!("read installed certificate for {}", badging.package))?
            .to_ascii_lowercase();
        installed_cert_value = Some(inst_cert.clone());
        if inst_cert != cert_norm {
            same_cert = false;
            if !opts.force {
                bail!(
                    "installed app '{}' is signed with a different certificate than the downloaded APK '{}':\n  installed:  {}\n  downloaded: {}\nAn update from this source cannot be installed over the existing app (reinstall it manually); use --force to add the catalog entry anyway",
                    badging.package,
                    selected.name,
                    inst_cert,
                    cert_norm
                );
            }
            cert_mismatch = true;
            ctx.ui.warn(&format!(
                "installed certificate differs ({}) from the downloaded APK ({}); future installs/upgrades will fail with SIGNATURE_MISMATCH until the app is reinstalled",
                inst_cert, cert_norm
            ));
        }
    }
    let status_line = if let Some(vc) = installed_vc {
        if cert_mismatch {
            format!(
                "certificate mismatch (installed {}, downloaded {}); --force used: updates will fail with SIGNATURE_MISMATCH until the app is reinstalled",
                installed_cert_value.as_deref().unwrap_or("-"),
                cert_norm
            )
        } else if badging.version_code == vc {
            format!("current (versionCode {})", vc)
        } else if badging.version_code > vc {
            format!("upgrade (versionCode {} -> {})", vc, badging.version_code)
        } else {
            format!(
                "downgrade (versionCode {} -> {}); use --allow-downgrade to install",
                vc, badging.version_code
            )
        }
    } else {
        "not installed (fresh install)".to_string()
    };

    // 6. Build the catalog entry and check id/package conflicts.
    let mut local =
        catalog::load_local_catalog(&ctx.env.local_catalog_path())?.unwrap_or_else(|| {
            catalog::Catalog {
                schema: 1,
                name: catalog::LOCAL_CATALOG_NAME.to_string(),
                apps: Vec::new(),
            }
        });
    let existing_pkg_idx = local.apps.iter().position(|a| a.package == badging.package);
    let existing_entry = existing_pkg_idx.map(|i| local.apps[i].clone());
    if let Some(old) = &existing_entry {
        if let Some(old_cert) = old.cert_sha256.as_deref().and_then(policy::normalize_pin) {
            if old_cert != cert_norm {
                if !opts.force {
                    bail!(
                        "package '{}' is already in the local catalog for repository '{}' with a different certificate pin:\n  existing: {}\n  new:      {}\nUse --force to replace the local certificate pin",
                        badging.package,
                        old.repo,
                        old_cert,
                        cert_norm
                    );
                }
                ctx.ui.warn(&format!(
                    "replacing local certificate pin for {} ({} -> {}) because --force was given",
                    badging.package, old_cert, cert_norm
                ));
                ctx.log(&format!(
                    "add: replacing local cert pin for {} ({}): {} -> {}",
                    badging.package, old.repo, old_cert, cert_norm
                ));
            }
        }
        if old.repo != target.repo || old.source != target.source {
            ctx.ui.warn(&format!(
                "local entry for {} changes repository from {} {} to {} {}",
                badging.package,
                old.source.as_str(),
                old.repo,
                target.source.as_str(),
                target.repo
            ));
            ctx.log(&format!(
                "add: {} ({}) repository changed: {} {} -> {} {}",
                old.id,
                badging.package,
                old.source.as_str(),
                old.repo,
                target.source.as_str(),
                target.repo
            ));
        }
    }
    let id = if let Some(idx) = existing_pkg_idx {
        let existing_id = local.apps[idx].id.clone();
        if let Some(flag) = opts.id {
            if flag != existing_id {
                ctx.ui.warn(&format!(
                    "keeping existing local id '{}' for package {} (ignoring --id '{}')",
                    existing_id, badging.package, flag
                ));
            }
        }
        existing_id
    } else if let Some(id) = opts.id {
        id.to_string()
    } else {
        let from_label = badging
            .label
            .as_deref()
            .map(add::slugify_id)
            .unwrap_or_default();
        if !from_label.is_empty() {
            from_label
        } else {
            let repo_name = target.repo.rsplit('/').next().unwrap_or(&target.repo);
            let from_repo = add::slugify_id(repo_name);
            if from_repo.is_empty() {
                bail!(
                    "cannot derive an app id from the APK label or repository name; pass --id <id>"
                );
            }
            from_repo
        }
    };
    add::validate_id(&id)?;
    let name = if let Some(n) = opts.name {
        n.trim().to_string()
    } else if let Some(label) = badging
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control()))
    {
        label.to_string()
    } else {
        target.repo.clone()
    };
    let set = resolve_catalog(ctx)?;
    for r in &set.apps {
        if existing_pkg_idx.is_some()
            && r.origin == catalog::LOCAL_REPO_NAME
            && r.app.package == badging.package
        {
            continue;
        }
        if r.app.package == badging.package && r.origin != catalog::LOCAL_REPO_NAME {
            bail!(
                "package '{}' is already provided by app '{}' from repository '{}'",
                badging.package,
                r.app.id,
                r.origin
            );
        }
        if r.app.id == id && r.app.package != badging.package {
            if r.origin == catalog::LOCAL_REPO_NAME {
                bail!(
                    "id '{}' is already used by app '{}' ({}) in the local catalog; pass a different --id",
                    id,
                    r.app.id,
                    r.app.package
                );
            }
            bail!(
                "id '{}' is already used by app '{}' ({}) from repository '{}'; pass a different --id",
                id,
                r.app.id,
                r.app.package,
                r.origin
            );
        }
    }

    let release_names: Vec<String> = release.assets.iter().map(|a| a.name.clone()).collect();
    let (asset_glob, glob_warn) = add::resolve_asset_glob(&selected.name, &release_names);
    if let Some(w) = glob_warn {
        ctx.ui.warn(&w);
        ctx.log(&format!("warning: {}", w));
    }
    let app = catalog::App {
        id: id.clone(),
        name,
        package: badging.package.clone(),
        repo: target.repo.clone(),
        source: target.source,
        asset: vec![asset_glob],
        exclude: Vec::new(),
        channel,
        version_regex: None,
        cert_sha256: Some(cert_norm.clone()),
        splits: false,
        enabled: true,
    };
    app.validate()
        .map_err(|e| anyhow!("generated catalog entry is invalid: {}", e))?;
    let (av_entry, sel_err) =
        build_available_entry(&app, catalog::LOCAL_REPO_NAME, &release, now_unix());
    if let Some(err) = sel_err {
        bail!(
            "generated asset glob '{}' does not select the downloaded asset '{}': {}",
            app.asset[0],
            selected.name,
            err
        );
    }

    // 7. Prepare all writes first: a broken available.json must fail before
    // any of local-catalog.json / release cache are touched.
    let mut av = state::load_available(ctx)?.unwrap_or_default();
    av.apps.insert(app.id.clone(), av_entry);
    av.updated_at = now_unix();
    let updated = existing_pkg_idx.is_some();
    if let Some(idx) = existing_pkg_idx {
        local.apps[idx] = app.clone();
    } else {
        local.apps.push(app.clone());
    }
    catalog::save_local_catalog(&ctx.env.local_catalog_path(), &local)?;
    if !outcome.not_modified() {
        state::save_release_cache(ctx, outcome.cache())?;
    }
    state::save_available(ctx, &av)?;

    let version = app
        .release_version(&release.tag_name, release.name.as_deref())
        .unwrap_or_else(|| "unknown".to_string());
    let verb = if updated { "Updated" } else { "Added" };
    ctx.ui
        .data(&format!("{} app '{}' in local catalog.", verb, app.id));
    ctx.ui.data(&format!("  Package:   {}", app.package));
    ctx.ui.data(&format!(
        "  Source:    {} {}",
        app.source.as_str(),
        app.repo
    ));
    ctx.ui.data(&format!(
        "  Release:   {} (version {}, versionCode {})",
        release.tag_name, version, badging.version_code
    ));
    ctx.ui.data(&format!(
        "  Asset:     {} (selected {})",
        app.asset[0], selected.name
    ));
    ctx.ui.data(&format!(
        "  Pin:       {}",
        app.cert_sha256.as_deref().unwrap_or("-")
    ));
    ctx.ui.data(&format!("  Installed: {}", status_line));
    let next = if cert_mismatch {
        format!(
            "next: reinstall {} manually from the new signer, then apkm install {}",
            app.id, app.id
        )
    } else {
        match (installed, same_cert, installed_vc) {
            (true, true, Some(vc)) if badging.version_code > vc => {
                format!("next: apkm upgrade {}", app.id)
            }
            (true, true, Some(vc)) if badging.version_code < vc => {
                format!("next: apkm install {} --allow-downgrade", app.id)
            }
            (true, true, Some(_)) => format!("next: apkm install {} --reinstall", app.id),
            _ => format!("next: apkm install {}", app.id),
        }
    };
    ctx.ui.data(&next);
    ctx.log(&format!(
        "add: {} app {} ({}), package {}, cert {}, status {}",
        verb.to_lowercase(),
        app.id,
        app.repo,
        app.package,
        cert_norm,
        status_line.replace('\n', " ")
    ));

    // 8. Optional immediate install/upgrade through the normal transaction path.
    if opts.install {
        return cmd_install(ctx, &app.id, opts.reinstall, opts.allow_downgrade);
    }
    Ok(0)
}

const ADD_SKIP_HINT: &str =
    "hint: debug builds are never auto-selected; upstream builds may be signed with a different key than F-Droid/Play builds";

fn choose_release_asset(
    ctx: &mut Ctx,
    target: &AddTarget,
    release: &Release,
    device: &device::DeviceInfo,
    asset_glob: Option<&str>,
) -> Result<crate::model::AssetInfo> {
    let all_names: Vec<String> = release.assets.iter().map(|a| a.name.clone()).collect();
    if let Some(glob) = asset_glob {
        if glob.trim().is_empty() {
            bail!("--asset glob must not be empty");
        }
        let raw_matches: Vec<_> = release
            .assets
            .iter()
            .filter(|a| catalog::fnmatch(glob, &a.name))
            .cloned()
            .collect();
        if raw_matches.is_empty() {
            bail!(
                "no release asset matches '{}' in {} {}; release assets: [{}]",
                glob,
                target.repo,
                release.tag_name,
                all_names.join(", ")
            );
        }
        let matches = add::filter_device_candidates(&raw_matches, &device.abis);
        if matches.is_empty() {
            let mut lines = vec![format!(
                "no installable APK matched '{}' in {} {}",
                glob, target.repo, release.tag_name
            )];
            for a in &raw_matches {
                let reason = add::skip_reason(&a.name, &device.abis)
                    .unwrap_or_else(|| "not an installable APK".to_string());
                lines.push(format!("  skipped {}: {}", a.name, reason));
            }
            lines.push(ADD_SKIP_HINT.to_string());
            bail!("{}", lines.join("\n"));
        }
        let ranked = add::rank_assets(matches, &device.abis);
        return pick_asset(
            ctx,
            ranked,
            target,
            release,
            &format!("--asset '{}'", glob),
            true,
        );
    }
    if let Some(hint) = &target.asset_hint {
        if let Some(found) = release.assets.iter().find(|a| a.name == *hint).or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(hint))
        }) {
            let usable = add::filter_device_candidates(std::slice::from_ref(found), &device.abis);
            if usable.len() == 1 {
                ctx.ui
                    .line(&format!("Using asset from URL: {}", found.name));
                return Ok(found.clone());
            }
            let reason = add::skip_reason(&found.name, &device.abis)
                .unwrap_or_else(|| "not an installable APK".to_string());
            ctx.ui.warn(&format!(
                "asset '{}' from the URL skipped: {}; choosing from other APK assets",
                found.name, reason
            ));
            ctx.log(&format!(
                "add: asset hint {} from URL skipped: {}; falling back to APK candidates",
                found.name, reason
            ));
        } else {
            ctx.ui.warn(&format!(
                "asset '{}' from the URL is not present in release {}; choosing from other APK assets",
                hint, release.tag_name
            ));
        }
    }
    let candidates = add::apk_candidates(&release.assets, &device.abis);
    if candidates.is_empty() {
        let mut lines = vec![format!(
            "no compatible APK assets in release '{}' of {}",
            release.tag_name, target.repo
        )];
        let apk_assets: Vec<&crate::model::AssetInfo> = release
            .assets
            .iter()
            .filter(|a| a.name.to_ascii_lowercase().ends_with(".apk"))
            .collect();
        if apk_assets.is_empty() {
            lines.push(format!(
                "  (no .apk assets in this release; assets: {})",
                all_names.join(", ")
            ));
        } else {
            for a in &apk_assets {
                let reason = add::skip_reason(&a.name, &device.abis)
                    .unwrap_or_else(|| "not an installable APK".to_string());
                lines.push(format!("  skipped {}: {}", a.name, reason));
            }
            let non_apk: Vec<&str> = release
                .assets
                .iter()
                .filter(|a| !a.name.to_ascii_lowercase().ends_with(".apk"))
                .map(|a| a.name.as_str())
                .collect();
            if !non_apk.is_empty() {
                lines.push(format!(
                    "  (non-APK assets ignored: {})",
                    non_apk.join(", ")
                ));
            }
        }
        lines.push(ADD_SKIP_HINT.to_string());
        bail!("{}", lines.join("\n"));
    }
    let (suggested, _) = add::resolve_asset_glob(&candidates[0].name, &all_names);
    pick_asset(
        ctx,
        candidates,
        target,
        release,
        &format!("--asset '{}'", suggested),
        false,
    )
}

fn format_asset_choice(a: &crate::model::AssetInfo) -> String {
    let size = a
        .size
        .filter(|s| *s > 0)
        .map(format_size)
        .unwrap_or_else(|| "unknown size".to_string());
    format!("{} ({})", a.name, size)
}

fn pick_asset(
    ctx: &mut Ctx,
    items: Vec<crate::model::AssetInfo>,
    target: &AddTarget,
    release: &Release,
    hint_arg: &str,
    explicit_glob: bool,
) -> Result<crate::model::AssetInfo> {
    if items.len() == 1 {
        return Ok(items[0].clone());
    }
    if ctx.assume_yes {
        return Ok(items[0].clone());
    }
    if ctx.ui.is_interactive() {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        return select_from_menu(&mut ctx.ui, &items, &mut lock, target, release);
    }
    if explicit_glob {
        bail!(
            "multiple release assets match {} in {} {}: {}; pass a more specific --asset glob (for example --asset '{}')",
            hint_arg,
            target.repo,
            release.tag_name,
            items
                .iter()
                .map(format_asset_choice)
                .collect::<Vec<_>>()
                .join(", "),
            items[0].name
        );
    }
    bail!(
        "multiple APK assets found in {} {}: {}; pass {} (or -y to take the top-ranked asset) in non-interactive mode",
        target.repo,
        release.tag_name,
        items
            .iter()
            .map(format_asset_choice)
            .collect::<Vec<_>>()
            .join(", "),
        hint_arg
    )
}

fn select_from_menu<R: BufRead>(
    ui: &mut Ui,
    items: &[crate::model::AssetInfo],
    input: &mut R,
    target: &AddTarget,
    release: &Release,
) -> Result<crate::model::AssetInfo> {
    ui.data(&format!(
        "Multiple APK assets found in {} {}:",
        target.repo, release.tag_name
    ));
    for (i, a) in items.iter().enumerate() {
        ui.data(&format!("  {}. {}", i + 1, format_asset_choice(a)));
    }
    loop {
        ui.prompt("Select [1]: ");
        let mut line = String::new();
        let n = input
            .read_line(&mut line)
            .map_err(|e| anyhow!("read asset selection: {}", e))?;
        if n == 0 {
            bail!("asset selection aborted (no input)");
        }
        let t = line.trim();
        if t.is_empty() {
            return Ok(items[0].clone());
        }
        match t.parse::<usize>() {
            Ok(v) if (1..=items.len()).contains(&v) => return Ok(items[v - 1].clone()),
            _ => ui.data(&format!(
                "Invalid selection '{}'; enter a number from 1 to {}",
                t,
                items.len()
            )),
        }
    }
}

// ======================================================================
// remove / uninstall
// ======================================================================

/// Uninstall an installed package through the selected backend and verify it
/// is gone. Returns Ok(false) when the backend reports failure or the package
/// remains installed (failure details are printed by this helper).
fn uninstall_installed(ctx: &mut Ctx, package: &str, keep_data: bool) -> Result<bool> {
    let backend = backend::resolve(ctx)?;
    ctx.ui.step_start("Uninstalling");
    let mut ui = take_ui(ctx);
    let uninst = backend::uninstall(ctx, &backend, &mut ui, package, keep_data);
    ctx.ui = ui;
    let pm = match uninst {
        Ok(pm) => pm,
        Err(e) => {
            let msg = ctx.redact(&format!("{:#}", e));
            ctx.ui.step_finish(false, &msg);
            ctx.ui.fail(&format!("uninstall failed: {}", msg));
            return Ok(false);
        }
    };
    match &pm {
        PmResult::Success => ctx.ui.step_finish(true, "Success"),
        other => {
            let detail = other.detail();
            ctx.ui.step_finish(false, &detail);
            ctx.ui.fail(&format!("uninstall failed: {}", detail));
            return Ok(false);
        }
    }
    ctx.ui.step("Verifying removal");
    let mut gone = false;
    for attempt in 0..3 {
        let pkgs = device::list_packages(ctx)?;
        if !pkgs.contains_key(package) {
            gone = true;
            break;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if !gone {
        ctx.ui
            .check(false, &format!("{} is still installed", package));
        return Ok(false);
    }
    ctx.ui.check(true, &format!("{} removed", package));
    Ok(true)
}

fn remove_not_local(ctx: &mut Ctx, app_arg: &str) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    if let Some(r) = set.find(app_arg) {
        if r.origin != catalog::LOCAL_REPO_NAME && r.origin != catalog::BUILTIN_REPO_NAME {
            bail!(
                "'{}' is provided by repository '{}'; remove the repository with 'apkm repo remove {}'",
                r.app.id,
                r.origin,
                r.origin
            );
        }
        if r.origin == catalog::BUILTIN_REPO_NAME {
            bail!(
                "'{}' is provided by the built-in catalog, not the local catalog",
                r.app.id
            );
        }
    }
    bail!(
        "unknown app '{}' (not found in the local catalog); use 'apkm uninstall {}' to uninstall an installed app",
        app_arg,
        app_arg
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoveUninstallDecision {
    Uninstall,
    Keep,
    Ask,
}

/// Decide whether the backend should keep app data (`-k`).
///
/// `--keep-data`/`--delete-data` answer without asking; `-y` and non-TTY mode
/// default to keeping data. Otherwise a TTY gets the two-choice menu (default 2
/// = keep).
fn keep_data_effective<R: BufRead>(
    ui: &mut Ui,
    package: &str,
    keep: bool,
    delete: bool,
    assume_yes: bool,
    interactive: bool,
    input: &mut R,
) -> Result<bool> {
    if keep && delete {
        bail!("--keep-data and --delete-data cannot be used together");
    }
    if keep {
        return Ok(true);
    }
    if delete {
        return Ok(false);
    }
    if assume_yes || !interactive {
        return Ok(true);
    }
    ui.data(&format!("Uninstall {}", package));
    ui.data("  1) Uninstall the app and delete its data");
    ui.data("  2) Uninstall the app only, keep its data");
    loop {
        ui.prompt("Choose [1-2] [2]: ");
        let mut line = String::new();
        let n = input
            .read_line(&mut line)
            .map_err(|e| anyhow!("read data selection: {}", e))?;
        if n == 0 {
            bail!("data selection aborted (no input)");
        }
        match line.trim() {
            "" | "2" => return Ok(true),
            "1" => return Ok(false),
            other => ui.data(&format!(
                "Invalid selection '{}'; enter a number from 1 to 2",
                other
            )),
        }
    }
}

fn remove_uninstall_decision(
    uninstall_flag: bool,
    assume_yes: bool,
    interactive: bool,
) -> RemoveUninstallDecision {
    if uninstall_flag {
        RemoveUninstallDecision::Uninstall
    } else if assume_yes || !interactive {
        RemoveUninstallDecision::Keep
    } else {
        RemoveUninstallDecision::Ask
    }
}

pub fn cmd_remove(
    ctx: &mut Ctx,
    app_arg: &str,
    uninstall: bool,
    keep_data: bool,
    delete_data: bool,
) -> Result<u8> {
    let local_path = ctx.env.local_catalog_path();
    let mut local = match catalog::load_local_catalog(&local_path)? {
        Some(c) => c,
        None => return remove_not_local(ctx, app_arg),
    };
    let Some(idx) = local
        .apps
        .iter()
        .position(|a| a.id == app_arg || a.package == app_arg)
    else {
        return remove_not_local(ctx, app_arg);
    };
    let removed = local.apps.remove(idx);
    catalog::save_local_catalog(&local_path, &local)?;

    let packages = device::list_packages(ctx).map_err(|e| {
        anyhow!(
            "catalog entry '{}' was already removed, but checking installed packages failed: {}",
            removed.id,
            ctx.redact(&format!("{:#}", e))
        )
    })?;
    if !packages.contains_key(&removed.package) {
        ctx.ui
            .data(&format!("Removed '{}' from local catalog.", removed.id));
        ctx.ui
            .data(&format!("Package '{}' is not installed.", removed.package));
        ctx.log(&format!(
            "remove: local entry {} ({}) removed; package not installed",
            removed.id, removed.package
        ));
        return Ok(0);
    }

    let interactive = ctx.ui.is_interactive();
    let assume_yes = ctx.assume_yes;
    let do_uninstall = match remove_uninstall_decision(uninstall, assume_yes, interactive) {
        RemoveUninstallDecision::Uninstall => true,
        RemoveUninstallDecision::Keep => false,
        RemoveUninstallDecision::Ask => {
            let stdin = io::stdin();
            let mut lock = stdin.lock();
            let prompt = format!("Also uninstall {} from the device? [y/N] ", removed.package);
            ctx.ui.confirm(&prompt, &mut lock)
        }
    };
    if !do_uninstall {
        ctx.ui
            .data(&format!("Removed '{}' from local catalog.", removed.id));
        ctx.ui.data(&format!(
            "app left installed (use --uninstall or 'apkm uninstall {}')",
            removed.id
        ));
        ctx.log(&format!(
            "remove: local entry {} ({}) removed; left installed",
            removed.id, removed.package
        ));
        return Ok(0);
    }
    let effective_keep = {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        match keep_data_effective(
            &mut ctx.ui,
            &removed.package,
            keep_data,
            delete_data,
            assume_yes,
            interactive,
            &mut lock,
        ) {
            Ok(v) => v,
            Err(e) => bail!(
                "catalog entry '{}' was already removed, but selecting data handling failed: {}",
                removed.id,
                ctx.redact(&format!("{:#}", e))
            ),
        }
    };
    if effective_keep {
        ctx.ui.line("Keeping app data (-k).");
    }
    if !uninstall_installed(ctx, &removed.package, effective_keep)? {
        ctx.ui
            .data(&format!("Removed '{}' from local catalog.", removed.id));
        ctx.ui.data(&format!(
            "Catalog entry was removed, but uninstalling {} failed.",
            removed.package
        ));
        ctx.ui.summary("Failed: 1");
        ctx.log(&format!(
            "remove: local entry {} ({}) removed; uninstall failed",
            removed.id, removed.package
        ));
        return Ok(1);
    }
    ctx.ui
        .data(&format!("Removed '{}' from local catalog.", removed.id));
    ctx.ui.data(&format!("Uninstalled {}.", removed.package));
    ctx.log(&format!(
        "remove: local entry {} ({}) removed and uninstalled",
        removed.id, removed.package
    ));
    Ok(0)
}

pub fn cmd_uninstall(
    ctx: &mut Ctx,
    app_arg: &str,
    keep_data: bool,
    delete_data: bool,
) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    let packages = device::list_packages(ctx)?;
    let interactive = ctx.ui.is_interactive();
    let assume_yes = ctx.assume_yes;
    let (package, label, raw_package) = if let Some(r) = set.find(app_arg) {
        if !packages.contains_key(&r.app.package) {
            bail!("package '{}' is not installed", r.app.package);
        }
        (
            r.app.package.clone(),
            format!("{} ({})", r.app.id, r.app.package),
            false,
        )
    } else if packages.contains_key(app_arg) {
        (app_arg.to_string(), app_arg.to_string(), true)
    } else if catalog::package_regex().is_match(app_arg) {
        bail!("package '{}' is not installed", app_arg);
    } else {
        bail!(
            "unknown app '{}' (not found in catalog and not installed as a package)",
            app_arg
        );
    };
    if raw_package && !interactive && !assume_yes {
        bail!(
            "raw package '{}' is not in the catalog; in non-interactive mode re-run with -y",
            package
        );
    }
    ctx.ui.step("Resolving apps...");
    ctx.ui.line(&format!("Uninstall {}", label));
    if interactive && !assume_yes {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        if !ctx.ui.confirm("Proceed? [y/N] ", &mut lock) {
            ctx.ui.summary("Aborted.");
            return Ok(0);
        }
    }
    let effective_keep = {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        keep_data_effective(
            &mut ctx.ui,
            &package,
            keep_data,
            delete_data,
            assume_yes,
            interactive,
            &mut lock,
        )?
    };
    if effective_keep {
        ctx.ui.line("Keeping app data (-k).");
    }
    if !uninstall_installed(ctx, &package, effective_keep)? {
        ctx.ui.summary("Failed: 1");
        return Ok(1);
    }
    ctx.log(&format!(
        "uninstall: {} done (keep_data={})",
        package, effective_keep
    ));
    ctx.ui.success("Complete!");
    Ok(0)
}

// ======================================================================
// rollback
// ======================================================================

pub fn cmd_rollback(ctx: &mut Ctx, app_arg: &str, to: Option<i64>) -> Result<u8> {
    let set = resolve_catalog(ctx)?;
    let r = set
        .find(app_arg)
        .ok_or_else(|| anyhow!("unknown app '{}' (not found in catalog)", app_arg))?;
    let app = r.app.clone();
    let packages = device::list_packages(ctx)?;
    if !packages.contains_key(&app.package) {
        bail!("package '{}' is not installed", app.package);
    }
    let backend = backend::resolve(ctx)?;
    let (inst_vc, _inst_vn) = device::installed_version(ctx, &app.package)?;
    let entry = state::find_backup(ctx, &app.package, to)?;
    let files = state::backup_apk_paths(&entry)?;
    if files.is_empty() {
        bail!("backup {} has no APK files", entry.dir.display());
    }
    for f in &files {
        if !f.is_file() {
            bail!("backup file missing: {}", f.display());
        }
    }
    // Validate backup APKs: every file belongs to the package and matches the pin.
    let st = state::load_state(ctx)?;
    let cat_pin = app.normalized_cert();
    let state_pin = st
        .installed
        .get(&app.package)
        .map(|x| x.cert_sha256.as_str())
        .and_then(policy::normalize_pin);
    let installed_cert = device::installed_cert(ctx, &app.package).ok();
    let stale = policy::stale_state_pin(
        installed_cert.as_deref(),
        cat_pin.as_deref(),
        state_pin.as_deref(),
    );
    if let Some(stale_pin) = &stale {
        let msg = format!(
            "warning: state pin {} for {} is stale; installed certificate matches catalog pin {} — will update state pin after a successful rollback",
            stale_pin.old, app.package, stale_pin.new
        );
        ctx.ui.warn(&msg);
        ctx.log(&msg);
    }
    let state_pin = if stale.is_some() { None } else { state_pin };
    let pin = match (cat_pin, state_pin) {
        (Some(c), Some(s)) if c != s => bail!(
            "PIN_CONFLICT: catalog cert_sha256 {} differs from state pin {}",
            c,
            s
        ),
        (Some(c), _) => c,
        (None, Some(s)) => s,
        (None, None) => bail!(
            "no certificate pin (catalog or state) for {}; cannot verify backup",
            app.package
        ),
    };
    let mut base_badging = None;
    let mut cert_sha256 = None;
    for (i, f) in files.iter().enumerate() {
        let cert = signing::cert_sha256_from_file(f)
            .with_context(|| format!("read signature of backup file {}", f.display()))?;
        if cert != pin {
            bail!(
                "CERT_PIN_MISMATCH: backup file {} certificate {} differs from pin {}",
                f.display(),
                cert,
                pin
            );
        }
        let b = apk::run_aapt2_badging(ctx, f)
            .with_context(|| format!("read badging of backup file {}", f.display()))?;
        if b.package != app.package {
            bail!(
                "backup file {} contains package '{}', expected '{}'",
                f.display(),
                b.package,
                app.package
            );
        }
        if i == 0 {
            base_badging = Some(b);
            cert_sha256 = Some(cert);
        }
    }
    let base = base_badging.ok_or_else(|| anyhow!("backup has no base APK"))?;
    let cert = cert_sha256.unwrap();
    let backup_vc = base.version_code;

    ctx.ui.step("Resolving apps...");
    ctx.ui.line(&format!(
        "Rollback {} ({}): versionCode {} -> {}",
        app.id, app.package, inst_vc, backup_vc
    ));
    ctx.ui.warn(
        "rolling back to another version: app data may be incompatible and is not migrated or cleared automatically",
    );
    if ctx.ui.is_interactive() && !ctx.assume_yes {
        let stdin = io::stdin();
        let mut lock = stdin.lock();
        if !ctx.ui.confirm("Proceed? [y/N] ", &mut lock) {
            ctx.ui.summary("Aborted.");
            return Ok(0);
        }
    }
    ctx.ui.step("Backing up");
    match state::create_backup(ctx, &app.package, Some(&app.id)) {
        Ok(meta) => ctx.ui.check(
            true,
            &format!("saved to backups/{}/{}", app.package, meta.version_code),
        ),
        Err(e) => {
            let msg = ctx.redact(&format!("{:#}", e));
            ctx.ui
                .check(false, &format!("backup failed (continuing): {}", msg));
            ctx.log(&format!(
                "rollback backup failed for {}: {}",
                app.package, msg
            ));
        }
    }
    let staged = backend::staged_names_for(&files);
    let params = InstallParams {
        package: &app.package,
        version_code: backup_vc,
        version_name: base.version_name.as_deref(),
        cert_sha256: &cert,
        files: &files,
        staged: &staged,
        downgrade: true,
    };
    ctx.ui.step_start("Installing");
    let mut ui = take_ui(ctx);
    let inst = backend::install(ctx, &backend, &mut ui, &params);
    ctx.ui = ui;
    let pm = match inst {
        Ok(pm) => pm,
        Err(e) => {
            let msg = ctx.redact(&format!("{:#}", e));
            ctx.ui.step_finish(false, &msg);
            ctx.ui.fail(&format!("install failed: {}", msg));
            ctx.ui.summary("Failed: 1");
            return Ok(1);
        }
    };
    match &pm {
        PmResult::Success => ctx.ui.step_finish(true, "Success"),
        other => {
            let detail = other.detail();
            ctx.ui.step_finish(false, &detail);
            ctx.ui.fail(&format!("install failed: {}", detail));
            ctx.ui.summary("Failed: 1");
            return Ok(1);
        }
    }
    ctx.ui.step("Verifying installed");
    if let Err(e) = verify_installed_version(ctx, &app.package, backup_vc) {
        let msg = ctx.redact(&format!("{:#}", e));
        ctx.ui.check(false, &msg);
        ctx.ui.summary("Failed: 1");
        return Ok(1);
    }
    ctx.ui.check(true, &format!("versionCode {}", backup_vc));
    let mut st = state::load_state(ctx)?;
    state::record_installed(
        &mut st,
        &app.package,
        &cert,
        backup_vc,
        base.version_name.as_deref(),
        None,
        Some(&app.id),
    );
    state::save_state(ctx, &st)?;
    if let Some(stale_pin) = &stale {
        ctx.log(&format!(
            "state pin updated to catalog pin {} after rollback",
            stale_pin.new
        ));
    }
    ctx.log(&format!(
        "rollback: {} ({}) {} -> {}",
        app.id, app.package, inst_vc, backup_vc
    ));
    ctx.ui.success("Complete!");
    Ok(0)
}

// ======================================================================
// repo add / list / remove
// ======================================================================

pub fn cmd_repo_add(ctx: &mut Ctx, name: &str, source: &str) -> Result<u8> {
    if name == catalog::BUILTIN_REPO_NAME {
        bail!("'builtin' is reserved for the embedded catalog and cannot be replaced");
    }
    if name == catalog::LOCAL_REPO_NAME {
        bail!(
            "'local' is reserved for the local catalog; use `apkm add <owner/repo|url>` to add apps or choose another repository name"
        );
    }
    if !catalog::id_regex().is_match(name) {
        bail!(
            "invalid repository name '{}': expected lowercase slug [a-z0-9][a-z0-9_-]*",
            name
        );
    }
    let source = source.trim();
    if source.is_empty() {
        bail!("repository URL or path must not be empty");
    }
    let scheme = http::url_scheme(source);
    if matches!(scheme.as_deref(), Some("http")) {
        bail!(
            "repository URLs must use https; http is not allowed (use a local path or file URL for local catalogs): {}",
            source
        );
    }
    if let Some(s) = scheme.as_deref() {
        if s != "https" && s != "file" {
            bail!(
                "unsupported repository URL scheme '{}' in '{}' (expected https URL or a local path)",
                s,
                source
            );
        }
    }
    let is_https = matches!(scheme.as_deref(), Some("https"));
    let stored_source;
    let app_count;
    if is_https {
        let bytes = http::fetch_url_bytes(ctx, source)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| anyhow!("repository document at {} is not valid UTF-8", source))?;
        let cat = catalog::parse_external_catalog(&text)
            .with_context(|| format!("repository '{}' ({})", name, source))?;
        app_count = cat.apps.len();
        crate::util::atomic_write(&ctx.env.repo_cache_path(name), text.as_bytes())?;
        stored_source = source.to_string();
    } else {
        let raw = match scheme.as_deref() {
            Some("file") => {
                let idx = source.find("://").unwrap_or(0);
                let rest = &source[idx + 3..];
                rest.strip_prefix("localhost").unwrap_or(rest)
            }
            _ => source,
        };
        let path = ctx.expand_home(raw);
        let canonical = fs::canonicalize(&path)
            .with_context(|| format!("repository path '{}' not found", path.display()))?;
        let text = fs::read_to_string(&canonical)
            .with_context(|| format!("read repository catalog {}", canonical.display()))?;
        let cat = catalog::parse_external_catalog(&text)
            .with_context(|| format!("repository '{}' ({})", name, canonical.display()))?;
        app_count = cat.apps.len();
        stored_source = canonical.to_string_lossy().into_owned();
    }
    let mut cfg = ctx.config.clone();
    let mut replaced = false;
    for repo in cfg.repos.iter_mut() {
        if repo.name == name {
            repo.url = stored_source.clone();
            replaced = true;
            break;
        }
    }
    if !replaced {
        cfg.repos.push(RepoCfg {
            name: name.to_string(),
            url: stored_source.clone(),
        });
    }
    cfg.save(&ctx.env.config_path)?;
    ctx.config = cfg;
    let verb = if replaced { "Updated" } else { "Added" };
    ctx.ui.data(&format!(
        "{} repository {} ({}): {} apps.",
        verb, name, stored_source, app_count
    ));
    ctx.log(&format!(
        "repo: {} {} ({}), {} apps",
        verb.to_lowercase(),
        name,
        stored_source,
        app_count
    ));
    // Surface duplicate warnings right away.
    if let Ok(set) = catalog::resolve(
        &ctx.config,
        &ctx.env.repos_cache_dir(),
        &ctx.env.local_catalog_path(),
    ) {
        for w in &set.warnings {
            ctx.ui.warn(w);
        }
    }
    Ok(0)
}

pub fn cmd_repo_list(ctx: &mut Ctx) -> Result<u8> {
    let headers = ["NAME", "SOURCE", "APPS"];
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let builtin = catalog::load_builtin()?;
    rows.push(vec![
        Cell::new("builtin"),
        Cell::new("(embedded)"),
        Cell::new(builtin.apps.len().to_string()),
    ]);
    if let Some(local) = catalog::load_local_catalog(&ctx.env.local_catalog_path())? {
        rows.push(vec![
            Cell::new("local"),
            Cell::new("(user)"),
            Cell::new(local.apps.len().to_string()),
        ]);
    }
    let mut warnings = Vec::new();
    for repo in &ctx.config.repos {
        match catalog::load_external_catalog(&repo.name, &repo.url, &ctx.env.repos_cache_dir()) {
            Ok(cat) => rows.push(vec![
                Cell::new(repo.name.as_str()),
                Cell::new(repo.url.as_str()),
                Cell::new(cat.apps.len().to_string()),
            ]),
            Err(e) => {
                warnings.push(format!(
                    "repository '{}': {:#}",
                    repo.name,
                    ctx.redact(&format!("{:#}", e))
                ));
                rows.push(vec![
                    Cell::new(repo.name.as_str()),
                    Cell::new(repo.url.as_str()),
                    Cell::styled("error", Style::Red),
                ]);
            }
        }
    }
    ctx.ui.data_table(&headers, &rows);
    for w in warnings {
        ctx.ui.warn(&w);
    }
    Ok(0)
}

pub fn cmd_repo_remove(ctx: &mut Ctx, name: &str) -> Result<u8> {
    if name == catalog::BUILTIN_REPO_NAME {
        bail!("cannot remove the builtin repository");
    }
    if name == catalog::LOCAL_REPO_NAME {
        if let Some(pos) = ctx
            .config
            .repos
            .iter()
            .position(|r| r.name == catalog::LOCAL_REPO_NAME)
        {
            // Legacy/manual config entry named `local`: remove only that
            // config entry and its cache; never touch local-catalog.json.
            let mut cfg = ctx.config.clone();
            cfg.repos.remove(pos);
            cfg.save(&ctx.env.config_path)?;
            ctx.config = cfg;
            let cache = ctx.env.repo_cache_path(name);
            if cache.exists() {
                let _ = fs::remove_file(&cache);
            }
            ctx.ui.data("Removed repository local.");
            ctx.log("repo: removed legacy config entry local");
            return Ok(0);
        }
        bail!(
            "cannot remove the local catalog with `apkm repo remove`; use `apkm remove <app>` to remove an app from it"
        );
    }
    if !catalog::id_regex().is_match(name) {
        bail!(
            "invalid repository name '{}' (expected lowercase slug [a-z0-9][a-z0-9_-]*)",
            name
        );
    }
    let Some(pos) = ctx.config.repos.iter().position(|r| r.name == name) else {
        bail!("unknown repository '{}'", name);
    };
    let mut cfg = ctx.config.clone();
    cfg.repos.remove(pos);
    cfg.save(&ctx.env.config_path)?;
    ctx.config = cfg;
    let cache = ctx.env.repo_cache_path(name);
    if cache.exists() {
        let _ = fs::remove_file(&cache);
    }
    ctx.ui.data(&format!("Removed repository {}.", name));
    ctx.log(&format!("repo: removed {}", name));
    Ok(0)
}

// ======================================================================
// doctor
// ======================================================================

fn combine_output_text(stdout: &[u8], stderr: &[u8]) -> String {
    let a = String::from_utf8_lossy(stdout);
    let b = String::from_utf8_lossy(stderr);
    if a.trim().is_empty() {
        b.into_owned()
    } else if b.trim().is_empty() {
        a.into_owned()
    } else {
        format!("{}\n{}", a.trim_end(), b.trim_end())
    }
}

fn dline(ui: &mut Ui, ok: bool, name: &str, detail: &str, critical: bool) -> bool {
    let tag = if ok {
        ui.style(Style::Green, "PASS")
    } else {
        ui.style(Style::Red, "FAIL")
    };
    let suffix = if !ok && !critical {
        " (non-critical)"
    } else {
        ""
    };
    ui.data(&format!("[{}] {}: {}{}", tag, name, detail, suffix));
    ok
}

pub fn cmd_doctor(ctx: &mut Ctx) -> Result<u8> {
    let mut critical = 0usize;

    // 1. Version / build.
    dline(
        &mut ctx.ui,
        true,
        "version",
        &format!("apkm {}", env!("CARGO_PKG_VERSION")),
        false,
    );

    // 1b. Self-update target (non-critical: only `apkm self-update` needs it).
    match crate::selfupdate::target_path() {
        Ok(path) => {
            let writable = crate::selfupdate::target_writable(&path);
            let detail = if writable {
                format!("{} (writable)", path.display())
            } else {
                format!(
                    "{} (not writable; `apkm self-update` will ask for a manual copy)",
                    path.display()
                )
            };
            dline(&mut ctx.ui, writable, "self-update", &detail, false);
        }
        Err(e) => {
            let detail = brief(&ctx.redact(&format!("{:#}", e)), 160);
            dline(&mut ctx.ui, false, "self-update", &detail, false);
        }
    }

    // 2. aapt2.
    match ctx.aapt2() {
        None => {
            let detail =
                "aapt2 not found in PATH (install the Termux aapt2 package or set APKM_AAPT2)";
            if !dline(&mut ctx.ui, false, "aapt2", detail, true) {
                critical += 1;
            }
        }
        Some(bin) => {
            let argv = vec![bin.to_string_lossy().into_owned(), "version".to_string()];
            let out = crate::proc::run_simple(
                &argv,
                &crate::proc::RunOpts::new().timeout(Duration::from_secs(15)),
            );
            match out {
                Ok(o)
                    if o.success
                        && !combine_output_text(&o.stdout, &o.stderr).trim().is_empty() =>
                {
                    // `aapt2 version` prints to stderr on Termux; use stdout+stderr.
                    let combined = combine_output_text(&o.stdout, &o.stderr);
                    let v = combined.lines().next().unwrap_or("").trim().to_string();
                    dline(
                        &mut ctx.ui,
                        true,
                        "aapt2",
                        &format!("{} ({})", bin.display(), brief(&v, 70)),
                        true,
                    );
                }
                Ok(o) => {
                    let detail = format!(
                        "{}: `aapt2 version` failed: {}",
                        bin.display(),
                        brief(&ctx.redact(&o.excerpt(120)), 120)
                    );
                    if !dline(&mut ctx.ui, false, "aapt2", &detail, true) {
                        critical += 1;
                    }
                }
                Err(e) => {
                    let detail = format!(
                        "{}: cannot run: {}",
                        bin.display(),
                        brief(&ctx.redact(&format!("{:#}", e)), 120)
                    );
                    if !dline(&mut ctx.ui, false, "aapt2", &detail, true) {
                        critical += 1;
                    }
                }
            }
        }
    }

    // 3. Device info.
    match device::device_info(ctx) {
        Ok(d) => {
            dline(
                &mut ctx.ui,
                true,
                "device",
                &format!("sdk {}, abis {}", d.sdk, d.abis.join(", ")),
                true,
            );
        }
        Err(e) => {
            let detail = brief(&ctx.redact(&format!("{:#}", e)), 160);
            if !dline(&mut ctx.ui, false, "device", &detail, true) {
                critical += 1;
            }
        }
    }

    // 4. pm queries.
    match device::list_packages(ctx) {
        Ok(pkgs) => {
            dline(
                &mut ctx.ui,
                true,
                "pm",
                &format!("{} packages reported", pkgs.len()),
                true,
            );
        }
        Err(e) => {
            let detail = brief(&ctx.redact(&format!("{:#}", e)), 160);
            if !dline(&mut ctx.ui, false, "pm", &detail, true) {
                critical += 1;
            }
        }
    }

    // 5. Backend.
    let setting = ctx.backend_setting();
    if setting == "mock" {
        dline(
            &mut ctx.ui,
            true,
            "backend",
            "mock (configured, test backend)",
            true,
        );
        dline(
            &mut ctx.ui,
            true,
            "rish",
            "not required for mock backend",
            false,
        );
    } else {
        let rish = ctx.rish_path();
        let dex = ctx.config.rish_dex_path(&ctx.env.home);
        let rish_probe = backend::probe_rish_detailed(ctx);
        let rish_ok = rish_probe.ok();
        if rish_ok {
            let dex_ok = dex.is_file();
            let detail = if dex_ok {
                format!("{} (uid 2000, dex {})", rish.display(), dex.display())
            } else {
                format!(
                    "{} (uid 2000, dex missing at {})",
                    rish.display(),
                    dex.display()
                )
            };
            dline(&mut ctx.ui, dex_ok, "rish", &detail, false);
        } else {
            dline(
                &mut ctx.ui,
                false,
                "rish",
                &rish_probe.doctor_detail(),
                false,
            );
        }
        let ghost_ok = if rish_ok {
            backend::probe_ghostlock(ctx)
        } else {
            false
        };
        let su_root = backend::probe_su(ctx);
        let su_pm = if su_root {
            backend::probe_su_pm(ctx)
        } else {
            false
        };
        let diag = backend::BackendDiagnostics::new(rish_probe, ghost_ok, su_root, su_pm);
        let ghostlock_root = ctx.ghostlock_root();
        let ghostlock_status = diag.ghostlock_status(&ghostlock_root);
        dline(&mut ctx.ui, ghost_ok, "ghostlock", &ghostlock_status, false);
        let su_ok = diag.su_ok();
        dline(&mut ctx.ui, su_ok, "su", &diag.su_status(), false);
        dline(
            &mut ctx.ui,
            rish_ok,
            "shizuku",
            &diag.shizuku_status(),
            false,
        );
        let (be_ok, be_detail) = match setting.as_str() {
            "auto" => match diag.auto_kind() {
                Some(kind) => (true, format!("{} (auto)", kind.name())),
                None => (
                    false,
                    "none available (tried ghostlock, su, shizuku)".to_string(),
                ),
            },
            "ghostlock" => (
                rish_ok && ghost_ok,
                format!(
                    "ghostlock (configured{})",
                    if rish_ok && ghost_ok {
                        ""
                    } else {
                        ", probe failed"
                    }
                ),
            ),
            "su" => (
                su_ok,
                format!(
                    "su (configured{})",
                    if su_ok { "" } else { ", probe failed" }
                ),
            ),
            "shizuku" => (
                rish_ok,
                format!(
                    "shizuku (configured{})",
                    if rish_ok { "" } else { ", probe failed" }
                ),
            ),
            other => (false, format!("unknown backend '{}'", other)),
        };
        if !dline(&mut ctx.ui, be_ok, "backend", &be_detail, true) {
            critical += 1;
        }
    }

    // 6. GitHub.
    match http::api_get(ctx, "/rate_limit", None) {
        Ok(resp) if resp.status == 200 => {
            let v: serde_json::Value =
                serde_json::from_slice(&resp.body).unwrap_or(serde_json::Value::Null);
            let core = &v["resources"]["core"];
            let limit = core["limit"].as_i64();
            let remaining = core["remaining"].as_i64();
            let reset = core["reset"].as_i64();
            let tok = if ctx.token.is_some() {
                "token configured (hidden)"
            } else {
                "anonymous"
            };
            let detail = match (remaining, limit) {
                (Some(r), Some(l)) => format!(
                    "{}, rate limit {}/{} (resets {})",
                    tok,
                    r,
                    l,
                    reset.map(iso8601).unwrap_or_else(|| "unknown".to_string())
                ),
                _ => format!("{}, rate limit info unavailable", tok),
            };
            dline(&mut ctx.ui, true, "github", &detail, false);
        }
        Ok(resp) => {
            let msg = format!("{:#}", github::api_error(ctx, &resp, "check rate limit"));
            let detail = brief(&ctx.redact(&msg), 160);
            dline(&mut ctx.ui, false, "github", &detail, false);
        }
        Err(e) => {
            let detail = brief(&ctx.redact(&format!("{:#}", e)), 160);
            dline(&mut ctx.ui, false, "github", &detail, false);
        }
    }

    // 7. Catalog.
    match catalog::load_builtin() {
        Err(e) => {
            let detail = format!("builtin invalid: {}", brief(&format!("{:#}", e), 160));
            if !dline(&mut ctx.ui, false, "catalog", &detail, true) {
                critical += 1;
            }
        }
        Ok(builtin) => match catalog::resolve(
            &ctx.config,
            &ctx.env.repos_cache_dir(),
            &ctx.env.local_catalog_path(),
        ) {
            Ok(set) => {
                let mut repo_fail = false;
                let warnings = set.warnings.clone();
                for w in &warnings {
                    repo_fail = true;
                    dline(&mut ctx.ui, false, "repo", &brief(w, 160), false);
                }
                let n_repos = set.repo_names.len().saturating_sub(1);
                let n_local = set.local.as_ref().map(|c| c.apps.len()).unwrap_or(0);
                let detail = format!(
                    "builtin {} apps, local {} apps, {} repositories, {} apps total{}",
                    builtin.apps.len(),
                    n_local,
                    n_repos,
                    set.apps.len(),
                    if repo_fail {
                        " (some repositories skipped)"
                    } else {
                        ""
                    }
                );
                dline(&mut ctx.ui, !repo_fail, "catalog", &detail, false);
                if set.apps.is_empty() {
                    ctx.ui.data(EMPTY_CATALOG_HINT);
                }
            }
            Err(e) => {
                let detail = brief(&ctx.redact(&format!("{:#}", e)), 160);
                if !dline(&mut ctx.ui, false, "catalog", &detail, true) {
                    critical += 1;
                }
            }
        },
    }

    Ok(if critical > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::parse_rc_marker;

    fn status_entry(version: Option<&str>) -> AvailableApp {
        AvailableApp {
            id: "a".into(),
            package: "com.example.a".into(),
            repo: "o/r".into(),
            origin: "builtin".into(),
            tag: "v1.2.0".into(),
            release_name: None,
            published_at: None,
            html_url: None,
            version: version.map(|s| s.to_string()),
            assets: vec![],
            selected: vec![],
            fetched_at: 0,
            error: None,
        }
    }

    fn inst(vc: i64, vn: Option<&str>) -> InstalledStatus {
        InstalledStatus {
            version_code: vc,
            version_name: vn.map(|s| s.to_string()),
        }
    }

    #[test]
    fn status_rules() {
        let e = status_entry(Some("1.2.0"));
        assert_eq!(
            compute_status(Some(&e), Some(&inst(5, Some("1.1.0")))),
            AppStatus::Upgrade
        );
        assert_eq!(
            compute_status(Some(&e), Some(&inst(5, Some("1.2.0")))),
            AppStatus::Current
        );
        assert_eq!(
            compute_status(Some(&e), Some(&inst(5, Some("1.3.0")))),
            AppStatus::Current
        );
        assert_eq!(
            compute_status(Some(&e), Some(&inst(5, Some("weird")))),
            AppStatus::Unknown
        );
        assert_eq!(
            compute_status(Some(&status_entry(None)), Some(&inst(5, Some("1.0")))),
            AppStatus::Unknown
        );
        assert_eq!(compute_status(Some(&e), None), AppStatus::NotInstalled);
        assert_eq!(
            compute_status(None, Some(&inst(5, Some("1.0")))),
            AppStatus::Unknown
        );
        assert_eq!(compute_status(None, None), AppStatus::NotInstalled);
        let mut err = status_entry(Some("1.2.0"));
        err.error = Some("network".into());
        assert_eq!(
            compute_status(Some(&err), Some(&inst(5, Some("1.0")))),
            AppStatus::Error
        );
        assert_eq!(compute_status(Some(&err), None), AppStatus::Error);
    }

    #[test]
    fn sanitize_asset_names() {
        assert_eq!(sanitize_asset_filename("app.apk", 0), "0-app.apk");
        assert_eq!(
            sanitize_asset_filename("../../evil name.apk", 2),
            "2-evil_name.apk"
        );
        assert_eq!(sanitize_asset_filename("...", 1), "1-asset.apk");
        assert_eq!(
            sanitize_asset_filename("app;rm -rf.apk", 0),
            "0-app_rm_-rf.apk"
        );
    }

    #[test]
    fn brief_truncates() {
        assert_eq!(brief("hello\nworld", 50), "hello world");
        let s = brief(&"x".repeat(200), 20);
        assert!(s.chars().count() <= 20);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn rc_marker_helper_used_for_install_scripts() {
        let (_, rc) = parse_rc_marker("Success\n__APKM_RC=0\n");
        assert_eq!(rc, Some(0));
    }

    fn plan_fixture(
        release_version: &str,
        installed: Option<(i64, &str)>,
    ) -> (CatalogSet, Available, BTreeMap<String, InstalledStatus>) {
        let app = catalog::App {
            id: "a".into(),
            name: "A".into(),
            package: "com.example.a".into(),
            repo: "o/r".into(),
            source: catalog::Source::Github,
            asset: vec!["a.apk".into()],
            exclude: vec![],
            channel: catalog::Channel::Stable,
            version_regex: None,
            cert_sha256: None,
            splits: false,
            enabled: true,
        };
        let builtin = catalog::Catalog {
            schema: 1,
            name: "t".into(),
            apps: vec![app.clone()],
        };
        let set = CatalogSet {
            builtin,
            local: None,
            apps: vec![ResolvedApp {
                app,
                origin: "builtin".into(),
            }],
            warnings: vec![],
            repo_names: vec!["builtin".into()],
        };
        let av = Available {
            schema: 1,
            updated_at: 1,
            apps: BTreeMap::from([(
                "a".to_string(),
                AvailableApp {
                    id: "a".into(),
                    package: "com.example.a".into(),
                    repo: "o/r".into(),
                    origin: "builtin".into(),
                    tag: format!("v{}", release_version),
                    release_name: None,
                    published_at: None,
                    html_url: None,
                    version: Some(release_version.to_string()),
                    assets: vec![],
                    selected: vec![crate::model::AssetInfo {
                        name: "a.apk".into(),
                        size: Some(10),
                        url: "https://github.com/o/r/releases/download/v1/a.apk".into(),
                        digest: None,
                        api_url: None,
                    }],
                    fetched_at: 1,
                    error: None,
                },
            )]),
        };
        let mut installed_map = BTreeMap::new();
        if let Some((vc, vn)) = installed {
            installed_map.insert(
                "com.example.a".to_string(),
                InstalledStatus {
                    version_code: vc,
                    version_name: Some(vn.to_string()),
                },
            );
        }
        (set, av, installed_map)
    }

    #[test]
    fn plan_matches_by_versionname_wording_is_preliminary() {
        // Equal versionName: skip, but never claim "already current".
        let (set, av, inst) = plan_fixture("1.0.0", Some((100, "1.0.0")));
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            false,
            false,
        );
        let item = &plan.items[0];
        let reason = item.skip_reason.as_deref().unwrap();
        assert!(
            reason.contains("versionName matches release; versionCode unknown until download"),
            "{reason}"
        );
        assert!(!reason.contains("already current"), "{reason}");
        assert!(item.action.is_none());

        // Reinstall flag turns it into an action.
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            false,
            true,
        );
        assert_eq!(plan.items[0].action, Some(ActionKind::Reinstall));

        // Installed versionName newer: skip mentions versionName + unknown vc.
        let (set, av, inst) = plan_fixture("1.0.0", Some((100, "2.0.0")));
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            false,
            false,
        );
        let reason = plan.items[0].skip_reason.as_deref().unwrap();
        assert!(
            reason.contains(
                "installed versionName is newer than release; versionCode unknown until download"
            ),
            "{reason}"
        );
        assert!(!reason.contains("already current"), "{reason}");
        // --allow-downgrade schedules the download; runtime decides by versionCode.
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            true,
            false,
        );
        assert_eq!(plan.items[0].action, Some(ActionKind::Downgrade));
        let line = dry_run_line(&plan.items[0]).unwrap();
        assert!(
            line.contains("would downgrade a 2.0.0 -> v1.0.0 (preliminary"),
            "{line}"
        );

        // Upgrade is marked preliminary as well.
        let (set, av, inst) = plan_fixture("1.1.0", Some((100, "1.0.0")));
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            false,
            false,
        );
        assert_eq!(plan.items[0].action, Some(ActionKind::Upgrade));
        let line = dry_run_line(&plan.items[0]).unwrap();
        assert!(
            line.contains("would upgrade a 1.0.0 -> v1.1.0 (preliminary"),
            "{line}"
        );
        assert!(
            line.contains("versionCode verified after download"),
            "{line}"
        );

        // Unknown versionName -> Verify, runtime decides by versionCode.
        let (set, av, inst) = plan_fixture("1.1.0", Some((100, "nightly")));
        let plan = build_plan(
            &set,
            Some(&av),
            &inst,
            &TargetSpec::AllEnabled,
            false,
            false,
            false,
        );
        assert_eq!(plan.items[0].action, Some(ActionKind::Verify));
        let line = dry_run_line(&plan.items[0]).unwrap();
        assert!(
            line.contains("unknown version; will verify after download"),
            "{line}"
        );
    }

    #[test]
    fn dry_run_transaction_is_plain_even_on_color_tty() {
        let base = std::env::temp_dir().join(format!(
            "apkm-dryrun-tty-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        std::fs::create_dir_all(base.join("data")).unwrap();
        std::fs::write(
            base.join("data/mock_device.json"),
            r#"{"sdk":36,"abis":["arm64-v8a"],"packages":{}}"#,
        )
        .unwrap();
        // Builtin catalog is empty: provide one external app so the plan is
        // non-empty and exercises the dry-run path.
        let catalog_path = base.join("catalog.json");
        std::fs::write(
            &catalog_path,
            r#"{"schema":1,"name":"test","apps":[{"id":"a","name":"A","package":"com.example.a","repo":"o/r","asset":["a.apk"],"channel":"stable"}]}"#,
        )
        .unwrap();
        let mut config = crate::config::Config::default();
        config.repos.push(crate::config::RepoCfg {
            name: "test".into(),
            url: catalog_path.to_string_lossy().into_owned(),
        });
        let mut env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        env.backend_override = Some("mock".into());
        let (ui, buf) = Ui::for_test(crate::ui::UiOpts {
            tty: true,
            color: true,
            interactive: false,
            width: 100,
            ..crate::ui::UiOpts::plain()
        });
        let mut ctx = Ctx::new(env, config, ui);
        let code =
            run_transaction(&mut ctx, TargetSpec::AllEnabled, false, true, false, false).unwrap();
        let out = buf.contents();
        assert!(out.contains("Resolving apps..."), "{out:?}");
        assert!(out.contains("Dry run: no changes made."), "{out:?}");
        assert!(
            !out.contains('\u{1b}'),
            "dry-run on TTY must not contain ANSI: {out:?}"
        );
        assert!(!out.contains('\r'), "dry-run must not contain CR: {out:?}");
        assert_eq!(code, 1, "no release cache yet -> resolution errors");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remove_uninstall_decision_matrix() {
        assert_eq!(
            remove_uninstall_decision(true, false, false),
            RemoveUninstallDecision::Uninstall
        );
        assert_eq!(
            remove_uninstall_decision(true, true, true),
            RemoveUninstallDecision::Uninstall
        );
        assert_eq!(
            remove_uninstall_decision(false, true, true),
            RemoveUninstallDecision::Keep
        );
        assert_eq!(
            remove_uninstall_decision(false, false, false),
            RemoveUninstallDecision::Keep
        );
        assert_eq!(
            remove_uninstall_decision(false, false, true),
            RemoveUninstallDecision::Ask
        );
    }

    #[test]
    fn keep_data_effective_choice_matrix_and_prompts() {
        // Flags and non-interactive defaults never print the menu.
        let (mut ui, buf) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut empty = std::io::Cursor::new(b"");
        assert!(keep_data_effective(
            &mut ui,
            "com.example.app",
            true,
            false,
            false,
            true,
            &mut empty
        )
        .unwrap());
        assert!(!keep_data_effective(
            &mut ui,
            "com.example.app",
            false,
            true,
            false,
            true,
            &mut empty
        )
        .unwrap());
        assert!(keep_data_effective(
            &mut ui,
            "com.example.app",
            false,
            false,
            true,
            true,
            &mut empty
        )
        .unwrap());
        assert!(keep_data_effective(
            &mut ui,
            "com.example.app",
            false,
            false,
            false,
            false,
            &mut empty
        )
        .unwrap());
        assert!(buf.contents().is_empty(), "{:?}", buf.contents());
        assert!(keep_data_effective(
            &mut ui,
            "com.example.app",
            true,
            true,
            false,
            true,
            &mut empty
        )
        .is_err());

        let expected_menu = "Uninstall com.example.app\n  \
             1) Uninstall the app and delete its data\n  \
             2) Uninstall the app only, keep its data\n\
             Choose [1-2] [2]: ";
        for (input, want_keep) in [
            ("\n", true),
            ("2\n", true),
            ("1\n", false),
            ("9\n1\n", false),
        ] {
            let (mut ui, buf) = Ui::for_test(crate::ui::UiOpts::plain());
            let mut r = std::io::Cursor::new(input.as_bytes());
            let keep = keep_data_effective(
                &mut ui,
                "com.example.app",
                false,
                false,
                false,
                true,
                &mut r,
            )
            .unwrap();
            assert_eq!(keep, want_keep, "{input:?}");
            let out = buf.contents();
            assert!(out.starts_with(expected_menu), "{out:?}");
            if input.starts_with('9') {
                assert!(
                    out.contains("Invalid selection '9'; enter a number from 1 to 2\n"),
                    "{out:?}"
                );
            }
        }
        let (mut ui, _buf) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut eof = std::io::Cursor::new(b"");
        let err = keep_data_effective(
            &mut ui,
            "com.example.app",
            false,
            false,
            false,
            true,
            &mut eof,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("data selection aborted (no input)"));
    }

    #[test]
    fn signature_mismatch_warning_logs_unreadable_installed_cert() {
        let base = std::env::temp_dir().join(format!(
            "apkm-signature-log-test-{}-{}",
            std::process::id(),
            crate::util::random_hex(4)
        ));
        std::fs::create_dir_all(base.join("data")).unwrap();
        std::fs::write(
            base.join("data/mock_device.json"),
            r#"{"sdk":36,"abis":["arm64-v8a"],"packages":{"com.example.nocert":{"version_code":1,"version_name":"1.0","cert_sha256":null,"base_apk":null,"splits":[]}}}"#,
        )
        .unwrap();
        let mut env = crate::context::Env::for_test(
            base.join("home"),
            base.join("data"),
            base.join("config.json"),
        );
        env.backend_override = Some("mock".into());
        let (ui, _) = Ui::for_test(crate::ui::UiOpts::plain());
        let ctx = Ctx::new(env, crate::config::Config::default(), ui);
        let app = catalog::App {
            id: "nocert".into(),
            name: "NoCert".into(),
            package: "com.example.nocert".into(),
            repo: "o/r".into(),
            source: catalog::Source::Github,
            asset: vec!["a.apk".into()],
            exclude: vec![],
            channel: catalog::Channel::Stable,
            version_regex: None,
            cert_sha256: Some("ab".repeat(32)),
            splits: false,
            enabled: true,
        };
        let set = CatalogSet {
            builtin: catalog::Catalog {
                schema: 1,
                name: "builtin".into(),
                apps: vec![],
            },
            local: None,
            apps: vec![ResolvedApp {
                app,
                origin: "local".into(),
            }],
            warnings: vec![],
            repo_names: vec!["builtin".into()],
        };
        let packages = device::list_packages(&ctx).unwrap();
        let warnings = signature_mismatch_warnings(&ctx, &set, &packages);
        assert!(warnings.is_empty(), "{warnings:?}");
        let log = std::fs::read_to_string(ctx.env.log_path()).unwrap_or_default();
        assert!(
            log.contains("warning: cannot read installed certificate for com.example.nocert:"),
            "{log}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remove_prompt_and_asset_menu_parse_answers() {
        let (mut ui, _buf) = Ui::for_test(crate::ui::UiOpts {
            tty: true,
            interactive: true,
            ..crate::ui::UiOpts::plain()
        });
        let mut yes = std::io::Cursor::new(b"y\n");
        assert!(ui.confirm("Also uninstall pkg? [y/N] ", &mut yes));
        let mut no = std::io::Cursor::new(b"n\n");
        assert!(!ui.confirm("Also uninstall pkg? [y/N] ", &mut no));
        let mut default = std::io::Cursor::new(b"\n");
        assert!(!ui.confirm("Also uninstall pkg? [y/N] ", &mut default));

        let target = AddTarget {
            source: catalog::Source::Github,
            repo: "o/r".into(),
            asset_hint: None,
        };
        let release = Release {
            tag_name: "v1.0.0".into(),
            name: None,
            published_at: None,
            prerelease: false,
            html_url: None,
            assets: vec![],
        };
        let items = vec![
            crate::model::AssetInfo {
                name: "a.apk".into(),
                size: Some(10),
                url: "https://github.com/o/r/releases/download/v1/a.apk".into(),
                digest: None,
                api_url: None,
            },
            crate::model::AssetInfo {
                name: "b.apk".into(),
                size: None,
                url: "https://github.com/o/r/releases/download/v1/b.apk".into(),
                digest: None,
                api_url: None,
            },
        ];
        let (mut ui, buf) = Ui::for_test(crate::ui::UiOpts::plain());
        let mut enter = std::io::Cursor::new(b"\n");
        let picked = select_from_menu(&mut ui, &items, &mut enter, &target, &release).unwrap();
        assert_eq!(picked.name, "a.apk");
        let mut invalid_then_two = std::io::Cursor::new(b"x\n9\n2\n");
        let picked =
            select_from_menu(&mut ui, &items, &mut invalid_then_two, &target, &release).unwrap();
        assert_eq!(picked.name, "b.apk");
        assert!(buf.contents().contains("Invalid selection 'x'"));
        let mut eof = std::io::Cursor::new(b"");
        assert!(select_from_menu(&mut ui, &items, &mut eof, &target, &release).is_err());
    }
}
