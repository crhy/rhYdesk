//! `rhydesk-meshd`: the owner PC side of the optional managed mesh (task rd18).
//!
//! Off by default and explicit only: running a subcommand is the opt-in.
//!
//!     rhydesk-meshd verify <binary>
//!     rhydesk-meshd check --binary <path> --data-dir <dir> \
//!         [--server-url <url> | --public-host <name>] [--directory <dir>]
//!     rhydesk-meshd policy --directory <dir> --out <file>
//!     rhydesk-meshd owner --binary <path> --data-dir <dir> \
//!         --server-url <url> --directory <dir> [--listen <addr>]
//!     rhydesk-meshd owner --binary <path> --data-dir <dir> \
//!         --public-host <name> --directory <dir>
//!     rhydesk-meshd invite-member --name <n> --binary <path> --data-dir <dir>
//!
//! `owner` verifies the pinned binary, runs the `check` prerequisite checks
//! before writing anything, writes the configuration, the default-deny policy
//! from the rhYdesk directory and the settings record, then runs `headscale
//! serve` and stays beside it: grants, revocations and pairing windows reach
//! the policy within a second (issue #29), and signals are passed on to the
//! server.
//!
//! With `--public-host <name>` (task rd38) the owner serves from anywhere
//! under that name: Let's Encrypt TLS-ALPN-01 on 0.0.0.0:443, STUN on
//! 0.0.0.0:3478, embedded DERP only.
//!
//! `invite-member` creates one single-use preauth key (12 h) for a member
//! through the headscale CLI on the owner's unix socket and prints the exact
//! command the member runs to enroll.

use std::path::PathBuf;
use std::process::ExitCode;

use rhydesk_mesh::config::OwnerConfig;
use rhydesk_mesh::pin::{verify_binary, HEADSCALE_VERSION};
use rhydesk_mesh::policy::policy_for_directory;
use rhydesk_mesh::prereq::{check_owner_inputs, format_problems};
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
        "check" => run_check(rest),
        "policy" => run_policy(rest),
        "owner" => run_owner(rest),
        "invite-member" => run_invite_member(rest),
        "" | "help" | "-h" | "--help" => {
            print!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn usage() -> &'static str {
    "usage:\n  rhydesk-meshd verify <binary>\n  rhydesk-meshd check --binary <path> --data-dir <dir> [--server-url <url> | --public-host <name>] [--directory <dir>]\n  rhydesk-meshd policy --directory <dir> --out <file>\n  rhydesk-meshd owner --binary <path> --data-dir <dir> --server-url <url> --directory <dir> [--listen <addr>]\n  rhydesk-meshd owner --binary <path> --data-dir <dir> --public-host <name> --directory <dir>\n  rhydesk-meshd invite-member --name <n> --binary <path> --data-dir <dir>\n"
}

/// The prerequisite checks of the owner setup (issue #30): every missing
/// piece with its fix, so a fresh install knows what to do before `owner`
/// starts. Exit 1 lists the problems; exit 0 means the owner can run.
fn run_check(args: &[String]) -> Result<(), String> {
    let inputs = parse_owner_inputs(args)?;
    let problems = check_owner_inputs(
        &inputs.binary,
        &inputs.data_dir,
        inputs.server_url.as_deref(),
        inputs.public_host.as_deref(),
        inputs.directory.as_deref(),
        rhydesk_mesh::HEADSCALE_SHA256,
    );
    if problems.is_empty() {
        println!("owner setup prerequisites are met");
        return Ok(());
    }
    Err(format!(
        "owner setup is not ready:\n{}",
        format_problems(&problems)
    ))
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

/// The owner inputs both `check` and `owner` parse: the pinned binary, the
/// data directory, the enroll URL or the public name, the rhYdesk directory
/// and the optional listen override. The mode rules live here too, so `check`
/// and `owner` never disagree about what the inputs mean.
#[derive(Debug)]
struct OwnerInputs {
    binary: PathBuf,
    data_dir: PathBuf,
    server_url: Option<String>,
    public_host: Option<String>,
    directory: Option<PathBuf>,
    listen: Option<String>,
}

fn parse_owner_inputs(args: &[String]) -> Result<OwnerInputs, String> {
    let mut index = 0;
    let mut binary: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut server_url: Option<String> = None;
    let mut directory: Option<PathBuf> = None;
    let mut listen: Option<String> = None;
    let mut public_host: Option<String> = None;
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
            "--public-host" => public_host = Some(flag_value(args, &mut index, "--public-host")?),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    let binary = binary.ok_or_else(|| "--binary is required".to_string())?;
    let data_dir = data_dir.ok_or_else(|| "--data-dir is required".to_string())?;
    // Public mode derives the enroll URL and the listener from the owner's
    // own name (task rd38); mixing it with the loopback inputs is a mistake,
    // never a silent override.
    if public_host.is_some() && server_url.is_some() {
        return Err("--public-host derives the server URL; drop --server-url".to_string());
    }
    if public_host.is_some() && listen.is_some() {
        return Err("--public-host listens on 0.0.0.0:443; drop --listen".to_string());
    }
    if public_host.is_none() && server_url.is_none() {
        return Err("--server-url or --public-host is required".to_string());
    }
    Ok(OwnerInputs {
        binary,
        data_dir,
        server_url,
        public_host,
        directory,
        listen,
    })
}

fn run_owner(args: &[String]) -> Result<(), String> {
    let inputs = parse_owner_inputs(args)?;
    let directory = inputs
        .directory
        .ok_or_else(|| "--directory is required".to_string())?;
    // The prerequisite checks run before anything is written (issue #30): a
    // fresh install fails here with the fix for each missing piece instead of
    // a raw headscale error after the configuration is already on disk.
    let problems = check_owner_inputs(
        &inputs.binary,
        &inputs.data_dir,
        inputs.server_url.as_deref(),
        inputs.public_host.as_deref(),
        Some(&directory),
        rhydesk_mesh::HEADSCALE_SHA256,
    );
    if !problems.is_empty() {
        return Err(format!(
            "owner setup is not ready:\n{}",
            format_problems(&problems)
        ));
    }
    verify_binary(&inputs.binary, rhydesk_mesh::HEADSCALE_SHA256)
        .map_err(|error| error.to_string())?;
    let mut config = if let Some(host) = inputs.public_host {
        OwnerConfig::public(host, inputs.data_dir)
    } else {
        let server_url = inputs
            .server_url
            .ok_or_else(|| "--server-url is required".to_string())?;
        OwnerConfig::new(server_url, inputs.data_dir)
    };
    if let Some(listen) = inputs.listen {
        config.listen_addr = listen;
    }
    let setup = write_owner_files(&config, &directory, &inputs.binary)
        .map_err(|error| error.to_string())?;
    println!("owner setup written: {}", setup.config_path.display());
    println!("policy: {}", setup.policy_path.display());

    // On Unix the owner keeps the policy current while the server runs;
    // elsewhere it runs as a child and reports its exit.
    #[cfg(unix)]
    {
        let mut follower = rhydesk_mesh::owner::PolicyFollower::new(
            &directory,
            &setup.policy_path,
            std::sync::Arc::new(rhydesk_directory::SystemClock),
        );
        match rhydesk_mesh::owner::run(
            &inputs.binary,
            &setup.config_path,
            rhydesk_mesh::HEADSCALE_SHA256,
            &mut follower,
        ) {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("the owner exited with {status}")),
            Err(error) => Err(format!("could not run the owner: {error}")),
        }
    }
    #[cfg(not(unix))]
    {
        let status = std::process::Command::new(&inputs.binary)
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

fn run_invite_member(args: &[String]) -> Result<(), String> {
    let mut index = 0;
    let mut name: Option<String> = None;
    let mut binary: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    while index < args.len() {
        match args[index].as_str() {
            "--name" => name = Some(flag_value(args, &mut index, "--name")?),
            "--binary" => binary = Some(PathBuf::from(flag_value(args, &mut index, "--binary")?)),
            "--data-dir" => {
                data_dir = Some(PathBuf::from(flag_value(args, &mut index, "--data-dir")?))
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    let name = name.ok_or_else(|| "--name is required".to_string())?;
    let binary = binary.ok_or_else(|| "--binary is required".to_string())?;
    let data_dir = data_dir.ok_or_else(|| "--data-dir is required".to_string())?;
    // The owner setup wrote the configuration; the headscale CLI reads its
    // unix socket and enroll URL from it (task rd38).
    let config = data_dir.join("config.yaml");
    if !config.is_file() {
        return Err(format!(
            "{} not found - run the owner setup first",
            config.display()
        ));
    }
    // Task rf11 step 4: the invite is minted on the server that is actually
    // running. When a headscale runs from another configuration serving
    // another server, refuse with both named instead of minting keys for a
    // server nobody uses.
    rhydesk_mesh::check_running_owner(&config).map_err(|error| error.to_string())?;
    let command =
        rhydesk_mesh::invite_member(&binary, &config, &name, rhydesk_mesh::HEADSCALE_SHA256)
            .map_err(|error| error.to_string())?;
    println!("{command}");
    Ok(())
}
