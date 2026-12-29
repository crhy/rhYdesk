//! Issue #6 measurement slice (task xd6): the two-VM gate measures video
//! inter-arrival and input latency live; these tests run the same measurement
//! offline on loopback against a real hub, so the rule is pinned between VM
//! runs. Idle viewing: frames must arrive paced by the capture cadence, not by
//! the old 500 ms receive budget. Constrained bandwidth: continuous capture
//! with throttled reads must not starve controller input.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::desktop::DesktopFrameSource;
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::protocol::{
    hex_encode, ConsentResult, Frame, FrameAssembler, Hello, HelloAck, InputEvent, SessionRequest,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_INPUT, KIND_OBSERVED,
    KIND_REQUEST,
};
use rhydesk_daemon::source::{InputSink, NoopInputSink};
use rhydesk_daemon::ui::HostUi;
use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys};

/// Issue #6 idle viewing: with no controller input in flight, frames arrive
/// paced by the capture cadence (33 ms), never spaced by the old 500 ms
/// receive budget. The gaps between frame arrivals are the measurement the
/// two-VM gate takes live.
#[test]
fn idle_viewing_frames_arrive_paced_by_the_capture_cadence() {
    let dir = temp_dir("pump-idle-latency");
    let host = Identity::generate();
    let host_key = host.public_key();
    let host_keys = StaticKeys::generate();
    let controller = Identity::generate();
    let controller_id = *controller.device_id();

    GrantStore::open(&dir)
        .unwrap()
        .issue(
            *host.device_id(),
            controller_id,
            "Road laptop",
            ScopeFlags::VIEW,
            None,
        )
        .unwrap();

    let source = Arc::new(DesktopFrameSource::new());
    // The real capture pace (desktop.rs): one frame every 33 ms, ten frames.
    let frames = 10u32;

    let (hub, addr) = spawn_hub(
        &dir,
        host,
        &host_keys,
        source.clone(),
        Arc::new(ViewOnlyUi),
        Arc::new(NoopInputSink),
    );
    let (mut session, consent) =
        establish(&addr, &controller, host_key, host_keys.public(), &["view"]);
    assert!(consent.is_approved());

    // The producer starts once the pump is live: frames pushed during the
    // handshake would age out of the 8-frame queue before the pump drains them.
    let producer = {
        let source = Arc::clone(&source);
        std::thread::spawn(move || {
            for seq in 0..frames {
                source.push(Frame::new(
                    seq,
                    u64::from(seq) * 33,
                    640,
                    480,
                    vec![0x5A; 200_000],
                ));
                std::thread::sleep(Duration::from_millis(33));
            }
        })
    };

    // Read every frame, recording each arrival: the gaps are the
    // inter-arrival measurement (issue #6 acceptance).
    let mut assembler = FrameAssembler::new();
    let mut arrivals = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while arrivals.len() < frames as usize {
        assert!(
            Instant::now() < deadline,
            "only {} of {frames} idle frames arrived",
            arrivals.len()
        );
        let mut buffer = Vec::new();
        match session.recv(&mut buffer) {
            Ok(()) => {
                if assembler.feed(&buffer).unwrap().is_some() {
                    arrivals.push(Instant::now());
                }
            }
            Err(_) => panic!("the stream ended before all idle frames arrived"),
        }
    }
    let _ = producer.join();

    let mut gaps = Vec::new();
    for pair in arrivals.windows(2) {
        gaps.push(pair[1].duration_since(pair[0]));
    }
    let max_gap = gaps.iter().max().copied().unwrap_or(Duration::ZERO);
    let mean_gap = gaps.iter().sum::<Duration>() / gaps.len() as u32;
    println!(
        "idle-viewing inter-arrival: mean {mean_gap:?}, max {max_gap:?} over {} frames",
        arrivals.len()
    );
    assert_eq!(arrivals.len(), frames as usize);
    assert!(
        max_gap < Duration::from_millis(150),
        "an idle frame took {max_gap:?} after the previous one; delivery must \
         track the 33 ms capture pace, never the old 500 ms receive budget"
    );

    let _ = session.close();
    hub.stop();
    cleanup(&dir);
}

/// Issue #6 constrained bandwidth: continuous capture with throttled reads
/// must not starve controller input. The measured input latency is the number
/// the two-VM gate takes under a real constrained link.
#[test]
fn input_under_continuous_capture_and_throttled_reads_lands_promptly() {
    let dir = temp_dir("pump-input-latency");
    let host = Identity::generate();
    let host_key = host.public_key();
    let host_keys = StaticKeys::generate();
    let controller = Identity::generate();
    let controller_id = *controller.device_id();

    GrantStore::open(&dir)
        .unwrap()
        .issue(
            *host.device_id(),
            controller_id,
            "Road laptop",
            view_and_control(),
            None,
        )
        .unwrap();

    let source = Arc::new(DesktopFrameSource::new());
    // Continuous capture: a frame every 500 us keeps the queue busy for the
    // whole measurement (the hub.rs continuous-capture pattern).
    let producer_stop = Arc::new(AtomicBool::new(false));
    let producer = {
        let source = Arc::clone(&source);
        let stop = producer_stop.clone();
        std::thread::spawn(move || {
            let mut seq = 0u32;
            while !stop.load(Ordering::Relaxed) {
                source.push(Frame::new(
                    seq,
                    u64::from(seq) * 5,
                    320,
                    240,
                    vec![0x5A; 2048],
                ));
                seq = seq.wrapping_add(1);
                std::thread::sleep(Duration::from_micros(500));
            }
        })
    };

    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(RecordingSink { tx });
    let (hub, addr) = spawn_hub(
        &dir,
        host,
        &host_keys,
        source.clone(),
        Arc::new(ApprovingUi),
        sink,
    );
    let (mut session, consent) = establish(
        &addr,
        &controller,
        host_key,
        host_keys.public(),
        &["view", "control"],
    );
    assert!(consent.is_approved());

    // Constrained bandwidth: the controller reads slowly (1 ms between reads)
    // while capture runs, so the pump backpressures on the link.
    let mut assembler = FrameAssembler::new();
    let mut buffer = Vec::new();
    let load_deadline = Instant::now() + Duration::from_millis(700);
    while Instant::now() < load_deadline {
        match session.recv(&mut buffer) {
            Ok(()) => {
                let _ = assembler.feed(&buffer);
            }
            Err(_) => break,
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    // Input under continuous capture must land within a bounded time.
    let event = InputEvent::PointerMove { x: 5, y: 6 };
    let started = Instant::now();
    let mut message = vec![KIND_INPUT];
    message.extend_from_slice(&serde_json::to_vec(&event).unwrap());
    session.send(&message).unwrap();
    let mut applied = None;
    while applied.is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "input under continuous capture took over 2 s"
        );
        let mut buffer = Vec::new();
        match session.recv(&mut buffer) {
            Ok(()) => {
                let _ = assembler.feed(&buffer);
            }
            Err(_) => break,
        }
        if let Ok(applied_event) = rx.try_recv() {
            applied = Some(applied_event);
        }
    }
    let elapsed = started.elapsed();
    println!("input latency under continuous capture with throttled reads: {elapsed:?}");
    assert_eq!(applied, Some(event));
    assert!(
        elapsed < Duration::from_millis(1500),
        "input under continuous capture took {elapsed:?}"
    );

    producer_stop.store(true, Ordering::Relaxed);
    let _ = producer.join();
    let _ = session.close();
    hub.stop();
    cleanup(&dir);
}

fn view_and_control() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
}

/// A UI that approves view only: the idle-viewing session.
struct ViewOnlyUi;

impl HostUi for ViewOnlyUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        ConsentDecision::approved(ScopeFlags::VIEW)
    }

    fn show_strip(&self, _name: &str, _scope: &[String]) {}

    fn hide_strip(&self) {}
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

/// Start a hub on an ephemeral port with the given UI and sink; returns the
/// hub and the loopback address to dial.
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
    // The hub listens on 0.0.0.0. Linux lets a client connect to that address,
    // Windows refuses it (os error 10049), so dial loopback.
    let mut addr = listener.local_addr().unwrap();
    addr.set_ip(Ipv4Addr::LOCALHOST.into());
    let thread_hub = hub.clone();
    std::thread::spawn(move || {
        let _ = thread_hub.run(listener, ui, source, sink);
    });
    (hub, addr)
}

/// Connect a controller: hello, ack, handshake pinning the hub's static key,
/// request, and the consent result the host decided.
fn establish(
    addr: &SocketAddr,
    controller: &Identity,
    host_key: VerifyingKey,
    host_static: &[u8; 32],
    scope: &[&str],
) -> (Session<TcpStream>, ConsentResult) {
    let mut stream = TcpStream::connect(addr).expect("the hub answers");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("the read timeout sets");

    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(controller.public_key().as_bytes()),
        ticket: false,
        name: None,
        mesh_only: false,
        mux: false,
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

    let mut session = connect(
        controller,
        &StaticKeys::generate(),
        &SessionConfig::new(host_key).with_remote_static_key(host_static),
        stream,
    )
    .expect("the handshake completes");
    let request = SessionRequest::new(
        &scope
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>(),
    );
    let mut message = vec![KIND_REQUEST];
    message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
    session.send(&message).expect("the request sends");

    let mut buffer = Vec::new();
    let consent = loop {
        session.recv(&mut buffer).expect("the consent arrives");
        match buffer.first().copied() {
            // The host may offer endpoint hints and its observed address right
            // after the handshake; they are not the consent result.
            Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => continue,
            Some(KIND_CONSENT) => break serde_json::from_slice(&buffer[1..]).expect("decodes"),
            _ => panic!("expected a consent result"),
        }
    };
    (session, consent)
}

/// A fresh directory per test, under the system temp dir.
fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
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
