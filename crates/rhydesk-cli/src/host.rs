//! Host side of pairing: `rhydesk share` issues an invitation, listens on a
//! TCP port and answers claims over the real transport.
//!
//! A claim introduces itself with a bounded plaintext preface (its identity
//! public key plus the invitation ID or the words secret) before the Noise
//! handshake. The host resolves the claim against its invitation book (single
//! use), refuses a revoked device before anything else, pins exactly the key
//! the client claims, and only then runs the handshake — whose identity
//! attestation proves the client holds that key. After the handshake both ends
//! derive the same five-word phrase; the host asks on stdin and, on approval,
//! issues the inbound grant and saves the client.

use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use rhydesk_directory::{
    validate_name, Access, Computers, ComputersError, PeerRecord, Platform, ScopeFlag, ScopeFlags,
};
use rhydesk_discovery::Announcer;
use rhydesk_identity::{DeviceId, Identity};
use rhydesk_invite::{
    encode_qr, EndpointHint, Invitation, InvitationBook, InvitationWords, IssueSpec, Mode,
    MonotonicClock, Permissions, RedeemError, MAX_EXPIRY_SECS,
};
use rhydesk_transport::{accept, SessionConfig, StaticKeys};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::messages::{SessionMessage, SessionOutcome};
use crate::preface::{
    parse_client_preface, write_preface, HostError, HostPreface, PREFACE_VERSION,
};
use crate::{hex_encode, load_identity, CliError};

/// Default TCP port `share` listens on when none is given.
pub const DEFAULT_PORT: u16 = 21000;

/// Default length of the share window, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// How long a single claim may stall before it is dropped, in seconds.
const CLAIM_TIMEOUT_SECS: u64 = 60;

/// What `share` was asked to do.
pub struct ShareOptions {
    /// TCP port to listen on.
    pub port: u16,
    /// The host display name shown in the invitation and the prompt.
    pub name: String,
    /// Print the twelve words plus the public descriptor instead of the QR.
    pub words: bool,
    /// Advertise the rotating invitation identifier over mDNS while the window
    /// is open, so a client can discover this host with `add --discover`.
    pub advertise: bool,
    /// Length of the share window, in seconds.
    pub timeout_secs: u64,
}

/// What one claim resolved to.
#[derive(Debug)]
pub enum ClaimOutcome {
    /// The host approved; the granted scope names.
    Approved { name: String, scope: Vec<String> },
    /// The host refused; the reason.
    Denied { reason: String },
}

/// Run `rhydesk share`: issue an invitation, listen, and answer claims until
/// the window closes.
pub fn run_share(
    data_dir: &Path,
    options: &ShareOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let (identity, mut static_secret) = load_identity(data_dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let clock = MonotonicClock::new();
    let book = InvitationBook::new();
    let listener = TcpListener::bind(("0.0.0.0", options.port))?;
    let addr = listener.local_addr()?;
    let invitation = book
        .issue(
            &identity,
            &clock,
            &IssueSpec {
                mode: Mode::Quick,
                display_name: options.name.clone(),
                // The listen address, so a same-machine client can pair from
                // the QR alone; --host still overrides it.
                hints: vec![EndpointHint::new(addr.ip(), addr.port())],
                expires_in_secs: MAX_EXPIRY_SECS,
                permissions: Permissions::VIEW | Permissions::CONTROL,
            },
        )
        .map_err(|error| CliError::Argument(error.to_string()))?;

    writeln!(out, "listening on {addr}")?;
    writeln!(out, "host: {}", identity.device_id())?;
    writeln!(out, "name: {}", options.name)?;
    if options.words {
        let words = InvitationWords::from_entropy(*invitation.pairing_secret());
        writeln!(out, "words: {}", words.to_words())?;
        writeln!(
            out,
            "descriptor: invitation={} public-key={} expires-in={}s",
            invitation.id().to_hex(),
            hex_encode(identity.public_key().as_bytes()),
            invitation.expires_in_secs()
        )?;
    } else {
        writeln!(out, "qr: {}", encode_qr(&invitation, &identity))?;
    }
    writeln!(
        out,
        "waiting for a claimant (timeout {}s)",
        options.timeout_secs
    )?;
    out.flush()?;

    // Advertise the rotating invitation identifier over mDNS while the window is
    // open, so a client on the LAN can find this host with `add --discover`. The
    // announcement stops when the announcer closes (or drops).
    let mut announcer = if options.advertise {
        let announcer = Announcer::open_mdns(invitation.pairing_secret(), options.port, &[])
            .map_err(CliError::Discovery)?;
        writeln!(out, "advertising on the LAN for discovery")?;
        out.flush()?;
        Some(announcer)
    } else {
        None
    };

    let deadline = Instant::now() + Duration::from_secs(options.timeout_secs);
    listener.set_nonblocking(true)?;
    loop {
        if Instant::now() >= deadline {
            break;
        }
        let (stream, peer_addr) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        stream.set_nonblocking(false)?;
        writeln!(out, "claim from {peer_addr}")?;
        out.flush()?;
        if let Err(error) = handle_claim(
            stream,
            peer_addr,
            &identity,
            &keys,
            &invitation,
            &book,
            &clock,
            data_dir,
            out,
        ) {
            writeln!(out, "claim failed: {error}")?;
            out.flush()?;
        }
    }
    if let Some(mut announcer) = announcer.take() {
        announcer.close().map_err(CliError::Discovery)?;
    }
    writeln!(out, "share window closed")?;
    out.flush()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_claim(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    invitation: &Invitation,
    book: &InvitationBook,
    clock: &MonotonicClock,
    data_dir: &Path,
    out: &mut impl Write,
) -> Result<ClaimOutcome, CliError> {
    stream.set_read_timeout(Some(Duration::from_secs(CLAIM_TIMEOUT_SECS)))?;
    let bytes = crate::preface::read_preface(&mut stream)?;
    let claimed = parse_client_preface(&bytes)?;
    let device_id = DeviceId::from_public_key(claimed.public_key.as_bytes());
    let invitation_id = claimed.invitation_id;
    let words_secret = claimed.words_secret;

    // A revoked device is refused before anything else, so it cannot pair
    // again even with a fresh invitation.
    let mut access = Access::open(data_dir)?;
    if access
        .get(&device_id)
        .is_some_and(|grant| grant.is_revoked())
    {
        let reason = "access revoked";
        refuse(&mut stream, out, reason)?;
        return Ok(ClaimOutcome::Denied {
            reason: reason.to_string(),
        });
    }

    // Resolve the claim against the invitation book; redemption is single use.
    match (invitation_id, words_secret) {
        (Some(id), None) => {
            if let Err(error) = book.consume(&id, clock) {
                let reason = redeem_reason(&error);
                refuse(&mut stream, out, &reason)?;
                return Ok(ClaimOutcome::Denied { reason });
            }
        }
        (None, Some(secret)) => {
            let matches: bool = secret.ct_eq(invitation.pairing_secret()).into();
            if !matches {
                let reason = "words do not match the issued invitation";
                refuse(&mut stream, out, reason)?;
                return Ok(ClaimOutcome::Denied {
                    reason: reason.to_string(),
                });
            }
            if let Err(error) = book.consume(invitation.id(), clock) {
                let reason = redeem_reason(&error);
                refuse(&mut stream, out, &reason)?;
                return Ok(ClaimOutcome::Denied { reason });
            }
        }
        // parse_client_preface guarantees exactly one identifying field.
        _ => {
            let reason = "malformed claim";
            refuse(&mut stream, out, reason)?;
            return Ok(ClaimOutcome::Denied {
                reason: reason.to_string(),
            });
        }
    }

    // Answer with the binding, then run the handshake pinning the claimed key;
    // the attestation proves the client holds it.
    let host_preface = HostPreface {
        v: PREFACE_VERSION,
        invitation: invitation.id().to_hex(),
        public_key: hex_encode(identity.public_key().as_bytes()),
        name: invitation.display_name().to_string(),
    };
    write_preface(&mut stream, &host_preface)?;

    let mut config = SessionConfig::new(claimed.public_key);
    config.invitation_id = invitation_id;
    let mut session = accept(identity, keys, &config, stream)?;
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    let message: SessionMessage = serde_json::from_slice(&buffer)
        .map_err(|_| CliError::Protocol("malformed pair message".into()))?;
    if message.r#type != "pair" {
        return Err(CliError::Protocol("expected a pair message".into()));
    }
    let name =
        validate_name(&message.name).map_err(|error| CliError::Argument(error.to_string()))?;

    writeln!(
        out,
        "Allow {name} (phrase {})? [y/N/view] ",
        session.phrase()
    )?;
    out.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    let scope = match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
        "view" => ScopeFlags::VIEW,
        _ => ScopeFlags::EMPTY,
    };

    if scope.is_empty() {
        let reason = "not approved";
        let outcome = SessionOutcome::denied(reason);
        session.send(&serde_json::to_vec(&outcome)?)?;
        writeln!(out, "denied: {reason}")?;
        out.flush()?;
        let _ = session.close();
        return Ok(ClaimOutcome::Denied {
            reason: reason.to_string(),
        });
    }

    // Approved: issue the grant and save the client.
    access.issue(*identity.device_id(), device_id, &name, scope, None)?;
    let mut computers = Computers::open(data_dir)?;
    let record = PeerRecord::new(
        device_id,
        *claimed.public_key.as_bytes(),
        &name,
        &name,
        Platform::Linux,
    );
    match computers.add(record) {
        Ok(()) => {}
        Err(ComputersError::Duplicate(_)) => {
            computers.update_public_key(&device_id, *claimed.public_key.as_bytes())?;
        }
        Err(error) => return Err(error.into()),
    }
    computers.add_route(&device_id, &peer_addr.to_string())?;
    computers.note_authenticated(&device_id)?;

    let scope_names = crate::scope_names(scope);
    let outcome = SessionOutcome::approved(&scope_names);
    session.send(&serde_json::to_vec(&outcome)?)?;
    writeln!(out, "approved {name} ({device_id})")?;
    out.flush()?;
    let _ = session.close();
    Ok(ClaimOutcome::Approved {
        name,
        scope: scope_names,
    })
}

/// Write the host's refusal to start the handshake and note it.
fn refuse(stream: &mut TcpStream, out: &mut impl Write, reason: &str) -> Result<(), CliError> {
    let error = HostError {
        v: PREFACE_VERSION,
        error: reason.to_string(),
    };
    write_preface(stream, &error)?;
    writeln!(out, "claim refused: {reason}")?;
    out.flush()?;
    Ok(())
}

/// A human reason for a redemption failure.
fn redeem_reason(error: &RedeemError) -> String {
    match error {
        RedeemError::AlreadyRedeemed => "invitation was already redeemed".to_string(),
        RedeemError::Cancelled => "invitation is unknown or was cancelled".to_string(),
        RedeemError::Expired { .. } => "invitation expired".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redeem_reason_names_every_failure() {
        assert_eq!(
            redeem_reason(&RedeemError::AlreadyRedeemed),
            "invitation was already redeemed"
        );
        assert_eq!(
            redeem_reason(&RedeemError::Cancelled),
            "invitation is unknown or was cancelled"
        );
        assert_eq!(
            redeem_reason(&RedeemError::Expired {
                elapsed_secs: 301,
                expires_in_secs: 300
            }),
            "invitation expired"
        );
    }

    #[test]
    fn default_share_window_is_the_invitation_expiry() {
        assert_eq!(DEFAULT_TIMEOUT_SECS, u64::from(MAX_EXPIRY_SECS));
    }
}
