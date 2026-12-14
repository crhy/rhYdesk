//! Client side of pairing: `rhydesk add` redeems an invitation over the real
//! transport.
//!
//! The client introduces itself with the bounded plaintext preface (its
//! identity public key plus the invitation ID or the words secret), reads the
//! host's binding, and runs the Noise handshake pinning the host key — from the
//! signed QR in the QR flow, from the host's reply in the words flow. Both ends
//! then derive the same five-word phrase; the human compares it. After the
//! handshake the client sends its name and, once the host approves, saves the
//! host in the outgoing list.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use rhydesk_directory::{validate_name, Computers, ComputersError, PeerRecord, Platform};
use rhydesk_discovery::{MdnsWire, SystemClock, SECRET_LEN};
use rhydesk_identity::{DeviceId, VerifyingKey};
use rhydesk_invite::{decode_qr, parse_words, Invitation};
use rhydesk_transport::{connect, SessionConfig, StaticKeys};
use zeroize::Zeroize;

use crate::discovery::{discovered_host, DISCOVER_TIMEOUT};
use crate::messages::{SessionMessage, SessionOutcome};
use crate::preface::{
    read_preface, write_preface, ClientPreface, HostError, HostPreface, PREFACE_VERSION,
};
use crate::{hex_decode, hex_encode, load_identity, CliError};

/// How long the handshake and the host's answer may take, in seconds.
const ADD_TIMEOUT_SECS: u64 = 60;

/// What `add` was asked to do.
pub struct AddOptions {
    /// QR text (the Quick invitation), if given.
    pub qr: Option<String>,
    /// The twelve invitation words, if given.
    pub words: Option<String>,
    /// Host address; required for words, optional for a QR with hints.
    pub host: Option<SocketAddr>,
    /// Look the host up on the LAN by its rotating invitation identifier.
    pub discover: bool,
    /// This machine's display name sent to the host.
    pub name: String,
}

/// Run `rhydesk add`: connect, handshake, show the phrase, send the pair
/// message and save the host once it approves.
pub fn run_add(
    data_dir: &Path,
    options: &AddOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();

    // Resolve the invitation: a QR carries the host key and an ID; words carry
    // only the secret, and the host key comes from the host's reply.
    let (invitation, secret) = match (&options.qr, &options.words) {
        (Some(qr_text), None) => (Some(decode_qr(qr_text)?), None),
        (None, Some(words)) => (None, Some(*parse_words(words)?.as_bytes())),
        _ => {
            return Err(CliError::Argument(
                "pass either a QR text or --words, not both".into(),
            ));
        }
    };

    // Resolve the host address: --host wins; else, when --discover is set, LAN
    // discovery by the pairing secret; else the QR's first hint.
    let addr = resolve_host(options, invitation.as_ref(), secret.as_ref())?;

    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(ADD_TIMEOUT_SECS)))?;

    // Introduce ourselves with the bounded preface.
    let preface = ClientPreface {
        v: PREFACE_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        invitation: invitation.as_ref().map(|inv| inv.id().to_hex()),
        secret: secret.map(|s| hex_encode(&s)),
    };
    write_preface(&mut stream, &preface)?;

    // Read the host's answer: a refusal, or the binding to handshake against.
    let bytes = read_preface(&mut stream)?;
    let host_preface = match serde_json::from_slice::<HostError>(&bytes) {
        Ok(error) => return Err(CliError::Protocol(error.error)),
        Err(_) => serde_json::from_slice::<HostPreface>(&bytes)
            .map_err(|_| CliError::Protocol("malformed host reply".into()))?,
    };

    // The QR flow knows the host key from the signed invitation and checks the
    // host pairs that same invitation; the words flow learns it from the reply.
    let pinned_key = match invitation.as_ref() {
        Some(inv) => {
            if host_preface.invitation != inv.id().to_hex() {
                return Err(CliError::Protocol(
                    "host paired a different invitation".into(),
                ));
            }
            *inv.host_public_key()
        }
        None => {
            let bytes = hex_decode(&host_preface.public_key)
                .ok_or_else(|| CliError::Protocol("host public key is not hex".into()))?;
            let array: [u8; 32] = bytes
                .try_into()
                .map_err(|_| CliError::Protocol("host public key has the wrong length".into()))?;
            VerifyingKey::from_bytes(&array)
                .map_err(|_| CliError::Protocol("host public key is invalid".into()))?
        }
    };

    let mut config = SessionConfig::new(pinned_key);
    config.invitation_id = invitation.as_ref().map(|inv| *inv.id());
    let mut session = connect(&identity, &keys, &config, stream)?;
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    // Introduce ourselves inside the session and wait for the host's decision.
    let message = SessionMessage {
        r#type: "pair".to_string(),
        name: options.name.clone(),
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

    // Save the host in the outgoing list.
    let host_device_id = *session.peer_device_id();
    let alias = alias_for(&host_preface, invitation.as_ref(), host_device_id);
    let mut computers = Computers::open(data_dir)?;
    let record = PeerRecord::new(
        host_device_id,
        *pinned_key.as_bytes(),
        &alias,
        &alias,
        Platform::Linux,
    );
    match computers.add(record) {
        Ok(()) => {}
        Err(ComputersError::Duplicate(_)) => {
            computers.update_public_key(&host_device_id, *pinned_key.as_bytes())?;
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

/// Resolve the host address for `add`: `--host` wins; else, when `--discover`
/// is set and a pairing secret is available, LAN discovery by the rotating
/// invitation identifier; else the QR's first hint; else an error naming both
/// ways to supply an endpoint.
fn resolve_host(
    options: &AddOptions,
    invitation: Option<&Invitation>,
    words_secret: Option<&[u8; SECRET_LEN]>,
) -> Result<SocketAddr, CliError> {
    if let Some(addr) = options.host {
        return Ok(addr);
    }
    // LAN discovery: match the identifier derived from the pairing secret. The
    // QR flow carries the secret in the signed invitation; the words flow
    // carries it in the words, which round-trip to the same secret.
    if options.discover {
        let secret = invitation
            .map(|inv| *inv.pairing_secret())
            .or(words_secret.copied());
        if let Some(secret) = secret {
            let bus = MdnsWire::new(&[]).map_err(CliError::Discovery)?;
            if let Some(addr) = discovered_host(&secret, &bus, &SystemClock, DISCOVER_TIMEOUT)? {
                return Ok(addr);
            }
        }
    }
    // Explicit fallback: the QR's first hint.
    if let Some(hint) = invitation.and_then(|inv| inv.hints().first()) {
        return Ok(SocketAddr::from((hint.addr(), hint.port())));
    }
    Err(CliError::Argument(
        "no endpoint: pass --host ip:port or --discover".into(),
    ))
}

/// The alias to store for the host: its display name when it passes the name
/// rules, else its device ID.
fn alias_for(
    host_preface: &HostPreface,
    invitation: Option<&Invitation>,
    device_id: DeviceId,
) -> String {
    let candidate = match invitation {
        Some(inv) => inv.display_name(),
        None => host_preface.name.as_str(),
    };
    validate_name(candidate).unwrap_or_else(|_| device_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_falls_back_to_the_device_id_when_the_name_is_invalid() {
        let device_id = DeviceId::from_public_key(&[3u8; 32]);
        let preface = HostPreface {
            v: PREFACE_VERSION,
            invitation: "00".repeat(16),
            public_key: "00".repeat(32),
            name: "  ".to_string(),
        };
        let alias = alias_for(&preface, None, device_id);
        assert_eq!(alias, device_id.to_string());
    }

    #[test]
    fn alias_uses_the_host_name_when_it_is_valid() {
        let device_id = DeviceId::from_public_key(&[4u8; 32]);
        let preface = HostPreface {
            v: PREFACE_VERSION,
            invitation: "00".repeat(16),
            public_key: "00".repeat(32),
            name: "Studio PC".to_string(),
        };
        let alias = alias_for(&preface, None, device_id);
        assert_eq!(alias, "Studio PC");
    }
}
