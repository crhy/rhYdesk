//! The host's embedded mesh membership (task rk3m, issue #5): this machine
//! joins the owner's own Headscale in-process through libtailscale, and the
//! sessions a member dials arrive on the same hub as the LAN ones.
//!
//! The membership record holds public values only - the owner's login server
//! and this machine's tailnet address - never a key. The single-use preauth
//! key is spent on the first join; after that the node's own key in its state
//! directory is what the owner's mesh recognises, exactly as the phone's
//! embedded membership does (rhydesk-ffi's meshjoin).
//!
//! The mesh is opt-in: with no record the daemon listens on the LAN alone and
//! nothing here runs.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use serde::{Deserialize, Serialize};

use rhydesk_tsnet::{Node, TsnetError};

/// The persisted membership record's file, beside the identity vault.
pub const MESH_MEMBER_FILE: &str = "mesh-member.json";
/// The record's format version; a stale one never loads.
pub const MESH_MEMBER_VERSION: u32 = 1;
/// The node's private state directory inside the data directory.
const STATE_DIR: &str = "mesh-state";

/// What went wrong joining or running the mesh. Every variant maps to one
/// plain message the daemon prints; none carries a key.
#[derive(Debug, thiserror::Error)]
pub enum MeshError {
    #[error("the owner's mesh server could not be reached")]
    ControlUnreachable,
    #[error("the mesh invite has expired; ask the owner for a new one")]
    InviteExpired,
    #[error("this machine was removed from the mesh; ask the owner for a new invite")]
    Revoked,
    #[error("the embedded mesh join failed: {0}")]
    Other(String),
}

impl MeshError {
    /// Classify a tsnet failure the way the phone's join does: the message
    /// carries no key, so the families are read off it directly.
    pub fn from_tsnet(error: TsnetError) -> Self {
        let detail = error.0.to_lowercase();
        if detail.contains("expired") || detail.contains("expiration") {
            MeshError::InviteExpired
        } else if detail.contains("revoked")
            || detail.contains("unauthorized")
            || detail.contains("forbidden")
        {
            MeshError::Revoked
        } else if detail.contains("unreachable")
            || detail.contains("no route")
            || detail.contains("timed out")
            || detail.contains("timeout")
            || detail.contains("deadline")
            || detail.contains("dns")
            || detail.contains("lookup")
            || detail.contains("connection")
            || detail.contains("network")
        {
            MeshError::ControlUnreachable
        } else {
            MeshError::Other(error.0)
        }
    }
}

/// The membership record: public values only.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshMember {
    pub version: u32,
    pub login_server: String,
    pub address: String,
    pub hostname: String,
}

impl MeshMember {
    fn new(login_server: &str, address: String, hostname: &str) -> Self {
        Self {
            version: MESH_MEMBER_VERSION,
            login_server: login_server.to_string(),
            address,
            hostname: hostname.to_string(),
        }
    }
}

fn member_path(dir: &Path) -> PathBuf {
    dir.join(MESH_MEMBER_FILE)
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join(STATE_DIR)
}

/// Read the membership record; `None` when this machine has never joined (or
/// the record is from a different version).
pub fn load(dir: &Path) -> Option<MeshMember> {
    let contents = std::fs::read(member_path(dir)).ok()?;
    let record: MeshMember = serde_json::from_slice(&contents).ok()?;
    (record.version == MESH_MEMBER_VERSION).then_some(record)
}

/// Write the membership record, replacing any previous one.
pub fn save(dir: &Path, member: &MeshMember) -> Result<(), MeshError> {
    let contents =
        serde_json::to_vec_pretty(member).map_err(|e| MeshError::Other(e.to_string()))?;
    std::fs::write(member_path(dir), contents).map_err(|e| MeshError::Other(e.to_string()))
}

/// Drop the record and the node's state: this machine is off the mesh and a
/// fresh invite enrolls it from scratch.
pub fn leave(dir: &Path) {
    let _ = std::fs::remove_file(member_path(dir));
    let _ = std::fs::remove_dir_all(state_path(dir));
}

/// Join the owner's mesh for one invite: bring this machine's node up, save
/// the record and return the member. The key is spent here and never stored.
pub fn join(
    dir: &Path,
    login_server: &str,
    auth_key: &str,
    hostname: &str,
) -> Result<MeshMember, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    let node = rhydesk_tsnet::start(&state_path(dir), hostname, login_server, auth_key)
        .map_err(MeshError::from_tsnet)?;
    let address = node
        .ip4()
        .map_err(|e| MeshError::Other(e.to_string()))?
        .to_string();
    let member = MeshMember::new(login_server, address, hostname);
    save(dir, &member)?;
    // The node stays up for the daemon's lifetime; the record outlives it.
    std::mem::forget(node);
    Ok(member)
}

/// The mesh listener for an already-joined machine: the node comes up on its
/// stored server (no key - its own node key enrolls it) and listens on `port`.
/// Accepted sessions arrive on the returned receiver, one per tailnet peer.
pub fn listen(
    dir: &Path,
    port: u16,
) -> Result<Option<(mpsc::Receiver<TcpStream>, String)>, MeshError> {
    let Some(member) = load(dir) else {
        return Ok(None);
    };
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    let node = rhydesk_tsnet::start(&state_path(dir), &member.hostname, &member.login_server, "")
        .map_err(MeshError::from_tsnet)?;
    let listener = node.listen_tcp(port).map_err(MeshError::from_tsnet)?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            if tx.send(stream).is_err() {
                break;
            }
        }
    });
    // The node lives as long as the listener does.
    std::mem::forget(node);
    Ok(Some((rx, member.address)))
}

/// The tailnet address of a joined machine, for the status line.
pub fn address(dir: &Path) -> Option<String> {
    load(dir).map(|member| member.address)
}

/// Join or resume, for the daemon's start-up path: the record's server with
/// no key when already joined, the invite's key when not.
pub fn resume(
    dir: &Path,
    login_server: Option<&str>,
    auth_key: Option<&str>,
    hostname: &str,
) -> Result<Option<MeshMember>, MeshError> {
    if let Some(member) = load(dir) {
        return Ok(Some(member));
    }
    let (server, key) = match (login_server, auth_key) {
        (Some(server), Some(key)) => (server, key),
        _ => return Ok(None),
    };
    join(dir, server, key, hostname).map(Some)
}

/// A node handle for tests and the CLI's status path.
pub fn node_for(dir: &Path, member: &MeshMember) -> Result<Node, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    rhydesk_tsnet::start(&state_path(dir), &member.hostname, &member.login_server, "")
        .map_err(MeshError::from_tsnet)
}
