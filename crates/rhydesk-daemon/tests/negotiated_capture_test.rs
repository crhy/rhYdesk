//! Issue #33 end to end: the viewer's advertised rate caps the host's
//! capture, the deadline pacing keeps the queue from building a backlog, and
//! the pipeline's stages are measured on their own. Drives a private Xvfb;
//! no test sleeps - every wait blocks on the frame wake channel with a
//! bounded timeout.

#![cfg(unix)]

use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::desktop::{DesktopFrameSource, VIDEO_BITRATE_KBPS};
use rhydesk_daemon::protocol::SessionRequest;
use rhydesk_daemon::source::FrameSource;
use rhydesk_session::{
    xvfb::{x_access, Xvfb},
    VideoCodec,
};

/// A session request advertising the viewer's display rate and size.
fn negotiate(rate_hz: u16) -> SessionRequest {
    let mut request = SessionRequest::new(&[]);
    request.rate_hz = Some(rate_hz);
    request.width = Some(1024);
    request.height = Some(768);
    request
}

/// Attach a pump and drain the source for `window`, counting the frames that
/// arrive. Every wait blocks on the frame wake with a bounded timeout.
fn drain_for(source: &DesktopFrameSource, window: Duration) -> u64 {
    let (wake_tx, wake_rx) = mpsc::channel();
    source.set_wake(Some(wake_tx));
    let deadline = Instant::now() + window;
    let mut count = 0u64;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return count;
        }
        match wake_rx.recv_timeout(left) {
            // Serve the token first, then drain: a frame queued between the
            // two gets its own token, like the session pump.
            Ok(_) => {
                source.serve_wake();
                while source.try_frame().is_some() {
                    count += 1;
                }
            }
            Err(_) => return count,
        }
    }
}

/// Start the desktop source under Xvfb with the viewer's request applied,
/// drain it for a second and stop it. Returns the frame count and the source.
fn run(xvfb: &Xvfb, rate: Option<u16>) -> (u64, Arc<DesktopFrameSource>) {
    let source = Arc::new(DesktopFrameSource::new());
    let handle = source
        .start(
            Some(&xvfb.display),
            VideoCodec::Vp8,
            Duration::from_millis(33),
            VIDEO_BITRATE_KBPS,
        )
        .expect("the desktop source starts");
    if let Some(rate) = rate {
        source.set_viewer_request(&negotiate(rate));
    }
    let count = drain_for(&source, Duration::from_secs(1));
    source.stop();
    handle.join().unwrap();
    (count, source)
}

/// Issue #33: a viewer that asked for 60 Hz gets at most 60 frames a second -
/// the negotiated rate caps the capture and the deadline pacing never bursts
/// to catch up. The software encoder at this size cannot sustain 60, so the
/// count may sit lower: the pacer's hysteresis walks it down, never up.
#[test]
fn a_viewer_that_asked_for_60_hz_gets_at_most_60_frames_a_second() {
    let _access = x_access();
    let Some(xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let (count, source) = run(&xvfb, Some(60));
    assert!(count <= 75, "more than 60 Hz arrived: {count}");
    assert!(count >= 10, "almost nothing streamed: {count}");
    assert_eq!(source.dropped(), 0, "a draining viewer should drop nothing");
    let stages = source.stage_micros();
    assert!(stages.convert > 0, "the conversion was not measured");
    assert!(stages.encode > 0, "the codec pass was not measured");
}

/// Issue #33: a viewer that asked for 120 Hz is capped on its own rate and on
/// the screen's refresh; whatever the ceiling, the stream never bursts past
/// it and the queue never grows into a backlog.
#[test]
fn a_viewer_that_asked_for_120_hz_is_capped_and_keeps_no_backlog() {
    let _access = x_access();
    let Some(xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let (count, source) = run(&xvfb, Some(120));
    assert!(count <= 150, "more than 120 Hz arrived: {count}");
    assert!(count >= 10, "almost nothing streamed: {count}");
    assert_eq!(source.dropped(), 0, "a draining viewer should drop nothing");
}

/// Issue #33: a viewer that asked for 30 Hz gets the 30 Hz schedule and never
/// bursts past it.
#[test]
fn a_viewer_that_asked_for_30_hz_gets_at_most_30_frames_a_second() {
    let _access = x_access();
    let Some(xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let (count, source) = run(&xvfb, Some(30));
    assert!(count <= 40, "more than 30 Hz arrived: {count}");
    assert!(count >= 10, "almost nothing streamed: {count}");
    assert_eq!(source.dropped(), 0, "a draining viewer should drop nothing");
}

/// Issue #33: a viewer that advertises nothing keeps the default schedule -
/// about 30 frames a second, never more.
#[test]
fn a_viewer_that_advertises_nothing_keeps_the_default_schedule() {
    let _access = x_access();
    let Some(xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let (count, _source) = run(&xvfb, None);
    assert!(
        count <= 37,
        "more than the default schedule arrived: {count}"
    );
    assert!(count >= 5, "almost nothing streamed: {count}");
}
