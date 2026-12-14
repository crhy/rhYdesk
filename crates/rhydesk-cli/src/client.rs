//! Client side of pairing: `rhydesk add` redeems an invitation over the real
//! transport, and `rhydesk receipt` re-fetches a lost grant receipt. `add`
//! also imports a wallet bundle (task rd25): a signed card list that lands in
//! the outgoing list as Pending desktops, with its endpoint hints remembered
//! as route candidates.
//!
//! A Quick QR carries the signed invitation directly; a protected QR carries
//! the encrypted envelope that the twelve words unlock. Both yield the same
//! signed invitation, so the client always learns the host's static X25519
//! key and pins it BEFORE connecting: the Noise XK handshake authenticates
//! that exact host and a different host fails. The invitation secret never
//! rides in the clear preface — inside the encrypted session the client seals
//! a possession proof over the handshake hash. After approval the client
//! saves the host with the static key the handshake proved it holds.
//!
//! `add` races the candidate routes the shared [`crate::routes::RouteResolver`]
//! builds — the manual `--host` endpoint, the QR's concrete interface hints,
//! and LAN discovery when `--discover` is set — in resolver order. Every QR
//! hint is this host's own interface, so the host's refusal is its decision;
//! a candidate that never answers is not a route from here and the race moves
//! to the next one. The route that paired is remembered.
//!
//! Receipt recovery needs no invitation: the client pins the host key it
//! already stores and proves its own identity inside the session, so an
//! approved device re-fetches its grant scope.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use rhydesk_directory::{validate_name, Computers, ComputersError, PeerRecord, Platform};
use rhydesk_discovery::{MdnsWire, SystemClock};
use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
use rhydesk_invite::{
    decode_qr, open_envelope_qr, parse_signed, parse_words, seal_proof, Invitation,
    ENVELOPE_QR_PREFIX,
};
use rhydesk_transport::{connect, SessionConfig, StaticKeys, TransportError};
use rhydesk_wallet::{import_qr_text, BUNDLE_QR_PREFIX};
use zeroize::Zeroize;

use crate::discovery::{discovered_host, DISCOVER_TIMEOUT};
use crate::messages::{SessionMessage, SessionOutcome};
use crate::preface::{
    read_preface, write_preface, ClientPreface, HostError, HostPreface, PREFACE_VERSION,
};
use crate::routes::{connect_bounded, RouteResolver, CONNECT_TIMEOUT_SECS};
use crate::{hex_encode, load_identity, CliError};

/// How long the handshake and the host's answer may take, in seconds.
const ADD_TIMEOUT_SECS: u64 = 60;

/// What `add` was asked to do.
pub struct AddOptions {
    /// QR text: a Quick invitation, or a protected envelope.
    pub qr: Option<String>,
    /// The twelve invitation words, required for a protected envelope.
    pub words: Option<String>,
    /// Host address; optional for a QR with hints.
    pub host: Option<SocketAddr>,
    /// Look the host up on the LAN by its rotating invitation identifier.
    pub discover: bool,
    /// This machine's display name sent to the host.
    pub name: String,
}

/// What `receipt` was asked to do.
pub struct ReceiptOptions {
    /// The host device ID whose grant receipt to re-fetch.
    pub host_device_id: DeviceId,
    /// Host address; defaults to the stored first route.
    pub host: Option<SocketAddr>,
}

/// Run `rhydesk add`: connect pinning the invitation's host key, handshake,
/// show the phrase, prove the invitation secret inside the session and save
/// the host once it approves.
pub fn run_add(
    data_dir: &Path,
    options: &AddOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    // A wallet bundle (task rd25) is a signed card list, not a pairing
    // invitation: it needs no endpoint and no words, and importing it only
    // adds the desktops to the outgoing list as Pending, with the bundle's
    // endpoint hints remembered as route candidates.
    if let Some(qr) = options.qr.as_deref() {
        if qr.starts_with(BUNDLE_QR_PREFIX) {
            return import_wallet_bundle(qr, options, data_dir, out);
        }
    }

    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();

    // Resolve the invitation. A Quick QR carries the signed invitation; a
    // protected QR carries the encrypted envelope that the words unlock. Both
    // yield the same signed invitation, so the client always knows the host
    // static key before connecting. Words belong to a protected envelope
    // only; a Quick QR needs no words and a protected one needs them.
    let invitation = match (&options.qr, &options.words) {
        (None, _) => {
            return Err(CliError::Argument("pass the invitation QR text".into()));
        }
        (Some(qr_text), words) => {
            if qr_text.starts_with(ENVELOPE_QR_PREFIX) {
                let words_text = words.as_deref().ok_or_else(|| {
                    CliError::Argument("a protected invitation needs --words".into())
                })?;
                let envelope_words = parse_words(words_text)?;
                let signed = open_envelope_qr(qr_text, &envelope_words)?;
                parse_signed(&signed)?
            } else {
                if words.is_some() {
                    return Err(CliError::Argument(
                        "--words belongs to a protected invitation QR".into(),
                    ));
                }
                decode_qr(qr_text)?
            }
        }
    };

    // Race the candidate routes in resolver order: the manual --host endpoint,
    // the QR's concrete interface hints, then LAN discovery when --discover is
    // set. Pairing dials each candidate at the address it carries (the share
    // port), so the resolver keeps every hint's port.
    let candidates = add_candidates(options, &invitation)?;
    let mut last_error = None;
    for addr in &candidates {
        match attempt_pairing(*addr, &identity, &keys, &invitation, &options.name, out)? {
            PairAttempt::Paired(pairing) => {
                // Save the host in the outgoing list, pinning the static key
                // the handshake proved the host holds, and remember the route
                // that paired it.
                let alias = save_host(data_dir, &invitation, &pairing)?;
                writeln!(out, "paired with {alias} ({})", pairing.device_id)?;
                writeln!(out, "scope: {}", pairing.scope.join(", "))?;
                out.flush()?;
                return Ok(());
            }
            PairAttempt::Decided(error) => return Err(error),
            PairAttempt::Failed(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        CliError::Argument("no endpoint: pass --host ip:port or --discover".into())
    }))
}

/// Import a wallet bundle QR (task rd25): the signed card list lands in the
/// outgoing list as Pending desktops with the bundle's endpoint hints as
/// route candidates. No endpoint is dialed and no identity is needed - the
/// bundle is verified by the phone's signature alone.
fn import_wallet_bundle(
    qr: &str,
    options: &AddOptions,
    data_dir: &Path,
    out: &mut impl Write,
) -> Result<(), CliError> {
    if options.words.is_some() {
        return Err(CliError::Argument(
            "--words belongs to a protected invitation QR, not a wallet bundle".into(),
        ));
    }
    if options.host.is_some() || options.discover {
        return Err(CliError::Argument(
            "a wallet bundle carries its own endpoint hints; it needs no --host or --discover"
                .into(),
        ));
    }
    let mut computers = Computers::open(data_dir)?;
    let summary = import_qr_text(qr, &mut computers, &rhydesk_directory::SystemClock)?;
    writeln!(
        out,
        "wallet bundle imported: {} added, {} already present",
        summary.added(),
        summary.already_present()
    )?;
    for device in summary.identity_changed() {
        writeln!(out, "identity changed: {device} (not overwritten)")?;
    }
    out.flush()?;
    Ok(())
}

/// Run `rhydesk receipt`: re-fetch the grant receipt for an already-approved
/// device. The client pins the host key it already stores and proves its own
/// identity inside the session, so no new invitation is needed.
pub fn run_receipt(
    data_dir: &Path,
    options: &ReceiptOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();

    let computers = Computers::open(data_dir)?;
    let record = computers.get(&options.host_device_id).ok_or_else(|| {
        CliError::Argument(format!("unknown host device: {}", options.host_device_id))
    })?;
    if record.is_identity_changed() {
        return Err(CliError::Argument(format!(
            "host {} is identity-changed; re-pair it first",
            options.host_device_id
        )));
    }
    let addr = match options.host {
        Some(addr) => addr,
        None => {
            let route = record.routes().first().ok_or_else(|| {
                CliError::Argument("the host has no stored route; pass --host ip:port".into())
            })?;
            route
                .parse::<SocketAddr>()
                .map_err(|_| CliError::Argument("the stored route is not a valid address".into()))?
        }
    };

    let host_public_key = VerifyingKey::from_bytes(record.public_key())
        .map_err(|_| CliError::Protocol("the stored host public key is invalid".into()))?;

    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(ADD_TIMEOUT_SECS)))?;

    // Introduce ourselves as a receipt request: our public key only.
    let preface = ClientPreface {
        v: PREFACE_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        invitation: None,
        receipt: Some(true),
    };
    write_preface(&mut stream, &preface)?;

    let bytes = read_preface(&mut stream)?;
    match serde_json::from_slice::<HostError>(&bytes) {
        Ok(error) => return Err(CliError::Protocol(error.error)),
        Err(_) => serde_json::from_slice::<HostPreface>(&bytes)
            .map_err(|_| CliError::Protocol("malformed host reply".into()))?,
    };

    // Pin the stored host static key: the handshake authenticates that exact
    // host. No invitation binds this session.
    let config = SessionConfig::new(host_public_key).with_remote_static_key(record.static_key());
    let mut session = connect(&identity, &keys, &config, stream)?;

    let message = SessionMessage {
        r#type: "receipt".to_string(),
        name: None,
        proof: None,
    };
    session.send(&serde_json::to_vec(&message)?)?;
    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    let outcome: SessionOutcome = serde_json::from_slice(&buffer)
        .map_err(|_| CliError::Protocol("malformed host answer".into()))?;
    if outcome.r#type != "receipt" {
        let reason = outcome.reason.unwrap_or_else(|| "denied".to_string());
        return Err(CliError::Protocol(format!(
            "host refused the receipt: {reason}"
        )));
    }

    writeln!(out, "receipt for {}", options.host_device_id)?;
    writeln!(out, "scope: {}", outcome.scope.join(", "))?;
    out.flush()?;
    let _ = session.close();
    Ok(())
}

/// What one pairing candidate resolved to.
enum PairAttempt {
    /// The host approved on this candidate; the pairing carries the route,
    /// the host device, the proved static key and the scope.
    Paired(Pairing),
    /// The host answered with a decision: a refusal, a different invitation,
    /// a changed identity or an in-session denial. Every QR hint is this
    /// host's own interface, so the decision stands.
    Decided(CliError),
    /// This candidate could not be reached or answered: connect timeout, a
    /// failed preface, garbage or a malformed answer. Try the next candidate.
    Failed(CliError),
}

/// What one successful pairing candidate produced.
struct Pairing {
    /// The route that paired.
    addr: SocketAddr,
    /// The host device ID the session proved.
    device_id: DeviceId,
    /// The host static key the handshake proved the host holds.
    static_key: [u8; 32],
    /// The approved scope names.
    scope: Vec<String>,
}

/// The candidate routes `add` races, in resolver order: the manual `--host`
/// endpoint, the QR's concrete interface hints (each at its own port — the
/// share port), then LAN discovery by the pairing secret when `--discover` is
/// set. Pairing dials each candidate at the address it carries, so the
/// resolver keeps every hint's port. Discovery runs upfront only when asked,
/// so a QR-only pairing never pays its wait.
fn add_candidates(
    options: &AddOptions,
    invitation: &Invitation,
) -> Result<Vec<SocketAddr>, CliError> {
    let mut resolver = RouteResolver::new();
    if let Some(host) = options.host {
        resolver.manual(host);
    }
    resolver.hints(invitation.hints());
    if options.discover {
        // LAN discovery: match the identifier derived from the pairing secret.
        // More than one match is an error naming --host (discovery.rs).
        let bus = MdnsWire::new(&[]).map_err(CliError::Discovery)?;
        if let Some(addr) = discovered_host(
            invitation.pairing_secret(),
            &bus,
            &SystemClock,
            DISCOVER_TIMEOUT,
        )? {
            resolver.discovered(&[addr]);
        }
    }
    let candidates = resolver.build();
    if candidates.is_empty() {
        return Err(CliError::Argument(
            "no endpoint: pass --host ip:port or --discover".into(),
        ));
    }
    Ok(candidates)
}

/// Pair against one candidate route. A candidate that never answered lost the
/// race — connect timeout, a failed preface, garbage or a malformed answer;
/// the race moves to the next candidate. The host's refusal, a different
/// invitation, a changed identity and an in-session denial are decisions that
/// stand, because every QR hint is this host's own interface.
fn attempt_pairing(
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    invitation: &Invitation,
    name: &str,
    out: &mut impl Write,
) -> Result<PairAttempt, CliError> {
    // A bounded connect: a dead candidate costs no wait, so the race moves on
    // at once (design 04 races viable paths).
    let mut stream = match connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS)) {
        Ok(stream) => stream,
        Err(error) => return Ok(PairAttempt::Failed(CliError::Io(error))),
    };
    stream.set_read_timeout(Some(Duration::from_secs(ADD_TIMEOUT_SECS)))?;

    // Introduce ourselves with the bounded preface: the invitation ID only.
    // The pairing secret stays out of the clear; it is proved inside the
    // encrypted session.
    let preface = ClientPreface {
        v: PREFACE_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        invitation: Some(invitation.id().to_hex()),
        receipt: None,
    };
    if let Err(error) = write_preface(&mut stream, &preface) {
        return Ok(PairAttempt::Failed(error));
    }

    // Read the host's answer: a refusal is the host's decision; a malformed
    // answer is not one.
    let bytes = match read_preface(&mut stream) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(PairAttempt::Failed(error)),
    };
    let host_preface = match serde_json::from_slice::<HostError>(&bytes) {
        Ok(error) => return Ok(PairAttempt::Decided(CliError::Protocol(error.error))),
        Err(_) => match serde_json::from_slice::<HostPreface>(&bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return Ok(PairAttempt::Failed(CliError::Protocol(
                    "malformed host reply".into(),
                )));
            }
        },
    };
    if host_preface.invitation != Some(invitation.id().to_hex()) {
        return Ok(PairAttempt::Decided(CliError::Protocol(
            "host paired a different invitation".into(),
        )));
    }

    // Pin the host static key from the signed invitation before connecting:
    // the XK handshake authenticates that exact host, so a different host
    // fails the handshake.
    let config = SessionConfig::new(*invitation.host_public_key())
        .with_remote_static_key(invitation.host_static_key());
    let mut session = match connect(identity, keys, &config, stream) {
        Ok(session) => session,
        Err(TransportError::IdentityMismatch) => {
            return Ok(PairAttempt::Decided(CliError::Protocol(
                "host identity does not match the invitation".into(),
            )));
        }
        Err(error) => return Ok(PairAttempt::Failed(error.into())),
    };
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    // Prove possession of the invitation secret inside the encrypted session,
    // sealed over the handshake hash, and wait for the host's decision.
    let proof = seal_proof(invitation.pairing_secret(), session.handshake_hash());
    let message = SessionMessage {
        r#type: "pair".to_string(),
        name: Some(name.to_string()),
        proof: Some(hex_encode(&proof)),
    };
    let message_bytes = serde_json::to_vec(&message)?;
    if let Err(error) = session.send(&message_bytes) {
        return Ok(PairAttempt::Failed(error.into()));
    }
    let mut buffer = Vec::new();
    if let Err(error) = session.recv(&mut buffer) {
        return Ok(PairAttempt::Failed(error.into()));
    }
    let outcome: SessionOutcome = match serde_json::from_slice(&buffer) {
        Ok(outcome) => outcome,
        Err(_) => {
            return Ok(PairAttempt::Failed(CliError::Protocol(
                "malformed host decision".into(),
            )));
        }
    };
    if outcome.r#type != "approved" {
        let reason = outcome.reason.unwrap_or_else(|| "denied".to_string());
        return Ok(PairAttempt::Decided(CliError::Protocol(format!(
            "host denied: {reason}"
        ))));
    }

    let pairing = Pairing {
        addr,
        device_id: *session.peer_device_id(),
        static_key: *session.peer_static_key(),
        scope: outcome.scope,
    };
    let _ = session.close();
    Ok(PairAttempt::Paired(pairing))
}

/// Save the paired host in the outgoing list, pinning the static key the
/// handshake proved the host holds, and remember the route that paired it.
/// Returns the alias to display.
fn save_host(
    data_dir: &Path,
    invitation: &Invitation,
    pairing: &Pairing,
) -> Result<String, CliError> {
    let alias = alias_for(invitation, pairing.device_id);
    let mut computers = Computers::open(data_dir)?;
    let record = PeerRecord::new(
        pairing.device_id,
        *invitation.host_public_key().as_bytes(),
        pairing.static_key,
        &alias,
        &alias,
        Platform::Linux,
    );
    match computers.add(record) {
        Ok(()) => {}
        Err(ComputersError::Duplicate(_)) => {
            computers
                .update_public_key(&pairing.device_id, *invitation.host_public_key().as_bytes())?;
        }
        Err(error) => return Err(error.into()),
    }
    computers.add_route(&pairing.device_id, &pairing.addr.to_string())?;
    computers.note_authenticated(&pairing.device_id)?;
    Ok(alias)
}

/// The alias to store for the host: the invitation's display name when it
/// passes the name rules, else the host's device ID.
fn alias_for(invitation: &Invitation, device_id: DeviceId) -> String {
    validate_name(invitation.display_name()).unwrap_or_else(|_| device_id.to_string())
}
