//! The real desktop backends (task rd22, Windows in task rd29): screen capture
//! with VP8/VP9 encoding and input injection, wired into the daemon's
//! [`FrameSource`] and [`InputSink`] seams.
//!
//! The capture side runs on its own thread: it opens its own screen (the
//! `$DISPLAY` of the logged-in desktop user on desktop Unix, the virtual screen
//! on Windows), grabs the desktop and encodes every frame with the rd10
//! encoder. The packets land in a bounded queue ([`VIDEO_QUEUE_CAPACITY`]
//! frames); when the encoder falls behind the oldest queued frame is dropped and
//! counted, so memory stays bounded and the stream stays live.
//! [`DesktopFrameSource::stop`] ends the thread, and the encoder is flushed so
//! no frame is lost.
//!
//! The input side keeps one [`InputController`] behind a mutex, so the session
//! thread injects one event at a time (Xlib connections are not thread-safe;
//! both backends are `Send`, see the session crate). [`InputSink::release_all`]
//! releases every held key and button, which the session calls immediately on
//! transport loss.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rhydesk_session::{
    InputController, MouseButton as SessionMouseButton, Packet, StreamCodec, VideoCodec,
    VideoEncoder,
};

use crate::protocol::{
    Frame, InputEvent, MouseButton, SessionRequest, CODEC_H264, CODEC_VP8, CODEC_VP9,
};
use crate::source::{FrameSource, FrameWakeSender, FrameWaker, InputSink};
use crate::DaemonError;

/// The platform's screen capturer: X11 MIT-SHM on desktop Unix, the GDI
/// BitBlt capture on Windows (task rd29). Both hand the encoder the same packed
/// BGRA bytes.
#[cfg(unix)]
type ScreenCapturer = rhydesk_session::Capturer;
#[cfg(windows)]
type ScreenCapturer = rhydesk_session::WindowsCapturer;

/// The platform's input backend: XTEST on desktop Unix, SendInput on Windows
/// (task rd29).
#[cfg(unix)]
type InputBackend = rhydesk_session::X11Backend;
#[cfg(windows)]
type InputBackend = rhydesk_session::WinInputBackend;

/// Open the platform's capturer. `display` names an X display on desktop Unix
/// (the tests drive a private Xvfb); Windows has one virtual screen and no
/// display to name, so the argument is unused there.
#[cfg(unix)]
fn open_capturer(display: Option<&str>) -> Result<ScreenCapturer, DaemonError> {
    Ok(rhydesk_session::Capturer::new(display)?)
}

#[cfg(windows)]
fn open_capturer(_display: Option<&str>) -> Result<ScreenCapturer, DaemonError> {
    Ok(rhydesk_session::WindowsCapturer::new()?)
}

/// Open the platform's input backend, with the same `display` rule as the
/// capturer.
#[cfg(unix)]
fn open_input_backend(display: Option<&str>) -> Result<InputBackend, DaemonError> {
    Ok(rhydesk_session::X11Backend::open(display)?)
}

#[cfg(windows)]
fn open_input_backend(_display: Option<&str>) -> Result<InputBackend, DaemonError> {
    Ok(rhydesk_session::WinInputBackend::new()?)
}

/// Frames queued for streaming at most; the oldest is dropped when the encoder
/// falls behind, so memory stays bounded (task rd22).
pub const VIDEO_QUEUE_CAPACITY: usize = 8;

/// The capture interval: about 30 frames per second.
pub const VIDEO_INTERVAL: Duration = Duration::from_millis(33);

/// The capture interval while NVENC encodes H.264: about 60 frames per
/// second. GPU encoding costs ~2 ms a 1080p frame, and the shorter interval
/// halves the wait between a change on screen and its capture.
pub const VIDEO_INTERVAL_H264: Duration = Duration::from_millis(16);

/// The target video bitrate in kbps for the libvpx software encoder (CBR).
pub const VIDEO_BITRATE_KBPS: u32 = 2000;

/// The target bitrate in kbps for NVENC H.264. Constrained Baseline needs more
/// bits than VP9 for the same text quality, and the GPU makes them free to
/// produce; 4 Mbit/s still fits the slowest relay path measured (~11 Mbit/s).
pub const VIDEO_BITRATE_H264_KBPS: u32 = 4000;

/// Captures the desktop screen, encodes it and queues the packets for the
/// session; [`FrameSource`] pops them in order. While a session pump is
/// attached, every queued frame also wakes it (task rd33).
#[derive(Default)]
pub struct DesktopFrameSource {
    frames: Mutex<VecDeque<Frame>>,
    wake: Mutex<FrameWaker>,
    dropped: AtomicU64,
    stopped: AtomicBool,
    /// A session pump is attached: capture only then, so an idle host spends
    /// no CPU (or GPU) grabbing and encoding a screen nobody watches.
    viewing: AtomicBool,
    /// The next captured frame must be a keyframe (a viewer attached, or the
    /// queue overflowed and dropped a frame the decoder needed); the capture
    /// thread also switches codec here when the viewer's choice changed.
    resync: AtomicBool,
    /// The attached viewer decodes H.264, so NVENC is worth trying.
    h264_wanted: AtomicBool,
    /// NVENC failed to open on this host once; do not retry every session.
    nvenc_failed: AtomicBool,
}

impl DesktopFrameSource {
    /// A new empty source with no thread started yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one encoded frame, dropping and counting the oldest when the
    /// queue is already full, and wake the attached pump (task rd33).
    pub fn push(&self, frame: Frame) {
        self.push_when(frame, || true);
    }

    /// Queue a captured frame only while a viewer is attached. The check runs
    /// under the queue lock and `set_wake(None)` clears the queue after
    /// clearing `viewing`, so a frame encoded across a detach never lingers.
    fn push_if_viewing(&self, frame: Frame) {
        self.push_when(frame, || self.viewing.load(Ordering::SeqCst));
    }

    fn push_when(&self, frame: Frame, wanted: impl FnOnce() -> bool) {
        {
            let mut queue = self.frames.lock().unwrap();
            if !wanted() {
                return;
            }
            if queue.len() >= VIDEO_QUEUE_CAPACITY {
                queue.pop_front();
                self.dropped.fetch_add(1, Ordering::Relaxed);
                // The dropped frame was a reference for the ones after it: the
                // viewer cannot decode again until a keyframe, so make the next
                // one a keyframe instead of waiting out the periodic interval.
                self.resync.store(true, Ordering::Relaxed);
            }
            queue.push_back(frame);
        }
        self.wake.lock().unwrap().notify();
    }

    /// How many frames were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Ask the capture thread to stop; it flushes the encoder and exits.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// Start the capture thread: open `display` (`None` uses `$DISPLAY`),
    /// encode the root window with `codec` every `interval` at `bitrate_kbps`
    /// and queue the packets. Returns the thread handle; the caller keeps the
    /// [`Arc`] and drains it through [`FrameSource`].
    pub fn start(
        self: &Arc<Self>,
        display: Option<&str>,
        codec: VideoCodec,
        interval: Duration,
        bitrate_kbps: u32,
    ) -> Result<JoinHandle<()>, DaemonError> {
        let display = display.map(str::to_string);
        let settings = EncoderSettings {
            software: codec,
            software_kbps: bitrate_kbps,
            h264_kbps: VIDEO_BITRATE_H264_KBPS,
        };
        // Open the screen now so a daemon with no display fails at start; the
        // encoder it opens is software until a viewer asks for H.264.
        let mut worker =
            CaptureWorker::open(display.as_deref(), settings.software_stream(), &settings)?;
        let source = Arc::clone(self);
        Ok(std::thread::spawn(move || {
            let mut seq: u32 = 0;
            let mut retry = CAPTURE_RETRY_MIN;
            while !source.stopped.load(Ordering::Relaxed) {
                let started = Instant::now();
                if !source.viewing.load(Ordering::Relaxed) {
                    std::thread::sleep(interval);
                    continue;
                }
                if source.resync.swap(false, Ordering::Relaxed) {
                    let want = source.wanted_codec(&settings);
                    if worker.encoder.codec() == want {
                        worker.encoder.request_keyframe();
                    } else {
                        // A new encoder starts on a keyframe by itself.
                        match source.open_worker(display.as_deref(), want, &settings) {
                            Ok(reopened) => worker = reopened,
                            Err(error) => {
                                eprintln!("cannot switch codec: {error}");
                                worker.encoder.request_keyframe();
                            }
                        }
                    }
                }
                match worker.next_packets() {
                    Ok(packets) => {
                        retry = CAPTURE_RETRY_MIN;
                        let codec_byte = codec_byte(worker.encoder.codec());
                        for packet in packets {
                            source.push_if_viewing(Frame::with_codec(
                                codec_byte,
                                seq,
                                packet.pts as u64,
                                worker.width,
                                worker.height,
                                packet.data,
                            ));
                            seq = seq.wrapping_add(1);
                        }
                    }
                    Err(error) => {
                        // A resolution change, or a lost grab: reopen the
                        // screen at its current size instead of ending the
                        // stream. The new encoder starts on a key frame, and
                        // every frame names its own size, so the viewer follows.
                        eprintln!("capture failed: {error}; reopening the screen");
                        let want = source.wanted_codec(&settings);
                        match source.open_worker(display.as_deref(), want, &settings) {
                            Ok(reopened) => {
                                eprintln!(
                                    "capturing {}x{} ({:?})",
                                    reopened.width,
                                    reopened.height,
                                    reopened.encoder.codec()
                                );
                                worker = reopened;
                            }
                            Err(error) => {
                                eprintln!(
                                    "cannot reopen the screen: {error}; retrying in {retry:?}"
                                );
                                std::thread::sleep(retry);
                                retry = (retry * 2).min(CAPTURE_RETRY_MAX);
                            }
                        }
                        continue;
                    }
                }
                let pace = match worker.encoder.codec() {
                    StreamCodec::H264 => VIDEO_INTERVAL_H264,
                    _ => interval,
                };
                let elapsed = started.elapsed();
                if elapsed < pace {
                    std::thread::sleep(pace - elapsed);
                }
            }
            // Drain the encoder so the last frames are not lost on stop.
            match worker.encoder.flush() {
                Ok(packets) => {
                    let codec_byte = codec_byte(worker.encoder.codec());
                    for packet in packets {
                        source.push_if_viewing(Frame::with_codec(
                            codec_byte,
                            seq,
                            packet.pts as u64,
                            worker.width,
                            worker.height,
                            packet.data,
                        ));
                        seq = seq.wrapping_add(1);
                    }
                }
                Err(error) => eprintln!("encoder flush failed: {error}"),
            }
        }))
    }

    /// The codec to stream to the attached viewer: H.264 on the GPU when the
    /// viewer decodes it and NVENC has not failed here, the software codec
    /// otherwise.
    fn wanted_codec(&self, settings: &EncoderSettings) -> StreamCodec {
        if self.h264_wanted.load(Ordering::Relaxed) && !self.nvenc_failed.load(Ordering::Relaxed) {
            StreamCodec::H264
        } else {
            settings.software_stream()
        }
    }

    /// Open the screen and an encoder for `want`, falling back to software
    /// (and remembering it) when NVENC cannot open.
    fn open_worker(
        &self,
        display: Option<&str>,
        want: StreamCodec,
        settings: &EncoderSettings,
    ) -> Result<CaptureWorker, DaemonError> {
        match CaptureWorker::open(display, want, settings) {
            Err(error) if want == StreamCodec::H264 => {
                eprintln!("NVENC unavailable ({error}); streaming software video");
                self.nvenc_failed.store(true, Ordering::Relaxed);
                CaptureWorker::open(display, settings.software_stream(), settings)
            }
            other => other,
        }
    }
}

/// The wire byte for a stream codec.
fn codec_byte(codec: StreamCodec) -> u8 {
    match codec {
        StreamCodec::Vp8 => CODEC_VP8,
        StreamCodec::Vp9 => CODEC_VP9,
        StreamCodec::H264 => CODEC_H264,
    }
}

/// What the capture worker encodes with.
struct EncoderSettings {
    /// The libvpx codec for software encoding.
    software: VideoCodec,
    software_kbps: u32,
    h264_kbps: u32,
}

impl EncoderSettings {
    /// The software codec as a stream codec.
    fn software_stream(&self) -> StreamCodec {
        match self.software {
            VideoCodec::Vp8 => StreamCodec::Vp8,
            VideoCodec::Vp9 => StreamCodec::Vp9,
        }
    }
}

impl FrameSource for DesktopFrameSource {
    fn try_frame(&self) -> Option<Frame> {
        self.frames.lock().unwrap().pop_front()
    }

    fn set_wake(&self, wake: Option<FrameWakeSender>) {
        let attached = wake.is_some();
        if attached {
            self.resync.store(true, Ordering::Relaxed);
        }
        self.viewing.store(attached, Ordering::SeqCst);
        // Frames queued before this viewer are stale and start mid-GOP; after
        // a detach nobody will read them. Either way drop them (and a new
        // stream begins on a fresh keyframe).
        self.frames.lock().unwrap().clear();
        self.wake.lock().unwrap().set(wake);
    }

    fn serve_wake(&self) {
        self.wake.lock().unwrap().served();
    }

    fn set_viewer_codecs(&self, request: &SessionRequest) {
        self.h264_wanted
            .store(request.accepts(CODEC_H264), Ordering::Relaxed);
    }
}

/// One capture thread's screen connection and encoder. Both are created on the
/// calling thread and moved into exactly one spawned thread, where they live
/// and die alone: the capturer owns a screen handle no other thread opens, and
/// the libvpx context is touched by this thread only.
struct CaptureWorker {
    capturer: ScreenCapturer,
    encoder: VideoEncoder,
    width: u32,
    height: u32,
}

/// The first and the longest wait between attempts to reopen a screen that
/// cannot be captured (no display yet, or one that is going away).
const CAPTURE_RETRY_MIN: Duration = Duration::from_millis(250);
const CAPTURE_RETRY_MAX: Duration = Duration::from_secs(5);

// SAFETY: `CaptureWorker` is moved into exactly one thread and never shared;
// the capturer's screen handle is private to it (the input backend opens its
// own), so no two threads are ever inside one screen connection, which is all
// `Send` requires here. On desktop Unix `init_x_threads` has run process-wide
// before any X call, so Xlib's internal state is thread-safe; the Windows GDI
// capturer keeps its device contexts and bitmap on its own thread.
unsafe impl Send for CaptureWorker {}

impl CaptureWorker {
    /// Open the screen and an encoder sized to it.
    fn open(
        display: Option<&str>,
        want: StreamCodec,
        settings: &EncoderSettings,
    ) -> Result<Self, DaemonError> {
        let capturer = open_capturer(display)?;
        let width = capturer.width();
        let height = capturer.height();
        let encoder = match want {
            StreamCodec::H264 => VideoEncoder::h264_nvenc(width, height, settings.h264_kbps)?,
            StreamCodec::Vp8 => {
                VideoEncoder::software(VideoCodec::Vp8, width, height, settings.software_kbps)?
            }
            StreamCodec::Vp9 => {
                VideoEncoder::software(VideoCodec::Vp9, width, height, settings.software_kbps)?
            }
        };
        Ok(Self {
            capturer,
            encoder,
            width,
            height,
        })
    }

    /// Grab one screen frame and encode it into video packets.
    fn next_packets(&mut self) -> Result<Vec<Packet>, DaemonError> {
        let frame = self.capturer.frame()?;
        Ok(self.encoder.encode(frame.pts_ms as i64, frame.data)?)
    }
}

/// Injects granted input into the desktop: XTEST on desktop Unix, SendInput on
/// Windows.
pub struct DesktopInputSink {
    input: Mutex<InputController<InputBackend>>,
}

impl DesktopInputSink {
    /// Open the desktop for injection (`None` uses `$DISPLAY` on desktop Unix).
    pub fn open(display: Option<&str>) -> Result<Self, DaemonError> {
        let backend = open_input_backend(display)?;
        Ok(Self {
            input: Mutex::new(InputController::new(backend)),
        })
    }
}

impl InputSink for DesktopInputSink {
    fn apply(&self, event: &InputEvent) {
        let mut input = self.input.lock().unwrap();
        let result = match event {
            InputEvent::PointerMove { x, y } => input.move_to(i32::from(*x), i32::from(*y)),
            InputEvent::Button { button, down } => {
                let button = match button {
                    MouseButton::Left => SessionMouseButton::Left,
                    MouseButton::Right => SessionMouseButton::Right,
                    MouseButton::Middle => SessionMouseButton::Middle,
                };
                if *down {
                    input.button_down(button)
                } else {
                    input.button_up(button)
                }
            }
            InputEvent::Scroll { delta } => input.scroll_y(*delta),
            InputEvent::Key { keysym, down } => {
                if *down {
                    input.keysym_down(u64::from(*keysym))
                } else {
                    input.keysym_up(u64::from(*keysym))
                }
            }
            InputEvent::Text { text } => input.type_text(text),
        };
        if let Err(error) = result {
            // Injection only ever fails on a lost desktop, a refused injection
            // (Windows UIPI) or an unknown keysym; the session keeps running and
            // reports it.
            eprintln!("input injection failed: {error}");
        }
    }

    fn release_all(&self) {
        if let Err(error) = self.input.lock().unwrap().release_all() {
            eprintln!("release-all failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The end-to-end host tests drive a private Xvfb and read X events; there
    // is no X server on Windows to drive.
    #[cfg(unix)]
    use rhydesk_session::{
        xvfb::{
            fill_rect, lookup_string, next_event, x_access, TestConn, TestWindow, Xvfb, KEY_PRESS,
        },
        Decoder,
    };

    /// Poll for the first frame until a deadline. The capture thread needs
    /// wall time to run, so the wait is bounded by an `Instant` deadline, not
    /// a fixed sleep (AGENTS.md: no sleeps as synchronization).
    #[cfg(unix)]
    fn wait_for_frame(source: &DesktopFrameSource) -> Frame {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(frame) = source.try_frame() {
                return frame;
            }
            assert!(
                Instant::now() < deadline,
                "no frame arrived within the 10 s deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_video_queue_drops_the_oldest_frame_on_overflow() {
        let source = DesktopFrameSource::new();
        let pushed = VIDEO_QUEUE_CAPACITY as u32 + 2;
        for seq in 0..pushed {
            source.push(Frame::new(seq, 0, 1, 1, vec![seq as u8]));
        }
        assert_eq!(source.dropped(), 2, "two frames overflowed the queue");
        let mut seqs = Vec::new();
        while let Some(frame) = source.try_frame() {
            seqs.push(frame.seq);
        }
        assert_eq!(seqs, (2..pushed).collect::<Vec<u32>>());
    }

    #[cfg(unix)]
    #[test]
    fn an_idle_source_captures_nothing_until_a_viewer_attaches() {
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
        // Many capture intervals pass with nobody viewing: nothing is grabbed.
        std::thread::sleep(Duration::from_millis(100));
        assert!(source.try_frame().is_none(), "captured with no viewer");

        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        source.set_wake(Some(wake_tx));
        let first = wait_for_frame(&source);
        let mut decoder = Decoder::vp8().expect("decoder");
        assert!(
            !decoder.decode(&first.bytes).expect("decode").is_empty(),
            "the first frame after attaching decodes on its own (a keyframe)"
        );

        source.set_wake(None);
        assert!(
            source.try_frame().is_none(),
            "detaching drops queued frames"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(source.try_frame().is_none(), "kept capturing after detach");
        source.stop();
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_desktop_source_encodes_the_screen_under_xvfb() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let conn = TestConn::open(&xvfb.display).expect("the host display answers");
        fill_rect(&conn, 10, 10, 50, 50, 0xFF0000); // red on the root window

        let source = Arc::new(DesktopFrameSource::new());
        let handle = source
            .start(
                Some(&xvfb.display),
                VideoCodec::Vp8,
                Duration::from_millis(5),
                VIDEO_BITRATE_KBPS,
            )
            .expect("the desktop source starts");
        // A session pump attaching is what starts the capture.
        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        source.set_wake(Some(wake_tx));
        let frame = wait_for_frame(&source);
        source.stop();
        handle.join().unwrap();

        assert_eq!(frame.width, 1024);
        assert_eq!(frame.height, 768);
        assert_eq!(frame.codec, CODEC_VP8);
        assert!(!frame.bytes.is_empty(), "the encoder emitted no packet");

        let mut decoder = Decoder::vp8().expect("decoder");
        let mut decoded = decoder.decode(&frame.bytes).expect("decode");
        decoded.extend(decoder.flush().expect("flush"));
        assert!(!decoded.is_empty(), "the packet decoded to no frame");
        let screen = &decoded[0];
        assert_eq!((screen.width, screen.height), (1024, 768));

        // The drawn pixel (20, 20) is inside the red rectangle: BGRA order,
        // so R is byte +2. Chroma subsampling keeps the block flat, so a
        // generous threshold still proves the colour.
        let bgra = screen.to_bgra();
        let i = (20 * 1024 + 20) * 4;
        assert!(
            bgra[i + 2] > 128,
            "the red channel did not survive: {:?}",
            &bgra[i..i + 4]
        );
        assert!(bgra[i + 1] < 128);
        assert!(bgra[i] < 128);
    }

    #[cfg(unix)]
    #[test]
    fn granted_text_input_is_injected_into_the_focused_window_under_xvfb() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let conn = TestConn::open(&xvfb.display).expect("the host display answers");
        let window = TestWindow::new(&conn);
        let sink = DesktopInputSink::open(Some(&xvfb.display)).expect("the input sink opens");

        sink.apply(&InputEvent::Text { text: "Hi".into() });

        // 'H' is Shift + 'h': Shift press, 'h' press, 'h' release, Shift
        // release, then 'i' press and release - six events, two text presses.
        let mut typed = String::new();
        for _ in 0..6 {
            let ev = next_event(&conn);
            if ev.event_type() == KEY_PRESS {
                assert_eq!(
                    ev.key().window,
                    window.window,
                    "the key went to the test window"
                );
                let (text, _keysym) = lookup_string(&ev);
                typed.push_str(&text);
            }
        }
        assert_eq!(typed, "Hi");
    }
}
