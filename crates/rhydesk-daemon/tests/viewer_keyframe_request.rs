//! Issue #17 end to end: a viewer whose decoder lost a reference asks the host
//! for a keyframe, and the host's next frame starts a new GOP. The wire half of
//! the path (the controller's record reaching the source) is covered by
//! `a_viewer_keyframe_request_reaches_the_source` in the hub tests; this file
//! proves the host half: the request reaches the encoder and the frame that
//! follows is a keyframe.

#![cfg(unix)]

use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::desktop::{DesktopFrameSource, VIDEO_BITRATE_KBPS};
use rhydesk_daemon::protocol::Frame;
use rhydesk_daemon::source::{FrameSource, PumpWake};
use rhydesk_session::{
    xvfb::{x_access, Xvfb},
    VideoCodec,
};

/// VP8's frame header carries the frame type in bit 0 of its first byte: 0 is
/// a keyframe, 1 an inter frame. libvpx hands the packet over without a
/// container, so the bitstream starts at the first byte.
fn is_keyframe(frame: &Frame) -> bool {
    frame.bytes.first().is_some_and(|byte| byte & 0x01 == 0)
}

/// The next frame, waiting on the frame wake with a bounded deadline (AGENTS.md:
/// no sleeps as synchronization).
fn next_frame(source: &DesktopFrameSource, wake: &mpsc::Receiver<PumpWake>) -> Frame {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(frame) = source.try_frame() {
            return frame;
        }
        assert!(
            Instant::now() < deadline,
            "no frame arrived within the 10 s deadline"
        );
        let left = deadline.saturating_duration_since(Instant::now());
        if wake
            .recv_timeout(left.min(Duration::from_millis(50)))
            .is_ok()
        {
            source.serve_wake();
        }
    }
}

/// Issue #17: after a viewer asks for a keyframe, the stream produces one again
/// within a few frames, where before the request it produced only inter frames.
#[test]
fn a_viewer_keyframe_request_makes_the_stream_produce_a_keyframe() {
    let _access = x_access();
    let Some(xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let source = Arc::new(DesktopFrameSource::new());
    let handle = source
        .start(
            Some(&xvfb.display),
            VideoCodec::Vp8,
            Duration::from_millis(5),
            VIDEO_BITRATE_KBPS,
        )
        .expect("the desktop source starts");
    let (wake_tx, wake_rx) = mpsc::channel();
    source.set_wake(Some(wake_tx));

    // The first frame after attaching is a keyframe, so the test needs an
    // inter frame before it asks: that is the state a lost reference leaves.
    let first = next_frame(&source, &wake_rx);
    assert!(
        is_keyframe(&first),
        "the first frame after attaching is a keyframe"
    );

    let mut saw_inter = false;
    for _ in 0..20 {
        if !is_keyframe(&next_frame(&source, &wake_rx)) {
            saw_inter = true;
            break;
        }
    }
    assert!(saw_inter, "the stream never produced an inter frame");

    source.request_keyframe();

    // A frame queued before the request may still be ahead of it, so the keyframe
    // arrives within a few frames rather than exactly on the next one.
    let mut found = false;
    for _ in 0..10 {
        if is_keyframe(&next_frame(&source, &wake_rx)) {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "no keyframe followed the viewer's request within ten frames"
    );

    source.set_wake(None);
    source.stop();
    handle.join().unwrap();
}
