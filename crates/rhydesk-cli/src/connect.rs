//! Client side of a live session: `rhydesk connect <name>` (task rd12; the real
//! window viewer landed in task rd22; the route resolver landed in task rd24).
//!
//! The resolve-race-handshake-consent flow itself lives in the portable core
//! ([`rhydesk_core::client::establish`], task rd26) so the Flutter FFI bridge
//! runs it in process. This file is the CLI orchestration: load the identity,
//! establish the session through the core, then prefer the window viewer, which
//! decodes and shows the host's frames and forwards keyboard and mouse input;
//! when no X display answers it falls back to the terminal viewer, which reports
//! frame statistics and forwards typed text so a headless client still works.

use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr};
#[cfg(all(unix, not(target_os = "android")))]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use rhydesk_core::client::{self, ClientOptions};
use rhydesk_core::CoreError;
use rhydesk_daemon::protocol::{message_kind, Frame, InputEvent, KIND_FRAME, KIND_INPUT};
use rhydesk_directory::{Computers, PeerRecord};
use rhydesk_identity::Identity;
use rhydesk_meeting::client::{system_clock, MeetingClient, Refresh};
use rhydesk_transport::{Link, Session, StaticKeys, TransportError};
use zeroize::Zeroize;

#[cfg(all(unix, not(target_os = "android")))]
use crate::viewer;
use crate::{load_identity, CliError};

/// The peer resolution the status probe and the access commands share.
pub(crate) use rhydesk_core::client::select_peer;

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

/// The candidates from the peer's meeting note (design direct-p2p.md §6.4):
/// while the meeting setting is on, look for the peer's sealed note in the DHT
/// and return the addresses it carries, within sixteen seconds. Empty while the
/// setting is off, or when no note of the peer was found.
fn meeting_candidates(
    data_dir: &Path,
    identity: &Identity,
    secret: &[u8; 32],
    record: &PeerRecord,
    port: u16,
) -> Vec<SocketAddr> {
    if !rhydesk_core::router::meeting(data_dir) {
        return Vec::new();
    }
    let shared = x25519_dalek::StaticSecret::from(*secret)
        .diffie_hellman(&x25519_dalek::PublicKey::from(*record.static_key()))
        .to_bytes();
    let local_id = identity.device_id().as_bytes().to_vec();
    let peer_id = record.device_id().as_bytes().to_vec();
    let routers = rhydesk_meeting::client::routers();
    eprintln!(
        "meeting: looking for {} under {} routers",
        record.device_id(),
        routers.len()
    );
    let handle = std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return Vec::new(),
        };
        runtime.block_on(async move {
            let socket = match tokio::net::UdpSocket::bind("0.0.0.0:0").await {
                Ok(socket) => socket,
                Err(_) => return Vec::new(),
            };
            let mut client = match MeetingClient::bind(
                socket,
                &rhydesk_meeting::client::routers(),
                system_clock(),
            ) {
                Ok(client) => client,
                Err(_) => return Vec::new(),
            };
            // Warm the client first, so the outside address the DHT nodes agree
            // on is known before the first note goes out: the peer's knock then
            // reaches this computer from outside its own router at once.
            let external0 = client.warm().await;
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let runner = tokio::spawn(async move { client.run(rx).await });
            // Two refreshes. The first learns the peer's candidates; the second
            // republishes our note with the outside address beside the interface
            // addresses, in case the first went out before the vote agreed.
            let mut external: Option<IpAddr> = external0;
            let mut found: Vec<SocketAddr> = Vec::new();
            for budget in [8u64, 8] {
                let mut own: Vec<SocketAddr> = rhydesk_core::iface::interface_addresses()
                    .iter()
                    .map(|ip| SocketAddr::new(*ip, port))
                    .collect();
                if let Some(addr) = external {
                    let candidate = SocketAddr::new(addr, port);
                    if !own.contains(&candidate) {
                        own.push(candidate);
                    }
                }
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                let command = Refresh {
                    shared,
                    local_id: local_id.clone(),
                    peer_id: peer_id.clone(),
                    candidates: own,
                    now_secs,
                    reply: reply_tx,
                };
                if tx.send(command).await.is_err() {
                    break;
                }
                if let Ok(Ok(refreshed)) =
                    tokio::time::timeout(Duration::from_secs(budget), reply_rx).await
                {
                    if external.is_none() {
                        external = refreshed.external;
                    }
                    if !refreshed.candidates.is_empty() {
                        found = refreshed.candidates;
                    }
                }
            }
            runner.abort();
            found
        })
    });
    handle.join().unwrap_or_default()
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

    // Task dp5: while the meeting setting is on, look for the peer's sealed note
    // in the DHT and race its candidates beside the remembered routes, so a pair
    // that lost each other's address finds it again. Empty while it is off.
    let meeting = match client::select_peer(&computers, &options.name) {
        Ok(record) => meeting_candidates(
            data_dir,
            &identity,
            keys.secret(),
            &record,
            options.port.unwrap_or(rhydesk_core::DEFAULT_PORT),
        ),
        Err(_) => Vec::new(),
    };
    if !meeting.is_empty() {
        eprintln!(
            "meeting: the note carried {} candidates: {meeting:?}",
            meeting.len()
        );
    }

    // Task rz2 step 6: when the host cannot be reached, a normal person gets a
    // plain sentence, not a socket error. The technical detail still follows on
    // stderr from `main`. The whole attempt — remembered addresses, then the
    // ones in the list — is raced for a few seconds, so the sentence arrives
    // well inside the eight-second budget.
    let mut established = match client::establish(
        &mut computers,
        &identity,
        &keys,
        // Issue #33: advertise this machine's display rate and size so the
        // host can pace its capture; best effort, absent when it does not say.
        {
            #[cfg(all(unix, not(target_os = "android")))]
            let display = rhydesk_session::display_info(None);
            #[cfg(not(all(unix, not(target_os = "android"))))]
            let display = None;
            ClientOptions {
                name: options.name.clone(),
                host: options.host,
                port: options.port,
                rate_hz: display.map(|(rate, _, _)| rate),
                width: display.map(|(_, width, _)| width),
                height: display.map(|(_, _, height)| height),
                i444: true,
                // Issue #39: the CLI has no ticket of its own; the host names
                // the device by its fingerprint when the name is empty.
                ticket: None,
                // Issue #5 step 4: say what this install is called inside the
                // session, so a host that stored a wrong name at pairing corrects
                // it at this connection.
                self_name: crate::claimant_name(data_dir),
                mesh_join: None,
                meeting,
            }
        },
        // The CLI prints nothing while connecting; the phases are for the
        // app's session screen, which drives the flow through the FFI bridge.
        &mut |_| {},
    ) {
        Ok(established) => established,
        Err(error) => {
            writeln!(
                out,
                "Could not reach {}. It may be off or asleep, or its router is not forwarding the connection.",
                options.name
            )?;
            out.flush()?;
            return Err(error.into());
        }
    };

    writeln!(
        out,
        "connected to {} ({}), scope: {}, route: {}",
        established.alias,
        established.device_id,
        established.granted.join(", "),
        established.route
    )?;

    // The window viewer decodes and shows the host's frames over X11 and is a
    // Unix-only convenience; everywhere else, and wherever it cannot open a
    // display, the headless terminal viewer runs. Clipboard text follows the
    // session's grant (issue #20): the window viewer owns a clipboard worker on
    // this computer's display, the terminal viewer has no desktop to own one.
    #[cfg(all(unix, not(target_os = "android")))]
    let frames = if let Ok(mut window) = viewer::Window::open(None) {
        // Task dp4 (design direct-p2p.md §8): on a QUIC connection the session's
        // classes run on separate streams - input on the highest priority, one
        // stream per video frame, clipboard on the lowest - so a key never waits
        // behind a frame and a 20 MB copy never delays input. A TCP connection
        // has one stream and keeps the present behaviour.
        let mut sides = if established.viewer_stream.as_quic().is_some() {
            Some(viewer::ViewerSides::open(&established.viewer_stream)?)
        } else {
            None
        };
        // A QUIC connection has no socket of its own: the reader thread's pipe
        // wakes the poll loop instead (task dp4).
        let session_fd = established
            .viewer_stream
            .as_tcp()
            .map_or(-1, |tcp| tcp.as_raw_fd());
        window.pump(
            &mut established.session,
            session_fd,
            established.control,
            options.save_frame.as_deref(),
            established.clipboard,
            sides.as_mut(),
        )?
    } else {
        terminal_fallback(&mut established.session, options, out)?
    };
    #[cfg(not(all(unix, not(target_os = "android"))))]
    let frames = terminal_fallback(&mut established.session, options, out)?;

    writeln!(out, "session ended: {frames} frames received")?;
    out.flush()?;
    let _ = established.session.close();
    Ok(())
}

/// The headless fallback: warn that --save-frame needs the window viewer,
/// explain the terminal viewer, then pump stdin lines until the session ends.
fn terminal_fallback(
    session: &mut Session<Link>,
    options: &ConnectOptions,
    out: &mut impl Write,
) -> Result<u64, CliError> {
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
    terminal_viewer(session, out)
}

/// The headless fallback viewer: forward stdin lines as text input and print
/// frame statistics until the session ends. Returns how many frames arrived.
fn terminal_viewer(session: &mut Session<Link>, out: &mut impl Write) -> Result<u64, CliError> {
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

/// Map a core protocol error into a CLI error.
pub(crate) fn session_error(error: CoreError) -> CliError {
    match error {
        CoreError::Io(io) => CliError::Io(io),
        other => CliError::Protocol(other.to_string()),
    }
}
