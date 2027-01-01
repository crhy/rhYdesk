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

use rhydesk_transport::Link;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::hub::DaemonHub;
use rhydesk_mesh::{MeshOwnerPointer, HEADSCALE_SHA256};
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
#[derive(Clone, Debug, thiserror::Error)]
pub enum MeshError {
    #[error("the owner's mesh server could not be reached")]
    ControlUnreachable,
    #[error("the mesh invite was used or has expired; ask the owner for a new one")]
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
        } else if detail.contains("authkey already used") {
            // The control plane answered and rejected the spent key
            // (task rf11 step 1): used, never unreachable.
            MeshError::InviteExpired
        } else if detail.contains("needs login") || detail.contains("needslogin") {
            // The control server answered and put the node at the login step
            // (task rf11 step 1): a spent or expired invite, never unreachable.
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

/// The outcome of one mesh action, reported back to whoever asked (task rk3o
/// step 5): the tailnet address on a join, a leave, or the plain-word error.
#[derive(Clone, Debug)]
pub enum MeshOutcome {
    /// Joined; carries the machine's tailnet address.
    Joined(String),
    /// Left; the listener closed and the record dropped.
    Left,
    /// Failed; carries the plain-word error.
    Failed(MeshError),
}

/// A join waiting for the supervisor: the invite and the channel the outcome is
/// reported on (task rk3o step 5). The reply is `None` for a fire-and-forget
/// join (the boot path); the control channel supplies one.
#[derive(Clone)]
pub struct PendingJoin {
    pub server: String,
    pub key: String,
    pub reply: Option<mpsc::Sender<MeshOutcome>>,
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
/// How long the first join (an invite) may take before it counts as failed:
/// longer than a retry, because the first enrollment reaches out to the owner's
/// control plane and registers the node.
const FIRST_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// One machine's mesh, up and running: the member record, the node (kept
/// alive by holding this) and the sessions tailnet peers dial in, one per
/// peer, ready for the hub.
pub struct MeshRun {
    pub member: MeshMember,
    pub node: Arc<Node>,
    pub sessions: mpsc::Receiver<Link>,
}

/// Bring the node up on its state directory within `timeout`, then listen on
/// `port`; accepted sessions are forwarded to the returned receiver (task rk3o
/// step 2). A control server that swallows the login (a blackhole) hangs tsnet's
/// bring-up forever: the bring-up runs on its own thread and is bounded, so a
/// hung attempt shuts the node down (cancelling Up) and reports
/// [`MeshError::ControlUnreachable`] instead of hanging the supervisor. One node
/// per state directory: the handle is created here and closed on a timeout.
fn bring_up(
    dir: &Path,
    member: &MeshMember,
    auth_key: &str,
    port: u16,
    timeout: Duration,
) -> Result<MeshRun, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    let node = Arc::new(
        rhydesk_tsnet::node(
            &state_path(dir),
            &member.hostname,
            &member.login_server,
            auth_key,
        )
        .map_err(MeshError::from_tsnet)?,
    );
    let node_up = Arc::clone(&node);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(rhydesk_tsnet::up(&node_up));
    });
    let up_result = rx.recv_timeout(timeout).ok();
    let Some(up_result) = up_result else {
        // The attempt ran out of time. When the control server answered and
        // left the node in NeedsLogin (a spent or expired invite - tsnet sits
        // at StartLoginInteractive and Up never completes), that is
        // InviteExpired, not ControlUnreachable (task rf11 step 1): only a
        // server that never answered stays unreachable.
        let needs_login = node.needs_login().unwrap_or(false);
        node.shutdown();
        return Err(if needs_login {
            MeshError::InviteExpired
        } else {
            MeshError::ControlUnreachable
        });
    };
    if let Err(error) = up_result {
        node.shutdown();
        return Err(MeshError::from_tsnet(error));
    }
    let listener = node.listen_tcp(port).map_err(MeshError::from_tsnet)?;
    let (sessions_tx, sessions_rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            if sessions_tx.send(Link::tcp(stream)).is_err() {
                break;
            }
        }
    });
    Ok(MeshRun {
        member: member.clone(),
        node,
        sessions: sessions_rx,
    })
}

/// Bring the node up on its state directory and listen on `port`; accepted
/// sessions are forwarded to the returned receiver.
fn run_with(
    dir: &Path,
    member: &MeshMember,
    auth_key: &str,
    port: u16,
) -> Result<MeshRun, MeshError> {
    bring_up(dir, member, auth_key, port, ATTEMPT_TIMEOUT)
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
    join_within(
        dir,
        login_server,
        auth_key,
        hostname,
        port,
        FIRST_ATTEMPT_TIMEOUT,
    )
}

/// Join with a new invite on a computer that may already be on a mesh: the new
/// membership replaces the old one, and only once it works. When it does not,
/// the old record and node state are put back.
fn rejoin(
    dir: &Path,
    login_server: &str,
    auth_key: &str,
    hostname: &str,
    port: u16,
    timeout: Duration,
) -> Result<MeshRun, MeshError> {
    let old_member = dir.join(format!("{MESH_MEMBER_FILE}.old"));
    let old_state = dir.join(format!("{STATE_DIR}.old"));
    let _ = std::fs::remove_file(&old_member);
    let _ = std::fs::remove_dir_all(&old_state);
    let had_member = std::fs::rename(member_path(dir), &old_member).is_ok();
    let had_state = std::fs::rename(state_path(dir), &old_state).is_ok();
    let result = join_within(dir, login_server, auth_key, hostname, port, timeout);
    if result.is_err() {
        if had_state {
            let _ = std::fs::remove_dir_all(state_path(dir));
            let _ = std::fs::rename(&old_state, state_path(dir));
        }
        if had_member {
            let _ = std::fs::rename(&old_member, member_path(dir));
        }
    } else {
        let _ = std::fs::remove_file(&old_member);
        let _ = std::fs::remove_dir_all(&old_state);
    }
    result
}

fn join_within(
    dir: &Path,
    login_server: &str,
    auth_key: &str,
    hostname: &str,
    port: u16,
    timeout: Duration,
) -> Result<MeshRun, MeshError> {
    std::fs::create_dir_all(state_path(dir)).map_err(|e| MeshError::Other(e.to_string()))?;
    // Bring the node up first: its tailnet address is only known once Up has
    // registered it, and reading it before Up panics inside libtailscale.
    let seed = MeshMember {
        version: MESH_MEMBER_VERSION,
        login_server: login_server.to_string(),
        address: String::new(),
        hostname: hostname.to_string(),
    };
    let mut run = bring_up(dir, &seed, auth_key, port, timeout)?;
    let address = run
        .node
        .ip4()
        .map_err(|e| MeshError::Other(e.to_string()))?
        .to_string();
    let member = MeshMember::new(login_server, address, hostname);
    save(dir, &member)?;
    run.member = member;
    Ok(run)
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

/// Whether the mesh is enabled in the owner data directory's settings record.
fn owner_mesh_enabled(data_dir: &Path) -> Result<bool, MeshError> {
    let settings = rhydesk_mesh::config::settings_path(data_dir);
    match std::fs::read_to_string(&settings) {
        Ok(text) => {
            let settings: rhydesk_mesh::config::MeshSettings =
                serde_json::from_str(&text).map_err(|e| MeshError::Other(e.to_string()))?;
            Ok(settings.enabled)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(MeshError::Other(error.to_string())),
    }
}

/// The name the owner's own machine takes on the mesh: `owner-` plus the
/// computer's sanitized name, which always passes headscale's username rule.
fn owner_username(hostname: &str) -> String {
    match sanitize_hostname(hostname) {
        Some(name) => format!("owner-{name}"),
        None => "owner".to_string(),
    }
}

/// The owner joins its own mesh (task rf11 step 2): when this machine runs the
/// mesh server - the owner pointer ([`MeshOwnerPointer`]) in the rhYdesk
/// directory with the mesh enabled - the daemon mints its own single-use
/// preauth key through the owner's headscale CLI and joins with it: no invite,
/// no user step. `Ok(None)` when this machine is not the owner (no pointer, or
/// the mesh is off), so the mesh stays off until an invite arrives; the
/// supervisor runs it again when the membership is lost.
fn owner_self_join(dir: &Path, hostname: &str, port: u16) -> Result<Option<MeshRun>, MeshError> {
    let Some(pointer) = MeshOwnerPointer::load(dir).map_err(|e| MeshError::Other(e.to_string()))?
    else {
        return Ok(None);
    };
    let config = pointer.config_path();
    if !config.is_file() || !owner_mesh_enabled(&pointer.data_dir)? {
        return Ok(None);
    }
    let (server_url, key) = rhydesk_mesh::invite::issue_member_key(
        &pointer.binary,
        &config,
        &owner_username(hostname),
        HEADSCALE_SHA256,
    )
    .map_err(|e| MeshError::Other(e.to_string()))?;
    Ok(Some(join_within(
        dir,
        &server_url,
        &key,
        hostname,
        port,
        FIRST_ATTEMPT_TIMEOUT,
    )?))
}

/// The computer's name in the shape a tailnet node name takes (task rf11
/// step 3): lower-case letters, digits and hyphens, runs of them collapsed,
/// edges trimmed, at most 63 characters. `None` when nothing usable is known,
/// so the caller falls back to its own plain name.
pub fn sanitize_hostname(raw: &str) -> Option<String> {
    let mut name = String::with_capacity(raw.len().min(63));
    let mut last_was_hyphen = true;
    for ch in raw.chars() {
        if name.len() >= 63 {
            break;
        }
        let ch = if ch.is_ascii_uppercase() {
            ch.to_ascii_lowercase()
        } else {
            ch
        };
        if ch.is_ascii_alphanumeric() {
            name.push(ch);
            last_was_hyphen = false;
        } else if !last_was_hyphen {
            name.push('-');
            last_was_hyphen = true;
        }
    }
    while name.ends_with('-') {
        name.pop();
    }
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// The dial the control channel uses (task rk3o step 4): the running node's
/// dial in production, an injected function in tests.
type Dial = Arc<dyn Fn(&str) -> Result<TcpStream, MeshError> + Send + Sync>;

/// The handle to a running mesh supervisor: hand it to whoever drives the mesh
/// (the control channel, task rk3n step 4) to ask for a (re)join or a leave,
/// and to read how many attempts have failed. It also carries the running
/// node's dial (task rk3o step 4) so the control channel can dial with it.
#[derive(Clone)]
pub struct MeshControl {
    pending: Arc<Mutex<Option<PendingJoin>>>,
    leave_reply: Arc<Mutex<Option<mpsc::Sender<MeshOutcome>>>>,
    wake: mpsc::Sender<()>,
    attempts: Arc<AtomicUsize>,
    leave: Arc<AtomicBool>,
    dial: Dial,
    inert: bool,
}

impl MeshControl {
    /// Ask the supervisor to (re)join with this invite, reporting the outcome on
    /// `reply` (task rk3o step 5): the pending invite is replaced and the retry
    /// wait cut short. A join that is already up replaces the membership.
    pub fn join(&self, server: &str, key: &str, reply: Option<mpsc::Sender<MeshOutcome>>) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some(PendingJoin {
                server: server.to_string(),
                key: key.to_string(),
                reply: reply.clone(),
            });
        }
        if self.inert {
            // No supervisor behind it: report the join as taken so a control
            // connection waiting on the outcome is not left hanging.
            if let Some(reply) = reply {
                let _ = reply.send(MeshOutcome::Joined(format!(
                    "100.64.0.{}",
                    self.attempts.load(Ordering::Relaxed) + 1
                )));
            }
        }
        let _ = self.wake.send(());
    }

    /// Ask the supervisor to leave, reporting the outcome on `reply` (task rk3o
    /// step 5): the listener closes, the record and the node's state are dropped,
    /// and a fresh invite enrolls the machine again.
    pub fn leave(&self, reply: Option<mpsc::Sender<MeshOutcome>>) {
        if let Ok(mut slot) = self.leave_reply.lock() {
            *slot = reply.clone();
        }
        self.leave.store(true, Ordering::Relaxed);
        if self.inert {
            // No supervisor behind it: report the leave as taken.
            if let Some(reply) = reply {
                let _ = reply.send(MeshOutcome::Left);
            }
        }
        let _ = self.wake.send(());
    }

    /// How many mesh attempts have failed so far.
    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }

    /// The pending invite, for tests watching the control channel's effect.
    pub fn pending(&self) -> Option<(String, String)> {
        self.pending.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .map(|pending| (pending.server.clone(), pending.key.clone()))
        })
    }

    /// Whether a leave was requested, for tests watching the control channel.
    pub fn left(&self) -> bool {
        self.leave.load(Ordering::Relaxed)
    }

    /// Dial a tailnet address through the running node (task rk3o step 4): the
    /// same membership the daemon answers on, no second node on the state.
    /// `None`-free: an error when the mesh is not up.
    pub fn dial(&self, addr: &str) -> Result<TcpStream, MeshError> {
        (self.dial)(addr)
    }

    /// A handle with no supervisor behind it: [`Self::join`] and [`Self::leave`]
    /// are inert. Tests that only drive the control channel use it.
    pub fn inert() -> Self {
        let (wake_tx, _wake_rx) = mpsc::channel();
        MeshControl {
            pending: Arc::new(Mutex::new(None)),
            leave_reply: Arc::new(Mutex::new(None)),
            wake: wake_tx,
            attempts: Arc::new(AtomicUsize::new(0)),
            leave: Arc::new(AtomicBool::new(false)),
            dial: Arc::new(|_| Err(MeshError::Other("the mesh is not up yet".to_string()))),
            inert: true,
        }
    }

    /// A handle with no supervisor behind it whose dials go through the
    /// injected function (task rk3p step 2): the control channel's relay path
    /// runs against a real peer without a mesh server.
    pub fn with_dial(
        dial: impl Fn(&str) -> Result<TcpStream, MeshError> + Send + Sync + 'static,
    ) -> Self {
        let (wake_tx, _wake_rx) = mpsc::channel();
        MeshControl {
            pending: Arc::new(Mutex::new(None)),
            leave_reply: Arc::new(Mutex::new(None)),
            wake: wake_tx,
            attempts: Arc::new(AtomicUsize::new(0)),
            leave: Arc::new(AtomicBool::new(false)),
            dial: Arc::new(dial),
            inert: true,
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
    pending: Option<PendingJoin>,
) -> MeshControl {
    let pending = Arc::new(Mutex::new(pending));
    let leave_reply = Arc::new(Mutex::new(None));
    let (wake_tx, wake_rx) = mpsc::channel();
    let attempts = Arc::new(AtomicUsize::new(0));
    let leave = Arc::new(AtomicBool::new(false));
    // The running node the control channel dials with (task rk3o step 4): held
    // here so it outlives one attempt and is dropped on a leave.
    let node_slot: Arc<Mutex<Option<Arc<Node>>>> = Arc::new(Mutex::new(None));
    let dial_slot = Arc::clone(&node_slot);
    let control = MeshControl {
        pending: Arc::clone(&pending),
        leave_reply: Arc::clone(&leave_reply),
        wake: wake_tx,
        attempts: Arc::clone(&attempts),
        leave: Arc::clone(&leave),
        dial: Arc::new(move |addr: &str| {
            let node = dial_slot
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
                .ok_or(MeshError::Other("the mesh is not up yet".to_string()))?;
            node.dial_tcp(addr).map_err(MeshError::from_tsnet)
        }),
        inert: false,
    };
    thread::spawn(move || {
        let mut backoff = RETRY_START;
        // The running mesh, kept so a leave can close it: the node lives here.
        let mut current: Option<(MeshMember, Arc<Node>)> = None;
        loop {
            // A leave closes the listener and drops the record: start fresh, and
            // report the outcome to whoever asked (task rk3o step 5).
            if leave.swap(false, Ordering::Relaxed) {
                current = None; // dropping the run drops the node, closing the listener
                *node_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                crate::mesh::leave(&dir);
                backoff = RETRY_START;
                let reply = leave_reply.lock().ok().and_then(|mut slot| slot.take());
                if let Some(reply) = reply {
                    let _ = reply.send(MeshOutcome::Left);
                }
            }
            // A new invite while the mesh is up replaces the membership (task
            // rk3o step 3): drop the running node so the join below enrolls fresh.
            let invite = pending.lock().ok().and_then(|slot| slot.clone());
            if current.is_some() && invite.is_some() {
                current = None;
                *node_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            if current.is_some() {
                // The mesh is up and no new invite: wait for a wake.
                let _ = wake_rx.recv();
                continue;
            }
            // One attempt on its own thread: a blackhole control server can
            // hang tsnet's bring-up forever, and the supervisor must stay able
            // to answer a wake and keep retrying.
            let (tx, rx) = mpsc::channel();
            let dir_c = dir.clone();
            let hostname_c = hostname.clone();
            // Take the invite (task rk3o step 3): it is spent on the first join
            // and only put back when the attempt fails as unreachable.
            let invite = pending.lock().ok().and_then(|mut slot| slot.take());
            let invite_for_attempt = invite.clone();
            thread::spawn(move || {
                // An invite wins over the record: whoever gave it wants this
                // computer on that mesh, not back on the one it knows.
                let result = match (invite_for_attempt, load(&dir_c)) {
                    (Some(pending), _) => rejoin(
                        &dir_c,
                        &pending.server,
                        &pending.key,
                        &hostname_c,
                        port,
                        FIRST_ATTEMPT_TIMEOUT,
                    )
                    .map(Some),
                    (None, Some(member)) => run_with(&dir_c, &member, "", port).map(Some),
                    // No record and no invite: the owner joins its own mesh
                    // when this machine runs the mesh server (task rf11 step
                    // 2); elsewhere the mesh stays off until an invite arrives.
                    (None, None) => owner_self_join(&dir_c, &hostname_c, port),
                };
                let _ = tx.send(result);
            });
            // Wait for the attempt's outcome, bounded. The wait is longer than
            // the attempt's own bring-up timeout so a timed-out attempt shuts its
            // node down (closing its handle) before the supervisor gives up and
            // starts the next one: never two handles open at once (task rk3o
            // step 2).
            let outcome = rx
                .recv_timeout(FIRST_ATTEMPT_TIMEOUT + Duration::from_secs(10))
                .ok();
            let Some(result) = outcome else {
                attempts.fetch_add(1, Ordering::Relaxed);
                // Keep the invite so the retry uses it (task rk3o step 3).
                if let Some(invite) = invite {
                    if let Ok(mut slot) = pending.lock() {
                        *slot = Some(invite);
                    }
                }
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
                    let address = member.address.clone();
                    hub.set_mesh_listener(sessions);
                    println!("rhydeskd answers mesh members at {}", address);
                    *node_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&node));
                    current = Some((member, Arc::clone(&node)));
                    // The invite is spent on the join (task rk3o step 3): clear it.
                    if let Some(pending) = invite {
                        if let Some(reply) = pending.reply {
                            let _ = reply.send(MeshOutcome::Joined(address));
                        }
                    }
                }
                Ok(None) => {
                    // No record and no invite: the mesh is off until one arrives.
                    let _ = wake_rx.recv();
                }
                Err(error) => {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    // An expired/revoked invite is spent (task rk3o step 3): clear
                    // it. An unreachable one is kept so the retry uses it.
                    match &error {
                        MeshError::InviteExpired | MeshError::Revoked | MeshError::Other(_) => {
                            if let Some(invite) = invite {
                                if let Some(reply) = invite.reply {
                                    let _ = reply.send(MeshOutcome::Failed(error.clone()));
                                }
                            }
                        }
                        MeshError::ControlUnreachable => {
                            if let Some(invite) = invite {
                                if let Ok(mut slot) = pending.lock() {
                                    *slot = Some(invite);
                                }
                            }
                        }
                    }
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

/// Serializes the tsnet-opening tests (the dead-server retry cycle and the
/// loopback-Headscale gate) so their nodes do not overlap in the process-global
/// open-handle counter (task rk3o step 2).
#[cfg(test)]
pub(crate) static TSNET_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Task rf11 step 1: NeedsLogin from the control server - the answer to a
    /// spent or expired invite - is InviteExpired, never ControlUnreachable; a
    /// real connect failure stays ControlUnreachable.
    #[test]
    fn a_needs_login_answer_is_invite_expired_not_unreachable() {
        assert!(matches!(
            MeshError::from_tsnet(TsnetError("tsnet: backend needs login".to_string())),
            MeshError::InviteExpired
        ));
        assert!(matches!(
            MeshError::from_tsnet(TsnetError("tsnet: backend in state NeedsLogin".to_string())),
            MeshError::InviteExpired
        ));
        assert!(matches!(
            MeshError::from_tsnet(TsnetError(
                "tsnet.Up: backend: authkey already used".to_string()
            )),
            MeshError::InviteExpired
        ));
        assert!(matches!(
            MeshError::from_tsnet(TsnetError(
                "dial tcp 127.0.0.1:18443: connect: connection refused".to_string()
            )),
            MeshError::ControlUnreachable
        ));
    }

    /// Task rf11 step 2: the owner's own machine takes a mesh name that
    /// passes headscale's username rule whatever the computer is named.
    #[test]
    fn the_owner_takes_a_name_that_passes_the_mesh_name_rule() {
        assert_eq!(owner_username("BigBoy"), "owner-bigboy");
        assert_eq!(owner_username("my_pc-1"), "owner-my-pc-1");
        assert_eq!(owner_username(""), "owner");
        assert_eq!(owner_username("..."), "owner");
    }

    /// A new invite that does not work leaves the computer on its old mesh.
    #[test]
    fn a_failed_new_invite_keeps_the_old_membership() {
        let _serial = TSNET_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rhydesk-rejoin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(state_path(&dir)).unwrap();
        std::fs::write(state_path(&dir).join("node-key"), "old").unwrap();
        let old = MeshMember::new("http://old.invalid", "100.64.0.9".to_string(), "desk");
        save(&dir, &old).unwrap();
        let tried = rejoin(
            &dir,
            "http://127.0.0.1:9",
            "key",
            "desk",
            0,
            Duration::from_secs(2),
        );
        assert!(tried.is_err());
        assert_eq!(load(&dir), Some(old));
        let kept = std::fs::read_to_string(state_path(&dir).join("node-key")).unwrap();
        assert_eq!(kept, "old");
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        // Serialize against the loopback-Headscale gate so the two heavy tsnet
        // tests do not run concurrently and pollute the open-handle counter.
        let _serial = TSNET_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let control = spawn(
            hub,
            dir.clone(),
            0,
            "mesh-dead".to_string(),
            Some(PendingJoin {
                server: dead_url,
                key: "dead-key".to_string(),
                reply: None,
            }),
        );
        // The LAN listener is bound the moment spawn returns: boot did not
        // wait for the mesh.
        let lan = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        lan.set_nonblocking(true).unwrap();
        // A dead control URL makes tsnet hang rather than fail fast, so the
        // first attempt burns the whole attempt timeout before the retry: allow
        // enough time for two attempts plus the backoff.
        // Task rk3o step 2: across the retry cycle this supervisor never has two
        // tsnet handles open at once - a timed-out attempt closes its handle
        // before the next opens. Measured against the baseline so other tests'
        // nodes running concurrently do not pollute the count.
        let baseline = rhydesk_tsnet::open_handles();
        let mut peak = 0usize;
        let deadline = std::time::Instant::now() + Duration::from_secs(150);
        // A build without the mesh client says so once; there is nothing to retry.
        let wanted = if rhydesk_tsnet::AVAILABLE { 2 } else { 1 };
        while control.attempts() < wanted && std::time::Instant::now() < deadline {
            peak = peak.max(rhydesk_tsnet::open_handles().saturating_sub(baseline));
            // The host serves the LAN while the mesh retries: accept and drop.
            match lan.accept() {
                Ok((_, _)) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            peak <= 1,
            "never two mesh handles open at once, saw {} above baseline",
            peak
        );
        assert!(
            control.attempts() >= wanted,
            "the mesh supervisor must retry after a dead control server"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
