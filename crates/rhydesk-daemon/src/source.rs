//! The capture and input seams (task rd12; the real backends landed in task
//! rd22).
//!
//! The session loop drives [`FrameSource`] and [`InputSink`]. The real X11
//! capture and input backends implement both seams in [`crate::desktop`]; the
//! null and queue implementations here are test doubles that keep the session
//! loop honest: no frames stream and no input is applied, and nothing pretends
//! otherwise.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::protocol::{Frame, InputEvent};

/// The encoded frames the daemon streams to the controller.
pub trait FrameSource: Send + Sync {
    /// The next frame ready to stream, or `None` when there is none yet.
    fn try_frame(&self) -> Option<Frame>;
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
/// them in order.
#[derive(Default)]
pub struct FrameQueue {
    frames: Mutex<VecDeque<Frame>>,
}

impl FrameQueue {
    /// A new empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one frame to stream.
    pub fn push(&self, frame: Frame) {
        self.frames.lock().unwrap().push_back(frame);
    }
}

impl FrameSource for FrameQueue {
    fn try_frame(&self) -> Option<Frame> {
        self.frames.lock().unwrap().pop_front()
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
        self.events.lock().unwrap().len()
    }

    /// Whether nothing was applied.
    pub fn is_empty(&self) -> bool {
        self.events.lock().unwrap().is_empty()
    }
}

impl InputSink for RecordingSink {
    fn apply(&self, event: &InputEvent) {
        self.events.lock().unwrap().push(event.clone());
    }

    fn release_all(&self) {
        *self.released.lock().unwrap() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
