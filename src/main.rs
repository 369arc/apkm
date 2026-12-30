use std::process::ExitCode;

use clap::Parser;

use apkm::cli::{Cli, Cmd, RepoCmd};
use apkm::config::Config;
use apkm::context::{Ctx, Env};
use apkm::lock::FileLock;
use apkm::ops;
use apkm::selfupdate;
use apkm::ui::{self, Ui};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {:#}", e);
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<u8> {
    let opts = ui::detect_opts(cli.no_color, cli.quiet, cli.verbose > 0);
    let ui = Ui::new(Box::new(std::io::stdout()), opts);
    let env = Env::from_process()?;
    let config = Config::load(&env.config_path)?;
    let mut ctx = Ctx::new(env, config, ui);
    ctx.assume_yes = cli.yes;

    let mutating = apkm::cli::is_mutating(&cli.command);
    let _lock = if mutating {
        Some(FileLock::acquire(&ctx.env.lock_path())?)
    } else {
        None
    };

    match cli.command {
        Cmd::Update => ops::cmd_update(&mut ctx),
        Cmd::Check => ops::cmd_check(&mut ctx),
        Cmd::List => ops::cmd_list(&mut ctx),
        Cmd::Info { app } => ops::cmd_info(&mut ctx, &app),
        Cmd::Upgrade {
            apps,
            dry_run,
            allow_downgrade,
            reinstall,
        } => ops::cmd_upgrade(&mut ctx, &apps, dry_run, allow_downgrade, reinstall),
        Cmd::Install {
            app,
            reinstall,
            allow_downgrade,
        } => ops::cmd_install(&mut ctx, &app, reinstall, allow_downgrade),
        Cmd::Remove {
            app,
            uninstall,
            keep_data,
            delete_data,
        } => ops::cmd_remove(&mut ctx, &app, uninstall, keep_data, delete_data),
        Cmd::Uninstall {
            app,
            keep_data,
            delete_data,
        } => ops::cmd_uninstall(&mut ctx, &app, keep_data, delete_data),
        Cmd::Rollback { app, to } => ops::cmd_rollback(&mut ctx, &app, to),
        Cmd::Add {
            target,
            asset,
            id,
            name,
            channel,
            install,
            force,
            reinstall,
            allow_downgrade,
        } => ops::cmd_add(
            &mut ctx,
            &target,
            &ops::AddOptions {
                asset: asset.as_deref(),
                id: id.as_deref(),
                name: name.as_deref(),
                channel: &channel,
                install,
                force,
                reinstall,
                allow_downgrade,
            },
        ),
        Cmd::Repo {
            cmd: RepoCmd::Add { name, url },
        } => ops::cmd_repo_add(&mut ctx, &name, &url),
        Cmd::Repo { cmd: RepoCmd::List } => ops::cmd_repo_list(&mut ctx),
        Cmd::Repo {
            cmd: RepoCmd::Remove { name },
        } => ops::cmd_repo_remove(&mut ctx, &name),
        Cmd::Doctor => ops::cmd_doctor(&mut ctx),
        Cmd::SelfUpdate { check, force } => selfupdate::cmd_self_update(&mut ctx, check, force),
    }
}
