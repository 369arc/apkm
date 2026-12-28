//! Print signing certificate SHA-256 (and aapt2 badging when available) for APK files.
//!
//! Usage: cargo run --example cert -- <file.apk> [more.apk ...]

use std::path::PathBuf;
use std::process::ExitCode;

use apkpm::apk::run_aapt2_badging;
use apkpm::config::Config;
use apkpm::context::{Ctx, Env};
use apkpm::signing;
use apkpm::ui::{Ui, UiOpts};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: cert <apk> [apk ...]");
        return ExitCode::from(2);
    }
    let mut env = match Env::from_process() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {:#}", e);
            return ExitCode::from(1);
        }
    };
    // Keep data/config paths away from the real user directories.
    let tmp = std::env::temp_dir().join(format!("apkpm-cert-example-{}", std::process::id()));
    env.data_dir = tmp.join("data");
    env.config_path = tmp.join("config.json");
    let ctx = Ctx::new(
        env,
        Config::default(),
        Ui::new(Box::new(std::io::sink()), UiOpts::plain()),
    );

    let mut rc = 0;
    for arg in args {
        let path = PathBuf::from(&arg);
        println!("{}", path.display());
        match signing::cert_sha256_from_file(&path) {
            Ok(cert) => println!("  cert_sha256: {}", cert),
            Err(e) => {
                println!("  cert_sha256: ERROR: {:#}", e);
                rc = 1;
                continue;
            }
        }
        match run_aapt2_badging(&ctx, &path) {
            Ok(b) => {
                println!("  package: {}", b.package);
                println!("  version_code: {}", b.version_code);
                if let Some(vn) = &b.version_name {
                    println!("  version_name: {}", vn);
                }
            }
            Err(_) => {
                println!("  package: (aapt2 unavailable)");
                println!("  version_code: (aapt2 unavailable)");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    ExitCode::from(rc)
}
