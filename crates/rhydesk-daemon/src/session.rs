//! One controller session (task rd12): hello, handshake, request, consent,
//! pump, teardown.
//!
//! The controller introduces itself with a bounded plaintext [`Hello`] before
//! the Noise handshake; the daemon pins exactly the claimed key, checks the
//! inbound grant, and only then runs the handshake — Noise XK over the
//! install's persistent static keys, whose identity attestation proves the
//! controller holds that key (task rd20). Inside the session the
//! controller requests scopes once; the host UI decides (Deny / View only /
//! Allow control, no answer within the window denies). Consent never writes a
//! grant: it records only this session's decision, and the grant is re-checked
//! after the prompt returns, so a revoke or expiry that landed during the
//! prompt refuses the session (task rd21). A running session's rights are the
//! intersection of the current grant, the client's request and the host's
//! decision, re-evaluated on every grant change and on the hub's timer for
//! expiry. Frames stream while View holds and input is applied only while
//! Control holds; the hub's stop signal, a revoked grant or an expiry ends the
//! session, and teardown always releases input, hides the strip and
//! unregisters.

use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use rhydesk_directory::{AccessError, ScopeFlag, ScopeFlags};
use rhydesk_identity::{DeviceId, VerifyingKey};
use rhydesk_transport::{accept, Session, SessionConfig, TransportError};

use crate::consent::{parse_scope_names, scope_names, ConsentRequest};
use crate::hub::DaemonHub;
use crate::protocol::{
    endpoint_hints, hex_decode, message_kind, read_bounded, write_bounded, ConsentResult,
    EndpointList, Hello, HelloAck, InputEvent, SessionRequest, ENDPOINTS_MAX_BYTES,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT,
    KIND_REQUEST,
};
use crate::source::{FrameSource, InputSink};
use crate::ui::HostUi;
use crate::DaemonError;

/// How long one stream wait blocks before the pump checks for a stop, a
/// frame or a revocation. The same budget guards the handshake: a peer that
/// stalls this long is dropped, never held.
const STREAM_TIMEOUT: Duration = Duration::from_millis(500);

/// Run one controller session to completion over `stream`.
pub fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    hub: DaemonHub,
    ui: Arc<dyn HostUi>,
    source: Arc<dyn FrameSource>,
    sink: Arc<dyn InputSink>,
) -> Result<(), DaemonError> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(STREAM_TIMEOUT))?;

    // The bounded plaintext hello: the controller claims its identity key.
    let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES)?;
    let hello: Hello = serde_json::from_slice(&hello_bytes)
        .map_err(|_| DaemonError::Protocol("malformed hello".into()))?;
    if hello.v != HELLO_VERSION {
        return refuse(&mut stream, "unsupported hello version");
    }
    let key_array: [u8; 32] = match hex_decode(&hello.public_key) {
        Some(bytes) if bytes.len() == 32 => bytes
            .try_into()
            .map_err(|_| DaemonError::Protocol("malformed public key".into()))?,
        _ => return refuse(&mut stream, "malformed public key"),
    };
    let verifying_key = match VerifyingKey::from_bytes(&key_array) {
        Ok(key) => key,
        Err(_) => return refuse(&mut stream, "malformed public key"),
    };
    let device = DeviceId::from_public_key(&key_array);

    // One controller at a time (task rd12): a second connection is refused
    // before the handshake while any session is active.
    if hub.active_device().is_some() {
        return refuse(&mut stream, "another controller is connected");
    }

    // The inbound grant is checked on every new session (design 06): no
    // grant, revoked or expired is refused before the handshake. The hub's
    // clock decides expiry, so injected-clock tests are consistent (rd21).
    let grant = match hub.authorize_fresh(&device) {
        Ok(grant) => grant,
        Err(AccessError::Directory(error)) => {
            return refuse(&mut stream, &format!("access list unavailable: {error}"))
        }
        Err(error) => return refuse(&mut stream, &grant_reason(&error)),
    };
    let name = grant.subject_name().to_string();

    // Ack, then the handshake pinning exactly the claimed key. Noise XK runs
    // with the install's persistent static keys — the ones the pairing
    // invitation and the directory records pin — and the identity attestation
    // proves the controller holds the claimed key (task rd20). A duplicate of
    // the stream is kept for the hub: shutting it down unblocks the pump at
    // once, so a stop, a revoke or an expiry lands in well under 300 ms even
    // while the pump is blocked on a send over a slow link (task rd22).
    let control = stream.try_clone()?;
    // The daemon's own port, captured before accept consumes the stream: the
    // endpoint hints name concrete addresses at this port.
    let service_port = stream.local_addr()?.port();
    write_bounded(
        &mut stream,
        &serde_json::to_vec(&HelloAck::ok())?,
        HELLO_MAX_BYTES,
    )?;
    let mut session = accept(
        hub.identity(),
        hub.static_keys(),
        &SessionConfig::new(verifying_key),
        stream,
    )?;

    // Offer the host's reachable addresses once, right after the handshake
    // (design 04): a controller re-learns a changed address only through a
    // session it verified. Best effort — a host with no usable interface
    // offers nothing, and a failed send never fails the session.
    offer_endpoint_hints(&mut session, service_port);

    // The controller's request, then the host's consent decision.
    let mut buffer = Vec::new();
    session.recv(&mut buffer)?;
    if message_kind(&buffer)? != KIND_REQUEST {
        return Err(DaemonError::Protocol("expected a session request".into()));
    }
    let request: SessionRequest = serde_json::from_slice(&buffer[1..])
        .map_err(|_| DaemonError::Protocol("malformed session request".into()))?;

    let (granted, rights, stop_rx) = match consent_phase(
        &mut session,
        &request,
        &name,
        device,
        &hub,
        ui.as_ref(),
        control,
    )? {
        Some(negotiated) => negotiated,
        // Denied: the result was sent and the session closed inside.
        None => return Ok(()),
    };

    // Show the strip, then pump until the stop signal, the peer, or a fault.
    let granted_names = scope_names(granted);
    ui.show_strip(&name, &granted_names);
    println!(
        "approved {name} ({device}) from {peer_addr} scope: {}",
        granted_names.join(", ")
    );

    let mut dropped_input = 0u64;
    let mut frames_streamed = 0u64;
    let outcome = pump(
        &mut session,
        &rights,
        &device,
        &hub,
        source.as_ref(),
        sink.as_ref(),
        &stop_rx,
        &mut dropped_input,
        &mut frames_streamed,
    );
    hub.unregister(&device);

    // Teardown always releases input and hides the strip, whatever ended it.
    sink.release_all();
    ui.hide_strip();
    match outcome {
        Ok(()) => println!(
            "session with {name} ({device}) ended: {frames_streamed} frames streamed, {dropped_input} input events dropped"
        ),
        Err(error) => println!(
            "session with {name} ({device}) failed: {error}, {frames_streamed} frames streamed, {dropped_input} input events dropped"
        ),
    }
    let _ = session.close();
    Ok(())
}

/// Send the host's endpoint hints, best effort (design 04). A host with no
/// usable interface, an over-long list or a broken stream simply offers
/// nothing; the session continues either way.
fn offer_endpoint_hints(session: &mut Session<TcpStream>, service_port: u16) {
    let hints = endpoint_hints(&crate::iface::interface_addresses(), service_port);
    if hints.is_empty() {
        return;
    }
    let Ok(encoded) = serde_json::to_vec(&EndpointList { endpoints: hints }) else {
        return;
    };
    if encoded.len() > ENDPOINTS_MAX_BYTES {
        return;
    }
    let mut message = vec![KIND_ENDPOINTS];
    message.extend_from_slice(&encoded);
    let _ = session.send(&message);
}

/// What one session may do, re-evaluated against the live grant on every
/// pump pass (task rd21): the rights are the intersection of the current
/// grant, the client's request and the host's decision.
#[derive(Clone, Copy)]
struct SessionRights {
    /// The scopes the controller asked for.
    requested: ScopeFlags,
    /// The scopes the host's consent decision approved.
    decision: ScopeFlags,
}

impl SessionRights {
    /// The rights this session has under a grant of `grant_scope`.
    fn effective(&self, grant_scope: ScopeFlags) -> ScopeFlags {
        grant_scope
            .intersect(self.requested)
            .intersect(self.decision)
    }
}

/// Ask for consent and, on approval, register the session as the one active
/// controller. Consent never writes a grant: it records only this session's
/// decision, and the grant is re-checked after the prompt returns, so a
/// revoke or expiry that landed during the prompt refuses the session
/// (task rd21). `None` means denied: the result was sent and the session
/// closed inside.
fn consent_phase(
    session: &mut Session<TcpStream>,
    request: &SessionRequest,
    name: &str,
    device: DeviceId,
    hub: &DaemonHub,
    ui: &dyn HostUi,
    stream: TcpStream,
) -> Result<Option<(ScopeFlags, SessionRights, mpsc::Receiver<()>)>, DaemonError> {
    let requested = match parse_scope_names(&request.scope) {
        Ok(flags) => flags,
        Err(error) => {
            send_consent(session, &ConsentResult::denied(error.to_string()))?;
            let _ = session.close();
            return Ok(None);
        }
    };

    // One controller at a time, re-checked after the handshake.
    if hub.active_device().is_some() {
        send_consent(
            session,
            &ConsentResult::denied("another controller is connected"),
        )?;
        let _ = session.close();
        return Ok(None);
    }

    // The host UI asks; no answer within the window denies (task rd12).
    let decision = ui.ask_consent(&ConsentRequest {
        name: name.to_string(),
        fingerprint: device.short_fingerprint(),
        requested: scope_names(requested),
    });
    if decision.is_denied() {
        let reason = decision.reason.unwrap_or_else(|| "denied".to_string());
        send_consent(session, &ConsentResult::denied(reason.clone()))?;
        let _ = session.close();
        println!("denied {name} ({device}): {reason}");
        return Ok(None);
    }

    // Re-check the grant AFTER the prompt returns (task rd21): a revoke or an
    // expiry that landed while the host was deciding refuses the session. The
    // read is fresh, so it sees writes that landed during the prompt.
    let grant = match hub.authorize_fresh(&device) {
        Ok(grant) => grant,
        Err(error) => {
            let reason = grant_reason(&error);
            send_consent(session, &ConsentResult::denied(reason.clone()))?;
            let _ = session.close();
            println!("denied {name} ({device}): {reason}");
            return Ok(None);
        }
    };

    // Session rights: grant ∩ request ∩ decision. Nothing in common denies.
    let rights = SessionRights {
        requested,
        decision: decision.scope,
    };
    let effective = rights.effective(grant.scope());
    if effective.is_empty() {
        send_consent(session, &ConsentResult::denied("no shared permission"))?;
        let _ = session.close();
        println!("denied {name} ({device}): no shared permission");
        return Ok(None);
    }

    // Register before the approval is sent, so a revoke landing during the
    // prompt can never be approved into a session nobody is watching. The
    // duplicate stream lets the hub cut the session directly (task rd22).
    let (stop_tx, stop_rx) = mpsc::channel();
    if hub
        .register(device, name.to_string(), stop_tx, stream)
        .is_err()
    {
        send_consent(
            session,
            &ConsentResult::denied("another controller is connected"),
        )?;
        let _ = session.close();
        return Ok(None);
    }

    send_consent(session, &ConsentResult::approved(&scope_names(effective)))?;
    Ok(Some((effective, rights, stop_rx)))
}

/// Stream frames while View holds, apply granted input while Control holds,
/// and stop on the hub's signal, the peer's close, a fault, or a grant that
/// no longer passes. The rights are re-evaluated on every pass against the
/// live grant: a revoke, a re-issue or an expiry reaches the session at once
/// (task rd21). Input without Control is dropped. Frames larger than one
/// transport message are cut into bounded chunks (task rd22), and a stop
/// landing mid-frame ends the send at the next chunk.
#[allow(clippy::too_many_arguments)]
fn pump(
    session: &mut Session<TcpStream>,
    rights: &SessionRights,
    device: &DeviceId,
    hub: &DaemonHub,
    source: &dyn FrameSource,
    sink: &dyn InputSink,
    stop_rx: &mpsc::Receiver<()>,
    dropped_input: &mut u64,
    frames_streamed: &mut u64,
) -> Result<(), DaemonError> {
    loop {
        if stop_rx.try_recv().is_ok() {
            return Ok(());
        }

        // Re-evaluate the rights against the current grant: revoked, expired
        // or gone ends the session; a narrowed grant narrows the rights.
        let scope = match hub.current_grant(device) {
            Ok(grant) => rights.effective(grant.scope()),
            Err(_) => return Ok(()),
        };
        if scope.is_empty() {
            return Ok(());
        }

        if scope.has(ScopeFlag::View) {
            while let Some(frame) = source.try_frame() {
                for chunk in frame.chunks() {
                    if let Err(error) = session.send(&chunk) {
                        return transport_fault(stop_rx, error);
                    }
                    if stop_rx.try_recv().is_ok() {
                        return Ok(());
                    }
                }
                *frames_streamed += 1;
            }
        }

        let mut message = Vec::new();
        match session.recv(&mut message) {
            Ok(()) => {
                let kind = message_kind(&message)?;
                match kind {
                    KIND_INPUT => {
                        if scope.has(ScopeFlag::Control) {
                            let event = InputEvent::decode(&message[1..])?;
                            sink.apply(&event);
                        } else {
                            // View only drops input: never accept input from
                            // a remote session that was not granted Control.
                            *dropped_input += 1;
                        }
                    }
                    KIND_REQUEST => {
                        return Err(DaemonError::Protocol("a session requests once".into()));
                    }
                    KIND_FRAME => {
                        return Err(DaemonError::Protocol("the controller sent a frame".into()));
                    }
                    KIND_CONSENT => {
                        return Err(DaemonError::Protocol(
                            "the controller sent a consent".into(),
                        ));
                    }
                    other => {
                        return Err(DaemonError::Protocol(format!(
                            "unknown message kind {other}"
                        )));
                    }
                }
            }
            Err(TransportError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return transport_fault(stop_rx, error),
        }
    }
}

/// A transport fault ends the session. When the hub cut the stream (stop,
/// revoke or expiry, task rd22) the fault is the intended close, not a
/// failure: the stop signal says so, and the session ends cleanly.
fn transport_fault(stop_rx: &mpsc::Receiver<()>, error: TransportError) -> Result<(), DaemonError> {
    match error {
        TransportError::Closed => Ok(()),
        _ if stop_rx.try_recv().is_ok() => Ok(()),
        other => Err(other.into()),
    }
}

/// Send the session decision to the controller, framed with its kind byte.
fn send_consent(
    session: &mut Session<TcpStream>,
    result: &ConsentResult,
) -> Result<(), DaemonError> {
    let mut message = vec![KIND_CONSENT];
    message.extend_from_slice(&serde_json::to_vec(result)?);
    session.send(&message)?;
    Ok(())
}

/// Refuse a hello before the handshake and note the reason.
fn refuse(stream: &mut TcpStream, reason: &str) -> Result<(), DaemonError> {
    let ack = serde_json::to_vec(&HelloAck::refused(reason))?;
    write_bounded(stream, &ack, HELLO_MAX_BYTES)?;
    println!("hello refused: {reason}");
    Ok(())
}

/// A human reason for a failed grant check.
fn grant_reason(error: &AccessError) -> String {
    match error {
        AccessError::NoGrant(_) => "no access grant: pair this computer first".to_string(),
        AccessError::Revoked(_) => "access revoked".to_string(),
        AccessError::Expired(_) => "access grant expired".to_string(),
        AccessError::Directory(error) => format!("access list unreadable: {error}"),
    }
}
