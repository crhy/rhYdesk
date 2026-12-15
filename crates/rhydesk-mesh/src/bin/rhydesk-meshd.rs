//! `rhydesk-meshd`: the owner PC side of the optional managed mesh (task rd18).
//!
//! Off by default and explicit only: running a subcommand is the opt-in.
//!
//!     rhydesk-meshd verify <binary>
//!     rhydesk-meshd policy --directory <dir> --out <file>
//!     rhydesk-meshd owner --binary <path> --data-dir <dir> \
//!         --server-url <url> --directory <dir> [--listen <addr>]
//!
//! `owner` verifies the pinned binary, writes the configuration, the
//! default-deny policy from the rhYdesk directory and the settings record,
//! then replaces itself with `headscale serve` so signals (SIGHUP reloads the
//! policy) reach the server directly.

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;

use rhydesk_mesh::config::OwnerConfig;
use rhydesk_mesh::pin::{verify_binary, HEADSCALE_VERSION};
use rhydesk_mesh::policy::policy_for_directory;
use rhydesk_mesh::service::write_owner_files;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rhydesk-meshd: {message}");
            ExitCode::from(1)
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let (command, rest) = args.split_first().ok_or_else(|| usage().to_string())?;
    match command.as_str() {
        "verify" => run_verify(rest),
        "policy" => run_policy(rest),
        "owner" => run_owner(rest),
        "" | "help" | "-h" | "--help" => {
            print!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn usage() -> &'static str {
    "usage:\n  rhydesk-meshd verify <binary>\n  rhydesk-meshd policy --directory <dir> --out <file>\n  rhydesk-meshd owner --binary <path> --data-dir <dir> --server-url <url> --directory <dir> [--listen <addr>]\n"
}

fn flag_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    let value = args
        .get(*index + 1)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))?;
    *index += 2;
    Ok(value)
}

fn run_verify(args: &[String]) -> Result<(), String> {
    let binary = args
        .first()
        .ok_or_else(|| "verify needs the binary path".to_string())?;
    verify_binary(&PathBuf::from(binary), rhydesk_mesh::HEADSCALE_SHA256)
        .map_err(|error| error.to_string())?;
    println!("verified {binary} ({HEADSCALE_VERSION})");
    Ok(())
}

fn run_policy(args: &[String]) -> Result<(), String> {
    let mut index = 0;
    let mut directory: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    while index < args.len() {
        match args[index].as_str() {
            "--directory" => {
                directory = Some(PathBuf::from(flag_value(args, &mut index, "--directory")?))
            }
            "--out" => out = Some(PathBuf::from(flag_value(args, &mut index, "--out")?)),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    let directory = directory.ok_or_else(|| "--directory is required".to_string())?;
    let out = out.ok_or_else(|| "--out is required".to_string())?;
    let policy = policy_for_directory(&directory).map_err(|error| error.to_string())?;
    std::fs::write(&out, policy).map_err(|error| error.to_string())?;
    println!("policy written to {}", out.display());
    Ok(())
}

fn run_owner(args: &[String]) -> Result<(), String> {
    let mut index = 0;
    let mut binary: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut server_url: Option<String> = None;
    let mut directory: Option<PathBuf> = None;
    let mut listen: Option<String> = None;
    while index < args.len() {
        match args[index].as_str() {
            "--binary" => binary = Some(PathBuf::from(flag_value(args, &mut index, "--binary")?)),
            "--data-dir" => {
                data_dir = Some(PathBuf::from(flag_value(args, &mut index, "--data-dir")?))
            }
            "--server-url" => server_url = Some(flag_value(args, &mut index, "--server-url")?),
            "--directory" => {
                directory = Some(PathBuf::from(flag_value(args, &mut index, "--directory")?))
            }
            "--listen" => listen = Some(flag_value(args, &mut index, "--listen")?),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    let binary = binary.ok_or_else(|| "--binary is required".to_string())?;
    let data_dir = data_dir.ok_or_else(|| "--data-dir is required".to_string())?;
    let server_url = server_url.ok_or_else(|| "--server-url is required".to_string())?;
    let directory = directory.ok_or_else(|| "--directory is required".to_string())?;

    verify_binary(&binary, rhydesk_mesh::HEADSCALE_SHA256).map_err(|error| error.to_string())?;
    let mut config = OwnerConfig::new(server_url, data_dir);
    if let Some(listen) = listen {
        config.listen_addr = listen;
    }
    let setup = write_owner_files(&config, &directory).map_err(|error| error.to_string())?;
    println!("owner setup written: {}", setup.config_path.display());
    println!("policy: {}", setup.policy_path.display());

    // On Unix the owner replaces this process with `headscale serve` so SIGHUP
    // reloads the policy directly; elsewhere it runs as a child and reports its
    // exit.
    #[cfg(unix)]
    {
        let error = std::process::Command::new(&binary)
            .arg("serve")
            .arg("-c")
            .arg(&setup.config_path)
            .exec();
        Err(format!("could not run the owner: {error}"))
    }
    #[cfg(not(unix))]
    {
        let status = std::process::Command::new(&binary)
            .arg("serve")
            .arg("-c")
            .arg(&setup.config_path)
            .status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("the owner exited with {status}")),
            Err(error) => Err(format!("could not run the owner: {error}")),
        }
    }
}
