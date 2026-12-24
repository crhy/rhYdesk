//! Raw X11 / XTEST bindings used by the session.
//!
//! Declarations follow the installed X11 headers (Xlib.h, XTest.h, X.h). The
//! raw `extern "C"` style follows RustDesk's `libs/scrap/src/x11/ffi.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf (AGPL-3.0): no wrapper crate,
//! direct calls into libX11 and libXtst.
//!
//! Only what production code calls is declared here; the bindings the Xvfb
//! tests need live in [`crate::xvfb`]. Event structs are `#[repr(C)]` mirrors
//! of the Xlib.h layouts, and stay within the 192-byte `XEvent` union.

use std::os::raw;

pub type Display = raw::c_void;
pub type Window = u64;
/// Opaque X11 visual (Xlib.h); only ever passed through to the SHM calls.
pub type Visual = raw::c_void;
pub type Atom = u64;
pub type KeySym = u64;
pub type Time = u64;
pub type KeyCode = u8;

// Selection event types (X.h).
pub const SELECTION_REQUEST: i32 = 30;
pub const SELECTION_NOTIFY: i32 = 31;

// ZPixmap image format (Xlib.h), the format MIT-SHM capture uses.
pub const ZPIXMAP: raw::c_int = 2;
// AllPlanes (Xlib.h): every plane of the drawable.
pub const ALL_PLANES: raw::c_ulong = !0;

// MIT-SHM lifecycle (sys/shm.h): a private segment, created and removed.
pub const IPC_PRIVATE: raw::c_int = 0;
pub const IPC_CREAT: raw::c_int = 0o400;
pub const IPC_RMID: raw::c_int = 0;
// Map the segment read-only for the client; the server keeps its own write
// mapping (as RustDesk's capturer does).
pub const SHM_RDONLY: raw::c_int = 0o10000;

// Special values.
pub const CURRENT_TIME: Time = 0;
pub const ANY_PROPERTY_TYPE: Atom = 0;
pub const PROP_MODE_REPLACE: i32 = 0;
/// The predefined atom ATOM: the type of a TARGETS answer.
pub const XA_ATOM: Atom = 4;

// poll(2) constant for the clipboard event pump.
pub const POLLIN: raw::c_short = 1;

// DAMAGE extension level (X11/extensions/XDamage.h): RawDamageEvent reports
// every damaged region of the tracked window.
pub const RAW_DAMAGE_EVENT: raw::c_int = 0;

#[repr(C)]
pub struct SelectionRequestEvent {
    pub event_type: raw::c_int,
    _pad0: raw::c_int,
    pub serial: u64,
    pub send_event: raw::c_int,
    _pad1: raw::c_int,
    pub display: *mut Display,
    pub owner: Window,
    pub requestor: Window,
    pub selection: Atom,
    pub target: Atom,
    pub property: Atom,
    pub time: Time,
}

/// A SelectionNotify, ready to hand to `XSendEvent` when answering a request.
#[repr(C)]
pub struct SelectionEvent {
    event_type: raw::c_int,
    _pad0: raw::c_int,
    serial: u64,
    send_event: raw::c_int,
    _pad1: raw::c_int,
    pub display: *mut Display,
    pub requestor: Window,
    pub selection: Atom,
    pub target: Atom,
    pub property: Atom,
    pub time: Time,
}

impl SelectionEvent {
    pub fn selection_notify(
        display: *mut Display,
        requestor: Window,
        selection: Atom,
        target: Atom,
        property: Atom,
        time: Time,
    ) -> Self {
        Self {
            event_type: SELECTION_NOTIFY,
            _pad0: 0,
            serial: 0,
            send_event: 0,
            _pad1: 0,
            display,
            requestor,
            selection,
            target,
            property,
            time,
        }
    }
}

#[repr(C)]
pub struct PollFd {
    pub fd: raw::c_int,
    pub events: raw::c_short,
    pub revents: raw::c_short,
}

/// `XShmSegmentInfo` (X11/extensions/XShm.h, libxext-dev): the MIT-SHM
/// attachment. `shmseg` is the resource id X assigns in `XShmAttach`; the
/// kernel id, mapping and read-only flag are filled by the client.
#[repr(C)]
pub struct ShmSegmentInfo {
    pub shmseg: raw::c_ulong,
    pub shmid: raw::c_int,
    pub shmaddr: *mut raw::c_char,
    pub read_only: raw::c_int,
}

/// An Xlib error handler (`XErrorHandler`, Xlib.h). The event is passed as an
/// opaque pointer: rhYdesk's handler only counts errors and never reads it.
pub type XErrorHandler =
    Option<unsafe extern "C" fn(dpy: *mut Display, event: *mut raw::c_void) -> raw::c_int>;

/// An Xlib connection-loss handler (`XIOErrorHandler`, Xlib.h). Xlib calls it
/// when the server connection dies; the return value is ignored.
pub type XIOErrorHandler = Option<unsafe extern "C" fn(dpy: *mut Display) -> raw::c_int>;

/// The per-display handler Xlib runs after the connection-loss handler; the
/// default one calls `exit(1)`. `user_data` is passed through untouched.
pub type XIOErrorExitHandler =
    Option<unsafe extern "C" fn(dpy: *mut Display, user_data: *mut raw::c_void)>;

#[link(name = "X11")]
extern "C" {
    pub fn XInitThreads() -> raw::c_int;
    pub fn XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler;
    pub fn XSetIOErrorHandler(handler: XIOErrorHandler) -> XIOErrorHandler;
    pub fn XSetIOErrorExitHandler(
        dpy: *mut Display,
        handler: XIOErrorExitHandler,
        user_data: *mut raw::c_void,
    );
    pub fn XOpenDisplay(name: *const raw::c_char) -> *mut Display;
    pub fn XCloseDisplay(dpy: *mut Display) -> raw::c_int;
    pub fn XDefaultScreen(dpy: *mut Display) -> raw::c_int;
    pub fn XDefaultRootWindow(dpy: *mut Display) -> Window;
    pub fn XConnectionNumber(dpy: *mut Display) -> raw::c_int;
    pub fn XFlush(dpy: *mut Display) -> raw::c_int;
    pub fn XPending(dpy: *mut Display) -> raw::c_int;
    pub fn XNextEvent(dpy: *mut Display, event: *mut raw::c_void);
    pub fn XSync(dpy: *mut Display, discard: raw::c_int);
    pub fn XQueryPointer(
        dpy: *mut Display,
        w: Window,
        root_return: *mut Window,
        child_return: *mut Window,
        root_x_return: *mut raw::c_int,
        root_y_return: *mut raw::c_int,
        win_x_return: *mut raw::c_int,
        win_y_return: *mut raw::c_int,
        mask_return: *mut raw::c_uint,
    ) -> raw::c_int;
    pub fn XKeysymToKeycode(dpy: *mut Display, keysym: KeySym) -> KeyCode;
    pub fn XCreateSimpleWindow(
        dpy: *mut Display,
        parent: Window,
        x: raw::c_int,
        y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
        border_width: raw::c_uint,
        border: raw::c_ulong,
        background: raw::c_ulong,
    ) -> Window;
    pub fn XInternAtom(
        dpy: *mut Display,
        atom_name: *const raw::c_char,
        only_if_exists: raw::c_int,
    ) -> Atom;
    pub fn XGetSelectionOwner(dpy: *mut Display, selection: Atom) -> Window;
    pub fn XSetSelectionOwner(
        dpy: *mut Display,
        selection: Atom,
        owner: Window,
        time: Time,
    ) -> raw::c_int;
    pub fn XConvertSelection(
        dpy: *mut Display,
        selection: Atom,
        target: Atom,
        property: Atom,
        requestor: Window,
        time: Time,
    ) -> raw::c_int;
    pub fn XChangeProperty(
        dpy: *mut Display,
        w: Window,
        property: Atom,
        type_: Atom,
        format: raw::c_int,
        mode: raw::c_int,
        data: *const raw::c_uchar,
        nelements: raw::c_int,
    ) -> raw::c_int;
    #[allow(clippy::too_many_arguments)]
    pub fn XGetWindowProperty(
        dpy: *mut Display,
        w: Window,
        property: Atom,
        long_offset: raw::c_long,
        long_length: raw::c_long,
        delete: raw::c_int,
        req_type: Atom,
        actual_type_return: *mut Atom,
        actual_format_return: *mut raw::c_int,
        nitems_return: *mut raw::c_ulong,
        bytes_after_return: *mut raw::c_ulong,
        prop_return: *mut *mut raw::c_uchar,
    ) -> raw::c_int;
    pub fn XSendEvent(
        dpy: *mut Display,
        w: Window,
        propagate: raw::c_int,
        event_mask: raw::c_long,
        event_send: *mut raw::c_void,
    ) -> raw::c_int;
    pub fn XFree(data: *mut raw::c_void) -> raw::c_int;
    pub fn XDefaultVisual(dpy: *mut Display, screen: raw::c_int) -> *mut Visual;
    #[allow(clippy::too_many_arguments)]
    pub fn XGetGeometry(
        dpy: *mut Display,
        d: Window,
        root_return: *mut Window,
        x_return: *mut raw::c_int,
        y_return: *mut raw::c_int,
        width_return: *mut raw::c_uint,
        height_return: *mut raw::c_uint,
        border_width_return: *mut raw::c_int,
        depth_return: *mut raw::c_uint,
    ) -> raw::c_int;
    pub fn XDestroyImage(image: *mut raw::c_void);
    // This system's Xlib.h declares the five-argument form: the major opcode,
    // the first event number (the extension's event base) and the first error
    // number. DAMAGE's events are first_event + XDamageNotify.
    pub fn XQueryExtension(
        dpy: *mut Display,
        name: *const raw::c_char,
        major_opcode_return: *mut raw::c_int,
        first_event_return: *mut raw::c_int,
        first_error_return: *mut raw::c_int,
    ) -> raw::c_int;
}

// DAMAGE change tracking (X11/extensions/XDamage.h, libxdamage): a tracker on
// the root window reports every draw there and in its children, so the capture
// thread can skip the grab when nothing was drawn (issue #35). XDamageCreate
// returns the tracker's resource id (XID, c_ulong); 0 means the server
// refused it.
#[link(name = "Xdamage")]
extern "C" {
    pub fn XDamageCreate(dpy: *mut Display, window: Window, level: raw::c_int) -> raw::c_ulong;
    pub fn XDamageDestroy(dpy: *mut Display, damage: raw::c_ulong);
}

// MIT-SHM capture (X11/extensions/XShm.h, libxext-dev): the XShm path the
// session's capturer uses. Verified against Xvfb: attach assigns shmseg,
// XShmCreateImage points the XImage at the segment, XShmGetImage fills it
// before returning, and XDestroyImage leaves the mapping to the client.
#[link(name = "Xext")]
extern "C" {
    pub fn XShmQueryExtension(dpy: *mut Display) -> raw::c_int;
    pub fn XShmAttach(dpy: *mut Display, shminfo: *mut ShmSegmentInfo) -> raw::c_int;
    pub fn XShmDetach(dpy: *mut Display, shminfo: *mut ShmSegmentInfo) -> raw::c_int;
    #[allow(clippy::too_many_arguments)]
    pub fn XShmCreateImage(
        dpy: *mut Display,
        visual: *const Visual,
        depth: raw::c_uint,
        format: raw::c_int,
        data: *mut raw::c_char,
        shminfo: *mut ShmSegmentInfo,
        width: raw::c_uint,
        height: raw::c_uint,
    ) -> *mut raw::c_void;
    pub fn XShmGetImage(
        dpy: *mut Display,
        d: Window,
        image: *mut raw::c_void,
        x: raw::c_int,
        y: raw::c_int,
        plane_mask: raw::c_ulong,
    ) -> raw::c_int;
}

// XRandr (X11/extensions/Xrandr.h, libXrandr-dev): the refresh-rate probe a
// viewer advertises to the host (issue #33) and the host caps its capture by.
// The rate comes from the active Crtc's mode: dotClock / (hTotal * vTotal).
#[repr(C)]
pub struct XRRScreenResources {
    pub timestamp: raw::c_ulong,
    pub config_timestamp: raw::c_ulong,
    pub ncrtc: raw::c_int,
    pub crtc: *mut raw::c_ulong,
    pub noutput: raw::c_int,
    pub outputs: *mut raw::c_ulong,
    pub nmode: raw::c_int,
    pub modes: *mut XRRModeInfo,
}

#[repr(C)]
pub struct XRRModeInfo {
    pub id: raw::c_ulong,
    pub width: raw::c_uint,
    pub height: raw::c_uint,
    pub dot_clock: raw::c_ulong,
    pub h_sync_start: raw::c_uint,
    pub h_sync_end: raw::c_uint,
    pub h_total: raw::c_uint,
    pub h_skew: raw::c_uint,
    pub v_sync_start: raw::c_uint,
    pub v_sync_end: raw::c_uint,
    pub v_total: raw::c_uint,
    pub name: *mut raw::c_char,
    pub name_length: raw::c_uint,
    pub mode_flags: raw::c_ulong,
}

#[repr(C)]
pub struct XRRCrtcInfo {
    pub timestamp: raw::c_ulong,
    pub x: raw::c_int,
    pub y: raw::c_int,
    pub width: raw::c_uint,
    pub height: raw::c_uint,
    pub mode: raw::c_ulong,
    pub rotation: raw::c_int,
    pub noutput: raw::c_int,
    pub outputs: *mut raw::c_ulong,
    pub rotations: raw::c_int,
    pub npossible: raw::c_int,
    pub possible: *mut raw::c_ulong,
}

#[link(name = "Xrandr")]
extern "C" {
    pub fn XRRQueryExtension(
        dpy: *mut Display,
        event_base: *mut raw::c_int,
        error_base: *mut raw::c_int,
    ) -> raw::c_int;
    pub fn XRRGetScreenResourcesCurrent(
        dpy: *mut Display,
        window: Window,
    ) -> *mut XRRScreenResources;
    pub fn XRRFreeScreenResources(resources: *mut XRRScreenResources);
    pub fn XRRGetCrtcInfo(
        dpy: *mut Display,
        resources: *mut XRRScreenResources,
        crtc: raw::c_ulong,
    ) -> *mut XRRCrtcInfo;
    pub fn XRRFreeCrtcInfo(info: *mut XRRCrtcInfo);
}

// System V shared memory (sys/shm.h): the segment behind the XShm attach.
extern "C" {
    pub fn shmget(key: raw::c_int, size: usize, shmflg: raw::c_int) -> raw::c_int;
    pub fn shmat(
        shmid: raw::c_int,
        shmaddr: *const raw::c_void,
        shmflg: raw::c_int,
    ) -> *mut raw::c_void;
    pub fn shmdt(shmaddr: *mut raw::c_void) -> raw::c_int;
    pub fn shmctl(shmid: raw::c_int, cmd: raw::c_int, buf: *mut raw::c_void) -> raw::c_int;
}

#[link(name = "Xtst")]
extern "C" {
    pub fn XTestFakeKeyEvent(
        dpy: *mut Display,
        keycode: raw::c_uint,
        is_press: raw::c_int,
        delay: raw::c_ulong,
    ) -> raw::c_int;
    pub fn XTestFakeButtonEvent(
        dpy: *mut Display,
        button: raw::c_uint,
        is_press: raw::c_int,
        delay: raw::c_ulong,
    ) -> raw::c_int;
    pub fn XTestFakeMotionEvent(
        dpy: *mut Display,
        screen: raw::c_int,
        x: raw::c_int,
        y: raw::c_int,
        delay: raw::c_ulong,
    ) -> raw::c_int;
}

extern "C" {
    pub fn poll(fds: *mut PollFd, nfds: raw::c_ulong, timeout: raw::c_int) -> raw::c_int;
}

static X_THREADS: std::sync::Once = std::sync::Once::new();

/// Xlib guards its global state with a lock that only exists once
/// XInitThreads has run, and it must run before the first Xlib call in the
/// process. A daemon captures on one thread and injects on another, and tests
/// run in parallel threads, so every process that touches X reaches this
/// first; without it, concurrent XOpenDisplay/XCloseDisplay race inside Xlib
/// and corrupt its state (crashes and spurious connect failures).
pub fn init_x_threads() {
    X_THREADS.call_once(|| {
        // SAFETY: XInitThreads takes no arguments; calling it once before any
        // other Xlib call installs the process-wide lock it guards (see the
        // doc comment above).
        unsafe {
            XInitThreads();
        }
    });
}
