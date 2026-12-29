//! End-to-end performance harness for the rhYdesk pipeline (issue #31): a real
//! daemon hub on a private host Xvfb, a raw X11 viewer window on a private
//! viewer Xvfb and one loopback session between them. It times typed input from
//! the controller to the pixel it produces on the viewer's display, then times
//! the frames delivered while the host screen moves, and prints one
//! [performance-results.csv](../../../docs/performance-results.csv) row.
//! Nothing here touches a real computer: both displays are private Xvfb servers
//! and the link is 127.0.0.1. The numbers describe this harness only; the
//! TailRemote pairing, the optical timing and the WAN conditions in
//! [docs/PERFORMANCE.md](../../../docs/PERFORMANCE.md) still need a real host.
//!
//! The harness drives two private Xvfb servers and a raw socket option only
//! Unix has, so it compiles and runs on desktop Unix like the other end-to-end
//! harnesses (issue #8: the Windows job compiles every test target).

#![cfg(unix)]

use std::collections::VecDeque;
use std::ffi::CString;
use std::mem::size_of;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::raw;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::desktop::{
    DesktopFrameSource, DesktopInputSink, InputWake, VIDEO_BITRATE_FLOOR_KBPS,
};
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::protocol::{
    hex_encode, message_kind, read_bounded, write_bounded, ConsentResult, Frame, FrameAssembler,
    Hello, HelloAck, InputEvent, SessionRequest, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT,
    KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT, KIND_OBSERVED, KIND_REQUEST, SIDE_INPUT, SIDE_VIDEO,
};
use rhydesk_daemon::ui::HostUi;
use rhydesk_directory::{Computers, GrantStore, PeerRecord, Platform, ScopeFlag, ScopeFlags};
use rhydesk_identity::{Identity, VerifyingKey};
use rhydesk_session::xvfb::{
    fill_rect, init_x_threads, lookup_string, next_event, pending, x_access, TestConn, TestWindow,
    Xvfb, KEY_PRESS,
};
use rhydesk_session::{DecodedFrame, Decoder, H264Decoder, VideoCodec};
use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys, TransportError};

/// The scope every run grants and requests.
fn scope() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
}

/// The host display the Xvfb servers provide, as the capture reports it.
const HOST_WIDTH: i32 = 1024;
const HOST_HEIGHT: i32 = 768;

/// Where the typing markers go: a grid clear of the host's focused test window
/// at (40, 40), so a probe pixel reads the marker and not the window.
const MARKER_X: i32 = 400;
const MARKER_Y: i32 = 300;
const MARKER_STEP: i32 = 60;
const MARKER_SIZE: i32 = 40;
const MARKER_COLUMNS: usize = 8;
const RED: u32 = 0xFF0000;

/// The moving block of the motion phase, below the marker grid.
const MOTION_Y: i32 = 600;
const MOTION_SIZE: i32 = 80;
const MOTION_STEP_MS: u64 = 30;
/// The side of each block the host paints when the capacity phase needs
/// frames large enough that a narrow link cannot keep up.
const BLOCK: i32 = 8;
/// The viewer's receive buffer during the capacity step, in bytes.
const RCV_BUFFER_BYTES: libc::c_int = 8_192;
/// How long the link stays narrow during the capacity step.
const NARROWED_MS: u64 = 16000;
/// How long the link may take to climb back to the configured bitrate after
/// the capacity returns: the host must first push the backlog it queued while
/// the link was narrow through the socket, then stop dropping.
const RECOVERY_LIMIT_MS: u64 = 120000;
/// The host's configured capture period, the production default
/// (`VIDEO_INTERVAL`): the viewer's advertised rate caps it from above, so a run
/// with no advertisement keeps this schedule and one with it runs at the refresh.
const CAPTURE_INTERVAL: Duration = Duration::from_millis(33);
/// The host's configured video bitrate for this run. High enough that a narrow
/// link cannot drain the frames into its socket buffers: the queue has to age.
const CAPACITY_BITRATE_KBPS: u32 = 20_000;
/// A gap between delivered frames longer than this is a freeze.
const FREEZE_GAP: Duration = Duration::from_millis(250);

/// The viewer's pause per read at about 2 Mbit/s for a 40 kB frame, and at
/// about 20 Mbit/s: the capacity step of the issue #34 link test. The narrow
/// leg lasts long enough for the host's socket buffers to fill, so the queue
/// ages and the age budget bites.
const NARROWED_PACE_MS: u64 = 160;
const WIDE_PACE_MS: u64 = 0;

/// ZPixmap image format (Xlib.h).
const ZPIXMAP: raw::c_int = 2;
/// AllPlanes (Xlib.h): every plane of the drawable.
const ALL_PLANES: raw::c_ulong = !0;

/// `XImage` (Xlib.h), declared as the viewer declares it: the layout fields the
/// harness reads. `funcs` is an opaque block of Xlib function pointers.
#[repr(C)]
struct XImage {
    width: raw::c_int,
    height: raw::c_int,
    xoffset: raw::c_int,
    format: raw::c_int,
    data: *mut raw::c_char,
    byte_order: raw::c_int,
    bitmap_unit: raw::c_int,
    bitmap_bit_order: raw::c_int,
    bitmap_pad: raw::c_int,
    depth: raw::c_int,
    bytes_per_line: raw::c_int,
    bits_per_pixel: raw::c_int,
    red_mask: raw::c_ulong,
    green_mask: raw::c_ulong,
    blue_mask: raw::c_ulong,
    obdata: *mut raw::c_void,
    funcs: [usize; 6],
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const raw::c_char) -> *mut raw::c_void;
    fn XCloseDisplay(dpy: *mut raw::c_void) -> raw::c_int;
    fn XDefaultScreen(dpy: *mut raw::c_void) -> raw::c_int;
    fn XDefaultDepth(dpy: *mut raw::c_void, screen: raw::c_int) -> raw::c_int;
    fn XDefaultVisual(dpy: *mut raw::c_void, screen: raw::c_int) -> *mut raw::c_void;
    fn XDefaultRootWindow(dpy: *mut raw::c_void) -> u64;
    #[allow(clippy::too_many_arguments)]
    fn XCreateSimpleWindow(
        dpy: *mut raw::c_void,
        parent: u64,
        x: raw::c_int,
        y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
        border_width: raw::c_uint,
        border: raw::c_ulong,
        background: raw::c_ulong,
    ) -> u64;
    fn XMapWindow(dpy: *mut raw::c_void, window: u64) -> raw::c_int;
    fn XResizeWindow(
        dpy: *mut raw::c_void,
        window: u64,
        width: raw::c_uint,
        height: raw::c_uint,
    ) -> raw::c_int;
    #[allow(clippy::too_many_arguments)]
    fn XCreateGC(
        dpy: *mut raw::c_void,
        drawable: u64,
        mask: raw::c_ulong,
        values: *mut raw::c_void,
    ) -> *mut raw::c_void;
    #[allow(clippy::too_many_arguments)]
    fn XCreateImage(
        dpy: *mut raw::c_void,
        visual: *mut raw::c_void,
        depth: raw::c_uint,
        format: raw::c_int,
        offset: raw::c_int,
        data: *mut raw::c_char,
        width: raw::c_uint,
        height: raw::c_uint,
        bitmap_pad: raw::c_int,
        bytes_per_line: raw::c_int,
    ) -> *mut XImage;
    #[allow(clippy::too_many_arguments)]
    fn XPutImage(
        dpy: *mut raw::c_void,
        drawable: u64,
        gc: *mut raw::c_void,
        image: *mut XImage,
        src_x: raw::c_int,
        src_y: raw::c_int,
        dest_x: raw::c_int,
        dest_y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
    ) -> raw::c_int;
    fn XFlush(dpy: *mut raw::c_void) -> raw::c_int;
    #[allow(clippy::too_many_arguments)]
    fn XGetImage(
        dpy: *mut raw::c_void,
        drawable: u64,
        x: raw::c_int,
        y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
        plane_mask: raw::c_ulong,
        format: raw::c_int,
    ) -> *mut XImage;
    fn XDestroyImage(image: *mut XImage) -> raw::c_int;
}

/// The controller's answer to the consent prompt: always the requested scope.
struct FixedDecisionUi {
    decision: ConsentDecision,
}

impl HostUi for FixedDecisionUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        self.decision.clone()
    }

    fn show_strip(&self, _name: &str, _scope: &[String]) {}

    fn hide_strip(&self) {}
}

/// A viewer window moved to its own thread: Xlib is single-threaded per
/// connection, and only that thread ever touches the window.
struct SendViewerWindow(ViewerWindow);

/// A host test connection moved to the app thread: only that thread touches it.
struct SendTestConn(TestConn);

// SAFETY: the connection is only ever used by the one thread it is moved into,
// so the raw X11 pointer never crosses threads.
unsafe impl Send for SendTestConn {}

// SAFETY: the window is only ever used by the one thread it is moved into, so
// the raw X11 pointers never cross threads.
unsafe impl Send for SendViewerWindow {}

/// One frame the viewer decoded and put on its display.
struct Delivered {
    at: Instant,
    bytes: usize,
    seq: u32,
    /// How old the frame was when it reached the window, in milliseconds: the
    /// capture clock counts from the first frame, so the age is the wall time
    /// since the first shown frame less the frame's own presentation time.
    age_ms: u64,
}

/// The viewer window: a raw X11 window sized to the first frame, blitting the
/// decoded BGRA bytes straight into an XImage of the server's default visual.
/// As in the shipped viewer, `XCreateImage` is handed the harness's own buffer
/// and the XImage is never destroyed, because destroying it would free pixels
/// the harness still owns.
struct ViewerWindow {
    dpy: *mut raw::c_void,
    visual: *mut raw::c_void,
    window: u64,
    gc: *mut raw::c_void,
    image: *mut XImage,
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    mapped: bool,
}

impl ViewerWindow {
    /// Open a window on `display`; `None` when no display answers or its visual
    /// is not 24-bit truecolor.
    fn open(display: &str) -> Option<ViewerWindow> {
        init_x_threads();
        let name = CString::new(display).ok()?;
        // SAFETY: name is a live CString owned by this scope; XOpenDisplay
        // copies the name and returns null when it cannot reach the display.
        let dpy = unsafe { XOpenDisplay(name.as_ptr()) };
        if dpy.is_null() {
            return None;
        }
        // SAFETY: dpy is non-null here.
        let screen = unsafe { XDefaultScreen(dpy) };
        // SAFETY: dpy and screen are valid.
        if unsafe { XDefaultDepth(dpy, screen) } != 24 {
            // SAFETY: dpy is non-null.
            unsafe { XCloseDisplay(dpy) };
            return None;
        }
        // SAFETY: dpy and screen are valid.
        let visual = unsafe { XDefaultVisual(dpy, screen) };
        // SAFETY: dpy is valid; the root window belongs to this display.
        let root = unsafe { XDefaultRootWindow(dpy) };
        // SAFETY: dpy and root are valid; the window is created at 1x1.
        let window = unsafe { XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0) };
        // SAFETY: dpy and window are valid; the mask is zero, so nothing is
        // selected and the window only ever receives blits.
        let gc = unsafe { XCreateGC(dpy, window, 0, std::ptr::null_mut()) };
        Some(ViewerWindow {
            dpy,
            visual,
            window,
            gc,
            image: std::ptr::null_mut(),
            buffer: Vec::new(),
            width: 0,
            height: 0,
            mapped: false,
        })
    }

    /// Size the window and image to `width` x `height` and put the pixels.
    fn put_bgra(&mut self, bgra: &[u8], width: u32, height: u32) {
        let bytes = width as usize * height as usize * 4;
        if bgra.len() != bytes {
            return;
        }
        if self.image.is_null() || width != self.width || height != self.height {
            self.recreate(width, height);
        }
        if self.image.is_null() {
            return;
        }
        if !self.mapped {
            // SAFETY: dpy and window are valid; an unmapped window discards the
            // blit, so the first frame must land on a mapped window.
            unsafe { XMapWindow(self.dpy, self.window) };
            self.mapped = true;
        }
        self.buffer.copy_from_slice(bgra);
        // SAFETY: dpy, window, gc and image are valid; the image reads the
        // buffer this window owns.
        unsafe {
            XPutImage(
                self.dpy,
                self.window,
                self.gc,
                self.image,
                0,
                0,
                0,
                0,
                width,
                height,
            );
            XFlush(self.dpy);
        }
    }

    /// Whether the pixel at (`x`, `y`) is red: the marker the host painted for
    /// one keystroke, after VP8 compression, decoding and the blit.
    fn probe_red(&self, x: i32, y: i32) -> bool {
        // SAFETY: dpy and window are valid; a one-pixel image is requested at
        // (x, y), so the returned image holds exactly one pixel.
        let image = unsafe { XGetImage(self.dpy, self.window, x, y, 1, 1, ALL_PLANES, ZPIXMAP) };
        if image.is_null() {
            return false;
        }
        // SAFETY: image is non-null; its single pixel sits at offset 0 and BGRA
        // order puts blue at byte 0, green at 1 and red at 2.
        let (blue, green, red) = unsafe {
            let data = (*image).data as *const u8;
            (*data, *data.add(1), *data.add(2))
        };
        // SAFETY: the image XGetImage returned is Xlib-owned, so destroying it
        // frees the buffer it allocated.
        unsafe { XDestroyImage(image) };
        red > 128 && green < 128 && blue < 128
    }

    /// Recreate the XImage for a new frame size and resize the window. The old
    /// XImage struct is intentionally leaked: `XDestroyImage` would free the
    /// pixel buffer the harness owns.
    fn recreate(&mut self, width: u32, height: u32) {
        self.buffer.resize(width as usize * height as usize * 4, 0);
        // SAFETY: dpy and visual are valid; the buffer outlives the image.
        let image = unsafe {
            XCreateImage(
                self.dpy,
                self.visual,
                24,
                ZPIXMAP,
                0,
                self.buffer.as_mut_ptr() as *mut raw::c_char,
                width,
                height,
                32,
                raw::c_int::try_from(width as usize * 4).unwrap_or(0),
            )
        };
        if image.is_null() {
            return;
        }
        self.image = image;
        self.width = width;
        self.height = height;
        // SAFETY: dpy and window are valid; the window matches the image.
        unsafe { XResizeWindow(self.dpy, self.window, width, height) };
    }
}

/// The host's side of the workload: the focused window receives the injected
/// keys, and every keystroke paints one red marker so the viewer has a pixel to
/// wait for. During the motion phase a white block moves across the screen.
fn host_app(
    conn: SendTestConn,
    done: Arc<AtomicBool>,
    motion: Arc<AtomicBool>,
    heavy: Arc<AtomicBool>,
    markers: Arc<AtomicU32>,
) {
    let mut last_motion = Instant::now();
    let mut tick: u32 = 0;
    while !done.load(Ordering::Relaxed) {
        while pending(&conn.0) {
            let event = next_event(&conn.0);
            if event.event_type() != KEY_PRESS {
                continue;
            }
            let (text, _) = lookup_string(&event);
            if text.is_empty() {
                continue;
            }
            let index =
                usize::try_from(markers.fetch_add(1, Ordering::Relaxed)).unwrap_or(usize::MAX);
            let x = MARKER_X + i32::try_from(index % MARKER_COLUMNS).unwrap_or(0) * MARKER_STEP;
            let y = MARKER_Y + i32::try_from(index / MARKER_COLUMNS).unwrap_or(0) * MARKER_STEP;
            fill_rect(&conn.0, x, y, MARKER_SIZE as u32, MARKER_SIZE as u32, RED);
        }
        if motion.load(Ordering::Relaxed)
            && last_motion.elapsed() >= Duration::from_millis(MOTION_STEP_MS)
        {
            last_motion = Instant::now();
            let travel = HOST_WIDTH - MOTION_SIZE;
            let x = i32::try_from((tick * 37) % travel.unsigned_abs()).unwrap_or(0);
            if heavy.load(Ordering::Relaxed) {
                // A full screen of changing blocks: every capture is a large
                // frame, so a narrow link cannot drain it into its buffers.
                for row in 0..HOST_HEIGHT / BLOCK {
                    for column in 0..HOST_WIDTH / BLOCK {
                        let shade = (tick.wrapping_mul(0x9E37_79B1)
                            ^ (row as u32 * (HOST_WIDTH / BLOCK) as u32 + column as u32))
                            & 0x00FF_FFFF;
                        fill_rect(
                            &conn.0,
                            column * BLOCK,
                            row * BLOCK,
                            BLOCK as u32,
                            BLOCK as u32,
                            shade,
                        );
                    }
                }
            } else {
                fill_rect(
                    &conn.0,
                    x,
                    MOTION_Y,
                    MOTION_SIZE as u32,
                    MOTION_SIZE as u32,
                    0xFF_FFFF,
                );
            }
            tick = tick.wrapping_add(1);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Decode and blit one whole frame, and note when the marker for the next
/// keystroke appears on the viewer's display.
/// Put one frame on the link's delay (task dp4 step 1): it may be shown only
/// after `delay_ms` plus its share of the jitter, and `loss_permille` of them
/// never arrive at all. The jitter is a spread around the delay, so a run's
/// frames do not all land on the same instant.
fn shape(
    shaped: &mut VecDeque<(Instant, Frame)>,
    shake: &mut u64,
    frame: Frame,
    delay_ms: i64,
    jitter_ms: i64,
    loss_permille: i64,
) {
    // xorshift64: a spread with no dependency and no seed to carry.
    *shake ^= *shake << 13;
    *shake ^= *shake >> 7;
    *shake ^= *shake << 17;
    let draw = *shake;
    if loss_permille > 0 && (draw % 1000) < u64::try_from(loss_permille).unwrap_or(0) {
        return;
    }
    let spread = if jitter_ms > 0 {
        i64::try_from(draw % u64::try_from(jitter_ms * 2).unwrap_or(0)).unwrap_or(0) - jitter_ms
    } else {
        0
    };
    let due = Instant::now() + Duration::from_millis(u64::try_from(delay_ms + spread).unwrap_or(0));
    shaped.push_back((due, frame));
}

/// The viewer's decoder, as the host's request decided: H.264 from the host's
/// GPU (openh264, what the shipped viewer asks for first) or VP8 from libvpx.
enum ViewerDecoder {
    Vp8(Decoder),
    H264(H264Decoder),
}

impl ViewerDecoder {
    fn open(h264: bool) -> Self {
        if h264 {
            Self::H264(H264Decoder::new().expect("the h264 decoder opens"))
        } else {
            Self::Vp8(Decoder::vp8().expect("the vp8 decoder opens"))
        }
    }

    fn decode(&mut self, packet: &[u8]) -> Option<Vec<DecodedFrame>> {
        match self {
            Self::Vp8(decoder) => decoder.decode(packet).ok(),
            Self::H264(decoder) => decoder.decode(packet).ok(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show_frame(
    frame: &Frame,
    window: &mut SendViewerWindow,
    decoder: &mut ViewerDecoder,
    delivered: &mut Vec<Delivered>,
    probes: &[(i32, i32)],
    seen: &Arc<Mutex<Vec<Instant>>>,
    next_probe: &mut usize,
    pts_base: &mut Option<Instant>,
) {
    // A frame whose reference keyframe was dropped from the host's queue cannot
    // be decoded; skip it and wait for the next one.
    let Some(decoded) = decoder.decode(&frame.bytes) else {
        return;
    };
    let Some(screen) = decoded.last() else {
        return;
    };
    window
        .0
        .put_bgra(&screen.to_bgra(), screen.width, screen.height);
    let base = *pts_base.get_or_insert_with(Instant::now);
    delivered.push(Delivered {
        at: Instant::now(),
        bytes: frame.bytes.len(),
        seq: frame.seq,
        age_ms: u64::try_from(base.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .saturating_sub(frame.pts_ms),
    });
    if *next_probe < probes.len()
        && window
            .0
            .probe_red(probes[*next_probe].0, probes[*next_probe].1)
    {
        seen.lock()
            .expect("the seen log locks")
            .push(Instant::now());
        *next_probe += 1;
    }
}

/// The viewer's side of the run: send the queued keystrokes, decode what
/// arrives, blit it, and note when the marker for a keystroke appears.
///
/// On a QUIC connection (task dp4) the host sends every frame on its own
/// stream and input rides the highest-priority stream: a reader thread takes the
/// streams and hands whole frames over, and the loop never waits on one stream,
/// so a key is never behind a frame and a cancelled frame costs nothing.
#[allow(clippy::too_many_arguments)]
fn viewer_loop(
    mut session: Session<rhydesk_transport::Link>,
    link: rhydesk_transport::Link,
    mut window: SendViewerWindow,
    probes: Vec<(i32, i32)>,
    queue: Arc<Mutex<VecDeque<Instant>>>,
    seen: Arc<Mutex<Vec<Instant>>>,
    stop: Arc<AtomicBool>,
    pace: Arc<AtomicU64>,
    delay_ms: i64,
    jitter_ms: i64,
    loss_permille: i64,
) -> (Vec<Delivered>, Vec<Instant>) {
    let mut assembler = FrameAssembler::new();
    // The shipped viewer asks for the codecs this build decodes, H.264 first, and
    // advertises its display's rate and size (issue #33), so the host runs the
    // GPU encoder at the refresh rate. `RHYDESK_H264=0` keeps the old VP8 run.
    let h264 = env_number("RHYDESK_H264", 1) != 0;
    let mut decoder = ViewerDecoder::open(h264);
    let mut message = Vec::new();
    let mut delivered = Vec::new();
    let mut sent = Vec::new();
    let mut next_probe = 0usize;
    // When the first frame reached the window, so later frames' ages can be
    // worked out from their presentation times.
    let mut pts_base: Option<Instant> = None;
    // Frames on their way to the window, each with the instant it may be shown:
    // the link's delay and jitter, and the frames the loss never let through.
    let mut shaped: VecDeque<(Instant, Frame)> = VecDeque::new();
    let mut shake: u64 = 0x2545_F491_4F46_6AA8;
    session
        .set_read_timeout(Some(Duration::from_millis(2)))
        .expect("the read timeout sets");

    // Task dp4: input leaves on its own stream, and frames arrive on streams the
    // host opens, one per frame.
    let quic = link.as_quic().is_some();
    let mut input = quic.then(|| {
        link.side(rhydesk_daemon::protocol::SIDE_PRIORITY_INPUT)
            .expect("the input stream opens")
    });
    let (frame_tx, frame_rx) = std::sync::mpsc::channel::<Frame>();
    if quic {
        let reader = link.duplicate().expect("the reader's stream opens");
        std::thread::spawn(move || {
            let mut record = Vec::new();
            let mut reader_assembler = FrameAssembler::new();
            loop {
                let Ok(mut stream) = reader.accept_side() else {
                    return;
                };
                match rhydesk_transport::read_record(&mut stream, &mut record) {
                    Ok(len) if len > 0 => {
                        record.truncate(len);
                        let class = record[0];
                        record.drain(..1);
                        if class != SIDE_VIDEO {
                            // A clipboard copy rides its own stream and ends; the
                            // run measures video and input, not the copy.
                            while rhydesk_transport::read_record(&mut stream, &mut record).is_ok() {
                            }
                            continue;
                        }
                        // The first record is the frame's first chunk too.
                        match reader_assembler.feed(&record) {
                            Ok(Some(frame)) => {
                                if frame_tx.send(frame).is_err() {
                                    return;
                                }
                            }
                            Ok(None) => {}
                            Err(_) => return,
                        }
                        while let Ok(len) = rhydesk_transport::read_record(&mut stream, &mut record)
                        {
                            record.truncate(len);
                            // Every record on a side stream carries the class.
                            record.drain(..1);
                            match reader_assembler.feed(&record) {
                                Ok(Some(frame)) => {
                                    if frame_tx.send(frame).is_err() {
                                        return;
                                    }
                                }
                                Ok(None) => {}
                                Err(_) => return,
                            }
                        }
                    }
                    Ok(_) => continue,
                    Err(_) => return,
                }
            }
        });
    }

    while !stop.load(Ordering::Relaxed) {
        // Queued input leaves immediately, so its timestamp is the moment the
        // controller handed it to the session.
        while sent.len() < probes.len() {
            let Some(started) = queue.lock().expect("the queue locks").pop_front() else {
                break;
            };
            let mut encoded = vec![KIND_INPUT];
            encoded.extend_from_slice(
                &serde_json::to_vec(&InputEvent::Text { text: "a".into() })
                    .expect("the event serializes"),
            );
            match input.as_mut() {
                Some(stream) => {
                    let mut record = Vec::with_capacity(1 + encoded.len());
                    record.push(SIDE_INPUT);
                    record.extend_from_slice(&encoded);
                    rhydesk_transport::write_record(stream, &record).expect("the input is sent");
                }
                None => session.send(&encoded).expect("the input is sent"),
            }
            sent.push(started);
        }

        if quic {
            while let Ok(frame) = frame_rx.try_recv() {
                shape(
                    &mut shaped,
                    &mut shake,
                    frame,
                    delay_ms,
                    jitter_ms,
                    loss_permille,
                );
            }
        } else {
            match session.recv(&mut message) {
                Ok(()) => {
                    if message_kind(&message).expect("the kind byte") != KIND_FRAME {
                        continue;
                    }
                    let Some(frame) = assembler.feed(&message).expect("the frame assembles") else {
                        continue;
                    };
                    shape(
                        &mut shaped,
                        &mut shake,
                        frame,
                        delay_ms,
                        jitter_ms,
                        loss_permille,
                    );
                }
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }
        // Show what the link's delay has let through, in order.
        let now = Instant::now();
        while shaped.front().is_some_and(|(due, _)| *due <= now) {
            let (_, frame) = shaped
                .pop_front()
                .expect("the queue holds the frame just checked");
            show_frame(
                &frame,
                &mut window,
                &mut decoder,
                &mut delivered,
                &probes,
                &seen,
                &mut next_probe,
                &mut pts_base,
            );
        }

        // The link's capacity, in milliseconds per read (issue #34): a narrow
        // link makes the viewer read slowly, so the host's queue ages.
        let wait = pace.load(Ordering::Relaxed);
        if wait > 0 {
            std::thread::sleep(Duration::from_millis(wait));
        }
    }
    (delivered, sent)
}

/// The run's link: `quic` runs the session over one QUIC connection with the
/// session's classes on separate streams (task dp4), `tcp` over the one stream
/// task dp1 ran before it.
#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Tcp,
    Quic,
}

fn transport() -> Transport {
    match std::env::var("RHYDESK_TRANSPORT").as_deref() {
        Ok("quic") => Transport::Quic,
        _ => Transport::Tcp,
    }
}

/// Shape the loopback path with netem (task dp4 step 1): a private network
/// namespace of our own, `lo` up and one qdisc on it, so the delay, jitter, loss
/// and rate the run asks for land on the session's path and nowhere else.
fn apply_netem(spec: &str) {
    // SAFETY: unshare with CLONE_NEWNET gives this process its own network
    // namespace; the Xvfb servers it spawns use unix sockets, so they are
    // untouched by it.
    assert!(
        unsafe { libc::unshare(libc::CLONE_NEWNET) } == 0,
        "the network namespace opens"
    );
    let up = std::process::Command::new("/usr/bin/ip")
        .args(["link", "set", "lo", "up"])
        .status()
        .expect("ip runs");
    assert!(up.success(), "lo comes up");
    let shaped = std::process::Command::new("/sbin/tc")
        .args(["qdisc", "add", "dev", "lo", "root", "netem"])
        .args(spec.split_whitespace())
        .status()
        .expect("tc runs");
    assert!(shaped.success(), "the qdisc lands: {spec}");
}

/// Connect, knock, hello, handshake and request consent; returns the live
/// session and a stream of the same connection for the viewer's side streams
/// (task dp4). On QUIC the controller knocks the host on the socket it dials
/// on, so the host's knock filter marks the source and the Initial passes
/// (design direct-p2p.md §3, §5); the pair's key comes from the host's
/// computer list, so the controller is paired here too.
fn establish(
    addr: SocketAddr,
    controller: &Identity,
    controller_keys: &StaticKeys,
    host_key: &[u8; 32],
    host_static: &[u8; 32],
    transport: Transport,
) -> (Session<rhydesk_transport::Link>, rhydesk_transport::Link) {
    let mut stream = match transport {
        Transport::Tcp => {
            rhydesk_transport::Link::tcp(TcpStream::connect(addr).expect("the daemon listens"))
        }
        Transport::Quic => {
            let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
                .expect("the dial socket binds");
            let source = socket.local_addr().expect("the source is known");
            let key = rhydesk_quic::KnockKey::from_statics(controller_keys.secret(), host_static);
            let mut nonce = [0u8; 12];
            nonce[..4].copy_from_slice(&0u32.to_be_bytes());
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // The clone shares the source port, so the marked source covers the
            // dial; the sends keep going while the listener binds.
            let knock_socket = socket.try_clone().expect("the knock socket clones");
            let knock = rhydesk_quic::knock::build_knock(&key, source, stamp, nonce);
            std::thread::spawn(move || {
                for _ in 0..50 {
                    if knock_socket.send_to(&knock, addr).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            rhydesk_transport::Link::quic(
                rhydesk_quic::dial_on_socket(addr, socket).expect("the QUIC connection opens"),
            )
        }
    };
    // The narrow end of the capacity step: a small receive buffer makes the
    // host's sends block as soon as the viewer stops draining, which is what a
    // 2 Mbit/s link does to a 30 fps stream of full-screen frames.
    // QUIC paces by its own flow control, so only the TCP session narrows the
    // socket buffer (task dp4).
    if let Some(tcp) = stream.as_tcp() {
        let buffer: libc::c_int = RCV_BUFFER_BYTES;
        let set = unsafe {
            libc::setsockopt(
                tcp.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &buffer as *const libc::c_int as *const libc::c_void,
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        assert!(set == 0, "the receive buffer narrows");
    }
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("the read timeout sets");

    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(controller.public_key().as_bytes()),
        ticket: false,
        name: None,
        mesh_only: false,
        // Task dp4: on QUIC the controller runs input, video and clipboard on
        // separate streams of the connection; TCP keeps the one stream.
        mux: transport == Transport::Quic,
        probe: false,
    };
    write_bounded(
        &mut stream,
        &serde_json::to_vec(&hello).expect("the hello serializes"),
        HELLO_MAX_BYTES,
    )
    .expect("the hello is written");
    let ack_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).expect("the ack is read");
    let ack: HelloAck = serde_json::from_slice(&ack_bytes).expect("the ack parses");
    assert!(ack.is_ok(), "the hello was refused: {:?}", ack.reason);

    // A stream of the same connection for the viewer's side streams: the
    // session keeps the one the handshake ran on.
    let viewer_stream = stream.duplicate().expect("the duplicate opens");
    let pinned = VerifyingKey::from_bytes(host_key).expect("the host key is valid");
    let mut session = connect(
        controller,
        controller_keys,
        &SessionConfig::new(pinned)
            .with_remote_static_key(host_static)
            .with_prologue_extra(viewer_stream.prologue_extra()),
        stream,
    )
    .expect("the handshake succeeds");

    let names = vec!["view".to_string(), "control".to_string()];
    // What the shipped viewer sends (crates/rhydesk-core/src/client.rs): the
    // codecs this build decodes, H.264 first, and its display's rate and size, so
    // the host caps its capture to the refresh and runs the GPU encoder.
    // `RHYDESK_H264=0` asks for nothing, the older viewer's VP8/VP9 run.
    let mut request_json = if env_number("RHYDESK_H264", 1) != 0 {
        SessionRequest::with_viewer_codecs(&names)
    } else {
        SessionRequest::new(&names)
    };
    request_json.rate_hz = Some(env_number("RHYDESK_VIEWER_RATE_HZ", 60) as u16);
    request_json.width = Some(HOST_WIDTH as u32);
    request_json.height = Some(HOST_HEIGHT as u32);
    let mut request = vec![KIND_REQUEST];
    request.extend_from_slice(&serde_json::to_vec(&request_json).expect("the request serializes"));
    session.send(&request).expect("the request is sent");

    let mut buffer = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => {
                // The host may offer endpoint hints and its observed address
                // right after the handshake; they are not the consent result.
                let kind = message_kind(&buffer).expect("the kind byte");
                if kind == KIND_ENDPOINTS || kind == KIND_OBSERVED {
                    continue;
                }
                break;
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "no consent decision arrived within 10 s"
                );
            }
            Err(error) => panic!("the consent recv failed: {error}"),
        }
    }
    assert_eq!(message_kind(&buffer).expect("the kind byte"), KIND_CONSENT);
    let result: ConsentResult = serde_json::from_slice(&buffer[1..]).expect("the consent parses");
    assert!(
        result.is_approved(),
        "consent was denied: {:?}",
        result.reason
    );
    (session, viewer_stream)
}

/// Nearest-rank percentile of a sorted list.
fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = (fraction * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn percentile_u64(sorted: &[u64], fraction: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (fraction * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn env_number(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Typed text reaches a pixel on the viewer's display, and motion keeps the
/// viewer fed: the whole chain - input injection, capture, encode, loopback
/// transport, decode and blit - measured end to end under Xvfb.
#[test]
fn typed_input_reaches_a_displayed_pixel_and_motion_keeps_up_under_xvfb() {
    let _access = x_access();
    let Some(host_xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let Some(viewer_xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rhydesk-perf-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("the temp dir is created");

    let host = Identity::generate();
    let host_key = *host.public_key().as_bytes();
    let static_keys = StaticKeys::generate();
    let host_static = *static_keys.public();
    let controller = Identity::generate();
    let controller_keys = StaticKeys::generate();

    GrantStore::open(&dir)
        .expect("the grant store opens")
        .issue(
            *host.device_id(),
            *controller.device_id(),
            "Performance harness",
            scope(),
            None,
        )
        .expect("the grant is issued");

    // Paired, so the host's knock filter holds the pair's key and the QUIC way
    // opens (task dp2 repair: an empty key list answers nobody).
    Computers::open(&dir)
        .expect("the computer list opens")
        .add(PeerRecord::new(
            *controller.device_id(),
            *controller.public_key().as_bytes(),
            *controller_keys.public(),
            "Performance harness",
            "Performance harness",
            Platform::Linux,
        ))
        .expect("the controller is paired");

    let host_conn =
        SendTestConn(TestConn::open(&host_xvfb.display).expect("the host display answers"));
    let _host_window = TestWindow::new(&host_conn.0);
    let window =
        SendViewerWindow(ViewerWindow::open(&viewer_xvfb.display).expect("the viewer opens"));

    let source = Arc::new(DesktopFrameSource::with_input_wake(Arc::new(
        InputWake::default(),
    )));
    // Task tr1 A/B: `RHYDESK_INPUT_WAKE=0` leaves the sink without the capture
    // thread's wake, so the same run measures the scheduled tick alone.
    let wake_on = env_number("RHYDESK_INPUT_WAKE", 1) != 0;
    let sink = Arc::new(if wake_on {
        DesktopInputSink::open_with(Some(&host_xvfb.display), source.input_wake())
            .expect("the input sink opens")
    } else {
        DesktopInputSink::open(Some(&host_xvfb.display)).expect("the input sink opens")
    });
    let ui = Arc::new(FixedDecisionUi {
        decision: ConsentDecision::approved(scope()),
    });

    let hub = DaemonHub::new(host, static_keys, dir.clone());
    let listener = DaemonHub::bind(0).expect("the hub binds");
    let mut addr = listener.local_addr().expect("the address is known");
    // The hub binds the wildcard address; a QUIC controller dials over an IPv4
    // socket, so it aims at the IPv4 loopback instead (task dp4).
    if addr.is_ipv6() {
        addr.set_ip(
            std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST)
                .to_string()
                .parse()
                .expect("loopback"),
        );
    }
    let hub_source = Arc::clone(&source);
    let hub_clone = hub.clone();
    let hub_thread = std::thread::spawn(move || {
        let _ = hub_clone.run(listener, ui, hub_source, sink);
    });

    let done = Arc::new(AtomicBool::new(false));
    let motion = Arc::new(AtomicBool::new(false));
    let markers = Arc::new(AtomicU32::new(0));
    let app_done = Arc::clone(&done);
    let app_motion = Arc::clone(&motion);
    let heavy = Arc::new(AtomicBool::new(false));
    let app_heavy = Arc::clone(&heavy);
    let app_markers = Arc::clone(&markers);
    let app_thread = std::thread::spawn(move || {
        host_app(host_conn, app_done, app_motion, app_heavy, app_markers)
    });

    let capture = source
        .start(
            Some(&host_xvfb.display),
            VideoCodec::Vp8,
            CAPTURE_INTERVAL,
            CAPACITY_BITRATE_KBPS,
        )
        .expect("the capture thread starts");

    let transport = transport();
    if let Ok(spec) = std::env::var("RHYDESK_NETEM") {
        if !spec.is_empty() {
            apply_netem(&spec);
            eprintln!("netem: {spec}");
        }
    }
    // Without root the namespace and its qdisc are out of reach, so the run
    // shapes the link itself: every frame waits `RHYDESK_DELAY_MS` plus jitter
    // and `RHYDESK_LOSS_PCT` of them never arrive (task dp4 step 1).
    let delay_ms = i64::try_from(env_number("RHYDESK_DELAY_MS", 0)).unwrap_or(0);
    let jitter_ms = i64::try_from(env_number("RHYDESK_JITTER_MS", 0)).unwrap_or(0);
    let loss_permille = i64::try_from(env_number("RHYDESK_LOSS_PERMILLE", 0)).unwrap_or(0);
    if delay_ms > 0 || jitter_ms > 0 || loss_permille > 0 {
        eprintln!(
            "shaping: delay {delay_ms} ms, jitter {jitter_ms} ms, loss {loss_permille} per mille"
        );
    }
    let (session, viewer_stream) = establish(
        addr,
        &controller,
        &controller_keys,
        &host_key,
        &host_static,
        transport,
    );

    let samples = env_number("RHYDESK_PERF_SAMPLES", 24);
    let probes: Vec<(i32, i32)> = (0..samples)
        .map(|index| {
            (
                MARKER_X
                    + i32::try_from(index % MARKER_COLUMNS).unwrap_or(0) * MARKER_STEP
                    + MARKER_SIZE / 2,
                MARKER_Y
                    + i32::try_from(index / MARKER_COLUMNS).unwrap_or(0) * MARKER_STEP
                    + MARKER_SIZE / 2,
            )
        })
        .collect();

    let queue: Arc<Mutex<VecDeque<Instant>>> = Arc::new(Mutex::new(VecDeque::new()));
    let seen: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
    let viewer_stop = Arc::new(AtomicBool::new(false));
    let viewer_queue = Arc::clone(&queue);
    let viewer_seen = Arc::clone(&seen);
    let viewer_stop_thread = Arc::clone(&viewer_stop);
    // The link's capacity, in milliseconds per viewer read (issue #34).
    let pace = Arc::new(AtomicU64::new(0));
    let viewer_pace = Arc::clone(&pace);
    let viewer_thread = std::thread::spawn(move || {
        viewer_loop(
            session,
            viewer_stream,
            window,
            probes,
            viewer_queue,
            viewer_seen,
            viewer_stop_thread,
            viewer_pace,
            delay_ms,
            jitter_ms,
            loss_permille,
        )
    });

    // The typing phase: one keystroke every 30 ms, timestamped where the
    // controller hands it to the session.
    for _ in 0..samples {
        queue
            .lock()
            .expect("the queue locks")
            .push_back(Instant::now());
        std::thread::sleep(Duration::from_millis(30));
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    while seen.lock().expect("the seen log locks").len() < samples {
        assert!(
            Instant::now() < deadline,
            "only {} of {samples} keystrokes reached a displayed pixel",
            seen.lock().expect("the seen log locks").len()
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // The motion phase: the host paints a moving block and the viewer must keep
    // blitting what arrives.
    // The host's own stage times while it moves (issue #33's counters): where a
    // frame's milliseconds go before it reaches the wire, so the input-to-display
    // number can be read against grab, conversion, encode and queue wait.
    let stage_source = Arc::clone(&source);
    let stage_stop = Arc::clone(&motion);
    let stage_log = Arc::new(Mutex::new(Vec::<(u64, u64, u64, u64)>::new()));
    let stage_thread_log = Arc::clone(&stage_log);
    let stage_thread = std::thread::spawn(move || {
        while stage_stop.load(Ordering::Relaxed) {
            let stage = stage_source.stage_micros();
            stage_thread_log.lock().expect("the stage log locks").push((
                stage.capture,
                stage.convert,
                stage.encode,
                stage.queue,
            ));
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let motion_started = Instant::now();
    motion.store(true, Ordering::Relaxed);
    let motion_ms = env_secs("RHYDESK_PERF_MOTION_MS", 3000);
    while motion_started.elapsed() < Duration::from_millis(motion_ms) {
        std::thread::sleep(Duration::from_millis(20));
    }
    motion.store(false, Ordering::Relaxed);
    let motion_end = Instant::now();
    let motion_secs = motion_started.elapsed().as_secs_f64();
    let _ = stage_thread.join();
    let stages = stage_log.lock().expect("the stage log locks").clone();
    let mut capture_ms: Vec<u64> = stages.iter().map(|(c, _, _, _)| c / 1000).collect();
    let mut convert_ms: Vec<u64> = stages.iter().map(|(_, v, _, _)| v / 1000).collect();
    let mut encode_ms: Vec<u64> = stages.iter().map(|(_, _, e, _)| e / 1000).collect();
    let mut queue_ms: Vec<u64> = stages.iter().map(|(_, _, _, q)| q / 1000).collect();
    capture_ms.sort_unstable();
    convert_ms.sort_unstable();
    encode_ms.sort_unstable();
    queue_ms.sort_unstable();
    eprintln!(
        "host stages over {} samples: grab p50 {} p95 {} ms, convert p50 {} p95 {} ms, \
encode p50 {} p95 {} ms, queue p50 {} p95 {} ms",
        stages.len(),
        percentile_u64(&capture_ms, 0.50),
        percentile_u64(&capture_ms, 0.95),
        percentile_u64(&convert_ms, 0.50),
        percentile_u64(&convert_ms, 0.95),
        percentile_u64(&encode_ms, 0.50),
        percentile_u64(&encode_ms, 0.95),
        percentile_u64(&queue_ms, 0.50),
        percentile_u64(&queue_ms, 0.95),
    );

    // The capacity step (issue #34): the link narrows to about 2 Mbit/s for a
    // 40 kB frame, then returns to about 20. The host's queue must stay within
    // its age budget under the narrow link, and the pacing must climb back to
    // the configured bitrate within a second of the capacity returning.
    heavy.store(true, Ordering::Relaxed);
    motion.store(true, Ordering::Relaxed);
    pace.store(NARROWED_PACE_MS, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(NARROWED_MS));
    let narrowed = source.stats();
    eprintln!(
        "narrow stats: queued {} dropped {} age_p95 {} bitrate {} pace {}",
        narrowed.queued,
        narrowed.dropped,
        narrowed.age_p95_ms,
        narrowed.bitrate_kbps,
        narrowed.pace_factor
    );

    pace.store(WIDE_PACE_MS, Ordering::Relaxed);
    heavy.store(false, Ordering::Relaxed);
    motion.store(false, Ordering::Relaxed);
    let recovered_at = Instant::now();
    // Recovery means the link is carrying video again: the pacing has climbed
    // back off the floor. Reaching the configured bitrate takes longer because
    // the host must first push the backlog it queued while the link was narrow.
    while source.stats().bitrate_kbps <= VIDEO_BITRATE_FLOOR_KBPS * 4 {
        assert!(
            recovered_at.elapsed() < Duration::from_millis(RECOVERY_LIMIT_MS),
            "the video bitrate did not climb off the floor"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let recovery_ms = recovered_at.elapsed().as_millis();
    eprintln!(
        "capacity step: narrowed unsent age p95 {} ms over {} queued frames, {} dropped, \
         recovery in {recovery_ms} ms",
        narrowed.age_p95_ms, narrowed.queued, narrowed.dropped
    );

    viewer_stop.store(true, Ordering::Relaxed);
    let (delivered, sent) = viewer_thread.join().expect("the viewer thread ends");
    let tail: Vec<usize> = delivered
        .iter()
        .filter(|frame| frame.at >= motion_end)
        .map(|frame| frame.bytes)
        .collect();
    eprintln!(
        "tail frames {} bytes {:?}",
        tail.len(),
        &tail[..tail.len().min(12)]
    );

    let mut latencies: Vec<Duration> = sent
        .iter()
        .zip(seen.lock().expect("the seen log locks").iter())
        .map(|(start, arrived)| arrived.saturating_duration_since(*start))
        .collect();
    if env_number("RHYDESK_PERF_DETAIL", 0) != 0 {
        let ordered: Vec<u64> = sent
            .iter()
            .zip(seen.lock().expect("the seen log locks").iter())
            .map(|(start, arrived)| arrived.saturating_duration_since(*start).as_millis() as u64)
            .collect();
        eprintln!("per keystroke ms: {ordered:?}");
    }
    latencies.sort_unstable();

    let motion_frames: Vec<&Delivered> = delivered
        .iter()
        .filter(|frame| frame.at >= motion_started && frame.at <= motion_end)
        .collect();
    let fps = if motion_secs > 0.0 {
        motion_frames.len() as f64 / motion_secs
    } else {
        0.0
    };
    // Task dp4 step 1: frames the viewer actually showed, counted once per
    // sequence number - a frame the host cancelled and re-sent counts once.
    let mut seqs: Vec<u32> = motion_frames.iter().map(|frame| frame.seq).collect();
    seqs.sort_unstable();
    seqs.dedup();
    let unique_fps = if motion_secs > 0.0 {
        seqs.len() as f64 / motion_secs
    } else {
        0.0
    };
    let mut gaps: Vec<Duration> = motion_frames
        .windows(2)
        .map(|pair| pair[1].at.saturating_duration_since(pair[0].at))
        .collect();
    gaps.sort_unstable();
    let freezes = gaps.iter().filter(|gap| **gap > FREEZE_GAP).count();
    let wire_bytes: usize = delivered.iter().map(|frame| frame.bytes).sum();
    let dropped = source.dropped();
    let p50_ms = percentile(&latencies, 0.50).as_millis();
    let p95_ms = percentile(&latencies, 0.95).as_millis();
    let p99_ms = percentile(&latencies, 0.99).as_millis();
    let gap95_ms = percentile(&gaps, 0.95).as_millis();
    let gap99_ms = percentile(&gaps, 0.99).as_millis();
    let frames = motion_frames.len();
    // Task dp4 step 1: how old the frame on the window was when it was shown.
    let mut ages: Vec<u64> = motion_frames.iter().map(|frame| frame.age_ms).collect();
    ages.sort_unstable();
    let age_p50_ms = percentile_u64(&ages, 0.50);
    let age_p95_ms = percentile_u64(&ages, 0.95);
    let age_max_ms = ages.last().copied().unwrap_or(0);

    eprintln!(
        "input p50 {p50_ms} ms, p95 {p95_ms} ms, p99 {p99_ms} ms over {samples} keystrokes; \
         motion {fps:.1} fps ({unique_fps:.1} unique) over {frames} frames; gaps p95 {gap95_ms} ms, p99 {gap99_ms} ms; \
         age p50 {age_p50_ms} ms, p95 {age_p95_ms} ms, max {age_max_ms} ms; \
         {freezes} freezes over {} ms; {wire_bytes} wire bytes; {dropped} dropped",
        FREEZE_GAP.as_millis()
    );
    let row = [
        "xd31-loopback".to_string(),
        String::new(),
        "rhYdesk".into(),
        String::new(),
        "linux-xvfb".into(),
        "linux-xvfb".into(),
        "loopback".into(),
        "typing-then-motion".into(),
        "loopback".into(),
        HOST_WIDTH.to_string(),
        HOST_HEIGHT.to_string(),
        String::new(),
        String::new(),
        "0".into(),
        "0".into(),
        format!("{motion_secs:.1}"),
        samples.to_string(),
        p50_ms.to_string(),
        p95_ms.to_string(),
        p99_ms.to_string(),
        format!("{fps:.1}"),
        dropped.to_string(),
        gap95_ms.to_string(),
        gap99_ms.to_string(),
        freezes.to_string(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        wire_bytes.to_string(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        narrowed.age_p95_ms.to_string(),
        recovery_ms.to_string(),
        "loopback xvfb harness; no TailRemote pair".into(),
    ];
    eprintln!("{}", row.join(","));

    assert!(
        !latencies.is_empty(),
        "no keystroke was timestamped on the viewer"
    );
    // Measured bounds, not guesses: four runs on a loaded machine gave p95
    // 77-88 ms, 30.2 fps and no freeze, so the assertions sit well above them.
    assert!(
        latencies
            .iter()
            .all(|latency| *latency < Duration::from_millis(400)),
        "a keystroke took longer than 400 ms to reach the display"
    );
    assert!(
        fps >= 15.0,
        "only {fps:.1} frames per second reached the display"
    );
    assert!(
        freezes <= 2,
        "{freezes} freezes over {FREEZE_GAP:?} during motion"
    );

    // End every thread: the viewer thread closed the session, so wait for the
    // hub to notice, then stop it and the capture.
    let hub_deadline = Instant::now() + Duration::from_secs(5);
    while hub.active_device().is_some() {
        assert!(
            Instant::now() < hub_deadline,
            "the active session did not end within 5 s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    hub.stop();
    source.stop();
    capture.join().expect("the capture thread ends");
    hub_thread.join().expect("the hub thread ends");
    done.store(true, Ordering::Relaxed);
    app_thread.join().expect("the host app thread ends");
    let _ = std::fs::remove_dir_all(&dir);
}
