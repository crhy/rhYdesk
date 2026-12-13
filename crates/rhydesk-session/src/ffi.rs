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
pub type Atom = u64;
pub type KeySym = u64;
pub type Time = u64;
pub type KeyCode = u8;

// Selection event types (X.h).
pub const SELECTION_REQUEST: i32 = 30;
pub const SELECTION_NOTIFY: i32 = 31;

// Special values.
pub const CURRENT_TIME: Time = 0;
pub const ANY_PROPERTY_TYPE: Atom = 0;
pub const PROP_MODE_REPLACE: i32 = 0;

// poll(2) constant for the clipboard event pump.
pub const POLLIN: raw::c_short = 1;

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

#[link(name = "X11")]
extern "C" {
    pub fn XOpenDisplay(name: *const raw::c_char) -> *mut Display;
    pub fn XCloseDisplay(dpy: *mut Display) -> raw::c_int;
    pub fn XDefaultScreen(dpy: *mut Display) -> raw::c_int;
    pub fn XDefaultRootWindow(dpy: *mut Display) -> Window;
    pub fn XConnectionNumber(dpy: *mut Display) -> raw::c_int;
    pub fn XFlush(dpy: *mut Display) -> raw::c_int;
    pub fn XPending(dpy: *mut Display) -> raw::c_int;
    pub fn XNextEvent(dpy: *mut Display, event: *mut raw::c_void);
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
