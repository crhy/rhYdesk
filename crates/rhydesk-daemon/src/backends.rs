//! The real capture, encode and input backends for daemon sessions (task rd13).
//!
//! rd12 shipped the session behind the null [`FrameSource`]/[`InputSink`] seams
//! because rd10 (capture/encode) and rd11 (input) had not landed yet. They have:
//! [`rhydesk_session`] captures the root window over X11 MIT-SHM, encodes it to
//! VP9 and injects pointer/keyboard events through XTEST. [`X11FrameSource`]
//! runs that pipeline on a worker thread and queues the encoded packets for the
//! session pump; [`X11InputSink`] owns one [`InputController`] on the session
//! thread (Xlib connections are not thread-safe, and the controller is too).
//!
//! A packet larger than [`MAX_FRAME_BODY`] can never cross the transport, so
//! the source drops it and says so on stderr rather than pretending to stream
//! it. The bitrate and frame rate are start-up arguments; the first frame is
//! the keyframe, and keyframes are disabled afterwards (the rd10 encoder's
//! bandwidth setting), so a stream that loses its keyframe recovers only by
//! restarting the session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rhydesk_session::{
    Backend, Capturer, Encoder, InputController, Key, MouseButton as SessionMouseButton,
    SessionError, X11Backend,
};

use crate::protocol::{Frame, InputEvent, MouseButton, MAX_FRAME_BODY};
use crate::source::{FrameQueue, FrameSource, InputSink};
use crate::DaemonError;

/// Default VP9 bitrate in kilobits per second for a session stream.
pub const DEFAULT_BITRATE_KBPS: u32 = 1500;

/// Default captured frames per second for a session stream.
pub const DEFAULT_FPS: u32 = 10;

/// Captures, encodes and queues frames from one X display on a worker thread.
pub struct X11FrameSource {
    queue: Arc<FrameQueue>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    width: u32,
    height: u32,
}

impl X11FrameSource {
    /// Open `display` (`None` uses `$DISPLAY`), start capturing and encoding on
    /// a worker thread, and return the source the session pump drains.
    pub fn start(display: Option<&str>, bitrate_kbps: u32, fps: u32) -> Result<Self, DaemonError> {
        if fps == 0 {
            return Err(DaemonError::Argument("fps must be at least 1".into()));
        }
        // The worker thread is the only capturer in the process. A second X
        // connection that attaches MIT-SHM again is rejected by the server with
        // BadAccess, so start() does not probe with a capturer of its own; the
        // worker reports the screen size (or the failure) back over a channel so
        // a bad display still fails start-up cleanly and the daemon can fall
        // back to the null source.
        let (report_tx, report_rx) = std::sync::mpsc::channel();

        let queue = Arc::new(FrameQueue::new());
        let stop = Arc::new(AtomicBool::new(false));
        let worker_queue = Arc::clone(&queue);
        let worker_stop = Arc::clone(&stop);
        let frame_delay = Duration::from_nanos(1_000_000_000 / u64::from(fps));
        let display_owned = display.map(|name| name.to_string());
        let worker = std::thread::spawn(move || {
            // Created, used and dropped on this one thread: the Xlib
            // connection and the libvpx codec never cross threads.
            let mut capturer = match Capturer::new(display_owned.as_deref()) {
                Ok(capturer) => capturer,
                Err(error) => {
                    let _ = report_tx.send(Err(error.to_string()));
                    return;
                }
            };
            let width = capturer.width();
            let height = capturer.height();
            if report_tx.send(Ok((width, height))).is_err() {
                return;
            }
            let mut encoder = match Encoder::vp9(width, height, bitrate_kbps) {
                Ok(encoder) => encoder,
                Err(error) => {
                    eprintln!("encoder stopped: {error}");
                    return;
                }
            };
            let mut seq: u32 = 0;
            while !worker_stop.load(Ordering::Relaxed) {
                let frame = match capturer.frame() {
                    Ok(frame) => frame,
                    Err(error) => {
                        eprintln!("capture stopped: {error}");
                        break;
                    }
                };
                match encoder.encode(frame.pts_ms as i64, frame.data) {
                    Ok(packets) => {
                        for packet in packets {
                            if packet.data.len() > MAX_FRAME_BODY {
                                eprintln!(
                                    "frame {} is {} bytes, over the {} byte transport limit; dropped",
                                    seq,
                                    packet.data.len(),
                                    MAX_FRAME_BODY
                                );
                                continue;
                            }
                            worker_queue.push(Frame::new(
                                seq,
                                packet.pts as u64,
                                width,
                                height,
                                packet.data,
                            ));
                            seq = seq.wrapping_add(1);
                        }
                    }
                    Err(error) => {
                        eprintln!("encoder stopped: {error}");
                        break;
                    }
                }
                std::thread::sleep(frame_delay);
            }
        });

        let (width, height) = match report_rx.recv() {
            Ok(Ok(size)) => size,
            Ok(Err(error)) => return Err(DaemonError::Argument(error)),
            Err(_) => {
                return Err(DaemonError::Argument(
                    "the capture thread ended before it reported the screen".into(),
                ));
            }
        };

        Ok(Self {
            queue,
            stop,
            worker: Some(worker),
            width,
            height,
        })
    }

    /// The captured screen width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The captured screen height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }
}

impl FrameSource for X11FrameSource {
    fn try_frame(&self) -> Option<Frame> {
        self.queue.try_frame()
    }
}

impl Drop for X11FrameSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Applies granted input events on the host through XTEST.
pub struct X11InputSink {
    controller: Mutex<InputController<X11Backend>>,
}

impl X11InputSink {
    /// Open `display` (`None` uses `$DISPLAY`) and own its input controller.
    pub fn open(display: Option<&str>) -> Result<Self, DaemonError> {
        let backend =
            X11Backend::open(display).map_err(|error| DaemonError::Argument(error.to_string()))?;
        Ok(Self {
            controller: Mutex::new(InputController::new(backend)),
        })
    }
}

impl InputSink for X11InputSink {
    fn apply(&self, event: &InputEvent) {
        let mut controller = self.controller.lock().unwrap();
        if let Err(error) = apply_event(&mut controller, event) {
            eprintln!("input event not applied: {error}");
        }
    }

    fn release_all(&self) {
        let mut controller = self.controller.lock().unwrap();
        if let Err(error) = controller.release_all() {
            eprintln!("input release failed: {error}");
        }
    }
}

/// Apply one protocol input event through any [`Backend`]. Generic so tests
/// drive the mapping with a recording mock and no display.
pub fn apply_event<B: Backend>(
    controller: &mut InputController<B>,
    event: &InputEvent,
) -> Result<(), SessionError> {
    match event {
        InputEvent::PointerMove { x, y } => controller.move_to(i32::from(*x), i32::from(*y)),
        InputEvent::Button { button, down } => {
            let mapped = match button {
                MouseButton::Left => SessionMouseButton::Left,
                MouseButton::Right => SessionMouseButton::Right,
                MouseButton::Middle => SessionMouseButton::Middle,
            };
            if *down {
                controller.button_down(mapped)
            } else {
                controller.button_up(mapped)
            }
        }
        InputEvent::Scroll { delta } => controller.scroll_y(*delta),
        InputEvent::Key { keysym, down } => {
            let key = key_from_keysym(*keysym)
                .ok_or(SessionError::KeysymNotInKeymap(u64::from(*keysym)))?;
            if *down {
                controller.key_down(key)
            } else {
                controller.key_up(key)
            }
        }
        InputEvent::Text { text } => controller.type_text(text),
    }
}

/// Map a wire keysym back to a [`Key`]: printable ASCII and Latin-1 characters
/// (the X11 Unicode convention), the named keys the controller knows, and the
/// function keys. Anything else is `None` (the caller reports it as unmappable).
pub fn key_from_keysym(keysym: u32) -> Option<Key> {
    let value = u64::from(keysym);
    if (0x20..=0x7e).contains(&value) {
        return char::from_u32(value as u32).map(Key::Char);
    }
    if (0xa0..=0xff).contains(&value) {
        return char::from_u32(value as u32).map(Key::Char);
    }
    if (0x0100_0000..=0x0110_ffff).contains(&value) {
        return char::from_u32((value - 0x0100_0000) as u32).map(Key::Char);
    }
    match value {
        0xff0d => Some(Key::Return),
        0xff09 => Some(Key::Tab),
        0xff1b => Some(Key::Escape),
        0xff08 => Some(Key::Backspace),
        0xffff => Some(Key::Delete),
        0xff50 => Some(Key::Home),
        0xff57 => Some(Key::End),
        0xff55 => Some(Key::PageUp),
        0xff56 => Some(Key::PageDown),
        0xff53 => Some(Key::Insert),
        0xff51 => Some(Key::LeftArrow),
        0xff52 => Some(Key::UpArrow),
        0xff54 => Some(Key::RightArrow),
        0xff5b => Some(Key::DownArrow),
        0xffe1 => Some(Key::Shift),
        0xffe3 => Some(Key::Control),
        0xffe9 => Some(Key::Alt),
        0xffeb => Some(Key::Meta),
        0xffbe..=0xffc9 => {
            // F1..F12 are contiguous keysyms 0xffbe..0xffc9.
            let index = value - 0xffbe;
            [
                Key::F1,
                Key::F2,
                Key::F3,
                Key::F4,
                Key::F5,
                Key::F6,
                Key::F7,
                Key::F8,
                Key::F9,
                Key::F10,
                Key::F11,
                Key::F12,
            ]
            .get(index as usize)
            .copied()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_session::Result as SessionResult;

    /// A recording backend: every injected event is queued for the test.
    #[derive(Clone, Default)]
    struct RecordingBackend {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl RecordingBackend {
        fn record(&self, what: &str) {
            self.events.lock().unwrap().push(what.to_string());
        }

        fn log(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    impl Backend for RecordingBackend {
        fn move_pointer(&mut self, x: i32, y: i32) -> SessionResult<()> {
            self.record(&format!("move {x} {y}"));
            Ok(())
        }

        fn pointer_position(&mut self) -> SessionResult<(i32, i32)> {
            Ok((0, 0))
        }

        fn button_event(&mut self, button: u32, down: bool) -> SessionResult<()> {
            self.record(&format!(
                "button {button} {}",
                if down { "down" } else { "up" }
            ));
            Ok(())
        }

        fn key_event(&mut self, keysym: u64, down: bool) -> SessionResult<()> {
            self.record(&format!(
                "key {keysym:#x} {}",
                if down { "down" } else { "up" }
            ));
            Ok(())
        }
    }

    fn controller() -> (InputController<RecordingBackend>, RecordingBackend) {
        let backend = RecordingBackend::default();
        (InputController::new(backend.clone()), backend)
    }

    #[test]
    fn a_pointer_move_event_moves_the_pointer_to_the_absolute_position() {
        let (mut controller, backend) = controller();
        apply_event(&mut controller, &InputEvent::PointerMove { x: 640, y: 480 }).unwrap();
        assert_eq!(backend.log(), vec!["move 640 480".to_string()]);
    }

    #[test]
    fn button_events_press_and_release_the_right_x11_button_numbers() {
        let (mut controller, backend) = controller();
        apply_event(
            &mut controller,
            &InputEvent::Button {
                button: MouseButton::Left,
                down: true,
            },
        )
        .unwrap();
        apply_event(
            &mut controller,
            &InputEvent::Button {
                button: MouseButton::Left,
                down: false,
            },
        )
        .unwrap();
        assert_eq!(
            backend.log(),
            vec!["button 1 down".to_string(), "button 1 up".to_string()]
        );
    }

    #[test]
    fn a_scroll_event_clicks_the_wheel_button() {
        let (mut controller, backend) = controller();
        apply_event(&mut controller, &InputEvent::Scroll { delta: 1 }).unwrap();
        assert_eq!(
            backend.log(),
            vec!["button 5 down".to_string(), "button 5 up".to_string(),]
        );
    }

    #[test]
    fn text_events_type_every_character_and_return() {
        let (mut controller, backend) = controller();
        apply_event(&mut controller, &InputEvent::Text { text: "a\n".into() }).unwrap();
        let log = backend.log();
        assert_eq!(log[0], "key 0x61 down");
        assert_eq!(log[1], "key 0x61 up");
        assert_eq!(log[2], "key 0xff0d down");
        assert_eq!(log[3], "key 0xff0d up");
    }

    #[test]
    fn key_events_map_named_keysyms_and_reject_unknown_ones() {
        let (mut controller, backend) = controller();
        apply_event(
            &mut controller,
            &InputEvent::Key {
                keysym: 0xff0d,
                down: true,
            },
        )
        .unwrap();
        assert_eq!(backend.log()[0], "key 0xff0d down");

        let unknown = apply_event(
            &mut controller,
            &InputEvent::Key {
                keysym: 0x1234,
                down: true,
            },
        );
        assert!(matches!(
            unknown,
            Err(SessionError::KeysymNotInKeymap(0x1234))
        ));
    }

    #[test]
    fn keysym_mapping_covers_letters_latin1_unicode_and_the_named_keys() {
        assert_eq!(key_from_keysym(0x61), Some(Key::Char('a')));
        assert_eq!(key_from_keysym(0xff), Some(Key::Char('\u{ff}')));
        assert_eq!(key_from_keysym(0x0100_4e2d), Some(Key::Char('\u{4e2d}')));
        assert_eq!(key_from_keysym(0xff0d), Some(Key::Return));
        assert_eq!(key_from_keysym(0xffbe), Some(Key::F1));
        assert_eq!(key_from_keysym(0xffc9), Some(Key::F12));
        assert_eq!(key_from_keysym(0x01), None);
        assert_eq!(key_from_keysym(0x9999), None);
    }

    #[test]
    fn the_frame_source_refuses_a_zero_frame_rate() {
        assert!(matches!(
            X11FrameSource::start(Some(":99999"), DEFAULT_BITRATE_KBPS, 0),
            Err(DaemonError::Argument(_))
        ));
    }

    #[test]
    fn an_unmappable_keysym_is_reported_not_silently_dropped() {
        // The sink prints and moves on; the mapping itself must surface the
        // failure so the session log shows what was not applied.
        let (mut controller, _backend) = controller();
        let err = apply_event(
            &mut controller,
            &InputEvent::Key {
                keysym: 0x1,
                down: true,
            },
        )
        .unwrap_err();
        assert_eq!(err, SessionError::KeysymNotInKeymap(0x1));
    }
}
