//! Client side of pairing: `rhydesk add` redeems an invitation over the real
//! transport, and `rhydesk receipt` re-fetches a lost grant receipt.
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
//! Receipt recovery needs no invitation: the client pins the host key it
//! already stores and proves its own identity inside the session, so an
//! approved device re-fetches its grant scope.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use rhydesk_directory::{validate_name, Computers, ComputersError, PeerRecord, Platform};
use rhydesk_discovery::{MdnsWire, SystemClock};
use rhydesk_identity::{DeviceId, VerifyingKey};
use rhydesk_invite::{
    decode_qr, open_envelope_qr, parse_signed, parse_words, seal_proof, Invitation,
    ENVELOPE_QR_PREFIX,
};
use rhydesk_transport::{connect, SessionConfig, StaticKeys};
use zeroize::Zeroize;

use crate::discovery::{discovered_host, DISCOVER_TIMEOUT};
use crate::messages::{SessionMessage, SessionOutcome};
use crate::preface::{
    read_preface, write_preface, ClientPreface, HostError, HostPreface, PREFACE_VERSION,
};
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

    // Resolve the host address: --host wins; else, when --discover is set, LAN
    // discovery by the pairing secret; else the QR's first hint.
    let addr = resolve_host(options, &invitation)?;

    let mut stream = TcpStream::connect(addr)?;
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
    write_preface(&mut stream, &preface)?;

    // Read the host's answer: a refusal, or the binding to handshake against.
    let bytes = read_preface(&mut stream)?;
    let host_preface = match serde_json::from_slice::<HostError>(&bytes) {
        Ok(error) => return Err(CliError::Protocol(error.error)),
        Err(_) => serde_json::from_slice::<HostPreface>(&bytes)
            .map_err(|_| CliError::Protocol("malformed host reply".into()))?,
    };
    if host_preface.invitation != Some(invitation.id().to_hex()) {
        return Err(CliError::Protocol(
            "host paired a different invitation".into(),
        ));
    }

    // Pin the host static key from the signed invitation before connecting:
    // the XK handshake authenticates that exact host, so a different host
    // fails the handshake.
    let config = SessionConfig::new(*invitation.host_public_key())
        .with_remote_static_key(invitation.host_static_key());
    let mut session = connect(&identity, &keys, &config, stream)?;
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    // Prove possession of the invitation secret inside the encrypted session,
    // sealed over the handshake hash, and wait for the host's decision.
    let proof = seal_proof(invitation.pairing_secret(), session.handshake_hash());
    let message = SessionMessage {
        r#type: "pair".to_string(),
        name: Some(options.name.clone()),
        proof: Some(hex_encode(&proof)),
    };
    session.send(&serde_json::to_vec(&message)?)?;
    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    let outcome: SessionOutcome = serde_json::from_slice(&buffer)
        .map_err(|_| CliError::Protocol("malformed host decision".into()))?;
    if outcome.r#type != "approved" {
        let reason = outcome.reason.unwrap_or_else(|| "denied".to_string());
        return Err(CliError::Protocol(format!("host denied: {reason}")));
    }

    // Save the host in the outgoing list, pinning the static key the handshake
    // proved the host holds.
    let host_device_id = *session.peer_device_id();
    let alias = alias_for(&invitation, host_device_id);
    let mut computers = Computers::open(data_dir)?;
    let record = PeerRecord::new(
        host_device_id,
        *invitation.host_public_key().as_bytes(),
        *session.peer_static_key(),
        &alias,
        &alias,
        Platform::Linux,
    );
    match computers.add(record) {
        Ok(()) => {}
        Err(ComputersError::Duplicate(_)) => {
            computers
                .update_public_key(&host_device_id, *invitation.host_public_key().as_bytes())?;
        }
        Err(error) => return Err(error.into()),
    }
    computers.add_route(&host_device_id, &addr.to_string())?;
    computers.note_authenticated(&host_device_id)?;

    writeln!(out, "paired with {alias} ({host_device_id})")?;
    writeln!(out, "scope: {}", outcome.scope.join(", "))?;
    out.flush()?;
    let _ = session.close();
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

/// Resolve the host address for `add`: `--host` wins; else, when `--discover`
/// is set, LAN discovery by the pairing secret carried in the invitation;
/// else the QR's first hint; else an error naming both ways.
fn resolve_host(options: &AddOptions, invitation: &Invitation) -> Result<SocketAddr, CliError> {
    if let Some(addr) = options.host {
        return Ok(addr);
    }
    // LAN discovery: match the identifier derived from the pairing secret.
    if options.discover {
        let bus = MdnsWire::new(&[]).map_err(CliError::Discovery)?;
        if let Some(addr) = discovered_host(
            invitation.pairing_secret(),
            &bus,
            &SystemClock,
            DISCOVER_TIMEOUT,
        )? {
            return Ok(addr);
        }
    }
    // Explicit fallback: the QR's first hint.
    if let Some(hint) = invitation.hints().first() {
        return Ok(SocketAddr::from((hint.addr(), hint.port())));
    }
    Err(CliError::Argument(
        "no endpoint: pass --host ip:port or --discover".into(),
    ))
}

/// The alias to store for the host: the invitation's display name when it
/// passes the name rules, else the host's device ID.
fn alias_for(invitation: &Invitation, device_id: DeviceId) -> String {
    validate_name(invitation.display_name()).unwrap_or_else(|_| device_id.to_string())
}
