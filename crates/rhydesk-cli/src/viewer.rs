//! The windowed viewer for `rhydesk connect` (task rd22): a raw X11 window
//! that blits decoded VP8/VP9 frames and forwards keyboard, pointer and wheel
//! input to the host.
//!
//! The window is created on the caller's display (the `DISPLAY` environment
//! variable unless a name is given), sized to the first frame, and the image
//! is recreated whenever the frame size changes; nothing is scaled. Decoded
//! BGRA bytes go straight into an XImage of the server's default visual,
//! because a 24-bit truecolor visual packs pixels little-endian as B, G, R, A
//! — the same order [`rhydesk_session`] decodes into.
//!
//! One thread owns everything: Xlib is not thread-safe per connection and the
//! codec contexts are not `Send`. A single `poll` loop waits on the X11
//! connection fd and the session socket together, so a keystroke leaves
//! immediately and frames are blitted as they arrive.
//!
//! Pixel-buffer ownership is deliberate (verified against Xvfb): `XCreateImage`
//! does not allocate when handed a null buffer, and `XDestroyImage` frees the
//! buffer it was given. The viewer therefore keeps its own `Vec<u8>` and never
//! destroys the XImage; on a rare frame-size change the old XImage struct is
//! leaked rather than freed, because freeing it would free the pixel buffer the
//! viewer still owns.
//!
//! Declarations follow the installed X11 headers (Xlib.h, Xutil.h, poll.h), in
//! the same raw `extern "C"` style as the session's private ffi: no wrapper
//! crate, direct calls into libX11 and libc.

use std::ffi::CString;
use std::os::raw;
use std::path::Path;
use std::ptr;

use rhydesk_daemon::protocol::{
    clipboard_messages, clipboard_payload, message_kind, ClipboardReassembler, Frame,
    FrameAssembler, InputEvent, MouseButton, Warning, CODEC_H264, CODEC_VP8, CODEC_VP9,
    KIND_CLIPBOARD, KIND_FRAME, KIND_INPUT, KIND_WARNING, SIDE_CLIPBOARD, SIDE_INPUT,
    SIDE_PRIORITY_CLIPBOARD, SIDE_PRIORITY_INPUT, SIDE_VIDEO, WARNING_MAX_BYTES,
};
use rhydesk_session::{ClipboardSync, DecodedFrame, StreamCodec, VideoDecoder, PUMP_INTERVAL};
use rhydesk_transport::{write_record, Link, Session, TransportError};

use crate::connect::session_error;
use crate::CliError;

/// ZPixmap image format (Xlib.h).
const ZPIXMAP: raw::c_int = 2;
/// POLLIN (poll.h): the descriptor has data ready to read.
const POLLIN: raw::c_short = 1;
/// POLLERR (poll.h): the descriptor hit an error.
const POLLERR: raw::c_short = 8;
/// POLLHUP (poll.h): the peer closed the descriptor.
const POLLHUP: raw::c_short = 16;

// Event types (X.h).
const KEY_PRESS: raw::c_int = 2;
const KEY_RELEASE: raw::c_int = 3;
const BUTTON_PRESS: raw::c_int = 4;
const BUTTON_RELEASE: raw::c_int = 5;
const MOTION_NOTIFY: raw::c_int = 6;
const CLIENT_MESSAGE: raw::c_int = 33;

// Event selection mask (X.h): keyboard, buttons, pointer motion and the
// structure notifications that carry the window-manager delete message.
// ButtonRelease (1 << 4) and PointerMotion (1 << 7) are required: the router
// maps both, and without them a forwarded click would never be released and the
// pointer would never reach the host at all.
const EVENT_MASK: raw::c_long =
    (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 17);

/// Bytes reserved for one key's text in [`XLookupString`].
const LOOKUP_BUFFER: usize = 64;

/// `pollfd` (poll.h): one descriptor the loop waits on.
#[repr(C)]
struct PollFd {
    fd: raw::c_int,
    events: raw::c_short,
    revents: raw::c_short,
}

/// `XImage` (Xlib.h): the blitted image. Only the layout fields the viewer
/// reads are relied on; `funcs` is an opaque block of Xlib function pointers.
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

/// `XKeyEvent` (Xlib.h).
#[derive(Clone, Copy)]
#[repr(C)]
struct XKeyEvent {
    kind: raw::c_int,
    serial: raw::c_ulong,
    send_event: raw::c_int,
    display: *mut raw::c_void,
    window: u64,
    root: u64,
    subwindow: u64,
    time: raw::c_long,
    x: raw::c_int,
    y: raw::c_int,
    x_root: raw::c_int,
    y_root: raw::c_int,
    state: raw::c_uint,
    keycode: raw::c_uint,
    same_screen: raw::c_int,
}

/// `XButtonEvent` (Xlib.h): a key event whose detail is a button number.
#[derive(Clone, Copy)]
#[repr(C)]
struct XButtonEvent {
    kind: raw::c_int,
    serial: raw::c_ulong,
    send_event: raw::c_int,
    display: *mut raw::c_void,
    window: u64,
    root: u64,
    subwindow: u64,
    time: raw::c_long,
    x: raw::c_int,
    y: raw::c_int,
    x_root: raw::c_int,
    y_root: raw::c_int,
    state: raw::c_uint,
    button: raw::c_uint,
    same_screen: raw::c_int,
}

/// `XMotionEvent` (Xlib.h): a pointer motion event.
#[derive(Clone, Copy)]
#[repr(C)]
struct XMotionEvent {
    kind: raw::c_int,
    serial: raw::c_ulong,
    send_event: raw::c_int,
    display: *mut raw::c_void,
    window: u64,
    root: u64,
    subwindow: u64,
    time: raw::c_long,
    x: raw::c_int,
    y: raw::c_int,
    x_root: raw::c_int,
    y_root: raw::c_int,
    state: raw::c_uint,
    is_hint: raw::c_char,
    same_screen: raw::c_int,
}

/// The `data` union of `XClientMessageEvent` (Xlib.h).
#[derive(Clone, Copy)]
#[repr(C)]
union XClientData {
    b: [raw::c_char; 20],
    s: [raw::c_short; 10],
    l: [raw::c_long; 5],
}

/// `XClientMessageEvent` (Xlib.h): the window-manager delete message arrives
/// here.
#[derive(Clone, Copy)]
#[repr(C)]
struct XClientMessageEvent {
    kind: raw::c_int,
    serial: raw::c_ulong,
    send_event: raw::c_int,
    display: *mut raw::c_void,
    window: u64,
    message_type: u64,
    format: raw::c_int,
    data: XClientData,
}

/// `XEvent` (Xlib.h): the event union. `kind` overlaps the first field of each
/// event struct, so it always holds the event type. Xlib 1.8 keeps
/// `long pad[24]` inside the union, so `XNextEvent` writes 192 bytes whatever
/// the event's own size is; the pad member keeps every read inside the union.
#[repr(C)]
union XEventUnion {
    kind: raw::c_int,
    xkey: XKeyEvent,
    xbutton: XButtonEvent,
    xmotion: XMotionEvent,
    xclient: XClientMessageEvent,
    pad: [raw::c_long; 24],
}

/// `XWindowAttributes` (Xlib.h), truncated to the geometry the tests read.
/// The stream codec a frame's codec byte names, if this build knows it.
fn stream_codec(byte: u8) -> Option<StreamCodec> {
    match byte {
        CODEC_VP8 => Some(StreamCodec::Vp8),
        CODEC_VP9 => Some(StreamCodec::Vp9),
        CODEC_H264 => Some(StreamCodec::H264),
        _ => None,
    }
}

#[cfg(test)]
#[repr(C)]
struct XWindowAttributes {
    x: raw::c_int,
    y: raw::c_int,
    width: raw::c_int,
    height: raw::c_int,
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
    fn XSelectInput(dpy: *mut raw::c_void, window: u64, mask: raw::c_long) -> raw::c_int;
    fn XMapWindow(dpy: *mut raw::c_void, window: u64) -> raw::c_int;
    fn XResizeWindow(
        dpy: *mut raw::c_void,
        window: u64,
        width: raw::c_uint,
        height: raw::c_uint,
    ) -> raw::c_int;
    fn XCreateGC(
        dpy: *mut raw::c_void,
        drawable: u64,
        mask: raw::c_ulong,
        values: *mut raw::c_void,
    ) -> *mut raw::c_void;
    fn XFree(pointer: *mut raw::c_void) -> raw::c_int;
    fn XConnectionNumber(dpy: *mut raw::c_void) -> raw::c_int;
    fn XPending(dpy: *mut raw::c_void) -> raw::c_int;
    fn XNextEvent(dpy: *mut raw::c_void, event: *mut XEventUnion) -> raw::c_int;
    fn XFlush(dpy: *mut raw::c_void) -> raw::c_int;
    fn XLookupString(
        event: *mut XKeyEvent,
        buffer: *mut raw::c_char,
        bytes_buffer: raw::c_int,
        keysym: *mut u64,
        status: *mut raw::c_void,
    ) -> raw::c_int;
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
    fn XInternAtom(
        dpy: *mut raw::c_void,
        name: *const raw::c_char,
        only_if_exists: raw::c_int,
    ) -> u64;
    fn XSetWMProtocols(
        dpy: *mut raw::c_void,
        window: u64,
        protocols: *const u64,
        count: raw::c_int,
    ) -> raw::c_int;
    fn XStoreName(dpy: *mut raw::c_void, window: u64, name: *const raw::c_char) -> raw::c_int;

    // Test-only: reading the window back and its geometry.
    #[cfg(test)]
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
    #[cfg(test)]
    fn XDestroyImage(image: *mut XImage) -> raw::c_int;
    #[cfg(test)]
    fn XGetWindowAttributes(
        dpy: *mut raw::c_void,
        window: u64,
        attributes: *mut XWindowAttributes,
    ) -> raw::c_int;
    #[cfg(test)]
    fn XSync(dpy: *mut raw::c_void, discard: raw::c_int) -> raw::c_int;
    #[cfg(test)]
    fn XFetchName(dpy: *mut raw::c_void, window: u64, name: *mut *mut raw::c_char) -> raw::c_int;
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    fn XWarpPointer(
        dpy: *mut raw::c_void,
        src_w: u64,
        dst_w: u64,
        src_x: raw::c_int,
        src_y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
        dest_x: raw::c_int,
        dest_y: raw::c_int,
    ) -> raw::c_int;
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: raw::c_ulong, timeout: raw::c_int) -> raw::c_int;
}

/// What the viewer does with one X event.
#[derive(Debug, PartialEq)]
enum ViewerAction {
    /// Forward this input event to the host.
    Input(InputEvent),
    /// The window asked to close.
    Close,
}

/// One thing that arrived on a QUIC session's side streams (task dp4, design
/// direct-p2p.md §8): a whole video frame the host sent on its own stream, or
/// clipboard text the host sent on its own lowest-priority stream.
pub enum FrameFeedItem {
    /// A complete frame, assembled from the stream that carried it.
    Frame(Frame),
    /// Text the host copied, reassembled from its chunks.
    Text(String),
    /// The connection is over and no more items will come. A QUIC session has no
    /// socket of its own for the poll loop to watch, so this is the only sign
    /// that a session the host ended has ended here too.
    End,
}

/// The streams a QUIC session runs the classes on (task dp4): frames and
/// clipboard text arrive on streams the host opened, and a reader thread hands
/// them to the poll loop through `fd`, so the loop never waits on one stream.
pub struct ViewerSides {
    /// The pipe the reader signals and the channel the frames travel on.
    pub feed: FrameFeed,
    /// Input leaves on this stream, the highest priority: a key never waits
    /// behind a frame.
    pub input: Link,
}

/// A reader thread's handoff: `fd` is a pipe the thread writes one byte to per
/// delivered item, so the poll loop wakes on it.
pub struct FrameFeed {
    /// The pipe's read end, polled beside the X connection and the session.
    pub fd: raw::c_int,
    /// The items the thread delivered.
    pub rx: std::sync::mpsc::Receiver<FrameFeedItem>,
}

impl ViewerSides {
    /// Open the session's side streams on a QUIC connection (task dp4): input on
    /// the highest priority, clipboard on the lowest, and a reader thread that
    /// takes the streams the host opens - one per video frame, plus its own
    /// clipboard stream - assembles each frame and hands it to the poll loop.
    pub fn open(link: &Link) -> Result<Self, CliError> {
        let input = link.side(SIDE_PRIORITY_INPUT)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pipe = [0i32; 2];
        // SAFETY: pipe2 with O_NONBLOCK is available on every Unix this runs on;
        // the two descriptors are the pipe's read and write ends.
        let rc = unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_NONBLOCK) };
        if rc != 0 {
            return Err(CliError::Io(std::io::Error::last_os_error()));
        }
        let wake_fd = pipe[1];
        let reader = link.duplicate()?;
        std::thread::spawn(move || {
            take_side_streams(reader, &tx, wake_fd);
            // The connection is over. Say so once: on a QUIC session the poll
            // loop watches no socket of its own, so without this sign a session
            // the host ended (a revoke, a stop, a close) would leave the viewer
            // running and its "session ended" line never printed.
            let _ = tx.send(FrameFeedItem::End);
            let byte = [1u8];
            // SAFETY: the pipe's write end is open for the whole run and the byte
            // is a single one, so the write either lands or the pipe is gone.
            let _ = unsafe { libc::write(wake_fd, byte.as_ptr().cast(), byte.len()) };
        });
        Ok(Self {
            feed: FrameFeed { fd: pipe[0], rx },
            input,
        })
    }
}

/// Take the streams the host opens - one per video frame, plus its own clipboard
/// stream - until the connection ends, and hand what they carry to the poll loop
/// (task dp4). The first record of a stream says which class it carries.
fn take_side_streams(
    stream: Link,
    tx: &std::sync::mpsc::Sender<FrameFeedItem>,
    wake_fd: raw::c_int,
) {
    let mut assembler = FrameAssembler::new();
    let mut clipboard_reassembler = ClipboardReassembler::default();
    let mut record = Vec::new();
    loop {
        let Ok(mut accepted) = stream.accept_side() else {
            return;
        };
        // The first record says what the stream carries.
        let Some(len) = read_side_record(&mut accepted, &mut record) else {
            return;
        };
        record.truncate(len);
        let class = record[0];
        record.drain(..1);
        match class {
            // The first record is the class's first message too, so it joins the
            // stream's own reads instead of being dropped.
            SIDE_VIDEO => {
                if feed_video(&record, &mut assembler, tx, wake_fd).is_err() {
                    return;
                }
                while let Some(len) = read_side_record(&mut accepted, &mut record) {
                    record.truncate(len);
                    // Every record on a side stream carries the class.
                    record.drain(..1);
                    if feed_video(&record, &mut assembler, tx, wake_fd).is_err() {
                        return;
                    }
                }
            }
            SIDE_CLIPBOARD => {
                if feed_clipboard(&record, &mut clipboard_reassembler, tx, wake_fd).is_err() {
                    return;
                }
                while let Some(len) = read_side_record(&mut accepted, &mut record) {
                    record.truncate(len);
                    record.drain(..1);
                    if feed_clipboard(&record, &mut clipboard_reassembler, tx, wake_fd).is_err() {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Hand one video record to the assembler and, when the frame is complete, to
/// the poll loop (task dp4).
fn feed_video(
    record: &[u8],
    assembler: &mut FrameAssembler,
    tx: &std::sync::mpsc::Sender<FrameFeedItem>,
    wake_fd: raw::c_int,
) -> Result<(), CliError> {
    if let Ok(Some(frame)) = assembler.feed(record) {
        notify(tx, wake_fd, FrameFeedItem::Frame(frame))?;
    }
    Ok(())
}

/// Hand one clipboard record to the reassembler and, when the copy is whole, to
/// the poll loop (task dp4).
fn feed_clipboard(
    record: &[u8],
    reassembler: &mut ClipboardReassembler,
    tx: &std::sync::mpsc::Sender<FrameFeedItem>,
    wake_fd: raw::c_int,
) -> Result<(), CliError> {
    if let Ok(payload) = clipboard_payload(record) {
        if let Some(text) = reassembler.push(payload) {
            notify(tx, wake_fd, FrameFeedItem::Text(text))?;
        }
    }
    Ok(())
}

/// Read one record off a side stream, returning its length, or `None` when the
/// stream ended (task dp4): the host finishes a frame's stream when it drops it,
/// which is how a frame the viewer waited for too long is cancelled.
fn read_side_record(stream: &mut Link, record: &mut Vec<u8>) -> Option<usize> {
    rhydesk_transport::read_record(stream, record).ok()
}

/// Hand one item to the poll loop and wake it through the pipe.
fn notify(
    tx: &std::sync::mpsc::Sender<FrameFeedItem>,
    fd: raw::c_int,
    item: FrameFeedItem,
) -> Result<(), CliError> {
    if tx.send(item).is_err() {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "the viewer's poll loop ended",
        )));
    }
    // SAFETY: the pipe is non-blocking and its buffer holds far more than one
    // byte; a full buffer means the loop has not drained it yet.
    let byte = [1u8];
    unsafe {
        libc::write(fd, byte.as_ptr().cast(), 1);
    };
    Ok(())
}

/// Send the events this pass collected (task dp4): a run of mouse movements
/// keeps only its newest position, so a slow link carries where the pointer is
/// now and not every place it passed through, while keys, buttons and text keep
/// their order - a movement followed by a click still arrives in that order.
/// On a QUIC session the events ride the input stream, the highest priority, so
/// they never wait behind a frame; on TCP they ride the session as before.
fn flush_input(
    session: &mut Session<Link>,
    sides: Option<&mut ViewerSides>,
    pending: &mut Vec<InputEvent>,
) -> Result<(), CliError> {
    if pending.is_empty() {
        return Ok(());
    }
    let mut out: Vec<InputEvent> = Vec::with_capacity(pending.len());
    for event in pending.drain(..) {
        if matches!(event, InputEvent::PointerMove { .. }) {
            if let Some(last) = out.last_mut() {
                if matches!(last, InputEvent::PointerMove { .. }) {
                    *last = event;
                    continue;
                }
            }
        }
        out.push(event);
    }
    match sides {
        Some(sides) => {
            for event in out {
                let mut encoded = vec![KIND_INPUT];
                encoded.extend_from_slice(&serde_json::to_vec(&event)?);
                let mut record = Vec::with_capacity(1 + encoded.len());
                record.push(SIDE_INPUT);
                record.extend_from_slice(&encoded);
                write_record(&mut sides.input, &record)?;
            }
        }
        None => {
            for event in out {
                let mut encoded = vec![KIND_INPUT];
                encoded.extend_from_slice(&serde_json::to_vec(&event)?);
                session.send(&encoded)?;
            }
        }
    }
    Ok(())
}

/// Maps X events to protocol input, holding the pointer-dedup state.
struct InputRouter {
    wm_delete: u64,
    window: u64,
    pointer: Option<(i32, i32)>,
}

impl InputRouter {
    /// Map one event. `keysym` and `text` come from [`XLookupString`] for key
    /// events (both zero for other events); motion events only fire when the
    /// pointer actually moved.
    fn route(&mut self, event: &XEventUnion, keysym: u32, text: &str) -> Option<ViewerAction> {
        // SAFETY: `kind` overlaps the first field of every event struct, so it
        // always holds the initialized event type written by XNextEvent.
        let kind = unsafe { event.kind };
        match kind {
            KEY_PRESS | KEY_RELEASE => {
                let down = kind == KEY_PRESS;
                if down && !text.is_empty() {
                    Some(ViewerAction::Input(InputEvent::Text {
                        text: text.to_owned(),
                    }))
                } else {
                    Some(ViewerAction::Input(InputEvent::Key { keysym, down }))
                }
            }
            BUTTON_PRESS | BUTTON_RELEASE => {
                let down = kind == BUTTON_PRESS;
                let button = unsafe { event.xbutton.button };
                match button {
                    1 => Some(ViewerAction::Input(InputEvent::Button {
                        button: MouseButton::Left,
                        down,
                    })),
                    2 => Some(ViewerAction::Input(InputEvent::Button {
                        button: MouseButton::Middle,
                        down,
                    })),
                    3 => Some(ViewerAction::Input(InputEvent::Button {
                        button: MouseButton::Right,
                        down,
                    })),
                    // Wheel buttons only act on press; X button 4 is up
                    // (negative delta) and 5 is down (positive), matching the
                    // session's scroll convention.
                    4 if down => Some(ViewerAction::Input(InputEvent::Scroll { delta: -1 })),
                    5 if down => Some(ViewerAction::Input(InputEvent::Scroll { delta: 1 })),
                    _ => None,
                }
            }
            MOTION_NOTIFY => {
                let (x_root, y_root) = unsafe { (event.xmotion.x_root, event.xmotion.y_root) };
                if self.pointer == Some((x_root, y_root)) {
                    None
                } else {
                    self.pointer = Some((x_root, y_root));
                    Some(ViewerAction::Input(InputEvent::PointerMove {
                        x: x_root as u16,
                        y: y_root as u16,
                    }))
                }
            }
            CLIENT_MESSAGE => {
                let closes = unsafe {
                    let client = event.xclient;
                    client.message_type == self.wm_delete
                        && client.format == 32
                        && client.data.l[0] as u64 == self.window
                };
                if closes {
                    Some(ViewerAction::Close)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// A live X11 viewer window. Opens on the caller's display, blits decoded
/// frames and forwards input while [`Window::pump`] runs.
pub struct Window {
    display: *mut raw::c_void,
    /// The display name this window was opened on (`None` = `$DISPLAY`), which
    /// is also the display the session's clipboard worker owns (issue #20).
    display_name: Option<String>,
    visual: *mut raw::c_void,
    window: u64,
    gc: *mut raw::c_void,
    fd: raw::c_int,
    image: *mut XImage,
    buffer: Vec<u8>,
    width: u32,
    height: u32,
    mapped: bool,
    closed: bool,
    router: InputRouter,
}

impl Window {
    /// Open a viewer window on `display_name` (or the `DISPLAY` environment
    /// variable when `None`). Fails when no display answers or the default
    /// visual is not 24-bit truecolor, so the caller can fall back to the
    /// terminal viewer.
    pub fn open(display_name: Option<&str>) -> Result<Self, CliError> {
        rhydesk_session::init_x_threads();
        let name = match display_name {
            Some(name) => Some(
                CString::new(name)
                    .map_err(|_| CliError::Argument("the display name is not valid".into()))?,
            ),
            None => None,
        };
        let name_ptr = name.as_ref().map_or(ptr::null(), |value| value.as_ptr());
        // SAFETY: XOpenDisplay returns null when it cannot reach the display;
        // every later call is guarded by the null checks below.
        let display = unsafe { XOpenDisplay(name_ptr) };
        if display.is_null() {
            return Err(CliError::Argument("the X display is not reachable".into()));
        }
        // SAFETY: display is non-null here.
        let screen = unsafe { XDefaultScreen(display) };
        // SAFETY: display and screen are valid.
        if unsafe { XDefaultDepth(display, screen) } != 24 {
            // SAFETY: display is non-null.
            unsafe { XCloseDisplay(display) };
            return Err(CliError::Argument(
                "the X display is not 24-bit truecolor".into(),
            ));
        }
        // SAFETY: display and screen are valid.
        let visual = unsafe { XDefaultVisual(display, screen) };
        // SAFETY: display is non-null.
        let root = unsafe { XDefaultRootWindow(display) };
        // SAFETY: root is a valid window on this display.
        let window = unsafe { XCreateSimpleWindow(display, root, 0, 0, 1, 1, 0, 0, 0) };
        // SAFETY: window is valid on this display.
        unsafe { XSelectInput(display, window, EVENT_MASK) };
        // SAFETY: display is non-null; the atom name is a null-terminated C string.
        let wm_delete = unsafe { XInternAtom(display, c"WM_DELETE_WINDOW".as_ptr(), 0) };
        // SAFETY: window and wm_delete are valid.
        unsafe { XSetWMProtocols(display, window, &wm_delete, 1) };
        // SAFETY: window is valid on this display; the name is a null-terminated C string.
        unsafe { XStoreName(display, window, c"rhYdesk".as_ptr()) };
        // SAFETY: window is valid on this display.
        let gc = unsafe { XCreateGC(display, window, 0, ptr::null_mut()) };
        // SAFETY: display is non-null.
        let fd = unsafe { XConnectionNumber(display) };
        Ok(Window {
            display,
            display_name: display_name.map(str::to_owned),
            visual,
            window,
            gc,
            fd,
            image: ptr::null_mut(),
            buffer: Vec::new(),
            width: 0,
            height: 0,
            mapped: false,
            closed: false,
            router: InputRouter {
                wm_delete,
                window,
                pointer: None,
            },
        })
    }

    /// Run the viewer until the window closes, the session ends or the display
    /// drops. Returns how many frames were blitted. `session_fd` is a duplicate
    /// of the session socket the poll loop waits on; `control` gates input;
    /// `save` names a path that receives every decoded frame as a PPM image;
    /// `clipboard` starts the session's clipboard worker on this window's
    /// display (issue #20), which polls the desktop clipboard, puts the peer's
    /// text on it and reports local copies to the peer; `sides` are the QUIC
    /// session's side streams (task dp4), when the session runs them.
    pub fn pump(
        &mut self,
        session: &mut Session<Link>,
        session_fd: raw::c_int,
        control: bool,
        save: Option<&Path>,
        clipboard: bool,
        mut sides: Option<&mut ViewerSides>,
    ) -> Result<u64, CliError> {
        let mut assembler = FrameAssembler::new();
        let mut decoder: Option<(u8, VideoDecoder)> = None;
        let mut message = Vec::new();
        let mut frames = 0u64;
        // A clipboard session polls at the clipboard's own rate so a local copy
        // is noticed; without one the loop waits forever, as before.
        let worker = clipboard.then(|| ClipboardSync::start(self.display_name.clone()));
        // Task rk3b step 6: a copy over the single-message bound arrives as
        // several chunks; the reassembler collects them into one text.
        let mut clipboard_reassembler = ClipboardReassembler::default();
        // Task dp4: mouse movement keeps only the newest position of a burst, so
        // a slow link carries where the pointer is now and not every place it
        // passed through; keys, buttons and text keep their order.
        let mut pending_input: Vec<InputEvent> = Vec::new();
        let wait_ms: raw::c_int = if worker.is_some() {
            PUMP_INTERVAL.as_millis() as raw::c_int
        } else {
            -1
        };
        // Three descriptors, whichever are absent carry -1 and poll reports
        // POLLNVAL for them: the X connection is always there, the session
        // socket only on TCP, the frame pipe only on a QUIC session (task dp4).
        let mut fds = [
            PollFd {
                fd: self.fd,
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: session_fd,
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: sides.as_ref().map_or(-1, |sides| sides.feed.fd),
                events: POLLIN,
                revents: 0,
            },
        ];
        let nfds: raw::c_ulong = 3;

        loop {
            // A copy on this computer leaves for the peer while the session
            // holds clipboard: one message when it fits, several chunked ones
            // up to the 1 MB total when it does not (task rk3b step 6).
            if let Some(text) = worker.as_ref().and_then(ClipboardSync::take_local_change) {
                if let Some(sides) = sides.as_deref_mut() {
                    // One stream per copy, finished when the copy ends, so the
                    // reader thread moves on to the next frame.
                    let mut stream = sides.input.side(SIDE_PRIORITY_CLIPBOARD)?;
                    for encoded in clipboard_messages(&text)? {
                        let mut record = Vec::with_capacity(1 + encoded.len());
                        record.push(SIDE_CLIPBOARD);
                        record.extend_from_slice(&encoded);
                        write_record(&mut stream, &record)?;
                    }
                } else {
                    for encoded in clipboard_messages(&text)? {
                        session.send(&encoded)?;
                    }
                }
            }

            // Drain any events already buffered so input leaves immediately.
            while !self.closed && unsafe { XPending(self.display) } > 0 {
                let mut event = XEventUnion { kind: 0 };
                // SAFETY: an event is pending, so XNextEvent will not block.
                unsafe { XNextEvent(self.display, &mut event) };
                if !self.handle_event(&mut event, control, &mut pending_input)? {
                    break;
                }
            }
            if self.closed {
                break;
            }
            flush_input(session, sides.as_deref_mut(), &mut pending_input)?;

            // Wait for the X connection, the session socket and the frame pipe.
            // SAFETY: fds points at `nfds` valid descriptors.
            let ready = unsafe { poll(fds.as_mut_ptr(), nfds, wait_ms) };
            if ready < 0 {
                return Err(CliError::Io(std::io::Error::last_os_error()));
            }
            // A hung-up socket with nothing left to read ends the viewer; one
            // with records still buffered is drained first, so the last frames
            // the peer sent before closing are blitted (task dp2 step 5).
            if (fds[0].revents & (POLLERR | POLLHUP) != 0 && fds[0].revents & POLLIN == 0)
                || (fds[1].fd >= 0
                    && fds[1].revents & (POLLERR | POLLHUP) != 0
                    && fds[1].revents & POLLIN == 0)
                || (fds[2].fd >= 0
                    && fds[2].revents & (POLLERR | POLLHUP) != 0
                    && fds[2].revents & POLLIN == 0)
            {
                break;
            }

            if fds[0].revents & POLLIN != 0 {
                // A readable X fd means at least one event is in the socket,
                // so this XNextEvent will not block.
                let mut event = XEventUnion { kind: 0 };
                // SAFETY: the fd is readable, so an event is available.
                unsafe { XNextEvent(self.display, &mut event) };
                if !self.handle_event(&mut event, control, &mut pending_input)? {
                    break;
                }
                while !self.closed && unsafe { XPending(self.display) } > 0 {
                    let mut event = XEventUnion { kind: 0 };
                    // SAFETY: an event is pending.
                    unsafe { XNextEvent(self.display, &mut event) };
                    if !self.handle_event(&mut event, control, &mut pending_input)? {
                        break;
                    }
                }
                flush_input(session, sides.as_deref_mut(), &mut pending_input)?;
            }

            if self.closed {
                break;
            }

            // Task dp4: frames and clipboard text the host sent on their own
            // streams arrive through the reader thread's pipe. The loop blits
            // them here and never waits on a single stream, so a frame the host
            // cancelled costs nothing but the stream it rode.
            if fds[2].fd >= 0 && fds[2].revents & POLLIN != 0 {
                let mut pipe = [0u8; 64];
                // SAFETY: the pipe is non-blocking and readable, so this read
                // returns what is buffered.
                let read = unsafe { libc::read(fds[2].fd, pipe.as_mut_ptr().cast(), pipe.len()) };
                if read > 0 {
                    if let Some(sides) = sides.as_deref_mut() {
                        while let Ok(item) = sides.feed.rx.try_recv() {
                            match item {
                                FrameFeedItem::Text(text) => {
                                    if let Some(worker) = worker.as_ref() {
                                        worker.set_remote(text);
                                    }
                                }
                                FrameFeedItem::Frame(frame) => {
                                    frames += 1;
                                    self.show_frame(&mut decoder, frame, save)?;
                                }
                                // The host ended the session: the viewer is over
                                // too, and its caller prints the closing line.
                                FrameFeedItem::End => return Ok(frames),
                            }
                        }
                    }
                }
            }

            if fds[1].revents & POLLIN != 0 {
                match session.recv(&mut message) {
                    Ok(()) => {
                        // Issue #20: the host copied text. It goes on this
                        // computer's clipboard through the worker, so a paste
                        // here uses it before the next poll. A copy over the
                        // single-message bound arrives as several chunks (task
                        // rk3b step 6); the reassembler collects them.
                        if message_kind(&message).map_err(session_error)? == KIND_CLIPBOARD {
                            if let Some(worker) = worker.as_ref() {
                                let payload = clipboard_payload(&message).map_err(session_error)?;
                                if let Some(text) = clipboard_reassembler.push(payload) {
                                    worker.set_remote(text);
                                }
                            }
                            continue;
                        }
                        if message_kind(&message).map_err(session_error)? == KIND_WARNING {
                            // qr4b step 5: the host's red warning for a refused
                            // attempt prints one line; over-bound or malformed
                            // JSON is ignored, never fatal. The line goes to fd 1
                            // directly, the way println! does in production, so a
                            // test can capture it through a pipe even while the
                            // test harness holds Rust's own stdout.
                            if message.len() <= 1 + WARNING_MAX_BYTES {
                                if let Ok(warning) =
                                    serde_json::from_slice::<Warning>(&message[1..])
                                {
                                    let line = format!(
                                        "{} tried from {} - {}\n",
                                        warning.who, warning.address, warning.reason
                                    );
                                    // SAFETY: fd 1 is the process's stdout, open
                                    // for the whole run; the line is ASCII.
                                    unsafe {
                                        libc::write(1, line.as_ptr().cast(), line.len());
                                    }
                                }
                            }
                            continue;
                        }
                        if message_kind(&message).map_err(session_error)? != KIND_FRAME {
                            continue;
                        }
                        if let Some(frame) = assembler.feed(&message).map_err(session_error)? {
                            frames += 1;
                            self.show_frame(&mut decoder, frame, save)?;
                        }
                    }
                    Err(TransportError::Closed) => break,
                    Err(TransportError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(frames)
    }

    /// Decode and blit one whole frame: the host may switch codec when a
    /// session starts (H.264 on NVENC hosts), so each frame's codec is followed,
    /// and a frame whose reference was dropped from the daemon's queue is
    /// skipped, never fatal (issue #17).
    fn show_frame(
        &mut self,
        decoder: &mut Option<(u8, VideoDecoder)>,
        frame: Frame,
        save: Option<&Path>,
    ) -> Result<(), CliError> {
        if decoder.as_ref().map(|(codec, _)| *codec) != Some(frame.codec) {
            let Some(codec) = stream_codec(frame.codec) else {
                return Err(CliError::Protocol(format!(
                    "unknown frame codec {}",
                    frame.codec
                )));
            };
            *decoder = Some((frame.codec, VideoDecoder::new(codec)?));
        }
        if let Ok(decoded) = decoder
            .as_mut()
            .expect("decoder set above")
            .1
            .decode(&frame.bytes)
        {
            if let Some(screen) = decoded.last() {
                self.blit(screen)?;
                if let Some(path) = save {
                    save_frame(path, screen)?;
                }
            }
        }
        Ok(())
    }

    /// Handle one X event, sending input when granted. Returns false when the
    /// viewer should close.
    fn handle_event(
        &mut self,
        event: &mut XEventUnion,
        control: bool,
        pending_input: &mut Vec<InputEvent>,
    ) -> Result<bool, CliError> {
        let mut keysym = 0u32;
        let mut text = String::new();
        // SAFETY: `kind` always holds the initialized event type.
        let kind = unsafe { event.kind };
        if kind == KEY_PRESS || kind == KEY_RELEASE {
            let mut buffer = [0u8; LOOKUP_BUFFER];
            let mut lookup_keysym: u64 = 0;
            // SAFETY: the event is a key event, so xkey is the active member.
            let count = unsafe {
                XLookupString(
                    &mut event.xkey,
                    buffer.as_mut_ptr() as *mut raw::c_char,
                    LOOKUP_BUFFER as raw::c_int,
                    &mut lookup_keysym,
                    ptr::null_mut(),
                )
            };
            if count > 0 {
                text = String::from_utf8_lossy(&buffer[..usize::try_from(count).unwrap_or(0)])
                    .into_owned();
            }
            keysym = u32::try_from(lookup_keysym).unwrap_or(0);
        }

        match self.router.route(event, keysym, &text) {
            Some(ViewerAction::Close) => {
                self.closed = true;
                Ok(false)
            }
            Some(ViewerAction::Input(input)) => {
                if control {
                    pending_input.push(input);
                }
                Ok(true)
            }
            None => Ok(true),
        }
    }

    /// Blit one decoded frame: size the window and image to it, copy the BGRA
    /// bytes into the viewer-owned buffer and put the image.
    fn blit(&mut self, screen: &DecodedFrame) -> Result<(), CliError> {
        let bgra = screen.to_bgra();
        self.put_bgra(&bgra, screen.width, screen.height)
    }

    /// Size the window and image to `width` x `height`, copy `bgra` into the
    /// viewer-owned buffer and put the image. The window is mapped on the
    /// first blit so it appears with content already drawn.
    fn put_bgra(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<(), CliError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let bytes = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4;
        if bgra.len() != bytes {
            return Err(CliError::Protocol(format!(
                "frame is {} bytes, expected {bytes} for {width}x{height}",
                bgra.len()
            )));
        }
        if self.image.is_null() || width != self.width || height != self.height {
            self.recreate_image(width, height)?;
        }
        if !self.mapped {
            // Map before putting pixels: an unmapped window discards the
            // blit, so the first frame must land on a mapped window.
            // SAFETY: window is valid on this display.
            unsafe { XMapWindow(self.display, self.window) };
            self.mapped = true;
        }
        // The XImage's data pointer is the viewer's own buffer, so filling the
        // buffer in place is what the blit reads; no second copy is needed.
        self.buffer.copy_from_slice(bgra);
        // SAFETY: display, window, gc and image are all valid.
        unsafe {
            XPutImage(
                self.display,
                self.window,
                self.gc,
                self.image,
                0,
                0,
                0,
                0,
                width,
                height,
            )
        };
        // SAFETY: display is valid.
        unsafe { XFlush(self.display) };
        Ok(())
    }

    /// Recreate the XImage for a new frame size and resize the window. The old
    /// XImage struct is intentionally leaked: `XDestroyImage` would free the
    /// pixel buffer the viewer owns.
    fn recreate_image(&mut self, width: u32, height: u32) -> Result<(), CliError> {
        let bytes = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4;
        self.buffer.resize(bytes, 0);
        // SAFETY: display and visual are valid; the buffer outlives the image.
        let image = unsafe {
            XCreateImage(
                self.display,
                self.visual,
                24,
                ZPIXMAP,
                0,
                self.buffer.as_mut_ptr() as *mut raw::c_char,
                width,
                height,
                32,
                i32::try_from(width).unwrap_or(0) * 4,
            )
        };
        if image.is_null() {
            return Err(CliError::Argument(
                "the X server refused an image of this size".into(),
            ));
        }
        // SAFETY: image is non-null.
        let layout = unsafe { &*image };
        if layout.data.is_null() || layout.bits_per_pixel != 32 {
            return Err(CliError::Argument(
                "the X server returned an unexpected image layout".into(),
            ));
        }
        self.image = image;
        self.width = width;
        self.height = height;
        // SAFETY: window is valid on this display.
        unsafe { XResizeWindow(self.display, self.window, width, height) };
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // The XImage struct is never destroyed: XDestroyImage would free the
        // pixel buffer the viewer owns. It is leaked on close, which is bounded
        // and the process exits shortly after.
        // SAFETY: gc and display are valid Xlib resources.
        unsafe {
            if !self.gc.is_null() {
                XFree(self.gc);
            }
            if !self.display.is_null() {
                XCloseDisplay(self.display);
            }
        }
    }
}

/// Encode one decoded frame as PPM (P6) bytes: the header, then RGB pixels in
/// row order with each pixel's alpha byte dropped.
fn frame_to_ppm(screen: &DecodedFrame) -> Vec<u8> {
    let bgra = screen.to_bgra();
    let mut out = Vec::with_capacity(screen.width as usize * screen.height as usize * 3 + 16);
    out.extend_from_slice(format!("P6\n{} {}\n255\n", screen.width, screen.height).as_bytes());
    let (pixels, _) = bgra.as_chunks::<4>();
    for pixel in pixels {
        out.extend_from_slice(&pixel[..3]);
    }
    out
}

/// Save one decoded frame to `path` as a PPM image. The bytes go to a
/// temporary file first and are renamed into place, so `path` always holds a
/// complete frame even when the viewer is killed mid-write.
fn save_frame(path: &Path, screen: &DecodedFrame) -> Result<(), CliError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, frame_to_ppm(screen))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_session::Decoder;
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
    use rhydesk_daemon::desktop::{
        DesktopFrameSource, DesktopInputSink, VIDEO_BITRATE_KBPS, VIDEO_INTERVAL,
    };
    use rhydesk_daemon::hub::DaemonHub;
    use rhydesk_daemon::protocol::{
        hex_encode, read_bounded, write_bounded, ConsentResult, Frame, Hello, HelloAck,
        SessionRequest, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS,
        KIND_OBSERVED, KIND_REQUEST,
    };
    use rhydesk_daemon::ui::HostUi;
    use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags};
    use rhydesk_identity::{Identity, VerifyingKey};
    use rhydesk_session::VideoCodec;
    // KEY_PRESS is deliberately not imported: `super::*` already brings the
    // viewer's private constant of the same value, and the names would clash.
    use rhydesk_session::xvfb::{
        fill_rect, lookup_string, next_event, pending, x_access, RawEvent, TestConn, TestWindow,
        Xvfb,
    };
    use rhydesk_transport::{connect, SessionConfig, StaticKeys};

    /// AllPlanes (Xlib.h): every plane of the drawable.
    const ALL_PLANES: raw::c_ulong = !0;

    fn router(wm_delete: u64, window: u64) -> InputRouter {
        InputRouter {
            wm_delete,
            window,
            pointer: None,
        }
    }

    fn key_event(kind: raw::c_int, keycode: raw::c_uint) -> XKeyEvent {
        XKeyEvent {
            kind,
            serial: 0,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0,
            root: 0,
            subwindow: 0,
            time: 0,
            x: 0,
            y: 0,
            x_root: 0,
            y_root: 0,
            state: 0,
            keycode,
            same_screen: 1,
        }
    }

    fn button_event(kind: raw::c_int, button: raw::c_uint) -> XButtonEvent {
        XButtonEvent {
            kind,
            serial: 0,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0,
            root: 0,
            subwindow: 0,
            time: 0,
            x: 0,
            y: 0,
            x_root: 0,
            y_root: 0,
            state: 0,
            button,
            same_screen: 1,
        }
    }

    fn motion_event(x_root: raw::c_int, y_root: raw::c_int) -> XMotionEvent {
        XMotionEvent {
            kind: MOTION_NOTIFY,
            serial: 0,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0,
            root: 0,
            subwindow: 0,
            time: 0,
            x: 0,
            y: 0,
            x_root,
            y_root,
            state: 0,
            is_hint: 0,
            same_screen: 1,
        }
    }

    fn client_message(
        message_type: u64,
        format: raw::c_int,
        data0: raw::c_long,
    ) -> XClientMessageEvent {
        XClientMessageEvent {
            kind: CLIENT_MESSAGE,
            serial: 0,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0,
            message_type,
            format,
            data: XClientData {
                l: [data0, 0, 0, 0, 0],
            },
        }
    }

    #[test]
    fn a_key_press_with_text_becomes_text_input() {
        let mut router = router(0, 0);
        let event = XEventUnion {
            xkey: key_event(KEY_PRESS, 38),
        };
        assert_eq!(
            router.route(&event, 0, "Hi"),
            Some(ViewerAction::Input(InputEvent::Text { text: "Hi".into() }))
        );
    }

    #[test]
    fn a_key_press_without_text_sends_the_keysym() {
        let mut router = router(0, 0);
        let event = XEventUnion {
            xkey: key_event(KEY_PRESS, 67),
        };
        assert_eq!(
            router.route(&event, 0xff52, ""),
            Some(ViewerAction::Input(InputEvent::Key {
                keysym: 0xff52,
                down: true,
            }))
        );
    }

    #[test]
    fn a_key_release_ends_the_keysym() {
        let mut router = router(0, 0);
        let event = XEventUnion {
            xkey: key_event(KEY_RELEASE, 67),
        };
        assert_eq!(
            router.route(&event, 0xff52, ""),
            Some(ViewerAction::Input(InputEvent::Key {
                keysym: 0xff52,
                down: false,
            }))
        );
    }

    #[test]
    fn the_first_three_x_buttons_map_to_left_middle_right() {
        let mut router = router(0, 0);
        for (button, expected) in [
            (1u32, MouseButton::Left),
            (2, MouseButton::Middle),
            (3, MouseButton::Right),
        ] {
            let press = XEventUnion {
                xbutton: button_event(BUTTON_PRESS, button),
            };
            assert_eq!(
                router.route(&press, 0, ""),
                Some(ViewerAction::Input(InputEvent::Button {
                    button: expected,
                    down: true,
                }))
            );
            let release = XEventUnion {
                xbutton: button_event(BUTTON_RELEASE, button),
            };
            assert_eq!(
                router.route(&release, 0, ""),
                Some(ViewerAction::Input(InputEvent::Button {
                    button: expected,
                    down: false,
                }))
            );
        }
    }

    #[test]
    fn the_wheel_buttons_scroll_by_minus_and_plus_one() {
        let mut router = router(0, 0);
        let up = XEventUnion {
            xbutton: button_event(BUTTON_PRESS, 4),
        };
        assert_eq!(
            router.route(&up, 0, ""),
            Some(ViewerAction::Input(InputEvent::Scroll { delta: -1 }))
        );
        let down = XEventUnion {
            xbutton: button_event(BUTTON_PRESS, 5),
        };
        assert_eq!(
            router.route(&down, 0, ""),
            Some(ViewerAction::Input(InputEvent::Scroll { delta: 1 }))
        );
        // A wheel release is not a scroll.
        let release = XEventUnion {
            xbutton: button_event(BUTTON_RELEASE, 4),
        };
        assert_eq!(router.route(&release, 0, ""), None);
    }

    #[test]
    fn motion_events_send_a_pointer_move_only_when_the_position_changes() {
        let mut router = router(0, 0);
        let first = XEventUnion {
            xmotion: motion_event(10, 20),
        };
        assert_eq!(
            router.route(&first, 0, ""),
            Some(ViewerAction::Input(InputEvent::PointerMove {
                x: 10,
                y: 20
            }))
        );
        // The same position again is not a move.
        let again = XEventUnion {
            xmotion: motion_event(10, 20),
        };
        assert_eq!(router.route(&again, 0, ""), None);
        // A new position is a move.
        let moved = XEventUnion {
            xmotion: motion_event(30, 40),
        };
        assert_eq!(
            router.route(&moved, 0, ""),
            Some(ViewerAction::Input(InputEvent::PointerMove {
                x: 30,
                y: 40
            }))
        );
    }

    #[test]
    fn the_window_delete_client_message_closes_the_viewer() {
        let mut router = router(0xdead_beef, 42);
        let event = XEventUnion {
            xclient: client_message(0xdead_beef, 32, 42),
        };
        assert_eq!(router.route(&event, 0, ""), Some(ViewerAction::Close));
        // A different window, atom or format does not close it.
        let other_window = XEventUnion {
            xclient: client_message(0xdead_beef, 32, 99),
        };
        assert_eq!(router.route(&other_window, 0, ""), None);
        let other_atom = XEventUnion {
            xclient: client_message(0x1234, 32, 42),
        };
        assert_eq!(router.route(&other_atom, 0, ""), None);
    }

    #[test]
    fn other_events_are_ignored() {
        let mut router = router(0, 0);
        // An expose event (type 12) carries no input.
        let event = XEventUnion { kind: 12 };
        assert_eq!(router.route(&event, 0, ""), None);
    }

    #[test]
    fn opening_a_window_on_an_unreachable_display_fails() {
        let _access = x_access();
        // Port 1 on localhost refuses connections, so XOpenDisplay returns null.
        assert!(Window::open(Some("127.0.0.1:1")).is_err());
    }

    #[test]
    fn the_viewer_blits_a_frame_and_reads_it_back_under_xvfb() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut window = Window::open(Some(&xvfb.display)).expect("the viewer opens on Xvfb");
        // A 64x64 red frame; BGRA order puts R at byte +2.
        let mut bgra = vec![0u8; 64 * 64 * 4];
        for pixel in bgra.chunks_mut(4) {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 255;
            pixel[3] = 255;
        }
        window.put_bgra(&bgra, 64, 64).expect("the blit lands");

        // Read the window back through the X server.
        let image = unsafe {
            XGetImage(
                window.display,
                window.window,
                0,
                0,
                64,
                64,
                ALL_PLANES,
                ZPIXMAP,
            )
        };
        assert!(!image.is_null(), "XGetImage returned nothing");
        let img = unsafe { &*image };
        let offset = isize::try_from(10 * img.bytes_per_line + 10 * 4).expect("offset fits");
        let red = unsafe { *(img.data.offset(offset).add(2) as *const u8) };
        assert!(red > 128, "the red channel did not survive: {red}");
        // The image XGetImage returned is Xlib-owned, so destroying it is safe.
        unsafe { XDestroyImage(image) };
    }

    #[test]
    fn the_window_matches_the_frame_size() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut window = Window::open(Some(&xvfb.display)).expect("the viewer opens on Xvfb");
        window
            .put_bgra(&vec![0u8; 80 * 60 * 4], 80, 60)
            .expect("the blit lands");
        let mut attrs = XWindowAttributes {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        // SAFETY: the window is valid on this display.
        unsafe { XGetWindowAttributes(window.display, window.window, &mut attrs) };
        assert_eq!((attrs.width, attrs.height), (80, 60));
    }

    #[test]
    fn the_image_is_recreated_when_the_frame_size_changes() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut window = Window::open(Some(&xvfb.display)).expect("the viewer opens on Xvfb");
        window
            .put_bgra(&vec![0u8; 80 * 60 * 4], 80, 60)
            .expect("the first blit lands");
        window
            .put_bgra(&vec![0u8; 40 * 30 * 4], 40, 30)
            .expect("the second blit lands");
        let mut attrs = XWindowAttributes {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        // SAFETY: the window is valid on this display.
        unsafe { XGetWindowAttributes(window.display, window.window, &mut attrs) };
        assert_eq!((attrs.width, attrs.height), (40, 30));
    }

    /// The viewer window selects pointer motion: a warp under Xvfb delivers a
    /// MotionNotify, so a real pointer move reaches the router and is forwarded.
    /// Without the PointerMotion mask bit the session would never learn the
    /// pointer moved and control would be impossible.
    #[test]
    fn the_viewer_window_receives_pointer_motion_under_xvfb() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut window = Window::open(Some(&xvfb.display)).expect("the viewer opens on Xvfb");
        // Map and size the window so the pointer has somewhere to land inside it.
        window
            .put_bgra(&vec![0u8; 64 * 64 * 4], 64, 64)
            .expect("the blit lands");
        unsafe { XSync(window.display, 0) };
        // A warp whose destination is the root window moves the pointer to
        // absolute root coordinates; (32,32) and (48,48) sit inside the window.
        // SAFETY: the display is valid and its root window exists on it.
        let root = unsafe { XDefaultRootWindow(window.display) };
        unsafe { XWarpPointer(window.display, 0, root, 0, 0, 0, 0, 32, 32) };
        unsafe { XWarpPointer(window.display, 0, root, 0, 0, 0, 0, 48, 48) };
        unsafe { XSync(window.display, 0) };
        let mut motion = 0u32;
        while unsafe { XPending(window.display) } > 0 {
            let mut event = XEventUnion { kind: 0 };
            // SAFETY: an event is pending, so XNextEvent will not block.
            unsafe { XNextEvent(window.display, &mut event) };
            if unsafe { event.kind } == MOTION_NOTIFY {
                motion += 1;
            }
        }
        assert!(
            motion >= 1,
            "the window selected pointer motion but no MotionNotify arrived"
        );
    }

    /// The viewer titles its window "rhYdesk": the two-VM gate finds the viewer
    /// by that title, and a window without one stays unnamed in every window
    /// list and list of window managers.
    #[test]
    fn the_viewer_window_has_a_title() {
        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let window = Window::open(Some(&xvfb.display)).expect("the viewer opens on Xvfb");
        let mut name: *mut raw::c_char = ptr::null_mut();
        // SAFETY: the window is valid on this display.
        unsafe { XFetchName(window.display, window.window, &mut name) };
        let title = if name.is_null() {
            String::new()
        } else {
            let text = unsafe { std::ffi::CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: XFetchName allocated the string; XFree releases it.
            unsafe { XFree(name as *mut raw::c_void) };
            text
        };
        assert_eq!(title, "rhYdesk");
    }

    #[test]
    fn the_saved_frame_is_a_ppm_with_rgb_pixels() {
        // One BT.601 black pixel (Y=16, U=V=128): the PPM carries the header
        // and three zero bytes, with no alpha channel.
        let screen = DecodedFrame {
            width: 1,
            height: 1,
            i444: false,
            yuv: vec![16, 128, 128],
        };
        let ppm = frame_to_ppm(&screen);
        assert_eq!(&ppm[..11], b"P6\n1 1\n255\n");
        assert_eq!(&ppm[11..], &[0u8; 3]);
    }

    #[test]
    fn saving_a_frame_leaves_a_complete_ppm_and_no_temporary_file() {
        let dir = std::env::temp_dir().join(format!("rhydesk-ppm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the temp dir is created");
        let path = dir.join("frame.ppm");
        let screen = DecodedFrame {
            width: 1,
            height: 1,
            i444: false,
            yuv: vec![16, 128, 128],
        };
        save_frame(&path, &screen).expect("the frame is saved");
        let bytes = std::fs::read(&path).expect("the saved frame reads back");
        assert_eq!(&bytes[..11], b"P6\n1 1\n255\n");
        assert_eq!(&bytes[11..], &[0u8; 3]);
        assert!(
            !path.with_extension("tmp").exists(),
            "the temporary file was renamed into place"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fixed host UI answering every consent with one decision. The daemon's
    /// `FixedHostUi` is `cfg(test)` inside its own crate, so the end-to-end
    /// tests carry their own.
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

    static E2E_COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A throwaway directory for one end-to-end test (tiny files only).
    fn e2e_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-e2e-{name}-{}-{}",
            std::process::id(),
            E2E_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("the temp dir is created");
        dir
    }

    /// Remove a throwaway directory.
    fn e2e_cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// View and control together: the scope most end-to-end tests need.
    fn view_and_control() -> ScopeFlags {
        ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
    }

    /// One end-to-end fixture: a real daemon hub over a private host Xvfb, a
    /// real viewer window over a private viewer Xvfb, a granted controller and
    /// a fixed consent decision. The capture thread is not started until
    /// [`Fixture::start_capture`], so a test draws its pattern before the
    /// first grab. Struct fields drop in declaration order, so the two Xvfb
    /// servers are declared last: the viewer window and the host connection
    /// close their displays while the servers still answer.
    struct Fixture {
        dir: PathBuf,
        controller: Identity,
        host_key: [u8; 32],
        /// The host's static Noise key the handshake pins (task rd20).
        host_static: [u8; 32],
        host_conn: TestConn,
        host_window: TestWindow,
        window: Window,
        source: Arc<DesktopFrameSource>,
        capture: Option<JoinHandle<()>>,
        hub_thread: Option<JoinHandle<()>>,
        hub: DaemonHub,
        addr: SocketAddr,
        host_xvfb: Xvfb,
        /// Held only for the viewer window's connection lifetime; nothing
        /// reads it after construction (the `_` prefix follows `Xvfb::_access`).
        _viewer_xvfb: Xvfb,
    }

    impl Fixture {
        /// Start the two private displays, the granted controller, the hub and
        /// the viewer window. `None` when Xvfb is unavailable (the test skips).
        /// The caller holds [`x_access`] for the whole test and both servers
        /// start unlocked, so only this test is ever inside Xlib.
        fn new(name: &str, grant: ScopeFlags, decision: ConsentDecision) -> Option<Fixture> {
            let host_xvfb = Xvfb::start_unlocked()?;
            let viewer_xvfb = Xvfb::start_unlocked()?;
            let dir = e2e_dir(name);

            let host = Identity::generate();
            // Identity is not Clone: the pin is captured before the hub takes
            // the identity, and rebuilt from the bytes in `establish`.
            let host_key = *host.public_key().as_bytes();
            let static_keys = StaticKeys::generate();
            let host_static = *static_keys.public();
            let controller = Identity::generate();

            GrantStore::open(&dir)
                .expect("the grant store opens")
                .issue(
                    *host.device_id(),
                    *controller.device_id(),
                    "E2E controller",
                    grant,
                    None,
                )
                .expect("the grant is issued");

            let host_conn = TestConn::open(&host_xvfb.display).expect("the host display answers");
            let host_window = TestWindow::new(&host_conn);
            let window = Window::open(Some(&viewer_xvfb.display)).expect("the viewer opens");

            let source = Arc::new(DesktopFrameSource::new());
            let sink = Arc::new(
                DesktopInputSink::open(Some(&host_xvfb.display)).expect("the input sink opens"),
            );
            let ui = Arc::new(FixedDecisionUi { decision });

            let hub = DaemonHub::new(host, static_keys, dir.clone());
            let listener = DaemonHub::bind(0).expect("the hub binds");
            let addr = listener.local_addr().expect("the address is known");

            let thread_source = Arc::clone(&source);
            let thread_hub = hub.clone();
            let hub_thread = std::thread::spawn(move || {
                let _ = thread_hub.run(listener, ui, thread_source, sink);
            });

            Some(Fixture {
                dir,
                controller,
                host_key,
                host_static,
                host_conn,
                host_window,
                window,
                source,
                capture: None,
                hub_thread: Some(hub_thread),
                hub,
                addr,
                host_xvfb,
                _viewer_xvfb: viewer_xvfb,
            })
        }

        /// Start the capture thread on the host display. Call this after
        /// drawing the test's pattern, so the first grab carries it.
        fn start_capture(&mut self) {
            self.capture = Some(
                self.source
                    .start(
                        Some(&self.host_xvfb.display),
                        VideoCodec::Vp8,
                        VIDEO_INTERVAL,
                        VIDEO_BITRATE_KBPS,
                    )
                    .expect("the capture thread starts"),
            );
        }

        /// End every thread and remove the directory: wait for the active
        /// session to clear (the test closes the session first), stop the hub,
        /// stop the capture, join both threads, clean up.
        fn shutdown(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.hub.active_device().is_some() {
                assert!(
                    Instant::now() < deadline,
                    "the active session did not end within 5 s"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            self.hub.stop();
            self.source.stop();
            if let Some(capture) = self.capture.take() {
                capture.join().expect("the capture thread ends");
            }
            if let Some(hub_thread) = self.hub_thread.take() {
                hub_thread.join().expect("the hub thread ends");
            }
            e2e_cleanup(&self.dir);
        }
    }

    /// Connect, hello, handshake and request consent; returns the live
    /// session. Panics with the host's refusal reason when the hello or the
    /// consent does not approve.
    fn establish(fixture: &Fixture, scope: &[&str]) -> Session<Link> {
        let mut stream =
            Link::tcp(std::net::TcpStream::connect(fixture.addr).expect("the daemon listens"));
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("the read timeout sets");

        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(fixture.controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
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

        let pinned = VerifyingKey::from_bytes(&fixture.host_key).expect("the host key is valid");
        let mut session = connect(
            &fixture.controller,
            &StaticKeys::generate(),
            &SessionConfig::new(pinned).with_remote_static_key(&fixture.host_static),
            stream,
        )
        .expect("the handshake succeeds");

        let names: Vec<String> = scope.iter().map(|name| (*name).to_string()).collect();
        let mut request = vec![KIND_REQUEST];
        request.extend_from_slice(
            &serde_json::to_vec(&SessionRequest::new(&names)).expect("the request serializes"),
        );
        session.send(&request).expect("the request is sent");

        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match session.recv(&mut buffer) {
                Ok(()) => {
                    // The host may offer endpoint hints and its observed
                    // address right after the handshake (design 04, dp2 step
                    // 5); they are not the consent result.
                    let kind = message_kind(&buffer).expect("the kind byte");
                    if kind == KIND_ENDPOINTS || kind == KIND_OBSERVED {
                        continue;
                    }
                    break;
                }
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    assert!(
                        Instant::now() < deadline,
                        "no consent decision arrived within 10 s"
                    );
                }
                Err(error) => panic!("the consent recv failed: {error}"),
            }
        }
        assert_eq!(message_kind(&buffer).expect("the kind byte"), KIND_CONSENT);
        let result: ConsentResult =
            serde_json::from_slice(&buffer[1..]).expect("the consent parses");
        assert!(
            result.is_approved(),
            "consent was denied: {:?}",
            result.reason
        );
        session
    }

    /// Receive frames until the first complete one decodes; returns it. The
    /// wait is bounded by an `Instant` deadline, never a fixed sleep.
    fn first_decoded_frame(session: &mut Session<Link>) -> DecodedFrame {
        let mut assembler = FrameAssembler::new();
        let mut decoder: Option<Decoder> = None;
        let mut message = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match session.recv(&mut message) {
                Ok(()) => {}
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    assert!(
                        Instant::now() < deadline,
                        "no frame arrived within the 10 s deadline"
                    );
                    continue;
                }
                Err(error) => panic!("the frame recv failed: {error}"),
            }
            if message_kind(&message).expect("the kind byte") != KIND_FRAME {
                continue;
            }
            let Some(frame) = assembler.feed(&message).expect("the frame assembles") else {
                continue;
            };
            if decoder.is_none() {
                decoder = Some(match frame.codec {
                    CODEC_VP8 => Decoder::vp8().expect("the vp8 decoder opens"),
                    CODEC_VP9 => Decoder::vp9().expect("the vp9 decoder opens"),
                    other => panic!("unknown frame codec {other}"),
                });
            }
            let mut decoded = match decoder
                .as_mut()
                .expect("the decoder is set above")
                .decode(&frame.bytes)
            {
                Ok(decoded) => decoded,
                // The frame's reference keyframe was dropped from the queue, so
                // this inter frame cannot be decoded. Skip it and wait for the
                // next keyframe instead of failing the session; the deadline
                // above bounds the wait.
                Err(_) => continue,
            };
            decoded.extend(
                decoder
                    .as_mut()
                    .expect("the decoder is set above")
                    .flush()
                    .expect("flush"),
            );
            if let Some(screen) = decoded.last() {
                return screen.clone();
            }
        }
    }

    /// Wait for the next X event on `conn`, bounded by a 10 s deadline.
    fn wait_for_event(conn: &TestConn) -> RawEvent {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pending(conn) {
            assert!(
                Instant::now() < deadline,
                "no X event arrived within the 10 s deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        next_event(conn)
    }

    /// A colored window on the host appears in the viewer: the whole chain —
    /// capture, encode, stream, reassemble, decode, blit — under Xvfb. The
    /// pattern is drawn before the first grab, and the probe pixel (20, 20)
    /// sits outside the test window at (40, 40), so the readback shows the
    /// root pixels either way the server composites.
    #[test]
    fn a_colored_window_on_the_host_appears_in_the_viewer_under_xvfb() {
        let _access = x_access();
        let Some(mut fixture) = Fixture::new(
            "e2e-view",
            ScopeFlags::VIEW,
            ConsentDecision::approved(ScopeFlags::VIEW),
        ) else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        fill_rect(&fixture.host_conn, 20, 20, 60, 60, 0xFF0000);
        fixture.start_capture();

        let mut session = establish(&fixture, &["view"]);
        let screen = first_decoded_frame(&mut session);
        assert_eq!((screen.width, screen.height), (1024, 768));

        // The decoded pixel (20, 20) is red: BGRA order, R is byte +2.
        let bgra = screen.to_bgra();
        let i = (20 * usize::try_from(screen.width).expect("width fits") + 20) * 4;
        assert!(
            bgra[i + 2] > 128,
            "the red channel did not survive: {:?}",
            &bgra[i..i + 4]
        );
        assert!(bgra[i + 1] < 128);
        assert!(bgra[i] < 128);

        // The same pixel through the viewer window: blit, then read it back.
        fixture.window.blit(&screen).expect("the blit lands");
        // A one-pixel XGetImage at (20, 20): the request is already positioned
        // there, so the returned image's only pixel sits at offset 0. BGRA order
        // puts the red channel at byte +2.
        let image = unsafe {
            XGetImage(
                fixture.window.display,
                fixture.window.window,
                20,
                20,
                1,
                1,
                ALL_PLANES,
                ZPIXMAP,
            )
        };
        assert!(!image.is_null(), "XGetImage returned nothing");
        let img = unsafe { &*image };
        let red = unsafe { *(img.data.add(2) as *const u8) };
        assert!(red > 128, "the red channel did not survive the blit: {red}");
        // The image XGetImage returned is Xlib-owned, so destroying it is safe.
        unsafe { XDestroyImage(image) };

        let _ = session.close();
        fixture.shutdown();
    }

    /// A typed key on the viewer reaches the host desktop: the text is
    /// injected into the focused window through XTEST under Xvfb.
    #[test]
    fn a_typed_key_on_the_viewer_reaches_the_host_desktop_under_xvfb() {
        let _access = x_access();
        let Some(mut fixture) = Fixture::new(
            "e2e-control",
            view_and_control(),
            ConsentDecision::approved(view_and_control()),
        ) else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        fixture.start_capture();

        let mut session = establish(&fixture, &["view", "control"]);
        // One frame first, so the session is streaming before input lands.
        let _screen = first_decoded_frame(&mut session);

        let mut encoded = vec![KIND_INPUT];
        encoded.extend_from_slice(
            &serde_json::to_vec(&InputEvent::Text { text: "Hi".into() })
                .expect("the event serializes"),
        );
        session.send(&encoded).expect("the input is sent");

        // 'H' is Shift + 'h': Shift press, 'h' press, 'h' release, Shift
        // release, 'i' press, 'i' release - six events, two text presses.
        let mut typed = String::new();
        for _ in 0..6 {
            let ev = wait_for_event(&fixture.host_conn);
            if ev.event_type() == KEY_PRESS {
                assert_eq!(
                    ev.key().window,
                    fixture.host_window.window,
                    "the key went to the test window"
                );
                let (text, _keysym) = lookup_string(&ev);
                typed.push_str(&text);
            }
        }
        assert_eq!(typed, "Hi");

        let _ = session.close();
        fixture.shutdown();
    }

    /// View only blocks typed keys: the host decides view only while the grant
    /// and the request carry control, so the session rights are view and the
    /// input must be dropped.
    #[test]
    fn view_only_blocks_typed_keys_from_reaching_the_host_desktop_under_xvfb() {
        let _access = x_access();
        let Some(mut fixture) = Fixture::new(
            "e2e-view-only",
            view_and_control(),
            ConsentDecision::approved(ScopeFlags::VIEW),
        ) else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        fixture.start_capture();

        let mut session = establish(&fixture, &["view", "control"]);
        let _screen = first_decoded_frame(&mut session);

        let mut encoded = vec![KIND_INPUT];
        encoded.extend_from_slice(
            &serde_json::to_vec(&InputEvent::Text { text: "Hi".into() })
                .expect("the event serializes"),
        );
        session.send(&encoded).expect("the input is sent");

        // Nothing may arrive: poll for one second and require silence.
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            assert!(
                !pending(&fixture.host_conn),
                "a view-only session injected input into the host desktop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = session.close();
        fixture.shutdown();
    }

    /// Stopping sharing ends the session within 300 ms under backpressure: the
    /// client has stopped draining, so the daemon streams into full socket
    /// buffers, and the hub's stop must still cut the session at once. The
    /// bound is the maximum backpressure - a zero drain rate - which dominates
    /// any positive rate, including the 1 Mbit/s throttle the task names.
    #[test]
    fn stopping_sharing_ends_the_session_within_300ms_under_backpressure() {
        let _access = x_access();
        let Some(mut fixture) = Fixture::new(
            "e2e-backpressure",
            view_and_control(),
            ConsentDecision::approved(view_and_control()),
        ) else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        fixture.start_capture();

        let mut session = establish(&fixture, &["view", "control"]);
        // One complete frame first, so the session is streaming.
        let _screen = first_decoded_frame(&mut session);

        // Eight large frames the client never drains: the daemon's sends fill
        // the socket buffers and block, the worst case for a stop.
        for seq in 0..8u32 {
            fixture.source.push(Frame::with_codec(
                CODEC_VP8,
                1000 + seq,
                u64::from(seq) * 33,
                1024,
                768,
                vec![0x5A; 3 * 1024 * 1024],
            ));
        }

        let started = Instant::now();
        fixture.hub.stop_active();
        let mut message = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.recv(&mut message).is_ok() {
            assert!(Instant::now() < deadline, "the session never ended");
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(300),
            "stopping sharing took {elapsed:?}, over the 300 ms bound"
        );

        let _ = session.close();
        fixture.shutdown();
    }
}
