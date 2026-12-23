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

use rhydesk_daemon::mesh::{self, MeshMember};

use crate::CliError;

/// Run `rhydesk mesh join <login-server> <key>`: join the owner's mesh for one
/// invite and print the tailnet address this machine now answers on.
pub fn run_mesh_join(
    data_dir: &Path,
    login_server: &str,
    auth_key: &str,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let run = mesh::join(
        data_dir,
        login_server,
        auth_key,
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
/// fresh invite enrols this machine from scratch.
pub fn run_mesh_leave(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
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

/// The membership a join leaves behind, for the status verb's caller.
pub fn member_of(data_dir: &Path) -> Option<MeshMember> {
    mesh::load(data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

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
