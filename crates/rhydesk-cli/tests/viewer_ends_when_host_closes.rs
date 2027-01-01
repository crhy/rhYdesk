//! When the host ends a session the viewer ends too (task dp4, issue #5's
//! two-VM gate S4): the host closes the connection on a revoke, a stop sharing
//! or an expiry, and the controller must print its closing line. On a QUIC
//! session the poll loop watches no socket of its own, so the reader thread's
//! End is the only sign it gets.

// The viewer it drives exists only where the CLI has an X11 window (lib.rs: not Windows, not Android).
#![cfg(all(unix, not(target_os = "android")))]

use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use rhydesk_cli::viewer::{FrameFeedItem, ViewerSides};
use rhydesk_transport::Link;

/// The host's half of the connection closes: the reader takes the end and tells
/// the poll loop once, on the channel and on the pipe.
#[test]
fn the_viewer_ends_when_the_host_closes_the_session() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the listener binds");
    let addr = listener.local_addr().expect("the listener has an address");
    let host = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the host accepts");
        stream
    });
    let controller = TcpStream::connect(addr).expect("the controller connects");
    let host = host.join().expect("the host thread joins");
    let sides = ViewerSides::open(&Link::tcp(controller)).expect("the sides open");

    host.shutdown(Shutdown::Both)
        .expect("the host shuts its half down");

    let item = sides.feed.rx.recv().expect("the reader delivered the end");
    assert!(
        matches!(item, FrameFeedItem::End),
        "the reader delivered something else instead of the end"
    );

    // The pipe is what wakes the poll loop, so the end must be readable on it.
    let mut byte = [0u8; 1];
    let mut read = 0;
    for _ in 0..40 {
        // SAFETY: the pipe's read end is open and non-blocking, and the buffer
        // is one byte, so the read returns what is there or nothing.
        read = unsafe { libc::read(sides.feed.fd, byte.as_mut_ptr().cast(), byte.len()) };
        if read == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(read, 1, "the end did not wake the poll loop");
}
