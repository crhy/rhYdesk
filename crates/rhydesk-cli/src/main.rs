//! The `rhydesk` binary: a hand-written argument parser over the CLI commands.
//! No third-party CLI framework; the verbs are few and the flags are fixed.

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rhydesk_cli::{
    claimant_name, data_dir, local_hostname, run_access, run_add, run_connect, run_init, run_list,
    run_mesh_join, run_mesh_leave, run_mesh_status, run_receipt, run_revoke, run_route_add,
    run_route_list, run_route_remove, run_share, run_status, run_unattended, AddOptions, CliError,
    ConnectOptions, ReceiptOptions, ShareOptions, StatusOptions, UnattendedChange, DEFAULT_PORT,
    DEFAULT_TIMEOUT_SECS,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), CliError> {
    let mut stdout = io::stdout();
    // Every verb below reads or writes the identity vault, so the platform's
    // secure store is installed first (task rd29): DPAPI on Windows, the plain
    // file elsewhere.
    rhydesk_identity::install_platform_sealer();
    let data_dir = data_dir()?;
    let command = args.first().map(String::as_str).unwrap_or("");
    match command {
        "init" => run_init(&data_dir, &mut stdout),
        "list" => run_list(&data_dir, &mut stdout),
        "access" => run_access(&data_dir, &mut stdout),
        "revoke" => {
            let id = args
                .get(1)
                .ok_or_else(|| CliError::Argument("usage: rhydesk revoke <device-id>".into()))?;
            let device_id = id
                .parse()
                .map_err(|_| CliError::Argument(format!("invalid device id: {id}")))?;
            // Issue #39: a phone that passed grants on is offered "this phone
            // and everything it passed on"; anything but yes revokes the phone
            // alone.
            let mut confirm = |question: &str| -> io::Result<String> {
                use std::io::Write as _;
                print!("{question}");
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(answer)
            };
            run_revoke(&data_dir, &device_id, &mut confirm, &mut stdout)
        }
        "unattended" => {
            let usage = || {
                CliError::Argument(
                    "usage: rhydesk unattended <device-id> (--days N | --off) [--yes]".into(),
                )
            };
            let id = args.get(1).ok_or_else(usage)?;
            let device_id = id
                .parse()
                .map_err(|_| CliError::Argument(format!("invalid device id: {id}")))?;
            let mut change = None;
            let mut assume_yes = false;
            let mut index = 2;
            while index < args.len() {
                match args[index].as_str() {
                    "--off" => change = Some(UnattendedChange::Off),
                    "--yes" => assume_yes = true,
                    "--days" => {
                        let days = args
                            .get(index + 1)
                            .and_then(|value| value.parse().ok())
                            .ok_or_else(|| {
                                CliError::Argument("--days needs a whole number".into())
                            })?;
                        change = Some(UnattendedChange::AllowForDays(days));
                        index += 1;
                    }
                    other => {
                        return Err(CliError::Argument(format!(
                            "unknown unattended option: {other}"
                        )))
                    }
                }
                index += 1;
            }
            let change = change.ok_or_else(usage)?;
            let mut confirm = |question: &str| -> io::Result<String> {
                if assume_yes {
                    return Ok("yes".to_string());
                }
                use std::io::Write as _;
                print!("{question}");
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(answer)
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0);
            run_unattended(
                &data_dir,
                &device_id,
                change,
                &mut confirm,
                now,
                &mut stdout,
            )
        }
        "share" | "new-qr" => {
            let options = parse_share_args(&args[1..])?;
            run_share(&data_dir, &options, &mut stdout)
        }
        "add" => {
            let options = if args.len() == 2 && args[1] == "--stdin" {
                use std::io::Read;
                let mut input = Vec::new();
                io::stdin().take(8193).read_to_end(&mut input)?;
                if input.len() > 8192 {
                    return Err(CliError::Argument("invitation too long".into()));
                }
                let (qr, words): (String, Option<String>) = serde_json::from_slice(&input)
                    .map_err(|_| CliError::Argument("invalid invitation input".into()))?;
                let mut options = parse_add_args(&data_dir, &[])?;
                options.qr = Some(qr);
                options.words = words;
                options
            } else {
                parse_add_args(&data_dir, &args[1..])?
            };
            run_add(&data_dir, &options, &mut stdout)
        }
        "connect" => {
            let options = parse_connect_args(&args[1..])?;
            run_connect(&data_dir, &options, &mut stdout)
        }
        "receipt" => {
            let options = parse_receipt_args(&args[1..])?;
            run_receipt(&data_dir, &options, &mut stdout)
        }
        "status" => {
            let options = parse_status_args(&args[1..])?;
            run_status(&data_dir, &options, &mut stdout)
        }
        "mesh" => match args.get(1).map(String::as_str) {
            Some("join") => {
                let server = mesh_join_args(&args[2..])?;
                run_mesh_join(&data_dir, &server, &mut stdout)
            }
            Some("status") => run_mesh_status(&data_dir, &mut stdout),
            Some("leave") => run_mesh_leave(&data_dir, &mut stdout),
            Some(other) => Err(CliError::Argument(format!("unknown mesh action: {other}"))),
            None => Err(CliError::Argument(
                "usage: rhydesk mesh join <login-server> | mesh status | mesh leave".into(),
            )),
        },
        "route" => match parse_route_args(&args[1..])? {
            RouteCommand::Add(name, endpoint) => {
                run_route_add(&data_dir, &name, &endpoint, &mut stdout)
            }
            RouteCommand::Remove(name, endpoint) => {
                run_route_remove(&data_dir, &name, &endpoint, &mut stdout)
            }
            RouteCommand::List(name) => run_route_list(&data_dir, &name, &mut stdout),
        },
        "" | "help" | "-h" | "--help" => {
            print_usage();
            Ok(())
        }
        other => Err(CliError::Argument(format!("unknown command: {other}"))),
    }
}

/// Parse `share` / `new-qr` flags.
fn parse_share_args(args: &[String]) -> Result<ShareOptions, CliError> {
    let mut port = DEFAULT_PORT;
    let mut name = local_hostname();
    let mut words = false;
    let mut advertise = false;
    let mut mesh_invite = false;
    let mut clipboard = true;
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--words" => words = true,
            "--advertise" => advertise = true,
            "--mesh-invite" => mesh_invite = true,
            "--no-clipboard" => clipboard = false,
            "--port" => {
                port = flag_value(args, &mut index, "--port")?
                    .parse()
                    .map_err(|_| CliError::Argument(format!("invalid port: {}", args[index])))?;
            }
            "--name" => name = flag_value(args, &mut index, "--name")?,
            "--timeout" => {
                timeout_secs = flag_value(args, &mut index, "--timeout")?
                    .parse()
                    .map_err(|_| CliError::Argument("invalid timeout".into()))?;
            }
            other => return Err(CliError::Argument(format!("unknown share option: {other}"))),
        }
        index += 1;
    }
    Ok(ShareOptions {
        port,
        name,
        words,
        advertise,
        mesh_invite,
        clipboard,
        timeout_secs,
    })
}

/// Parse `add` flags and the optional positional QR text. Without `--name` the
/// claimant is labelled with the name its install chose (issue #16).
fn parse_add_args(data_dir: &Path, args: &[String]) -> Result<AddOptions, CliError> {
    let mut qr = None;
    let mut words = None;
    let mut host = None;
    let mut discover = false;
    let mut name = claimant_name(data_dir);
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--words" {
            words = Some(flag_value(args, &mut index, "--words")?);
        } else if arg == "--host" {
            let value = flag_value(args, &mut index, "--host")?;
            host = Some(
                value
                    .parse()
                    .map_err(|_| CliError::Argument(format!("invalid host address: {value}")))?,
            );
        } else if arg == "--discover" {
            discover = true;
        } else if arg == "--name" {
            name = flag_value(args, &mut index, "--name")?;
        } else if arg.starts_with('-') {
            return Err(CliError::Argument(format!("unknown add option: {arg}")));
        } else {
            qr = Some(arg.to_string());
        }
        index += 1;
    }
    Ok(AddOptions {
        qr,
        words,
        host,
        discover,
        name,
    })
}

/// Parse `connect` flags and the positional computer name.
fn parse_connect_args(args: &[String]) -> Result<ConnectOptions, CliError> {
    let mut name = None;
    let mut host = None;
    let mut port = None;
    let mut save_frame = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--host" {
            let value = flag_value(args, &mut index, "--host")?;
            host = Some(
                value
                    .parse()
                    .map_err(|_| CliError::Argument(format!("invalid host address: {value}")))?,
            );
        } else if arg == "--port" {
            port = Some(
                flag_value(args, &mut index, "--port")?
                    .parse()
                    .map_err(|_| CliError::Argument("invalid port".into()))?,
            );
        } else if arg == "--save-frame" {
            save_frame = Some(PathBuf::from(flag_value(args, &mut index, "--save-frame")?));
        } else if arg.starts_with('-') {
            return Err(CliError::Argument(format!("unknown connect option: {arg}")));
        } else if name.is_none() {
            name = Some(arg.to_string());
        } else {
            return Err(CliError::Argument("connect takes one computer name".into()));
        }
        index += 1;
    }
    let name = name.ok_or_else(|| CliError::Argument("usage: rhydesk connect <name>".into()))?;
    Ok(ConnectOptions {
        name,
        host,
        port,
        save_frame,
    })
}

/// Parse `receipt` flags and the positional host device ID.
fn parse_receipt_args(args: &[String]) -> Result<ReceiptOptions, CliError> {
    let mut host_device_id = None;
    let mut host = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--host" {
            let value = flag_value(args, &mut index, "--host")?;
            host = Some(
                value
                    .parse()
                    .map_err(|_| CliError::Argument(format!("invalid host address: {value}")))?,
            );
        } else if arg.starts_with('-') {
            return Err(CliError::Argument(format!("unknown receipt option: {arg}")));
        } else if host_device_id.is_none() {
            host_device_id = Some(
                arg.parse()
                    .map_err(|_| CliError::Argument(format!("invalid device id: {arg}")))?,
            );
        } else {
            return Err(CliError::Argument(format!("unexpected argument: {arg}")));
        }
        index += 1;
    }
    let host_device_id = host_device_id
        .ok_or_else(|| CliError::Argument("usage: rhydesk receipt <host-device-id>".into()))?;
    Ok(ReceiptOptions {
        host_device_id,
        host,
    })
}

/// Parse `status` flags and the optional positional computer name.
fn parse_status_args(args: &[String]) -> Result<StatusOptions, CliError> {
    let mut name = None;
    let mut host = None;
    let mut port = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--host" {
            let value = flag_value(args, &mut index, "--host")?;
            host = Some(
                value
                    .parse()
                    .map_err(|_| CliError::Argument(format!("invalid host address: {value}")))?,
            );
        } else if arg == "--port" {
            port = Some(
                flag_value(args, &mut index, "--port")?
                    .parse()
                    .map_err(|_| CliError::Argument("invalid port".into()))?,
            );
        } else if arg.starts_with('-') {
            return Err(CliError::Argument(format!("unknown status option: {arg}")));
        } else if name.is_none() {
            name = Some(arg.to_string());
        } else {
            return Err(CliError::Argument(
                "status takes one optional computer name".into(),
            ));
        }
        index += 1;
    }
    Ok(StatusOptions { name, host, port })
}

/// Parse `mesh join <login-server> <key>`: the owner's login server and the
/// single-use invite key, positional and both required.
fn mesh_join_args(args: &[String]) -> Result<String, CliError> {
    match args {
        [server] => Ok(server.clone()),
        _ => Err(CliError::Argument(
            "usage: rhydesk mesh join <login-server> (the key is read from standard input)".into(),
        )),
    }
}

/// The `route` verb's subaction with its arguments.
enum RouteCommand {
    Add(String, String),
    Remove(String, String),
    List(String),
}

/// Parse `route add|remove <name> <endpoint>` and `route list <name>`.
fn parse_route_args(args: &[String]) -> Result<RouteCommand, CliError> {
    match args.first().map(String::as_str) {
        Some("add") if args.len() == 3 => Ok(RouteCommand::Add(args[1].clone(), args[2].clone())),
        Some("remove") if args.len() == 3 => {
            Ok(RouteCommand::Remove(args[1].clone(), args[2].clone()))
        }
        Some("list") if args.len() == 2 => Ok(RouteCommand::List(args[1].clone())),
        Some("add") => Err(CliError::Argument(
            "usage: rhydesk route add <name> <endpoint>".into(),
        )),
        Some("remove") => Err(CliError::Argument(
            "usage: rhydesk route remove <name> <endpoint>".into(),
        )),
        Some("list") => Err(CliError::Argument(
            "usage: rhydesk route list <name>".into(),
        )),
        Some(other) => Err(CliError::Argument(format!("unknown route action: {other}"))),
        None => Err(CliError::Argument(
            "usage: rhydesk route add|remove <name> <endpoint> | route list <name>".into(),
        )),
    }
}

/// Read the value that follows a flag, advancing the index past it.
fn flag_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, CliError> {
    let value = args
        .get(*index + 1)
        .ok_or_else(|| CliError::Argument(format!("{flag} needs a value")))?
        .clone();
    *index += 1;
    Ok(value)
}

fn print_usage() {
    println!(
        r#"rhydesk - pair two rhYdesk machines

usage:
  rhydesk init                                   create this install's identity
  rhydesk share [--words] [--advertise] [--mesh-invite] [--no-clipboard] [--port N] [--name NAME] [--timeout SECS]
                                                --name is the host's own name, shown in the invitation
                                                --mesh-invite rides the owner's Headscale login server and a single-use phone key in the QR
                                                --no-clipboard drops clipboard text from the QR's grant (view and control stay)
  rhydesk new-qr                                 a fresh invitation, like share
  rhydesk add <qr-text> [--discover] [--host ip:port] [--name NAME]
  rhydesk add <protected-qr> --words "..." [--discover] [--host ip:port] [--name NAME]
                                                --name labels this machine (the claimant), as the host will see it
                                                without --name the claimant is labelled with the name this install chose at first run
  rhydesk connect <name> [--host ip:port] [--port N] [--save-frame PATH]
                                                open a session with a paired computer
  rhydesk mesh join <login-server> <key>         join the owner's mesh with one single-use invite
  rhydesk mesh status                            show this machine's mesh membership
  rhydesk mesh leave                             drop the membership; a fresh invite enrols again
  rhydesk route add <name> <endpoint>            add a manual route: ip:port, [ipv6]:port or a DNS name
  rhydesk route remove <name> <endpoint>         remove one manual route
  rhydesk route list <name>                      show a computer's manual routes in tried order
  rhydesk receipt <host-device-id> [--host ip:port]
                                                re-fetch a lost grant receipt
  rhydesk status [name] [--host ip:port] [--port N]
                                                probe paired computers over real routes
  rhydesk list                                   show paired computers
  rhydesk access                                 show inbound grants
  rhydesk revoke <device-id>                     revoke a device's access now
  rhydesk unattended <device-id> --days N [--yes]
                                                let a paired device connect without the prompt
                                                for N days (run on the host, never during a session)
  rhydesk unattended <device-id> --off           ask that device for every session again"#
    );
}
