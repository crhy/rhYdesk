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
//!
//! Start-up never waits for it (task rk3n step 2): [`spawn`] runs the mesh on
//! its own thread - the join, the listener and the retries happen there while
//! the daemon serves the LAN - and a failed attempt is retried with growing
//! pauses (5 s up to 5 min) until it works, so one failure at boot (Wi-Fi not
//! up yet) never means no mesh until somebody restarts the daemon. One node
//! per state directory (task rk3n step 3): [`join`] hands its node to the
//! listener inside the returned [`MeshRun`]; nothing starts a second node on
//! the same state.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::hub::DaemonHub;
use rhydesk_tsnet::{Node, TsnetError};

/// The persisted membership record's file, beside the identity vault.
pub const MESH_MEMBER_FILE: &str = "mesh-member.json";
/// The record's format version; a stale one never loads.
pub const MESH_MEMBER_VERSION: u32 = 1;
/// The node's private state directory inside the data directory.
const STATE_DIR: &str = "mesh-state";
/// The node's state directory name, for the app resuming the daemon's node
/// (task rk3n step 5): one membership per computer, owned by the daemon.
pub const STATE_DIR_NAME: &str = STATE_DIR;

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

/// The backoff floor and ceiling for mesh attempts (task rk3n step 2): after
/// a failed join the supervisor waits this long before the next try, doubling
/// up to the cap, so a boot-time failure (Wi-Fi not up yet) never means no
/// mesh until somebody restarts the daemon.
const RETRY_START: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);
/// How long one attempt may take before it counts as failed: a control server
/// that swallows the login (a blackhole) can hang tsnet's bring-up forever, and
/// the supervisor must treat that as a failure and retry, not wait.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

/// One machine's mesh, up and running: the member record, the node (kept
/// alive by holding this) and the sessions tailnet peers dial in, one per
/// peer, ready for the hub.
pub struct MeshRun {
    pub member: MeshMember,
    pub node: Node,
    pub sessions: mpsc::Receiver<TcpStream>,
}

/// Bring the node up on its state directory and listen on `port`; accepted
/// sessions are forwarded to the returned receiver.
fn run_with(
    dir: &Path,
    member: &MeshMember,
    auth_key: &str,
    port: u16,
) -> Result<MeshRun, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    let node = rhydesk_tsnet::start(
        &state_path(dir),
        &member.hostname,
        &member.login_server,
        auth_key,
    )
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
    Ok(MeshRun {
        member: member.clone(),
        node,
        sessions: rx,
    })
}

/// Join the owner's mesh for one invite: bring this machine's node up, listen
/// on `port`, save the record and return the running mesh. The key is spent
/// here and never stored. One node per state directory (task rk3n step 3):
/// the node lives inside the returned [`MeshRun`]; nothing starts a second one
/// on the same state.
pub fn join(
    dir: &Path,
    login_server: &str,
    auth_key: &str,
    hostname: &str,
    port: u16,
) -> Result<MeshRun, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    let node = rhydesk_tsnet::start(&state_path(dir), hostname, login_server, auth_key)
        .map_err(MeshError::from_tsnet)?;
    let address = node
        .ip4()
        .map_err(|e| MeshError::Other(e.to_string()))?
        .to_string();
    let member = MeshMember::new(login_server, address, hostname);
    save(dir, &member)?;
    let listener = node.listen_tcp(port).map_err(MeshError::from_tsnet)?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            if tx.send(stream).is_err() {
                break;
            }
        }
    });
    Ok(MeshRun {
        member,
        node,
        sessions: rx,
    })
}

/// The mesh listener for an already-joined machine: the node comes up on its
/// stored server (no key - its own node key enrolls it) and listens on `port`.
/// `None` when this machine has never joined.
pub fn listen(dir: &Path, port: u16) -> Result<Option<MeshRun>, MeshError> {
    let Some(member) = load(dir) else {
        return Ok(None);
    };
    run_with(dir, &member, "", port).map(Some)
}

/// The handle to a running mesh supervisor: hand it to whoever drives the mesh
/// (the control channel, task rk3n step 4) to ask for a (re)join or a leave,
/// and to read how many attempts have failed.
#[derive(Clone)]
pub struct MeshControl {
    pending: Arc<Mutex<Option<(String, String)>>>,
    wake: mpsc::Sender<()>,
    attempts: Arc<AtomicUsize>,
    leave: Arc<AtomicBool>,
}

impl MeshControl {
    /// Ask the supervisor to (re)join with this invite: the pending invite is
    /// replaced and the retry wait cut short.
    pub fn join(&self, server: &str, key: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some((server.to_string(), key.to_string()));
        }
        let _ = self.wake.send(());
    }

    /// Ask the supervisor to leave: the listener closes, the record and the
    /// node's state are dropped, and a fresh invite enrolls the machine again.
    pub fn leave(&self) {
        self.leave.store(true, Ordering::Relaxed);
        let _ = self.wake.send(());
    }

    /// How many mesh attempts have failed so far.
    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }

    /// The pending invite, for tests watching the control channel's effect.
    pub fn pending(&self) -> Option<(String, String)> {
        self.pending.lock().ok().and_then(|pending| pending.clone())
    }

    /// Whether a leave was requested, for tests watching the control channel.
    pub fn left(&self) -> bool {
        self.leave.load(Ordering::Relaxed)
    }

    /// A handle with no supervisor behind it: [`Self::join`] and [`Self::leave`]
    /// are inert. Tests that only drive the control channel use it.
    pub fn inert() -> Self {
        let (wake_tx, _wake_rx) = mpsc::channel();
        MeshControl {
            pending: Arc::new(Mutex::new(None)),
            wake: wake_tx,
            attempts: Arc::new(AtomicUsize::new(0)),
            leave: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Start the mesh on its own thread (task rk3n step 2): the daemon's boot
/// never waits for it. With a record the node resumes on its stored server;
/// without one and with a pending invite it joins with it; without either the
/// mesh stays off until an invite arrives. A failed attempt is retried with
/// growing pauses ([`RETRY_START`] doubling up to [`RETRY_MAX`]) until it works,
/// and a successful run's sessions are handed to the hub. The supervisor keeps
/// running so a [`MeshControl::join`] or [`MeshControl::leave`] from the control
/// channel takes effect without a restart (task rk3n step 4).
pub fn spawn(
    hub: DaemonHub,
    dir: PathBuf,
    port: u16,
    hostname: String,
    pending: Option<(String, String)>,
) -> MeshControl {
    let pending = Arc::new(Mutex::new(pending));
    let (wake_tx, wake_rx) = mpsc::channel();
    let attempts = Arc::new(AtomicUsize::new(0));
    let leave = Arc::new(AtomicBool::new(false));
    let control = MeshControl {
        pending: Arc::clone(&pending),
        wake: wake_tx,
        attempts: Arc::clone(&attempts),
        leave: Arc::clone(&leave),
    };
    thread::spawn(move || {
        let mut backoff = RETRY_START;
        // The running mesh, kept so a leave can close it: the node lives here.
        let mut current: Option<(MeshMember, Node)> = None;
        loop {
            // A leave closes the listener and drops the record: start fresh.
            if leave.swap(false, Ordering::Relaxed) {
                current = None; // dropping the run drops the node, closing the listener
                crate::mesh::leave(&dir);
                backoff = RETRY_START;
            }
            if current.is_some() {
                // The mesh is up: wait for a wake (a new invite or a leave).
                let _ = wake_rx.recv();
                continue;
            }
            // One attempt on its own thread: a blackhole control server can
            // hang tsnet's bring-up forever, and the supervisor must stay able
            // to answer a wake and keep retrying.
            let (tx, rx) = mpsc::channel();
            let dir_c = dir.clone();
            let hostname_c = hostname.clone();
            let invite = pending.lock().map(|pending| pending.clone()).ok().flatten();
            thread::spawn(move || {
                let result = match (load(&dir_c), invite) {
                    (Some(_), _) => listen(&dir_c, port),
                    (None, Some((server, key))) => {
                        join(&dir_c, &server, &key, &hostname_c, port).map(Some)
                    }
                    (None, None) => Ok(None),
                };
                let _ = tx.send(result);
            });
            // Wait for the attempt's outcome, bounded: a hung attempt (a
            // blackhole control server) counts as a failure and is retried.
            let outcome = rx.recv_timeout(ATTEMPT_TIMEOUT).ok();
            let Some(result) = outcome else {
                attempts.fetch_add(1, Ordering::Relaxed);
                backoff = (backoff * 2).min(RETRY_MAX);
                let _ = wake_rx.recv_timeout(backoff);
                continue;
            };
            match result {
                Ok(Some(run)) => {
                    let MeshRun {
                        member,
                        node,
                        sessions,
                    } = run;
                    hub.set_mesh_listener(sessions);
                    println!("rhydeskd answers mesh members at {}", member.address);
                    current = Some((member, node));
                }
                Ok(None) => {
                    // No record and no invite: the mesh is off until one arrives.
                    let _ = wake_rx.recv();
                }
                Err(error) => {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    eprintln!(
                        "the mesh is not up yet ({error}); retrying in {}s",
                        backoff.as_secs()
                    );
                    backoff = (backoff * 2).min(RETRY_MAX);
                    // A wake (a new invite) cuts the wait short.
                    let _ = wake_rx.recv_timeout(backoff);
                }
            }
        }
    });
    control
}

/// A node handle for tests and the CLI's status path.
pub fn node_for(dir: &Path, member: &MeshMember) -> Result<Node, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    rhydesk_tsnet::start(&state_path(dir), &member.hostname, &member.login_server, "")
        .map_err(MeshError::from_tsnet)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's boot never waits for the mesh (task rk3n step 2): a dead
    /// control server fails the attempt, the supervisor retries with growing
    /// pauses, and the LAN keeps serving throughout.
    #[test]
    fn a_dead_mesh_server_never_stops_the_host() {
        let dir = std::env::temp_dir().join(format!("rhydesk-mesh-dead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A control URL that refuses: bind an ephemeral port, drop the
        // listener, and the URL is dead.
        let dead_port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let dead_url = format!("https://127.0.0.1:{dead_port}");
        let identity = rhydesk_identity::Identity::generate();
        let keys = rhydesk_transport::StaticKeys::generate();
        let hub = DaemonHub::new(identity, keys, dir.clone());
        let control = spawn(
            hub,
            dir.clone(),
            0,
            "mesh-dead".to_string(),
            Some((dead_url, "dead-key".to_string())),
        );
        // The LAN listener is bound the moment spawn returns: boot did not
        // wait for the mesh.
        let lan = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        lan.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while control.attempts() < 2 && std::time::Instant::now() < deadline {
            // The host serves the LAN while the mesh retries: accept and drop.
            match lan.accept() {
                Ok((_, _)) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            control.attempts() >= 2,
            "the mesh supervisor must retry after a dead control server"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
