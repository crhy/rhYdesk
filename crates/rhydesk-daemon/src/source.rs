//! The capture and input seams (task rd12; the real backends landed in task
//! rd22).
//!
//! The session loop drives [`FrameSource`] and [`InputSink`]. The real X11
//! capture and input backends implement both seams in [`crate::desktop`]; the
//! null and queue implementations here are test doubles that keep the session
//! loop honest: no frames stream and no input is applied, and nothing pretends
//! otherwise.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::Mutex;

use rhydesk_transport::TransportError;

use crate::lock::lock_state;
use crate::protocol::{Frame, InputEvent};

/// What wakes the session pump (task rd33, issue #6): the frame producer
/// signals a queued frame, the socket watcher delivers a controller record or
/// the end of the stream. The pump blocks on this one channel, so video is
/// paced by the capture, input is applied the moment it arrives, and an idle
/// session never spins on a receive timeout.
pub enum PumpWake {
    /// A frame was queued: drain the source.
    Frame,
    /// One complete framed record from the controller, still encrypted.
    Record(Vec<u8>),
    /// One complete message off a QUIC side stream (task dp4): the class byte
    /// ([`SIDE_INPUT`] or [`SIDE_CLIPBOARD`] from the protocol) and the raw
    /// rhYdesk message. Input and clipboard ride their own streams of the
    /// connection, so they never wait behind video.
    Side(u8, Vec<u8>),
    /// The controller stream ended, or its framing failed: the transport's
    /// verdict on how.
    End(TransportError),
}

/// The pump's wake sender, installed on a [`FrameSource`] for the session's
/// duration (task rd33).
pub type FrameWakeSender = mpsc::Sender<PumpWake>;

/// The frame producer's wake signal, shared by the queue backends (task
/// rd33): a queued frame wakes the pump with at most one token in flight, so
/// controller records are never held behind a frame backlog and a slow link
/// costs the input no more than one frame's send.
#[derive(Default)]
pub struct FrameWaker {
    sender: Option<FrameWakeSender>,
    pending: bool,
}

impl FrameWaker {
    /// Install or remove the pump's wake sender (task rd33). Installing
    /// clears any coalesced signal: the pump's first pass drains the backlog
    /// anyway.
    pub fn set(&mut self, wake: Option<FrameWakeSender>) {
        self.sender = wake;
        self.pending = false;
    }

    /// Signal a queued frame. While a token is in flight the signal is
    /// coalesced: the pump serves one frame per token and re-checks the queue
    /// every pass, so extra tokens would only build a backlog (issue #6).
    pub fn notify(&mut self) {
        if self.pending {
            return;
        }
        self.pending = true;
        if let Some(sender) = self.sender.as_ref() {
            let _ = sender.send(PumpWake::Frame);
        }
    }

    /// Serve a [`PumpWake::Frame`] token: clear the coalesced signal so the
    /// next queued frame wakes the pump again (task rd33).
    pub fn served(&mut self) {
        self.pending = false;
    }
}

/// The encoded frames the daemon streams to the controller.
pub trait FrameSource: Send + Sync {
    /// The next frame ready to stream, or `None` when there is none yet.
    fn try_frame(&self) -> Option<Frame>;

    /// Install or remove the session pump's wake sender (task rd33): a source
    /// that queues frames signals [`PumpWake::Frame`] on every push, so the
    /// pump wakes the moment a frame lands and video delivery is paced by the
    /// capture, never by the receive timeout. The default does nothing, for
    /// sources that never queue.
    fn set_wake(&self, _wake: Option<FrameWakeSender>) {}

    /// Clear the coalesced frame wake after serving a [`PumpWake::Frame`]
    /// token, so the next queued frame wakes the pump again (task rd33). The
    /// default does nothing, for sources that never queue.
    fn serve_wake(&self) {}

    /// Tell the source what the attached viewer asked for - the codecs it
    /// decodes, and its display's rate and size (its session request) - before
    /// the pump attaches. A source that can encode more than one codec or cap
    /// its capture rate picks the best within what the viewer takes; the
    /// default ignores it.
    fn set_viewer_request(&self, _request: &crate::protocol::SessionRequest) {}

    /// The attached viewer asked for a keyframe (issue #17): its decoder lost
    /// a reference, so the next frame should start a new GOP. A source with an
    /// encoder forces one; the default does nothing, for sources that never
    /// encode.
    fn request_keyframe(&self) {}
}

/// Where granted input events are applied on the host.
pub trait InputSink: Send + Sync {
    /// Apply one input event (only called when Control was granted).
    fn apply(&self, event: &InputEvent);

    /// Release everything held for the session (pointer grabs, key state).
    fn release_all(&self);
}

/// A source with nothing to stream: the null backend for tests and headless runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullFrameSource;

impl FrameSource for NullFrameSource {
    fn try_frame(&self) -> Option<Frame> {
        None
    }
}

/// A sink that applies nothing and holds nothing: the null backend until
/// rd11 lands.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopInputSink;

impl InputSink for NoopInputSink {
    fn apply(&self, _event: &InputEvent) {}

    fn release_all(&self) {}
}

/// A queue of frames a test (or a real backend) pushes; [`FrameSource`] pops
/// them in order. While a session pump is attached, every push also wakes it
/// (task rd33).
#[derive(Default)]
pub struct FrameQueue {
    pub frames: Mutex<VecDeque<Frame>>,
    pub wake: Mutex<FrameWaker>,
}

impl FrameQueue {
    /// A new empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one frame to stream and wake the attached pump (task rd33).
    pub fn push(&self, frame: Frame) {
        lock_state(&self.frames, "frame queue").push_back(frame);
        lock_state(&self.wake, "frame waker").notify();
    }
}

impl FrameSource for FrameQueue {
    fn try_frame(&self) -> Option<Frame> {
        lock_state(&self.frames, "frame queue").pop_front()
    }

    fn set_wake(&self, wake: Option<FrameWakeSender>) {
        lock_state(&self.wake, "frame waker").set(wake);
    }

    fn serve_wake(&self) {
        lock_state(&self.wake, "frame waker").served();
    }
}

/// A sink that records applied events, for the view-only and control tests.
#[derive(Default)]
pub struct RecordingSink {
    pub events: Mutex<Vec<InputEvent>>,
    pub released: Mutex<usize>,
}

impl RecordingSink {
    /// A new empty recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many events were applied so far.
    pub fn len(&self) -> usize {
        lock_state(&self.events, "recorded events").len()
    }

    /// Whether nothing was applied.
    pub fn is_empty(&self) -> bool {
        lock_state(&self.events, "recorded events").is_empty()
    }
}

impl InputSink for RecordingSink {
    fn apply(&self, event: &InputEvent) {
        lock_state(&self.events, "recorded events").push(event.clone());
    }

    fn release_all(&self) {
        *lock_state(&self.released, "release count") += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::poison;

    #[test]
    fn the_null_source_never_streams_and_the_null_sink_applies_nothing() {
        assert!(NullFrameSource.try_frame().is_none());
        NoopInputSink.apply(&InputEvent::Text { text: "x".into() });
        NoopInputSink.release_all();
    }

    #[test]
    fn the_queue_streams_frames_in_order() {
        let queue = FrameQueue::new();
        queue.push(Frame::new(0, 0, 1, 1, vec![1]));
        queue.push(Frame::new(1, 33, 1, 1, vec![2]));
        assert_eq!(queue.try_frame().unwrap().seq, 0);
        assert_eq!(queue.try_frame().unwrap().seq, 1);
        assert!(queue.try_frame().is_none());
    }

    #[test]
    fn the_recorder_counts_applied_events_and_releases() {
        let sink = RecordingSink::new();
        sink.apply(&InputEvent::PointerMove { x: 1, y: 2 });
        sink.apply(&InputEvent::Button {
            button: crate::protocol::MouseButton::Left,
            down: true,
        });
        assert_eq!(sink.len(), 2);
        assert!(!sink.is_empty());
        sink.release_all();
        assert_eq!(*sink.released.lock().unwrap(), 1);
    }

    /// Issue #9: a panicking holder poisons the queue and recorder locks; the
    /// next push and apply recover them and the frames and events still move.
    #[test]
    fn the_frame_queue_and_recorder_recover_poisoned_locks() {
        let queue = FrameQueue::new();
        poison(&queue.frames);
        poison(&queue.wake);
        queue.push(Frame::new(0, 0, 1, 1, vec![1]));
        assert_eq!(queue.try_frame().unwrap().seq, 0);
        queue.set_wake(None);
        queue.serve_wake();

        let sink = RecordingSink::new();
        poison(&sink.events);
        poison(&sink.released);
        sink.apply(&InputEvent::PointerMove { x: 1, y: 2 });
        assert_eq!(sink.len(), 1);
        assert!(!sink.is_empty());
        sink.release_all();
        assert_eq!(*sink.released.lock().unwrap(), 1);
    }
}
