//! Text clipboard for a session: the X11 CLIPBOARD selection, session-scoped
//! and off unless granted (design section 06: "Clipboard text is separately
//! approved and session-scoped").
//!
//! The session clipboard becomes the owner of the CLIPBOARD selection when
//! text is set, serves `SelectionRequest`s with `UTF8_STRING`/`TEXT`/`STRING`,
//! and reads other owners' text with `ConvertSelection`. Ownership is released
//! when the session ends, so session text does not linger on the display.
//! Every operation is refused with [`SessionError::NotGranted`] unless the
//! host granted clipboard for the session.

use std::os::raw;
use std::time::{Duration, Instant};

use crate::ffi;
use crate::{Result, SessionError, CLIPBOARD_MAX_BYTES};

/// Whether a session may move clipboard text. Off unless granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ClipboardGrant {
    /// The default: clipboard operations are refused.
    #[default]
    Denied,
    /// The host granted clipboard text for this session.
    Granted,
}

impl ClipboardGrant {
    pub fn is_granted(self) -> bool {
        matches!(self, ClipboardGrant::Granted)
    }
}

/// How long `get_text` waits for a selection response before giving up.
const PUMP_TIMEOUT: Duration = Duration::from_millis(1500);
/// One `poll` slice inside the pump (bounded I/O wait, never a blind sleep).
const POLL_SLICE_MS: raw::c_int = 25;

struct Conn {
    dpy: *mut ffi::Display,
    window: ffi::Window,
    clipboard: ffi::Atom,
    utf8: ffi::Atom,
    text_target: ffi::Atom,
    string_target: ffi::Atom,
}

impl Conn {
    fn open(display: Option<&str>) -> Result<Self> {
        let dpy = crate::open_display(display)?;
        // SAFETY: dpy is a live connection to the X server (open_display
        // checked it), so the root-window query against it is valid.
        let root = unsafe { ffi::XDefaultRootWindow(dpy) };
        // SAFETY: dpy is live and root is its root window (queried above);
        // the new 1x1 window belongs to this connection.
        let window = unsafe { ffi::XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0) };
        let clipboard = intern(dpy, "CLIPBOARD");
        let utf8 = intern(dpy, "UTF8_STRING");
        let text_target = intern(dpy, "TEXT");
        let string_target = intern(dpy, "STRING");
        Ok(Self {
            dpy,
            window,
            clipboard,
            utf8,
            text_target,
            string_target,
        })
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if !self.dpy.is_null() {
            // SAFETY: self.dpy is the connection open_display opened; the
            // null check above guarantees it is live, and drop runs once.
            unsafe {
                ffi::XCloseDisplay(self.dpy);
            }
        }
    }
}

fn intern(dpy: *mut ffi::Display, name: &str) -> ffi::Atom {
    let c = std::ffi::CString::new(name).expect("atom name is a static string");
    // SAFETY: dpy is live and `c.as_ptr()` points to a NUL-terminated string
    // that lives for the whole call; only_copy=0 means Xlib does not retain it.
    unsafe { ffi::XInternAtom(dpy, c.as_ptr(), 0) }
}

/// The session's text clipboard. Created per session with the host's grant;
/// the connection is opened lazily on the first granted operation, so a
/// denied session never touches the display.
pub struct SessionClipboard {
    grant: ClipboardGrant,
    display: Option<String>,
    conn: Option<Conn>,
    owns: bool,
    text: Option<Vec<u8>>,
}

impl SessionClipboard {
    /// `display`: `None` uses `$DISPLAY`; tests pass a private Xvfb name.
    pub fn new(display: Option<&str>, grant: ClipboardGrant) -> Self {
        Self {
            grant,
            display: display.map(str::to_owned),
            conn: None,
            owns: false,
            text: None,
        }
    }

    pub fn is_granted(&self) -> bool {
        self.grant.is_granted()
    }

    /// Grant clipboard text for this session (the host's consent decision).
    pub fn grant(&mut self) {
        self.grant = ClipboardGrant::Granted;
    }

    /// Revoke: refuse further operations and release selection ownership so
    /// session text does not linger.
    pub fn revoke(&mut self) {
        self.grant = ClipboardGrant::Denied;
        if self.owns {
            if let Some(conn) = &self.conn {
                // SAFETY: conn.dpy is this Conn's live connection and
                // conn.clipboard is interned on it; owner 0 releases it.
                unsafe {
                    ffi::XSetSelectionOwner(conn.dpy, conn.clipboard, 0, ffi::CURRENT_TIME);
                    ffi::XFlush(conn.dpy);
                }
            }
        }
        self.owns = false;
        self.text = None;
    }

    /// Put text on the CLIPBOARD selection. Refused unless granted; payloads
    /// over [`CLIPBOARD_MAX_BYTES`] are refused (bounded untrusted input).
    pub fn set_text(&mut self, text: &str) -> Result<()> {
        if !self.grant.is_granted() {
            return Err(SessionError::NotGranted);
        }
        let bytes = text.as_bytes();
        if bytes.len() > CLIPBOARD_MAX_BYTES {
            return Err(SessionError::TooLarge);
        }
        if self.conn.is_none() {
            self.conn = Some(Conn::open(self.display.as_deref())?);
        }
        let conn = self.conn.as_mut().expect("connection opened above");
        // SAFETY: conn.dpy is live and conn.window and conn.clipboard belong
        // to it (Conn::open created both), so the ownership claim is valid.
        unsafe {
            ffi::XSetSelectionOwner(conn.dpy, conn.clipboard, conn.window, ffi::CURRENT_TIME);
            ffi::XFlush(conn.dpy);
        }
        self.owns = true;
        self.text = Some(bytes.to_vec());
        Ok(())
    }

    /// Read the CLIPBOARD selection as UTF-8 text. Refused unless granted.
    /// `Ok(None)` means no text is available (no owner, or no owner serves a
    /// text target within [`PUMP_TIMEOUT`]).
    pub fn get_text(&mut self) -> Result<Option<String>> {
        if !self.grant.is_granted() {
            return Err(SessionError::NotGranted);
        }
        if self.conn.is_none() {
            self.conn = Some(Conn::open(self.display.as_deref())?);
        }
        let conn = self.conn.as_mut().expect("connection opened above");
        // SAFETY: conn.dpy is live and conn.clipboard is interned on it.
        let owner = unsafe { ffi::XGetSelectionOwner(conn.dpy, conn.clipboard) };
        if owner == 0 {
            return Ok(None);
        }
        for target in [conn.utf8, conn.text_target, conn.string_target] {
            let result = request_text(conn, self.text.as_deref(), target)?;
            if result.is_some() {
                return Ok(result);
            }
        }
        Ok(None)
    }
}

impl Drop for SessionClipboard {
    fn drop(&mut self) {
        // Session-scoped: releasing ownership means the session's text does
        // not stay on the display after the session ends.
        if self.owns {
            if let Some(conn) = &self.conn {
                // SAFETY: conn.dpy is this Conn's live connection and
                // conn.clipboard is interned on it; owner 0 releases it.
                unsafe {
                    ffi::XSetSelectionOwner(conn.dpy, conn.clipboard, 0, ffi::CURRENT_TIME);
                    ffi::XFlush(conn.dpy);
                }
            }
        }
        // The Conn's own Drop closes the display.
    }
}

/// Ask the selection owner for `target` and pump events until the answer.
fn request_text(conn: &mut Conn, text: Option<&[u8]>, target: ffi::Atom) -> Result<Option<String>> {
    // SAFETY: conn.dpy is live; the selection, target atoms and window all
    // belong to this connection (Conn::open created them), so the conversion
    // request is well-formed.
    unsafe {
        ffi::XConvertSelection(
            conn.dpy,
            conn.clipboard,
            target,
            target,
            conn.window,
            ffi::CURRENT_TIME,
        );
        ffi::XFlush(conn.dpy);
    }
    let deadline = Instant::now() + PUMP_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        // SAFETY: conn.dpy is live; the connection number is its transport fd.
        let fd = unsafe { ffi::XConnectionNumber(conn.dpy) };
        let mut pf = ffi::PollFd {
            fd,
            events: ffi::POLLIN,
            revents: 0,
        };
        // SAFETY: `&mut pf` points to the local PollFd, which lives for the
        // whole call; nfds=1 matches the single entry and fd is conn's live one.
        let ready = unsafe { ffi::poll(&mut pf, 1, POLL_SLICE_MS) };
        if ready < 0 {
            return Ok(None);
        }
        if ready == 0 {
            continue;
        }
        // SAFETY: conn.dpy is live; the pending count is read from its queue.
        while unsafe { ffi::XPending(conn.dpy) } > 0 {
            let mut buf = [0u64; 24];
            // SAFETY: conn.dpy is live and `buf.as_mut_ptr()` points to a
            // local [u64; 24] buffer - an XEvent's size - that lives for the
            // whole call.
            unsafe {
                ffi::XNextEvent(conn.dpy, buf.as_mut_ptr() as *mut raw::c_void);
            }
            // SAFETY: XNextEvent above filled buf, and every XEvent starts
            // with its `type` field, so the first c_int is the event type.
            let event_type = unsafe { *(buf.as_ptr() as *const raw::c_int) };
            if event_type == ffi::SELECTION_REQUEST {
                serve_selection_request(conn, text, &buf);
            } else if event_type == ffi::SELECTION_NOTIFY {
                // SAFETY: event_type was checked to be SELECTION_NOTIFY just
                // above, so buf holds a SelectionNotify; the reference borrows
                // the caller's buffer, which lives for the whole loop body.
                let notify = unsafe { &*(buf.as_ptr() as *const ffi::SelectionEvent) };
                if notify.property != 0 {
                    return read_property(conn, notify.property, notify.requestor);
                }
                return Ok(None);
            }
        }
    }
}

/// Answer a SelectionRequest from the stored session text (we are the owner).
fn serve_selection_request(conn: &Conn, text: Option<&[u8]>, buf: &[u64; 24]) {
    // SAFETY: the caller only calls this for SELECTION_REQUEST events, so buf
    // holds a SelectionRequestEvent; the reference borrows the caller's
    // buffer, which lives for the whole call.
    let req = unsafe { &*(buf.as_ptr() as *const ffi::SelectionRequestEvent) };
    let supported = req.target == conn.utf8
        || req.target == conn.text_target
        || req.target == conn.string_target;
    let property = if req.property != 0 {
        req.property
    } else {
        req.target
    };
    let notify_property = if supported {
        if let Some(bytes) = text {
            // SAFETY: conn.dpy is live and req.requestor is the window the
            // server addressed us on; `bytes.as_ptr()` points to the stored
            // text, which lives for the whole call (it is the caller's slice).
            unsafe {
                ffi::XChangeProperty(
                    conn.dpy,
                    req.requestor,
                    property,
                    req.target,
                    8,
                    ffi::PROP_MODE_REPLACE,
                    bytes.as_ptr() as *const raw::c_uchar,
                    bytes.len() as raw::c_int,
                );
            }
            property
        } else {
            0
        }
    } else {
        0
    };
    let notify = ffi::SelectionEvent::selection_notify(
        conn.dpy,
        req.requestor,
        req.selection,
        req.target,
        notify_property,
        ffi::CURRENT_TIME,
    );
    // SAFETY: conn.dpy is live; `&notify` points to the local SelectionEvent,
    // which lives for the whole call, and req.requestor is the window the
    // server addressed us on.
    unsafe {
        ffi::XSendEvent(
            conn.dpy,
            req.requestor,
            0,
            0,
            &notify as *const ffi::SelectionEvent as *mut raw::c_void,
        );
        ffi::XFlush(conn.dpy);
    }
}

/// Read the property the owner stored for us, bounded by [`CLIPBOARD_MAX_BYTES`].
fn read_property(conn: &Conn, property: ffi::Atom, window: ffi::Window) -> Result<Option<String>> {
    let mut actual_type: ffi::Atom = 0;
    let mut actual_format = 0;
    let mut nitems: raw::c_ulong = 0;
    let mut bytes_after: raw::c_ulong = 0;
    let mut data: *mut raw::c_uchar = std::ptr::null_mut();
    // SAFETY: conn.dpy is live and window/property are IDs from the selection
    // notify; every output pointer is an initialized local, and the length is
    // bounded by CLIPBOARD_MAX_BYTES (untrusted input). XGetWindowProperty's
    // return is not a reliable success flag on this Xlib (it returns 0 even
    // for a good read), so success is judged from the data the call filled
    // in: a null pointer means no property came back.
    unsafe {
        ffi::XGetWindowProperty(
            conn.dpy,
            window,
            property,
            0,
            CLIPBOARD_MAX_BYTES as raw::c_long,
            0,
            ffi::ANY_PROPERTY_TYPE,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut data,
        );
    }
    if data.is_null() {
        return Ok(None);
    }
    if actual_format != 8 {
        if !data.is_null() {
            // SAFETY: data was allocated by XGetWindowProperty above (the
            // null check guarantees it is live); XFree releases it once.
            unsafe {
                ffi::XFree(data as *mut raw::c_void);
            }
        }
        return Ok(None);
    }
    if bytes_after > 0 {
        if !data.is_null() {
            // SAFETY: data was allocated by XGetWindowProperty above (the
            // null check guarantees it is live); XFree releases it once.
            unsafe {
                ffi::XFree(data as *mut raw::c_void);
            }
        }
        return Err(SessionError::TooLarge);
    }
    // SAFETY: data points to nitems 8-bit items XGetWindowProperty allocated
    // (actual_format == 8 and bytes_after == 0 were checked above), so the
    // slice is exactly the property's bytes.
    let bytes = unsafe { std::slice::from_raw_parts(data, nitems as usize) }.to_vec();
    // SAFETY: data was allocated by XGetWindowProperty above and copied out
    // just now; XFree releases it exactly once.
    unsafe {
        ffi::XFree(data as *mut raw::c_void);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xvfb::{self, TestConn};

    // The grant gate: pure logic, no display needed.

    #[test]
    fn denied_session_cannot_set_text() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Denied);
        assert_eq!(clip.set_text("x").unwrap_err(), SessionError::NotGranted);
    }

    #[test]
    fn denied_session_cannot_get_text() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Denied);
        assert_eq!(clip.get_text().unwrap_err(), SessionError::NotGranted);
    }

    #[test]
    fn grant_starts_denied_and_toggles() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Denied);
        assert!(!clip.is_granted());
        clip.grant();
        assert!(clip.is_granted());
        clip.revoke();
        assert!(!clip.is_granted());
    }

    #[test]
    fn revoke_without_a_connection_is_safe() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Granted);
        clip.revoke();
        assert!(!clip.is_granted());
        assert_eq!(clip.set_text("x").unwrap_err(), SessionError::NotGranted);
    }

    #[test]
    fn oversized_text_is_refused_before_any_connection() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Granted);
        let big = "x".repeat(CLIPBOARD_MAX_BYTES + 1);
        assert_eq!(clip.set_text(&big).unwrap_err(), SessionError::TooLarge);
    }

    #[test]
    fn an_unopenable_display_is_reported() {
        let _access = xvfb::x_access();
        xvfb::init_x_threads();
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Granted);
        assert!(matches!(
            clip.set_text("x").unwrap_err(),
            SessionError::Connection(_)
        ));
    }

    // X11 behaviour on a private Xvfb.

    #[test]
    fn clipboard_text_round_trips_under_xvfb() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut clip = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        clip.set_text("rhYdesk clipboard ✓ café").unwrap();
        assert_eq!(
            clip.get_text().unwrap().as_deref(),
            Some("rhYdesk clipboard ✓ café"),
        );
    }

    #[test]
    fn clipboard_is_session_scoped() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        {
            let mut first = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
            first.set_text("session text").unwrap();
            // first drops here: ownership is released, text does not linger.
        }
        let mut second = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(second.get_text().unwrap(), None);
    }

    #[test]
    fn a_denied_session_does_not_touch_the_selection() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut denied = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Denied);
        assert_eq!(
            denied.set_text("should not stick").unwrap_err(),
            SessionError::NotGranted
        );
        let mut granted = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        granted.set_text("allowed").unwrap();
        assert_eq!(granted.get_text().unwrap().as_deref(), Some("allowed"));
    }

    #[test]
    fn revoke_releases_ownership_immediately() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut clip = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        clip.set_text("secret").unwrap();
        clip.revoke();
        // Nobody owns the selection any more, so a new session sees no text.
        let mut fresh = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(fresh.get_text().unwrap(), None);
        let conn = TestConn::open(&xserver.display).unwrap();
        // SAFETY: conn.dpy is TestConn's live connection and the atom is
        // interned on the same display just before the query.
        let owner = unsafe { ffi::XGetSelectionOwner(conn.dpy, intern(conn.dpy, "CLIPBOARD")) };
        assert_eq!(
            owner, 0,
            "revoked session must not own the CLIPBOARD selection"
        );
    }
}
