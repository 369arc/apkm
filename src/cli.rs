//! Command line definition (clap derive).

use clap::{ArgAction, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "apkm",
    version,
    about = "APK Package Manager for Android/Termux",
    long_about = "Manage APK installs/upgrades from configurable catalogs of GitHub and GitLab releases on Android/Termux.",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Verbose output (debug details)
    #[arg(short = 'v', long, global = true, action = ArgAction::Count)]
    pub verbose: u8,
    /// Only errors and the final summary
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,
    /// Assume yes for confirmation prompts
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
    /// Disable ANSI colors (same as NO_COLOR=1)
    #[arg(long, global = true)]
    pub no_color: bool,
    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Refresh release data for all enabled catalog apps
    Update,
    /// Show available updates from the cached release data
    Check,
    /// List all catalog apps with installed/available versions and status
    List,
    /// Show details for one app (id or package name)
    Info { app: String },
    /// Upgrade installed apps (default: all enabled catalog apps)
    Upgrade {
        /// App ids or package names (default: all enabled apps)
        apps: Vec<String>,
        /// Show the plan without downloading or installing
        #[arg(long)]
        dry_run: bool,
        /// Allow installing a release older than the installed version
        #[arg(long)]
        allow_downgrade: bool,
        /// Reinstall even when the versionCode is unchanged
        #[arg(long)]
        reinstall: bool,
    },
    /// Install a catalog app (or upgrade it when already installed)
    Install {
        /// App id or package name
        app: String,
        /// Reinstall even when the versionCode is unchanged
        #[arg(long)]
        reinstall: bool,
        /// Allow installing a release older than the installed version
        #[arg(long)]
        allow_downgrade: bool,
    },
    /// Remove an app entry from the local catalog (optionally uninstall it)
    Remove {
        /// App id or package name (from the local catalog)
        app: String,
        /// Also uninstall the app from the device without asking
        #[arg(long)]
        uninstall: bool,
        /// Keep app data and cache when uninstalling (-k)
        #[arg(long, conflicts_with = "delete_data")]
        keep_data: bool,
        /// Delete app data and cache when uninstalling (default: keep)
        #[arg(long, conflicts_with = "keep_data")]
        delete_data: bool,
    },
    /// Uninstall an app from the device without touching catalogs
    Uninstall {
        /// App id or package name
        app: String,
        /// Keep app data and cache (-k)
        #[arg(long, conflicts_with = "delete_data")]
        keep_data: bool,
        /// Delete app data and cache (default: keep)
        #[arg(long, conflicts_with = "keep_data")]
        delete_data: bool,
    },
    /// Roll back an app to a previously backed up APK
    Rollback {
        /// App id or package name
        app: String,
        /// Backup versionCode to install (default: most recent backup)
        #[arg(long)]
        to: Option<i64>,
    },
    /// Add an app from a GitHub/GitLab repository to the local catalog
    Add {
        /// Repository: owner/repo, GitHub/GitLab URL, or release asset URL
        target: String,
        /// Asset glob to select from the release (default: auto-detect/select)
        #[arg(long)]
        asset: Option<String>,
        /// App id (default: derived from the APK label or repository name)
        #[arg(long)]
        id: Option<String>,
        /// App display name (default: APK label or repository name)
        #[arg(long)]
        name: Option<String>,
        /// Release channel to follow: stable or prerelease
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Install or upgrade the app immediately after adding it
        #[arg(long)]
        install: bool,
        /// Add the entry even if the installed app has a different certificate
        #[arg(long)]
        force: bool,
        /// With --install: reinstall even if the versionCode is unchanged
        #[arg(long)]
        reinstall: bool,
        /// With --install: allow installing an older versionCode
        #[arg(long)]
        allow_downgrade: bool,
    },

    /// Manage external catalog repositories
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
    /// Check environment, tools, device access, backend and GitHub connectivity
    Doctor,
    /// Update apkm itself from the latest GitHub release
    SelfUpdate {
        /// Only check whether an update is available; do not download or replace
        #[arg(long)]
        check: bool,
        /// Replace the binary even if the latest release is not newer
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum RepoCmd {
    /// Add (or refresh) an external catalog repository (URL or local path)
    Add { name: String, url: String },
    /// List builtin and configured repositories
    List,
    /// Remove an external repository
    Remove { name: String },
}

/// Whether a command mutates apkm data/device state and therefore needs the
/// exclusive data lock. `upgrade --dry-run` is read-only and takes no lock.
pub fn is_mutating(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Update => true,
        Cmd::SelfUpdate { check, .. } => !check,
        Cmd::Upgrade { dry_run, .. } => !dry_run,
        Cmd::Install { .. }
        | Cmd::Remove { .. }
        | Cmd::Uninstall { .. }
        | Cmd::Rollback { .. }
        | Cmd::Add { .. } => true,
        Cmd::Repo {
            cmd: RepoCmd::Add { .. } | RepoCmd::Remove { .. },
        } => true,
        Cmd::Check | Cmd::List | Cmd::Info { .. } | Cmd::Doctor => false,
        Cmd::Repo { cmd: RepoCmd::List } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cmd {
        Cli::parse_from(std::iter::once("apkm").chain(args.iter().copied())).command
    }

    #[test]
    fn mutating_predicate() {
        assert!(is_mutating(&parse(&["update"])));
        assert!(is_mutating(&parse(&["upgrade"])));
        assert!(is_mutating(&parse(&["upgrade", "foo"])));
        assert!(!is_mutating(&parse(&["upgrade", "--dry-run"])));
        assert!(!is_mutating(&parse(&["upgrade", "foo", "--dry-run"])));
        assert!(is_mutating(&parse(&["install", "foo"])));
        assert!(is_mutating(&parse(&["remove", "foo"])));
        assert!(is_mutating(&parse(&["remove", "foo", "--uninstall"])));
        assert!(is_mutating(&parse(&["uninstall", "foo"])));
        assert!(is_mutating(&parse(&["rollback", "foo"])));
        assert!(is_mutating(&parse(&["add", "owner/repo"])));
        assert!(is_mutating(&parse(&["add", "owner/repo", "--install"])));
        assert!(is_mutating(&parse(&["repo", "add", "x", "/tmp/x.json"])));
        assert!(is_mutating(&parse(&["repo", "remove", "x"])));
        assert!(!is_mutating(&parse(&["repo", "list"])));
        assert!(!is_mutating(&parse(&["check"])));
        assert!(!is_mutating(&parse(&["list"])));
        assert!(!is_mutating(&parse(&["info", "foo"])));
        assert!(!is_mutating(&parse(&["doctor"])));
        assert!(is_mutating(&parse(&["self-update"])));
        assert!(is_mutating(&parse(&["self-update", "--force"])));
        assert!(!is_mutating(&parse(&["self-update", "--check"])));
    }
}
