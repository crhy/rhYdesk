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

use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_directory::{AccessError, ScopeFlag, ScopeFlags};
use rhydesk_identity::{DeviceId, VerifyingKey};
use rhydesk_transport::{accept, read_record, Session, SessionConfig, TransportError};

use crate::consent::{parse_scope_names, scope_names, ConsentDecision, ConsentRequest};
use crate::hub::DaemonHub;
use crate::notify::SessionMode;
use crate::protocol::{
    endpoint_hints, hex_decode, message_kind, read_bounded, write_bounded, ConsentResult,
    EndpointList, Frame, Hello, HelloAck, InputEvent, SessionRequest, ENDPOINTS_MAX_BYTES,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT,
    KIND_KEYFRAME, KIND_REQUEST,
};
use crate::source::{FrameSource, FrameWakeSender, InputSink, PumpWake};
use crate::ui::HostUi;
use crate::DaemonError;

/// How long the handshake and the session request may block on a stream wait
/// before the peer is dropped (task rd33): streaming itself has no timeout -
/// the pump wakes on frame production and controller records, and the hub's
/// cut or the peer's close ends the watch.
const STREAM_TIMEOUT: Duration = Duration::from_millis(500);

/// Run one controller session to completion over `stream`.
pub fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    service_port: u16,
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
    // while the pump is blocked on a send over a slow link (task rd22). A
    // second duplicate feeds the session's socket watcher (task rd33), and a
    // third cuts the watcher at session end.
    let control = stream.try_clone()?;
    let watch = stream.try_clone()?;
    let watch_cut = stream.try_clone()?;
    // The daemon's own port, given by the caller: a mesh session arrives on a
    // tsnet socketpair, which has no local address of its own. The endpoint
    // hints name concrete addresses at this port.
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
    // Task rd44: announce the connected session. The announcement is best
    // effort: with no notifier wired (Android, Windows) it simply says
    // nothing, and the notifier itself decides whether the announcement is
    // silenced by the host's setting.
    if let Some(notifier) = hub.notifier() {
        notifier.session_started(
            &name,
            if granted.has(ScopeFlag::Control) {
                SessionMode::Controlling
            } else {
                SessionMode::Viewing
            },
        );
    }
    println!(
        "approved {name} ({device}) from {peer_addr} scope: {}",
        granted_names.join(", ")
    );

    // The pump never blocks on the socket (task rd33, issue #6): the
    // handshake's read budget ends here, the socket watcher frames the
    // controller's records off its duplicate, and the frame source signals
    // every queued frame, so the pump waits on one wake channel. Streaming
    // has no timeout of its own - the hub's cut or the peer's close ends the
    // watch. The watcher's duplicate clears the read budget itself: on
    // Windows a try_clone duplicate does not reliably inherit or observe a
    // later timeout change on the original handle (the handshake's 500 ms
    // survived into the watch and turned a quiet stream into a session
    // fault), so each handle states its own timeout. On Linux this is a
    // no-op - dup shares the timeout and there is no budget to clear.
    session.set_read_timeout(None)?;
    watch.set_read_timeout(None)?;
    let (wake_tx, wake_rx) = mpsc::channel();
    // The codec follows what this viewer decodes (H.264 on NVENC hosts).
    source.set_viewer_request(&request);
    source.set_wake(Some(wake_tx.clone()));
    let watcher = std::thread::spawn(move || watch_stream(watch, wake_tx));

    let mut tally = SessionTally::default();
    let outcome = pump(
        &mut session,
        &rights,
        &device,
        &hub,
        source.as_ref(),
        sink.as_ref(),
        &stop_rx,
        &wake_rx,
        &mut tally,
    );
    hub.unregister(&device);

    // Teardown always releases input and hides the strip, whatever ended it.
    sink.release_all();
    ui.hide_strip();
    // Task rd44: announce the disconnect whatever ended the session. The
    // notifier replaces the connected notification in place when it is set
    // to show, and closes what the indicator showed when it is off.
    if let Some(notifier) = hub.notifier() {
        notifier.session_ended(&name);
    }
    // Detach the wake sender and end the socket watcher: its read returns at
    // once and the thread joins cleanly (task rd33).
    source.set_wake(None);
    let _ = watch_cut.shutdown(Shutdown::Both);
    let _ = watcher.join();
    match outcome {
        Ok(()) => println!(
            "session with {name} ({device}) ended: {} frames streamed, {} input events dropped, {} ms blocked sending",
            tally.frames_streamed, tally.dropped_input, tally.sender_block_ms
        ),
        Err(error) => println!(
            "session with {name} ({device}) failed: {error}, {} frames streamed, {} input events dropped, {} ms blocked sending",
            tally.frames_streamed, tally.dropped_input, tally.sender_block_ms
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

/// What one session did, for its closing line (issue #34): frames streamed,
/// input dropped for want of Control, and the milliseconds the pump spent
/// blocked in the socket write - the sender's side of the queue's age.
#[derive(Default)]
struct SessionTally {
    frames_streamed: u64,
    dropped_input: u64,
    sender_block_ms: u64,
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

    // An unattended grant (design 06: approved locally per controller, with an
    // expiry) is served without the prompt; the grant is still re-checked
    // below and on every pump pass, and the strip still shows the controller.
    // Otherwise the host UI asks; no answer within the window denies (task
    // rd12).
    let decision = if hub.is_unattended(&device) {
        println!("unattended session for {name} ({device})");
        ConsentDecision::approved(ScopeFlags::from_flags([
            ScopeFlag::View,
            ScopeFlag::Control,
        ]))
    } else {
        ui.ask_consent(&ConsentRequest {
            name: name.to_string(),
            fingerprint: device.short_fingerprint(),
            requested: scope_names(requested),
        })
    };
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
///
/// The pump never blocks on the socket (task rd33, issue #6): it waits on the
/// wake channel the frame producer and the socket watcher feed, so video is
/// paced by the capture and input is applied the moment it arrives. The first
/// pass drains the frames the handshake left queued; later passes send one
/// frame each, so a stop, a revoke and input stay responsive under load.
#[allow(clippy::too_many_arguments)]
fn pump(
    session: &mut Session<TcpStream>,
    rights: &SessionRights,
    device: &DeviceId,
    hub: &DaemonHub,
    source: &dyn FrameSource,
    sink: &dyn InputSink,
    stop_rx: &mpsc::Receiver<()>,
    wake_rx: &mpsc::Receiver<PumpWake>,
    tally: &mut SessionTally,
) -> Result<(), DaemonError> {
    let mut message = Vec::new();
    let mut first_pass = true;
    // Whether the session held Control on the pass before this one, so a grant
    // that narrows to view only is noticed the moment it lands (issue #37).
    let mut held_control = false;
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

        // Issue #37: Control taken away while the session runs (the host
        // switched to view only) ends the input the session holds. Everything
        // pressed is released at once, so a key the controller sent before the
        // switch never stays stuck on the host.
        let control = scope.has(ScopeFlag::Control);
        if held_control && !control {
            sink.release_all();
        }
        held_control = control;

        if scope.has(ScopeFlag::View) {
            if first_pass {
                while let Some(frame) = source.try_frame() {
                    send_frame(session, frame, stop_rx, tally)?;
                }
            } else if let Some(frame) = source.try_frame() {
                send_frame(session, frame, stop_rx, tally)?;
            }
        }
        first_pass = false;

        // Block on the wake channel (task rd33): the frame producer's signal,
        // a controller record the socket watcher framed, or the end of the
        // stream. A hub cut reaches the watcher too: it shuts the stream down,
        // so the watcher's read ends and reports it.
        match wake_rx.recv() {
            Ok(PumpWake::Frame) => {
                source.serve_wake();
                continue;
            }
            Ok(PumpWake::Record(record)) => match session.recv_record(&record, &mut message) {
                Ok(true) => {
                    let kind = message_kind(&message)?;
                    match kind {
                        KIND_INPUT => {
                            if scope.has(ScopeFlag::Control) {
                                let event = InputEvent::decode(&message[1..])?;
                                sink.apply(&event);
                            } else {
                                // View only drops input: never accept input from
                                // a remote session that was not granted Control.
                                tally.dropped_input += 1;
                            }
                        }
                        KIND_REQUEST => {
                            return Err(DaemonError::Protocol("a session requests once".into()));
                        }
                        // Issue #17: the viewer's decoder lost a reference, so
                        // the host forces a keyframe on the next frame. The
                        // record carries no payload and never ends the session.
                        KIND_KEYFRAME => source.request_keyframe(),
                        KIND_FRAME => {
                            return Err(DaemonError::Protocol(
                                "the controller sent a frame".into(),
                            ));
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
                // A rekey control record carries no application data.
                Ok(false) => continue,
                Err(error) => return transport_fault(stop_rx, error),
            },
            Ok(PumpWake::End(error)) => return transport_fault(stop_rx, error),
            // The wake channel is gone: the session is over either way.
            Err(_) => return Ok(()),
        }
    }
}

/// Send one frame in bounded chunks, ending the send at the next chunk when a
/// stop lands mid-frame (task rd22).
fn send_frame(
    session: &mut Session<TcpStream>,
    frame: Frame,
    stop_rx: &mpsc::Receiver<()>,
    tally: &mut SessionTally,
) -> Result<(), DaemonError> {
    for chunk in frame.chunks() {
        let started = Instant::now();
        if let Err(error) = session.send(&chunk) {
            return transport_fault(stop_rx, error);
        }
        // How long the write blocked on the link (issue #34): the socket is
        // where a slow WAN shows up, apart from the queue's own age.
        tally.sender_block_ms += u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if stop_rx.try_recv().is_ok() {
            return Ok(());
        }
    }
    tally.frames_streamed += 1;
    Ok(())
}

/// The session's socket watcher (task rd33): frame the controller's records
/// off the stream duplicate and forward them to the pump, which owns the
/// Noise state. The read has no timeout of its own - the caller clears the
/// duplicate's read budget before spawning this thread, and the hub's cut or
/// the session-end cut ends it - and the end of the stream is reported as
/// [`PumpWake::End`].
fn watch_stream(mut watch: TcpStream, wake_tx: FrameWakeSender) {
    let mut record = Vec::new();
    loop {
        match read_record(&mut watch, &mut record) {
            Ok(len) => {
                record.truncate(len);
                if wake_tx.send(PumpWake::Record(record)).is_err() {
                    return;
                }
                record = Vec::new();
            }
            Err(error) => {
                let _ = wake_tx.send(PumpWake::End(error));
                return;
            }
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
