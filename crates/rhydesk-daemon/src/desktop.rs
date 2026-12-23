//! The real desktop backends (task rd22, Windows in task rd29): screen capture
//! with VP8/VP9 encoding and input injection, wired into the daemon's
//! [`FrameSource`] and [`InputSink`] seams.
//!
//! The capture side runs on its own thread: it opens its own screen (the
//! `$DISPLAY` of the logged-in desktop user on desktop Unix, the virtual screen
//! on Windows), grabs the desktop and encodes every frame with the rd10
//! encoder. The packets land in a bounded queue ([`VIDEO_QUEUE_CAPACITY`]
//! frames) with an age budget ([`VIDEO_AGE_BUDGET`]): a frame the viewer has
//! waited for longer than the budget is dropped and counted, and the pacing then
//! lowers the bitrate and stretches the capture interval before the queue
//! overflows (issue #34), so memory stays bounded, the stream stays live and the
//! viewer sees the newest screen instead of a backlog.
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
/// falls behind, so memory stays bounded (task rd22). This is the hard memory
/// bound; [`VIDEO_AGE_BUDGET`] is the responsiveness bound that usually bites
/// first (issue #34).
pub const VIDEO_QUEUE_CAPACITY: usize = 8;

/// The longest a frame may wait in the queue before it is dropped: a frame the
/// viewer has waited for longer than this is stale, and the viewer wants the
/// newest screen, not a backlog (issue #34). At the 33 ms capture interval this
/// keeps about two frames queued, so the unsent age stays near one interval
/// instead of growing with the link's slow-down.
pub const VIDEO_AGE_BUDGET: Duration = Duration::from_millis(50);

/// The shortest gap between two forced keyframes. Every drop loses a reference
/// the frames after it need, so the next frame must be a keyframe - but forcing
/// one on every drop turns a slow link into a keyframe storm, the biggest frames
/// on the worst link (issue #34). Resyncs are paced instead, and the encoder's
/// own periodic keyframe covers the gap.
const KEYFRAME_GAP: Duration = Duration::from_millis(1000);

/// The lowest bitrate the pacing falls to, in kbps: enough for a readable
/// desktop, small enough that a 2 Mbit/s link can still carry it.
pub const VIDEO_BITRATE_FLOOR_KBPS: u32 = 250;

/// How often the pacing may change its bitrate and cadence. Changing the
/// bitrate reopens the encoder, so it must not happen on every frame; at 200 ms
/// a fall to the floor and a climb back to the configured bitrate both finish
/// inside the issue's one-second recovery target.
const PACING_STEP: Duration = Duration::from_millis(200);

/// How many unsent ages are kept for the p95 (issue #34): bounded memory.
const AGE_SAMPLES: usize = 256;
/// How far the capture interval may stretch under load, per-mille of the base
/// (issue #34): a slow link needs the producer to slow down enough that the
/// queue stops aging, not merely twice as slow.
const PACE_FACTOR_MAX: u32 = 8000;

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

/// Where the source's ages come from (AGENTS.md: a test injects a clock and
/// never sleeps). Production uses [`SystemClock`].
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> Instant;
}

/// The system clock.
#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// What the queue's age asks the producer to encode (issue #34).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pacing {
    /// The capture interval as a per-mille of the codec's base interval: 1000
    /// is the base, and a growing queue stretches it towards 2000.
    pub factor: u32,
    /// The target bitrate in kbps the encoder should carry.
    pub bitrate_kbps: u32,
}

/// What the producer reports about its own queue (issue #34): the numbers the
/// issue asks to instrument, bounded in memory.
#[derive(Clone, Copy, Debug, Default)]
pub struct VideoStats {
    /// Frames queued and not yet sent.
    pub queued: usize,
    /// Frames dropped for age or for the count bound.
    pub dropped: u64,
    /// Forced keyframes, paced by [`KEYFRAME_GAP`].
    pub keyframes: u64,
    /// The p95 of how long frames waited before the pump took them, in ms.
    pub age_p95_ms: u64,
    /// The bitrate the pacing last asked for, in kbps.
    pub bitrate_kbps: u32,
    /// The capture interval the pacing last asked for, per-mille of the base.
    pub pace_factor: u32,
}

/// The producer's queue and its pacing state, all under one lock.
struct Queue {
    frames: VecDeque<(Frame, Instant)>,
    /// The configured capture bitrate, in kbps.
    base_bitrate_kbps: u32,
    /// What the pacing asks for now.
    bitrate_kbps: u32,
    /// The capture interval as a per-mille of the codec's base interval.
    pace_factor: u32,
    /// When the last forced keyframe was asked for.
    last_keyframe: Option<Instant>,
    /// When the pacing last changed, so the encoder is not reopened every frame.
    last_pacing: Option<Instant>,
    /// Frames dropped since the pacing last looked, the clearest sign that
    /// production outruns the link.
    unpaced_drops: u64,
}

/// Whole milliseconds between two instants, saturating at `u64::MAX`.
fn millis(now: Instant, then: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(then).as_millis()).unwrap_or(u64::MAX)
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            base_bitrate_kbps: 0,
            bitrate_kbps: 0,
            // A queue that never started captures at its base interval.
            pace_factor: 1000,
            last_keyframe: None,
            last_pacing: None,
            unpaced_drops: 0,
        }
    }
}

impl Queue {
    /// Drop everything older than the age budget and everything past the count
    /// bound, then ask for less video when the backlog was old.
    fn admit(&mut self, frame: Frame, now: Instant) -> (u64, bool, Vec<u64>) {
        // The backlog's age before the drops: what the pacing reacts to. After
        // the drops the newest frame is always fresh, so measuring afterwards
        // would never see the overload.
        let backlog = self
            .frames
            .front()
            .map(|(_, captured)| now.saturating_duration_since(*captured))
            .unwrap_or(Duration::ZERO);
        let mut dropped = 0u64;
        // The ages of the frames that are dropped, so the p95 sees the backlog
        // the viewer never received and not only the frames the pump took.
        let mut aged = Vec::new();
        // The age budget (issue #34): a frame the viewer has waited for longer
        // than the budget is stale, so the newest screen wins over the backlog.
        while let Some((_, captured)) = self.frames.front() {
            if now.saturating_duration_since(*captured) < VIDEO_AGE_BUDGET {
                break;
            }
            let (_, captured) = self.frames.pop_front().expect("the front pops");
            aged.push(millis(now, captured));
            dropped += 1;
        }
        if self.frames.len() >= VIDEO_QUEUE_CAPACITY {
            let (_, captured) = self.frames.pop_front().expect("the front pops");
            aged.push(millis(now, captured));
            dropped += 1;
        }
        self.frames.push_back((frame, now));

        // A drop loses a reference the frames after it need. Forcing a
        // keyframe on every drop would put the biggest frames on the worst
        // link, so resyncs are paced and the encoder's periodic keyframe
        // covers the gap between them.
        let mut resync = false;
        if dropped > 0 {
            let paced = match self.last_keyframe {
                Some(at) => now.saturating_duration_since(at) >= KEYFRAME_GAP,
                None => true,
            };
            if paced {
                self.last_keyframe = Some(now);
                resync = true;
            }
        }
        self.unpaced_drops += dropped;
        self.pace(backlog, now);
        (dropped, resync, aged)
    }

    /// Encode less and capture less often when the backlog is old, and step
    /// back towards the configured settings when it is young again (issue
    /// #34). Changes are paced so the encoder is not reopened every frame.
    fn pace(&mut self, backlog: Duration, now: Instant) {
        if let Some(at) = self.last_pacing {
            if now.saturating_duration_since(at) < PACING_STEP {
                return;
            }
        }
        self.last_pacing = Some(now);
        let dropping = std::mem::take(&mut self.unpaced_drops) > 0;
        if dropping || backlog > VIDEO_AGE_BUDGET {
            self.bitrate_kbps = (self.bitrate_kbps / 2).max(VIDEO_BITRATE_FLOOR_KBPS);
            self.pace_factor = (self.pace_factor * 3 / 2).min(PACE_FACTOR_MAX);
        } else if self.bitrate_kbps < self.base_bitrate_kbps || self.pace_factor > 1000 {
            self.bitrate_kbps = (self.bitrate_kbps * 2).min(self.base_bitrate_kbps);
            self.pace_factor = (self.pace_factor / 2).max(1000);
        }
    }
}

/// The unsent ages of the last [`AGE_SAMPLES`] frames, for the p95.
#[derive(Default)]
struct Ages {
    samples: VecDeque<u64>,
}

impl Ages {
    fn record(&mut self, millis: u64) {
        if self.samples.len() == AGE_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(millis);
    }

    fn p95_ms(&self) -> u64 {
        let mut sorted: Vec<u64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        if sorted.is_empty() {
            return 0;
        }
        let index = (sorted.len() * 95).div_ceil(100).saturating_sub(1);
        sorted[index]
    }
}

/// Captures the desktop screen, encodes it and queues the packets for the
/// session; [`FrameSource`] pops them in order. While a session pump is
/// attached, every queued frame also wakes it (task rd33).
pub struct DesktopFrameSource {
    queue: Mutex<Queue>,
    clock: Arc<dyn Clock>,
    wake: Mutex<FrameWaker>,
    dropped: AtomicU64,
    keyframes: AtomicU64,
    ages: Mutex<Ages>,
    stopped: AtomicBool,
    /// A session pump is attached: capture only then, so an idle host spends
    /// no CPU (or GPU) grabbing and encoding a screen nobody watches.
    viewing: AtomicBool,
    /// The next captured frame must be a keyframe (a viewer attached, or the
    /// queue dropped a frame the decoder needed); the capture thread also
    /// switches codec here when the viewer's choice changed.
    resync: AtomicBool,
    /// The attached viewer decodes H.264, so NVENC is worth trying.
    h264_wanted: AtomicBool,
    /// NVENC failed to open on this host once; do not retry every session.
    nvenc_failed: AtomicBool,
}

impl Default for DesktopFrameSource {
    fn default() -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            clock: Arc::new(SystemClock),
            wake: Mutex::new(FrameWaker::default()),
            dropped: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            ages: Mutex::new(Ages::default()),
            stopped: AtomicBool::new(false),
            viewing: AtomicBool::new(false),
            resync: AtomicBool::new(false),
            h264_wanted: AtomicBool::new(false),
            nvenc_failed: AtomicBool::new(false),
        }
    }
}

impl DesktopFrameSource {
    /// A new empty source with no thread started yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A source whose ages come from `clock` (tests step one by hand).
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            ..Self::default()
        }
    }

    /// Set the configured capture bitrate the pacing starts from; [`Self::start`]
    /// does this for a running source.
    fn seed(&self, bitrate_kbps: u32) {
        let mut queue = self.queue.lock().unwrap();
        queue.base_bitrate_kbps = bitrate_kbps;
        queue.bitrate_kbps = bitrate_kbps;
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
        let now = self.clock.now();
        let (dropped, resync, aged) = {
            let mut queue = self.queue.lock().unwrap();
            if !wanted() {
                return;
            }
            queue.admit(frame, now)
        };
        if dropped > 0 {
            self.dropped.fetch_add(dropped, Ordering::Relaxed);
            let mut ages = self.ages.lock().unwrap();
            for age in aged {
                ages.record(age);
            }
        }
        if resync {
            self.keyframes.fetch_add(1, Ordering::Relaxed);
            self.resync.store(true, Ordering::Relaxed);
        }
        self.wake.lock().unwrap().notify();
    }

    /// What the queue's age asks the capture thread to encode (issue #34).
    pub fn pacing(&self) -> Pacing {
        let queue = self.queue.lock().unwrap();
        Pacing {
            factor: queue.pace_factor,
            bitrate_kbps: queue.bitrate_kbps,
        }
    }

    /// How many frames were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// What the producer reports about its queue (issue #34).
    pub fn stats(&self) -> VideoStats {
        let queue = self.queue.lock().unwrap();
        VideoStats {
            queued: queue.frames.len(),
            dropped: self.dropped.load(Ordering::Relaxed),
            keyframes: self.keyframes.load(Ordering::Relaxed),
            age_p95_ms: self.ages.lock().unwrap().p95_ms(),
            bitrate_kbps: queue.bitrate_kbps,
            pace_factor: queue.pace_factor,
        }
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
        // The pacing starts at the configured settings and moves from there.
        self.seed(bitrate_kbps);
        // Open the screen now so a daemon with no display fails at start; the
        // encoder it opens is software until a viewer asks for H.264.
        let mut worker =
            CaptureWorker::open(display.as_deref(), settings.software_stream(), &settings)?;
        let source = Arc::clone(self);
        Ok(std::thread::spawn(move || {
            let mut seq: u32 = 0;
            let mut retry = CAPTURE_RETRY_MIN;
            // The bitrate the encoder currently carries, so the pacing reopens
            // it only when the queue's age asks for a different one.
            let mut applied_bitrate = bitrate_kbps;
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
                // The queue's age asks for a bitrate before the overload
                // (issue #34): reopens the encoder, whose first frame is a
                // keyframe, so the viewer resumes from a decodable boundary.
                let pacing = source.pacing();
                if pacing.bitrate_kbps != applied_bitrate {
                    if let Err(error) = worker.encoder.set_bitrate(pacing.bitrate_kbps) {
                        eprintln!("cannot set the video bitrate: {error}");
                    }
                    applied_bitrate = pacing.bitrate_kbps;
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
                let base = match worker.encoder.codec() {
                    StreamCodec::H264 => VIDEO_INTERVAL_H264,
                    _ => interval,
                };
                // A growing queue stretches the capture interval too, so the
                // producer slows down before the queue overflows (issue #34).
                let pace = base * pacing.factor / 1000;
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
        let (frame, captured) = self.queue.lock().unwrap().frames.pop_front()?;
        // The unsent age (issue #34): how long this frame waited in the queue
        // before the pump took it. Bounded: the last AGE_SAMPLES of them.
        let millis = self
            .clock
            .now()
            .saturating_duration_since(captured)
            .as_millis();
        self.ages
            .lock()
            .unwrap()
            .record(u64::try_from(millis).unwrap_or(u64::MAX));
        Some(frame)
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
        self.queue.lock().unwrap().frames.clear();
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

    fn stepped(bitrate_kbps: u32) -> (Arc<StepClock>, DesktopFrameSource) {
        let clock = Arc::new(StepClock::new());
        let source = DesktopFrameSource::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        source.seed(bitrate_kbps);
        (clock, source)
    }

    #[test]
    fn the_video_queue_drops_the_oldest_frame_on_overflow() {
        let source = Arc::new(DesktopFrameSource::new());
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

    /// Issue #34: the queue is bounded by age, not only by count, so a frame the
    /// viewer has waited for longer than the budget is dropped even when the
    /// queue is nowhere near [`VIDEO_QUEUE_CAPACITY`].
    #[test]
    fn a_frame_that_waited_past_the_age_budget_is_dropped() {
        let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
        source.push(Frame::new(0, 0, 1, 1, vec![0]));
        clock.advance(VIDEO_AGE_BUDGET.as_millis() as u64 + 10);
        source.push(Frame::new(1, 60, 1, 1, vec![1]));

        assert_eq!(source.dropped(), 1, "the stale frame was dropped");
        assert_eq!(source.try_frame().expect("the newest frame").seq, 1);
        assert!(
            source.try_frame().is_none(),
            "only the newest frame is left"
        );
    }

    /// Issue #34: the producer reacts to the backlog's age before the queue
    /// overflows - a lower bitrate and a slower cadence - and steps back towards
    /// the configured settings once the pump drains it.
    #[test]
    fn the_producer_encodes_less_and_slows_down_while_the_queue_ages() {
        let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
        source.push(Frame::new(0, 0, 1, 1, vec![0]));
        assert_eq!(
            source.pacing(),
            Pacing {
                factor: 1000,
                bitrate_kbps: VIDEO_BITRATE_KBPS
            },
            "an empty queue asks for the configured settings"
        );

        // The viewer stops reading: the backlog is older than the budget.
        clock.advance(300);
        source.push(Frame::new(1, 300, 1, 1, vec![1]));
        let slowed = source.pacing();
        assert!(
            slowed.bitrate_kbps < VIDEO_BITRATE_KBPS,
            "the bitrate did not fall: {}",
            slowed.bitrate_kbps
        );
        assert!(
            slowed.factor > 1000,
            "the cadence did not stretch: {}",
            slowed.factor
        );

        // The pump drains the queue and the link recovers.
        source.try_frame();
        clock.advance(PACING_STEP.as_millis() as u64);
        source.push(Frame::new(2, 500, 1, 1, vec![2]));
        assert_eq!(
            source.pacing(),
            Pacing {
                factor: 1000,
                bitrate_kbps: VIDEO_BITRATE_KBPS
            },
            "a drained queue restores the configured settings"
        );
    }

    /// Issue #34: a drop loses a reference the frames after it need, but forcing
    /// a keyframe on every drop puts the biggest frames on the worst link.
    #[test]
    fn forced_keyframes_are_paced_while_a_slow_link_drops() {
        let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
        source.push(Frame::new(0, 0, 1, 1, vec![0]));
        // Ten frames a stalled viewer cannot carry, one every 10 ms.
        for seq in 1..11u32 {
            clock.advance(10);
            source.push(Frame::new(seq, u64::from(seq) * 10, 1, 1, vec![seq as u8]));
        }
        assert!(source.dropped() > 0, "the stalled viewer dropped frames");
        assert_eq!(
            source.stats().keyframes,
            1,
            "one keyframe per {KEYFRAME_GAP:?}, not one per drop"
        );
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
