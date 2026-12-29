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
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rhydesk_session::{
    InputController, MouseButton as SessionMouseButton, Packet, StreamCodec, VideoCodec,
    VideoEncoder,
};

use crate::lock::lock_state;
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

/// The highest bitrate a fast link is given, in kbps (issue #38). A screen
/// full of small text needs about 500 KB to be sharp; at the configured
/// 2 Mbit/s that took several seconds of blur after every large change.
pub const VIDEO_BITRATE_CEILING_KBPS: u32 = 50_000;

/// What a new viewer's session starts at, in kbps (issue #38). TailRemote
/// starts at 12 Mbit/s for the same reason: the first picture is the largest,
/// and a slow link says so within a few frames.
pub const VIDEO_BITRATE_START_KBPS: u32 = 8_000;

/// Past the configured bitrate, a frame that waits this long says that the
/// last climb was too much (issue #38).
const EARLY_BACKLOG: Duration = Duration::from_millis(40);

/// How long the pacing remembers a bitrate the link could not carry, so a
/// slow link is not driven into a backlog again and again (issue #38).
const LINK_LIMIT_MEMORY: Duration = Duration::from_secs(10);

/// How soon the producer looks again whether the link took the last frame.
const LINK_BUSY_WAIT: Duration = Duration::from_millis(4);

/// How often the pacing may change its bitrate and cadence. At 200 ms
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

/// The highest rate the host captures at, whatever the viewer negotiates
/// (issue #33): 60 and 120 Hz are the negotiated targets.
const MAX_CAPTURE_HZ: u16 = 120;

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
    /// Encoded bits queued lately: the bitrate only climbs past the
    /// configured one while the picture really uses it.
    recent_bits: u64,
    /// A drop still needs its keyframe: the last one was too recent.
    resync_owed: bool,
    /// The most this link carried lately and when that was learnt.
    link_limit: Option<(u32, Instant)>,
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
            recent_bits: 0,
            resync_owed: false,
            link_limit: None,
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
        let backlog = self.backlog(now);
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
        self.recent_bits += frame.bytes.len() as u64 * 8;
        self.frames.push_back((frame, now));

        // A drop loses a reference the frames after it need. Forcing a
        // keyframe on every drop would put the biggest frames on the worst
        // link, so resyncs are paced; one that has to wait stays owed, because
        // no periodic keyframe repairs the picture (issue #38).
        let mut resync = false;
        self.resync_owed |= dropped > 0;
        if self.resync_owed {
            let paced = match self.last_keyframe {
                Some(at) => now.saturating_duration_since(at) >= KEYFRAME_GAP,
                None => true,
            };
            if paced {
                self.last_keyframe = Some(now);
                self.resync_owed = false;
                resync = true;
            }
        }
        self.unpaced_drops += dropped;
        self.pace(backlog, now);
        (dropped, resync, aged)
    }

    /// How long the oldest unsent frame has waited.
    fn backlog(&self, now: Instant) -> Duration {
        self.frames
            .front()
            .map(|(_, captured)| now.saturating_duration_since(*captured))
            .unwrap_or(Duration::ZERO)
    }

    /// Encode less and capture less often when the backlog is old, and step
    /// back up when it is young again (issue #34). Up to the configured
    /// bitrate that needs no more than a young queue. Past it (issue #38) the
    /// picture must also be using what it has: a quiet screen says nothing
    /// about the link, and a guess would make the next change arrive late.
    fn pace(&mut self, backlog: Duration, now: Instant) {
        let elapsed = match self.last_pacing {
            Some(at) => now.saturating_duration_since(at),
            None => Duration::ZERO,
        };
        if self.last_pacing.is_some() && elapsed < PACING_STEP {
            return;
        }
        self.last_pacing = Some(now);
        // Half of the last step's bits still count: an encoder pays for one
        // large frame with several tiny ones.
        let used =
            u128::from(self.recent_bits) * 2 >= u128::from(self.bitrate_kbps) * elapsed.as_millis();
        self.recent_bits /= 2;
        let dropping = std::mem::take(&mut self.unpaced_drops) > 0;
        if dropping || backlog > VIDEO_AGE_BUDGET {
            if self.bitrate_kbps > self.base_bitrate_kbps {
                self.link_limit = Some((self.bitrate_kbps / 4 * 3, now));
            }
            // A stall falls below the configured bitrate at once, from
            // however high the link had climbed.
            let from = self.bitrate_kbps.min(self.base_bitrate_kbps);
            self.bitrate_kbps = (from / 2).max(VIDEO_BITRATE_FLOOR_KBPS);
            self.pace_factor = (self.pace_factor * 3 / 2).min(PACE_FACTOR_MAX);
            return;
        }
        self.pace_factor = (self.pace_factor / 2).max(1000);
        if self.bitrate_kbps > self.base_bitrate_kbps && backlog > EARLY_BACKLOG {
            // Climbed a step too far: go back before it can be felt.
            let limit = (self.bitrate_kbps / 4 * 3).max(self.base_bitrate_kbps);
            self.link_limit = Some((limit, now));
            self.bitrate_kbps = limit;
        } else if self.bitrate_kbps < self.base_bitrate_kbps {
            self.bitrate_kbps = (self.bitrate_kbps * 2).min(self.base_bitrate_kbps);
        } else if used && backlog.is_zero() && elapsed > Duration::ZERO {
            let mut top = VIDEO_BITRATE_CEILING_KBPS;
            if let Some((limit, at)) = self.link_limit {
                if now.saturating_duration_since(at) < LINK_LIMIT_MEMORY {
                    top = top.min(limit);
                }
            }
            let top = top.max(self.base_bitrate_kbps);
            self.bitrate_kbps = (self.bitrate_kbps / 2 * 3).min(top);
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

/// Wakes the capture thread when the controller's input lands (task tr1): the
/// next grab starts at once instead of after the rest of the period, so a
/// keystroke is captured by the frame that follows it rather than by one a full
/// period later. TailRemote's capture is stream-driven the same way - a frame is
/// grabbed when the screen produces one, never on a fixed sleep - and on a 60 Hz
/// host that difference is half the input-to-display delay.
#[derive(Default)]
pub struct InputWake {
    noted: Mutex<bool>,
    wake: Condvar,
}

impl InputWake {
    /// Note that input arrived: the capture thread's wait ends early.
    pub fn note(&self) {
        let mut noted = lock_state(&self.noted, "input wake");
        *noted = true;
        self.wake.notify_one();
    }

    /// Wait for up to `timeout`, ending early when input is noted. Returns true
    /// when a note was taken (the capture thread grabs now), false on timeout.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut noted = lock_state(&self.noted, "input wake");
        loop {
            if *noted {
                *noted = false;
                return true;
            }
            let (guarded, waited) = self
                .wake
                .wait_timeout(noted, timeout)
                .unwrap_or_else(|error| panic!("the input wake lock failed: {error}"));
            noted = guarded;
            if waited.timed_out() {
                return false;
            }
        }
    }
}

/// Captures the desktop screen, encodes it and queues the packets for the
/// session; [`FrameSource`] pops them in order. While a session pump is
/// attached, every queued frame also wakes it (task rd33).
pub struct DesktopFrameSource {
    queue: Mutex<Queue>,
    clock: Arc<dyn Clock>,
    wake: Mutex<FrameWaker>,
    /// The controller's input lands here, so the capture thread grabs at once
    /// instead of after the rest of its period (task tr1).
    input_wake: Arc<InputWake>,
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
    /// The attached viewer decodes VP9 I444 (issue #38), so the software
    /// encoder carries full-resolution chroma when it streams VP9.
    i444_wanted: AtomicBool,
    /// NVENC failed to open on this host once; do not retry every session.
    nvenc_failed: AtomicBool,
    /// Whether the screen has settled: the settle frames after the last
    /// change are all encoded, so a still screen costs no more grabs.
    settled: AtomicBool,
    /// Issue #35's counts, kept across encoder restarts: screen grabs
    /// performed, grabs the change signal flagged as moved, encoder runs, and
    /// wire bytes queued for the viewer.
    captures: AtomicU64,
    changes: AtomicU64,
    encoded: AtomicU64,
    bytes: AtomicU64,
    /// The capture rate the attached viewer negotiated, in Hz (issue #33);
    /// 0 means it advertised nothing and the default schedule runs.
    wanted_rate_hz: AtomicU16,
    /// The size the attached viewer advertised (issue #33); 0 means unknown.
    viewer_width: AtomicU32,
    viewer_height: AtomicU32,
    /// The last measured stage times in microseconds (issue #33): the screen
    /// grab, the BGRA→I420 conversion, the codec pass, and how long the last
    /// frame waited in the queue before the session pump took it.
    last_capture_us: AtomicU64,
    last_convert_us: AtomicU64,
    last_encode_us: AtomicU64,
    last_queue_us: AtomicU64,
}

/// The last measured stage times of the capture pipeline, in microseconds
/// (issue #33): grab, conversion, codec pass and queue wait, each on its own.
#[derive(Clone, Copy, Debug)]
pub struct StageMicros {
    /// How long the last screen grab took.
    pub capture: u64,
    /// How long the last BGRA→I420 conversion took.
    pub convert: u64,
    /// How long the last codec pass took.
    pub encode: u64,
    /// How long the last frame waited in the queue before the pump took it.
    pub queue: u64,
}

impl Default for DesktopFrameSource {
    fn default() -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            clock: Arc::new(SystemClock),
            wake: Mutex::new(FrameWaker::default()),
            input_wake: Arc::new(InputWake::default()),
            dropped: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            ages: Mutex::new(Ages::default()),
            stopped: AtomicBool::new(false),
            viewing: AtomicBool::new(false),
            resync: AtomicBool::new(false),
            h264_wanted: AtomicBool::new(false),
            i444_wanted: AtomicBool::new(false),
            nvenc_failed: AtomicBool::new(false),
            settled: AtomicBool::new(false),
            captures: AtomicU64::new(0),
            changes: AtomicU64::new(0),
            encoded: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            wanted_rate_hz: AtomicU16::new(0),
            viewer_width: AtomicU32::new(0),
            viewer_height: AtomicU32::new(0),
            last_capture_us: AtomicU64::new(0),
            last_convert_us: AtomicU64::new(0),
            last_encode_us: AtomicU64::new(0),
            last_queue_us: AtomicU64::new(0),
        }
    }
}

impl DesktopFrameSource {
    /// A new empty source with no thread started yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A source whose capture thread wakes on the input the sink notes (task
    /// tr1): the daemon gives the same wake to the sink and the source.
    pub fn with_input_wake(input_wake: Arc<InputWake>) -> Self {
        Self {
            input_wake,
            ..Self::default()
        }
    }

    /// The wake the capture thread waits on, for the input sink to note.
    pub fn input_wake(&self) -> Arc<InputWake> {
        Arc::clone(&self.input_wake)
    }

    /// A source whose ages come from `clock` (tests step one by hand).
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            ..Self::default()
        }
    }

    /// Set the configured capture bitrate the pacing starts from; [`Self::start`]
    /// does this for a running source. Tests with an injected clock seed it too,
    /// so the pacing falls from and recovers to a known base (issue #2).
    pub fn seed(&self, bitrate_kbps: u32) {
        let mut queue = lock_state(&self.queue, "frame queue");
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
        self.bytes
            .fetch_add(frame.bytes.len() as u64, Ordering::Relaxed);
        self.push_when(frame, || self.viewing.load(Ordering::SeqCst));
    }

    fn push_when(&self, frame: Frame, wanted: impl FnOnce() -> bool) {
        let now = self.clock.now();
        let (dropped, resync, aged) = {
            let mut queue = lock_state(&self.queue, "frame queue");
            if !wanted() {
                return;
            }
            queue.admit(frame, now)
        };
        if dropped > 0 {
            self.dropped.fetch_add(dropped, Ordering::Relaxed);
            let mut ages = lock_state(&self.ages, "frame ages");
            for age in aged {
                ages.record(age);
            }
        }
        if resync {
            self.keyframes.fetch_add(1, Ordering::Relaxed);
            self.resync.store(true, Ordering::Relaxed);
        }
        lock_state(&self.wake, "frame waker").notify();
    }

    /// Whether the last frame is still waiting to be sent (issue #38). Encoding
    /// another one now would only have to be thrown away, and the encoder would
    /// then have to start the picture afresh; the newest screen is captured
    /// when the link is ready for it instead.
    pub fn link_is_busy(&self) -> bool {
        let now = self.clock.now();
        let mut queue = lock_state(&self.queue, "frame queue");
        if queue.frames.is_empty() {
            return false;
        }
        let backlog = queue.backlog(now);
        queue.pace(backlog, now);
        true
    }

    /// What the queue's age asks the capture thread to encode (issue #34).
    pub fn pacing(&self) -> Pacing {
        let queue = lock_state(&self.queue, "frame queue");
        Pacing {
            factor: queue.pace_factor,
            bitrate_kbps: queue.bitrate_kbps,
        }
    }

    /// How many frames were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Screen grabs performed since start (issue #35's measurement).
    pub fn captures(&self) -> u64 {
        self.captures.load(Ordering::Relaxed)
    }

    /// Whether the screen has settled since the last change: the settle
    /// frames are all encoded, so a still screen costs no more grabs. A test
    /// waits on this instead of the clock: however long a slow host takes,
    /// the settle is counted in frames, not in seconds.
    pub fn settled(&self) -> bool {
        self.settled.load(Ordering::Relaxed)
    }

    /// Grabs the change signal flagged as moved, or forced frames the signal
    /// was not asked about (issue #35's measurement).
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// Encoder runs since start (issue #35's measurement).
    pub fn encoded(&self) -> u64 {
        self.encoded.load(Ordering::Relaxed)
    }

    /// Wire bytes queued for the viewer since start (issue #35's measurement).
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Whether the queue's age asks for less video: the capture pacer counts
    /// it as overload next to a frame whose work outlasted its period
    /// (issue #33).
    pub fn queue_pressure(&self) -> bool {
        lock_state(&self.queue, "frame queue").pace_factor > 1000
    }

    /// The size the attached viewer advertised (issue #33); (0, 0) when it
    /// advertised nothing.
    pub fn viewer_size(&self) -> (u32, u32) {
        (
            self.viewer_width.load(Ordering::Relaxed),
            self.viewer_height.load(Ordering::Relaxed),
        )
    }

    /// The capture rate the viewer negotiated, capped at [`MAX_CAPTURE_HZ`];
    /// 0 when the viewer advertised nothing and the default schedule runs.
    pub fn negotiated_ceiling_hz(&self) -> u16 {
        let rate = self.wanted_rate_hz.load(Ordering::Relaxed);
        rate.min(MAX_CAPTURE_HZ)
    }

    /// The last measured stage times of the capture pipeline (issue #33).
    pub fn stage_micros(&self) -> StageMicros {
        StageMicros {
            capture: self.last_capture_us.load(Ordering::Relaxed),
            convert: self.last_convert_us.load(Ordering::Relaxed),
            encode: self.last_encode_us.load(Ordering::Relaxed),
            queue: self.last_queue_us.load(Ordering::Relaxed),
        }
    }

    /// Record one frame's stage times (issue #33), each on its own.
    fn record_stages(&self, timings: &CaptureTimings) {
        self.last_capture_us.store(
            u64::try_from(timings.capture.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.last_convert_us.store(
            u64::try_from(timings.convert.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.last_encode_us.store(
            u64::try_from(timings.encode.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// What the producer reports about its queue (issue #34).
    pub fn stats(&self) -> VideoStats {
        let queue = lock_state(&self.queue, "frame queue");
        VideoStats {
            queued: queue.frames.len(),
            dropped: self.dropped.load(Ordering::Relaxed),
            keyframes: self.keyframes.load(Ordering::Relaxed),
            age_p95_ms: lock_state(&self.ages, "frame ages").p95_ms(),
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
        let mut worker = CaptureWorker::open(
            display.as_deref(),
            settings.software_stream(),
            &settings,
            false,
        )?;
        let source = Arc::clone(self);
        Ok(std::thread::spawn(move || {
            let mut seq: u32 = 0;
            let mut retry = CAPTURE_RETRY_MIN;
            // The bitrate the encoder currently carries, so the pacing reopens
            // it only when the queue's age asks for a different one.
            let mut applied_bitrate = bitrate_kbps;
            // The negotiated capture rate (issue #33): ceiling 0 keeps the
            // default schedule until a viewer advertises a rate.
            let mut pacer = CapturePacer::new(0, interval);
            while !source.stopped.load(Ordering::Relaxed) {
                let started = Instant::now();
                if !source.viewing.load(Ordering::Relaxed) {
                    std::thread::sleep(pacer.period());
                    continue;
                }
                let resync = source.resync.swap(false, Ordering::Relaxed);
                if resync {
                    let want = source.wanted_codec(&settings);
                    if worker.encoder.codec() == want
                        && worker.encoder.i444() == source.wants_i444(want)
                    {
                        worker.encoder.request_keyframe();
                    } else {
                        // A new encoder starts on a keyframe by itself.
                        match source.open_worker(
                            display.as_deref(),
                            want,
                            &settings,
                            source.wants_i444(want),
                        ) {
                            Ok(reopened) => worker = reopened,
                            Err(error) => {
                                eprintln!("cannot switch codec: {error}");
                                worker.encoder.request_keyframe();
                            }
                        }
                    }
                }
                // The queue's age asks for a bitrate before the overload
                // (issue #34); the encoder keeps running through the change.
                let pacing = source.pacing();
                if pacing.bitrate_kbps != applied_bitrate {
                    if let Err(error) = worker.encoder.set_bitrate(pacing.bitrate_kbps) {
                        eprintln!("cannot set the video bitrate: {error}");
                    }
                    applied_bitrate = pacing.bitrate_kbps;
                }
                // Issue #33: cap the capture rate on what the viewer asked
                // for and on the screen's own refresh; 0 means the default
                // schedule, whose period follows the codec.
                let mut ceiling = source.negotiated_ceiling_hz();
                if let Some(refresh) = worker.source_refresh_hz {
                    ceiling = ceiling.min(refresh);
                }
                if ceiling != pacer.ceiling {
                    pacer.set_ceiling(ceiling);
                }
                if ceiling == 0 {
                    pacer.set_default_period(match worker.encoder.codec() {
                        StreamCodec::H264 => VIDEO_INTERVAL_H264,
                        _ => interval,
                    });
                }
                if source.link_is_busy() {
                    std::thread::sleep(LINK_BUSY_WAIT);
                    continue;
                }
                match worker.next_packets(resync) {
                    Ok((outcome, timings)) => {
                        retry = CAPTURE_RETRY_MIN;
                        // Issue #35's counters: grabs, changes the signal
                        // flagged, encoder runs.
                        source.captures.fetch_add(outcome.grabs, Ordering::Relaxed);
                        source.changes.fetch_add(outcome.changes, Ordering::Relaxed);
                        source.encoded.fetch_add(outcome.encodes, Ordering::Relaxed);
                        source
                            .settled
                            .store(worker.still.settled(), Ordering::Relaxed);
                        source.record_stages(&timings);
                        // Issue #33: the pipeline's work for this frame, and
                        // whether the queue's age says the producer outran the
                        // link.
                        pacer.observe(timings.total(), source.queue_pressure());
                        let codec_byte = codec_byte(worker.encoder.codec());
                        for packet in outcome.packets {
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
                        match source.open_worker(
                            display.as_deref(),
                            want,
                            &settings,
                            source.wants_i444(want),
                        ) {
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
                // Deadline pacing (issue #33): the next capture is one period
                // after this one started, so work that outlasted the period
                // misses its deadline instead of catching up in a burst. A
                // growing queue stretches the period too (issue #34). The wait
                // ends early when the controller's input lands (task tr1), so a
                // keystroke is grabbed by the next frame instead of one a full
                // period later.
                let period = pacer.period() * pacing.factor / 1000;
                let deadline = started + period;
                let now = Instant::now();
                if deadline > now {
                    source.input_wake.wait(deadline - now);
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

    /// Full-resolution colour: only VP9 carries it, and only a viewer that
    /// said it can decode it gets it (issue #38).
    fn wants_i444(&self, codec: StreamCodec) -> bool {
        codec == StreamCodec::Vp9 && self.i444_wanted.load(Ordering::Relaxed)
    }

    /// Open the screen and an encoder for `want`, falling back to software
    /// (and remembering it) when NVENC cannot open.
    fn open_worker(
        &self,
        display: Option<&str>,
        want: StreamCodec,
        settings: &EncoderSettings,
        i444: bool,
    ) -> Result<CaptureWorker, DaemonError> {
        match CaptureWorker::open(display, want, settings, i444) {
            Err(error) if want == StreamCodec::H264 => {
                eprintln!("NVENC unavailable ({error}); streaming software video");
                self.nvenc_failed.store(true, Ordering::Relaxed);
                let software = settings.software_stream();
                CaptureWorker::open(display, software, settings, self.wants_i444(software))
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
        let (frame, captured, more) = {
            let mut queue = lock_state(&self.queue, "frame queue");
            let (frame, captured) = queue.frames.pop_front()?;
            (frame, captured, !queue.frames.is_empty())
        };
        // The pump sends one frame per wake and wakes are merged, so frames
        // left behind need a wake of their own: the producer waits for the
        // queue to empty and would not push another (issue #38).
        if more {
            lock_state(&self.wake, "frame waker").notify();
        }
        // The unsent age (issue #34): how long this frame waited in the queue
        // before the pump took it. Bounded: the last AGE_SAMPLES of them.
        let waited = self.clock.now().saturating_duration_since(captured);
        lock_state(&self.ages, "frame ages")
            .record(u64::try_from(waited.as_millis()).unwrap_or(u64::MAX));
        // The last frame's queue wait on its own (issue #33), next to the
        // capture, conversion and encode stages.
        self.last_queue_us.store(
            u64::try_from(waited.as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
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
        lock_state(&self.queue, "frame queue").frames.clear();
        lock_state(&self.wake, "frame waker").set(wake);
    }

    fn serve_wake(&self) {
        lock_state(&self.wake, "frame waker").served();
    }

    /// The viewer asked for a keyframe (issue #17): flag a resync, which the
    /// capture thread turns into a forced keyframe on the next frame.
    fn request_keyframe(&self) {
        self.resync.store(true, Ordering::Relaxed);
    }

    fn set_viewer_request(&self, request: &SessionRequest) {
        self.i444_wanted.store(request.i444, Ordering::Relaxed);
        // Another viewer is another link: start high and learn it anew.
        {
            let mut queue = lock_state(&self.queue, "frame queue");
            queue.bitrate_kbps = queue.base_bitrate_kbps.max(VIDEO_BITRATE_START_KBPS);
            queue.link_limit = None;
            queue.recent_bits = 0;
        }
        self.h264_wanted
            .store(request.accepts(CODEC_H264), Ordering::Relaxed);
        // Issue #33: the viewer advertises its display's rate and size; the
        // capture thread caps its rate on them (0 means it advertised nothing).
        self.wanted_rate_hz
            .store(request.desired_rate_hz().unwrap_or(0), Ordering::Relaxed);
        self.viewer_width
            .store(request.width.unwrap_or(0), Ordering::Relaxed);
        self.viewer_height
            .store(request.height.unwrap_or(0), Ordering::Relaxed);
    }
}

/// How many more frames a screen that stopped changing is still encoded. The
/// first frame after a change is coarse at these bitrates; the ones after it
/// sharpen it. Counted in frames, not in seconds: a graphics card needs about
/// sixty for small text (issue #38), and a slow link lets fewer through.
const SETTLE_FRAMES: u32 = 120;

/// A settled screen is still sent this often: the traffic is how each side
/// notices that the other is gone.
const LIVENESS_INTERVAL: Duration = Duration::from_secs(1);

/// Decides which captured frames are worth encoding (issue #35).
#[derive(Default)]
pub struct StillScreen {
    last: Vec<u8>,
    /// Frames encoded since the last change; `None` before the first frame.
    sharpened: Option<u32>,
    encoded: Option<Instant>,
}

impl StillScreen {
    /// Whether to encode `pixels`, captured at `now`. `force` is for a frame
    /// the viewer needs whatever it shows, such as its first. `changed` is what
    /// the capture backend's change signal answered and `trusted` whether that
    /// signal really tracks damage (task tr2): when it does and says the screen
    /// moved, the pixels differ, so the whole-frame comparison against `last` -
    /// a full frame of memory reads per changed frame at 1440p - is skipped.
    pub fn wants(
        &mut self,
        pixels: &[u8],
        force: bool,
        changed: bool,
        trusted: bool,
        now: Instant,
    ) -> bool {
        let within = |since: Option<Instant>, time| since.is_some_and(|at| now - at < time);
        if force || (trusted && changed) || self.last != pixels {
            self.last.clear();
            self.last.extend_from_slice(pixels);
            self.sharpened = Some(0);
        } else if self.settling() {
            self.sharpened = self.sharpened.map(|frames| frames + 1);
        } else if within(self.encoded, LIVENESS_INTERVAL) {
            return false;
        }
        self.encoded = Some(now);
        true
    }

    /// Whether the frames after the last change still sharpen the picture. A
    /// screen that has settled and is flagged unchanged by
    /// the capture backend is not grabbed at all (issue #35).
    fn settling(&self) -> bool {
        self.sharpened.is_some_and(|frames| frames < SETTLE_FRAMES)
    }

    /// Whether the settle frames after the last change are all encoded.
    /// `false` before the first frame.
    fn settled(&self) -> bool {
        self.sharpened.is_some_and(|frames| frames >= SETTLE_FRAMES)
    }

    /// The stored pixels for a liveness frame when one is due at `now`, with
    /// no grab: a settled screen re-encodes its last picture to keep the
    /// connection checked (issue #35). `None` while sharpening, between
    /// liveness frames, and before the first frame.
    fn liveness_pixels(&mut self, now: Instant) -> Option<&[u8]> {
        let within = |since: Option<Instant>, time| since.is_some_and(|at| now - at < time);
        if self.last.is_empty() || self.settling() || within(self.encoded, LIVENESS_INTERVAL) {
            return None;
        }
        self.encoded = Some(now);
        Some(&self.last)
    }
}

/// What one capture iteration did (issue #35's counts).
#[derive(Default)]
struct CaptureOutcome {
    packets: Vec<Packet>,
    grabs: u64,
    changes: u64,
    encodes: u64,
}

/// One capture thread's screen connection and encoder. Both are created on the
/// calling thread and moved into exactly one spawned thread, where they live
/// and die alone: the capturer owns a screen handle no other thread opens, and
/// the libvpx context is touched by this thread only.
struct CaptureWorker {
    capturer: ScreenCapturer,
    encoder: VideoEncoder,
    still: StillScreen,
    width: u32,
    height: u32,
    /// The screen's refresh rate in Hz (issue #33), best effort: `None` when
    /// the display does not say. The capture rate is capped on it.
    source_refresh_hz: Option<u16>,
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
        i444: bool,
    ) -> Result<Self, DaemonError> {
        let capturer = open_capturer(display)?;
        let width = capturer.width();
        let height = capturer.height();
        let encoder = match want {
            StreamCodec::H264 => VideoEncoder::h264_nvenc(width, height, settings.h264_kbps)?,
            StreamCodec::Vp8 => {
                VideoEncoder::software(VideoCodec::Vp8, width, height, settings.software_kbps)?
            }
            StreamCodec::Vp9 if i444 => {
                VideoEncoder::software_full(width, height, settings.software_kbps)?
            }
            StreamCodec::Vp9 => {
                VideoEncoder::software(VideoCodec::Vp9, width, height, settings.software_kbps)?
            }
        };
        let source_refresh_hz = {
            #[cfg(unix)]
            {
                capturer.refresh_hz()
            }
            #[cfg(windows)]
            {
                None
            }
        };
        Ok(Self {
            capturer,
            encoder,
            still: StillScreen::default(),
            width,
            height,
            source_refresh_hz,
        })
    }

    /// Grab one screen frame and encode it into video packets, timing the
    /// grab, the conversion and the codec pass separately (issue #33). A
    /// settled screen that the change backend calls unchanged is not grabbed
    /// at all: no readback, no comparison, no encode (issue #35); the
    /// liveness frame re-encodes the stored pixels instead. `force` is for a
    /// frame the viewer needs whatever it shows, such as its first.
    fn next_packets(
        &mut self,
        force: bool,
    ) -> Result<(CaptureOutcome, CaptureTimings), DaemonError> {
        let now = Instant::now();
        let changed = self.capturer.screen_changed();
        let trusted = self.capturer.change_tracking();
        if !force && !changed && !self.still.settling() {
            if let Some(pixels) = self.still.liveness_pixels(now) {
                let capture_started = Instant::now();
                let pts = self.capturer.timestamp_ms();
                let (packets, convert, encode) = self.encoder.encode_timed(pts as i64, pixels)?;
                return Ok((
                    CaptureOutcome {
                        packets,
                        encodes: 1,
                        ..Default::default()
                    },
                    CaptureTimings {
                        capture: capture_started.elapsed(),
                        convert,
                        encode,
                    },
                ));
            }
            return Ok((
                CaptureOutcome::default(),
                CaptureTimings {
                    capture: Duration::ZERO,
                    convert: Duration::ZERO,
                    encode: Duration::ZERO,
                },
            ));
        }
        let capture_started = Instant::now();
        let frame = self.capturer.frame()?;
        let capture = capture_started.elapsed();
        let mut outcome = CaptureOutcome {
            grabs: 1,
            changes: u64::from(changed),
            ..Default::default()
        };
        if !self.still.wants(frame.data, force, changed, trusted, now) {
            return Ok((
                outcome,
                CaptureTimings {
                    capture,
                    convert: Duration::ZERO,
                    encode: Duration::ZERO,
                },
            ));
        }
        outcome.encodes = 1;
        let (packets, convert, encode) =
            self.encoder.encode_timed(frame.pts_ms as i64, frame.data)?;
        outcome.packets = packets;
        Ok((
            outcome,
            CaptureTimings {
                capture,
                convert,
                encode,
            },
        ))
    }
}

/// One frame's stage times of the capture pipeline (issue #33): the screen
/// grab, the BGRA→I420 conversion and the codec pass, each on its own.
struct CaptureTimings {
    capture: Duration,
    convert: Duration,
    encode: Duration,
}

impl CaptureTimings {
    /// The whole pipeline's work for one frame.
    fn total(&self) -> Duration {
        self.capture + self.convert + self.encode
    }
}

/// The capture rates the pacer steps between, highest first (issue #33): the
/// negotiated rate starts at the highest step at or below the ceiling, and
/// hysteresis walks it down under overload and back up on sustained headroom.
const RATE_LADDER: [u16; 4] = [120, 90, 60, 30];

/// Consecutive overloaded frames (work outlasting the period, or the queue's
/// age asking for less) before the rate steps down one rung (issue #33).
const OVERLOAD_STREAK: u32 = 4;

/// Consecutive frames with clear headroom (work under half the period) before
/// the rate steps back up one rung, never past the ceiling (issue #33).
const HEADROOM_STREAK: u32 = 120;

/// The negotiated capture rate and its hysteresis (issue #33): a ceiling of 0
/// keeps the default schedule (the codec's base interval) and never steps; a
/// negotiated ceiling starts at the highest [`RATE_LADDER`] rung at or below
/// it, steps down after [`OVERLOAD_STREAK`] overloaded frames and back up
/// after [`HEADROOM_STREAK`] frames with headroom, never past the ceiling.
struct CapturePacer {
    ceiling: u16,
    rate: u16,
    default_period: Duration,
    overload_streak: u32,
    headroom_streak: u32,
}

impl CapturePacer {
    /// A pacer at `ceiling`: 0 keeps the default schedule; a rate starts at
    /// the highest rung at or below it.
    fn new(ceiling: u16, default_period: Duration) -> Self {
        Self {
            ceiling,
            rate: Self::rate_for(ceiling),
            default_period,
            overload_streak: 0,
            headroom_streak: 0,
        }
    }

    /// The rate a ceiling starts at: the highest [`RATE_LADDER`] rung at or
    /// below it, the ceiling itself when it is below the lowest rung, and 0
    /// for the default schedule.
    fn rate_for(ceiling: u16) -> u16 {
        if ceiling == 0 {
            0
        } else {
            // The ladder runs highest first: the first rung at or below the
            // ceiling is the highest one.
            RATE_LADDER
                .iter()
                .find(|rung| **rung <= ceiling)
                .copied()
                .unwrap_or(ceiling)
        }
    }

    /// The period one frame gets at the current rate (issue #33): fractional,
    /// `1 s / rate`, so 60 Hz is 16.67 ms and 120 Hz 8.33 ms - not a rounded
    /// interval. The default schedule keeps its configured period.
    fn period(&self) -> Duration {
        if self.ceiling == 0 {
            self.default_period
        } else {
            Duration::from_nanos(1_000_000_000 / u64::from(self.rate))
        }
    }

    /// Move to a negotiated ceiling (issue #33): 0 restores the default
    /// schedule; a rate starts at the highest rung at or below it (the rate
    /// itself when it is below the lowest rung). Streaks restart.
    fn set_ceiling(&mut self, ceiling: u16) {
        if ceiling == self.ceiling {
            return;
        }
        self.ceiling = ceiling;
        self.overload_streak = 0;
        self.headroom_streak = 0;
        self.rate = Self::rate_for(ceiling);
    }

    /// The period the default schedule uses for the current codec (issue
    /// #33): only read while the ceiling is 0.
    fn set_default_period(&mut self, period: Duration) {
        self.default_period = period;
    }

    /// Watch one frame's work and the queue's age (issue #33): work that
    /// outlasted the period, or a queue asking for less, is overload and steps
    /// the rate down after [`OVERLOAD_STREAK`] of them; clear headroom steps
    /// it back up after [`HEADROOM_STREAK`], never past the ceiling.
    fn observe(&mut self, work: Duration, pressure: bool) {
        if self.ceiling == 0 {
            return;
        }
        let period = self.period();
        if pressure || work >= period {
            self.headroom_streak = 0;
            self.overload_streak += 1;
            if self.overload_streak >= OVERLOAD_STREAK {
                self.lower_rate();
                self.overload_streak = 0;
            }
        } else if work * 2 < period {
            self.overload_streak = 0;
            self.headroom_streak += 1;
            if self.headroom_streak >= HEADROOM_STREAK {
                self.higher_rate();
                self.headroom_streak = 0;
            }
        } else {
            self.overload_streak = 0;
            self.headroom_streak = 0;
        }
    }

    /// Step down one [`RATE_LADDER`] rung (issue #33); a rate below the lowest
    /// rung halves instead, so an odd negotiated rate can still slow down.
    fn lower_rate(&mut self) {
        // The ladder runs highest first: the first rung below the current rate
        // is the next one down.
        self.rate = RATE_LADDER
            .iter()
            .find(|rung| **rung < self.rate)
            .copied()
            .unwrap_or_else(|| self.rate.saturating_sub(self.rate / 2).max(1));
    }

    /// Step up one [`RATE_LADDER`] rung toward the ceiling (issue #33); a rate
    /// above the highest rung climbs by one, stopped by the ceiling.
    fn higher_rate(&mut self) {
        self.rate = RATE_LADDER
            .iter()
            .find(|rung| **rung > self.rate)
            .copied()
            .unwrap_or(self.rate + 1)
            .min(self.ceiling);
    }
}

/// Injects granted input into the desktop: XTEST on desktop Unix, SendInput on
/// Windows.
pub struct DesktopInputSink {
    input: Mutex<InputController<InputBackend>>,
    /// The capture thread's wake, so injected input starts a grab at once
    /// (task tr1).
    wake: Arc<InputWake>,
}

impl DesktopInputSink {
    /// Open the desktop for injection (`None` uses `$DISPLAY` on desktop Unix).
    pub fn open(display: Option<&str>) -> Result<Self, DaemonError> {
        Self::open_with(display, Arc::new(InputWake::default()))
    }

    /// Open the desktop for injection, noting the source's wake on every event
    /// (task tr1): the daemon passes the same wake to the source and the sink.
    pub fn open_with(display: Option<&str>, wake: Arc<InputWake>) -> Result<Self, DaemonError> {
        let backend = open_input_backend(display)?;
        Ok(Self {
            input: Mutex::new(InputController::new(backend)),
            wake,
        })
    }
}

impl InputSink for DesktopInputSink {
    fn apply(&self, event: &InputEvent) {
        let mut input = lock_state(&self.input, "input controller");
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
        // The screen moved because of this event: the capture thread grabs now
        // instead of after the rest of its period (task tr1).
        self.wake.note();
    }

    fn release_all(&self) {
        if let Err(error) = lock_state(&self.input, "input controller").release_all() {
            eprintln!("release-all failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::poison;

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

    /// Issue #38: past the configured bitrate the pacing climbs only while the
    /// picture uses what it has, and it remembers what was too much.
    #[test]
    fn the_bitrate_climbs_on_evidence_and_remembers_the_limit() {
        let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
        let step = PACING_STEP.as_millis() as u64;
        let mut seq = 0;
        let mut send = |bytes: usize| {
            clock.advance(step);
            source.push(Frame::new(seq, 0, 1, 1, vec![0; bytes]));
            seq += 1;
            source.pacing().bitrate_kbps
        };
        let quiet: Vec<u32> = (0..10)
            .map(|_| send(20))
            .inspect(|_| drop(source.try_frame()))
            .collect();
        assert!(
            quiet.iter().all(|kbps| *kbps == VIDEO_BITRATE_KBPS),
            "a quiet screen says nothing about the link: {quiet:?}"
        );
        // 4 MB per step is more than any bitrate here asks for.
        let busy: Vec<u32> = (0..12)
            .map(|_| send(4_000_000))
            .inspect(|_| drop(source.try_frame()))
            .collect();
        assert_eq!(busy.last(), Some(&VIDEO_BITRATE_CEILING_KBPS), "{busy:?}");

        // One frame waits a little too long, then the link is fine again.
        source.push(Frame::new(900, 0, 1, 1, vec![0; 4_000_000]));
        clock.advance(EARLY_BACKLOG.as_millis() as u64 + 5);
        assert!(
            !source.link_is_busy() || source.pacing().bitrate_kbps <= VIDEO_BITRATE_CEILING_KBPS
        );
        clock.advance(step);
        assert!(source.link_is_busy());
        let after_stall = source.pacing().bitrate_kbps;
        assert!(
            after_stall < VIDEO_BITRATE_KBPS,
            "a stall falls at once: {after_stall}"
        );
        source.try_frame();
        let again: Vec<u32> = (0..12)
            .map(|_| send(4_000_000))
            .inspect(|_| drop(source.try_frame()))
            .collect();
        assert_eq!(
            again.last(),
            Some(&(VIDEO_BITRATE_CEILING_KBPS / 4 * 3)),
            "the climb must stop below what was too much: {again:?}"
        );
    }

    /// Issue #38: no periodic keyframe repairs a dropped frame any more, so a
    /// keyframe that came too soon after the last one stays owed.
    #[test]
    fn a_drop_right_after_a_keyframe_still_gets_one() {
        let (clock, source) = stepped(VIDEO_BITRATE_KBPS);
        let asked = |source: &DesktopFrameSource| source.stats().keyframes;
        let drop_one = |source: &DesktopFrameSource, seq: u32| {
            source.push(Frame::new(seq, 0, 1, 1, vec![0]));
            clock.advance(VIDEO_AGE_BUDGET.as_millis() as u64 + 1);
            source.push(Frame::new(seq + 1, 0, 1, 1, vec![0]));
            while source.try_frame().is_some() {}
        };
        drop_one(&source, 0);
        assert_eq!(asked(&source), 1);
        drop_one(&source, 10);
        assert_eq!(asked(&source), 1, "keyframes are paced");
        clock.advance(KEYFRAME_GAP.as_millis() as u64);
        source.push(Frame::new(20, 0, 1, 1, vec![0]));
        assert_eq!(asked(&source), 2, "the second drop was never repaired");
        clock.advance(KEYFRAME_GAP.as_millis() as u64);
        source.try_frame();
        source.push(Frame::new(21, 0, 1, 1, vec![0]));
        assert_eq!(asked(&source), 2, "one drop, one keyframe");
    }

    /// Issue #38: wakes are merged, so taking one of two frames wakes the pump
    /// for the other; the producer pushes nothing until both are gone.
    #[test]
    fn a_frame_left_in_the_queue_wakes_the_pump_again() {
        let (_clock, source) = stepped(VIDEO_BITRATE_KBPS);
        let (wake, woken) = std::sync::mpsc::channel();
        source.set_wake(Some(wake));
        source.push(Frame::new(0, 0, 1, 1, vec![0]));
        source.push(Frame::new(1, 0, 1, 1, vec![0]));
        for seq in 0..2 {
            assert!(woken.try_recv().is_ok(), "no wake for frame {seq}");
            source.serve_wake();
            assert_eq!(source.try_frame().map(|frame| frame.seq), Some(seq));
        }
        assert!(woken.try_recv().is_err(), "a wake without a frame");
    }

    /// Issue #33: the negotiated period is the exact fraction of a second -
    /// 60 Hz is 16.67 ms and 120 Hz 8.33 ms, not a rounded interval.
    #[test]
    fn the_negotiated_period_is_the_exact_fraction_of_a_second() {
        let mut pacer = CapturePacer::new(60, VIDEO_INTERVAL);
        assert_eq!(pacer.period(), Duration::from_nanos(16_666_666));
        pacer.set_ceiling(120);
        assert_eq!(pacer.period(), Duration::from_nanos(8_333_333));
        pacer.set_ceiling(90);
        assert_eq!(pacer.period(), Duration::from_nanos(11_111_111));
        pacer.set_ceiling(30);
        assert_eq!(pacer.period(), Duration::from_nanos(33_333_333));
    }

    /// Issue #33: work that outlasts the period steps the rate down the ladder
    /// after [`OVERLOAD_STREAK`] frames, never below the lowest rung.
    #[test]
    fn an_overloaded_encoder_steps_the_rate_down_to_the_floor() {
        let mut pacer = CapturePacer::new(120, VIDEO_INTERVAL);
        assert_eq!(pacer.rate, 120);
        // A 20 ms pipeline at 120 Hz (8.3 ms period) misses every deadline.
        for _ in 0..OVERLOAD_STREAK {
            pacer.observe(Duration::from_millis(20), false);
        }
        assert_eq!(pacer.rate, 90);
        for _ in 0..OVERLOAD_STREAK {
            pacer.observe(Duration::from_millis(20), false);
        }
        assert_eq!(pacer.rate, 60);
        for _ in 0..OVERLOAD_STREAK {
            pacer.observe(Duration::from_millis(20), false);
        }
        assert_eq!(pacer.rate, 30);
        // The floor holds: at 30 Hz the 20 ms work fits the period, and more
        // overload cannot go below the lowest rung.
        for _ in 0..(OVERLOAD_STREAK * 4) {
            pacer.observe(Duration::from_millis(20), false);
        }
        assert_eq!(pacer.rate, 30);
    }

    /// Issue #33: sustained headroom steps the rate back up toward the ceiling,
    /// never past it.
    #[test]
    fn sustained_headroom_restores_the_rate_up_to_the_ceiling() {
        let mut pacer = CapturePacer::new(120, VIDEO_INTERVAL);
        for _ in 0..OVERLOAD_STREAK {
            pacer.observe(Duration::from_millis(20), false);
        }
        assert_eq!(pacer.rate, 90);
        // Clear headroom at 90 Hz (period 11.1 ms): work under half of it.
        for _ in 0..HEADROOM_STREAK {
            pacer.observe(Duration::from_millis(4), false);
        }
        assert_eq!(pacer.rate, 120, "headroom restored the rate to the ceiling");
        for _ in 0..HEADROOM_STREAK {
            pacer.observe(Duration::from_millis(4), false);
        }
        assert_eq!(pacer.rate, 120, "the ceiling caps the rate");
    }

    /// Issue #33: a viewer that asked for 60 caps the rate there, even with
    /// headroom to spare.
    #[test]
    fn a_constrained_viewer_never_captures_faster_than_it_asked() {
        let mut pacer = CapturePacer::new(60, VIDEO_INTERVAL);
        assert_eq!(pacer.rate, 60);
        for _ in 0..(HEADROOM_STREAK * 2) {
            pacer.observe(Duration::from_millis(1), false);
        }
        assert_eq!(pacer.rate, 60);
    }

    /// Issue #33: with no negotiated rate the default schedule runs and never
    /// steps, whatever the work or the queue says.
    #[test]
    fn the_default_schedule_never_steps() {
        let mut pacer = CapturePacer::new(0, VIDEO_INTERVAL);
        for _ in 0..(OVERLOAD_STREAK + HEADROOM_STREAK * 2) {
            pacer.observe(Duration::from_millis(50), true);
        }
        assert_eq!(pacer.period(), VIDEO_INTERVAL);
    }

    /// Issue #33: the queue's age asking for less video counts as overload.
    #[test]
    fn queue_pressure_counts_as_overload() {
        let mut pacer = CapturePacer::new(120, VIDEO_INTERVAL);
        for _ in 0..OVERLOAD_STREAK {
            pacer.observe(Duration::ZERO, true);
        }
        assert_eq!(pacer.rate, 90);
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

    #[test]
    fn a_still_screen_is_encoded_until_it_settles_then_once_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut screen = StillScreen::default();
        assert!(
            screen.wants(&[1, 2], false, false, false, at(0)),
            "the first frame"
        );
        for frame in 0..SETTLE_FRAMES {
            // However long it takes: a slow link lets few frames through.
            let slow = at(u64::from(frame) * 100);
            assert!(
                screen.wants(&[1, 2], false, false, false, slow),
                "still sharpening"
            );
        }
        let done = u64::from(SETTLE_FRAMES - 1) * 100;
        assert!(
            !screen.wants(&[1, 2], false, false, false, at(done + 33)),
            "settled"
        );
        assert!(
            !screen.wants(&[1, 2], false, false, false, at(done + 990)),
            "settled"
        );
        assert!(
            screen.wants(&[1, 2], false, false, false, at(done + 1000)),
            "the liveness frame"
        );
        assert!(!screen.wants(&[1, 2], false, false, false, at(done + 1033)));
        assert!(
            screen.wants(&[1, 3], false, false, false, at(done + 1066)),
            "one changed byte"
        );
        assert!(
            screen.wants(&[1, 3], false, false, false, at(done + 1100)),
            "sharpening again"
        );
        assert!(
            screen.wants(&[1, 3], true, false, false, at(done + 1133)),
            "a new viewer"
        );
        assert_eq!(screen.sharpened, Some(0), "sharpening for it");
    }

    #[cfg(unix)]
    #[test]
    fn a_still_screen_stops_the_stream_and_a_change_restarts_it() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let conn = TestConn::open(&xvfb.display).expect("the host display answers");
        let source = Arc::new(DesktopFrameSource::new());
        let handle = source
            .start(
                Some(&xvfb.display),
                VideoCodec::Vp8,
                Duration::from_millis(20),
                VIDEO_BITRATE_KBPS,
            )
            .expect("the desktop source starts");
        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        source.set_wake(Some(wake_tx));
        let count_for = |time: Duration| {
            let end = Instant::now() + time;
            let mut frames = 0;
            while Instant::now() < end {
                frames += usize::from(source.try_frame().is_some());
                std::thread::sleep(Duration::from_millis(2));
            }
            frames
        };
        wait_for_frame(&source);
        // The settle is counted in frames, not the clock: a slow host takes
        // longer, and the cap keeps the test from hanging.
        let settle_cap = Instant::now() + Duration::from_secs(30);
        while !source.settled() {
            assert!(
                Instant::now() < settle_cap,
                "the screen did not settle within {} frames",
                SETTLE_FRAMES
            );
            source.try_frame();
            std::thread::sleep(Duration::from_millis(5));
        }
        let still = count_for(Duration::from_secs(2));
        assert!(
            (1..=3).contains(&still),
            "{still} frames of a still screen in 2 s"
        );

        fill_rect(&conn, 10, 10, 50, 50, 0xFF0000);
        let changed = Instant::now();
        wait_for_frame(&source);
        assert!(
            changed.elapsed() < Duration::from_millis(500),
            "a change reaches the stream at once, not with the next liveness frame"
        );
        source.stop();
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_settled_screen_is_not_grabbed_and_the_phases_are_counted_under_xvfb() {
        // Issue #35's measurement, on Xvfb: static text costs no grab past
        // the settle frames, a caret and full-screen motion stream at the
        // capture rate. The counts are the host-side half of the issue's
        // counters (wire bytes and CPU time need the real host).
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let conn = TestConn::open(&xvfb.display).expect("the host display answers");
        let source = Arc::new(DesktopFrameSource::new());
        let handle = source
            .start(
                Some(&xvfb.display),
                VideoCodec::Vp8,
                Duration::from_millis(20),
                VIDEO_BITRATE_KBPS,
            )
            .expect("the desktop source starts");
        let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
        source.set_wake(Some(wake_tx));
        wait_for_frame(&source);

        // Static text: past the settle frames nothing is drawn, so the screen
        // is not grabbed at all - only the liveness frame is encoded, from the
        // stored pixels. The wait is for the settle in frames, not the clock:
        // a slow host takes longer, and the cap keeps the test from hanging.
        let settle_cap = Instant::now() + Duration::from_secs(30);
        while !source.settled() {
            assert!(
                Instant::now() < settle_cap,
                "the screen did not settle within {} frames",
                SETTLE_FRAMES
            );
            // Consume the settle frames as a viewer would: an overflowing
            // queue forces a keyframe grab every round, which refreshes the
            // settle clock and never lets the screen settle.
            while source.try_frame().is_some() {}
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = (source.captures(), source.encoded());
        let static_end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < static_end {
            // Drain what the liveness frames produce, so the queue never
            // overflows: an overflow would force a keyframe grab each round
            // and measure the overflow, not the settled screen.
            while source.try_frame().is_some() {}
            std::thread::sleep(Duration::from_millis(5));
        }
        let static_grabs = source.captures() - before.0;
        let static_encodes = source.encoded() - before.1;
        assert!(
            static_grabs <= 4,
            "a settled screen grabbed {static_grabs} frames in 2 s"
        );
        assert!(
            (1..=4).contains(&static_encodes),
            "{static_encodes} liveness encodes in 2 s"
        );

        // A caret: a small rectangle toggling every 400 ms. Every blink is a
        // change, and sharpening keeps the screen at the capture rate.
        // The frames are drained as a viewer would: a full queue makes the
        // producer wait (issue #34), which would measure the wait, not the caret.
        let mut caret_on = true;
        let caret_end = Instant::now() + Duration::from_secs(3);
        let mut next_blink = Instant::now();
        let before = source.captures();
        while Instant::now() < caret_end {
            if Instant::now() >= next_blink {
                fill_rect(
                    &conn,
                    100,
                    100,
                    4,
                    20,
                    if caret_on { 0xFFFFFF } else { 0x000000 },
                );
                caret_on = !caret_on;
                next_blink += Duration::from_millis(400);
            }
            while source.try_frame().is_some() {}
            std::thread::sleep(Duration::from_millis(5));
        }
        let caret_grabs = source.captures() - before;
        assert!(
            caret_grabs >= 30,
            "the caret only grabbed {caret_grabs} frames in 3 s"
        );

        // Full-screen motion: a large rectangle repainted every 25 ms is a
        // change at every capture, so the screen is grabbed at the pace, and
        // the frames are drained like a viewer's. The grabs are compared with
        // the repaints the test really made: at least half. The other tests
        // run beside this one and can take the processor for a moment (GitHub's
        // runner once grabbed 34 of 78), so one of three windows has to reach
        // it. A capture that is slow by itself misses all three.
        let mut top = true;
        let mut windows = Vec::new();
        for _ in 0..3 {
            let before = source.captures();
            let motion_end = Instant::now() + Duration::from_secs(2);
            let mut repaints = 0u64;
            while Instant::now() < motion_end {
                fill_rect(
                    &conn,
                    0,
                    if top { 0 } else { 400 },
                    1024,
                    400,
                    if top { 0x336699 } else { 0x996633 },
                );
                repaints += 1;
                top = !top;
                while source.try_frame().is_some() {}
                std::thread::sleep(Duration::from_millis(25));
            }
            windows.push((source.captures() - before, repaints));
            if windows
                .last()
                .is_some_and(|(grabs, made)| grabs * 2 >= *made)
            {
                break;
            }
        }
        let (motion_grabs, repaints) = windows[windows.len() - 1];
        assert!(
            motion_grabs * 2 >= repaints,
            "full-screen motion never grabbed half the repaints in 2 s: {windows:?}"
        );
        assert!(
            motion_grabs > static_grabs * 10,
            "motion grabbed {motion_grabs}, static only {static_grabs}"
        );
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
        // Task tr1: the sink notes the capture thread's wake on every event.
        let wake = Arc::new(InputWake::default());
        let sink = DesktopInputSink::open_with(Some(&xvfb.display), Arc::clone(&wake))
            .expect("the sink opens");

        sink.apply(&InputEvent::Text { text: "Hi".into() });
        assert!(
            wake.wait(Duration::from_millis(100)),
            "injected input ends the capture thread's wait"
        );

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

    /// Task tr1: input noted by the sink ends the capture thread's wait at once,
    /// and a wait with nothing to do runs to its deadline.
    #[test]
    fn noted_input_ends_the_capture_wait_early() {
        let wake = InputWake::default();
        assert!(
            !wake.wait(Duration::from_millis(20)),
            "a wait with no input runs to its deadline"
        );

        wake.note();
        let started = Instant::now();
        assert!(wake.wait(Duration::from_secs(5)), "a noted wait ends early");
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "the noted wait ended at once, took {:?}",
            started.elapsed()
        );
        assert!(
            !wake.wait(Duration::from_millis(20)),
            "the note is taken once, so the next wait runs on"
        );
    }

    /// Issue #9: a panicking holder poisons the frame source's state locks;
    /// the next pusher recovers them and the frame still streams.
    #[test]
    fn the_frame_source_recovers_poisoned_queue_ages_and_wake_locks() {
        let source = DesktopFrameSource::new();
        poison(&source.queue);
        poison(&source.ages);
        poison(&source.wake);

        source.push(Frame::new(0, 0, 640, 480, vec![1]));
        assert_eq!(source.stats().queued, 1);
        let frame = source.try_frame().expect("the frame comes back");
        assert_eq!(frame.seq, 0);
        source.serve_wake();
        assert_eq!(source.pacing().factor, 1000);

        // Detaching clears the queue through the same recovered locks.
        source.set_wake(None);
        assert_eq!(source.stats().queued, 0);
    }

    /// Issue #9: a panicking holder poisons the input controller's lock; the
    /// next injection recovers it and the keys still land in the focused window.
    #[cfg(unix)]
    #[test]
    fn the_input_sink_recovers_a_poisoned_input_lock_and_still_injects() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let conn = TestConn::open(&xvfb.display).expect("the host display answers");
        let window = TestWindow::new(&conn);
        let sink = DesktopInputSink::open(Some(&xvfb.display)).expect("the input sink opens");

        poison(&sink.input);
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
        // The release-all path takes the same recovered lock.
        sink.release_all();
    }
}
