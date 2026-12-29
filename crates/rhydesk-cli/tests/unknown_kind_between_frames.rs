//! Issue #40 (qr4b step 6): an older viewer ignores a message kind it does
//! not know. The host sends kind 0x7F with 100 bytes between two frames over
//! one loopback session; the shipped window viewer blits both frames and the
//! session ends cleanly.

#![cfg(unix)]

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::time::Duration;

use rhydesk_cli::viewer::Window;
use rhydesk_core::client::{establish_with_dial, ClientOptions};
use rhydesk_core::protocol::{
    hex_decode, message_kind, read_bounded, write_bounded, ConsentResult, Frame, Hello, HelloAck,
    CODEC_VP8, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_REQUEST,
};
use rhydesk_directory::{Computers, PeerRecord, Platform};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_session::xvfb::{x_access, Xvfb};
use rhydesk_session::Encoder;
use rhydesk_transport::{accept, SessionConfig, StaticKeys};

/// An encoded 64x48 VP8 keyframe filled with one level of grey.
fn keyframe(seq: u32, level: u8) -> Vec<u8> {
    let mut encoder = Encoder::vp8(64, 48, 500).unwrap();
    let packets = encoder.encode(0, &vec![level; 64 * 48 * 4]).unwrap();
    Frame::with_codec(CODEC_VP8, seq, 0, 64, 48, packets[0].data.clone()).encode()
}

/// Both frames arrive and the unknown kind is ignored.
#[test]
fn an_unknown_kind_between_frames_is_ignored_and_both_frames_arrive() {
    let _access = x_access();
    let Some(viewer_xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };

    let host = Identity::generate();
    let host_key = *host.public_key().as_bytes();
    let static_keys = StaticKeys::generate();
    let host_static = *static_keys.public();
    let controller = Identity::generate();

    let dir = std::env::temp_dir().join(format!("rhydesk-unknown-kind-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the dir is created");
    let mut computers = Computers::open(&dir).expect("the computer list opens");
    computers
        .add(PeerRecord::new(
            *controller.device_id(),
            host_key,
            host_static,
            "harness",
            "harness",
            Platform::Linux,
        ))
        .expect("the host record is saved");

    let listener = TcpListener::bind("127.0.0.1:0").expect("the listener binds");
    let addr: SocketAddr = listener.local_addr().expect("the address is known");

    let host_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the controller connects");
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("the read timeout is set");
        let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).expect("the hello arrives");
        let hello: Hello = serde_json::from_slice(&hello_bytes).expect("the hello is json");
        assert_eq!(hello.v, HELLO_VERSION);
        let key_bytes: [u8; 32] = hex_decode(&hello.public_key)
            .expect("the key is hex")
            .try_into()
            .unwrap();
        let verifying_key = VerifyingKey::from_bytes(&key_bytes).expect("the key is valid");
        write_bounded(
            &mut stream,
            &serde_json::to_vec(&HelloAck::ok()).unwrap(),
            HELLO_MAX_BYTES,
        )
        .expect("the ack is written");
        let mut session = accept(
            &host,
            &static_keys,
            &SessionConfig::new(verifying_key),
            stream,
        )
        .expect("the session accepts");

        // The controller's scope request.
        let mut buffer = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match session.recv(&mut buffer) {
                Ok(()) => break,
                Err(rhydesk_transport::TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for the request"
                    );
                }
                Err(other) => panic!("the host session failed: {other}"),
            }
        }
        assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);

        // The controller reports its observed address after the request (dp2
        // step 5); drain it so the socket carries no unread data when the
        // session drops. An unread message makes the kernel reset the peer,
        // discarding the frames the controller has not read yet.
        loop {
            match session.recv(&mut buffer) {
                Ok(()) => {}
                Err(rhydesk_transport::TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break
                }
                Err(_) => break,
            }
        }

        // Consent, then frame 7, an unknown kind with 100 bytes, then frame 8.
        let mut consent = vec![KIND_CONSENT];
        consent.extend_from_slice(
            &serde_json::to_vec(&ConsentResult::approved(&["view".to_string()])).unwrap(),
        );
        session.send(&consent).expect("the consent is sent");
        session
            .send(&keyframe(7, 128))
            .expect("the first frame is sent");
        let mut unknown = vec![0x7Fu8];
        unknown.extend_from_slice(&[b'q'; 100]);
        session.send(&unknown).expect("the unknown kind is sent");
        session
            .send(&keyframe(8, 200))
            .expect("the second frame is sent");
        drop(session);
    });

    let mut established = establish_with_dial(
        &mut computers,
        &controller,
        &StaticKeys::generate(),
        ClientOptions {
            name: "harness".to_string(),
            host: Some(addr),
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: true,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        },
        &mut |_| {},
        std::sync::Arc::new(|addr: std::net::SocketAddr| {
            Ok(rhydesk_transport::Link::tcp(TcpStream::connect(addr)?))
        }),
    )
    .expect("the session establishes");

    let mut window = Window::open(Some(&viewer_xvfb.display)).expect("the viewer opens");
    let frames = window
        .pump(
            &mut established.session,
            established.viewer_stream.as_tcp().unwrap().as_raw_fd(),
            true,
            None,
            false,
            None,
        )
        .expect("the viewer pumps");
    assert_eq!(
        frames, 2,
        "both frames are blitted, the unknown kind ignored"
    );
    host_thread.join().expect("the host thread ends");
}
