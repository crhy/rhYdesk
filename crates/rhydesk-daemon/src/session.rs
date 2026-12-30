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

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_core::system::System;
use rhydesk_directory::{AccessError, ScopeFlag, ScopeFlags};
use rhydesk_identity::{DeviceId, VerifyingKey};
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
use rhydesk_session::ClipboardSync;
use rhydesk_session::PUMP_INTERVAL;
use rhydesk_transport::{
    accept, read_record, write_record, Link, Session, SessionConfig, TransportError,
};

use crate::attempts::{Attempt, AttemptReason};
use crate::consent::{parse_scope_names, scope_names, ConsentDecision, ConsentRequest};
use crate::hub::DaemonHub;
use crate::notify::SessionMode;
use crate::protocol::{
    clipboard_messages, clipboard_payload, endpoint_hints, hex_decode, message_kind,
    read_bounded_deadline, write_bounded, ClipboardReassembler, ConsentResult, EndpointList, Frame,
    Hello, HelloAck, InputEvent, MeshReply, MeshRequest, Observed, SessionRequest, TicketMessage,
    Warning, ENDPOINTS_MAX_BYTES, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CLIPBOARD, KIND_CONSENT,
    KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT, KIND_KEYFRAME, KIND_MESH_REPLY, KIND_MESH_REQUEST,
    KIND_OBSERVED, KIND_REQUEST, KIND_TICKET, KIND_WARNING, MESH_REQUEST_MAX_BYTES, SIDE_CLIPBOARD,
    SIDE_INPUT, SIDE_PRIORITY_CLIPBOARD, SIDE_PRIORITY_VIDEO, SIDE_VIDEO, TICKET_MESSAGE_MAX_BYTES,
    WARNING_MAX_BYTES,
};
use crate::source::{FrameSource, FrameWakeSender, InputSink, PumpWake};
use crate::ui::{HostUi, ReplaceDecision, ReplaceRequest};
use crate::DaemonError;

/// How long the handshake and the session request may block on a stream wait
/// before the peer is dropped (task rd33): streaming itself has no timeout -
/// the pump wakes on frame production and controller records, and the hub's
/// cut or the peer's close ends the watch.
const STREAM_TIMEOUT: Duration = Duration::from_millis(500);

/// The whole hello must arrive within this from the connection (task rz2 step
/// 5): a slow sender that trickles bytes is cut off, never kept alive by a
/// per-read timeout that every trickle resets.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);

/// The session's clipboard worker (issue #20): a thread that owns the host's
/// clipboard for the session, polling it and serving paste requests. Android is
/// a controller only and has no host clipboard, so there the worker is a worker
/// that does nothing and the session code does not branch on the platform.
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
pub type ClipboardWorker = ClipboardSync;

/// Start the session's clipboard worker on the host's display. `None` is the
/// daemon's own `$DISPLAY`; a test points it at a private Xvfb.
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
fn start_clipboard_worker(display: Option<&str>) -> ClipboardWorker {
    ClipboardSync::start(display.map(str::to_owned))
}

#[cfg(not(any(target_os = "windows", all(unix, not(target_os = "android")))))]
pub struct ClipboardWorker;

#[cfg(not(any(target_os = "windows", all(unix, not(target_os = "android")))))]
fn start_clipboard_worker(_: Option<&str>) -> ClipboardWorker {
    ClipboardWorker
}

#[cfg(not(any(target_os = "windows", all(unix, not(target_os = "android")))))]
impl ClipboardWorker {
    fn set_remote(&self, _text: String) {}

    fn take_local_change(&self) -> Option<String> {
        None
    }
}

/// Where a session's peer came from, for the log line (task rk3n step 7): a
/// mesh visitor arrives on a tsnet socketpair with no local address, so the hub
/// hands it the loopback sentinel (127.0.0.1:0); the log says "over the mesh"
/// rather than showing the sentinel. A LAN peer shows its real address.
fn peer_label(peer_addr: SocketAddr) -> String {
    if peer_addr.ip().is_loopback() && peer_addr.port() == 0 {
        "over the mesh".to_string()
    } else {
        peer_addr.to_string()
    }
}

/// Run one controller session to completion over `stream`.
pub fn handle_connection(
    mut stream: Link,
    peer_addr: SocketAddr,
    service_port: u16,
    hub: DaemonHub,
    ui: Arc<dyn HostUi>,
    source: Arc<dyn FrameSource>,
    sink: Arc<dyn InputSink>,
) -> Result<(), DaemonError> {
    stream.set_blocking(true)?;
    stream.set_read_timeout(Some(STREAM_TIMEOUT))?;

    // The bounded plaintext hello: the controller claims its identity key.
    // The whole hello must arrive within HELLO_DEADLINE (task rz2 step 5): a
    // slow sender is cut off, never kept alive by trickled bytes.
    let hello_deadline = Instant::now() + HELLO_DEADLINE;
    let hello_bytes = read_bounded_deadline(&mut stream, HELLO_MAX_BYTES, hello_deadline)?;
    // The deadline read leaves its own residual timeout on the stream; the
    // handshake and the session pump go back to the short poll timeout they
    // always used, so a slow link is still cut at STREAM_TIMEOUT, not at the
    // hello deadline.
    stream.set_read_timeout(Some(STREAM_TIMEOUT))?;
    // Issue #40 step 4: an address the owner blocked from the red warning is
    // refused before the handshake, for its twenty-four hours.
    if hub.is_blocked(peer_addr) {
        return refuse_attempt(
            ui.as_ref(),
            &hub,
            &mut stream,
            peer_addr,
            None,
            AttemptReason::Blocked,
            "This address is blocked",
            false,
            true,
        );
    }
    // Online mode (issue #39 step 3): with incoming connections off, nobody
    // gets in, standing or not. The record is read fresh on every connection,
    // so it works again the moment the switch is on, without pairing again.
    if !crate::notify::incoming_setting(hub.data_dir()) {
        return refuse_attempt(
            ui.as_ref(),
            &hub,
            &mut stream,
            peer_addr,
            None,
            AttemptReason::NotAccepting,
            "This computer is not accepting connections right now",
            false,
            true,
        );
    }
    let hello: Hello = serde_json::from_slice(&hello_bytes)
        .map_err(|_| DaemonError::Protocol("malformed hello".into()))?;
    if hello.v != HELLO_VERSION {
        return refuse_attempt(
            ui.as_ref(),
            &hub,
            &mut stream,
            peer_addr,
            hello.name.clone(),
            AttemptReason::WrongCredentials,
            "unsupported hello version",
            hello.probe,
            true,
        );
    }
    let key_array: [u8; 32] = match hex_decode(&hello.public_key) {
        Some(bytes) if bytes.len() == 32 => bytes
            .try_into()
            .map_err(|_| DaemonError::Protocol("malformed public key".into()))?,
        _ => {
            return refuse_attempt(
                ui.as_ref(),
                &hub,
                &mut stream,
                peer_addr,
                hello.name.clone(),
                AttemptReason::WrongCredentials,
                "malformed public key",
                hello.probe,
                true,
            )
        }
    };
    let verifying_key = match VerifyingKey::from_bytes(&key_array) {
        Ok(key) => key,
        Err(_) => {
            return refuse_attempt(
                ui.as_ref(),
                &hub,
                &mut stream,
                peer_addr,
                hello.name.clone(),
                AttemptReason::WrongCredentials,
                "malformed public key",
                hello.probe,
                true,
            )
        }
    };
    let device = DeviceId::from_public_key(&key_array);

    // Task qr4c: a probe is an online check, not an attempt. It is silent only
    // when the key belongs to a device with a live grant; a stranger who sets
    // the flag is treated as a real attempt. `show_replace` is one of the
    // owner's own devices (a live grant) really trying to connect while a
    // different device is connected: after the handshake proves its key the
    // host shows a calm line instead of the red warning (step 2). A hello that
    // only asks for a mesh key (issue #39) is not a session attempt: it takes
    // no slot, so the calm line does not catch it either.
    let live_grant = hub.authorize_fresh(&device).ok();
    // Task rz2b step 3: only a connection that did not prove a paired key
    // counts against the per-address limit. A stranger over the limit is
    // dropped with no byte back; the owner's own paired reconnects, online
    // checks and the mesh sentinel are never counted.
    if !hub.connection_allowed(peer_addr, live_grant.is_some()) {
        return Ok(());
    }
    let probe_silent = hello.probe && live_grant.is_some();
    let active = hub.active_device();
    let show_replace = active.is_some()
        && active != Some(device)
        && !probe_silent
        && !hello.mesh_only
        && live_grant.is_some();

    // One controller at a time (task rd12): a second connection is refused
    // before the handshake while any session is active. The same device
    // reconnecting after a broken line replaces its own dead session at
    // register (issue #40 step 1), so this refusal is for a stranger. A hello
    // that says "mesh key only" (issue #39) is not a session: it is served
    // without the slot, so the phone gets its key while somebody is connected.
    // Nor is the connected device itself somebody else: it dials all of the
    // host's addresses at once, and the slower ones arrive while the first is
    // served already. They go on to the handshake, which proves the key.
    // A probe (qr4c step 1) and an owner's own device asking to connect too
    // (qr4c step 2) pass through as well.
    let taken_by_another = hub.active_device().is_some_and(|active| active != device);
    if taken_by_another && !hello.mesh_only && !probe_silent && !show_replace {
        return refuse_attempt(
            ui.as_ref(),
            &hub,
            &mut stream,
            peer_addr,
            hello.name.clone(),
            AttemptReason::Busy,
            "Somebody is already connected",
            hello.probe,
            // Task rz2 step 5: the busy answer is for a device with a live
            // grant; a stranger without one gets silence instead.
            live_grant.is_none(),
        );
    }

    // The inbound grant is checked on every new session (design 06): no
    // grant, revoked or expired is refused before the handshake. The hub's
    // clock decides expiry, so injected-clock tests are consistent (rd21).
    // A controller that brings a phone's ticket (issue #39) has no grant yet:
    // it goes on to the handshake, which proves its key, and hands the ticket
    // over inside the encrypted session.
    let mut known = match hub.authorize_fresh(&device) {
        Ok(grant) => Some(grant),
        Err(AccessError::Directory(error)) => {
            return refuse_attempt(
                ui.as_ref(),
                &hub,
                &mut stream,
                peer_addr,
                hello.name.clone(),
                AttemptReason::WrongCredentials,
                &format!("access list unavailable: {error}"),
                hello.probe,
                true,
            )
        }
        Err(_) if hello.ticket => None,
        Err(error) => {
            let reason = match error {
                AccessError::Revoked(_) => AttemptReason::Revoked,
                AccessError::Expired(_) => AttemptReason::Expired,
                _ => AttemptReason::WrongCredentials,
            };
            return refuse_attempt(
                ui.as_ref(),
                &hub,
                &mut stream,
                peer_addr,
                hello.name.clone(),
                reason,
                &grant_reason(&error),
                hello.probe,
                true,
            );
        }
    };

    // Ack, then the handshake pinning exactly the claimed key. Noise XK runs
    // with the install's persistent static keys — the ones the pairing
    // invitation and the directory records pin — and the identity attestation
    // proves the controller holds the claimed key (task rd20). A duplicate of
    // the stream is kept for the hub: shutting it down unblocks the pump at
    // once, so a stop, a revoke or an expiry lands in well under 300 ms even
    // while the pump is blocked on a send over a slow link (task rd22). A
    // second duplicate feeds the session's socket watcher (task rd33), and a
    // third cuts the watcher at session end.
    let control = stream.duplicate()?;
    let mut watch = stream.duplicate()?;
    let watch_cut = stream.duplicate()?;
    // Task dp4: a fourth duplicate opens the session's side streams (input,
    // video, clipboard) on the same connection, each at its own priority.
    let mux_link = stream.duplicate()?;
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
        &SessionConfig::new(verifying_key).with_prologue_extra(stream.prologue_extra()),
        stream,
    )?;

    // Task qr4c step 1: a probe from one of the owner's devices answers what a
    // real connection answers - the ack above and the handshake just proved -
    // then closes. Nothing is recorded, nobody is warned, no session, no slot,
    // no consent. A stranger never reaches here: it has no live grant, so it is
    // refused at the hello or the grant check as a real attempt.
    if probe_silent {
        let _ = session.close();
        return Ok(());
    }

    // qr4b step 1: a mesh visitor arrives as 127.0.0.1 with port 0, so its
    // block names the device, checked now that the handshake proved the key.
    // A blocked device is refused over the encrypted session; the attempt is
    // recorded like every other refusal.
    if hub.is_device_blocked(&device) {
        let attempt = Attempt {
            time: hub.now(),
            peer: peer_addr.to_string(),
            device: Some(device),
            name: hub.known_name(&device),
            claimed: hello.name.clone(),
            reason: AttemptReason::Blocked,
            probe: false,
        };
        // qr4b step 3: the owner already answered this device - the attempt is
        // recorded, no red warning is raised.
        hub.record_attempt(&attempt);
        send_consent(
            &mut session,
            &ConsentResult::denied("This device is blocked"),
        )?;
        let _ = session.close();
        println!("denied {device}: blocked by the owner");
        return Ok(());
    }

    // Task qr4c step 2: one of the owner's own devices really trying to connect
    // while a different device is connected. The handshake proved its key, so
    // the host shows a calm line instead of the red warning. "Let it in" ends
    // the running session and serves this one; "Dismiss" keeps the running
    // session and turns this one away, recorded without a warning. A stranger
    // (no live grant) never reaches here: it is refused at the hello, red.
    if show_replace {
        let name = hub
            .known_name(&device)
            .or_else(|| hello.name.clone())
            .unwrap_or_else(|| device.to_string());
        match ui.ask_replace(&ReplaceRequest {
            name: name.clone(),
            fingerprint: device.short_fingerprint(),
        }) {
            ReplaceDecision::LetItIn => {
                hub.end_active_for_replacement();
                println!("let {name} ({device}) in: the running session ended");
            }
            ReplaceDecision::Dismiss => {
                let attempt = Attempt {
                    time: hub.now(),
                    peer: peer_addr.to_string(),
                    device: Some(device),
                    name: hub.known_name(&device),
                    claimed: hello.name.clone(),
                    reason: AttemptReason::Busy,
                    probe: false,
                };
                // The owner answered the calm line: the attempt is recorded, no
                // red warning is raised.
                hub.record_attempt(&attempt);
                send_consent(
                    &mut session,
                    &ConsentResult::denied("Somebody is already connected"),
                )?;
                let _ = session.close();
                println!("denied {name} ({device}): the running session was kept");
                return Ok(());
            }
        }
    }

    let mut buffer = Vec::new();
    let mut refused = None;
    if hello.ticket {
        session.recv(&mut buffer)?;
        if message_kind(&buffer)? != KIND_TICKET || buffer.len() > TICKET_MESSAGE_MAX_BYTES {
            return Err(DaemonError::Protocol("expected a pairing ticket".into()));
        }
        // A device that already has its grant needs no ticket: it stays unused.
        if known.is_none() {
            let message: TicketMessage = serde_json::from_slice(&buffer[1..])
                .map_err(|_| DaemonError::Protocol("malformed pairing ticket".into()))?;
            let raw = hex_decode(&message.ticket)
                .ok_or_else(|| DaemonError::Protocol("malformed pairing ticket".into()))?;
            refused = match hub.accept_ticket(&raw, &device, &message.name) {
                Ok(_) => None,
                Err(error) => {
                    // The broken line (issue #39): the same device presents
                    // the same ticket again because its first connection died
                    // after the host spent the ticket, or several of the
                    // host's addresses were tried at once and each got the
                    // ticket. The device gets in on the grant its own use
                    // already issued; another device with the ticket holds
                    // none and stays out.
                    match hub.authorize_fresh(&device) {
                        Ok(grant) => {
                            known = Some(grant);
                            None
                        }
                        Err(_) => {
                            // Issue #40 step 2: a refused ticket is a refused
                            // attempt, recorded with the name the controller
                            // claimed.
                            let reason = match error {
                                rhydesk_directory::TicketError::Expired => AttemptReason::Expired,
                                _ => AttemptReason::WrongCredentials,
                            };
                            let attempt = Attempt {
                                time: hub.now(),
                                peer: peer_addr.to_string(),
                                device: Some(device),
                                name: hub.known_name(&device),
                                claimed: Some(message.name.clone()),
                                reason,
                                probe: false,
                            };
                            let gate = hub.record_attempt(&attempt);
                            hub.raise_warning(&attempt, gate, ui.as_ref());
                            Some(error.to_string())
                        }
                    }
                }
            };
        }
    }
    if let Some(reason) = refused {
        // The controller sends its request before it reads the answer: take
        // it, so that closing does not throw the answer away.
        let _ = session.recv(&mut buffer);
        send_consent(&mut session, &ConsentResult::denied(reason.clone()))?;
        let _ = session.close();
        println!("denied {device}: {reason}");
        return Ok(());
    }
    let grant = match known {
        Some(grant) => grant,
        None => hub
            .authorize_fresh(&device)
            .map_err(|error| DaemonError::Protocol(grant_reason(&error)))?,
    };
    let stored = grant.subject_name().to_string();

    // Offer the host's reachable addresses once, right after the handshake
    // (design 04): a controller re-learns a changed address only through a
    // session it verified. Best effort — a host with no usable interface
    // offers nothing, and a failed send never fails the session.
    offer_endpoint_hints(&mut session, service_port);

    // Task dp2 step 5: tell the controller the UDP address it is seen from, so
    // the next opening can aim at the address the path actually answered on.
    // Best effort - a failed send never fails the session.
    let _ = session.send(&Observed::message(peer_addr));

    // Task dp2 step 5: open from this side too (design direct-p2p.md §5). The
    // peer is seen from its WAN address on the pairing connection, and the UDP
    // service is the same address at the service port, so the knock goes there:
    // the peer's router then has an established entry for our traffic before the
    // peer dials us, which is what a strict router waits for.
    hub.open_toward(
        &device,
        &[std::net::SocketAddr::new(peer_addr.ip(), service_port)],
    );

    // The controller's request, then the host's consent decision. A controller
    // that reports its own observed address first (dp2 step 5) has it remembered
    // as a route before the request is read. A quiet wake (WouldBlock) resumes
    // on the next call, as in the client's consent loop and the session pump.
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => {}
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
        if message_kind(&buffer)? == KIND_OBSERVED {
            if let Some(addr) = Observed::parse(&buffer) {
                hub.remember_observed(device, addr);
            }
            continue;
        }
        break;
    }
    if message_kind(&buffer)? != KIND_REQUEST {
        return Err(DaemonError::Protocol("expected a session request".into()));
    }
    let request: SessionRequest = match serde_json::from_slice(&buffer[1..]) {
        Ok(request) => request,
        Err(_) => {
            // Task rk11 step 12: the viewer asks in a form this host cannot
            // read - its computer runs a newer rhYdesk than this host. Say so in
            // plain words, naming the computer to update, instead of closing
            // silently: the denial parses on every viewer, old and new.
            let _ = send_consent(
                &mut session,
                &ConsentResult::denied(
                    "the viewer's request is in a form this host cannot read - update rhYdesk on the viewer's computer",
                ),
            );
            let _ = session.close();
            return Ok(());
        }
    };

    // Issue #5 step 4: the controller says what it is called now, inside the
    // session. A name pairing stored wrong is corrected here - in the computer
    // list and in the grant - unless the owner renamed this computer by hand, so
    // the notification and the strip say the name the device itself uses.
    let presented = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let name = match presented {
        Some(name) => hub
            .correct_names(device, name)
            .unwrap_or_else(|| stored.clone()),
        None => stored,
    };

    // Issue #5: remember what the controller runs, cleaned because it came from
    // the other side, so this host's list draws the logo of its system.
    if let Some(system) = request.system.as_ref() {
        hub.remember_system(device, system);
    }

    // Issue #39: a request that says "mesh key only" is served here, without
    // taking the session slot, so a phone paired by QR gets a key for the
    // computer it passes the host on to while another computer is connected.
    // The same rule decides who may ask and the same limit applies: only a
    // device whose own grant is live, standing and carries no `via`, and at
    // most [`crate::hub::MESH_KEYS_PER_HOUR`] keys an hour. The headscale
    // command runs on this connection's own thread - there are no frames to
    // stall, this connection exists only to fetch the key.
    if let Some(client) = request.mesh_key_for.clone() {
        let client_device = client
            .parse::<DeviceId>()
            .map_err(|_| DaemonError::Protocol("invalid client device id".into()))?;
        let reply = if !hub.is_qr_paired_phone(&device) {
            MeshReply {
                login_server: None,
                auth_key: None,
                host_addr: None,
                error: Some("not allowed".into()),
            }
        } else {
            match hub.issue_client_mesh_key(&device, &client_device, &name) {
                Ok(Some(mesh)) => MeshReply {
                    login_server: Some(mesh.login_server),
                    auth_key: Some(mesh.auth_key),
                    host_addr: Some(mesh.host_addr.to_string()),
                    error: None,
                },
                Ok(None) => MeshReply {
                    login_server: None,
                    auth_key: None,
                    host_addr: None,
                    error: Some("host has no mesh".into()),
                },
                Err(error) => MeshReply {
                    login_server: None,
                    auth_key: None,
                    host_addr: None,
                    error: Some(error.to_string()),
                },
            }
        };
        let payload = serde_json::to_vec(&reply)?;
        let mut out = Vec::with_capacity(1 + payload.len());
        out.push(KIND_MESH_REPLY);
        out.extend_from_slice(&payload);
        session.send(&out)?;
        let _ = session.close();
        println!("mesh key for {client_device} from {device} ({name})");
        return Ok(());
    }

    let negotiated = match consent_phase(
        &mut session,
        &request,
        &name,
        device,
        &hub,
        ui.as_ref(),
        control,
        peer_addr,
    )? {
        Some(negotiated) => negotiated,
        // Denied: the result was sent and the session closed inside.
        None => return Ok(()),
    };

    let granted_names = scope_names(negotiated.scope);
    // Issue #20: while clipboard holds, a worker thread owns the host's
    // clipboard for this session - it polls the desktop clipboard, serves paste
    // requests and takes the text the peer copied. Dropping it at the end stops
    // the worker and frees the selection, so the session's text does not outlive
    // the session.
    let mut clipboard = negotiated
        .scope
        .has(ScopeFlag::Clipboard)
        .then(|| start_clipboard_worker(hub.clipboard_display()));
    // Task rd44: announce the connected session. The announcement is best
    // effort: with no notifier wired (Android, Windows) it simply says
    // nothing, and the notifier itself decides whether the announcement is
    // silenced by the host's setting.
    let announced = hub.notifier().is_some_and(|notifier| {
        notifier.session_started(
            &name,
            if negotiated.scope.has(ScopeFlag::Control) {
                SessionMode::Controlling
            } else {
                SessionMode::Viewing
            },
        )
    });
    // One sign that somebody is connected is enough (rhY, 24 December 2026):
    // the strip, a dialog in the middle of the desktop, shows only when the
    // notification could not.
    if announced {
        ui.show_strip_in_app(&name, &granted_names);
    } else {
        ui.show_strip(&name, &granted_names);
    }
    println!(
        "approved {name} ({device}) from {} scope: {}",
        peer_label(peer_addr),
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
    let watcher_wake = wake_tx.clone();
    let watcher = std::thread::spawn(move || watch_stream(watch, watcher_wake));

    // Task dp4 (design direct-p2p.md §8): on a QUIC link the controller runs the
    // session's classes on separate streams of the same connection. The daemon
    // takes the two it reads from - input and clipboard - and opens a video
    // frame's stream when it sends the frame, so input rides above video and a
    // clipboard copy rides below both.
    let mut sides = if hello.mux {
        Some(Sides::new(mux_link, wake_tx.clone())?)
    } else {
        None
    };

    let mut tally = SessionTally::default();
    let outcome = pump(
        &mut session,
        &negotiated.rights,
        &device,
        &hub,
        source.as_ref(),
        sink.as_ref(),
        &mut clipboard,
        &mut sides,
        &negotiated.stop_rx,
        &negotiated.warnings_rx,
        &wake_rx,
        &mut tally,
    );
    // Issue #40 step 1: the session is dead before the slot is dropped, so a
    // reconnect from the same device in this window replaces it instead of
    // being refused as busy.
    negotiated.done.store(true, Ordering::Release);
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
    let _ = watch_cut.shutdown();
    let _ = watcher.join();
    match outcome {
        Ok(()) => println!(
            "session with {name} ({device}) ended: {} frames streamed, {} frames dropped as stale, {} input events dropped, {} ms blocked sending",
            tally.frames_streamed, tally.dropped_frames, tally.dropped_input, tally.sender_block_ms
        ),
        Err(error) => println!(
            "session with {name} ({device}) failed: {error}, {} frames streamed, {} frames dropped as stale, {} input events dropped, {} ms blocked sending",
            tally.frames_streamed, tally.dropped_frames, tally.dropped_input, tally.sender_block_ms
        ),
    }
    let _ = session.close();
    Ok(())
}

/// Send the host's endpoint hints, best effort (design 04). A host with no
/// usable interface, an over-long list or a broken stream simply offers
/// nothing; the session continues either way.
fn offer_endpoint_hints(session: &mut Session<Link>, service_port: u16) {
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
    /// Frames dropped as stale on a side-stream session (task dp4): the queue
    /// held a newer screen, so the older one was never sent.
    dropped_frames: u64,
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

/// What consent approved and the session runs with: the effective scope, the
/// rights re-evaluated on every pump pass, the hub's stop receiver, the flag
/// the session thread sets when its pump ends (issue #40 step 1), and the
/// receiver the pump drains to send the host's red warnings to the controller
/// (issue #40 step 4).
struct Negotiated {
    scope: ScopeFlags,
    rights: SessionRights,
    stop_rx: mpsc::Receiver<()>,
    done: Arc<AtomicBool>,
    warnings_rx: mpsc::Receiver<Warning>,
}

/// Ask for consent and, on approval, register the session as the one active
/// controller. Consent never writes a grant: it records only this session's
/// decision, and the grant is re-checked after the prompt returns, so a
/// revoke or expiry that landed during the prompt refuses the session
/// (task rd21). `None` means denied: the result was sent and the session
/// closed inside.
#[allow(clippy::too_many_arguments)]
fn consent_phase(
    session: &mut Session<Link>,
    request: &SessionRequest,
    name: &str,
    device: DeviceId,
    hub: &DaemonHub,
    ui: &dyn HostUi,
    stream: Link,
    peer_addr: SocketAddr,
) -> Result<Option<Negotiated>, DaemonError> {
    let requested = match parse_scope_names(&request.scope) {
        Ok(flags) => flags,
        Err(error) => {
            send_consent(session, &ConsentResult::denied(error.to_string()))?;
            let _ = session.close();
            return Ok(None);
        }
    };

    // One controller at a time, re-checked after the handshake.
    if let Some(active) = hub.active_device() {
        // The connected device a second time, its key proven: no stranger.
        if active != device {
            record_busy(hub, ui, peer_addr, device, None);
        }
        send_consent(
            session,
            &ConsentResult::denied("Somebody is already connected"),
        )?;
        let _ = session.close();
        return Ok(None);
    }

    // An unattended grant (design 06: approved locally per controller, with an
    // expiry) is served without the prompt; a standing grant (issue #39: a
    // valid QR code is the permission) is served the same way, with the
    // grant's own scope. The grant is still re-checked below and on every pump
    // pass, and the strip still shows the controller. Otherwise the host UI
    // asks; no answer within the window denies (task rd12).
    let decision = if hub.is_unattended(&device) {
        println!("unattended session for {name} ({device})");
        // An unattended grant was approved locally with Allow control, so it
        // carries clipboard like any other control session (issue #20).
        ConsentDecision::approved(ScopeFlags::from_flags([
            ScopeFlag::View,
            ScopeFlag::Control,
            ScopeFlag::Clipboard,
        ]))
    } else if let Some(grant) = hub.standing_grant(&device) {
        println!("standing session for {name} ({device})");
        ConsentDecision::approved(grant.scope())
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
    // duplicate stream lets the hub cut the session directly (task rd22), and
    // the warning channel lets the hub send the host's red warnings to this
    // controller while it is connected (issue #40 step 4).
    let (stop_tx, stop_rx) = mpsc::channel();
    let (warnings_tx, warnings_rx) = mpsc::channel();
    let done = Arc::new(AtomicBool::new(false));
    if hub
        .register(
            device,
            name.to_string(),
            stop_tx,
            stream,
            Arc::clone(&done),
            warnings_tx,
        )
        .is_err()
    {
        if hub.active_device() != Some(device) {
            record_busy(hub, ui, peer_addr, device, None);
        }
        send_consent(
            session,
            &ConsentResult::denied("Somebody is already connected"),
        )?;
        let _ = session.close();
        return Ok(None);
    }

    // Issue #5: answer the controller's question about what this host runs,
    // inside the session, so its computer list can show which system the host
    // is. Task rk11 step 12: only a controller that announced it reads the
    // answer gets one - a viewer before that field refuses the whole consent
    // (its parser denies unknown fields) and loses the session before a single
    // frame arrives.
    let mut approval = ConsentResult::approved(&scope_names(effective));
    if request.system.is_some() {
        approval.system = Some(System::local());
    }
    send_consent(session, &approval)?;
    Ok(Some(Negotiated {
        scope: effective,
        rights,
        stop_rx,
        done,
        warnings_rx,
    }))
}

/// Record a busy refusal and raise its red warning (issue #40 step 2): the
/// slot filled between the hello check and consent, or the register lost the
/// race. The name is the grant's subject name when the session got that far,
/// the hello's claim otherwise.
fn record_busy(
    hub: &DaemonHub,
    ui: &dyn HostUi,
    peer_addr: SocketAddr,
    device: DeviceId,
    name: Option<String>,
) {
    let attempt = Attempt {
        time: hub.now(),
        peer: peer_addr.to_string(),
        device: Some(device),
        name: name.or_else(|| hub.known_name(&device)),
        claimed: None,
        reason: AttemptReason::Busy,
        probe: false,
    };
    let gate = hub.record_attempt(&attempt);
    hub.raise_warning(&attempt, gate, ui);
}

/// Stream frames while View holds, apply granted input while Control holds,
/// move clipboard text while Clipboard holds, and stop on the hub's signal, the
/// peer, a fault, or a grant that no longer passes. The rights are re-evaluated
/// on every pass against the live grant: a revoke, a re-issue or an expiry
/// reaches the session at once (task rd21). Input without Control is dropped.
/// Frames larger than one transport message are cut into bounded chunks (task
/// rd22), and a stop landing mid-frame ends the send at the next chunk.
///
/// The pump never blocks on the socket (task rd33, issue #6): it waits on the
/// wake channel the frame producer and the socket watcher feed, so video is
/// paced by the capture and input is applied the moment it arrives. The wait is
/// bounded by [`PUMP_INTERVAL`], the clipboard worker's own rate, so a copy on
/// the host desktop reaches the peer without a wake of its own; every pass
/// re-checks the rights, which is what an expiry needs anyway. The first pass
/// drains the frames the handshake left queued; later passes send one frame
/// each, so a stop, a revoke and input stay responsive under load.
#[allow(clippy::too_many_arguments)]
fn pump(
    session: &mut Session<Link>,
    rights: &SessionRights,
    device: &DeviceId,
    hub: &DaemonHub,
    source: &dyn FrameSource,
    sink: &dyn InputSink,
    clipboard: &mut Option<ClipboardWorker>,
    sides: &mut Option<Sides>,
    stop_rx: &mpsc::Receiver<()>,
    warnings_rx: &mpsc::Receiver<Warning>,
    wake_rx: &mpsc::Receiver<PumpWake>,
    tally: &mut SessionTally,
) -> Result<(), DaemonError> {
    let mut message = Vec::new();
    let mut first_pass = true;
    // qr3c: a mesh key the owner's headscale issues on its own thread comes
    // back through this channel; the pump sends the reply on its next pass,
    // so the slow command never stops the session's frames.
    let (mesh_tx, mesh_rx) = mpsc::channel();
    // Task rk3b step 6: a copy over the single-message bound arrives as
    // several chunked messages; the reassembler collects them into one text.
    let mut clipboard_reassembler = ClipboardReassembler::default();
    // Whether the session held Control on the pass before this one, so a grant
    // that narrows to view only is noticed the moment it lands (issue #37).
    let mut held_control = false;
    loop {
        if stop_rx.try_recv().is_ok() {
            return Ok(());
        }

        // Re-evaluate the rights against the current grant: revoked, expired
        // or gone ends the session; a narrowed grant narrows the rights.
        let Some(scope) = live_scope(hub, rights, device) else {
            return Ok(());
        };

        // Issue #37: Control taken away while the session runs (the host
        // switched to view only) ends the input the session holds. Everything
        // pressed is released at once, so a key the controller sent before the
        // switch never stays stuck on the host.
        let control = scope.has(ScopeFlag::Control);
        if held_control && !control {
            sink.release_all();
        }
        held_control = control;

        // Issue #20: a copy on the host desktop leaves for the peer while
        // Clipboard holds. When the grant no longer carries it - the host
        // switched clipboard off mid-session - the worker is dropped, which
        // stops it and frees the selection, so the session's text does not
        // outlive the permission.
        if scope.has(ScopeFlag::Clipboard) {
            // The owner may switch clipboard on for an already-approved device
            // while the session runs (issue #20): the worker starts then.
            if clipboard.is_none() {
                *clipboard = Some(start_clipboard_worker(hub.clipboard_display()));
            }
            if let Some(text) = clipboard
                .as_ref()
                .and_then(|worker| worker.take_local_change())
            {
                match sides {
                    // Task dp4: the copy rides the lowest-priority stream, so a
                    // 20 MB clipboard never waits behind video or input.
                    Some(sides) => send_clipboard_side(sides, &text)?,
                    None => send_clipboard(session, &text)?,
                }
            }
        } else {
            clipboard.take();
        }

        // Issue #40 step 4: a refused attempt's red warning reaches the person
        // already connected, so they see who tried while they are here. The
        // hub throttles warnings per address, so draining them on every pass
        // costs nothing when nothing was refused.
        while let Ok(warning) = warnings_rx.try_recv() {
            send_warning(session, &warning)?;
        }

        // qr3c: a mesh reply the owner's headscale thread finished goes out
        // here, never on the thread that ran the command.
        while let Ok(reply) = mesh_rx.try_recv() {
            let reply_payload = serde_json::to_vec(&reply)?;
            let mut out = Vec::with_capacity(1 + reply_payload.len());
            out.push(KIND_MESH_REPLY);
            out.extend_from_slice(&reply_payload);
            session.send(&out)?;
        }

        if scope.has(ScopeFlag::View) {
            // Task dp4: on a side-stream session only the newest queued frame
            // rides out, so a frame the controller has not asked for is dropped
            // instead of written behind the ones it still waits for.
            if let Some(sides) = sides {
                send_newest_frame(sides, source, tally)?;
            } else if first_pass {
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
        // so the watcher's read ends and reports it. The wait is bounded by
        // [`PUMP_INTERVAL`] - the clipboard's own rate - so a copy on the host
        // desktop is noticed even when nothing else wakes the pump, and the
        // pass re-checks the rights either way.
        let wake = wake_rx.recv_timeout(PUMP_INTERVAL);

        // A still screen sends few frames, so the wait can be long: judge what
        // arrived by the rights of now, not by those from before the wait.
        let Some(scope) = live_scope(hub, rights, device) else {
            return Ok(());
        };

        match wake {
            Ok(PumpWake::Frame) => {
                source.serve_wake();
                continue;
            }
            // Task dp4: input and clipboard arrived on their own streams of the
            // connection, so they are applied at once and never wait behind a
            // frame the pump is still sending.
            Ok(PumpWake::Side(class, record)) => match (class, message_kind(&record)?) {
                (SIDE_INPUT, KIND_INPUT) => {
                    if scope.has(ScopeFlag::Control) {
                        let event = InputEvent::decode(&record[1..])?;
                        sink.apply(&event);
                    } else {
                        tally.dropped_input += 1;
                    }
                }
                (SIDE_CLIPBOARD, KIND_CLIPBOARD) => {
                    if let Some(worker) = clipboard.as_ref() {
                        let payload = clipboard_payload(&record)?;
                        if let Some(text) = clipboard_reassembler.push(payload) {
                            worker.set_remote(text);
                        }
                    }
                }
                (class, kind) => {
                    return Err(DaemonError::Protocol(format!(
                        "side stream {class} carried kind {kind}"
                    )));
                }
            },
            Ok(PumpWake::Record(record)) => match session.recv_record(&record, &mut message) {
                Ok(true) => {
                    let kind = message_kind(&message)?;
                    match kind {
                        // Task dp2 step 5: the controller reports the UDP address
                        // it is seen from; remember it as a route for the next
                        // opening, so the path the session answered on is aimed at
                        // again.
                        KIND_OBSERVED => {
                            if let Some(addr) = Observed::parse(&message) {
                                hub.remember_observed(*device, addr);
                            }
                        }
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
                        // Issue #20: the peer copied text. It goes to the host
                        // clipboard through the worker, never onto the pump's
                        // own thread; a session without clipboard drops it. A
                        // copy over the single-message bound arrives as several
                        // chunks (task rk3b step 6): the reassembler collects
                        // them, and the complete text is pasted once.
                        KIND_CLIPBOARD => {
                            if let Some(worker) = clipboard.as_ref() {
                                let payload = clipboard_payload(&message)?;
                                if let Some(text) = clipboard_reassembler.push(payload) {
                                    worker.set_remote(text);
                                }
                            }
                        }
                        KIND_REQUEST => {
                            return Err(DaemonError::Protocol("a session requests once".into()));
                        }
                        // Issue #17: the viewer's decoder lost a reference, so
                        // the host forces a keyframe on the next frame. The
                        // record carries no payload and never ends the session.
                        KIND_KEYFRAME => source.request_keyframe(),
                        // Issue #39: the controller asks for a single-use mesh
                        // key so it can join the owner's mesh and reach the host
                        // from any network. qr3c: only a device whose own grant
                        // is live, standing and has no `via` - a phone paired
                        // directly by QR - gets one; everybody else is refused
                        // at once with "not allowed" and no key is created.
                        KIND_MESH_REQUEST => {
                            if message.len() > MESH_REQUEST_MAX_BYTES {
                                return Err(DaemonError::Protocol("mesh request too large".into()));
                            }
                            let request: MeshRequest = serde_json::from_slice(&message[1..])?;
                            let client_device =
                                request.client.parse::<DeviceId>().map_err(|_| {
                                    DaemonError::Protocol("invalid client device id".into())
                                })?;
                            if !hub.is_qr_paired_phone(device) {
                                let reply = MeshReply {
                                    login_server: None,
                                    auth_key: None,
                                    host_addr: None,
                                    error: Some("not allowed".into()),
                                };
                                let reply_payload = serde_json::to_vec(&reply)?;
                                let mut out = Vec::with_capacity(1 + reply_payload.len());
                                out.push(KIND_MESH_REPLY);
                                out.extend_from_slice(&reply_payload);
                                session.send(&out)?;
                                continue;
                            }
                            // The headscale command runs on its own thread so
                            // the pump keeps streaming frames while it works;
                            // the reply goes out on the pump's next pass.
                            let hub_work = hub.clone();
                            let requester = *device;
                            let passed_on = client_device;
                            let reply_tx = mesh_tx.clone();
                            std::thread::spawn(move || {
                                let reply = match hub_work.issue_client_mesh_key(
                                    &requester,
                                    &passed_on,
                                    &request.name,
                                ) {
                                    Ok(Some(mesh)) => MeshReply {
                                        login_server: Some(mesh.login_server),
                                        auth_key: Some(mesh.auth_key),
                                        host_addr: Some(mesh.host_addr.to_string()),
                                        error: None,
                                    },
                                    Ok(None) => MeshReply {
                                        login_server: None,
                                        auth_key: None,
                                        host_addr: None,
                                        error: Some("host has no mesh".into()),
                                    },
                                    Err(e) => MeshReply {
                                        login_server: None,
                                        auth_key: None,
                                        host_addr: None,
                                        error: Some(e.to_string()),
                                    },
                                };
                                let _ = reply_tx.send(reply);
                            });
                        }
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
            // The bounded wait ran out: the loop re-checks the rights and the
            // clipboard. The wake channel is gone only when the session is over.
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Ok(()),
        }
    }
}

/// Send one frame in bounded chunks, ending the send at the next chunk when a
/// stop lands mid-frame (task rd22).
fn send_frame(
    session: &mut Session<Link>,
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

/// The session's side streams on a QUIC connection (task dp4, design
/// direct-p2p.md §8): the daemon reads input and clipboard off the two streams
/// the controller opened, sends clipboard on its own lowest-priority stream, and
/// opens a stream per video frame at the medium priority. A TCP connection has
/// one stream and no priorities, so a session there keeps the single stream.
struct Sides {
    /// The link frames and clipboard copies open their own streams from.
    frames: Link,
}

impl Sides {
    /// Take the streams the controller opens - input and clipboard, whenever it
    /// opens them - and read each to its end on its own thread, feeding the
    /// pump's wake channel so a key lands while a frame is still going out.
    fn new(link: Link, wake_tx: FrameWakeSender) -> Result<Self, DaemonError> {
        let frames = link.duplicate()?;
        std::thread::spawn(move || side_accept_loop(link, wake_tx));
        Ok(Self { frames })
    }
}

/// Take the controller's side streams one at a time and read each to its end.
/// The first record names the class the stream carries; a stream that never
/// arrives simply never starts, and the acceptor ends with the connection.
fn side_accept_loop(link: Link, wake_tx: FrameWakeSender) {
    loop {
        let Ok(mut stream) = link.accept_side() else {
            return;
        };
        let _ = stream.set_read_timeout(None);
        let wake = wake_tx.clone();
        std::thread::spawn(move || {
            let mut record = Vec::new();
            // The first record names the class the stream carries. The
            // controller's own duplicate arrives here too and carries nothing,
            // so its reader waits and the acceptor moves on to the next stream.
            let class = match read_record(&mut stream, &mut record) {
                Ok(len) if len > 0 => {
                    record.truncate(len);
                    let class = record[0];
                    record.drain(..1);
                    class
                }
                _ => return,
            };
            if wake.send(PumpWake::Side(class, record.clone())).is_err() {
                return;
            }
            loop {
                record.clear();
                match read_record(&mut stream, &mut record) {
                    Ok(len) if len > 0 => {
                        record.truncate(len);
                        // Every record on a side stream carries the class byte.
                        record.drain(..1);
                        if wake.send(PumpWake::Side(class, record.clone())).is_err() {
                            return;
                        }
                    }
                    _ => return,
                }
            }
        });
    }
}

/// Send the newest queued frame on its own stream and drop the older ones
/// (task dp4): a frame the controller has not asked for is already stale - the
/// screen has moved on - so the queue is drained to its newest frame rather than
/// written out in order behind the frames the viewer still waits for.
fn send_newest_frame(
    sides: &mut Sides,
    source: &dyn FrameSource,
    tally: &mut SessionTally,
) -> Result<(), DaemonError> {
    let mut newest = source.try_frame();
    while let Some(frame) = source.try_frame() {
        tally.dropped_frames += 1;
        newest = Some(frame);
    }
    match newest {
        Some(frame) => send_frame_side(sides, frame, tally),
        None => Ok(()),
    }
}

/// Send one frame on a stream of its own at the video priority (task dp4): the
/// stream ends with the frame, so a frame the viewer has not read yet is dropped
/// by the link's pacing rather than queued behind the newer ones.
fn send_frame_side(
    sides: &mut Sides,
    frame: Frame,
    tally: &mut SessionTally,
) -> Result<(), DaemonError> {
    let mut stream = sides.frames.side(SIDE_PRIORITY_VIDEO)?;
    for chunk in frame.chunks() {
        let mut record = Vec::with_capacity(1 + chunk.len());
        record.push(SIDE_VIDEO);
        record.extend_from_slice(&chunk);
        let started = Instant::now();
        write_record(&mut stream, &record)?;
        tally.sender_block_ms += u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    }
    tally.frames_streamed += 1;
    Ok(())
}

/// Send one clipboard copy on a stream of its own at the lowest priority
/// (task dp4): the copy never waits behind video or input, and a copy that is
/// still going when the next one starts is simply overtaken.
fn send_clipboard_side(sides: &mut Sides, text: &str) -> Result<(), DaemonError> {
    let mut stream = sides.frames.side(SIDE_PRIORITY_CLIPBOARD)?;
    for message in clipboard_messages(text)? {
        let mut record = Vec::with_capacity(1 + message.len());
        record.push(SIDE_CLIPBOARD);
        record.extend_from_slice(&message);
        write_record(&mut stream, &record)?;
    }
    Ok(())
}

/// The session's socket watcher (task rd33): frame the controller's records
/// off the stream duplicate and forward them to the pump, which owns the
/// Noise state. The read has no timeout of its own - the caller clears the
/// duplicate's read budget before spawning this thread, and the hub's cut or
/// the session-end cut ends it - and the end of the stream is reported as
/// [`PumpWake::End`].
fn watch_stream(mut watch: Link, wake_tx: FrameWakeSender) {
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

/// The rights against the current grant: a narrowed grant narrows them; `None`
/// (revoked, expired, gone, or nothing left) ends the session.
fn live_scope(hub: &DaemonHub, rights: &SessionRights, device: &DeviceId) -> Option<ScopeFlags> {
    let scope = rights.effective(hub.current_grant(device).ok()?.scope());
    (!scope.is_empty()).then_some(scope)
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

/// Send one copied text to the controller (issue #20, task rk3b step 6): text
/// that fits one message rides it as before, a larger one rides several chunked
/// messages up to the 1 MB total. An old peer takes the chunks as separate
/// texts (last wins) - not a silent loss; copies over the total stay local at
/// the worker, which flags them for the session bar.
fn send_clipboard(session: &mut Session<Link>, text: &str) -> Result<(), DaemonError> {
    for message in clipboard_messages(text)? {
        session.send(&message)?;
    }
    Ok(())
}

/// Send the session decision to the controller, framed with its kind byte.
fn send_consent(session: &mut Session<Link>, result: &ConsentResult) -> Result<(), DaemonError> {
    let mut message = vec![KIND_CONSENT];
    message.extend_from_slice(&serde_json::to_vec(result)?);
    session.send(&message)?;
    Ok(())
}

/// Send the host's red warning to the connected controller (issue #40 step 4):
/// who tried, from where, from what place, and why it was refused. Bounded like
/// every other message; a warning too large to ride one message is dropped -
/// the host's own screen still shows it.
fn send_warning(session: &mut Session<Link>, warning: &Warning) -> Result<(), DaemonError> {
    let mut message = vec![KIND_WARNING];
    message.extend_from_slice(&serde_json::to_vec(warning)?);
    if message.len() > WARNING_MAX_BYTES {
        return Ok(());
    }
    session.send(&message)?;
    Ok(())
}

/// Refuse a hello before the handshake.
fn refuse(stream: &mut Link, reason: &str) -> Result<(), DaemonError> {
    let ack = serde_json::to_vec(&HelloAck::refused(reason))?;
    write_bounded(stream, &ack, HELLO_MAX_BYTES)?;
    println!("hello refused: {reason}");
    Ok(())
}

/// Refuse a hello before the handshake and note the reason, then raise the
/// host's red warning when the gate says so (issue #40 steps 2 and 4): when,
/// from where, which device, the name it claimed, and why. The refusal text is
/// what the controller reads; the warning is what the host sees.
///
/// qr4b step 2: the hello runs before the handshake, so its device key and its
/// name are claims, not proof. The attempt carries no device ID and no known
/// name; the warning shows the claim as a claim. Only the post-handshake
/// refusals - [`record_busy`] and the refused ticket inside the session - may
/// use the grant's known name and offer "Revoke this device".
#[allow(clippy::too_many_arguments)]
fn refuse_attempt(
    ui: &dyn HostUi,
    hub: &DaemonHub,
    stream: &mut Link,
    peer_addr: SocketAddr,
    claimed: Option<String>,
    reason: AttemptReason,
    text: &str,
    probe: bool,
    silent: bool,
) -> Result<(), DaemonError> {
    let attempt = Attempt {
        time: hub.now(),
        peer: peer_addr.to_string(),
        device: None,
        name: None,
        claimed,
        reason,
        probe,
    };
    let gate = hub.record_attempt(&attempt);
    // qr4b step 3: a blocked address is the owner's own answer already given -
    // the attempt is recorded, but no red warning is raised for it.
    if reason != AttemptReason::Blocked {
        hub.raise_warning(&attempt, gate, ui);
    }
    if silent {
        // Task rz2 step 5: a stranger without a paired key or a valid code gets
        // no byte back — the connection simply closes. The owner still sees the
        // attempt and its warning; only the stranger's side is silent.
        return Ok(());
    }
    refuse(stream, text)
}

/// A human reason for a failed grant check.
fn grant_reason(error: &AccessError) -> String {
    match error {
        // Task rk12 step 4: a machine that arrives without its saved folder has
        // no grant, and the refusal must say in plain words what to do about
        // it, not only that something is missing.
        AccessError::NoGrant(_) => {
            "no access grant: this computer is not paired with the host yet - \
             on the host open rhYdesk and show a QR code (or run rhydesk share), \
             then here run rhydesk add with that QR"
                .to_string()
        }
        AccessError::Revoked(_) => "access revoked".to_string(),
        AccessError::Expired(_) => "access grant expired".to_string(),
        AccessError::Directory(error) => format!("access list unreadable: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::peer_label;
    use rhydesk_directory::AccessError;
    use std::net::SocketAddr;

    /// Task rk12 step 4: a machine that arrives without its saved folder is
    /// told in plain words what to do, and the words name both halves of the
    /// pairing.
    #[test]
    fn a_machine_without_a_grant_is_told_in_plain_words_what_to_do() {
        let reason = super::grant_reason(&AccessError::NoGrant(
            rhydesk_identity::DeviceId::from_public_key(&[7u8; 32]),
        ));
        assert!(
            reason.contains("no access grant"),
            "the refusal must still name the missing grant, got {reason:?}"
        );
        assert!(
            reason.contains("rhydesk share"),
            "the refusal must name the host's half, got {reason:?}"
        );
        assert!(
            reason.contains("rhydesk add"),
            "the refusal must name the controller's half, got {reason:?}"
        );
    }

    /// Task rk3n step 7: a mesh visitor (the loopback sentinel the hub hands a
    /// tsnet socketpair) logs as "over the mesh", a LAN peer as its address.
    #[test]
    fn a_mesh_visitor_logs_over_the_mesh_and_a_lan_peer_as_its_address() {
        let mesh: SocketAddr = "127.0.0.1:0".parse().unwrap();
        assert_eq!(peer_label(mesh), "over the mesh");
        let lan: SocketAddr = "192.168.1.40:51234".parse().unwrap();
        assert_eq!(peer_label(lan), "192.168.1.40:51234");
    }
}
