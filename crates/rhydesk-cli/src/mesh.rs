//! The host's mesh verbs (task rk3m, issue #5): `rhydesk mesh join` enrols this
//! machine in the owner's Headscale with one single-use invite, `status` shows
//! the membership it holds and `leave` drops it. The verbs work on the same
//! record and the same node the daemon uses (`rhydesk_daemon::mesh`), so a
//! machine joined here is joined for the daemon too.
//!
//! The record holds public values only - the owner's login server and this
//! machine's tailnet address. The invite key is spent on the join and never
//! written down.

use std::io::Write;
use std::path::Path;

use rhydesk_daemon::mesh;

use crate::CliError;

/// The control token the daemon wrote to its data directory (task rk3o step
/// 1), so the CLI proves it is the owner's own program. `None` when the file
/// is missing (no daemon ran here).
fn read_control_token(data_dir: &Path) -> Option<String> {
    std::fs::read_to_string(data_dir.join(rhydesk_daemon::control::CONTROL_TOKEN_FILE)).ok()
}

/// Write one command to a running daemon's control channel, opening with the
/// hello (task rk3o step 1) and reading the one-line reply (task rk3o step 5).
/// `None` when no daemon is listening (the CLI then acts on its own); `Some`
/// carries the daemon's [`MeshReply`].
fn send_to_daemon(
    data_dir: &Path,
    command: &rhydesk_daemon::control::UiCommand,
) -> Option<rhydesk_daemon::control::MeshReply> {
    use std::net::TcpStream;
    let addr =
        std::net::SocketAddr::from(([127, 0, 0, 1], rhydesk_daemon::control::DEFAULT_UI_PORT));
    let mut stream = TcpStream::connect(addr).ok()?;
    let hello = rhydesk_daemon::control::Hello {
        token: read_control_token(data_dir).unwrap_or_default(),
        role: rhydesk_daemon::control::Role::Command,
    };
    let mut hello_line = serde_json::to_string(&hello).ok()?;
    hello_line.push('\n');
    stream.write_all(hello_line.as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut line = serde_json::to_string(command).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    stream.flush().ok()?;
    // Read the one-line reply (task rk3o step 5). A daemon that does not answer
    // (an older one) is treated as success for join/leave.
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(stream.try_clone().ok()?);
    let mut reply_line = String::new();
    if reader.read_line(&mut reply_line).ok()? == 0 {
        return Some(rhydesk_daemon::control::MeshReply::ok());
    }
    serde_json::from_str::<rhydesk_daemon::control::MeshReply>(reply_line.trim()).ok()
}

/// Read the invite's single-use key from standard input, prompting on a
/// terminal (task rk3n step 6): the key never rides in the process list.
fn read_mesh_key() -> Result<String, CliError> {
    use std::io::{BufRead, IsTerminal};
    if std::io::stdin().is_terminal() {
        eprint!("mesh invite key: ");
    }
    let mut key = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut key)
        .map_err(|error| CliError::Argument(format!("cannot read the key: {error}")))?;
    let key = key.trim_end().to_string();
    if key.is_empty() {
        return Err(CliError::Argument("the mesh invite key is empty".into()));
    }
    Ok(key)
}

/// Run `rhydesk mesh join <login-server>`: join the owner's mesh for one
/// invite, reading the key from standard input. A running daemon takes the join
/// over its control channel (task rk3n step 4), so no second node runs beside
/// the daemon's; only without a daemon does the CLI join itself and print the
/// address.
pub fn run_mesh_join(
    data_dir: &Path,
    login_server: &str,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let auth_key = read_mesh_key()?;
    if send_to_daemon(
        data_dir,
        &rhydesk_daemon::control::UiCommand::MeshJoin {
            server: login_server.to_string(),
            key: auth_key.clone(),
        },
    )
    .is_some()
    {
        writeln!(
            out,
            "join requested; the running daemon is joining the mesh"
        )?;
        out.flush()?;
        return Ok(());
    }
    let run = mesh::join(
        data_dir,
        login_server,
        &auth_key,
        &crate::local_hostname(),
        rhydesk_daemon::hub::DEFAULT_PORT,
    )
    .map_err(|error| CliError::Argument(error.to_string()))?;
    let member = run.member;
    writeln!(out, "joined the mesh at {}", member.address)?;
    writeln!(out, "server: {}", member.login_server)?;
    out.flush()?;
    Ok(())
}

/// Run `rhydesk mesh status`: the membership this machine holds, or the plain
/// words that it is on no mesh yet.
pub fn run_mesh_status(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    match mesh::load(data_dir) {
        Some(member) => {
            writeln!(out, "mesh: joined as {}", member.hostname)?;
            writeln!(out, "address: {}", member.address)?;
            writeln!(out, "server: {}", member.login_server)?;
        }
        None => writeln!(
            out,
            "mesh: not joined; this machine answers on the LAN alone"
        )?,
    }
    out.flush()?;
    Ok(())
}

/// Run `rhydesk mesh leave`: drop the membership and the node's state, so a
/// fresh invite enrols this machine from scratch. A running daemon takes the
/// leave over its control channel (task rk3n step 4) and closes its listener;
/// only without a daemon does the CLI drop the record itself.
pub fn run_mesh_leave(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    if send_to_daemon(data_dir, &rhydesk_daemon::control::UiCommand::MeshLeave).is_some() {
        writeln!(out, "left the mesh; the running daemon closed its listener")?;
        out.flush()?;
        return Ok(());
    }
    match mesh::load(data_dir) {
        Some(member) => {
            mesh::leave(data_dir);
            writeln!(out, "left the mesh (was {})", member.address)?;
        }
        None => writeln!(out, "mesh: not joined; nothing to leave")?,
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_daemon::mesh::MeshMember;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rhydesk-cli-mesh-{}-{}", name, std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The record a join leaves holds the server and the address and no key:
    /// the invite is spent, and what recognises the machine later is its own
    /// node key in the state directory.
    #[test]
    fn the_membership_record_holds_public_values_and_no_key() {
        let dir = temp_dir("record");
        let member = MeshMember {
            version: mesh::MESH_MEMBER_VERSION,
            login_server: "https://mesh.example.invalid".to_string(),
            address: "100.64.0.7".to_string(),
            hostname: "desk".to_string(),
        };
        mesh::save(&dir, &member).unwrap();
        let loaded = mesh::load(&dir).expect("the record must load");
        assert_eq!(loaded, member);
        let contents = std::fs::read_to_string(dir.join(mesh::MESH_MEMBER_FILE)).unwrap();
        assert!(
            !contents.contains("key") && !contents.contains("tskey"),
            "the record must carry no key material, got {contents}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A record from another format version is never read: a machine that
    /// upgraded joins again instead of resuming on a shape it cannot read.
    #[test]
    fn a_stale_membership_version_never_loads() {
        let dir = temp_dir("stale");
        let member = MeshMember {
            version: mesh::MESH_MEMBER_VERSION + 1,
            login_server: "https://mesh.example.invalid".to_string(),
            address: "100.64.0.8".to_string(),
            hostname: "desk".to_string(),
        };
        mesh::save(&dir, &member).unwrap();
        assert!(mesh::load(&dir).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `leave` drops the record and the node's state together, so the next
    /// invite enrolls from scratch instead of resuming on a dead node key.
    #[test]
    fn leaving_drops_the_record_and_the_node_state() {
        let dir = temp_dir("leave");
        let member = MeshMember {
            version: mesh::MESH_MEMBER_VERSION,
            login_server: "https://mesh.example.invalid".to_string(),
            address: "100.64.0.9".to_string(),
            hostname: "desk".to_string(),
        };
        mesh::save(&dir, &member).unwrap();
        std::fs::create_dir_all(dir.join("mesh-state")).unwrap();
        mesh::leave(&dir);
        assert!(mesh::load(&dir).is_none());
        assert!(!dir.join("mesh-state").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
