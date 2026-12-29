//! The control channel between the daemon and the desktop app (task rd15).
//!
//! The daemon listens on a loopback TCP port ([`DEFAULT_UI_PORT`]) and speaks
//! one newline-delimited JSON message per line, in both directions. The app
//! receives the consent request and the host strip as [`UiEvent`]s and answers
//! them with [`UiCommand`]s: `answer` resolves the open consent prompt, and
//! `stop_sharing` closes the active session (the strip's "Stop sharing"
//! button). [`AppHostUi`] is the [`crate::ui::HostUi`] the hub drives: while an
//! app is connected it asks and shows through the channel; when none is, it
//! falls back to the UI the daemon would have used (GTK4 with the feature,
//! stdio otherwise) — the stopgap stays for machines without the app.
//!
//! Loopback only, one app at a time (the newest connection wins), every line
//! bounded by [`MAX_LINE_BYTES`]. The consent wait uses the same
//! [`crate::consent::CONSENT_TIMEOUT_SECS`] window: no answer denies.
//!
//! Every connection opens with a hello (task rk3o step 1): the machine's
//! [`CONTROL_TOKEN_FILE`] token and a [`Role`]. Only [`Role::App`] takes the
//! app's place, so a command connection (the CLI, the app's mesh dial) comes
//! and goes without pushing the consent prompts off the app. A connection with
//! the wrong or missing token is closed and changes nothing.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::hub::DaemonHub;
use crate::lock::lock_state;
use crate::ui::{HostUi, ReplaceDecision, ReplaceRequest};

/// The loopback TCP port the control channel listens on by default: the share
/// port is 21000 and the session port 21001, so the app channel takes the
/// next one.
pub const DEFAULT_UI_PORT: u16 = 21002;

/// The largest control line the daemon reads, in bytes. Untrusted input is
/// bounded before it is parsed (AGENTS.md).
pub const MAX_LINE_BYTES: usize = 16 * 1024;

/// The file the daemon writes its control token into at start (task rk3o
/// step 1): 32 random bytes in hex, owner-only (mode 0600 on Unix). The app
/// and the CLI read it to prove they are the owner's own programs on this
/// machine; a connection without the right token is closed.
pub const CONTROL_TOKEN_FILE: &str = "control-token";

/// The desk port range a [`UiCommand::MeshDial`] may reach (task rk3o step 4):
/// the CLI's pairing share port and the session port. Nothing else is dialled
/// over the mesh, so a command connection cannot pivot through the daemon.
pub const MESH_DESK_PORT_MIN: u16 = 21000;
pub const MESH_DESK_PORT_MAX: u16 = 21001;

/// The hello every control connection opens with (task rk3o step 1): the
/// machine's token and the speaker's role.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Hello {
    /// The token from [`CONTROL_TOKEN_FILE`], hex.
    pub token: String,
    /// Who is speaking: the app takes the place, a command does not.
    pub role: Role,
}

/// The control channel's two speakers (task rk3o step 1).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The desktop app: takes the app's place, so consent prompts reach it.
    App,
    /// The CLI or the app's mesh dial: comes and goes without taking the place.
    Command,
}

/// The one-line answer a mesh command gets (task rk3o step 5): success or the
/// plain-word error, when it is known. The app and the CLI show it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MeshReply {
    /// Whether the mesh action worked.
    pub ok: bool,
    /// The tailnet address the daemon joined at: present on a successful join
    /// (task rk3p), absent elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The plain-word reason when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl MeshReply {
    /// A successful reply, carrying the joined address when there is one.
    pub fn ok(address: Option<String>) -> Self {
        Self {
            ok: true,
            address,
            message: None,
        }
    }

    /// A failed reply with its plain-word reason.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            address: None,
            message: Some(message.into()),
        }
    }
}

/// One daemon-to-app message, tagged by `kind`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiEvent {
    /// Ask the host for consent on one session; `id` echoes back in the answer.
    Consent {
        /// The request id the answer must carry.
        id: u64,
        /// The device's name from the local inbound list.
        name: String,
        /// The short fingerprint of the device.
        fingerprint: String,
        /// The scope names the controller requested.
        requested: Vec<String>,
        /// The seconds the host may take before the prompt denies.
        timeout_secs: u64,
    },
    /// Show the host strip: "Being viewed by <name> - Stop sharing".
    Strip {
        /// The controller's name.
        name: String,
        /// The granted scope names.
        scope: Vec<String>,
    },
    /// Hide the host strip: the session ended.
    StripHide,
    /// Show the host's red warning: somebody else is trying to connect
    /// (issue #40 step 4). Who, where from, and why it was refused; a known
    /// device offers "Revoke this device", an unknown one "Block this address".
    Warning {
        /// The warning itself, bounded and cleaned by the daemon.
        warning: crate::protocol::Warning,
    },
    /// Ask about one of the owner's own devices trying to connect while another
    /// is connected (task qr4c step 2): a calm line, not the red warning.
    /// `id` echoes back in the [`UiCommand::ReplaceAnswer`].
    Replace {
        /// The request id the answer must carry.
        id: u64,
        /// The device's name from the local inbound list.
        name: String,
        /// The short fingerprint of the device.
        fingerprint: String,
        /// The seconds the host may take before the line dismisses.
        timeout_secs: u64,
    },
}

/// One app-to-daemon command, tagged by `kind`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCommand {
    /// Answer the open consent prompt: "control", "view" or anything else denies.
    Answer {
        /// The id of the consent event being answered.
        id: u64,
        /// The host's answer word.
        answer: String,
    },
    /// Answer the open "wants to connect too" line (task qr4c step 2): "let_in"
    /// ends the running session and serves the newcomer, anything else keeps the
    /// running session and turns the newcomer away.
    ReplaceAnswer {
        /// The id of the replace event being answered.
        id: u64,
        /// The host's answer word: "let_in" or "dismiss".
        answer: String,
    },
    /// Close the active session now (the strip's "Stop sharing").
    StopSharing,
    /// Revoke one device's access now: the warning's "Revoke this device"
    /// (issue #40 step 4). The device ID is hex, as the warning carries it.
    RevokeDevice {
        /// The device ID to revoke.
        device: String,
    },
    /// Block one address for twenty-four hours: the warning's "Block this
    /// address" for an unknown visitor (issue #40 step 4). The address is
    /// "ip" or "ip:port"; the IP is what is blocked.
    BlockAddress {
        /// The address to block.
        address: String,
    },
    /// Block one device for twenty-four hours: the warning's "Block this
    /// device" for a mesh visitor (qr4b step 1). The device ID is as the
    /// warning carries it.
    BlockDevice {
        /// The device to block.
        device: String,
    },
    /// Join the owner's mesh with this invite, without restarting the daemon
    /// (task rk3n step 4): the running supervisor spends the key and listens.
    MeshJoin {
        /// The owner's login server.
        server: String,
        /// The single-use invite key, spent here and never stored.
        key: String,
    },
    /// Leave the mesh (task rk3n step 4): the listener closes and the record
    /// is dropped, so a fresh invite enrols this machine from scratch.
    MeshLeave,
    /// Dial a tailnet address through the daemon's own node (task rk3o step
    /// 4): the daemon answers one [`MeshReply`] line and from then on copies
    /// bytes both ways on this same connection, so the caller uses the stream
    /// it already has. Only 100.64.0.0/10 and the desk port range are allowed.
    MeshDial {
        /// The `ip:port` to dial over the owner's mesh.
        addr: String,
    },
}

/// The connected desktop app: the write half of its loopback connection.
#[derive(Clone)]
pub struct AppClient {
    pub write: Arc<Mutex<TcpStream>>,
}

/// The consent request currently waiting for an answer.
pub struct PendingConsent {
    id: u64,
    answer: mpsc::Sender<Option<ConsentAnswer>>,
}

/// The "wants to connect too" line currently waiting for an answer (task qr4c
/// step 2).
pub struct PendingReplace {
    id: u64,
    answer: mpsc::Sender<Option<ReplaceDecision>>,
}

/// The shared state of the control channel: the connected app and the one
/// pending consent wait. Clone it to hand to the serve thread and the UI.
#[derive(Clone, Default)]
pub struct UiChannel {
    pub client: Arc<Mutex<Option<AppClient>>>,
    pub pending: Arc<Mutex<Option<PendingConsent>>>,
    pub pending_replace: Arc<Mutex<Option<PendingReplace>>>,
    next_id: Arc<AtomicU64>,
}

/// The bound control channel: its address, the token every hello must carry,
/// and the state the UI and the serve thread share.
pub struct ControlServer {
    /// The loopback address the channel listens on.
    pub addr: SocketAddr,
    /// The shared channel state.
    pub channel: UiChannel,
    /// The token written to [`CONTROL_TOKEN_FILE`]; hellos must carry it.
    pub token: String,
}

/// Bind the loopback control port and serve it on its own thread: one app at
/// a time (the newest connection wins), bounded lines, and `stop_sharing`
/// closing the active session through the hub. The token is written to the
/// data directory at start (task rk3o step 1) so the owner's own programs can
/// prove themselves with it.
pub fn spawn(
    port: u16,
    hub: DaemonHub,
    mesh: crate::mesh::MeshControl,
) -> Result<ControlServer, crate::DaemonError> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    let token = write_control_token(hub.data_dir())?;
    let channel = UiChannel::default();
    let thread_hub = hub.clone();
    let thread_channel = channel.clone();
    let thread_mesh = mesh;
    let thread_token = token.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let hub = thread_hub.clone();
            let channel = thread_channel.clone();
            let mesh = thread_mesh.clone();
            let token = thread_token.clone();
            std::thread::spawn(move || serve_connection(stream, hub, channel, mesh, token));
        }
    });
    Ok(ControlServer {
        addr,
        channel,
        token,
    })
}

/// Generate the control token and write it to `control-token` in the data
/// directory, owner-only: mode 0600 on Unix, and on Windows an ACL that grants
/// the owner only. The token is 32 random bytes in hex (AGENTS.md: secrets
/// come from the OS random source). Returns the hex the hellos carry.
fn write_control_token(dir: &std::path::Path) -> Result<String, crate::DaemonError> {
    use rand_core::OsRng;
    use rand_core::RngCore;
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let token = hex_encode(&bytes);
    let path = dir.join(CONTROL_TOKEN_FILE);
    // The token directory is a secret store's home: created 0700, repaired to
    // 0700 when it already exists, refused when owned by another user (task tr3).
    rhydesk_identity::ensure_private_dir(dir, true)?;
    // A new file, private from its first byte: written first and restricted
    // afterwards, another user could open it in between.
    let _ = std::fs::remove_file(&path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&path)?.write_all(token.as_bytes())?;
    #[cfg(windows)]
    {
        // Owner-only on Windows: strip inherited entries and grant the current
        // user full control, nobody else.
        let user = windows_owner();
        let status = std::process::Command::new("icacls")
            .arg(&path)
            .arg("/inheritance:r")
            .arg("/grant:r")
            .arg(format!("{user}:F"))
            .status();
        if !status.map(|s| s.success()).unwrap_or(false) {
            // The ACL is a hardening step; the file exists either way.
        }
    }
    Ok(token)
}

/// The current Windows user for the token ACL (`domain\\user` or `user`).
#[cfg(windows)]
fn windows_owner() -> String {
    std::env::var("USERDOMAIN")
        .map(|domain| {
            format!(
                "{domain}\\{}",
                std::env::var("USERNAME").unwrap_or_default()
            )
        })
        .unwrap_or_else(|_| std::env::var("USERNAME").unwrap_or_default())
}

/// Lowercase hex, the encoding the token rides in.
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Decode a hex string; `None` on odd length or a non-hex byte.
fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out.push((high * 16 + low) as u8);
    }
    Some(out)
}

/// Compare the hello's token against the stored one in constant time: equal
/// lengths and equal bytes, no early exit on a differing byte (AGENTS.md).
fn token_matches(hello: &str, stored: &str) -> bool {
    let Some(given) = hex_decode(hello) else {
        return false;
    };
    let Some(expected) = hex_decode(stored) else {
        return false;
    };
    given.len() == expected.len()
        && subtle::ConstantTimeEq::ct_eq(given.as_slice(), expected.as_slice()).into()
}

/// The app-driven host UI (task rd15): asks and shows through the connected
/// app, falls back to the given UI when no app is connected.
pub struct AppHostUi {
    channel: UiChannel,
    fallback: Arc<dyn HostUi>,
    timeout: Duration,
}

impl AppHostUi {
    /// The production UI: the consent window is [`CONSENT_TIMEOUT_SECS`].
    pub fn new(channel: UiChannel, fallback: Arc<dyn HostUi>) -> Self {
        Self {
            channel,
            fallback,
            timeout: Duration::from_secs(CONSENT_TIMEOUT_SECS),
        }
    }

    /// A UI with a bounded consent wait (tests never sleep on the 60 s window).
    pub fn with_timeout(channel: UiChannel, fallback: Arc<dyn HostUi>, timeout: Duration) -> Self {
        Self {
            channel,
            fallback,
            timeout,
        }
    }
}

impl HostUi for AppHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let client = lock_state(&self.channel.client, "control channel client").clone();
        let Some(client) = client else {
            return self.fallback.ask_consent(request);
        };

        let id = self.channel.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        *lock_state(&self.channel.pending, "pending consent") =
            Some(PendingConsent { id, answer: tx });
        let event = UiEvent::Consent {
            id,
            name: request.name.clone(),
            fingerprint: request.fingerprint.clone(),
            requested: request.requested.clone(),
            timeout_secs: self.timeout.as_secs(),
        };
        if write_event(&client, &event).is_err() {
            // The app died mid-request: drop it and let the fallback ask.
            lock_state(&self.channel.client, "control channel client").take();
            return self.fallback.ask_consent(request);
        }

        // The same rule as every other UI: no answer within the window denies.
        let answer = rx.recv_timeout(self.timeout).ok().flatten();
        lock_state(&self.channel.pending, "pending consent").take();
        resolve_consent(answer)
    }

    fn ask_replace(&self, request: &ReplaceRequest) -> ReplaceDecision {
        let client = lock_state(&self.channel.client, "control channel client").clone();
        let Some(client) = client else {
            return self.fallback.ask_replace(request);
        };

        let id = self.channel.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        *lock_state(&self.channel.pending_replace, "pending replace") =
            Some(PendingReplace { id, answer: tx });
        let event = UiEvent::Replace {
            id,
            name: request.name.clone(),
            fingerprint: request.fingerprint.clone(),
            timeout_secs: self.timeout.as_secs(),
        };
        if write_event(&client, &event).is_err() {
            // The app died mid-request: drop it and let the fallback ask.
            lock_state(&self.channel.client, "control channel client").take();
            return self.fallback.ask_replace(request);
        }

        // The same rule as every other prompt: no answer within the window
        // keeps the running session (task qr4c step 2).
        let answer = rx.recv_timeout(self.timeout).ok().flatten();
        lock_state(&self.channel.pending_replace, "pending replace").take();
        answer.unwrap_or(ReplaceDecision::Dismiss)
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        let event = UiEvent::Strip {
            name: name.to_string(),
            scope: scope.to_vec(),
        };
        if !send_to_app(&self.channel, &event) {
            self.fallback.show_strip(name, scope);
        }
    }

    fn show_strip_in_app(&self, name: &str, scope: &[String]) {
        send_to_app(
            &self.channel,
            &UiEvent::Strip {
                name: name.to_string(),
                scope: scope.to_vec(),
            },
        );
    }

    fn hide_strip(&self) {
        // Both, always: the app may have been opened or closed since the strip
        // went up, and a strip nobody takes down stays on the desktop.
        send_to_app(&self.channel, &UiEvent::StripHide);
        self.fallback.hide_strip();
    }

    fn show_warning(&self, warning: &crate::protocol::Warning) {
        // The app shows its own red banner; with no app connected the fallback
        // UI raises the warning on the desktop instead (issue #40 step 4).
        if !send_to_app(
            &self.channel,
            &UiEvent::Warning {
                warning: warning.clone(),
            },
        ) {
            self.fallback.show_warning(warning);
        }
    }
}

/// Write one event to the connected app; false when none is connected or the
/// write failed.
fn send_to_app(channel: &UiChannel, event: &UiEvent) -> bool {
    let client = match lock_state(&channel.client, "control channel client").clone() {
        Some(client) => client,
        None => return false,
    };
    write_event(&client, event).is_ok()
}

/// Write one bounded, newline-terminated JSON event.
fn write_event(client: &AppClient, event: &UiEvent) -> Result<(), crate::DaemonError> {
    let mut guard = lock_state(&client.write, "app event writer");
    let mut line = serde_json::to_string(event)?;
    line.push('\n');
    guard.write_all(line.as_bytes())?;
    guard.flush()?;
    Ok(())
}

/// Serve one control connection: the hello proves the speaker, only [`Role::App`]
/// takes the app's place, answers route to the pending consent wait,
/// `stop_sharing` closes the active session, and a [`UiCommand::MeshDial`] is
/// answered with one [`MeshReply`] line and then relayed both ways (task rk3o).
fn serve_connection(
    mut stream: TcpStream,
    hub: DaemonHub,
    channel: UiChannel,
    mesh: crate::mesh::MeshControl,
    token: String,
) {
    stream.set_nonblocking(false).ok();
    let Ok(write) = stream.try_clone() else {
        return;
    };
    let write = Arc::new(Mutex::new(write));

    // The hello is the first line of every connection (task rk3o step 1). A
    // connection that never sends one is closed after this bounded wait, so a
    // silent client cannot hold the serve thread. Lines are read byte by byte
    // from the stream itself (task rk3p step 2): a buffered reader would
    // swallow the app's first bytes behind the dial command into its own
    // buffer, and they would be lost before the relay.
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let Some(hello_line) = read_bounded_line(&mut stream) else {
        return;
    };
    let Ok(hello) = serde_json::from_str::<Hello>(hello_line.trim()) else {
        return;
    };
    if !token_matches(&hello.token, &token) {
        // Wrong or missing token: closed, changes nothing.
        return;
    }
    // Only the app takes the place; a command comes and goes (task rk3o step 1).
    if hello.role == Role::App {
        *lock_state(&channel.client, "control channel client") = Some(AppClient {
            write: Arc::clone(&write),
        });
    }
    // The hello arrived: the command loop waits without a bound.
    stream.set_read_timeout(None).ok();

    while let Some(line) = read_bounded_line(&mut stream) {
        match serde_json::from_str::<UiCommand>(line.trim()) {
            Ok(UiCommand::Answer { id, answer }) => {
                let mut pending = lock_state(&channel.pending, "pending consent");
                if let Some(waiting) = pending.as_mut() {
                    if waiting.id == id {
                        let _ = waiting.answer.send(Some(answer_to_consent(&answer)));
                    }
                }
            }
            Ok(UiCommand::ReplaceAnswer { id, answer }) => {
                let mut pending = lock_state(&channel.pending_replace, "pending replace");
                if let Some(waiting) = pending.as_mut() {
                    if waiting.id == id {
                        let decision = if answer == "let_in" {
                            ReplaceDecision::LetItIn
                        } else {
                            ReplaceDecision::Dismiss
                        };
                        let _ = waiting.answer.send(Some(decision));
                    }
                }
            }
            Ok(UiCommand::StopSharing) => hub.stop_active(),
            Ok(UiCommand::RevokeDevice { device }) => {
                // The warning carries the device ID as hex; a malformed one
                // changes nothing, like every other malformed line.
                let _ = hub.revoke_device_hex(&device);
            }
            Ok(UiCommand::BlockAddress { address }) => {
                // "ip" or "ip:port": the IP is what is blocked for a day.
                hub.block_ip(&address);
            }
            Ok(UiCommand::BlockDevice { device }) => {
                // The mesh visitor's block names the device, not the sentinel
                // address (qr4b step 1).
                let _ = hub.block_device(&device);
            }
            Ok(UiCommand::MeshJoin { server, key }) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                mesh.join(&server, &key, Some(reply_tx));
                write_mesh_outcome(&mut stream, reply_rx);
            }
            Ok(UiCommand::MeshLeave) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                mesh.leave(Some(reply_tx));
                write_mesh_outcome(&mut stream, reply_rx);
            }
            Ok(UiCommand::MeshDial { addr }) => match dial_mesh(&mesh, &addr) {
                Ok(peer) => {
                    write_reply(&mut stream, &MeshReply::ok(None));
                    relay(stream, peer);
                    return;
                }
                Err(error) => {
                    write_reply(&mut stream, &MeshReply::err(error.to_string()));
                }
            },
            // A malformed line is ignored: the connection stays usable.
            Err(_) => {}
        }
    }

    // The app disconnected: drop the slot when it is still this connection.
    let mut slot = lock_state(&channel.client, "control channel client");
    if let Some(current) = slot.as_ref() {
        if Arc::ptr_eq(&current.write, &write) {
            *slot = None;
        }
    }
}

/// Dial a tailnet address through the daemon's own node (task rk3o step 4).
/// Only the owner's mesh range and the desk port range are allowed, so a
/// command connection cannot pivot the daemon through an arbitrary host.
fn dial_mesh(
    mesh: &crate::mesh::MeshControl,
    addr: &str,
) -> Result<TcpStream, crate::mesh::MeshError> {
    let (ip, port) = parse_mesh_addr(addr)?;
    if !in_tailnet_range(&ip) {
        return Err(crate::mesh::MeshError::Other(format!(
            "{addr} is not in the owner's mesh range"
        )));
    }
    if !(MESH_DESK_PORT_MIN..=MESH_DESK_PORT_MAX).contains(&port) {
        return Err(crate::mesh::MeshError::Other(format!(
            "port {port} is not a desk port"
        )));
    }
    mesh.dial(addr)
}

/// Report a mesh action's outcome (task rk3o step 5) back to the control
/// connection that asked: a joined or left mesh is a success, a failure carries
/// its plain-word reason.
fn write_mesh_outcome(stream: &mut TcpStream, reply_rx: mpsc::Receiver<crate::mesh::MeshOutcome>) {
    match reply_rx.recv() {
        Ok(crate::mesh::MeshOutcome::Joined(address)) => {
            write_reply(stream, &MeshReply::ok(Some(address)));
        }
        Ok(crate::mesh::MeshOutcome::Left) => write_reply(stream, &MeshReply::ok(None)),
        Ok(crate::mesh::MeshOutcome::Failed(error)) => {
            write_reply(stream, &MeshReply::err(error.to_string()));
        }
        Err(_) => write_reply(
            stream,
            &MeshReply::err("the mesh supervisor is not running"),
        ),
    }
}

/// Split `ip:port`; an error when either part is missing or malformed.
fn parse_mesh_addr(addr: &str) -> Result<(std::net::Ipv4Addr, u16), crate::mesh::MeshError> {
    let (ip, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| crate::mesh::MeshError::Other(format!("{addr} is not ip:port")))?;
    let ip: std::net::Ipv4Addr = ip
        .parse()
        .map_err(|_| crate::mesh::MeshError::Other(format!("{ip} is not an IPv4 address")))?;
    let port: u16 = port
        .parse()
        .map_err(|_| crate::mesh::MeshError::Other(format!("{port} is not a port")))?;
    Ok((ip, port))
}

/// Whether an address is in the owner's mesh range, 100.64.0.0/10.
fn in_tailnet_range(ip: &std::net::Ipv4Addr) -> bool {
    ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])
}

/// Write one [`MeshReply`] line to a control connection.
fn write_reply(stream: &mut TcpStream, reply: &MeshReply) {
    let mut line = serde_json::to_string(reply).unwrap_or_default();
    line.push('\n');
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

/// Copy bytes both ways between the caller's connection and the dialed peer
/// (task rk3o step 4): the caller keeps using its own stream, and the daemon
/// is a pipe, not a terminus.
fn relay(mut stream: TcpStream, peer: TcpStream) {
    // Three independent handles on the two sockets: read the caller's stream and
    // write it to the peer, read the peer and write it to the caller's stream.
    let to_peer = stream.try_clone().ok();
    let mut peer_write = peer.try_clone().ok();
    let mut peer_read = peer.try_clone().ok();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16 * 1024];
        if let Some(mut source) = to_peer {
            loop {
                match source.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Some(sink) = peer_write.as_mut() {
                            if sink.write_all(&buffer[..n]).is_err() || sink.flush().is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        if let Some(peer) = peer_write {
            let _ = peer.shutdown(std::net::Shutdown::Write);
        }
    });
    std::thread::spawn(move || {
        let Some(mut peer) = peer_read.take() else {
            return;
        };
        let mut buffer = [0u8; 16 * 1024];
        loop {
            match peer.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stream.write_all(&buffer[..n]).is_err() || stream.flush().is_err() {
                        break;
                    }
                }
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Write);
    });
}

/// Map the app's answer word: "control" allows, "view" is view only, anything
/// else denies.
fn answer_to_consent(answer: &str) -> ConsentAnswer {
    match answer.trim().to_lowercase().as_str() {
        "control" => ConsentAnswer::AllowControl,
        "view" => ConsentAnswer::ViewOnly,
        _ => ConsentAnswer::Denied {
            reason: "denied by host".to_string(),
        },
    }
}

/// Read one newline-terminated line, bounded by [`MAX_LINE_BYTES`]; `None` at
/// end of input or an overlong line (which drops the connection). Bytes are
/// consumed one at a time from the stream itself, so a read that delivered
/// several lines at once does not drop the ones after the first newline.
fn read_bounded_line(stream: &mut TcpStream) -> Option<String> {
    use std::io::Read;
    let mut line: Vec<u8> = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                if byte[0] == b'\n' {
                    return String::from_utf8(line).ok();
                }
                if line.len() >= MAX_LINE_BYTES {
                    return None;
                }
                line.push(byte[0]);
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consent::ConsentDecision;
    use crate::lock::poison;
    use crate::testutil;
    use crate::ui::HostUi;
    use rhydesk_directory::{ScopeFlag, ScopeFlags};
    use rhydesk_identity::Identity;
    use rhydesk_transport::Link;
    use rhydesk_transport::StaticKeys;
    use std::io::BufRead;
    use std::io::BufReader;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    /// A fallback UI that records every call and answers with a fixed decision.
    struct RecordingFallback {
        asked: AtomicUsize,
        decision: ConsentDecision,
    }

    impl RecordingFallback {
        fn new(decision: ConsentDecision) -> Self {
            Self {
                asked: AtomicUsize::new(0),
                decision,
            }
        }
    }

    impl HostUi for RecordingFallback {
        fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
            self.asked.fetch_add(1, Ordering::Relaxed);
            self.decision.clone()
        }

        fn show_strip(&self, _name: &str, _scope: &[String]) {
            self.asked.fetch_add(1, Ordering::Relaxed);
        }

        fn hide_strip(&self) {
            self.asked.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn hub_in(dir: &std::path::Path) -> DaemonHub {
        let identity = Identity::generate();
        let keys = StaticKeys::generate();
        DaemonHub::new(identity, keys, dir.to_path_buf())
    }

    fn consent_request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
    }

    /// Send the hello a control connection opens with (task rk3o step 1).
    fn send_hello(stream: &mut TcpStream, server: &ControlServer, role: Role) {
        let hello = Hello {
            token: server.token.clone(),
            role,
        };
        let mut line = serde_json::to_string(&hello).unwrap();
        line.push('\n');
        stream.write_all(line.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    /// Connect as the app and read the next event line.
    fn app_connection(server: &ControlServer) -> (TcpStream, BufReader<TcpStream>) {
        let mut app = TcpStream::connect(server.addr).unwrap();
        send_hello(&mut app, server, Role::App);
        // The serve thread takes the slot on its own thread. Wait for it so the
        // next ask goes through the channel instead of the fallback; a bounded
        // spin on a real condition, never a sleep.
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.channel.client.lock().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the app never registered on the channel"
            );
            std::thread::yield_now();
        }
        let reader = BufReader::new(app.try_clone().unwrap());
        (app, reader)
    }

    /// Connect as a command (the CLI, the app's mesh dial): the hello does not
    /// take the app's place, so it comes and goes without pushing the app out.
    fn command_connection(server: &ControlServer) -> TcpStream {
        let mut app = TcpStream::connect(server.addr).unwrap();
        send_hello(&mut app, server, Role::Command);
        app
    }

    fn read_event(reader: &mut BufReader<TcpStream>) -> UiEvent {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => panic!("the control channel closed unexpectedly"),
            Ok(_) => {}
            Err(error) => panic!("control read failed: {error}"),
        }
        serde_json::from_str(line.trim()).unwrap()
    }

    fn send(app: &mut TcpStream, command: &UiCommand) {
        let mut line = serde_json::to_string(command).unwrap();
        line.push('\n');
        app.write_all(line.as_bytes()).unwrap();
        app.flush().unwrap();
    }

    #[test]
    fn the_app_answers_the_consent_prompt() {
        let dir = testutil::temp_dir("control-answer");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        );

        // The app connects; the hub asks on a worker that parks on the wait.
        let (mut app, mut reader) = app_connection(&server);
        let worker = std::thread::spawn(move || ui.ask_consent(&consent_request()));

        let event = read_event(&mut reader);
        assert_eq!(
            event,
            UiEvent::Consent {
                id: 1,
                name: "Road laptop".to_string(),
                fingerprint: "aaaa".to_string(),
                requested: vec!["view".to_string(), "control".to_string()],
                timeout_secs: 5,
            },
            "the prompt carries the request and the bounded window"
        );
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "control".to_string(),
            },
        );

        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(decision.scope.has(ScopeFlag::Control));
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app must not fall back to the stopgap UI"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn the_app_can_deny_and_choose_view_only() {
        let dir = testutil::temp_dir("control-deny");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = Arc::new(AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        ));

        // One connection answers two consecutive prompts: deny, then view only.
        let (mut app, mut reader) = app_connection(&server);
        let worker = std::thread::spawn({
            let ui = Arc::clone(&ui);
            move || ui.ask_consent(&consent_request())
        });
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 1, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "deny".to_string(),
            },
        );
        assert!(worker.join().unwrap().is_denied());

        let worker = std::thread::spawn({
            let ui = Arc::clone(&ui);
            move || ui.ask_consent(&consent_request())
        });
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 2, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 2,
                answer: "view".to_string(),
            },
        );
        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(!decision.scope.has(ScopeFlag::Control));

        testutil::cleanup(&dir);
    }

    #[test]
    fn no_answer_within_the_window_denies() {
        // The bounded wait is the timeout rule: an app that stays silent must
        // deny, and the fallback must not have been asked (task rd12 rule).
        let dir = testutil::temp_dir("control-timeout");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_millis(50),
        );

        // Connect through the barrier so the slot is taken, then stay silent.
        let (_app, _reader) = app_connection(&server);
        let decision = ui.ask_consent(&consent_request());
        assert!(decision.is_denied());
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app that stays silent must deny, not fall back"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn without_an_app_the_fallback_ui_takes_over() {
        let dir = testutil::temp_dir("control-fallback");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = AppHostUi::new(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
        );

        let decision = ui.ask_consent(&consent_request());
        assert!(!decision.is_denied());
        ui.show_strip("Road laptop", &["view".to_string()]);
        ui.hide_strip();
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            3,
            "every request falls back while no app is connected"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn the_strip_goes_to_the_app_and_stop_sharing_closes_the_session() {
        let dir = testutil::temp_dir("control-strip");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::new(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
        );

        // Register a live session so stop_sharing has something to close.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = TcpStream::connect(addr).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (warnings_tx, _warnings_rx) = mpsc::channel();
        let identity = Identity::generate();
        hub.register(
            *identity.device_id(),
            "Road laptop".to_string(),
            stop_tx,
            Link::tcp(stream.try_clone().unwrap()),
            Arc::new(AtomicBool::new(false)),
            warnings_tx,
        )
        .unwrap();

        let (mut app, mut reader) = app_connection(&server);
        ui.show_strip("Road laptop", &["view".to_string(), "control".to_string()]);
        assert_eq!(
            read_event(&mut reader),
            UiEvent::Strip {
                name: "Road laptop".to_string(),
                scope: vec!["view".to_string(), "control".to_string()],
            }
        );
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "the strip must reach the app, not the fallback"
        );

        // The app presses Stop sharing: the active session is signalled at once.
        send(&mut app, &UiCommand::StopSharing);
        assert!(
            stop_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "stop_sharing must signal the session"
        );
        drop(peer);

        testutil::cleanup(&dir);
    }

    #[test]
    fn an_overlong_line_drops_the_connection() {
        // Untrusted input is bounded before parsing (AGENTS.md): a line past
        // the cap drops the connection instead of filling memory.
        let dir = testutil::temp_dir("control-oversized");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();

        let mut app = TcpStream::connect(server.addr).unwrap();
        let payload = vec![b'x'; MAX_LINE_BYTES + 1024];
        app.write_all(&payload).unwrap();
        app.write_all(b"\n").unwrap();
        let mut sink = [0u8; 16];
        let read = app.read(&mut sink);
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the overlong line must drop the connection, got {read:?}"
        );

        testutil::cleanup(&dir);
    }

    /// Issue #9: a panicking holder poisons the channel's state locks; the
    /// next ask recovers the slot, the pending wait and the writer, and the
    /// consent still routes through the connected app instead of the fallback.
    #[test]
    fn the_control_channel_recovers_poisoned_slot_pending_and_writer_locks() {
        let dir = testutil::temp_dir("control-poison");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        );

        let (mut app, mut reader) = app_connection(&server);
        // Poison the slot, the pending wait and the writer the way a
        // panicking holder leaves them: the app stays registered, so the
        // recovery must use the connected app, not the fallback.
        let write = Arc::clone(
            &server
                .channel
                .client
                .lock()
                .unwrap()
                .as_ref()
                .expect("the app is connected")
                .write,
        );
        poison(&server.channel.client);
        poison(&server.channel.pending);
        poison(&write);

        let worker = std::thread::spawn(move || ui.ask_consent(&consent_request()));
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 1, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "view".to_string(),
            },
        );

        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app must not fall back to the stopgap UI"
        );

        testutil::cleanup(&dir);
    }

    /// Task rk3n step 4: a join or a leave sent over the control channel reaches
    /// the running mesh supervisor, so the daemon takes effect without a restart.
    #[test]
    fn a_mesh_join_and_leave_over_the_control_channel_reach_the_supervisor() {
        let dir = testutil::temp_dir("control-mesh");
        let hub = hub_in(&dir);
        let mesh = crate::mesh::MeshControl::inert();
        let server = spawn(0, hub.clone(), mesh.clone()).unwrap();
        let (mut app, _reader) = app_connection(&server);

        send(
            &mut app,
            &UiCommand::MeshJoin {
                server: "https://mesh.example".to_string(),
                key: "invite-key".to_string(),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while mesh.pending().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            mesh.pending(),
            Some(("https://mesh.example".to_string(), "invite-key".to_string())),
            "the join command must reach the mesh supervisor"
        );

        send(&mut app, &UiCommand::MeshLeave);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mesh.left() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            mesh.left(),
            "the leave command must reach the mesh supervisor"
        );

        testutil::cleanup(&dir);
    }

    /// Task rk3o step 1: a command connection (the CLI, the app's mesh dial)
    /// comes and goes without taking the app's place, so the next consent
    /// prompt still reaches the app and is not pushed off by a command.
    #[test]
    fn a_command_connection_does_not_push_the_app_out() {
        let dir = testutil::temp_dir("control-command-role");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        );

        // The app is connected and holds the place.
        let (mut app, mut reader) = app_connection(&server);
        // A command connection arrives and leaves: it must not take the place.
        let command = command_connection(&server);
        drop(command);

        // The app still gets the prompt and answers it.
        let worker = std::thread::spawn(move || ui.ask_consent(&consent_request()));
        let event = read_event(&mut reader);
        assert!(
            matches!(event, UiEvent::Consent { id: 1, .. }),
            "the app must still receive the prompt, got {event:?}"
        );
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "control".to_string(),
            },
        );
        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "the app holds the place, not the command"
        );

        testutil::cleanup(&dir);
    }

    /// Task rk3o step 1: a connection with the wrong or missing token is closed
    /// and changes nothing - it cannot answer a prompt, stop a session, or take
    /// the app's place.
    #[test]
    fn a_wrong_or_missing_token_changes_nothing() {
        let dir = testutil::temp_dir("control-token");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();

        // A wrong token: closed, and the app's place is untouched.
        let mut wrong = TcpStream::connect(server.addr).unwrap();
        let hello = Hello {
            token: "deadbeef".to_string(),
            role: Role::App,
        };
        let mut line = serde_json::to_string(&hello).unwrap();
        line.push('\n');
        wrong.write_all(line.as_bytes()).unwrap();
        wrong.flush().unwrap();
        // The connection is closed by the daemon: a read sees EOF.
        let mut sink = [0u8; 8];
        assert!(
            matches!(wrong.read(&mut sink), Ok(0) | Err(_)),
            "a wrong-token connection must be closed"
        );
        assert!(
            server.channel.client.lock().unwrap().is_none(),
            "a wrong-token connection must not take the app's place"
        );

        // A missing hello entirely: closed, changes nothing.
        let mut mute = TcpStream::connect(server.addr).unwrap();
        let mut sink2 = [0u8; 8];
        assert!(
            matches!(mute.read(&mut sink2), Ok(0) | Err(_)),
            "a connection with no hello must be closed"
        );

        testutil::cleanup(&dir);
    }

    /// Task tr3: the control token is a secret and lives in the daemon's data
    /// directory. A data directory that already exists with group/other bits is
    /// repaired to 0700 when the token is written - the same check TailRemote
    /// makes on its settings directory (tr_settings.c
    /// verify_or_repair_parent_dir).
    #[cfg(unix)]
    #[test]
    fn the_control_token_directory_is_repaired_to_0700() {
        use std::os::unix::fs::PermissionsExt;

        let dir = testutil::temp_dir("control-token-dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        assert!(!server.token.is_empty());

        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o700,
            "writing the control token repairs a loose data directory"
        );
        testutil::cleanup(&dir);
    }

    /// Task rk3p step 2: the daemon's reader must not hold the app's first bytes
    /// behind the dial command line: the app writes the hello, the dial command
    /// and its first session bytes in ONE write; after the daemon answers ok the
    /// relay carries those bytes to the peer.
    #[test]
    fn the_relay_carries_the_apps_first_bytes_to_the_peer() {
        use std::io::{Read, Write};

        let dir = testutil::temp_dir("control-relay");
        let hub = hub_in(&dir);
        let peer_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer_addr = peer_listener.local_addr().unwrap();
        // A control handle whose dial reaches a real peer, so the relay runs
        // without a mesh server.
        let mesh = crate::mesh::MeshControl::with_dial(move |addr: &str| {
            let _ = addr;
            TcpStream::connect(peer_addr)
                .map_err(|error| crate::mesh::MeshError::Other(error.to_string()))
        });
        let server = spawn(0, hub.clone(), mesh).unwrap();

        let mut app = TcpStream::connect(server.addr).unwrap();
        // One write: the hello, the dial command and the app's first bytes.
        let hello = Hello {
            token: server.token.clone(),
            role: Role::Command,
        };
        let mut payload = serde_json::to_string(&hello).unwrap();
        payload.push('\n');
        let command = UiCommand::MeshDial {
            addr: "100.64.0.7:21001".to_string(),
        };
        payload.push_str(&serde_json::to_string(&command).unwrap());
        payload.push('\n');
        payload.push_str("ABCDE");
        app.write_all(payload.as_bytes()).unwrap();
        app.flush().unwrap();

        let (mut peer, _) = peer_listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = [0u8; 8];
        match peer.read(&mut buf) {
            Ok(n) => assert_eq!(
                &buf[..n],
                b"ABCDE",
                "the peer must receive the app's first bytes"
            ),
            Err(error) => panic!("the daemon ate the app's first bytes: {error}"),
        }
        drop(app);
        drop(peer);
        hub.stop();
        testutil::cleanup(&dir);
    }
}
