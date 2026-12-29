//! Task dp4 (design direct-p2p.md §8): on a QUIC connection the session's
//! classes run on separate streams, so a key never waits behind a frame and a
//! clipboard copy never waits behind input. These tests run the rule against a
//! real hub on loopback and compare it with the single stream task dp1 ran: the
//! same backlog of frames, the same keystroke, and the number of frames the
//! keystroke had to wait for.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::desktop::DesktopFrameSource;
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::protocol::{
    hex_encode, ClipboardReassembler, ConsentResult, Frame, FrameAssembler, Hello, HelloAck,
    InputEvent, SessionRequest, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CLIPBOARD, KIND_CONSENT,
    KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT, KIND_OBSERVED, KIND_REQUEST, SIDE_CLIPBOARD,
    SIDE_INPUT, SIDE_PRIORITY_INPUT, SIDE_VIDEO,
};
use rhydesk_daemon::source::InputSink;
use rhydesk_daemon::ui::HostUi;
use rhydesk_directory::{Computers, GrantStore, PeerRecord, Platform, ScopeFlag, ScopeFlags};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_transport::{
    connect, read_record, write_record, Link, Session, SessionConfig, StaticKeys, TransportError,
};

/// The backlog every run pushes: eight frames of 400 kB each, the queue's own
/// depth, so the pump is busy writing video while the keystroke is sent.
const BACKLOG_FRAMES: u32 = 8;
const FRAME_BYTES: usize = 400_000;

/// The clipboard copy the second run sends: 20 MB, past the 1 MB single-copy
/// bound, so it rides several chunked messages on its own stream.
const COPY_BYTES: usize = 20 * 1024 * 1024;

/// A key that must land while frames are still going out.
#[test]
fn input_rides_its_own_stream_while_a_frame_is_still_going_out() {
    let mux = run_backlog(Route::Mux);
    let legacy = run_backlog(Route::Legacy);
    let tcp = run_backlog(Route::Tcp);
    println!(
        "key waited for {mux} frames on a muxed QUIC link, {legacy} on the stream a viewer \
         that never announced mux uses, {tcp} on TCP"
    );
    assert!(
        mux < BACKLOG_FRAMES as usize,
        "the key waited for all {mux} frames on QUIC; input must ride above video"
    );
    assert!(
        mux <= legacy,
        "a muxed key waited for {mux} frames, the single stream for {legacy}; the side stream must not lose"
    );
    assert!(
        mux <= tcp,
        "a muxed key waited for {mux} frames, TCP for {tcp}; the side stream must not lose"
    );
}

/// The three routes the rule covers: a controller that announced mux, a QUIC
/// controller that never announced it (the viewer task dp1 shipped), and TCP,
/// where muxing is never offered.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Route {
    Mux,
    Legacy,
    Tcp,
}

/// One run of the backlog: push the frames, send one keystroke on the input
/// stream (QUIC) or the session stream (TCP), and count how many frames had
/// arrived by the time the host applied the key.
fn run_backlog(route: Route) -> usize {
    let dir = temp_dir("mux-backlog");
    let host = Identity::generate();
    let host_key: VerifyingKey = host.public_key();
    let host_keys = StaticKeys::generate();
    let controller = Identity::generate();
    let controller_keys = StaticKeys::generate();

    GrantStore::open(&dir)
        .unwrap()
        .issue(
            *host.device_id(),
            *controller.device_id(),
            "Mux harness",
            view_and_control(),
            None,
        )
        .unwrap();
    pair(&dir, &controller, &controller_keys, "Mux harness");

    let source = Arc::new(DesktopFrameSource::new());
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(RecordingSink { tx });
    let (hub, addr) = spawn_hub(
        &dir,
        host,
        &host_keys,
        Arc::clone(&source),
        Arc::new(ApprovingUi),
        sink,
    );

    let (mut session, viewer) = establish(
        &addr,
        &controller,
        &controller_keys,
        host_key,
        host_keys.public(),
        route,
    );
    let consent = wait_consent(&mut session);
    assert!(
        consent.is_approved(),
        "consent was denied: {:?}",
        consent.reason
    );
    // The drain below polls the session, so its read waits only briefly.
    if route != Route::Mux {
        session
            .set_read_timeout(Some(Duration::from_millis(20)))
            .expect("the read timeout sets");
    }

    // The producer starts once the pump is live: frames pushed during the
    // handshake would age out of the queue before the pump drains them.
    let producer = {
        let source = Arc::clone(&source);
        std::thread::spawn(move || {
            for seq in 0..BACKLOG_FRAMES {
                source.push(Frame::new(
                    seq,
                    u64::from(seq) * 33,
                    640,
                    480,
                    vec![0x5A; FRAME_BYTES],
                ));
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    // The controller drains video slowly, the way a constrained link does: the
    // pump stays busy writing frames while the keystroke is in flight. Only a
    // muxed link has side streams to take; the other two routes carry video on
    // the session stream the wait loop below drains.
    let arrived = Arc::new(AtomicUsize::new(0));
    let draining = Arc::new(AtomicBool::new(true));
    let counter = Arc::clone(&arrived);
    let stop = Arc::clone(&draining);
    let reader_thread = (route == Route::Mux).then(|| {
        let reader = viewer.duplicate().expect("the reader's stream opens");
        std::thread::spawn(move || {
            let mut record = Vec::new();
            let mut assembler = FrameAssembler::new();
            while stop.load(Ordering::Relaxed) {
                let Ok(mut stream) = reader.accept_side() else {
                    break;
                };
                // The first record names the class; video frames follow.
                if read_record(&mut stream, &mut record).is_err() {
                    break;
                }
                record.truncate(record.len());
                if record.is_empty() || record[0] != SIDE_VIDEO {
                    continue;
                }
                record.drain(..1);
                while let Ok(len) = read_record(&mut stream, &mut record) {
                    record.truncate(len);
                    record.drain(..1);
                    if assembler.feed(&record).ok().flatten().is_some() {
                        counter.fetch_add(1, Ordering::Relaxed);
                    }
                    // A slow drain, so the backlog is still on the wire when the key
                    // is sent: this is what a 2 Mbit/s link does to a 400 kB frame.
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        })
    });

    let mut input = if route == Route::Mux {
        Some(
            viewer
                .side(SIDE_PRIORITY_INPUT)
                .expect("the input stream opens"),
        )
    } else {
        None
    };
    let event = InputEvent::PointerMove { x: 7, y: 9 };
    let mut message = vec![KIND_INPUT];
    message.extend_from_slice(&serde_json::to_vec(&event).unwrap());
    let started = Instant::now();
    match input.as_mut() {
        Some(stream) => {
            let mut record = Vec::with_capacity(1 + message.len());
            record.push(SIDE_INPUT);
            record.extend_from_slice(&message);
            write_record(stream, &record).expect("the input is sent");
        }
        None => session.send(&message).expect("the input is sent"),
    }

    let mut applied = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied.is_none() {
        assert!(
            Instant::now() < deadline,
            "the key never reached the host on a {route:?} link"
        );
        if let Ok(applied_event) = rx.try_recv() {
            applied = Some(applied_event);
            continue;
        }
        // On the single stream frames and the key share one pipe, so the
        // controller must drain the session or the host's writes block on the
        // link's flow control and the key waits behind the whole backlog.
        if route != Route::Mux {
            let mut buffer = Vec::new();
            match session.recv(&mut buffer) {
                Ok(()) => {
                    if buffer.first() == Some(&KIND_FRAME) {
                        arrived.fetch_add(1, Ordering::Relaxed);
                    }
                }
                // The wait ran out with nothing to read: keep polling.
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let elapsed = started.elapsed();
    let frames_at_key = arrived.load(Ordering::Relaxed);
    println!("key applied in {elapsed:?} after {frames_at_key} of {BACKLOG_FRAMES} frames arrived");
    assert_eq!(applied, Some(event));

    draining.store(false, Ordering::Relaxed);
    if let Some(thread) = reader_thread {
        let _ = thread.join();
    }
    let _ = producer.join();
    let _ = session.close();
    hub.stop();
    cleanup(&dir);
    frames_at_key
}

/// A 20 MB copy on the clipboard stream never delays a keystroke: the copy rides
/// the lowest priority and the key rides the highest, so the key lands while the
/// copy is still going.
#[test]
fn a_twenty_megabyte_copy_does_not_delay_a_keystroke() {
    let dir = temp_dir("mux-clipboard");
    let host = Identity::generate();
    let host_key: VerifyingKey = host.public_key();
    let host_keys = StaticKeys::generate();
    let controller = Identity::generate();
    let controller_keys = StaticKeys::generate();

    GrantStore::open(&dir)
        .unwrap()
        .issue(
            *host.device_id(),
            *controller.device_id(),
            "Mux clipboard",
            view_and_control(),
            None,
        )
        .unwrap();
    pair(&dir, &controller, &controller_keys, "Mux clipboard");

    let source = Arc::new(DesktopFrameSource::new());
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(RecordingSink { tx });
    let (hub, addr) = spawn_hub(
        &dir,
        host,
        &host_keys,
        Arc::clone(&source),
        Arc::new(ApprovingUi),
        sink,
    );

    let (mut session, viewer) = establish(
        &addr,
        &controller,
        &controller_keys,
        host_key,
        host_keys.public(),
        Route::Mux,
    );
    let consent = wait_consent(&mut session);
    assert!(consent.is_approved());

    let mut input = viewer
        .side(SIDE_PRIORITY_INPUT)
        .expect("the input stream opens");
    let mut clipboard = viewer
        .side(rhydesk_daemon::protocol::SIDE_PRIORITY_CLIPBOARD)
        .expect("the clipboard stream opens");

    // The copy leaves first and keeps going: 20 MB in chunks past the single
    // message bound, on the lowest priority stream.
    let copy_started = Instant::now();
    let chunk = vec![b'x'; 60_000];
    let mut sent = 0usize;
    while sent < COPY_BYTES {
        let mut message = vec![KIND_CLIPBOARD];
        message.extend_from_slice(&chunk[..(COPY_BYTES - sent).min(chunk.len())]);
        let mut record = Vec::with_capacity(1 + message.len());
        record.push(SIDE_CLIPBOARD);
        record.extend_from_slice(&message);
        write_record(&mut clipboard, &record).expect("the copy is sent");
        sent += message.len() - 1;
    }
    let copy_ms = copy_started.elapsed().as_millis();

    // A keystroke during the copy: it must land promptly even though 20 MB are
    // still on the wire.
    let event = InputEvent::Text { text: "a".into() };
    let mut message = vec![KIND_INPUT];
    message.extend_from_slice(&serde_json::to_vec(&event).unwrap());
    let started = Instant::now();
    let mut record = Vec::with_capacity(1 + message.len());
    record.push(SIDE_INPUT);
    record.extend_from_slice(&message);
    write_record(&mut input, &record).expect("the input is sent");

    let mut applied = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while applied.is_none() {
        assert!(
            Instant::now() < deadline,
            "the keystroke took over 5 s while a 20 MB copy was in flight"
        );
        if let Ok(applied_event) = rx.try_recv() {
            applied = Some(applied_event);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let latency = started.elapsed();
    println!("key landed in {latency:?} while a {COPY_BYTES} byte copy took {copy_ms} ms");
    assert_eq!(applied, Some(event));
    // The copy itself must finish: the lowest priority never means never.
    assert!(copy_ms < 20_000, "the 20 MB copy took {copy_ms} ms");

    let _ = session.close();
    hub.stop();
    cleanup(&dir);
}

fn view_and_control() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
}

/// A UI that always approves view and control.
struct ApprovingUi;

impl HostUi for ApprovingUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        ConsentDecision::approved(view_and_control())
    }

    fn show_strip(&self, _name: &str, _scope: &[String]) {}

    fn hide_strip(&self) {}
}

/// A sink that reports applied input over a channel.
struct RecordingSink {
    tx: mpsc::Sender<InputEvent>,
}

impl InputSink for RecordingSink {
    fn apply(&self, event: &InputEvent) {
        let _ = self.tx.send(event.clone());
    }

    fn release_all(&self) {}
}

/// Start a hub on an ephemeral port with the given UI and sink; returns the hub
/// and the loopback address to dial. The hub listens on UDP at the same port, so
/// a QUIC controller can reach it there.
fn spawn_hub(
    dir: &Path,
    identity: Identity,
    keys: &StaticKeys,
    source: Arc<DesktopFrameSource>,
    ui: Arc<dyn HostUi>,
    sink: Arc<dyn InputSink>,
) -> (DaemonHub, SocketAddr) {
    let hub = DaemonHub::new(
        identity,
        StaticKeys::from_secret_bytes(*keys.secret()),
        dir.to_path_buf(),
    );
    let listener = DaemonHub::bind(0).unwrap();
    let mut addr = listener.local_addr().unwrap();
    addr.set_ip(Ipv4Addr::LOCALHOST.into());
    let thread_hub = hub.clone();
    std::thread::spawn(move || {
        let _ = thread_hub.run(listener, ui, source, sink);
    });
    (hub, addr)
}

/// Pair the controller in the host's computer list: the pair's pinned static
/// key gives the host's knock filter its one key (design direct-p2p.md §3), so
/// the controller's knock passes and the QUIC way opens.
fn pair(dir: &Path, controller: &Identity, controller_keys: &StaticKeys, name: &str) {
    Computers::open(dir.to_path_buf())
        .unwrap()
        .add(PeerRecord::new(
            *controller.device_id(),
            *controller.public_key().as_bytes(),
            *controller_keys.public(),
            name,
            name,
            Platform::Linux,
        ))
        .unwrap();
}

/// Knock the host on the socket the QUIC dial then uses (design §5): the pair's
/// key from the host's list, sent while the listener binds, so the knock filter
/// marks the source and the QUIC Initial passes it.
fn knock_and_dial(addr: &SocketAddr, controller_keys: &StaticKeys, host_static: &[u8; 32]) -> Link {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("the socket binds");
    let source = socket.local_addr().expect("the source is known");
    let key = rhydesk_quic::KnockKey::from_statics(controller_keys.secret(), host_static);
    let mut nonce = [0u8; 12];
    nonce[..4].copy_from_slice(&0u32.to_be_bytes());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let knock_socket = socket.try_clone().expect("the knock socket clones");
    let knock = rhydesk_quic::knock::build_knock(&key, source, stamp, nonce);
    let target = *addr;
    std::thread::spawn(move || {
        for _ in 0..50 {
            if knock_socket.send_to(&knock, target).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    Link::quic(rhydesk_quic::dial_on_socket(*addr, socket).expect("the QUIC connection opens"))
}

/// Connect a controller on the route: hello (with `mux` on a muxing QUIC
/// controller only), ack, handshake pinning the hub's static key, request, and
/// the consent result. Returns the session and a stream of the same connection
/// for the side streams.
fn establish(
    addr: &SocketAddr,
    controller: &Identity,
    controller_keys: &StaticKeys,
    host_key: VerifyingKey,
    host_static: &[u8; 32],
    route: Route,
) -> (Session<Link>, Link) {
    let mut stream = match route {
        Route::Tcp => Link::tcp(TcpStream::connect(*addr).expect("the daemon listens")),
        Route::Mux | Route::Legacy => knock_and_dial(addr, controller_keys, host_static),
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("the read timeout sets");

    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(controller.public_key().as_bytes()),
        ticket: false,
        name: None,
        mesh_only: false,
        mux: route == Route::Mux,
        probe: false,
    };
    rhydesk_daemon::protocol::write_bounded(
        &mut stream,
        &serde_json::to_vec(&hello).unwrap(),
        HELLO_MAX_BYTES,
    )
    .expect("the hello writes");
    let ack_bytes =
        rhydesk_daemon::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).expect("the ack");
    let ack: HelloAck = serde_json::from_slice(&ack_bytes).expect("the ack decodes");
    assert!(ack.is_ok(), "hello refused: {:?}", ack.reason);

    let viewer = stream.duplicate().expect("the duplicate opens");
    let mut session = connect(
        controller,
        &StaticKeys::generate(),
        &SessionConfig::new(host_key)
            .with_remote_static_key(host_static)
            .with_prologue_extra(viewer.prologue_extra()),
        stream,
    )
    .expect("the handshake completes");

    let request = SessionRequest::new(&["view".to_string(), "control".to_string()]);
    let mut message = vec![KIND_REQUEST];
    message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
    session.send(&message).expect("the request sends");
    (session, viewer)
}

/// Read until the host's consent decision arrives.
fn wait_consent(session: &mut Session<Link>) -> ConsentResult {
    let mut buffer = Vec::new();
    loop {
        session.recv(&mut buffer).expect("the consent arrives");
        match buffer.first().copied() {
            // The host offers endpoint hints and its observed address right after
            // the handshake; they are not the consent result.
            Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => continue,
            Some(KIND_CONSENT) => return serde_json::from_slice(&buffer[1..]).expect("decodes"),
            _ => panic!("expected a consent result"),
        }
    }
}

/// A fresh directory per test, under the system temp dir.
fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rhydesk-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Keep the reassembler import honest: the clipboard chunks are collected by the
/// host's worker, and this test only measures that the copy does not delay input.
#[allow(dead_code)]
fn reassembler() -> ClipboardReassembler {
    ClipboardReassembler::default()
}
