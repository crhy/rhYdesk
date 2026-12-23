//! Deterministic impairment and recovery tests for the session video path
//! (issue #2, the Tailremote assessment): a jittery viewer, a congested link
//! that falls to the bitrate floor and recovers within one second, keyframe
//! loss on the wire, and Stop/Revoke landing at once under congestion. The
//! producer's clock is injected and stepped by hand (AGENTS.md: no sleeps as
//! synchronization); the wire tests run over loopback against a real hub.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::desktop::{
    Clock, DesktopFrameSource, Pacing, VIDEO_BITRATE_FLOOR_KBPS, VIDEO_BITRATE_KBPS,
    VIDEO_QUEUE_CAPACITY,
};
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::protocol::{
    hex_encode, ConsentResult, Frame, FrameAssembler, Hello, HelloAck, SessionRequest,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_REQUEST,
};
use rhydesk_daemon::source::{FrameSource, NoopInputSink};
use rhydesk_daemon::ui::HostUi;
use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_session::{Decoder, Encoder};
use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys};

/// A clock a test steps by hand (AGENTS.md: no sleeps in tests).
struct StepClock {
    base: Instant,
    ms: AtomicU64,
}

impl StepClock {
    fn new() -> Self {
        Self {
            base: Instant::now(),
            ms: AtomicU64::new(0),
        }
    }

    fn advance(&self, millis: u64) {
        self.ms.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for StepClock {
    fn now(&self) -> Instant {
        self.base + Duration::from_millis(self.ms.load(Ordering::SeqCst))
    }
}

/// A source whose ages come from a stepped clock, seeded to `bitrate_kbps`.
fn stepped(bitrate_kbps: u32) -> (Arc<StepClock>, Arc<DesktopFrameSource>) {
    let clock = Arc::new(StepClock::new());
    let source = Arc::new(DesktopFrameSource::with_clock(
        Arc::clone(&clock) as Arc<dyn Clock>
    ));
    source.seed(bitrate_kbps);
    (clock, source)
}

fn frame(seq: u32, pts_ms: u64, bytes: usize) -> Frame {
    Frame::new(seq, pts_ms, 640, 480, vec![0x5A; bytes])
}

/// Issue #2 (Tailremote assessment): a congested link falls the bitrate to the
/// floor and stretches the cadence step by step, and recovers to the configured
/// settings within one second of the link returning (issue #38: the recovery
/// climb goes past the configured value towards the ceiling). Every step is on
/// an injected clock, so the numbers are exact.
#[test]
fn a_congested_link_falls_to_the_bitrate_floor_and_recovers_within_one_second() {
    let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
    source.push(frame(0, 0, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 1000,
            bitrate_kbps: VIDEO_BITRATE_KBPS * 2
        },
        "a young queue climbs past the configured settings"
    );

    // The viewer stops reading: each new frame ages the previous one out, and
    // every pacing step halves the bitrate and stretches the cadence.
    clock.advance(250);
    source.push(frame(1, 250, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 1500,
            bitrate_kbps: VIDEO_BITRATE_KBPS
        }
    );
    clock.advance(250);
    source.push(frame(2, 500, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 2250,
            bitrate_kbps: 1000
        }
    );
    clock.advance(250);
    source.push(frame(3, 750, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 3375,
            bitrate_kbps: 500
        }
    );
    clock.advance(250);
    source.push(frame(4, 1000, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 5062,
            bitrate_kbps: VIDEO_BITRATE_FLOOR_KBPS
        },
        "the floor holds"
    );
    assert_eq!(
        source.dropped(),
        4,
        "the aged backlog was dropped, not queued"
    );
    assert_eq!(
        source.stats().age_p95_ms,
        250,
        "the p95 sees the backlog the viewer never received"
    );
    assert_eq!(
        source.stats().keyframes,
        1,
        "one paced keyframe per second while the link is congested, not one \
         per drop"
    );

    // The viewer returns and drains. Three pacing steps (650 ms) after the
    // floor bring the configured settings back, inside the issue's one-second
    // target.
    assert_eq!(source.try_frame().expect("the backlog drains").seq, 4);
    clock.advance(250);
    source.push(frame(5, 1250, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 2531,
            bitrate_kbps: 500
        }
    );
    assert_eq!(source.try_frame().expect("drains").seq, 5);
    clock.advance(200);
    source.push(frame(6, 1450, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 1265,
            bitrate_kbps: 1000
        }
    );
    assert_eq!(source.try_frame().expect("drains").seq, 6);
    clock.advance(200);
    source.push(frame(7, 1650, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 1000,
            bitrate_kbps: VIDEO_BITRATE_KBPS
        },
        "the configured settings are back within one second of the recovery"
    );
}

/// Issue #2 (Tailremote assessment): a viewer that reads in bursts with gaps
/// between them (jitter) keeps the queue bounded, gets the newest frame after
/// every gap, and once the jitter stops the pacing climbs past the configured
/// settings towards the ceiling (issue #38).
#[test]
fn a_jittery_viewer_keeps_the_queue_bounded_and_gets_the_newest_frame() {
    let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
    source.push(frame(0, 0, 64));
    clock.advance(5);
    source.push(frame(1, 5, 64));
    assert!(source.stats().queued <= VIDEO_QUEUE_CAPACITY);

    // A gap: the frames that waited past the age budget are dropped.
    clock.advance(70);
    source.push(frame(2, 75, 64));
    assert_eq!(source.dropped(), 2, "the gap aged out two frames");
    assert!(source.stats().queued <= VIDEO_QUEUE_CAPACITY);

    // Bursts with small gaps, then a longer one.
    clock.advance(5);
    source.push(frame(3, 80, 64));
    clock.advance(90);
    source.push(frame(4, 170, 64));
    assert_eq!(source.dropped(), 4, "the second gap aged out two more");
    clock.advance(5);
    source.push(frame(5, 175, 64));
    clock.advance(35);
    source.push(frame(6, 210, 64));
    assert!(source.stats().queued <= VIDEO_QUEUE_CAPACITY);

    // The viewer bursts: it reads the backlog and gets the newest frame.
    let mut drained = Vec::new();
    while let Some(found) = source.try_frame() {
        drained.push(found.seq);
    }
    assert_eq!(drained, vec![4, 5, 6]);
    assert!(source.try_frame().is_none());
    assert!(
        source.stats().keyframes >= 1,
        "a drop asked for a paced keyframe"
    );

    // The jitter stops: one pacing step climbs past the configured settings
    // towards the ceiling (issue #38).
    clock.advance(200);
    source.push(frame(7, 410, 64));
    assert_eq!(
        source.pacing(),
        Pacing {
            factor: 1000,
            bitrate_kbps: VIDEO_BITRATE_KBPS * 2
        },
        "the pacing climbs past the configured settings once the jitter stops"
    );
}

/// Issue #2 (Tailremote assessment): losing the keyframe on the wire leaves the
/// stream undecodable until the next forced keyframe - the recovery the paced
/// resync after a drop exists for. Real VP8 packets, no clock needed.
#[test]
fn losing_a_keyframe_on_the_wire_stops_decoding_until_the_next_forced_one() {
    let (w, h) = (640u32, 480u32);
    let mut encoder = Encoder::vp8(w, h, 2000).expect("the VP8 encoder opens");
    let mut decoder = Decoder::vp8().expect("the VP8 decoder opens");
    let scene = |phase: u32| {
        let mut out = vec![0u8; (w * h * 4) as usize];
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = i as u32 % w;
            let inside = (x / 32 + phase).is_multiple_of(6);
            let v = if inside { 230 } else { 40 + (x % 64) as u8 };
            px.copy_from_slice(&[v, v / 2, 255 - v, 0xFF]);
        }
        out
    };

    // A keyframe opens the stream; the viewer loses it on the wire.
    let first = encoder.encode(0, &scene(0)).expect("encode");
    assert!(first[0].key, "the first frame opens a GOP");
    let mut inter = Vec::new();
    for i in 1..=5u32 {
        let packets = encoder
            .encode(i64::from(i) * 33, &scene(i))
            .expect("encode");
        assert!(!packets.is_empty(), "frame {i} emitted no packet");
        inter.extend(packets);
    }

    // Without the keyframe every inter frame decodes to nothing: libvpx
    // rejects them (error) or buffers them, and no picture comes out.
    for packet in &inter {
        let decoded = decoder.decode(&packet.data);
        assert!(
            decoded.map(|frames| frames.is_empty()).unwrap_or(true),
            "an inter frame decoded without its keyframe"
        );
    }

    // The paced resync forces the next frame a keyframe, and the stream
    // recovers: it decodes again from that boundary.
    encoder.request_keyframe();
    let resync = encoder.encode(198, &scene(6)).expect("encode");
    assert!(
        resync.iter().any(|packet| packet.key),
        "the resync frame is a keyframe"
    );
    let mut recovered = false;
    for packet in &resync {
        if decoder
            .decode(&packet.data)
            .map(|frames| !frames.is_empty())
            .unwrap_or(false)
        {
            recovered = true;
            break;
        }
    }
    assert!(
        recovered,
        "the stream did not recover after the forced keyframe"
    );
}

/// Issue #2 (Tailremote assessment): with the queue congested and frames still
/// streaming, "Stop sharing" ends the session at once - the cut does not wait
/// for the backlog to drain.
#[test]
fn stopping_under_a_congested_queue_ends_the_stream_at_once() {
    let dir = temp_dir("stop-congested");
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

    let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
    // The producer keeps the queue nonempty while the controller reads slowly:
    // frames pushed faster than the viewer reads age out and drop (issue #34).
    let producer_stop = Arc::new(AtomicBool::new(false));
    let producer = {
        let source = Arc::clone(&source);
        let clock = Arc::clone(&clock);
        let stop = producer_stop.clone();
        std::thread::spawn(move || {
            let mut seq = 1000u32;
            loop {
                source.push(frame(seq, u64::from(seq) * 20, 200_000));
                clock.advance(20);
                seq = seq.wrapping_add(1);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    let (hub, addr) = spawn_hub(&dir, host, &host_keys, source.clone());
    let (mut session, consent) = establish(
        &addr,
        &controller,
        host_key,
        host_keys.public(),
        &["view", "control"],
    );
    assert!(consent.is_approved());

    // The backlog builds until frames age out: the pump's sends block on the
    // full socket while the producer keeps pushing (issue #34).
    let deadline = Instant::now() + Duration::from_secs(5);
    while source.dropped() == 0 {
        assert!(
            Instant::now() < deadline,
            "the congested queue never dropped a frame"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Read the first complete frame, then stop sharing. The cut must not wait
    // for the remaining backlog.
    let mut assembler = FrameAssembler::new();
    read_first_frame(&mut session, &mut assembler);

    let started = Instant::now();
    hub.stop_active();
    let mut closed = false;
    while !closed {
        let mut buffer = Vec::new();
        match session.recv(&mut buffer) {
            Ok(()) => {}
            Err(_) => closed = true,
        }
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(300),
        "stop sharing under congestion took {elapsed:?}; the bound is 300 ms"
    );

    producer_stop.store(true, Ordering::Relaxed);
    let _ = producer.join();
    hub.stop();
    cleanup(&dir);
}

/// Issue #2 (Tailremote assessment): a revoke lands at once under congestion
/// too - the hub's tick closes the live session even while a congested queue
/// is still feeding the pump.
#[test]
fn revoking_under_a_congested_queue_closes_the_session_at_once() {
    let dir = temp_dir("revoke-congested");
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

    let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
    let producer_stop = Arc::new(AtomicBool::new(false));
    let producer = {
        let source = Arc::clone(&source);
        let clock = Arc::clone(&clock);
        let stop = producer_stop.clone();
        std::thread::spawn(move || {
            let mut seq = 2000u32;
            loop {
                source.push(frame(seq, u64::from(seq) * 20, 200_000));
                clock.advance(20);
                seq = seq.wrapping_add(1);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    let (hub, addr) = spawn_hub(&dir, host, &host_keys, source.clone());
    let (mut session, consent) = establish(
        &addr,
        &controller,
        host_key,
        host_keys.public(),
        &["view", "control"],
    );
    assert!(consent.is_approved());

    let deadline = Instant::now() + Duration::from_secs(5);
    while source.dropped() == 0 {
        assert!(
            Instant::now() < deadline,
            "the congested queue never dropped a frame"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let mut assembler = FrameAssembler::new();
    read_first_frame(&mut session, &mut assembler);

    // Revoke on disk and signal the hub directly: the tick closes the session.
    GrantStore::open(&dir)
        .unwrap()
        .revoke(&controller_id)
        .unwrap();
    hub.revoke_now(controller_id);

    let started = Instant::now();
    let mut closed = false;
    while !closed {
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the revoke did not close the congested session within a second"
        );
        let mut buffer = Vec::new();
        match session.recv(&mut buffer) {
            Ok(()) => {}
            Err(_) => closed = true,
        }
    }

    producer_stop.store(true, Ordering::Relaxed);
    let _ = producer.join();
    hub.stop();
    cleanup(&dir);
}

fn view_and_control() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
}

/// A UI that always approves with view and control, for the wire tests.
struct ApprovingUi;

impl HostUi for ApprovingUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        ConsentDecision::approved(view_and_control())
    }

    fn show_strip(&self, _name: &str, _scope: &[String]) {}

    fn hide_strip(&self) {}
}

/// Start a hub on an ephemeral port with an approving UI; returns the hub and
/// the loopback address to dial.
fn spawn_hub(
    dir: &Path,
    identity: Identity,
    keys: &StaticKeys,
    source: Arc<DesktopFrameSource>,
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
    let ui = Arc::new(ApprovingUi);
    let sink = Arc::new(NoopInputSink);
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
            // The host may offer endpoint hints right after the handshake;
            // they are not the consent result.
            Some(KIND_ENDPOINTS) => continue,
            Some(KIND_CONSENT) => break serde_json::from_slice(&buffer[1..]).expect("decodes"),
            _ => panic!("expected a consent result"),
        }
    };
    (session, consent)
}

/// Read frames until the first complete one arrives.
fn read_first_frame(session: &mut Session<TcpStream>, assembler: &mut FrameAssembler) -> Frame {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < deadline,
            "the first frame never arrived within the deadline"
        );
        let mut buffer = Vec::new();
        match session.recv(&mut buffer) {
            Ok(()) => {
                if let Some(frame) = assembler.feed(&buffer).unwrap() {
                    return frame;
                }
            }
            Err(_) => panic!("the stream ended before the first frame"),
        }
    }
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
