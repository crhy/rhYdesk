//! The controller side of a live session, in process (task rd26): resolve a
//! peer from the outgoing computer list, race its candidate routes, introduce
//! and authenticate over Noise XK pinning the stored host key, request scopes
//! and wait for the host's consent decision. This is the flow the CLI's
//! `connect` and the Flutter FFI bridge share, so the bridge connects without
//! spawning the Unix CLI or the X11 viewer.
//!
//! Everything here is direct-only and authenticated (AGENTS.md): the host key
//! is pinned before the handshake, every message is bounded before parsing, the
//! invitation secret never rides in the clear, and there is no server, relay or
//! silent fallback. A peer whose identity changed is blocked until it is
//! explicitly replaced.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use rhydesk_directory::{Computers, PeerRecord, Ticket};
use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
use rhydesk_transport::{connect, Link, Session, SessionConfig, StaticKeys, TransportError};

use crate::protocol::{
    message_kind, read_bounded, write_bounded, ConsentResult, EndpointList, Hello, HelloAck,
    Observed, SessionRequest, TicketMessage, CONSENT_TIMEOUT_SECS, ENDPOINTS_MAX_BYTES,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_OBSERVED, KIND_REQUEST,
    KIND_TICKET,
};
use crate::routes::{
    connect_bounded, interface_addresses, manual_route_candidates, RouteResolver,
    CONNECT_TIMEOUT_SECS,
};
use crate::system::System;
use crate::{hex_encode, CoreError};

/// How long one stream wait blocks before the loop checks for a close. The same
/// budget the daemon gives one stream wait, so a stalled peer is dropped rather
/// than held.
const POLL: Duration = Duration::from_millis(500);

/// How long one connect may search in all when it has to join the mesh first.
const MESH_JOIN_LIMIT_SECS: u64 = 60;

/// Grace past the host's consent window before giving up on a decision.
const CONSENT_GRACE_SECS: u64 = 5;

/// A mesh join callback: join the owner's mesh with the ticket's key and return
/// the node's dial function. The callback is called when all known addresses
/// fail within the 3 s race window.
pub type MeshJoinCallback = std::sync::Arc<
    dyn Fn(
            &str,
            &str,
            &str,
        ) -> Result<
            std::sync::Arc<dyn Fn(std::net::SocketAddr) -> std::io::Result<Link> + Send + Sync>,
            CoreError,
        > + Send
        + Sync,
>;

/// What [`establish`] was asked to do: the peer to reach and, optionally, the
/// address and port overrides the caller supplies.
#[derive(Clone)]
pub struct ClientOptions {
    /// The peer's alias or device ID.
    pub name: String,
    /// Host address override; otherwise the peer's remembered routes.
    pub host: Option<SocketAddr>,
    /// Daemon port override; otherwise the daemon's default.
    pub port: Option<u16>,
    /// The viewer's display refresh in Hz (issue #33), advertised to the host
    /// so it can cap its capture; `None` keeps the host's default schedule.
    pub rate_hz: Option<u16>,
    /// The viewer's display size in pixels, advertised with the rate.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The viewer decodes VP9 I444 (full-resolution chroma, issue #38).
    pub i444: bool,
    /// The phone's pairing ticket, its signed bytes (issue #39): when present
    /// the hello says the controller brings a ticket, and the signed ticket is
    /// the first message inside the encrypted session, after the handshake has
    /// proved this controller's key.
    pub ticket: Option<Vec<u8>>,
    /// What the controller calls itself in the ticket message (issue #39):
    /// untrusted, the host cleans it; empty lets the host name the device by
    /// its fingerprint.
    pub self_name: String,
    /// The mesh join callback: called when all known addresses fail within 3 s.
    /// The callback joins the owner's mesh with the ticket's key and returns a
    /// dial function for the host's mesh address.
    pub mesh_join: Option<MeshJoinCallback>,
    /// Candidates from the peer's meeting note (design direct-p2p.md §6.4): the
    /// addresses the peer published in the DHT, raced and knocked beside the
    /// remembered routes. Sanitised and capped like any list from outside.
    pub meeting: Vec<SocketAddr>,
}

/// What [`establish`] is doing right now, so the caller can show progress while
/// the flow runs. The app's session screen walks Connecting → Waiting for host
/// approval → Viewing; the last step belongs to the caller once `establish`
/// returns, so only the two pre-session steps are reported here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectPhase {
    /// Dialling the peer's routes and running the authenticated handshake.
    Connecting,
    /// The session is authenticated; the host's consent decision is awaited.
    WaitingForApproval,
}

/// An authenticated, consented session ready to stream frames and input.
pub struct Established {
    /// The authenticated transport session.
    pub session: Session<Link>,
    /// A duplicate of the session stream, polled for frame availability; the
    /// session keeps the original and the duplicate is only polled, never read.
    pub viewer_stream: Link,
    /// The route this session dialled.
    pub route: SocketAddr,
    /// The peer's display name.
    pub alias: String,
    /// The peer's device ID.
    pub device_id: DeviceId,
    /// The scope names the host granted.
    pub granted: Vec<String>,
    /// Whether the grant includes control.
    pub control: bool,
    /// Whether the session shares clipboard text (issue #20): the host granted
    /// it, the viewer asked for it and the host's decision approved it.
    pub clipboard: bool,
    /// What the host runs (issue #5), when the host answered: the family, the
    /// distribution and the families it derives from. `None` from a host before
    /// that field, and never trusted raw - callers clean it before use.
    pub host_system: Option<System>,
    /// The way this session runs (task dp1 step 6): `"Direct (UDP)"` when the
    /// link is QUIC, `"Direct (TCP)"` when it is the TCP link. The session
    /// details show it.
    pub way: &'static str,
}

/// The peer record for `name`: a device ID, else a unique alias match. Shared
/// by `connect`, the status probe and the access commands.
pub fn select_peer(computers: &Computers, name: &str) -> Result<PeerRecord, CoreError> {
    if let Ok(device_id) = name.parse::<DeviceId>() {
        return computers
            .get(&device_id)
            .cloned()
            .ok_or_else(|| CoreError::Argument(format!("no computer {device_id}: pair it first")));
    }
    let needle = name.trim().to_lowercase();
    let matches: Vec<PeerRecord> = computers
        .list()
        .into_iter()
        .filter(|record| record.alias().to_lowercase() == needle)
        .collect();
    match matches.len() {
        0 => Err(CoreError::Argument(format!(
            "no computer named {name}: pair it first (rhydesk list)"
        ))),
        1 => Ok(matches.into_iter().next().expect("one match")),
        _ => Err(CoreError::Argument(format!(
            "several computers match {name}; use the device id"
        ))),
    }
}

/// Resolve the peer, race its routes, handshake, request scopes and wait for
/// the host's consent decision. The first candidate that authenticates wins and
/// its address is remembered; the host's endpoint hints become remembered
/// routes for the next connect (design 04). A peer whose identity changed is
/// blocked until it is explicitly replaced.
///
/// `progress` reports [`ConnectPhase`] at the two steps that happen before the
/// session is usable — dialling and the consent wait — so the caller can show
/// the Connecting → Waiting for host approval flow; it is called at most once
/// per phase per call. The caller owns the Viewing step once this returns.
pub fn establish(
    computers: &mut Computers,
    identity: &Identity,
    keys: &StaticKeys,
    options: ClientOptions,
    progress: &mut dyn FnMut(ConnectPhase),
) -> Result<Established, CoreError> {
    let dial = std::sync::Arc::new(|addr| {
        connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
    });
    establish_with_dial(computers, identity, keys, options, progress, dial)
}

/// Join the owner's mesh with the ticket's single-use key and run the session
/// over the host's tailnet address (issue #39 step 2): the same bounded
/// plaintext hello every candidate sends, the ticket inside the verified
/// session, and the host's mesh address as the route.
#[allow(clippy::too_many_arguments)]
fn join_mesh_with_ticket(
    login_server: String,
    auth_key: String,
    host_addr: std::net::Ipv4Addr,
    mesh_join: MeshJoinCallback,
    identity: Identity,
    secret_bytes: [u8; 32],
    pinned_key: VerifyingKey,
    pinned_static: [u8; 32],
    ticket: Option<Vec<u8>>,
    self_name: String,
    alias: String,
) -> Result<(Session<Link>, Link, SocketAddr), CoreError> {
    let dial_fn = mesh_join(&login_server, &auth_key, &alias)
        .map_err(|e| CoreError::Protocol(format!("mesh join failed: {e}")))?;
    let mesh_addr = SocketAddr::from((host_addr, crate::DEFAULT_PORT));
    let mut stream =
        dial_fn(mesh_addr).map_err(|e| CoreError::Protocol(format!("mesh dial failed: {e}")))?;
    stream
        .set_read_timeout(Some(POLL))
        .map_err(CoreError::from)?;
    // The same bounded plaintext hello as every other candidate: the host reads
    // it to learn this controller's key before the handshake (the daemon's pump
    // expects it on every connection).
    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        ticket: ticket.is_some(),
        name: None,
        mesh_only: false,
        probe: false,
        // A mesh key request asks nothing of the classes, so it stays on the
        // one stream it arrived on.
        mux: false,
    };
    write_bounded(&mut stream, &serde_json::to_vec(&hello)?, HELLO_MAX_BYTES)?;
    // A freshly joined node dials a cold mesh path: the first hello may not be
    // answered within the poll window, so retry the ack until the path warms
    // (bounded), rather than failing the join on one slow round trip.
    let ack_deadline = Instant::now() + Duration::from_secs(15);
    let ack_bytes = loop {
        match read_bounded(&mut stream, HELLO_MAX_BYTES) {
            Ok(bytes) => break bytes,
            Err(CoreError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && Instant::now() < ack_deadline =>
            {
                std::thread::sleep(POLL);
            }
            Err(error) => return Err(error),
        }
    };
    let ack: HelloAck = serde_json::from_slice(&ack_bytes)
        .map_err(|_| CoreError::Protocol("malformed hello ack".into()))?;
    if !ack.is_ok() {
        return Err(CoreError::Protocol(format!(
            "host refused over the mesh: {}",
            ack.reason.unwrap_or_else(|| "refused".into())
        )));
    }
    let viewer_stream = stream.duplicate().map_err(CoreError::from)?;
    let config = SessionConfig::new(pinned_key)
        .with_remote_static_key(&pinned_static)
        .with_prologue_extra(stream.prologue_extra());
    let mut session = connect(
        &identity,
        &StaticKeys::from_secret_bytes(secret_bytes),
        &config,
        stream,
    )
    .map_err(CoreError::from)?;

    // Send the ticket as the first message inside the session.
    if let Some(raw) = ticket.as_deref() {
        let message = TicketMessage {
            ticket: hex_encode(raw),
            name: self_name,
        };
        let mut bytes = vec![KIND_TICKET];
        bytes.extend_from_slice(&serde_json::to_vec(&message)?);
        session.send(&bytes)?;
    }
    Ok((session, viewer_stream, mesh_addr))
}

/// Use an application-owned mesh socket for selected routes. All routes
/// still go through the same pinned handshake and host consent.
pub fn establish_with_dial(
    computers: &mut Computers,
    identity: &Identity,
    keys: &StaticKeys,
    mut options: ClientOptions,
    progress: &mut dyn FnMut(ConnectPhase),
    dial: std::sync::Arc<dyn Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync>,
) -> Result<Established, CoreError> {
    progress(ConnectPhase::Connecting);
    let record = select_peer(computers, &options.name)?;
    if record.is_identity_changed() {
        return Err(CoreError::Argument(format!(
            "{} has a changed identity and is blocked until it is explicitly replaced",
            record.device_id()
        )));
    }
    let pinned_key = VerifyingKey::from_bytes(record.public_key())
        .map_err(|_| CoreError::Protocol("stored public key is invalid".into()))?;

    // Parse the ticket's mesh block (issue #39 step 2): the client's single-use
    // mesh key and the host's tailnet address, so the client can join the owner's
    // mesh when none of the known addresses answers within 3 s.
    let mesh_block = options.ticket.as_deref().and_then(|raw| {
        Ticket::parse(raw).ok().and_then(|ticket| {
            ticket
                .mesh()
                .map(|m| (m.login_server.clone(), m.auth_key.clone(), m.host_addr))
        })
    });

    // Race the candidate routes concurrently: the remembered last working route
    // first, then the manual endpoint. The first candidate that authenticates wins
    // within 3 s, and its address is remembered so the next connect tries it first
    // (design 04, issue #39 step 2).
    let candidates = connect_candidates(&record, &options)?;
    let race_start = Instant::now();
    let race_deadline = race_start + Duration::from_secs(3);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut handles = Vec::new();
    let secret_bytes = *keys.secret();
    for addr in candidates.iter().copied() {
        let tx = tx.clone();
        let identity_c = identity.clone();
        let keys_c = StaticKeys::from_secret_bytes(secret_bytes);
        let pinned_key_c = pinned_key;
        let static_key_c = *record.static_key();
        let ticket_c = options.ticket.clone();
        let self_name_c = options.self_name.clone();
        let dial_c = dial.clone();
        handles.push(std::thread::spawn(move || {
            let result = handshake_candidate(
                addr,
                &identity_c,
                &keys_c,
                &pinned_key_c,
                &static_key_c,
                ticket_c.as_deref(),
                &self_name_c,
                false,
                &*dial_c,
            );
            let _ = tx.send((addr, result));
        }));
    }

    // Design §5: open the way before the race reaches it. The client knocks the
    // host's UDP candidates so the host's knock filter marks the path, then runs
    // the handshake on the candidate whose UDP answered. This runs beside the
    // race, so a host that answers quickly is reached by the opener's route and a
    // host that does not answer costs nothing extra. The knock key is the pair's
    // shared key from their pinned static keys, the same one the host derives.
    let knock_key = rhydesk_quic::KnockKey::from_statics(&secret_bytes, record.static_key());
    {
        let tx = tx.clone();
        let identity_c = identity.clone();
        let keys_c = StaticKeys::from_secret_bytes(secret_bytes);
        let pinned_key_c = pinned_key;
        let static_key_c = *record.static_key();
        let ticket_c = options.ticket.clone();
        let self_name_c = options.self_name.clone();
        let candidates_c = candidates.clone();
        // The opener's socket is the one the session dials on afterwards, so it
        // binds the service port when that port is free: the host's router then
        // sees the dial on the same outside port its own knock left from, which
        // is the established state a strict router waits for (design §5). An
        // ephemeral port is the fallback when something else holds it.
        let service_port = options.port.unwrap_or(crate::DEFAULT_PORT);
        std::thread::spawn(move || {
            let socket =
                match std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, service_port)) {
                    Ok(socket) => socket,
                    Err(_) => match std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
                    {
                        Ok(socket) => socket,
                        Err(_) => return,
                    },
                };
            let mut opener = rhydesk_quic::Opener::new(
                socket,
                candidates_c,
                knock_key,
                std::sync::Arc::new(rhydesk_quic::opening::SystemClock),
            );
            let winner = opener.run();
            // The address the host's knock arrived on is the outside address the
            // host mapped us to, which its candidate list cannot carry: behind a
            // router that takes a new port per destination, that is the only
            // address which reaches it (design §6). It wins over a candidate when
            // both are known.
            let observed = opener.observed();
            if let Some(target) = observed.or(winner) {
                // Dial on the very socket the knocks left from, so the host's
                // knock filter has already marked this source and the QUIC Initial
                // passes it (a fresh socket would carry a different source).
                let socket = std::sync::Arc::new(std::sync::Mutex::new(Some(opener.into_socket())));
                let dial_c = move |addr: SocketAddr| -> std::io::Result<Link> {
                    let mut held = socket.lock().unwrap();
                    let taken = held
                        .take()
                        .ok_or_else(|| std::io::Error::other("the opener socket is used"))?;
                    rhydesk_quic::dial_on_socket(addr, taken).map(Link::quic)
                };
                let result = handshake_candidate(
                    target,
                    &identity_c,
                    &keys_c,
                    &pinned_key_c,
                    &static_key_c,
                    ticket_c.as_deref(),
                    &self_name_c,
                    false,
                    &dial_c,
                );
                let _ = tx.send((target, result));
            }
        });
    }
    drop(tx);

    // Wait for the first candidate that succeeds within 3 s.
    let mut established = None;
    let mut last_error = None;
    while Instant::now() < race_deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((addr, Ok((session, viewer_stream)))) => {
                established = Some((session, viewer_stream, addr));
                break;
            }
            Ok((_, Err(error))) => last_error = Some(error),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // Issue #39 step 2: at the 3 s give-up a ticket's mesh block starts the join
    // on its own thread, and the other candidates keep racing until their own
    // limits. A first join takes many seconds (key, login, peers), a handshake
    // over a slow relay takes some: neither is cut short, only bounded.
    let search_deadline = race_start + Duration::from_secs(MESH_JOIN_LIMIT_SECS);
    let mut candidates_done = false;
    let mut mesh_rx = None;
    let mut mesh_error = None;
    if established.is_none() {
        if let Some((login_server, auth_key, host_addr)) = mesh_block {
            if let Some(mesh_join) = options.mesh_join.take() {
                let (tx, rx) = std::sync::mpsc::channel();
                let tx_c = tx.clone();
                let identity_c = identity.clone();
                let secret_bytes = *keys.secret();
                let pinned_key_c = pinned_key;
                let static_key_c = *record.static_key();
                let ticket_c = options.ticket.clone();
                let self_name_c = options.self_name.clone();
                let alias_c = record.alias().to_string();
                std::thread::spawn(move || {
                    let _ = tx_c.send(join_mesh_with_ticket(
                        login_server,
                        auth_key,
                        host_addr,
                        mesh_join,
                        identity_c,
                        secret_bytes,
                        pinned_key_c,
                        static_key_c,
                        ticket_c,
                        self_name_c,
                        alias_c,
                    ));
                });
                drop(tx);
                mesh_rx = Some(rx);
            }
        }
    }

    // The first that authenticates wins, whether it is the mesh join or one of
    // the candidates, and the losers are closed by dropping their sessions.
    while established.is_none()
        && !(candidates_done && mesh_rx.is_none())
        && Instant::now() < search_deadline
    {
        let mesh_result = mesh_rx
            .as_ref()
            .map(|rx| rx.recv_timeout(Duration::from_millis(50)));
        if let Some(result) = mesh_result {
            match result {
                Ok(Ok((session, viewer_stream, addr))) => {
                    established = Some((session, viewer_stream, addr));
                    break;
                }
                Ok(Err(error)) => mesh_error = Some(error),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                // The join thread is done: its answer, good or bad, has been
                // collected, so stop asking it.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => mesh_rx = None,
            }
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((addr, Ok((session, viewer_stream)))) => {
                established = Some((session, viewer_stream, addr));
                break;
            }
            Ok((_, Err(error))) => last_error = Some(error),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => candidates_done = true,
        }
    }

    let (mut session, viewer_stream, addr) = established.ok_or_else(|| {
        mesh_error.unwrap_or_else(|| {
            last_error.unwrap_or_else(|| {
                CoreError::Argument(format!("no route for {}: pair it first", record.alias()))
            })
        })
    })?;
    computers.add_route(&record.device_id(), &addr.to_string())?;
    computers.note_authenticated(&record.device_id())?;

    // Request view, control and clipboard inside the session, advertising the
    // viewer's display rate and size (issue #33) so the host caps its capture to
    // what the viewer can present; absent preferences keep the host's default.
    // Clipboard is asked for because a host that does not share it simply does
    // not grant it: the session's rights are the intersection of the grant, the
    // request and the host's decision, so an older host that never grants
    // clipboard leaves the session exactly as it was.
    let scope = vec![
        "view".to_string(),
        "control".to_string(),
        "clipboard".to_string(),
    ];
    let mut request_json = SessionRequest::with_viewer_codecs(&scope);
    request_json.rate_hz = options.rate_hz;
    request_json.width = options.width;
    request_json.height = options.height;
    request_json.i444 = options.i444;
    // Issue #5 step 4: say what this computer is called, inside the session, so
    // a host that stored a wrong name at pairing can correct it at this
    // connection. Empty means the install has no name to give.
    let self_name = options.self_name.trim();
    if !self_name.is_empty() {
        request_json.name = Some(self_name.to_string());
    }
    // Issue #5: say what this computer runs, so the host can show which system
    // the viewer sits on.
    request_json.system = Some(System::local());
    let mut request = vec![KIND_REQUEST];
    request.extend_from_slice(&serde_json::to_vec(&request_json)?);
    session.send(&request)?;
    // Task dp2 step 5: tell the host the UDP address it is seen from (the host's
    // address as this client dialled it), so the host remembers the route the
    // path answered on. Sent after the request so an older host still reads the
    // request first; best effort - a failed send never fails the session.
    let _ = session.send(&Observed::message(addr));
    progress(ConnectPhase::WaitingForApproval);

    // The host's consent decision; the host may prompt a human for up to
    // CONSENT_TIMEOUT_SECS, so wait past one window plus a grace. The host may
    // first offer its endpoint hints (design 04): a bounded list of its
    // reachable addresses, re-learned only inside this verified session.
    let mut buffer = Vec::new();
    let mut hints: Vec<SocketAddr> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(CONSENT_TIMEOUT_SECS + CONSENT_GRACE_SECS);
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => {
                let kind = message_kind(&buffer)?;
                if kind == KIND_ENDPOINTS {
                    collect_endpoint_hints(&buffer, &mut hints)?;
                    continue;
                }
                // Task dp2 step 5: the host reports the UDP address it sees this
                // client from; remember it as a route for the next opening.
                if kind == KIND_OBSERVED {
                    if let Some(observed) = Observed::parse(&buffer) {
                        hints.push(observed);
                    }
                    continue;
                }
                break;
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(CoreError::Protocol(
                        "no consent decision from the host".into(),
                    ));
                }
            }
            Err(TransportError::Closed) => {
                return Err(CoreError::Protocol("host closed before consenting".into()));
            }
            Err(error) => return Err(error.into()),
        }
    }

    // design 04: an address change is re-learned on the next authenticated
    // contact — the host's hints become remembered routes for the next connect,
    // newest first, after the route this session dialled.
    remember_hints(
        computers,
        &record.device_id(),
        &hints,
        &interface_addresses(),
    )?;

    if message_kind(&buffer)? != KIND_CONSENT {
        return Err(CoreError::Protocol("expected a consent result".into()));
    }
    let result: ConsentResult = serde_json::from_slice(&buffer[1..])
        .map_err(|_| {
            // Task rk11 step 12: the host answered in a form this viewer cannot
            // read - this computer runs an older rhYdesk than the host. Say so
            // in plain words, naming the computer to update.
            CoreError::Protocol(
                "the host's consent answer is in a form this viewer cannot read - update rhYdesk on this computer".into(),
            )
        })?;
    // Issue #5: remember what the host runs, cleaned because it came from the
    // other side, so the computer list can draw its logo. Refreshed at every
    // connection; a host before that field answers nothing and the record keeps
    // what it had.
    if let Some(system) = result.system.as_ref() {
        computers.set_system(&record.device_id(), &system.clean())?;
    }
    if !result.is_approved() {
        let reason = result.reason.unwrap_or_else(|| "denied".to_string());
        return Err(CoreError::Protocol(format!("host denied: {reason}")));
    }

    let granted = result.granted.clone();
    let control = granted.iter().any(|scope| scope == "control");
    let clipboard = granted.iter().any(|scope| scope == "clipboard");
    // Task dp1 step 6: the way the session runs, from the link it settled on.
    let way = if viewer_stream.as_quic().is_some() {
        "Direct (UDP)"
    } else {
        "Direct (TCP)"
    };
    Ok(Established {
        session,
        viewer_stream,
        route: addr,
        alias: record.alias().to_string(),
        device_id: record.device_id(),
        granted,
        control,
        clipboard,
        host_system: result.system.map(|system| system.clean()),
        way,
    })
}

/// The candidate routes `connect` races, in resolver order: the remembered last
/// working routes (tried first, exactly as stored), then the same IPs and the
/// manual `--host` endpoint at the service port. Empty — no route and no host —
/// is an argument error naming both ways.
fn connect_candidates(
    record: &PeerRecord,
    options: &ClientOptions,
) -> Result<Vec<SocketAddr>, CoreError> {
    // A loopback pairing answered on the daemon itself, so the remembered
    // route's port is the service port; dialling DEFAULT_PORT on a loopback IP
    // would reach a port nothing there listens on. LAN pairings keep the
    // daemon-port candidate (the share listener that answered is one-use).
    let port = options
        .port
        .or_else(|| options.host.map(|host| host.port()))
        .unwrap_or_else(|| loopback_service_port(record.routes()).unwrap_or(crate::DEFAULT_PORT));
    let mut resolver = RouteResolver::new();
    resolver.remember(record.routes());
    if let Some(host) = options.host {
        resolver.manual(host);
    }
    // The peer's manual routes (task rd17): user-supplied reachable addresses,
    // resolved here — a DNS name with a bounded DNS wait (design 04).
    resolver.user_routes(&manual_route_candidates(record));
    let mut candidates = resolver.service_candidates(port);
    // The meeting note's candidates (design direct-p2p.md §6.4): the addresses
    // the peer published in the DHT. Untrusted like any list from outside, so
    // sanitised and capped; raced and knocked beside the remembered routes.
    for addr in rhydesk_quic::sanitize(&options.meeting) {
        if !candidates.contains(&addr) {
            candidates.push(addr);
        }
    }
    if candidates.is_empty() {
        return Err(CoreError::Argument(format!(
            "no route for {}: pair it first or pass --host",
            record.alias()
        )));
    }
    Ok(candidates)
}

/// The port of the first loopback remembered route, if any: a loopback pairing
/// answered on the daemon itself, so that port is the service port.
fn loopback_service_port(routes: &[String]) -> Option<u16> {
    routes
        .iter()
        .filter_map(|route| route.parse::<SocketAddr>().ok())
        .find(|addr| addr.ip().is_loopback())
        .map(|addr| addr.port())
}

/// Collect the host's endpoint hints from one KIND_ENDPOINTS message (design
/// 04): every entry a concrete dialable address; malformed entries are
/// skipped, and an over-long message is a protocol error (AGENTS.md: bounded
/// parse of untrusted input). Wildcards are never hints.
fn collect_endpoint_hints(buffer: &[u8], hints: &mut Vec<SocketAddr>) -> Result<(), CoreError> {
    if buffer.len() > ENDPOINTS_MAX_BYTES {
        return Err(CoreError::Protocol("endpoint hints are too long".into()));
    }
    let list: EndpointList = serde_json::from_slice(&buffer[1..])
        .map_err(|_| CoreError::Protocol("malformed endpoint hints".into()))?;
    for endpoint in &list.endpoints {
        if let Ok(addr) = endpoint.parse::<SocketAddr>() {
            if !addr.ip().is_unspecified() && !hints.contains(&addr) {
                hints.push(addr);
            }
        }
    }
    Ok(())
}

/// Store the host's endpoint hints as remembered routes for the next connect,
/// newest first, after the route this session dialled. A hint carrying one of
/// `own` — this machine's interface addresses — is not a route to the host and
/// is dropped: it is either a NAT collision, where the address is this machine's
/// inside the host's namespace, or the host on this same machine, which pairing
/// already routes. Stored, it would race this machine's own daemon on every
/// later connect, and that daemon's "no access grant" refusal would mask the
/// host's real verdict.
fn remember_hints(
    computers: &mut Computers,
    device_id: &DeviceId,
    hints: &[SocketAddr],
    own: &[IpAddr],
) -> Result<(), CoreError> {
    for hint in hints {
        if own.contains(&hint.ip()) {
            continue;
        }
        computers.add_route(device_id, &hint.to_string())?;
    }
    Ok(())
}

/// Introduce and authenticate against one candidate route: the bounded
/// plaintext hello, then the Noise XK handshake pinning exactly the stored host
/// static key (task rd20). A ticket the controller brings (issue #39) rides as
/// the first message inside the encrypted session, right after the handshake
/// has proved the controller's key. Returns the session plus a duplicate of the
/// stream for the viewer's poll loop. Any failure here means this candidate
/// lost the race; the caller moves to the next candidate.
///
/// `mesh_only` says in the clear that this connection only asks for a mesh key
/// (issue #39): the host serves it without taking the session slot, so a phone
/// paired by QR gets a key although another computer is connected.
#[allow(clippy::too_many_arguments)]
pub fn handshake_candidate(
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    pinned_key: &VerifyingKey,
    pinned_static: &[u8; 32],
    ticket: Option<&[u8]>,
    self_name: &str,
    mesh_only: bool,
    dial: &dyn Fn(SocketAddr) -> std::io::Result<Link>,
) -> Result<(Session<Link>, Link), CoreError> {
    let mut stream = dial(addr)?;
    stream.set_read_timeout(Some(POLL))?;
    // A duplicate of the stream for the viewer's poll loop. The session keeps
    // the original; the duplicate's descriptor is only polled, never read.
    let viewer_stream = stream.duplicate()?;

    // The bounded plaintext hello: claim this machine's identity key, and say
    // whether a pairing ticket follows inside the session (issue #39).
    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        ticket: ticket.is_some(),
        name: None,
        mesh_only,
        probe: false,
        // On a QUIC connection the classes run on separate streams (task dp4);
        // the daemon reads this to know whether sides follow. TCP always says no.
        mux: stream.as_quic().is_some(),
    };
    write_bounded(&mut stream, &serde_json::to_vec(&hello)?, HELLO_MAX_BYTES)?;
    let ack_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES)?;
    let ack: HelloAck = serde_json::from_slice(&ack_bytes)
        .map_err(|_| CoreError::Protocol("malformed hello ack".into()))?;
    if !ack.is_ok() {
        let reason = ack.reason.unwrap_or_else(|| "refused".to_string());
        return Err(CoreError::Protocol(format!("host refused: {reason}")));
    }

    // Handshake over Noise XK, pinning exactly the stored host static key:
    // the handshake authenticates that exact host and a different one fails.
    let config = SessionConfig::new(*pinned_key)
        .with_remote_static_key(pinned_static)
        .with_prologue_extra(stream.prologue_extra());
    let mut session = connect(identity, keys, &config, stream)?;

    // The ticket itself is the first message inside the encrypted session: the
    // handshake proved the controller's key, so the ticket can no longer be
    // copied off the open network.
    if let Some(raw) = ticket {
        let message = TicketMessage {
            ticket: hex_encode(raw),
            name: self_name.to_string(),
        };
        let mut bytes = vec![KIND_TICKET];
        bytes.extend_from_slice(&serde_json::to_vec(&message)?);
        session.send(&bytes)?;
    }
    Ok((session, viewer_stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        hex_decode, EndpointList, ENDPOINTS_MAX_BYTES, HELLO_MAX_BYTES, HELLO_VERSION,
        KIND_CONSENT, KIND_ENDPOINTS, KIND_REQUEST,
    };
    use rhydesk_directory::Platform;
    use rhydesk_transport::accept;
    use std::fs;
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rhydesk-core-client-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn select_peer_matches_a_unique_alias_case_insensitively() {
        let dir = temp_dir("alias");
        let mut computers = Computers::open(&dir).unwrap();
        let key = [7u8; 32];
        computers
            .add(PeerRecord::new(
                DeviceId::from_public_key(&key),
                key,
                [8u8; 32],
                "Studio PC",
                "Studio PC",
                Platform::Linux,
            ))
            .unwrap();

        let found = select_peer(&computers, "studio pc").unwrap();
        assert_eq!(found.alias(), "Studio PC");
        cleanup(&dir);
    }

    #[test]
    fn select_peer_resolves_a_device_id() {
        let dir = temp_dir("device-id");
        let key = [9u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                key,
                [8u8; 32],
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();

        let found = select_peer(&computers, &device_id.to_string()).unwrap();
        assert_eq!(found.device_id(), device_id);
        cleanup(&dir);
    }

    #[test]
    fn select_peer_reports_an_unknown_name() {
        let dir = temp_dir("unknown");
        let computers = Computers::open(&dir).unwrap();
        assert!(matches!(
            select_peer(&computers, "ghost"),
            Err(CoreError::Argument(_))
        ));
        cleanup(&dir);
    }

    #[test]
    fn connect_tries_remembered_routes_first_then_the_manual_host() {
        // Design 04: "Try the last authenticated address, fresh invitation hints
        // and user-supplied reachable addresses." The remembered route is tried
        // first exactly as stored, then the same IP at the service port, then the
        // manual endpoint at the service port.
        let key = [3u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let dir = temp_dir("route");
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                key,
                [8u8; 32],
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers.add_route(&device_id, "10.0.0.5:21000").unwrap();
        let record = computers.get(&device_id).unwrap().clone();

        // --host is a manual endpoint; the service port falls back to its port.
        let options = ClientOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        assert_eq!(
            connect_candidates(&record, &options).unwrap(),
            vec![
                addr("10.0.0.5:21000"), // remembered route, exactly as stored
                addr("10.0.0.5:22000"), // route IP at the service port
                addr("10.9.0.1:22000"), // manual endpoint at the service port
            ]
        );

        // --port overrides the resolved service port.
        let options = ClientOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: Some(3000),
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        let candidates = connect_candidates(&record, &options).unwrap();
        assert!(candidates.contains(&addr("10.0.0.5:3000")));
        assert!(candidates.contains(&addr("10.9.0.1:3000")));

        // No host: the remembered route is tried first, then at the daemon port.
        let options = ClientOptions {
            name: "Road".into(),
            host: None,
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        assert_eq!(
            connect_candidates(&record, &options).unwrap(),
            vec![addr("10.0.0.5:21000"), addr("10.0.0.5:21001")]
        );
        cleanup(&dir);
    }

    #[test]
    fn manual_routes_join_the_race_after_the_remembered_routes() {
        // task rd17 / design 04: the peer's manual routes are raced after the
        // remembered routes and the manual --host endpoint — as stored, then
        // their IPs at the service port.
        let key = [5u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let dir = temp_dir("manual-routes");
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                key,
                [8u8; 32],
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers.add_route(&device_id, "10.0.0.5:21001").unwrap();
        computers
            .add_manual_route(&device_id, "10.5.0.1:21001")
            .unwrap();
        let record = computers.get(&device_id).unwrap().clone();

        let options = ClientOptions {
            name: "Road".into(),
            host: None,
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        assert_eq!(
            connect_candidates(&record, &options).unwrap(),
            vec![addr("10.0.0.5:21001"), addr("10.5.0.1:21001")]
        );

        // With --host the endpoint races before the manual routes.
        let options = ClientOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        assert_eq!(
            connect_candidates(&record, &options).unwrap(),
            vec![
                addr("10.0.0.5:21001"), // remembered route, exactly as stored
                addr("10.0.0.5:22000"), // route IP at the service port
                addr("10.9.0.1:22000"), // manual endpoint at the service port
                addr("10.5.0.1:21001"), // manual route, exactly as stored
                addr("10.5.0.1:22000"), // manual route IP at the service port
            ]
        );
        cleanup(&dir);
    }

    #[test]
    fn a_hint_carrying_one_of_our_own_addresses_is_not_stored_as_a_route() {
        // The two-VM gate's S4: the host advertises its NAT address, which is
        // also the viewer's own — both VMs answer as 10.0.2.15 inside their own
        // namespace. Stored as a route, every later connect races this machine's
        // own daemon, whose "no access grant" masks the host's real "access
        // revoked" verdict.
        let key = [6u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let dir = temp_dir("hint-own");
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                key,
                [8u8; 32],
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        let hints = vec![addr("10.0.2.15:21001"), addr("192.168.77.11:21001")];
        let own: Vec<IpAddr> = vec![
            "10.0.2.15".parse().unwrap(),
            "192.168.77.10".parse().unwrap(),
        ];
        remember_hints(&mut computers, &device_id, &hints, &own).unwrap();
        let record = computers.get(&device_id).unwrap().clone();
        assert_eq!(record.routes(), ["192.168.77.11:21001"]);
        cleanup(&dir);
    }

    #[test]
    fn endpoint_hints_are_collected_and_wildcards_skipped() {
        // design 04: hints are concrete routes; a wildcard and a malformed
        // entry are never hints, and an over-long message is refused (the
        // bounded parse of untrusted input).
        let mut hints = Vec::new();
        let mut message = vec![KIND_ENDPOINTS];
        message.extend_from_slice(
            &serde_json::to_vec(&EndpointList {
                endpoints: vec![
                    "10.0.0.5:21001".to_string(),
                    "0.0.0.0:21001".to_string(),
                    "not-a-route".to_string(),
                ],
            })
            .unwrap(),
        );
        collect_endpoint_hints(&message, &mut hints).unwrap();
        assert_eq!(hints, vec![addr("10.0.0.5:21001")]);

        let mut overlong = vec![KIND_ENDPOINTS];
        overlong.extend_from_slice(&vec![b'x'; ENDPOINTS_MAX_BYTES + 1]);
        assert!(collect_endpoint_hints(&overlong, &mut hints).is_err());
    }

    #[test]
    fn connect_candidates_need_a_route_or_a_host() {
        let key = [4u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let record = PeerRecord::new(device_id, key, [8u8; 32], "Road", "Road", Platform::Linux);
        let options = ClientOptions {
            name: "Road".into(),
            host: None,
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        assert!(matches!(
            connect_candidates(&record, &options),
            Err(CoreError::Argument(_))
        ));
    }

    /// The meeting note's candidates join the race beside the remembered routes
    /// (design direct-p2p.md §6.4): sanitised like any list from outside, so a
    /// duplicate appears once and a loopback address is dropped.
    #[test]
    fn meeting_candidates_join_the_race() {
        let key = [4u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let record = PeerRecord::new(device_id, key, [8u8; 32], "Road", "Road", Platform::Linux);
        let host: SocketAddr = "10.20.1.5:21001".parse().unwrap();
        let meeting: SocketAddr = "10.77.0.2:21001".parse().unwrap();
        let loopback: SocketAddr = "127.0.0.1:21001".parse().unwrap();
        let options = ClientOptions {
            name: "Road".into(),
            host: Some(host),
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: vec![meeting, meeting, loopback],
        };
        let candidates = connect_candidates(&record, &options).unwrap();
        assert!(candidates.contains(&host), "the manual host is in the race");
        assert_eq!(
            candidates.iter().filter(|a| **a == meeting).count(),
            1,
            "the meeting candidate appears once"
        );
        assert!(
            !candidates.contains(&loopback),
            "a loopback meeting candidate is dropped"
        );
    }

    /// A fake host on 127.0.0.1 mirroring the daemon's side of the flow: the
    /// bounded plaintext hello is read and its claimed identity key pinned,
    /// the ack goes out, Noise XK runs over the accepted stream, the
    /// controller's request is received and `decision` is sent back as the
    /// consent result. Returns the dial address and the host thread.
    fn fake_host(
        host_identity: Identity,
        host_keys: StaticKeys,
        decision: ConsentResult,
    ) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            assert_eq!(hello.v, HELLO_VERSION);
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            message.extend_from_slice(&serde_json::to_vec(&decision).unwrap());
            session.send(&message).unwrap();
        });
        (addr(&format!("127.0.0.1:{port}")), handle)
    }

    /// A peer record for the fake host: its identity key is pinned for the
    /// handshake and its static key is presented, so both sides authenticate.
    fn host_record(
        computers: &mut Computers,
        host_device: DeviceId,
        host_public: [u8; 32],
        host_static: [u8; 32],
        host_addr: SocketAddr,
    ) {
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers
            .add_route(&host_device, &host_addr.to_string())
            .unwrap();
    }

    #[test]
    fn establish_reports_connecting_then_waiting_for_approval() {
        // The app's session screen walks Connecting → Waiting for host
        // approval → Viewing, and the two in-session steps are exactly what
        // establish reports: dialling first, then the consent wait. Viewing
        // belongs to the caller once establish returns.
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();
        let (host_addr, host) = fake_host(
            host_identity,
            host_keys,
            ConsentResult::approved(&["view".to_string(), "control".to_string()]),
        );

        let dir = temp_dir("phases");
        let mut computers = Computers::open(&dir).unwrap();
        host_record(
            &mut computers,
            host_device,
            host_public,
            host_static,
            host_addr,
        );

        let mut phases = Vec::new();
        let established = establish(
            &mut computers,
            &client_identity,
            &client_keys,
            ClientOptions {
                name: "Road".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: None,
                self_name: String::new(),
                mesh_join: None,
                meeting: Vec::new(),
            },
            &mut |phase| phases.push(phase),
        )
        .unwrap();
        assert_eq!(
            phases,
            vec![ConnectPhase::Connecting, ConnectPhase::WaitingForApproval]
        );
        assert!(established.control);
        assert_eq!(established.route, host_addr);
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Issue #5: the controller says what it is called and what it runs inside
    /// the session, and remembers what the host answered.
    #[test]
    fn a_controller_says_its_name_and_system_and_remembers_the_hosts() {
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();

        // A host that reads the request and answers with a system of its own.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host_system = System::new("windows", "windows", Vec::new());
        let announced = host_system.clone();
        let seen: Arc<Mutex<Option<SessionRequest>>> = Arc::new(Mutex::new(None));
        let seen_clone = Arc::clone(&seen);
        let host = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(VerifyingKey::from_bytes(&key_bytes).unwrap()),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            let request: SessionRequest = serde_json::from_slice(&buffer[1..]).unwrap();
            *seen_clone.lock().unwrap() = Some(request);
            let mut decision = ConsentResult::approved(&["view".to_string()]);
            decision.system = Some(announced);
            let mut message = vec![KIND_CONSENT];
            message.extend_from_slice(&serde_json::to_vec(&decision).unwrap());
            session.send(&message).unwrap();
        });

        let dir = temp_dir("system-and-name");
        let mut computers = Computers::open(&dir).unwrap();
        host_record(
            &mut computers,
            host_device,
            host_public,
            host_static,
            addr(&format!("127.0.0.1:{port}")),
        );
        let established = establish(
            &mut computers,
            &client_identity,
            &client_keys,
            ClientOptions {
                name: "Road".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: None,
                self_name: "Road laptop".into(),
                mesh_join: None,
                meeting: Vec::new(),
            },
            &mut |_| {},
        )
        .unwrap();

        let request = seen
            .lock()
            .unwrap()
            .clone()
            .expect("the host read the request");
        assert_eq!(request.name.as_deref(), Some("Road laptop"));
        assert!(request.system.is_some(), "the controller says what it runs");
        assert_eq!(established.host_system, Some(host_system.clone()));
        // The host's system is stored, cleaned, for the computer list to draw.
        let record = computers.get(&host_device).unwrap();
        assert_eq!(record.system(), Some(&host_system.clean()));
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Task rk11 step 12: the new viewer ignores unknown scope names - a host
    /// may grant a scope this viewer has never heard of, and the viewer reads
    /// the scopes it knows and drops the rest. An answer the viewer's parser
    /// cannot read at all (a field it does not know) says in plain words which
    /// computer needs the update, instead of failing silently.
    #[test]
    fn a_new_viewer_ignores_unknown_scopes_and_names_the_update() {
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();

        // A host that takes two connections: the first grants a scope the
        // viewer has never heard of, the second answers with a field the
        // viewer's parser does not know.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = thread::spawn(move || {
            for connection in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
                let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
                let key_bytes: [u8; 32] =
                    hex_decode(&hello.public_key).unwrap().try_into().unwrap();
                write_bounded(
                    &mut stream,
                    &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                    HELLO_MAX_BYTES,
                )
                .unwrap();
                let mut session = accept(
                    &host_identity,
                    &host_keys,
                    &SessionConfig::new(VerifyingKey::from_bytes(&key_bytes).unwrap()),
                    stream,
                )
                .unwrap();
                let mut buffer = Vec::new();
                session.recv(&mut buffer).unwrap();
                let mut message = vec![KIND_CONSENT];
                if connection == 0 {
                    let decision = ConsentResult::approved(&[
                        "view".to_string(),
                        "control".to_string(),
                        "clipboard".to_string(),
                        "brand-new-scope".to_string(),
                    ]);
                    message.extend_from_slice(&serde_json::to_vec(&decision).unwrap());
                } else {
                    let raw = serde_json::json!({"granted": ["view"], "bogus": 1});
                    message.extend_from_slice(&serde_json::to_vec(&raw).unwrap());
                }
                session.send(&message).unwrap();
            }
        });

        let dir = temp_dir("unknown-scope");
        let mut computers = Computers::open(&dir).unwrap();
        host_record(
            &mut computers,
            host_device,
            host_public,
            host_static,
            addr(&format!("127.0.0.1:{port}")),
        );
        let options = ClientOptions {
            name: "Road".into(),
            host: None,
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: false,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        let established = establish(
            &mut computers,
            &client_identity,
            &client_keys,
            options.clone(),
            &mut |_| {},
        )
        .unwrap();
        assert!(established.control, "the known control scope is read");
        assert!(established.clipboard, "the known clipboard scope is read");
        let error = match establish(
            &mut computers,
            &client_identity,
            &client_keys,
            options,
            &mut |_| {},
        ) {
            Ok(_) => panic!("the unreadable answer ended the session"),
            Err(error) => error,
        };
        assert_eq!(
            error.to_string(),
            "protocol error: the host's consent answer is in a form this viewer cannot read - update rhYdesk on this computer",
            "the unreadable answer names the computer to update"
        );
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Issue #39 step 2: when none of the remembered addresses answers within
    /// the 3 s race, a ticket carrying a mesh block joins the owner's mesh with
    /// the ticket's key and dials the host's mesh address; the session runs
    /// there, and the join callback is given the login server, the key and the
    /// host's alias.
    #[test]
    fn a_dead_lan_race_falls_to_the_mesh_with_the_tickets_key() {
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();
        let client_device = DeviceId::from_public_key(client_identity.public_key().as_bytes());

        // The host the mesh dial lands on: it answers the ticket and the request
        // inside the session, like the daemon's pump does.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_addr = listener.local_addr().unwrap();
        let host = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            assert_eq!(hello.v, HELLO_VERSION);
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_TICKET);
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            let decision = serde_json::to_vec(&ConsentResult::approved(&[
                "view".to_string(),
                "control".to_string(),
            ]))
            .unwrap();
            message.extend_from_slice(&decision);
            session.send(&message).unwrap();
        });

        let dir = temp_dir("mesh-race");
        let mut computers = Computers::open(&dir).unwrap();
        // The only remembered route is dead, so the race fails fast.
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers.add_route(&host_device, "127.0.0.1:1").unwrap();

        // The ticket carries the mesh block: the login server, the single-use
        // key and the host's tailnet address.
        let ticket = Ticket::issue(
            rhydesk_directory::TicketId::from_bytes([9u8; rhydesk_directory::TICKET_ID_LEN]),
            &client_identity,
            host_device,
            rhydesk_directory::ScopeFlags::from_flags([
                rhydesk_directory::ScopeFlag::View,
                rhydesk_directory::ScopeFlag::Control,
            ]),
            Some(client_device),
            1_000_000,
            Some(rhydesk_directory::MeshTicket {
                login_server: "https://owner.example:443".into(),
                auth_key: "nodekey-xyz".into(),
                host_addr: "100.64.0.7".parse().unwrap(),
            }),
        );

        // The join callback records what it was given and returns a dial fn
        // that lands on the fake host whatever mesh address it is asked for.
        let calls: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_c = Arc::clone(&calls);
        let mesh_join: MeshJoinCallback =
            Arc::new(move |login_server: &str, auth_key: &str, alias: &str| {
                // A first join takes its time: longer than any one candidate
                // may take, and still in time.
                std::thread::sleep(Duration::from_secs(4));
                calls_c.lock().unwrap().push((
                    login_server.to_string(),
                    auth_key.to_string(),
                    alias.to_string(),
                ));
                let dial_fn: Arc<dyn Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync> =
                    Arc::new(move |_addr: SocketAddr| {
                        Ok(Link::tcp(std::net::TcpStream::connect(host_addr)?))
                    });
                Ok(dial_fn)
            });

        let established = establish(
            &mut computers,
            &client_identity,
            &client_keys,
            ClientOptions {
                name: "Road".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: Some(ticket.signed_bytes().to_vec()),
                self_name: String::new(),
                mesh_join: Some(mesh_join),
                meeting: Vec::new(),
            },
            &mut |_| {},
        )
        .unwrap();

        // The session ran over the host's mesh address at the service port, and
        // the callback got the ticket's key and the host's alias.
        assert_eq!(
            established.route,
            SocketAddr::from((
                "100.64.0.7".parse::<std::net::Ipv4Addr>().unwrap(),
                crate::DEFAULT_PORT
            ))
        );
        assert_eq!(
            *calls.lock().unwrap(),
            vec![(
                "https://owner.example:443".to_string(),
                "nodekey-xyz".to_string(),
                "Road".to_string()
            )]
        );
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Issue #39 step 2: the 3 s give-up no longer ends the search when the
    /// ticket carries a mesh block. The join starts at 3 s on its own thread and
    /// the other candidates keep racing until their own limit, so a candidate
    /// that answers after the give-up still connects even though the mesh join
    /// was already started and failed.
    #[test]
    fn a_candidate_that_answers_after_five_seconds_still_connects() {
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();
        let client_device = DeviceId::from_public_key(client_identity.public_key().as_bytes());

        // The slow candidate: a relay that answers well past the 3 s give-up,
        // then runs the whole flow the daemon's pump does.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let slow_addr = listener.local_addr().unwrap();
        let slow = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_TICKET);
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            let decision = serde_json::to_vec(&ConsentResult::approved(&[
                "view".to_string(),
                "control".to_string(),
            ]))
            .unwrap();
            message.extend_from_slice(&decision);
            session.send(&message).unwrap();
        });

        let dir = temp_dir("slow-candidate");
        let mut computers = Computers::open(&dir).unwrap();
        // The only remembered route is dead, so the race finds nothing at 3 s.
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers.add_route(&host_device, "127.0.0.1:1").unwrap();

        let ticket = Ticket::issue(
            rhydesk_directory::TicketId::from_bytes([9u8; rhydesk_directory::TICKET_ID_LEN]),
            &client_identity,
            host_device,
            rhydesk_directory::ScopeFlags::from_flags([
                rhydesk_directory::ScopeFlag::View,
                rhydesk_directory::ScopeFlag::Control,
            ]),
            Some(client_device),
            1_000_000,
            Some(rhydesk_directory::MeshTicket {
                login_server: "https://owner.example:443".into(),
                auth_key: "nodekey-xyz".into(),
                host_addr: "100.64.0.7".parse().unwrap(),
            }),
        );

        // The mesh join runs at 3 s and fails: its address is dead, so the slow
        // candidate must still win the race.
        let mesh_join: MeshJoinCallback =
            Arc::new(move |_login_server: &str, _auth_key: &str, _alias: &str| {
                let dial_fn: Arc<dyn Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync> =
                    Arc::new(move |_addr: SocketAddr| {
                        Ok(Link::tcp(std::net::TcpStream::connect("127.0.0.1:2")?))
                    });
                Ok(dial_fn)
            });

        // The dial that makes the candidate slow: the relay takes 4.4 s to
        // answer, past the 3 s give-up and inside the candidate's own limit.
        let slow_addr_c = slow_addr;
        let dial: Arc<dyn Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync> =
            Arc::new(move |addr: SocketAddr| {
                if addr == slow_addr_c {
                    thread::sleep(Duration::from_millis(4400));
                }
                connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
            });

        let established = establish_with_dial(
            &mut computers,
            &client_identity,
            &client_keys,
            ClientOptions {
                name: "Road".into(),
                host: Some(slow_addr),
                port: Some(slow_addr.port()),
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: Some(ticket.signed_bytes().to_vec()),
                self_name: String::new(),
                mesh_join: Some(mesh_join),
                meeting: Vec::new(),
            },
            &mut |_| {},
            dial,
        )
        .unwrap();

        // The slow candidate's route is the one the session ran on.
        assert_eq!(established.route, slow_addr);
        slow.join().unwrap();
        cleanup(&dir);
    }

    #[test]
    fn a_denied_consent_fails_with_the_hosts_reason() {
        // The consent wait is reported even when the host refuses: the caller
        // sees the denial as an error, and the phases still end at
        // WaitingForApproval.
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_keys = StaticKeys::generate();
        let (host_addr, host) =
            fake_host(host_identity, host_keys, ConsentResult::denied("not today"));

        let dir = temp_dir("denied");
        let mut computers = Computers::open(&dir).unwrap();
        host_record(
            &mut computers,
            host_device,
            host_public,
            host_static,
            host_addr,
        );

        let mut phases = Vec::new();
        let error = match establish(
            &mut computers,
            &client_identity,
            &client_keys,
            ClientOptions {
                name: "Road".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: None,
                self_name: String::new(),
                mesh_join: None,
                meeting: Vec::new(),
            },
            &mut |phase| phases.push(phase),
        ) {
            Err(error) => error,
            Ok(_) => panic!("expected the host to deny the session"),
        };
        assert!(matches!(
            error,
            CoreError::Protocol(ref reason) if reason == "host denied: not today"
        ));
        assert_eq!(
            phases,
            vec![ConnectPhase::Connecting, ConnectPhase::WaitingForApproval]
        );
        host.join().unwrap();
        cleanup(&dir);
    }
}
