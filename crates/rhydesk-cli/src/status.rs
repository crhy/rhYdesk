//! Peer status from real authenticated probes (design section 04, "What the
//! status means").
//!
//! "Online requires an authenticated response within 45 seconds." The probe is
//! the first half of a session: connect, the bounded plaintext hello, the
//! Noise XK handshake pinning exactly the stored identity and static keys —
//! then a clean close, never a session request, because reachability is not
//! access. Only that authenticated response makes a peer Online. A timeout,
//! a refusal or a malformed answer is Unreachable ("No direct route from
//! here."); a key mismatch is Identity changed. Offline stays reserved for an
//! authenticated graceful shutdown, which a probe never produces: silence is
//! never Offline, and no power state is ever inferred from it.

use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use rhydesk_daemon::hub::DEFAULT_PORT;
use rhydesk_daemon::protocol::{
    read_bounded, write_bounded, Hello, HelloAck, HELLO_MAX_BYTES, HELLO_VERSION,
};
use rhydesk_directory::{Computers, PeerRecord};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_status::{Clock, Event, Path as RoutePath, PeerStatus, Status, SystemClock};
use rhydesk_transport::{connect, SessionConfig, StaticKeys, TransportError};
use zeroize::Zeroize;

use crate::connect::select_peer;
use crate::hex_encode;
use crate::routes::{
    connect_bounded, manual_route_candidates, RouteResolver, CONNECT_TIMEOUT_SECS,
};
use crate::{load_identity, CliError};

/// How long the probe waits for the hello answer and the handshake. Design 04
/// allows 45 seconds for an authenticated response; the probe stays far inside
/// that window so one dead candidate cannot hold the status run.
const PROBE_READ_TIMEOUT_SECS: u64 = 10;

/// What one authenticated probe found on one candidate route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The Noise handshake with the pinned keys completed: the peer answered
    /// with a valid authentication on this route.
    Authenticated,
    /// The peer answered with an identity that does not match the pinned key.
    IdentityChanged,
    /// No authenticated answer in time: refused, timed out or malformed.
    Unreachable,
}

/// Probe one candidate route: the bounded plaintext hello, then the Noise XK
/// handshake pinning exactly the stored identity and static keys, then a clean
/// close. Never a session request.
pub fn probe_route(
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    pinned_key: &VerifyingKey,
    pinned_static: &[u8; 32],
    read_timeout: Duration,
) -> ProbeOutcome {
    let mut stream = match connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS)) {
        Ok(stream) => stream,
        Err(_) => return ProbeOutcome::Unreachable,
    };
    if stream.set_read_timeout(Some(read_timeout)).is_err() {
        return ProbeOutcome::Unreachable;
    }

    // The bounded plaintext hello, exactly what the daemon expects, marked as an
    // online check (task qr4c step 1): the host answers it without recording an
    // attempt or raising the red warning, and only when this key has a live grant.
    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        ticket: false,
        name: None,
        mesh_only: false,
        mux: false,
        probe: true,
    };
    let hello_bytes = match serde_json::to_vec(&hello) {
        Ok(bytes) => bytes,
        Err(_) => return ProbeOutcome::Unreachable,
    };
    if write_bounded(&mut stream, &hello_bytes, HELLO_MAX_BYTES).is_err() {
        return ProbeOutcome::Unreachable;
    }
    let ack_bytes = match read_bounded(&mut stream, HELLO_MAX_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return ProbeOutcome::Unreachable,
    };
    let ack: HelloAck = match serde_json::from_slice(&ack_bytes) {
        Ok(ack) => ack,
        Err(_) => return ProbeOutcome::Unreachable,
    };
    if !ack.is_ok() {
        // The peer refused before the handshake (no grant, busy, ...): an
        // explicit refusal is not an authentication, so it is never Online.
        return ProbeOutcome::Unreachable;
    }

    // The handshake pinning exactly the stored keys; a different host fails.
    let config = SessionConfig::new(*pinned_key).with_remote_static_key(pinned_static);
    match connect(identity, keys, &config, stream) {
        Ok(mut session) => {
            // A clean close: the probe proved reachability and nothing more.
            let _ = session.close();
            ProbeOutcome::Authenticated
        }
        Err(TransportError::IdentityMismatch) => ProbeOutcome::IdentityChanged,
        Err(_) => ProbeOutcome::Unreachable,
    }
}

/// The status event one probe outcome drives (design section 04).
fn probe_event(outcome: ProbeOutcome, path: RoutePath) -> Event {
    match outcome {
        ProbeOutcome::Authenticated => Event::AuthenticatedResponse { path },
        ProbeOutcome::IdentityChanged => Event::KeyMismatch,
        ProbeOutcome::Unreachable => Event::ProbeTimeout,
    }
}

/// The route words for an address (design 04: "Display Local network, Direct
/// or Mesh direct"): loopback and private ranges are the local network,
/// anything else is a direct route. Mesh direct needs the coordinator and is
/// never claimed here.
fn classify_path(addr: IpAddr) -> RoutePath {
    let local = match addr {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    };
    if local {
        RoutePath::LocalNetwork
    } else {
        RoutePath::Direct
    }
}

/// What `status` was asked to do.
pub struct StatusOptions {
    /// One computer's alias or device ID; `None` probes every paired computer.
    pub name: Option<String>,
    /// Host address override for the probe.
    pub host: Option<SocketAddr>,
    /// Daemon port override; otherwise the daemon's default.
    pub port: Option<u16>,
}

/// Run `rhydesk status`: probe every paired computer (or one) with the
/// authenticated probe and print the status word per design section 04.
pub fn run_status(
    data_dir: &Path,
    options: &StatusOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();

    let computers = Computers::open(data_dir)?;
    let records: Vec<PeerRecord> = match &options.name {
        Some(name) => vec![select_peer(&computers, name)?],
        None => computers.list(),
    };

    for record in &records {
        let status = probe_record(&identity, &keys, record, options);
        writeln!(
            out,
            "{}",
            format_status(&computers.display_name(record), &status)
        )?;
    }
    out.flush()?;
    Ok(())
}

/// The status of one peer: probe its candidate routes in resolver order and
/// drive the status model with the probe outcomes. The first authenticated
/// answer ends the run; a key mismatch is sticky.
fn probe_record(
    identity: &Identity,
    keys: &StaticKeys,
    record: &PeerRecord,
    options: &StatusOptions,
) -> Status {
    if record.is_identity_changed() {
        return Status::IdentityChanged;
    }
    // The record's last authenticated contact, carried into every status this
    // probe can return (design 04: "Show last contact"). The record stores
    // Unix seconds while the clock measures elapsed time; the value is only
    // ever carried, never subtracted, so the domains never mix.
    let last_contact = record.last_authenticated().map(Duration::from_secs);
    let pinned_key = match VerifyingKey::from_bytes(record.public_key()) {
        Ok(key) => key,
        Err(_) => return Status::Unreachable { last_contact },
    };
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
        // No route from here: exactly what Unreachable explains.
        return Status::Unreachable { last_contact };
    }

    let clock = SystemClock::new();
    let mut peer = PeerStatus::with_last_authenticated(last_contact);
    for addr in &candidates {
        let outcome = probe_route(
            *addr,
            identity,
            keys,
            &pinned_key,
            record.static_key(),
            Duration::from_secs(PROBE_READ_TIMEOUT_SECS),
        );
        peer.apply(probe_event(outcome, classify_path(addr.ip())), clock.now());
        let status = peer.status();
        if status.is_online() || status == Status::IdentityChanged {
            break;
        }
    }
    peer.effective_status(clock.now())
}

/// One line of the list: the display name, the status word, the route words
/// for Online and the Unreachable hint.
fn format_status(display: &str, status: &Status) -> String {
    match status {
        Status::Online { path } => format!("{display}: Online, {path}"),
        other => match other.hint() {
            Some(hint) => format!("{display}: {other}. {hint}"),
            None => format!("{display}: {other}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// A fake daemon: one listener that speaks the hello protocol and then the
    /// Noise handshake, exactly as the real daemon does, minus the session.
    /// Returns the handshake result so a test can assert both ends agree.
    fn fake_daemon(
        listener: TcpListener,
        host_identity: Identity,
        host_keys: StaticKeys,
    ) -> thread::JoinHandle<Result<(), String>> {
        thread::spawn(move || {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) => return Err(error.to_string()),
            };
            let hello_bytes = match read_bounded(&mut stream, HELLO_MAX_BYTES) {
                Ok(bytes) => bytes,
                Err(error) => return Err(error.to_string()),
            };
            let hello: Hello = match serde_json::from_slice(&hello_bytes) {
                Ok(hello) => hello,
                Err(error) => return Err(error.to_string()),
            };
            if hello.v != HELLO_VERSION {
                return Err("unsupported hello version".into());
            }
            let key_bytes: [u8; 32] = match hex_decode_exact(&hello.public_key) {
                Some(bytes) => bytes,
                None => return Err("malformed public key".into()),
            };
            let client_key = match VerifyingKey::from_bytes(&key_bytes) {
                Ok(key) => key,
                Err(_) => return Err("malformed public key".into()),
            };
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .map_err(|error| error.to_string())?;
            match rhydesk_transport::accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(client_key),
                stream,
            ) {
                Ok(_) => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        })
    }

    fn hex_decode_exact(text: &str) -> Option<[u8; 32]> {
        let bytes = crate::hex_decode(text)?;
        if bytes.len() != 32 {
            return None;
        }
        bytes.try_into().ok()
    }

    fn probe_setup() -> (Identity, StaticKeys) {
        (Identity::generate(), StaticKeys::generate())
    }

    #[test]
    fn an_authenticated_probe_makes_the_peer_online_on_its_route() {
        // "Online requires an authenticated response": the probe completes the
        // handshake with the pinned keys, closes without a session request,
        // and the status model turns that into Online.
        let (client_identity, client_keys) = probe_setup();
        let (host_identity, host_keys) = probe_setup();
        let host_public = host_identity.public_key();
        let host_static = *host_keys.public();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let daemon = fake_daemon(listener, host_identity, host_keys);

        let outcome = probe_route(
            addr,
            &client_identity,
            &client_keys,
            &host_public,
            &host_static,
            Duration::from_secs(10),
        );
        assert_eq!(outcome, ProbeOutcome::Authenticated);

        let mut peer = PeerStatus::new();
        peer.apply(
            probe_event(outcome, classify_path(addr.ip())),
            Duration::from_secs(1),
        );
        assert_eq!(
            peer.status(),
            Status::Online {
                path: RoutePath::LocalNetwork
            }
        );
        // The handshake completed on both ends and the probe closed cleanly:
        // the daemon end saw a close, never a session request.
        assert!(daemon.join().unwrap().is_ok());
    }

    #[test]
    fn a_probe_against_a_different_identity_is_identity_changed() {
        // The peer answers with an identity that does not match the pinned
        // key: Identity changed, never Online.
        let (client_identity, client_keys) = probe_setup();
        let (host_identity, host_keys) = probe_setup();
        let (impostor_identity, _) = probe_setup();
        let host_public = host_identity.public_key();
        let host_static = *host_keys.public();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The fake daemon answers with the impostor identity over the same
        // static keys; the probe pinned the real host identity.
        let daemon = fake_daemon(listener, impostor_identity, host_keys);

        let outcome = probe_route(
            addr,
            &client_identity,
            &client_keys,
            &host_public,
            &host_static,
            Duration::from_secs(10),
        );
        assert_eq!(outcome, ProbeOutcome::IdentityChanged);

        let mut peer = PeerStatus::new();
        peer.apply(
            probe_event(outcome, RoutePath::Direct),
            Duration::from_secs(1),
        );
        assert_eq!(peer.status(), Status::IdentityChanged);
        let _ = daemon.join();
    }

    #[test]
    fn a_peer_that_never_answers_is_unreachable_never_offline() {
        // "Never infer power state from silence": a peer that takes the hello
        // and closes without answering is Unreachable, never Offline.
        let (client_identity, client_keys) = probe_setup();
        let (host_identity, host_keys) = probe_setup();
        let host_public = host_identity.public_key();
        let host_static = *host_keys.public();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The silent peer: take the hello, then close without answering.
        let holder = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_bounded(&mut stream, HELLO_MAX_BYTES);
        });

        let outcome = probe_route(
            addr,
            &client_identity,
            &client_keys,
            &host_public,
            &host_static,
            Duration::from_secs(10),
        );
        assert_eq!(outcome, ProbeOutcome::Unreachable);

        let mut peer = PeerStatus::new();
        peer.apply(Event::ProbeTimeout, Duration::from_secs(1));
        assert_eq!(peer.status(), Status::Unreachable { last_contact: None });
        assert_ne!(peer.status(), Status::Offline { last_contact: None });
        let _ = holder.join();
    }

    #[test]
    fn a_refused_hello_is_unreachable_not_online() {
        // The daemon refuses before the handshake (no grant, busy): an
        // explicit refusal is not an authentication.
        let (client_identity, client_keys) = probe_setup();
        let (host_identity, host_keys) = probe_setup();
        let host_public = host_identity.public_key();
        let host_static = *host_keys.public();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let refuser = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_bounded(&mut stream, HELLO_MAX_BYTES);
            let _ = write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::refused("no access grant")).unwrap(),
                HELLO_MAX_BYTES,
            );
        });

        let outcome = probe_route(
            addr,
            &client_identity,
            &client_keys,
            &host_public,
            &host_static,
            Duration::from_secs(10),
        );
        assert_eq!(outcome, ProbeOutcome::Unreachable);
        let _ = refuser.join();
    }

    #[test]
    fn classify_path_words_the_route_as_the_design_displays_it() {
        // "Display Local network, Direct or Mesh direct."
        assert_eq!(
            classify_path(IpAddr::from([10, 0, 0, 5])),
            RoutePath::LocalNetwork
        );
        assert_eq!(
            classify_path(IpAddr::from([192, 168, 1, 5])),
            RoutePath::LocalNetwork
        );
        assert_eq!(classify_path(IpAddr::from([8, 8, 8, 8])), RoutePath::Direct);
        assert_eq!(
            classify_path(IpAddr::from([0xfd00, 0, 0, 0, 0, 0, 0, 1])),
            RoutePath::LocalNetwork
        );
        assert_eq!(
            classify_path(IpAddr::from([0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888])),
            RoutePath::Direct
        );
    }

    #[test]
    fn format_status_shows_the_word_the_route_and_the_hint() {
        assert_eq!(
            format_status(
                "Studio",
                &Status::Online {
                    path: RoutePath::Direct
                }
            ),
            "Studio: Online, Direct"
        );
        assert_eq!(
            format_status("Road", &Status::Unreachable { last_contact: None }),
            "Road: Unreachable. No direct route from here."
        );
        assert_eq!(
            format_status("Road", &Status::IdentityChanged),
            "Road: Identity changed"
        );
    }
}
