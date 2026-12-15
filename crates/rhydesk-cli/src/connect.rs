//! Client side of a live session: `rhydesk connect <name>` (task rd12; the real
//! window viewer landed in task rd22; the route resolver landed in task rd24).
//!
//! Resolves the peer from the outgoing computer list (refusing a record whose
//! identity changed), then races the candidate routes the shared
//! [`crate::routes::RouteResolver`] builds — the remembered last working route
//! first, then the manual `--host` endpoint — introducing itself on each with
//! the bounded plaintext hello the daemon expects and handshaking over Noise XK
//! pinning the stored host static key (task rd20). The first candidate that
//! authenticates wins and is remembered as the last working route; the session
//! then requests the scopes and waits for the host's consent decision. Once
//! approved it prefers the window viewer, which decodes and shows the host's
//! frames and forwards keyboard and mouse input; when no X display answers it
//! falls back to the terminal viewer, which reports frame statistics and
//! forwards typed text so a headless client still works.

use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rhydesk_core::CoreError;
use rhydesk_daemon::consent::CONSENT_TIMEOUT_SECS;
use rhydesk_daemon::hub::DEFAULT_PORT;
use rhydesk_daemon::protocol::{
    message_kind, read_bounded, write_bounded, ConsentResult, EndpointList, Frame, Hello, HelloAck,
    InputEvent, SessionRequest, ENDPOINTS_MAX_BYTES, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT,
    KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT, KIND_REQUEST,
};
use rhydesk_directory::{Computers, PeerRecord};
use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys, TransportError};
use zeroize::Zeroize;

use crate::routes::{
    connect_bounded, interface_addresses, manual_route_candidates, RouteResolver,
    CONNECT_TIMEOUT_SECS,
};
use crate::viewer;
use crate::{hex_encode, load_identity, CliError};

/// How long one stream wait blocks before the loop checks for input or a close.
/// The same budget the daemon gives one stream wait, so a stalled peer is
/// dropped rather than held.
const POLL: Duration = Duration::from_millis(500);

/// Grace past the host's consent window before giving up on a decision.
const CONSENT_GRACE_SECS: u64 = 5;

/// What `connect` was asked to do.
pub struct ConnectOptions {
    /// The peer's alias or device ID.
    pub name: String,
    /// Host address override; otherwise the peer's remembered routes.
    pub host: Option<SocketAddr>,
    /// Daemon port override; otherwise the daemon's default.
    pub port: Option<u16>,
    /// When set, the window viewer writes every decoded frame to this path as
    /// a PPM image; the file always holds the newest complete frame.
    pub save_frame: Option<PathBuf>,
}

/// Run `rhydesk connect`: resolve the peer, race its routes, handshake, request,
/// and pump.
pub fn run_connect(
    data_dir: &Path,
    options: &ConnectOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let mut computers = Computers::open(data_dir)?;
    let record = select_peer(&computers, &options.name)?;
    if record.is_identity_changed() {
        return Err(CliError::Argument(format!(
            "{} has a changed identity and is blocked until it is explicitly replaced",
            record.device_id()
        )));
    }
    let pinned_key = VerifyingKey::from_bytes(record.public_key())
        .map_err(|_| CliError::Protocol("stored public key is invalid".into()))?;

    // Race the candidate routes: the remembered last working route first, then
    // the manual endpoint. The first candidate that authenticates wins, and its
    // address is remembered so the next connect tries it first (design 04).
    let candidates = connect_candidates(&record, options)?;
    let mut established = None;
    let mut last_error = None;
    for addr in &candidates {
        match handshake_candidate(*addr, &identity, &keys, &pinned_key, record.static_key()) {
            Ok((session, viewer_stream)) => {
                established = Some((session, viewer_stream, *addr));
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    let (mut session, viewer_stream, addr) = established.ok_or_else(|| {
        last_error.unwrap_or_else(|| {
            CliError::Argument(format!("no route for {}: pair it first", record.alias()))
        })
    })?;
    computers.add_route(&record.device_id(), &addr.to_string())?;
    computers.note_authenticated(&record.device_id())?;

    // Request view and control inside the session.
    let scope = vec!["view".to_string(), "control".to_string()];
    let mut request = vec![KIND_REQUEST];
    request.extend_from_slice(&serde_json::to_vec(&SessionRequest::new(&scope))?);
    session.send(&request)?;

    // The host's consent decision; the host may prompt a human for up to
    // CONSENT_TIMEOUT_SECS, so wait past one stream poll rather than giving up.
    // The host may first offer its endpoint hints (design 04): a bounded list
    // of its reachable addresses, re-learned only inside this verified session.
    let mut buffer = Vec::new();
    let mut hints: Vec<SocketAddr> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(CONSENT_TIMEOUT_SECS + CONSENT_GRACE_SECS);
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => {
                let kind = message_kind(&buffer).map_err(session_error)?;
                if kind == KIND_ENDPOINTS {
                    collect_endpoint_hints(&buffer, &mut hints)?;
                    continue;
                }
                break;
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(CliError::Protocol(
                        "no consent decision from the host".into(),
                    ));
                }
            }
            Err(TransportError::Closed) => {
                return Err(CliError::Protocol("host closed before consenting".into()));
            }
            Err(error) => return Err(error.into()),
        }
    }

    // design 04: an address change is re-learned on the next authenticated
    // contact — the host's hints become remembered routes for the next connect,
    // newest first, after the route this session dialled.
    remember_hints(
        &mut computers,
        &record.device_id(),
        &hints,
        &interface_addresses(),
    )?;

    if message_kind(&buffer).map_err(session_error)? != KIND_CONSENT {
        return Err(CliError::Protocol("expected a consent result".into()));
    }
    let result: ConsentResult = serde_json::from_slice(&buffer[1..])
        .map_err(|_| CliError::Protocol("malformed consent result".into()))?;
    if !result.is_approved() {
        let reason = result.reason.unwrap_or_else(|| "denied".to_string());
        return Err(CliError::Protocol(format!("host denied: {reason}")));
    }

    writeln!(
        out,
        "connected to {} ({}), scope: {}, route: {}",
        record.alias(),
        record.device_id(),
        result.granted.join(", "),
        addr
    )?;

    // Prefer the window viewer; fall back to the terminal viewer when no X
    // display answers so a headless client still works.
    let control = result.granted.iter().any(|scope| scope == "control");
    let frames = if let Ok(mut window) = viewer::Window::open(None) {
        window.pump(
            &mut session,
            viewer_stream.as_raw_fd(),
            control,
            options.save_frame.as_deref(),
        )?
    } else {
        if options.save_frame.is_some() {
            writeln!(
                out,
                "--save-frame needs the window viewer; no frames were saved"
            )?;
        }
        writeln!(
            out,
            "no X display for the window viewer; using the terminal viewer"
        )?;
        writeln!(
            out,
            "type text and press Enter to send it; the session ends when the host stops or you press Ctrl-D"
        )?;
        out.flush()?;
        terminal_viewer(&mut session, out)?
    };

    writeln!(out, "session ended: {frames} frames received")?;
    out.flush()?;
    let _ = session.close();
    Ok(())
}

/// The headless fallback viewer: forward stdin lines as text input and print
/// frame statistics until the session ends. Returns how many frames arrived.
fn terminal_viewer(
    session: &mut Session<TcpStream>,
    out: &mut impl Write,
) -> Result<u64, CliError> {
    // A reader thread turns stdin lines into input events without blocking the
    // frame loop; the loop forwards them and prints frame statistics.
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let lock = stdin.lock();
        let mut lines = lock.lines();
        while let Some(Ok(line)) = lines.next() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut frames = 0u64;
    loop {
        while let Ok(line) = rx.try_recv() {
            if line.is_empty() {
                continue;
            }
            let mut message = vec![KIND_INPUT];
            message.extend_from_slice(&serde_json::to_vec(&InputEvent::Text { text: line })?);
            session.send(&message)?;
        }

        let mut message = Vec::new();
        match session.recv(&mut message) {
            Ok(()) => {
                let kind = message_kind(&message).map_err(session_error)?;
                if kind == KIND_FRAME {
                    let frame = Frame::decode(&message).map_err(session_error)?;
                    frames += 1;
                    writeln!(
                        out,
                        "frame {} ({}x{}, {} bytes)",
                        frame.seq,
                        frame.width,
                        frame.height,
                        frame.bytes.len()
                    )?;
                    out.flush()?;
                }
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(TransportError::Closed) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(frames)
}

/// The peer record for `name`: a device ID, else a unique alias match. Shared
/// with the status probe so both resolve a name the same way.
pub(crate) fn select_peer(computers: &Computers, name: &str) -> Result<PeerRecord, CliError> {
    if let Ok(device_id) = name.parse::<DeviceId>() {
        return computers
            .get(&device_id)
            .cloned()
            .ok_or_else(|| CliError::Argument(format!("no computer {device_id}: pair it first")));
    }
    let needle = name.trim().to_lowercase();
    let matches: Vec<PeerRecord> = computers
        .list()
        .into_iter()
        .filter(|record| record.alias().to_lowercase() == needle)
        .collect();
    match matches.len() {
        0 => Err(CliError::Argument(format!(
            "no computer named {name}: pair it first (rhydesk list)"
        ))),
        1 => Ok(matches.into_iter().next().expect("one match")),
        _ => Err(CliError::Argument(format!(
            "several computers match {name}; use the device id"
        ))),
    }
}

/// Collect the host's endpoint hints from one KIND_ENDPOINTS message (design
/// 04): every entry a concrete dialable address; malformed entries are
/// skipped, and an over-long message is a protocol error (AGENTS.md: bounded
/// parse of untrusted input). Wildcards are never hints.
fn collect_endpoint_hints(buffer: &[u8], hints: &mut Vec<SocketAddr>) -> Result<(), CliError> {
    if buffer.len() > ENDPOINTS_MAX_BYTES {
        return Err(CliError::Protocol("endpoint hints are too long".into()));
    }
    let list: EndpointList = serde_json::from_slice(&buffer[1..])
        .map_err(|_| CliError::Protocol("malformed endpoint hints".into()))?;
    for endpoint in &list.endpoints {
        if let Ok(addr) = endpoint.parse::<SocketAddr>() {
            if !addr.ip().is_unspecified() && !hints.contains(&addr) {
                hints.push(addr);
            }
        }
    }
    Ok(())
}

/// The candidate routes `connect` races, in resolver order: the remembered last
/// working routes (tried first, exactly as stored), then the same IPs and the
/// manual `--host` endpoint at the service port. Empty — no route and no host —
/// is an argument error naming both ways.
fn connect_candidates(
    record: &PeerRecord,
    options: &ConnectOptions,
) -> Result<Vec<SocketAddr>, CliError> {
    let port = options
        .port
        .or_else(|| options.host.map(|host| host.port()))
        .unwrap_or(DEFAULT_PORT);
    let mut resolver = RouteResolver::new();
    resolver.remember(record.routes());
    if let Some(host) = options.host {
        resolver.manual(host);
    }
    // The peer's manual routes (task rd17): user-supplied reachable addresses,
    // resolved here — a DNS name with a bounded DNS wait (design 04).
    resolver.user_routes(&manual_route_candidates(record));
    let candidates = resolver.service_candidates(port);
    if candidates.is_empty() {
        return Err(CliError::Argument(format!(
            "no route for {}: pair it first or pass --host",
            record.alias()
        )));
    }
    Ok(candidates)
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
) -> Result<(), CliError> {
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
/// static key (task rd20). Returns the session plus a duplicate of the stream
/// for the viewer's poll loop. Any failure here means this candidate lost the
/// race; the caller moves to the next candidate.
fn handshake_candidate(
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    pinned_key: &VerifyingKey,
    pinned_static: &[u8; 32],
) -> Result<(Session<TcpStream>, TcpStream), CliError> {
    let mut stream = connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))?;
    stream.set_read_timeout(Some(POLL))?;
    // A duplicate of the stream for the viewer's poll loop. The session keeps
    // the original; the duplicate's descriptor is only polled, never read.
    let viewer_stream = stream.try_clone()?;

    // The bounded plaintext hello: claim this machine's identity key.
    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
    };
    write_bounded(&mut stream, &serde_json::to_vec(&hello)?, HELLO_MAX_BYTES)
        .map_err(session_error)?;
    let ack_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).map_err(session_error)?;
    let ack: HelloAck = serde_json::from_slice(&ack_bytes)
        .map_err(|_| CliError::Protocol("malformed hello ack".into()))?;
    if !ack.is_ok() {
        let reason = ack.reason.unwrap_or_else(|| "refused".to_string());
        return Err(CliError::Protocol(format!("host refused: {reason}")));
    }

    // Handshake over Noise XK, pinning exactly the stored host static key:
    // the handshake authenticates that exact host and a different one fails.
    let config = SessionConfig::new(*pinned_key).with_remote_static_key(pinned_static);
    let session = connect(identity, keys, &config, stream)?;
    Ok((session, viewer_stream))
}

/// Map a core protocol error into a CLI error.
pub(crate) fn session_error(error: CoreError) -> CliError {
    match error {
        CoreError::Io(io) => CliError::Io(io),
        other => CliError::Protocol(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_directory::Platform;
    use std::fs;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rhydesk-cli-connect-{name}-{}", std::process::id()));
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
            Err(CliError::Argument(_))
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
        let options = ConnectOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: None,
            save_frame: None,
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
        let options = ConnectOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: Some(3000),
            save_frame: None,
        };
        let candidates = connect_candidates(&record, &options).unwrap();
        assert!(candidates.contains(&addr("10.0.0.5:3000")));
        assert!(candidates.contains(&addr("10.9.0.1:3000")));

        // No host: the remembered route is tried first, then at the daemon port.
        let options = ConnectOptions {
            name: "Road".into(),
            host: None,
            port: None,
            save_frame: None,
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

        let options = ConnectOptions {
            name: "Road".into(),
            host: None,
            port: None,
            save_frame: None,
        };
        assert_eq!(
            connect_candidates(&record, &options).unwrap(),
            vec![addr("10.0.0.5:21001"), addr("10.5.0.1:21001")]
        );

        // With --host the endpoint races before the manual routes.
        let options = ConnectOptions {
            name: "Road".into(),
            host: Some(addr("10.9.0.1:22000")),
            port: None,
            save_frame: None,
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
        let options = ConnectOptions {
            name: "Road".into(),
            host: None,
            port: None,
            save_frame: None,
        };
        assert!(matches!(
            connect_candidates(&record, &options),
            Err(CliError::Argument(_))
        ));
    }
}
