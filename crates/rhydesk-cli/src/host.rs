//! Host side of pairing: `rhydesk share` issues an invitation, listens on a
//! TCP port and answers claims over the real transport.
//!
//! A claim introduces itself with a bounded plaintext preface (its identity
//! public key plus the invitation ID, or a receipt request) before the Noise
//! handshake. The host peeks the claimed invitation without consuming it,
//! refuses a revoked device before anything else, pins exactly the key the
//! client claims, and only then runs the handshake. Inside the encrypted
//! session the client proves possession of the invitation secret; a claim
//! that proves it is approved at once with view, control and clipboard
//! (issue #39: a valid QR code is the permission). The host consumes the
//! invitation atomically, issues the inbound grant and saves the client — so
//! a refused or failed claimant leaves the invitation usable until expiry.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rhydesk_transport::Link;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rhydesk_directory::{
    validate_name, Access, Computers, ComputersError, GrantStore, PeerRecord, Platform, ScopeFlag,
    ScopeFlags, SystemClock, TicketEpoch,
};
use rhydesk_discovery::Announcer;
use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
use rhydesk_invite::{
    encode_qr, open_preface, open_proof, seal, sealed_preface_id, EndpointHint, InvitationBook,
    InvitationWords, IssueSpec, MeshInvite, Mode, MonotonicClock, Permissions, RedeemError,
    MAX_EXPIRY_SECS,
};
use rhydesk_mesh::{
    bind_phone, invite_phone, mesh_owner_for_invite, phone_has_address, PairingWindow,
    HEADSCALE_SHA256,
};
use rhydesk_transport::{accept, SessionConfig, StaticKeys};
use zeroize::Zeroize;

use crate::messages::{SessionMessage, SessionOutcome};
use crate::preface::{
    parse_client_preface, read_preface_deadline, write_preface, ClaimedIdentity, HostPreface,
    PREFACE_VERSION,
};
use crate::{hex_decode, load_identity, CliError};

/// Default TCP port `share` listens on when none is given.
pub const DEFAULT_PORT: u16 = 21000;

/// Default length of the share window, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// How long a single claim may stall before it is dropped, in seconds.
const CLAIM_TIMEOUT_SECS: u64 = 60;

/// The whole claim preface must arrive within this from the connection (task
/// rz2 step 5): a slow sender is cut off, never kept alive by trickled bytes.
const CLAIM_READ_SECS: u64 = 10;

/// What `share` was asked to do.
pub struct ShareOptions {
    /// TCP port to listen on.
    pub port: u16,
    /// The host display name shown in the invitation and the prompt.
    pub name: String,
    /// Issue a protected invitation: the QR carries the encrypted envelope
    /// and the twelve words unlock it, printed separately (design section
    /// 03). Without this flag the QR carries the secret directly.
    pub words: bool,
    /// Advertise the rotating invitation identifier over mDNS while the window
    /// is open, so a client can discover this host with `add --discover`.
    pub advertise: bool,
    /// Carry a phone invite in the share QR (task rd58c): the owner's Headscale
    /// login server URL and a single-use fifteen-minute preauth key, so a phone
    /// joins the owner's own mesh through the built-in client. Only the mesh
    /// owner can issue it; the consent and the Cancel/Revoke live in the app.
    pub mesh_invite: bool,
    /// Give the QR's claim clipboard text as well as view and control (issue
    /// #39 step 4). On by default; `--no-clipboard` switches it off.
    pub clipboard: bool,
    /// Length of the share window, in seconds.
    pub timeout_secs: u64,
}

/// What one claim resolved to.
#[derive(Debug)]
pub enum ClaimOutcome {
    /// The host approved; the granted scope names.
    Approved {
        name: String,
        scope: Vec<String>,
        device_id: DeviceId,
    },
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
    // Both stacks on one port: the IPv6 socket carries IPV6_V6ONLY off
    // explicitly, so an IPv4 dial arrives on Windows too (task rz2b step 1).
    let listener = rhydesk_core::dualstack::Listeners::bind(options.port)?;
    let addr = listener.local_addr()?;
    // Task rz2 step 4 + rz2b step 4: the opening setting is OFF by default, and
    // while it is off nothing talks to the router at all - the maintainer is
    // not even built. When it is on, the host asks its own router to open the
    // share port (PCP, then NAT-PMP, then UPnP IGD); the router's external
    // address rides in the QR when it is a public one.
    let mut router = if rhydesk_core::router::opening(data_dir) {
        rhydesk_core::router::gateway().map(|gw| {
            rhydesk_core::router::Maintainer::new(
                gw,
                host_lan_address(),
                options.port,
                rhydesk_core::router::DEFAULT_LIFETIME_SECS,
            )
        })
    } else {
        None
    };
    let mut external: Option<IpAddr> = None;
    if rhydesk_core::router::opening(data_dir) {
        if let Some(mapping) = router
            .as_mut()
            .and_then(rhydesk_core::router::Maintainer::ensure)
        {
            external = mapping
                .external_ip
                .map(IpAddr::V4)
                .filter(|address| rhydesk_core::router::is_public(*address));
        }
    }
    // The phone invite (task rd58c): only the mesh owner can issue it, and
    // only when the host asked with --mesh-invite. The login server URL and
    // the single-use key ride in the share QR; the app's consent and the
    // Cancel/Revoke are the phone side of the same flow.
    let mut mesh_phone = None;
    let mesh_invite = if options.mesh_invite {
        let Some((binary, config_path)) = mesh_owner_for_invite(data_dir)
            .map_err(|error| CliError::Argument(error.to_string()))?
        else {
            return Err(CliError::Argument(
                "this machine is not the mesh owner; run the owner setup (rhydesk-meshd owner) first".into(),
            ));
        };
        let invite = invite_phone(&binary, &config_path, HEADSCALE_SHA256)
            .map_err(|error| CliError::Argument(error.to_string()))?;
        writeln!(out, "mesh-invite: {}", invite.username())?;
        writeln!(out, "mesh-key-id: {}", invite.key_id())?;
        let mesh_invite = MeshInvite::new(
            invite.login_server().to_string(),
            invite.auth_key().to_string(),
        );
        // Enrolling lets the phone reach nothing. This window opens this one
        // listener to this one phone, and closes when the share ends, however
        // it ends (issue #29).
        let window = PairingWindow::open(
            data_dir,
            &SystemClock,
            &[invite.username().to_string()],
            identity.device_id(),
            addr.port(),
        )
        .map_err(|error| CliError::Argument(error.to_string()))?;
        mesh_phone = Some(MeshPhone {
            binary,
            config_path,
            username: invite.username().to_string(),
            window,
        });
        Some(mesh_invite)
    } else {
        None
    };
    let invitation = book
        .issue(
            &identity,
            keys.public(),
            &clock,
            &IssueSpec {
                // A protected invitation seals the signed invitation into an
                // envelope; the QR carries the envelope, never the secret.
                mode: if options.words {
                    Mode::Protected
                } else {
                    Mode::Quick
                },
                display_name: options.name.clone(),
                // Every usable interface address of this host at the listen
                // port, never the 0.0.0.0 listen address: a wildcard is not a
                // route a peer can dial (design section 04). The router's
                // external address joins them when the opening is on and the
                // address is public.
                hints: {
                    let mut hints = interface_hints(addr.port());
                    if let Some(address) = external {
                        hints.push(EndpointHint::new(address, addr.port()));
                    }
                    hints
                },
                expires_in_secs: MAX_EXPIRY_SECS,
                // Issue #39 step 4: a new QR gives view, control and clipboard
                // unless the owner switched clipboard off in the share window.
                permissions: Permissions::VIEW
                    | Permissions::CONTROL
                    | if options.clipboard {
                        Permissions::CLIPBOARD
                    } else {
                        Permissions::NONE
                    },
                mesh_invite,
            },
        )
        .map_err(|error| CliError::Argument(error.to_string()))?;

    writeln!(out, "listening on {addr}")?;
    writeln!(out, "host: {}", identity.device_id())?;
    writeln!(out, "name: {}", options.name)?;
    // Issue #39: with incoming connections off the daemon refuses everyone,
    // standing or not, so the QR opens nothing until the switch is on. Say so
    // before the QR is shown, not after a claimant knocked in vain.
    if !rhydesk_daemon::notify::incoming_setting(data_dir) {
        writeln!(
            out,
            "incoming off: this computer is not accepting connections right now; a scanned QR gets in only when incoming connections are on"
        )?;
    }
    if options.words {
        // Protected transfer (design section 03): the words are fresh and are
        // not the pairing secret; they only unlock the envelope.
        let words = InvitationWords::generate();
        let envelope = seal(&invitation, &identity, &words);
        writeln!(out, "qr: {}", envelope.qr_text())?;
        writeln!(out, "words: {}", words.to_words())?;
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
    let refresh_every =
        Duration::from_secs(u64::from(rhydesk_core::router::DEFAULT_LIFETIME_SECS) / 2);
    let mut next_refresh = Instant::now() + refresh_every;
    // Task rz2 step 5: connection limits per address and in total, on the
    // wall clock. A flood is dropped silently - no byte, no claim handling.
    let mut limiter = rhydesk_core::protocol::ConnectionLimiter::new();
    loop {
        if Instant::now() >= deadline {
            break;
        }
        // Renew the router's mapping at half the lifetime while the window is
        // open, so a long share does not lose the port while it runs.
        if Instant::now() >= next_refresh {
            if let Some(maintainer) = router.as_mut() {
                maintainer.ensure();
            }
            next_refresh += refresh_every;
        }
        if let Some(phone) = &mut mesh_phone {
            phone.keep_open()?;
        }
        let (stream, peer_addr) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) => {
                if let Some(maintainer) = router.as_mut() {
                    maintainer.release();
                }
                return Err(error.into());
            }
        };
        // The dual-stack listener delivers an IPv4 claimant as a mapped address;
        // the log and the grant carry the plain form (task rz2 step 3).
        let peer_addr = rhydesk_core::unmapped(peer_addr);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_secs())
            .unwrap_or(0);
        if !limiter.allow(peer_addr, now) {
            // Over the limit: the stream closes with no byte back, and the
            // claim is never handled (task rz2 step 5).
            writeln!(out, "claim from {peer_addr} dropped (limit)")?;
            out.flush()?;
            continue;
        }
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        writeln!(out, "claim from {peer_addr}")?;
        out.flush()?;
        let stream = Link::tcp(stream);
        match handle_claim(
            stream, peer_addr, &identity, &keys, &book, &clock, data_dir, out,
        ) {
            Err(error) => {
                writeln!(out, "claim failed: {error}")?;
                out.flush()?;
            }
            Ok(ClaimOutcome::Approved { device_id, .. }) => {
                let remembered = mesh_phone
                    .as_ref()
                    .map(|phone| phone.remember(data_dir, peer_addr, &device_id));
                match remembered {
                    // The invited phone is paired: its window has done its work.
                    Some(Ok(true)) => mesh_phone = None,
                    Some(Err(error)) => {
                        writeln!(out, "the phone cannot keep a way to this computer across the internet: {error}")?;
                        out.flush()?;
                    }
                    Some(Ok(false)) | None => {}
                }
            }
            Ok(ClaimOutcome::Denied { .. }) => {}
        }
    }
    // The window closes: remove the router's mapping with it (task rz2 step 4).
    if let Some(mut maintainer) = router.take() {
        maintainer.release();
    }
    if let Some(mut announcer) = announcer.take() {
        announcer.close().map_err(CliError::Discovery)?;
    }
    writeln!(out, "share window closed")?;
    out.flush()?;
    Ok(())
}

/// The phone a share invited to the mesh, and its way in while the share runs.
struct MeshPhone {
    binary: PathBuf,
    config_path: PathBuf,
    username: String,
    window: PairingWindow,
}

impl MeshPhone {
    /// Tie the mesh user to the device that was just approved, so its grant
    /// opens the desk port to it. Only when the claim came from the phone's own
    /// mesh address: anyone else approved in this window is another device.
    /// Returns whether it was the phone.
    fn remember(
        &self,
        data_dir: &Path,
        peer: SocketAddr,
        device_id: &DeviceId,
    ) -> Result<bool, rhydesk_mesh::MeshError> {
        let from_phone = phone_has_address(
            &self.binary,
            &self.config_path,
            &self.username,
            peer.ip(),
            HEADSCALE_SHA256,
        )?;
        if from_phone {
            bind_phone(data_dir, &self.username, device_id)?;
        }
        Ok(from_phone)
    }

    fn keep_open(&mut self) -> Result<(), CliError> {
        if self.window.needs_renewal(&SystemClock) {
            self.window
                .renew(&SystemClock)
                .map_err(|error| CliError::Argument(error.to_string()))?;
        }
        Ok(())
    }
}

/// The share QR's endpoint hints: every usable non-loopback interface address
/// of this host at `port` (design section 04, "Find a route"). Never the
/// wildcard listen address — 0.0.0.0 and :: are not routes — so a QR alone
/// gives another PC concrete addresses to dial. A host with no usable
/// interface carries no hint; the client then needs `--host` or `--discover`.
fn interface_hints(port: u16) -> Vec<EndpointHint> {
    crate::routes::interface_addresses()
        .into_iter()
        .map(|addr| EndpointHint::new(addr, port))
        .collect()
}

/// The host's first usable IPv4 interface address — the one the router sees on
/// the LAN side, the mapping's internal client (task rz2 step 4).
fn host_lan_address() -> Ipv4Addr {
    crate::routes::interface_addresses()
        .into_iter()
        .find_map(|addr| match addr {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

/// The scope a QR claim grants: the invitation's permissions mapped to the
/// grant's flags (issue #39 step 4). A new QR gives view, control and
/// clipboard; switching one off in the share window drops it from the grant.
fn claim_scope(permissions: Permissions) -> ScopeFlags {
    let mut flags = Vec::new();
    if permissions.contains(Permissions::VIEW) {
        flags.push(ScopeFlag::View);
    }
    if permissions.contains(Permissions::CONTROL) {
        flags.push(ScopeFlag::Control);
    }
    if permissions.contains(Permissions::CLIPBOARD) {
        flags.push(ScopeFlag::Clipboard);
    }
    ScopeFlags::from_flags(flags)
}

#[allow(clippy::too_many_arguments)]
fn handle_claim(
    mut stream: Link,
    peer_addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    book: &InvitationBook,
    clock: &MonotonicClock,
    data_dir: &Path,
    out: &mut impl Write,
) -> Result<ClaimOutcome, CliError> {
    stream.set_read_timeout(Some(Duration::from_secs(CLAIM_TIMEOUT_SECS)))?;
    // Task rz2 step 5: the whole preface must arrive within CLAIM_READ_SECS of
    // the connection — a slow sender is cut off, never kept alive by trickles.
    let deadline = Instant::now() + Duration::from_secs(CLAIM_READ_SECS);
    let bytes = read_preface_deadline(&mut stream, deadline)?;
    // The sealed first message (task rz2b step 5): version byte 3 carries the
    // invitation ID in the clear and the claimant's key sealed under the
    // pairing secret; the old JSON preface (beginning with `{`) still works,
    // so older clients pair as before. A stranger without the secret cannot
    // open the frame and gets the same silent close as garbage.
    let claimed = match sealed_preface_id(&bytes) {
        Some(sealed_id) => {
            let peeked = match book.peek(&sealed_id, clock) {
                Ok(invitation) => invitation,
                Err(error) => {
                    let reason = redeem_reason(&error);
                    refuse(out, &reason)?;
                    return Ok(ClaimOutcome::Denied { reason });
                }
            };
            let key = open_preface(peeked.pairing_secret(), &sealed_id, &bytes)
                .map_err(|_| CliError::Protocol("sealed preface does not open".into()))?;
            ClaimedIdentity {
                public_key: VerifyingKey::from_bytes(&key)
                    .map_err(|_| CliError::Protocol("sealed key is invalid".into()))?,
                invitation_id: Some(sealed_id),
                receipt: false,
            }
        }
        None => parse_client_preface(&bytes)?,
    };
    let device_id = DeviceId::from_public_key(claimed.public_key.as_bytes());

    let mut access = Access::open(data_dir)?;

    // The receipt recovery flow: an already-approved device re-fetches its
    // grant without a new invitation and without a prompt.
    if claimed.receipt {
        return handle_receipt(
            &mut stream,
            identity,
            keys,
            &mut access,
            claimed.public_key,
            out,
        );
    }

    // A revoked device is refused before anything else, so it cannot pair
    // again even with a fresh invitation.
    if access
        .get(&device_id)
        .is_some_and(|grant| grant.is_revoked())
    {
        let reason = "access revoked";
        refuse(out, reason)?;
        return Ok(ClaimOutcome::Denied {
            reason: reason.to_string(),
        });
    }

    // parse_client_preface guarantees exactly one identifying field: a
    // pairing claim always carries an invitation ID.
    let invitation_id = match claimed.invitation_id {
        Some(id) => id,
        None => {
            let reason = "malformed claim";
            refuse(out, reason)?;
            return Ok(ClaimOutcome::Denied {
                reason: reason.to_string(),
            });
        }
    };

    // Peek the invitation without consuming it: the claimant must first prove
    // possession of the secret inside the session and win local approval
    // before the invitation is burned. A refused or failed claimant leaves it
    // usable until expiry.
    let peeked = match book.peek(&invitation_id, clock) {
        Ok(invitation) => invitation,
        Err(error) => {
            let reason = redeem_reason(&error);
            refuse(out, &reason)?;
            return Ok(ClaimOutcome::Denied { reason });
        }
    };

    // Answer with the binding, then run the handshake. The client pins the
    // host static key from the signed invitation; the host pins the claimed
    // client key, and the attestation proves the client holds it.
    let host_preface = HostPreface {
        v: PREFACE_VERSION,
        invitation: Some(invitation_id.to_hex()),
    };
    write_preface(&mut stream, &host_preface)?;

    let config = SessionConfig::new(claimed.public_key);
    let mut session = accept(identity, keys, &config, stream)?;
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    // The pair message carries the display name and the possession proof of
    // the invitation secret, sealed over the handshake hash inside the
    // session. A claimant that cannot prove it is refused and the invitation
    // stays usable.
    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    let message: SessionMessage = serde_json::from_slice(&buffer)
        .map_err(|_| CliError::Protocol("malformed pair message".into()))?;
    if message.r#type != "pair" {
        return Err(CliError::Protocol("expected a pair message".into()));
    }
    let name = match message.name.as_deref() {
        Some(name) => validate_name(name).map_err(|error| CliError::Argument(error.to_string()))?,
        None => return Err(CliError::Protocol("pair message carries no name".into())),
    };
    let proof = message
        .proof
        .as_deref()
        .and_then(hex_decode)
        .ok_or_else(|| CliError::Protocol("pair message carries no proof".into()))?;
    if open_proof(peeked.pairing_secret(), session.handshake_hash(), &proof).is_err() {
        let reason = "possession proof does not verify";
        let outcome = SessionOutcome::denied(reason);
        session.send(&serde_json::to_vec(&outcome)?)?;
        writeln!(out, "claim refused: {reason}")?;
        out.flush()?;
        let _ = session.close();
        return Ok(ClaimOutcome::Denied {
            reason: reason.to_string(),
        });
    }

    // A valid QR code is the permission (issue #39): a claim that proved the
    // secret is approved at once with the invitation's scopes (issue #39 step
    // 4: view, control and clipboard by default). The host shows who was
    // paired; it does not ask.
    let scope = claim_scope(peeked.permissions());

    // Approved: burn the invitation atomically now. A race lost here (another
    // claimant approved first) denies this claim without a grant.
    if let Err(error) = book.consume(&invitation_id, clock) {
        let reason = redeem_reason(&error);
        let outcome = SessionOutcome::denied(&reason);
        session.send(&serde_json::to_vec(&outcome)?)?;
        writeln!(out, "claim refused: {reason}")?;
        out.flush()?;
        let _ = session.close();
        return Ok(ClaimOutcome::Denied { reason });
    }

    // Issue the grant through the single writer and save the client, pinning
    // the static key the handshake proved the client holds.
    GrantStore::open(data_dir)?.issue_standing(
        *identity.device_id(),
        device_id,
        &name,
        scope,
        None,
        None,
    )?;
    // Tickets a phone made before it was paired this time are void: it may have
    // been revoked in between. Half a minute for clocks that disagree.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    TicketEpoch::open(data_dir)
        .and_then(|mut epoch| epoch.set(&device_id, now.saturating_sub(30)))
        .map_err(|error| CliError::Argument(error.to_string()))?;
    let mut computers = Computers::open(data_dir)?;
    let record = PeerRecord::new(
        device_id,
        *claimed.public_key.as_bytes(),
        *session.peer_static_key(),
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
        device_id,
    })
}

/// The receipt recovery flow: an already-approved device re-fetches its grant
/// receipt. No stdin prompt and no new invitation: the claimed key is the
/// authorization subject, and the handshake proves the device holds it.
fn handle_receipt(
    stream: &mut Link,
    identity: &Identity,
    keys: &StaticKeys,
    access: &mut Access,
    public_key: VerifyingKey,
    out: &mut impl Write,
) -> Result<ClaimOutcome, CliError> {
    let device_id = DeviceId::from_public_key(public_key.as_bytes());

    // The device must hold an active, unrevoked grant; refuse before the
    // handshake otherwise, with one generic reason.
    let scope = match access.authorize(&device_id) {
        Ok(grant) => crate::scope_names(grant.scope()),
        Err(_) => {
            let reason = "no active grant for this device";
            refuse(out, reason)?;
            return Ok(ClaimOutcome::Denied {
                reason: reason.to_string(),
            });
        }
    };

    let host_preface = HostPreface {
        v: PREFACE_VERSION,
        invitation: None,
    };
    write_preface(stream, &host_preface)?;

    // The receipt session is not bound to an invitation; the prologue mixes
    // zero bytes instead (SessionConfig::invitation_id stays None).
    let config = SessionConfig::new(public_key);
    let mut session = accept(identity, keys, &config, stream)?;
    writeln!(out, "verification phrase: {}", session.phrase())?;
    out.flush()?;

    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    let message: SessionMessage = serde_json::from_slice(&buffer)
        .map_err(|_| CliError::Protocol("malformed receipt message".into()))?;
    if message.r#type != "receipt" {
        return Err(CliError::Protocol("expected a receipt message".into()));
    }

    let outcome = SessionOutcome::receipt(&scope);
    session.send(&serde_json::to_vec(&outcome)?)?;
    writeln!(out, "receipt sent for {device_id}")?;
    out.flush()?;
    let _ = session.close();
    Ok(ClaimOutcome::Approved {
        name: device_id.to_string(),
        scope,
        device_id,
    })
}

/// Note a refused claim and close with no byte back: a stranger without a
/// paired key or a valid code gets silence (task rz2 step 5). The owner sees
/// the refusal in the share log; the claimant's stream closes when
/// `handle_claim` returns, with nothing written to it.
fn refuse(out: &mut impl Write, reason: &str) -> Result<(), CliError> {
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
    use std::net::{TcpListener, TcpStream};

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

    #[test]
    fn the_share_hints_are_concrete_interface_addresses_never_a_wildcard() {
        // "list every non-loopback address of the host": the QR hints are the
        // concrete interface addresses at the listen port, never 0.0.0.0 —
        // the old QR carried the wildcard listen address, which is not a route.
        let hints = interface_hints(21000);
        let expected: Vec<SocketAddr> = crate::routes::interface_addresses()
            .into_iter()
            .map(|addr| SocketAddr::from((addr, 21000)))
            .collect();
        let actual: Vec<SocketAddr> = hints
            .iter()
            .map(|hint| SocketAddr::from((hint.addr(), hint.port())))
            .collect();
        assert_eq!(actual, expected);
        for hint in &hints {
            assert!(!hint.addr().is_unspecified());
        }
    }

    #[test]
    fn a_qr_claim_grants_the_invitations_permissions() {
        // Issue #39 step 4: a new QR gives view, control and clipboard, and the
        // grant the claim writes is exactly those; switching clipboard off in
        // the share window leaves view and control.
        assert_eq!(
            claim_scope(Permissions::VIEW | Permissions::CONTROL | Permissions::CLIPBOARD),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard])
        );
        assert_eq!(
            claim_scope(Permissions::VIEW | Permissions::CONTROL),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
        );
    }

    fn share_preface(public_key: &str, invitation: Option<&str>, receipt: Option<bool>) -> Vec<u8> {
        let mut text = format!("{{\"v\":2,\"public_key\":\"{public_key}\"");
        if let Some(invitation) = invitation {
            text.push_str(&format!(",\"invitation\":\"{invitation}\""));
        }
        if let Some(receipt) = receipt {
            text.push_str(&format!(",\"receipt\":{receipt}"));
        }
        text.push('}');
        text.into_bytes()
    }

    fn share_test_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let dir = std::env::temp_dir().join(format!("rhydesk-cli-{name}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_stranger_with_an_unknown_invitation_gets_no_byte_back_on_the_share_listener() {
        // Task rz2 step 5: a claimant carrying an invitation the host never
        // issued is refused in silence - the connection closes with no byte
        // back, and the refusal lives only in the share log.
        use std::io::{Read, Write};
        let dir = share_test_dir("stranger-unknown-invite");
        let identity = Identity::generate();
        let keys = StaticKeys::generate();
        let book = InvitationBook::new();
        let clock = MonotonicClock::new();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, peer_addr) = listener.accept().unwrap();

        let key = rhydesk_core::hex_encode(identity.public_key().as_bytes());
        let preface = share_preface(&key, Some(&"ab".repeat(rhydesk_invite::ID_LEN)), None);
        client
            .write_all(&(preface.len() as u32).to_be_bytes())
            .unwrap();
        client.write_all(&preface).unwrap();

        let mut out: Vec<u8> = Vec::new();
        let outcome = handle_claim(
            Link::tcp(server),
            peer_addr,
            &identity,
            &keys,
            &book,
            &clock,
            &dir,
            &mut out,
        )
        .unwrap();
        assert!(
            matches!(outcome, ClaimOutcome::Denied { .. }),
            "an unknown invitation is denied, got {outcome:?}"
        );

        let mut buf = [0u8; 64];
        let got = client.read(&mut buf).unwrap();
        assert_eq!(got, 0, "the stranger gets no byte back");
        assert!(
            String::from_utf8_lossy(&out).contains("invitation is unknown or was cancelled"),
            "the share log names the refusal"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_receipt_stranger_gets_no_byte_back() {
        // Task rz2 step 5: a receipt request from a device with no active
        // grant is refused in silence - no byte back, the reason in the log.
        use std::io::{Read, Write};
        let dir = share_test_dir("receipt-stranger");
        let identity = Identity::generate();
        let keys = StaticKeys::generate();
        let book = InvitationBook::new();
        let clock = MonotonicClock::new();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, peer_addr) = listener.accept().unwrap();

        let key = rhydesk_core::hex_encode(identity.public_key().as_bytes());
        let preface = share_preface(&key, None, Some(true));
        client
            .write_all(&(preface.len() as u32).to_be_bytes())
            .unwrap();
        client.write_all(&preface).unwrap();

        let mut out: Vec<u8> = Vec::new();
        let outcome = handle_claim(
            Link::tcp(server),
            peer_addr,
            &identity,
            &keys,
            &book,
            &clock,
            &dir,
            &mut out,
        )
        .unwrap();
        assert!(
            matches!(outcome, ClaimOutcome::Denied { .. }),
            "a receipt stranger is denied, got {outcome:?}"
        );

        let mut buf = [0u8; 64];
        let got = client.read(&mut buf).unwrap();
        assert_eq!(got, 0, "the receipt stranger gets no byte back");
        assert!(
            String::from_utf8_lossy(&out).contains("no active grant for this device"),
            "the share log names the refusal"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
