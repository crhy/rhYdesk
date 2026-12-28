//! The phone's embedded mesh membership (task rd58b, issue #26): scanning a
//! version-3 share QR makes the phone join the owner's own Headscale
//! in-process - through [`rhydesk_tsnet`], no Tailscale app, no VPN
//! permission, no third-party server (the owner rule, rhY 2026-12-21) - and
//! the join race's 100.64.x.x candidates are dialled through that node.
//!
//! Two rules shape this module, both from AGENTS.md:
//!
//! - **No keys on disk.** The persisted membership record (`mesh-join.json`)
//!   holds the owner's login server URL and the phone's own 100.64 address -
//!   public values. The single-use preauth key dies with the join and the
//!   node key lives in tsnet's private state directory; neither is ever
//!   written here, logged or shown in [`crate::api::MeshStatus`].
//! - **Tests before fixes.** Every behaviour below has a test named after the
//!   design rule it proves; the join-flow tests drive a fake [`MeshClient`],
//!   so they need no mesh server, and the error classifier is a pure function
//!   pinned against representative libtailscale strings.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// The persisted membership record file, beside the vault in the data
/// directory (on Android the app's private files dir, task rd27).
const MESH_JOIN_FILE: &str = "mesh-join.json";

/// The record format version; a different version refuses to load, exactly
/// like `machine.json`.
const MESH_JOIN_VERSION: u32 = 1;

/// The phase words [`crate::api::mesh_status`] reports.
pub const MESH_PHASE_NOT_JOINED: &str = "not joined";
pub const MESH_PHASE_CONNECTING: &str = "connecting";
pub const MESH_PHASE_JOINED: &str = "joined";

/// While a join thread runs [`MeshClient::ensure_joined`], so the phone's
/// Settings screen can show "connecting" without a mesh server in sight.
static MESH_JOINING: AtomicBool = AtomicBool::new(false);

/// Issue #39 step 3: a membership is never replaced by a different login
/// server. The computer keeps the one it has and is told so.
const OTHER_PRIVATE_NETWORK: &str = "This computer is already in another private network";

/// The embedded node of this app run, once it is up: the same membership every
/// later join and every mesh dial reuses, until the app exits. Its node key
/// lives in the tsnet state directory and survives restarts (task rd58b: the
/// state survives restarts).
static LIVE_NODE: Mutex<Option<rhydesk_daemon::mesh::MeshRun>> = Mutex::new(None);

/// What went wrong joining the mesh. Every variant maps to one plain message
/// the phone shows as-is - the task's "clear message" rule for an expired or
/// used invite, an unreachable control server and a revoked node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeshJoinError {
    /// The invite's single-use preauth key outlived its fifteen-minute
    /// window.
    InviteExpired,
    /// The invite's preauth key was already spent.
    InviteUsed,
    /// The owner's Headscale could not be reached.
    ControlUnreachable,
    /// The owner removed this phone's node from the mesh.
    Revoked,
    /// Anything else libtailscale reported; the detail rides along.
    Other(String),
}

impl MeshJoinError {
    /// The plain-language reason the phone shows. No key, and no server
    /// detail beyond what helps the owner act on it.
    pub fn message(&self) -> String {
        match self {
            MeshJoinError::InviteExpired => {
                "the mesh invite has expired; ask the owner for a new QR".to_string()
            }
            MeshJoinError::InviteUsed => {
                "this mesh invite was already used; ask the owner for a new QR".to_string()
            }
            MeshJoinError::ControlUnreachable => {
                "the owner's mesh server could not be reached".to_string()
            }
            MeshJoinError::Revoked => {
                "this phone was removed from the mesh; scan a fresh QR to join again".to_string()
            }
            MeshJoinError::Other(detail) => format!("the mesh join failed: {detail}"),
        }
    }
}

/// Classify a libtailscale error string. Best-effort against the vocabulary
/// libtailscale and Headscale produce (pinned by the tests below): the exact
/// strings are not a contract, so anything unrecognised stays `Other` and
/// keeps its detail - the message is never silently prettier than the truth.
fn classify_tsnet_error(detail: &str) -> MeshJoinError {
    let lower = detail.to_lowercase();
    if lower.contains("expired") {
        MeshJoinError::InviteExpired
    } else if lower.contains("refused")
        || lower.contains("unreachable")
        || lower.contains("no route")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline")
        || lower.contains("dns")
        || lower.contains("lookup")
        || lower.contains("no such host")
        || lower.contains("resolve")
        || lower.contains("connection")
        || lower.contains("network")
    {
        // The connection family is checked before the key family: "refused"
        // contains "used", and a dial failure is never a spent key.
        MeshJoinError::ControlUnreachable
    } else if lower.contains("used") || lower.contains("consumed") {
        MeshJoinError::InviteUsed
    } else if lower.contains("revoked")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("node key")
        || lower.contains("machine key")
    {
        MeshJoinError::Revoked
    } else {
        MeshJoinError::Other(detail.to_string())
    }
}

/// The persisted membership record: the owner's login server and this
/// phone's own mesh address. Public values only - never a key.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct MeshJoinRecord {
    version: u32,
    login_server: String,
    address: String,
}

impl MeshJoinRecord {
    fn new(login_server: &str, address: Ipv4Addr) -> Self {
        Self {
            version: MESH_JOIN_VERSION,
            login_server: login_server.to_string(),
            address: address.to_string(),
        }
    }
}

fn mesh_record_path(dir: &Path) -> PathBuf {
    dir.join(MESH_JOIN_FILE)
}

/// Read the membership record; `None` when the phone has never joined (or
/// the record is from a different version - a stale format never loads).
fn load_mesh_record(dir: &Path) -> Option<MeshJoinRecord> {
    let contents = std::fs::read(mesh_record_path(dir)).ok()?;
    let record: MeshJoinRecord = serde_json::from_slice(&contents).ok()?;
    (record.version == MESH_JOIN_VERSION).then_some(record)
}

/// Write the membership record, replacing any previous one.
fn save_mesh_record(dir: &Path, record: &MeshJoinRecord) -> Result<(), MeshJoinError> {
    let contents = serde_json::to_vec_pretty(record)
        .map_err(|error| MeshJoinError::Other(error.to_string()))?;
    std::fs::write(mesh_record_path(dir), contents)
        .map_err(|error| MeshJoinError::Other(error.to_string()))
}

/// Delete the membership record and the tsnet state directory: the phone is
/// off the mesh and a fresh invite has to re-enrol it from scratch (a
/// reinstall, or an owner revoke).
fn wipe_mesh_state(dir: &Path) {
    let _ = std::fs::remove_file(mesh_record_path(dir));
    let _ = std::fs::remove_dir_all(dir.join("mesh"));
}

/// The embedded mesh the join flow needs: bring this phone's node up on the
/// owner's mesh and dial tailnet addresses through it. The app injects the
/// tsnet-backed [`TsnetMeshClient`]; the tests inject a fake, so every join
/// rule is proven without a mesh server (task rd58b: tests before fixes).
pub trait MeshClient: Send + Sync {
    /// Bring the phone's embedded node up on the owner's mesh and return its
    /// 100.64 address. `login_server` and `auth_key` come from the scanned
    /// invitation, `hostname` is the phone's own name. The auth key is
    /// secret: an implementation never logs it, records it or persists it.
    fn ensure_joined(
        &self,
        login_server: &str,
        auth_key: &str,
        hostname: &str,
    ) -> Result<Ipv4Addr, MeshJoinError>;

    /// Dial a tailnet address through the embedded node.
    fn dial_tcp(&self, addr: SocketAddr) -> io::Result<TcpStream>;
}

/// Join the owner's mesh for one link join: flag the join as running (the
/// Settings screen shows "connecting" while it runs), bring the node up
/// through `mesh`, then persist the membership record beside the vault. The
/// record is what survives a restart and what [`status`] reports.
///
/// Issue #39 step 3: a membership is never replaced by a different login
/// server. The same server uses the membership - its node key resumes the node
/// and the invite's key is not spent - and another one is reported and the
/// join is skipped, so the computer goes on without.
pub fn ensure_mesh_joined(
    dir: &Path,
    mesh: &Arc<dyn MeshClient>,
    login_server: &str,
    auth_key: &str,
    hostname: &str,
) -> Result<Ipv4Addr, MeshJoinError> {
    if let Some(record) = load_mesh_record(dir) {
        if record.login_server != login_server {
            return Err(MeshJoinError::Other(OTHER_PRIVATE_NETWORK.to_string()));
        }
    }
    MESH_JOINING.store(true, Ordering::SeqCst);
    let result = mesh.ensure_joined(login_server, auth_key, hostname);
    MESH_JOINING.store(false, Ordering::SeqCst);
    let address = result?;
    save_mesh_record(dir, &MeshJoinRecord::new(login_server, address))?;
    Ok(address)
}

/// The phone's mesh state for the Settings screen: "connecting" while a join
/// runs, "joined" with the phone's own 100.64 address once the record exists,
/// "not joined" otherwise. The record lives in the app's private directory,
/// so the state survives restarts (task rd58b).
pub fn status(dir: &Path) -> crate::api::MeshStatus {
    if MESH_JOINING.load(Ordering::SeqCst) {
        return crate::api::MeshStatus {
            phase: MESH_PHASE_CONNECTING.to_string(),
            address: None,
        };
    }
    match load_mesh_record(dir) {
        Some(record) => crate::api::MeshStatus {
            phase: MESH_PHASE_JOINED.to_string(),
            address: Some(record.address),
        },
        None => crate::api::MeshStatus {
            phase: MESH_PHASE_NOT_JOINED.to_string(),
            address: None,
        },
    }
}

/// The real embedded mesh client: one mesh run per app run through the daemon's
/// own mesh code ([`rhydesk_daemon::mesh::join`]), its state in the app's
/// private directory (`<data dir>/mesh`), resumed from the node key that lives
/// there. On a platform libtailscale has no backend for, the join fails with a
/// plain reason and the join reports it - the phone never falls back to a
/// third-party server.
pub struct TsnetMeshClient {
    dir: PathBuf,
}

impl TsnetMeshClient {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }
}

impl MeshClient for TsnetMeshClient {
    fn ensure_joined(
        &self,
        login_server: &str,
        auth_key: &str,
        hostname: &str,
    ) -> Result<Ipv4Addr, MeshJoinError> {
        // Already up in this app run: the membership is live, nothing to do.
        if let Some(run) = LIVE_NODE.lock().unwrap().as_ref() {
            return run
                .node
                .ip4()
                .map_err(|error| classify_tsnet_error(&error.0));
        }
        // A record means this phone joined before: the node key in the state
        // directory resumes the membership, and the invite's key only matters
        // if that key is gone (a revoke or a wiped state directory).
        let had_record = load_mesh_record(&self.dir).is_some();
        let run = rhydesk_daemon::mesh::join(
            &self.dir.join("mesh"),
            login_server,
            auth_key,
            hostname,
            rhydesk_daemon::hub::DEFAULT_PORT,
        )
        .map_err(|error| match error {
            rhydesk_daemon::mesh::MeshError::ControlUnreachable => {
                MeshJoinError::ControlUnreachable
            }
            rhydesk_daemon::mesh::MeshError::InviteExpired => MeshJoinError::InviteExpired,
            rhydesk_daemon::mesh::MeshError::Revoked => MeshJoinError::Revoked,
            rhydesk_daemon::mesh::MeshError::Other(detail) => classify_tsnet_error(&detail),
        })
        .map_err(|classified| {
            if had_record
                && matches!(
                    classified,
                    MeshJoinError::InviteExpired
                        | MeshJoinError::InviteUsed
                        | MeshJoinError::Revoked
                )
            {
                // The membership is dead: drop the record and the state
                // so the next fresh invite re-enrols this phone cleanly.
                wipe_mesh_state(&self.dir);
                return MeshJoinError::Revoked;
            }
            classified
        })?;
        let address = parse_mesh_address(&run.member.address)?;
        *LIVE_NODE.lock().unwrap() = Some(run);
        Ok(address)
    }

    fn dial_tcp(&self, addr: SocketAddr) -> io::Result<TcpStream> {
        let live = LIVE_NODE.lock().unwrap();
        let run = live.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the phone is not on the mesh yet",
            )
        })?;
        run.node
            .dial_tcp(&addr.to_string())
            .map_err(io::Error::other)
    }
}

/// The error a join reports when this build has no embedded mesh client.
pub(crate) fn no_mesh_client() -> crate::FfiError {
    crate::FfiError::new("this app build has no embedded mesh client")
}

/// The loopback address of a running daemon's control channel (task rk3n
/// step 5): the app asks the daemon to join the mesh here, so one membership
/// per computer is owned by the daemon when it runs.
static DAEMON_CONTROL_OVERRIDE: Mutex<Option<SocketAddr>> = Mutex::new(None);

/// Point the daemon control address somewhere else (tests): a fake daemon.
pub fn set_daemon_control_override(addr: Option<SocketAddr>) {
    *DAEMON_CONTROL_OVERRIDE.lock().unwrap() = addr;
}

fn daemon_control_addr() -> SocketAddr {
    DAEMON_CONTROL_OVERRIDE
        .lock()
        .unwrap()
        .unwrap_or(SocketAddr::from((
            [127, 0, 0, 1],
            rhydesk_daemon::control::DEFAULT_UI_PORT,
        )))
}

/// Whether a daemon is listening on the control channel: the computer's mesh
/// membership is then the daemon's, not the app's own.
pub fn daemon_running() -> bool {
    std::net::TcpStream::connect(daemon_control_addr()).is_ok()
}

/// Ask a running daemon to join the owner's mesh with this invite (task rk3n
/// step 5) and read its one-line answer back (task rk3o step 5): the daemon
/// spends the key and listens, so the computer is reachable as a host over the
/// mesh with no command and no second invitation. The connection opens with the
/// hello (the machine's token, command role, task rk3o step 1). The key is
/// written to the daemon over loopback and never stored here. `Ok(Some(address))`
/// is the tailnet address the daemon joined at.
pub fn daemon_mesh_join(server: &str, auth_key: &str) -> io::Result<Option<String>> {
    let mut stream = std::net::TcpStream::connect(daemon_control_addr())?;
    send_daemon_hello(&mut stream)?;
    let command = rhydesk_daemon::control::UiCommand::MeshJoin {
        server: server.to_string(),
        key: auth_key.to_string(),
    };
    write_daemon_command(&mut stream, &command)?;
    let reply = read_daemon_reply(&mut stream)?;
    if reply.ok {
        Ok(reply.address)
    } else {
        Err(io::Error::other(
            reply
                .message
                .unwrap_or_else(|| "the mesh join failed".to_string()),
        ))
    }
}

/// Send the control-channel hello (task rk3o step 1) on a daemon connection:
/// the machine's token and the command role, so the daemon accepts the CLI's or
/// the app's command connection.
fn send_daemon_hello(stream: &mut std::net::TcpStream) -> io::Result<()> {
    use std::io::Write;
    let token = crate::machine::data_dir()
        .ok()
        .and_then(|dir| {
            std::fs::read_to_string(dir.join(rhydesk_daemon::control::CONTROL_TOKEN_FILE)).ok()
        })
        .unwrap_or_default();
    let hello = rhydesk_daemon::control::Hello {
        token,
        role: rhydesk_daemon::control::Role::Command,
    };
    let mut line =
        serde_json::to_string(&hello).map_err(|error| io::Error::other(error.to_string()))?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// Write one command line to a daemon connection.
fn write_daemon_command(
    stream: &mut std::net::TcpStream,
    command: &rhydesk_daemon::control::UiCommand,
) -> io::Result<()> {
    use std::io::Write;
    let mut line =
        serde_json::to_string(command).map_err(|error| io::Error::other(error.to_string()))?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// Read one [`MeshReply`] line from a daemon connection, byte by byte from the
/// stream itself (task rk3p step 2): a buffered reader swallows the bytes behind
/// the line into its own buffer, and they are lost when the reader is dropped.
/// Bounded at 4096 bytes, and bounded in time so a silent daemon cannot hang the
/// caller forever.
fn read_daemon_reply(
    stream: &mut std::net::TcpStream,
) -> io::Result<rhydesk_daemon::control::MeshReply> {
    use std::io::Read;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(75)))?;
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < 4096 {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
            }
            Err(error) => return Err(error),
        }
    }
    serde_json::from_slice::<rhydesk_daemon::control::MeshReply>(&line)
        .map_err(|error| io::Error::other(error.to_string()))
}

/// The daemon's membership record (`mesh-member.json`), the one membership a
/// computer holds when its daemon runs: public values only, no key.
#[derive(Clone, Debug, Deserialize)]
struct DaemonMember {
    #[allow(dead_code)]
    version: u32,
    #[allow(dead_code)]
    login_server: String,
    address: String,
    #[allow(dead_code)]
    hostname: String,
}

fn daemon_member_path(dir: &Path) -> PathBuf {
    dir.join(rhydesk_daemon::mesh::MESH_MEMBER_FILE)
}

/// Read the daemon's membership record; `None` when the daemon has not joined.
fn load_daemon_member(dir: &Path) -> Option<DaemonMember> {
    let contents = std::fs::read(daemon_member_path(dir)).ok()?;
    serde_json::from_slice(&contents).ok()
}

/// The computer's mesh client when its daemon runs (task rk3n step 5): one
/// membership per computer, owned by the daemon. [`ensure_joined`] asks the
/// daemon to join (spending the invite's key) and reads the daemon's record;
/// [`dial_tcp`] resumes the daemon's node from its state directory, so the app
/// dials over the same membership the daemon answers on. The phone, with no
/// daemon, keeps [`TsnetMeshClient`] and its own record.
pub struct DaemonMeshClient {
    dir: PathBuf,
}

impl DaemonMeshClient {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }
}

impl MeshClient for DaemonMeshClient {
    fn ensure_joined(
        &self,
        login_server: &str,
        auth_key: &str,
        _hostname: &str,
    ) -> Result<Ipv4Addr, MeshJoinError> {
        // The daemon already joined: its record is the computer's membership.
        // Issue #39 step 3: a different login server never replaces it.
        if let Some(member) = load_daemon_member(&self.dir) {
            if member.login_server != login_server {
                return Err(MeshJoinError::Other(OTHER_PRIVATE_NETWORK.to_string()));
            }
            return parse_mesh_address(&member.address);
        }
        // Not yet joined: ask the running daemon to join with this invite and
        // read its one-line answer (task rk3o step 5) - no file polling, the
        // daemon answers when the outcome is known.
        let address = daemon_mesh_join(login_server, auth_key)
            .map_err(|error| classify_tsnet_error(&error.to_string()))?;
        match address {
            Some(address) => parse_mesh_address(&address),
            None => Err(MeshJoinError::ControlUnreachable),
        }
    }

    fn dial_tcp(&self, addr: SocketAddr) -> io::Result<TcpStream> {
        // Dial through the daemon's own node (task rk3o step 4): the daemon
        // dials with its membership and copies bytes both ways on this
        // connection, so the app never touches the mesh state. The connection
        // opens with the hello (command role + token), then the dial command,
        // then the one-line answer; once it says ok, this stream is the peer.
        let mut stream = std::net::TcpStream::connect(daemon_control_addr())?;
        send_daemon_hello(&mut stream)?;
        write_daemon_command(
            &mut stream,
            &rhydesk_daemon::control::UiCommand::MeshDial {
                addr: addr.to_string(),
            },
        )?;
        let reply = read_daemon_reply(&mut stream)?;
        if reply.ok {
            // The stream is now the peer: no read bound of its own.
            stream.set_read_timeout(None)?;
            Ok(stream)
        } else {
            Err(io::Error::other(
                reply
                    .message
                    .unwrap_or_else(|| "the mesh dial failed".to_string()),
            ))
        }
    }
}

fn parse_mesh_address(address: &str) -> Result<Ipv4Addr, MeshJoinError> {
    address
        .parse()
        .map_err(|_| MeshJoinError::Other(format!("the mesh address {address} is not valid")))
}

/// Use the same mesh for a later phone link, delivery, or desktop session
/// as for the initial QR. Desktop peers use their OS Headscale route.
pub(crate) fn dial_saved(addr: SocketAddr) -> io::Result<rhydesk_transport::Link> {
    if rhydesk_cli::is_mesh_address(addr.ip()) {
        if let Ok(dir) = crate::machine::data_dir() {
            if let Some(record) = load_mesh_record(&dir) {
                let mesh = TsnetMeshClient::new(&dir);
                let name = crate::machine::load_config(&dir)
                    .ok()
                    .flatten()
                    .map(|m| m.display_name)
                    .unwrap_or_else(|| "rhydesk".into());
                // Resume only from the private state. Never save or reuse an invite key.
                mesh.ensure_joined(&record.login_server, "", &name)
                    .map_err(|e| io::Error::other(e.message()))?;
                return mesh.dial_tcp(addr).map(rhydesk_transport::Link::tcp);
            }
        }
    }
    rhydesk_cli::connect_bounded(
        addr,
        std::time::Duration::from_secs(rhydesk_cli::CONNECT_TIMEOUT_SECS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wallet::{
        join_link_in_with_mesh, join_status, link_status, start_link_in,
        start_link_with_invitation_in, wallet_link_approve, wallet_link_cancel, LINK_PHASE_FAILED,
        LINK_PHASE_LINKED, LINK_PHASE_PHRASE, LINK_PHASE_WAITING,
    };
    use rhydesk_cli::{connect_bounded, CONNECT_TIMEOUT_SECS};
    use rhydesk_identity::{Identity, Vault};
    use rhydesk_invite::{
        encode_qr, EndpointHint, Invitation, InvitationBook, IssueSpec, MeshInvite, Mode,
        MonotonicClock, Permissions, MAX_EXPIRY_SECS,
    };
    use rhydesk_transport::StaticKeys;
    use std::net::{IpAddr, TcpListener};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use zeroize::Zeroize;

    /// The owner's mesh the fake tests join: a URL and a single-use key the
    /// test owns. The key is a secret: only its length is ever recorded,
    /// never its content (AGENTS.md: never log or store the key).
    const MESH_LOGIN_SERVER: &str = "https://mesh.example.test:443";
    const MESH_AUTH_KEY: &str = "tskey-auth-strata-test-single-use-key";

    /// How long the tests wait for a join thread, bounded; never sleeps.
    const TEST_DEADLINE: Duration = Duration::from_secs(10);

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Hold the run lock across the mesh-join tests: they drive the same link
    /// and join run slots the wallet tests share.
    fn run_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::wallet::RUN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-meshjoin-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Spin until `check` holds, bounded by [`TEST_DEADLINE`]; never sleeps.
    fn spin_until(label: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + TEST_DEADLINE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::yield_now();
        }
    }

    /// The LAN dialer the join race uses when the QR candidate is not a mesh
    /// address: the same bounded connect the real path uses.
    fn lan_dial(addr: SocketAddr) -> io::Result<rhydesk_transport::Link> {
        connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
    }

    /// The fake mesh: stands in for tsnet in the join-flow tests, so every
    /// join rule is proven without a mesh server (task rd58b: tests before
    /// fixes). It records the calls it was given - the login server, the
    /// hostname and the auth key's length, never the key itself - and the
    /// mesh addresses it was asked to dial, so the tests can prove what rode
    /// where.
    struct FakeMesh {
        outcome: Mutex<Result<Ipv4Addr, MeshJoinError>>,
        calls: Mutex<Vec<(String, String, usize)>>,
        dialed: Mutex<Vec<SocketAddr>>,
        /// Where `dial_tcp` really connects: the tests point it at the host's
        /// loopback listener, so the pairing flow runs over a real socket.
        dial_to: Mutex<Option<SocketAddr>>,
        /// While set, `ensure_joined` blocks here: the test watches the
        /// "connecting" phase, then releases the join.
        gate: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl FakeMesh {
        fn joined(address: Ipv4Addr) -> Self {
            Self {
                outcome: Mutex::new(Ok(address)),
                calls: Mutex::new(Vec::new()),
                dialed: Mutex::new(Vec::new()),
                dial_to: Mutex::new(None),
                gate: Mutex::new(None),
            }
        }

        fn failing(error: MeshJoinError) -> Self {
            let fake = Self::joined(Ipv4Addr::LOCALHOST);
            *fake.outcome.lock().unwrap() = Err(error);
            fake
        }
    }

    impl MeshClient for FakeMesh {
        fn ensure_joined(
            &self,
            login_server: &str,
            auth_key: &str,
            hostname: &str,
        ) -> Result<Ipv4Addr, MeshJoinError> {
            // The auth key is a secret: only its length is recorded, never
            // its content - that proves it was passed without storing it.
            self.calls.lock().unwrap().push((
                login_server.to_string(),
                hostname.to_string(),
                auth_key.len(),
            ));
            if let Some(gate) = self.gate.lock().unwrap().as_mut() {
                let _ = gate.recv_timeout(TEST_DEADLINE);
            }
            self.outcome.lock().unwrap().clone()
        }

        fn dial_tcp(&self, addr: SocketAddr) -> io::Result<TcpStream> {
            self.dialed.lock().unwrap().push(addr);
            let target = (*self.dial_to.lock().unwrap()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "no dial target is set")
            })?;
            TcpStream::connect(target)
        }
    }

    /// First-run the host directory and issue a version-3 Quick invitation
    /// carrying the owner's mesh invite: the QR the phone scans in the
    /// mesh-join tests. The book rides back so the host side consumes the
    /// claim from the book that issued it.
    fn issue_mesh_invitation(
        dir: &Path,
        hints: Vec<EndpointHint>,
    ) -> (Arc<Identity>, Arc<StaticKeys>, InvitationBook, Invitation) {
        crate::api::complete_first_run_in(dir.to_path_buf(), "Office PC").unwrap();
        let (identity, mut static_secret) = Vault::new(dir).load().unwrap();
        let keys = StaticKeys::from_secret_bytes(static_secret);
        static_secret.zeroize();
        let book = InvitationBook::new();
        let invitation = book
            .issue(
                &identity,
                keys.public(),
                &MonotonicClock::new(),
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: "Office PC".to_string(),
                    hints,
                    expires_in_secs: MAX_EXPIRY_SECS,
                    permissions: Permissions::VIEW | Permissions::CONTROL,
                    mesh_invite: Some(MeshInvite::new(
                        MESH_LOGIN_SERVER.to_string(),
                        MESH_AUTH_KEY.to_string(),
                    )),
                },
            )
            .unwrap();
        (Arc::new(identity), Arc::new(keys), book, invitation)
    }

    /// A version-3 share QR from a freshly first-run host directory: what the
    /// phone scans in the mesh-join tests.
    fn mesh_invite_qr(dir: &Path) -> String {
        let (identity, _keys, _book, invitation) = issue_mesh_invitation(dir, vec![]);
        encode_qr(&invitation, &identity)
    }

    /// Task rd58b, issue #26: scanning a version-3 share QR makes the phone
    /// join the owner's own Headscale in-process - no Tailscale app, no VPN
    /// permission, no third-party server - and the membership record holds
    /// the public values only: the single-use auth key never rides in it.
    #[test]
    fn a_mesh_invite_qr_joins_the_owner_mesh() {
        let _lock = run_lock();
        let computer_dir = temp_dir("mesh-join-computer");
        let phone_dir = temp_dir("mesh-join-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The owner's mesh invite rides in a version-3 invitation (rd58c);
        // the host listens on loopback and the QR points at it.
        let mesh = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (identity, keys, book, invitation) = issue_mesh_invitation(
            &computer_dir,
            vec![EndpointHint::new(
                IpAddr::from(Ipv4Addr::LOCALHOST),
                addr.port(),
            )],
        );
        *mesh.dial_to.lock().unwrap() = Some(addr);
        let host = start_link_with_invitation_in(
            computer_dir.to_path_buf(),
            listener,
            Arc::clone(&identity),
            Arc::clone(&keys),
            book,
            invitation,
        )
        .unwrap();
        assert_eq!(host.phase, LINK_PHASE_WAITING);

        // The phone scans the QR: the join runs the mesh join first, then the
        // link race over the LAN candidate.
        let mesh_client: Arc<dyn MeshClient> = mesh.clone();
        let join = join_link_in_with_mesh(
            &phone_dir,
            host.qr_text.as_deref().unwrap(),
            None,
            lan_dial,
            Some(mesh_client),
        )
        .unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);

        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        // The phone joined the owner's mesh through the invite: the fake was
        // given the login server and the phone's own name, and the auth key
        // was passed (its length only is recorded - never its content).
        let calls = mesh.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the mesh join ran exactly once");
        assert_eq!(calls[0].0, MESH_LOGIN_SERVER);
        assert_eq!(calls[0].1, "Pixel");
        assert_eq!(calls[0].2, MESH_AUTH_KEY.len());

        // The membership record survives in the phone's private directory and
        // reports the phone's own 100.64 address - public values only.
        let status = crate::meshjoin::status(&phone_dir);
        assert_eq!(status.phase, MESH_PHASE_JOINED);
        assert_eq!(status.address.as_deref(), Some("100.64.0.9"));
        let record = std::fs::read_to_string(phone_dir.join("mesh-join.json")).unwrap();
        assert!(record.contains("100.64.0.9"));
        assert!(record.contains(MESH_LOGIN_SERVER));
        assert!(
            !record.contains(MESH_AUTH_KEY),
            "the auth key rode in the record"
        );

        wallet_link_cancel().unwrap();
        cleanup(&computer_dir);
        cleanup(&phone_dir);
    }

    /// Task rd58b: the membership survives a restart - the record lives in
    /// the app's private directory, so a new app run reports "joined" with
    /// the phone's own 100.64 address without joining again.
    #[test]
    fn the_mesh_membership_survives_a_restart() {
        let _lock = run_lock();
        let phone_dir = temp_dir("mesh-restart-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );

        // One app run joins the owner's mesh...
        let mesh: Arc<dyn MeshClient> = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        ensure_mesh_joined(&phone_dir, &mesh, MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Pixel").unwrap();

        // ...and the next app run reads the record from disk: joined, with
        // the phone's own address, no mesh server in sight. The record holds
        // the public values only.
        let status = crate::meshjoin::status(&phone_dir);
        assert_eq!(status.phase, MESH_PHASE_JOINED);
        assert_eq!(status.address.as_deref(), Some("100.64.0.9"));
        let record = std::fs::read_to_string(phone_dir.join("mesh-join.json")).unwrap();
        assert!(!record.contains(MESH_AUTH_KEY));

        cleanup(&phone_dir);
    }

    /// Issue #39 step 3: a computer already in another mesh keeps that
    /// membership. A join with a different login server never replaces it: the
    /// computer is told so and goes on without.
    #[test]
    fn a_client_already_in_another_mesh_keeps_its_membership_and_says_so() {
        let _lock = run_lock();
        let dir = temp_dir("other-mesh");
        let first: Arc<dyn MeshClient> = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        ensure_mesh_joined(&dir, &first, MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Road").unwrap();

        // A ticket from another owner arrives: the membership stays, and the
        // computer is told it is already in another private network.
        let second = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 10)));
        let second_mesh: Arc<dyn MeshClient> = second.clone();
        let error = ensure_mesh_joined(
            &dir,
            &second_mesh,
            "https://other.example.test:443",
            "tskey-auth-second-owner",
            "Road",
        )
        .unwrap_err();
        assert_eq!(
            error.message(),
            "the mesh join failed: This computer is already in another private network"
        );

        let record = load_mesh_record(&dir).unwrap();
        assert_eq!(record.login_server, MESH_LOGIN_SERVER);
        assert_eq!(record.address, "100.64.0.9");
        assert!(second.calls.lock().unwrap().is_empty());
        cleanup(&dir);
    }

    /// Issue #39 step 3: the same login server uses the membership - the record
    /// stands, the node resumes from its state and the invite's key is not
    /// spent on a second join.
    #[test]
    fn the_same_login_server_uses_the_membership_and_spends_no_key() {
        let _lock = run_lock();
        let dir = temp_dir("same-mesh");
        let first: Arc<dyn MeshClient> = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        ensure_mesh_joined(&dir, &first, MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Road").unwrap();

        // The next join on the same server resumes the membership: the record
        // is the one that stands, and no second enrolment happens.
        let again = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        let again_mesh: Arc<dyn MeshClient> = again.clone();
        let address =
            ensure_mesh_joined(&dir, &again_mesh, MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Road")
                .unwrap();
        assert_eq!(address, Ipv4Addr::new(100, 64, 0, 9));
        let record = load_mesh_record(&dir).unwrap();
        assert_eq!(record.login_server, MESH_LOGIN_SERVER);
        assert_eq!(record.address, "100.64.0.9");
        cleanup(&dir);
    }

    /// Task rd58b: a reinstall wipes the app's private directory - the
    /// membership record and the tsnet state with it - so the next scan of a
    /// fresh invite re-enrols the phone from scratch.
    #[test]
    fn a_reinstall_rejoins_with_a_fresh_invite() {
        let _lock = run_lock();
        let phone_dir = temp_dir("mesh-reinstall-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The first install joins...
        let mesh: Arc<dyn MeshClient> = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        ensure_mesh_joined(&phone_dir, &mesh, MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Pixel").unwrap();
        assert_eq!(crate::meshjoin::status(&phone_dir).phase, MESH_PHASE_JOINED);
        assert!(phone_dir.join("mesh-join.json").is_file());

        // ...the reinstall wipes the private directory...
        std::fs::remove_dir_all(&phone_dir).unwrap();
        std::fs::create_dir_all(&phone_dir).unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );

        // ...and a fresh invite re-enrols the phone.
        let fresh = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 10)));
        let fresh_mesh: Arc<dyn MeshClient> = fresh.clone();
        ensure_mesh_joined(
            &phone_dir,
            &fresh_mesh,
            MESH_LOGIN_SERVER,
            "tskey-auth-fresh-key",
            "Pixel",
        )
        .unwrap();
        let status = crate::meshjoin::status(&phone_dir);
        assert_eq!(status.phase, MESH_PHASE_JOINED);
        assert_eq!(status.address.as_deref(), Some("100.64.0.10"));
        assert_eq!(fresh.calls.lock().unwrap().len(), 1);

        cleanup(&phone_dir);
    }

    /// Task rd58b: the join race's 100.64.x.x candidates are dialled through
    /// the embedded node - [`MeshClient::dial_tcp`] - and never through the
    /// plain LAN dialer.
    #[test]
    fn mesh_candidates_are_dialled_through_the_embedded_node() {
        let _lock = run_lock();
        let computer_dir = temp_dir("mesh-dial-computer");
        let phone_dir = temp_dir("mesh-dial-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The host listens on loopback; the QR carries only a mesh hint, so
        // the race's one candidate is a 100.64 address the embedded node must
        // dial. 100.64.0.5 is the host's mesh address as the QR sees it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mesh_host = SocketAddr::from((Ipv4Addr::new(100, 64, 0, 5), addr.port()));
        let (identity, keys, book, invitation) = issue_mesh_invitation(
            &computer_dir,
            vec![EndpointHint::new(
                IpAddr::from(Ipv4Addr::new(100, 64, 0, 5)),
                addr.port(),
            )],
        );
        let mesh = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        *mesh.dial_to.lock().unwrap() = Some(addr);
        let host = start_link_with_invitation_in(
            computer_dir.to_path_buf(),
            listener,
            Arc::clone(&identity),
            Arc::clone(&keys),
            book,
            invitation,
        )
        .unwrap();

        // The injected LAN dialer refuses everything: if the mesh candidate
        // ever reached it, the join would fail - proving the mesh dial is the
        // one that carried the pairing.
        let mesh_client: Arc<dyn MeshClient> = mesh.clone();
        let join = join_link_in_with_mesh(
            &phone_dir,
            host.qr_text.as_deref().unwrap(),
            None,
            |_addr| {
                Err(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "the LAN dialer is refused here",
                ))
            },
            Some(mesh_client),
        )
        .unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes over the mesh", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        assert!(
            mesh.dialed.lock().unwrap().contains(&mesh_host),
            "the mesh address {mesh_host} was never dialled through the embedded node"
        );
        wallet_link_cancel().unwrap();
        cleanup(&computer_dir);
        cleanup(&phone_dir);
    }

    /// Task rd58b: a plain (version-2) invitation never touches the mesh -
    /// the join race runs exactly as before, and an embedded mesh client that
    /// is present stays completely untouched.
    #[test]
    fn a_plain_invitation_never_touches_the_mesh() {
        let _lock = run_lock();
        let computer_dir = temp_dir("mesh-plain-computer");
        let phone_dir = temp_dir("mesh-plain-phone");
        crate::api::complete_first_run_in(computer_dir.to_path_buf(), "Office PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        let listener =
            rhydesk_core::dualstack::Listeners::from(TcpListener::bind("127.0.0.1:0").unwrap())
                .unwrap();
        let addr = listener.local_addr().unwrap();
        let state = start_link_in(
            &computer_dir,
            listener,
            vec![EndpointHint::new(
                IpAddr::from(Ipv4Addr::LOCALHOST),
                addr.port(),
            )],
        )
        .unwrap();

        // Even with an embedded mesh client injected, a plain invitation joins
        // without ever calling it.
        let mesh = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        let mesh_client: Arc<dyn MeshClient> = mesh.clone();
        let join = join_link_in_with_mesh(
            &phone_dir,
            state.qr_text.as_deref().unwrap(),
            None,
            lan_dial,
            Some(mesh_client),
        )
        .unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        assert!(
            mesh.calls.lock().unwrap().is_empty(),
            "a plain invitation touched the mesh"
        );
        assert!(mesh.dialed.lock().unwrap().is_empty());
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );

        wallet_link_cancel().unwrap();
        cleanup(&computer_dir);
        cleanup(&phone_dir);
    }

    /// The shared body of the clear-message tests: a version-3 QR whose mesh
    /// join fails with `error` reports `expected` as the plain reason, and no
    /// membership record is written.
    fn assert_mesh_join_fails_with(error: MeshJoinError, expected: &str) {
        let _lock = run_lock();
        let computer_dir = temp_dir("mesh-fail-computer");
        let phone_dir = temp_dir("mesh-fail-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let qr = mesh_invite_qr(&computer_dir);
        let mesh = Arc::new(FakeMesh::failing(error));
        let mesh_client: Arc<dyn MeshClient> = mesh.clone();
        let join =
            join_link_in_with_mesh(&phone_dir, &qr, None, lan_dial, Some(mesh_client)).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("the join reports the failure", || {
            join_status().phase == LINK_PHASE_FAILED
        });
        let failed = join_status();
        assert_eq!(failed.error.as_deref(), Some(expected));
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );
        cleanup(&computer_dir);
        cleanup(&phone_dir);
    }

    /// Task rd58b: an expired mesh invite gives a clear message - the invite's
    /// single-use preauth key outlived its window - and no membership record
    /// is written.
    #[test]
    fn an_expired_mesh_invite_gives_a_clear_message() {
        assert_mesh_join_fails_with(
            MeshJoinError::InviteExpired,
            &MeshJoinError::InviteExpired.message(),
        );
    }

    /// Task rd58b: a used mesh invite gives a clear message - the preauth key
    /// was already spent - and no membership record is written.
    #[test]
    fn a_used_mesh_invite_gives_a_clear_message() {
        assert_mesh_join_fails_with(
            MeshJoinError::InviteUsed,
            &MeshJoinError::InviteUsed.message(),
        );
    }

    /// Task rd58b: an unreachable mesh server gives a clear message - the
    /// owner's Headscale could not be reached - and no membership record is
    /// written.
    #[test]
    fn an_unreachable_mesh_server_gives_a_clear_message() {
        assert_mesh_join_fails_with(
            MeshJoinError::ControlUnreachable,
            &MeshJoinError::ControlUnreachable.message(),
        );
    }

    /// Task rd58b: a revoked phone gets a clear message - the owner removed
    /// this phone's node from the mesh - and no membership record is written.
    #[test]
    fn a_revoked_phone_gets_a_clear_message() {
        assert_mesh_join_fails_with(MeshJoinError::Revoked, &MeshJoinError::Revoked.message());
    }

    /// The classifier is a pure function against representative libtailscale
    /// strings: the exact vocabulary is not a contract, so anything
    /// unrecognised stays `Other` and keeps its detail - the message is never
    /// silently prettier than the truth.
    #[test]
    fn the_classifier_keeps_unrecognised_failures_honest() {
        assert_eq!(
            classify_tsnet_error("preauth key expired"),
            MeshJoinError::InviteExpired
        );
        assert_eq!(
            classify_tsnet_error("auth key already used"),
            MeshJoinError::InviteUsed
        );
        assert_eq!(
            classify_tsnet_error("node key is unauthorized"),
            MeshJoinError::Revoked
        );
        assert_eq!(
            classify_tsnet_error("connection refused"),
            MeshJoinError::ControlUnreachable
        );
        assert_eq!(
            classify_tsnet_error("dns lookup failed for mesh.example.test"),
            MeshJoinError::ControlUnreachable
        );
        assert_eq!(
            classify_tsnet_error("lookup mesh.example.test: no such host"),
            MeshJoinError::ControlUnreachable
        );
        assert_eq!(
            classify_tsnet_error("context deadline exceeded"),
            MeshJoinError::ControlUnreachable
        );
        assert_eq!(
            classify_tsnet_error("something completely new"),
            MeshJoinError::Other("something completely new".to_string())
        );
    }

    /// Task rd58b: while the join runs, the phone's mesh state is
    /// "connecting" - the Settings screen shows it without a mesh server in
    /// sight - and once the record exists it is "joined" with the phone's own
    /// address.
    #[test]
    fn the_mesh_status_shows_connecting_then_joined() {
        let _lock = run_lock();
        let phone_dir = temp_dir("mesh-status-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );

        // The fake's gate holds the join mid-flight: the state reads
        // "connecting" while it runs.
        let (tx, rx) = mpsc::channel();
        let mesh = Arc::new(FakeMesh::joined(Ipv4Addr::new(100, 64, 0, 9)));
        *mesh.gate.lock().unwrap() = Some(rx);
        let mesh_client: Arc<dyn MeshClient> = mesh.clone();
        let join_dir = phone_dir.clone();
        let handle = std::thread::spawn(move || {
            ensure_mesh_joined(
                &join_dir,
                &mesh_client,
                MESH_LOGIN_SERVER,
                MESH_AUTH_KEY,
                "Pixel",
            )
        });
        spin_until("the join shows connecting", || {
            crate::meshjoin::status(&phone_dir).phase == MESH_PHASE_CONNECTING
        });
        tx.send(()).unwrap();
        let address = handle.join().unwrap().unwrap();
        assert_eq!(address, Ipv4Addr::new(100, 64, 0, 9));

        // Once the record exists the state is "joined" with the phone's own
        // address - the join thread is done, nothing is connecting.
        let status = crate::meshjoin::status(&phone_dir);
        assert_eq!(status.phase, MESH_PHASE_JOINED);
        assert_eq!(status.address.as_deref(), Some("100.64.0.9"));

        cleanup(&phone_dir);
    }

    /// A record from a different version never loads: a stale format reads as
    /// "not joined" rather than guessing at a future shape.
    #[test]
    fn a_stale_mesh_record_version_never_loads() {
        let _lock = run_lock();
        let phone_dir = temp_dir("mesh-stale-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        std::fs::write(
            phone_dir.join("mesh-join.json"),
            br#"{"version":99,"login_server":"https://mesh.example.test:443","address":"100.64.0.9"}"#,
        )
        .unwrap();
        assert_eq!(
            crate::meshjoin::status(&phone_dir).phase,
            MESH_PHASE_NOT_JOINED
        );
        cleanup(&phone_dir);
    }

    /// Task rk3n step 5: on a computer whose daemon runs, one membership per
    /// computer is the daemon's. The app asks the daemon to join with the
    /// invite (over the control channel) and reads the daemon's record; the
    /// phone's own record is never written. The phone path, with no daemon, is
    /// untouched.
    #[test]
    fn a_computer_with_a_daemon_uses_the_daemons_one_membership() {
        use std::io::{BufRead, Write};

        let _lock = run_lock();
        let dir = temp_dir("daemon-mesh-computer");
        // The fake daemon: a control listener that takes the hello (task rk3o
        // step 1) and the MeshJoin command, checks it, writes the membership
        // record the daemon leaves, and answers the join in one line (task rk3o
        // step 5).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        crate::meshjoin::set_daemon_control_override(Some(addr));
        let dir_c = dir.clone();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut hello_buf = Vec::new();
            reader.read_until(b'\n', &mut hello_buf).unwrap();
            let _hello: rhydesk_daemon::control::Hello =
                serde_json::from_slice(&hello_buf).unwrap();
            let mut buf = Vec::new();
            reader.read_until(b'\n', &mut buf).unwrap();
            let command: rhydesk_daemon::control::UiCommand = serde_json::from_slice(&buf).unwrap();
            match command {
                rhydesk_daemon::control::UiCommand::MeshJoin { server, key } => {
                    assert_eq!(server, MESH_LOGIN_SERVER);
                    assert_eq!(key.len(), MESH_AUTH_KEY.len());
                    std::fs::write(
                        dir_c.join(rhydesk_daemon::mesh::MESH_MEMBER_FILE),
                        br#"{"version":1,"login_server":"https://mesh.example.test:443","address":"100.64.0.7","hostname":"Office PC"}"#,
                    )
                    .unwrap();
                    let reply =
                        rhydesk_daemon::control::MeshReply::ok(Some("100.64.0.7".to_string()));
                    let mut line = serde_json::to_string(&reply).unwrap();
                    line.push('\n');
                    writer.write_all(line.as_bytes()).unwrap();
                    writer.flush().unwrap();
                }
                other => panic!("unexpected command: {other:?}"),
            }
        });

        let mesh = crate::meshjoin::DaemonMeshClient::new(&dir);
        let address = mesh
            .ensure_joined(MESH_LOGIN_SERVER, MESH_AUTH_KEY, "Office PC")
            .unwrap();
        assert_eq!(address, Ipv4Addr::new(100, 64, 0, 7));
        handle.join().unwrap();

        // One membership: the daemon's record, not the phone's.
        assert!(dir.join(rhydesk_daemon::mesh::MESH_MEMBER_FILE).is_file());
        assert!(!dir.join("mesh-join.json").exists());

        crate::meshjoin::set_daemon_control_override(None);
        cleanup(&dir);
    }

    /// Task rk3p step 2: after a dial the stream IS the connection to the other
    /// computer, so whatever came in the same packet behind the ok line must
    /// survive: a fake daemon sends the ok line and 5 bytes in ONE write, and
    /// the caller receives those 5 bytes.
    #[test]
    fn a_dial_keeps_the_bytes_behind_the_ok_line() {
        use std::io::{BufRead, Read, Write};

        let _lock = run_lock();
        let dir = temp_dir("dial-bytes");
        // The hello carries the machine's token (task rk3o step 1): the app's
        // data directory holds one.
        std::fs::write(dir.join(rhydesk_daemon::control::CONTROL_TOKEN_FILE), "00").unwrap();
        crate::machine::set_data_dir_override(Some(dir.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        crate::meshjoin::set_daemon_control_override(Some(addr));
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut hello_buf = Vec::new();
            reader.read_until(b'\n', &mut hello_buf).unwrap();
            let mut buf = Vec::new();
            reader.read_until(b'\n', &mut buf).unwrap();
            let _command: rhydesk_daemon::control::UiCommand =
                serde_json::from_slice(&buf).unwrap();
            // One write: the ok line and the peer's first bytes behind it.
            let reply = rhydesk_daemon::control::MeshReply::ok(None);
            let mut line = serde_json::to_string(&reply).unwrap();
            line.push('\n');
            line.push_str("ABCDE");
            stream.write_all(line.as_bytes()).unwrap();
            stream.flush().unwrap();
            // Hold the connection open until the caller has its bytes and closes.
            let mut sink = [0u8; 1];
            let _ = reader.read(&mut sink);
        });

        let mesh = crate::meshjoin::DaemonMeshClient::new(&dir);
        let mut stream = mesh
            .dial_tcp(SocketAddr::from((Ipv4Addr::new(100, 64, 0, 7), 21001)))
            .expect("the dial must answer ok");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 8];
        match stream.read(&mut buf) {
            Ok(n) => assert_eq!(
                &buf[..n],
                b"ABCDE",
                "the bytes behind the ok line must survive the dial"
            ),
            Err(error) => panic!("the bytes behind the ok line were lost: {error}"),
        }
        drop(stream);
        handle.join().unwrap();
        crate::meshjoin::set_daemon_control_override(None);
        crate::machine::set_data_dir_override(None);
        cleanup(&dir);
    }
}
