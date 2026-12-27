//! The X11 side of the session clipboard (task rd46b moved it out of the
//! portable [`crate::clipboard`] seam): the CLIPBOARD selection owner,
//! session-scoped and off unless granted (design section 06: "Clipboard text
//! is separately approved and session-scoped").
//!
//! The session clipboard becomes the owner of the CLIPBOARD selection when
//! text is set, serves `SelectionRequest`s with `UTF8_STRING`/`TEXT`/`STRING`,
//! and reads other owners' text with `ConvertSelection`. Ownership is released
//! when the session ends, so session text does not linger on the display.
//! The grant gate and the size bound live in the portable seam; this backend
//! is the platform call layer, refused with [`SessionError`] like every other
//! backend.

use std::os::raw;
use std::time::{Duration, Instant};

use crate::ffi;
use crate::{Result, SessionError, CLIPBOARD_MAX_BYTES};

/// The X11 clipboard backend of one session. The connection is opened lazily
/// on the first operation, so a session that never moves text never touches
/// the display.
pub(crate) struct Backend {
    display: Option<String>,
    conn: Option<Conn>,
    owns: bool,
    text: Option<Vec<u8>>,
}

impl Backend {
    /// `display`: `None` uses `$DISPLAY`; tests pass a private Xvfb name.
    pub(crate) fn new(display: Option<&str>) -> Self {
        Self {
            display: display.map(str::to_owned),
            conn: None,
            owns: false,
            text: None,
        }
    }

    /// Put text on the CLIPBOARD selection. The portable seam has already
    /// checked the grant and the [`CLIPBOARD_MAX_BYTES`] bound; the bound is
    /// checked again here with the same rule so the invariant holds at this
    /// layer too.
    pub(crate) fn set_text(&mut self, text: &str) -> Result<()> {
        if !crate::clipboard::within_bound(text) {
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
            // Reading an external owner left the hint conversion's property on
            // this window; as the new owner that mark would make readers take
            // our text for a password manager's. Zero elements deletes it.
            ffi::XChangeProperty(
                conn.dpy,
                conn.window,
                conn.hint_target,
                conn.hint_target,
                8,
                ffi::PROP_MODE_REPLACE,
                std::ptr::null(),
                0,
            );
            ffi::XFlush(conn.dpy);
        }
        self.owns = true;
        self.text = Some(text.as_bytes().to_vec());
        Ok(())
    }

    /// Read the CLIPBOARD selection as UTF-8 text. `Ok(None)` means no text
    /// is available (no owner, or no owner serves a text target within
    /// [`PUMP_TIMEOUT`]).
    pub(crate) fn get_text(&mut self) -> Result<Option<String>> {
        if self.conn.is_none() {
            self.conn = Some(Conn::open(self.display.as_deref())?);
        }
        let conn = self.conn.as_mut().expect("connection opened above");
        // SAFETY: conn.dpy is live and conn.clipboard is interned on it.
        let owner = unsafe { ffi::XGetSelectionOwner(conn.dpy, conn.clipboard) };
        if owner == 0 {
            return Ok(None);
        }
        // Issue #20 / task rk3b: a password manager marks its clipboard two
        // ways - the hint property on the owner window (the old shape) and the
        // hint as a selection target, which is what KeePassXC and KDE offer:
        // converting the clipboard to `x-kde-passwordManagerHint` returns
        // `secret`. Either means the clipboard holds a password: skip it. The
        // target ask is bounded by HINT_TIMEOUT, so a slow or silent owner
        // holds the worker no more than that and the text request proceeds.
        // The property check reads the owner window's mark. When this session
        // owns the selection, the owner window is its own: the hint conversion
        // it ran while reading an external owner left that property on it, and
        // the mark is its own leftover, no manager's (rhY 2026-12-26).
        if owner != conn.window && password_manager_hint(conn, owner) {
            return Ok(None);
        }
        let mut text = None;
        for target in [conn.utf8, conn.text_target, conn.string_target] {
            if let Some(result) =
                convert_and_read(conn, self.text.as_deref(), target, PUMP_TIMEOUT)?
            {
                text = Some(result);
                break;
            }
        }
        let Some(value) = text else {
            return Ok(None);
        };
        // The hint ask, then: a manager answers it with its secret, which
        // differs from the clipboard text. An owner that converts every target
        // - xclip and the generic X11 clipboard managers - answers with the
        // text itself: that is no manager, and the text is no password
        // (rhY 2026-12-26: the host's clipboard was silently dropped). The ask
        // only means something for an external owner: served by ourselves it
        // writes the hint property onto our own window, marking our text as a
        // manager's for every other reader (rhY 2026-12-26).
        if owner != conn.window {
            let hint =
                convert_and_read(conn, self.text.as_deref(), conn.hint_target, HINT_TIMEOUT)?;
            if hint
                .as_deref()
                .map(|hint| !hint.trim().is_empty() && hint != value)
                .unwrap_or(false)
            {
                return Ok(None);
            }
        }
        Ok(Some(value))
    }

    /// Release the session's claim on the selection so its text does not
    /// linger: the X11 shape of the session-scoped rule. Idempotent; a
    /// session that never set text never touches the display.
    pub(crate) fn release(&mut self) {
        if self.owns {
            if let Some(conn) = &self.conn {
                // SAFETY: conn.dpy is this Conn's live connection and
                // conn.clipboard is interned on it; owner 0 releases it. Only
                // our own claim: a copy another program made since then stays.
                unsafe {
                    if ffi::XGetSelectionOwner(conn.dpy, conn.clipboard) == conn.window {
                        ffi::XSetSelectionOwner(conn.dpy, conn.clipboard, 0, ffi::CURRENT_TIME);
                        ffi::XFlush(conn.dpy);
                    }
                }
            }
        }
        self.owns = false;
        self.text = None;
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // Session-scoped: releasing ownership means the session's text does
        // not stay on the display after the session ends.
        self.release();
        // The Conn's own Drop closes the display.
    }
}

/// How long `get_text` waits for a selection response before giving up.
const PUMP_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long the password-manager hint ask (issue #20, task rk3b step 5) waits
/// for the owner's answer: a slow or silent owner holds the worker no more
/// than this, and the text request proceeds without the hint.
const HINT_TIMEOUT: Duration = Duration::from_millis(200);
/// One `poll` slice inside the pump (bounded I/O wait, never a blind sleep).
const POLL_SLICE_MS: raw::c_int = 25;

struct Conn {
    dpy: *mut ffi::Display,
    window: ffi::Window,
    clipboard: ffi::Atom,
    utf8: ffi::Atom,
    text_target: ffi::Atom,
    string_target: ffi::Atom,
    mime_utf8: ffi::Atom,
    mime_text: ffi::Atom,
    targets: ffi::Atom,
    hint_target: ffi::Atom,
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
        let mime_utf8 = intern(dpy, "text/plain;charset=utf-8");
        let mime_text = intern(dpy, "text/plain");
        let targets = intern(dpy, "TARGETS");
        let hint_target = intern(dpy, "x-kde-passwordManagerHint");
        Ok(Self {
            dpy,
            window,
            clipboard,
            utf8,
            text_target,
            string_target,
            mime_utf8,
            mime_text,
            targets,
            hint_target,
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

/// Whether the selection owner `owner` is a password manager: KDE sets
/// `x-kde-passwordManagerHint` on the owner window, naming the manager. A
/// clipboard carrying it holds a password the session must not copy
/// (issue #20). Absent, empty or unreadable means "not a password manager".
fn password_manager_hint(conn: &Conn, owner: ffi::Window) -> bool {
    let hint = intern(conn.dpy, "x-kde-passwordManagerHint");
    match read_property(conn, hint, owner) {
        Ok(Some(text)) => !text.trim().is_empty(),
        Ok(None) | Err(_) => false,
    }
}

/// Ask the selection owner for `target` and pump events until the answer or
/// `timeout`. Returns the converted property's text; `Ok(None)` on no owner
/// answer, an empty property, or the timeout. A notify for another target - a
/// late answer to an earlier request - is skipped, never mistaken for this
/// request's answer.
fn convert_and_read(
    conn: &mut Conn,
    text: Option<&[u8]>,
    target: ffi::Atom,
    timeout: Duration,
) -> Result<Option<String>> {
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
    let deadline = Instant::now() + timeout;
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
                if notify.target != target || notify.selection != conn.clipboard {
                    // An earlier request's late answer: not this one's.
                    continue;
                }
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
    let formats = [
        conn.utf8,
        conn.mime_utf8,
        conn.mime_text,
        conn.text_target,
        conn.string_target,
    ];
    let property = if req.property != 0 {
        req.property
    } else {
        req.target
    };
    let notify_property = if req.target == conn.targets && text.is_some() {
        // GTK, Qt and the browsers ask which formats there are before they
        // paste; without an answer they take the clipboard for empty.
        let mut offered = vec![conn.targets];
        offered.extend(formats);
        // SAFETY: conn.dpy is live and req.requestor is the window the server
        // addressed us on; format 32 data is an array of C longs, which is
        // what an Atom is, and `offered` lives for the whole call.
        unsafe {
            ffi::XChangeProperty(
                conn.dpy,
                req.requestor,
                property,
                ffi::XA_ATOM,
                32,
                ffi::PROP_MODE_REPLACE,
                offered.as_ptr() as *const raw::c_uchar,
                offered.len() as raw::c_int,
            );
        }
        property
    } else if formats.contains(&req.target) {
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
    use crate::clipboard::{ClipboardGrant, SessionClipboard};
    use crate::xvfb::{self, TestConn};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // The X11 backend through the portable seam: the grant gate is the
    // seam's, the display behaviour is this module's.

    /// A raw selection owner on its own connection: owns CLIPBOARD, answers
    /// UTF8_STRING with `hunter2` and `x-kde-passwordManagerHint` with
    /// `hint_value`. `slow_hint` delays the hint answer past the reader's
    /// [`HINT_TIMEOUT`]. The owner thread is inside Xlib on its own display
    /// while the reader pumps on its own - the same shape as the session's
    /// clipboard worker thread in the end-to-end tests.
    fn spawn_password_owner(
        display: String,
        slow_hint: bool,
        hint_value: &'static [u8],
    ) -> (
        std::thread::JoinHandle<()>,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let seen = ready.clone();
        let handle = std::thread::spawn(move || {
            let Some(conn) = TestConn::open(&display) else {
                return;
            };
            // SAFETY: conn.dpy is this thread's own live connection.
            let root = unsafe { ffi::XDefaultRootWindow(conn.dpy) };
            // SAFETY: conn.dpy is live and root is its own root window.
            let window = unsafe { ffi::XCreateSimpleWindow(conn.dpy, root, 0, 0, 1, 1, 0, 0, 0) };
            let clipboard = intern(conn.dpy, "CLIPBOARD");
            let utf8 = intern(conn.dpy, "UTF8_STRING");
            let hint = intern(conn.dpy, "x-kde-passwordManagerHint");
            // SAFETY: conn.dpy is live and window was created on it above.
            unsafe {
                ffi::XSetSelectionOwner(conn.dpy, clipboard, window, ffi::CURRENT_TIME);
                ffi::XFlush(conn.dpy);
            }
            seen.store(true, Ordering::Relaxed);
            while !flag.load(Ordering::Relaxed) {
                // SAFETY: conn.dpy is live; the call only reads its socket
                // number.
                let fd = unsafe { ffi::XConnectionNumber(conn.dpy) };
                let mut pf = ffi::PollFd {
                    fd,
                    events: ffi::POLLIN,
                    revents: 0,
                };
                // SAFETY: pf is one local PollFd, matching the count of 1.
                let ready_now = unsafe { ffi::poll(&mut pf, 1, 25) };
                if ready_now < 0 {
                    break;
                }
                if ready_now == 0 {
                    continue;
                }
                // SAFETY: conn.dpy is live and used by this thread only.
                while unsafe { ffi::XPending(conn.dpy) } > 0 {
                    let mut buf = [0u64; 24];
                    // SAFETY: conn.dpy is the owner thread's live connection
                    // and `buf.as_mut_ptr()` points to a local [u64; 24]
                    // buffer - an XEvent's size - that lives for the call.
                    unsafe {
                        ffi::XNextEvent(conn.dpy, buf.as_mut_ptr() as *mut raw::c_void);
                    }
                    // SAFETY: XNextEvent filled buf, every XEvent starts with
                    // its int type, and a [u64; 24] is aligned for it.
                    let event_type = unsafe { *(buf.as_ptr() as *const raw::c_int) };
                    if event_type != ffi::SELECTION_REQUEST {
                        continue;
                    }
                    // SAFETY: event_type was just checked to be
                    // SELECTION_REQUEST, so buf holds a SelectionRequestEvent;
                    // the reference borrows the caller's buffer, which lives
                    // for the whole loop body.
                    let req = unsafe { &*(buf.as_ptr() as *const ffi::SelectionRequestEvent) };
                    let (value, target) = if req.target == hint {
                        if slow_hint {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                        (hint_value, hint)
                    } else if req.target == utf8 {
                        (b"hunter2".as_slice(), utf8)
                    } else {
                        let notify = ffi::SelectionEvent::selection_notify(
                            conn.dpy,
                            req.requestor,
                            req.selection,
                            req.target,
                            0,
                            ffi::CURRENT_TIME,
                        );
                        // SAFETY: conn.dpy is live and notify is a local
                        // event that outlives the call; Xlib copies it.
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
                        continue;
                    };
                    let property = if req.property != 0 {
                        req.property
                    } else {
                        target
                    };
                    // SAFETY: conn.dpy is live and value is a slice of
                    // exactly the length passed, which Xlib copies.
                    unsafe {
                        ffi::XChangeProperty(
                            conn.dpy,
                            req.requestor,
                            property,
                            req.target,
                            8,
                            ffi::PROP_MODE_REPLACE,
                            value.as_ptr() as *const raw::c_uchar,
                            value.len() as raw::c_int,
                        );
                    }
                    let notify = ffi::SelectionEvent::selection_notify(
                        conn.dpy,
                        req.requestor,
                        req.selection,
                        req.target,
                        property,
                        ffi::CURRENT_TIME,
                    );
                    // SAFETY: conn.dpy is live and notify is a local event
                    // that outlives the call; Xlib copies it.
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
            }
        });
        (handle, stop, ready)
    }

    /// Wait (bounded spin) until the owner claims the selection, so the
    /// reader never races ahead of ownership and passes vacuously.
    fn wait_for_owner(ready: &AtomicBool) {
        for _ in 0..200_000 {
            if ready.load(Ordering::Relaxed) {
                return;
            }
            std::thread::yield_now();
        }
        panic!("the owner never claimed the selection");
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
    fn a_password_manager_hint_property_clipboard_is_skipped() {
        // Issue #20, old shape: a clipboard a password manager owns is marked
        // with `x-kde-passwordManagerHint` on its owner window; the session
        // must not copy it, so a reader sees no text.
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut owner = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        owner.set_text("hunter2").unwrap();

        let conn = TestConn::open(&xserver.display).unwrap();
        let clipboard = intern(conn.dpy, "CLIPBOARD");
        let hint = intern(conn.dpy, "x-kde-passwordManagerHint");
        let string_type = intern(conn.dpy, "STRING");
        // SAFETY: conn.dpy is live; the call takes no pointers.
        let owner_window = unsafe { ffi::XGetSelectionOwner(conn.dpy, clipboard) };
        assert_ne!(owner_window, 0, "the owner session holds the selection");
        let value = b"keepassxc";
        // SAFETY: conn.dpy is live and value is a slice of exactly the length
        // passed, which Xlib copies.
        unsafe {
            ffi::XChangeProperty(
                conn.dpy,
                owner_window,
                hint,
                string_type,
                8,
                1, // PropModeReplace
                value.as_ptr(),
                value.len() as raw::c_int,
            );
            ffi::XFlush(conn.dpy);
        }

        let mut reader = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(
            reader.get_text().unwrap(),
            None,
            "a password manager's clipboard is skipped"
        );
    }

    #[test]
    fn a_password_manager_hint_target_clipboard_is_skipped() {
        // Issue #20 / task rk3b step 5, current shape (KeePassXC, KDE): the
        // owner answers a conversion to `x-kde-passwordManagerHint` with
        // `secret`. The clipboard holds a password, so the reader sees no text.
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let (owner, stop, ready) = spawn_password_owner(xserver.display.clone(), false, b"secret");
        wait_for_owner(&ready);
        let mut reader = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(
            reader.get_text().unwrap(),
            None,
            "a password manager answers the hint target: the clipboard is a password and is skipped"
        );
        stop.store(true, Ordering::Relaxed);
        owner.join().unwrap();
    }

    #[test]
    fn an_owner_that_converts_every_target_is_not_a_password_manager() {
        // rhY 2026-12-26 (issue #20): xclip and the generic X11 clipboard
        // managers answer a conversion to `x-kde-passwordManagerHint` with the
        // clipboard text itself, because they convert every target. That answer
        // equals the text, so it is no manager's secret and the text is not a
        // password: the reader gets it, and the session syncs it.
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let (owner, stop, ready) = spawn_password_owner(xserver.display.clone(), false, b"hunter2");
        wait_for_owner(&ready);
        let mut reader = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(
            reader.get_text().unwrap().as_deref(),
            Some("hunter2"),
            "an owner answering the hint with the text is no password manager"
        );
        stop.store(true, Ordering::Relaxed);
        owner.join().unwrap();
    }

    #[test]
    fn a_reader_that_became_the_owner_serves_its_own_text() {
        // rhY 2026-12-26 (issue #20): reading an external owner leaves the hint
        // conversion's property on the reader's window. When the reader later
        // owns the selection - the session's text - that leftover must not mark
        // its own clipboard as a password manager's: it serves its own text,
        // and an external reader sees that text, not the stale mark.
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let (owner, stop_owner, ready_owner) =
            spawn_password_owner(xserver.display.clone(), false, b"hunter2");
        wait_for_owner(&ready_owner);
        let display = xserver.display.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let seen = ready.clone();
        // The reader, as the product's worker is: read the external owner (the
        // hint conversion leaves its mark on this window), claim the selection
        // with our text, then pump and serve requests like the worker does.
        let reader = std::thread::spawn(move || {
            let mut backend = Backend::new(Some(&display));
            assert_eq!(
                backend.get_text().unwrap().as_deref(),
                Some("hunter2"),
                "the reader reads the external owner's text"
            );
            backend.set_text("mine").unwrap();
            seen.store(true, Ordering::Relaxed);
            while !flag.load(Ordering::Relaxed) {
                let Some(conn) = backend.conn.as_mut() else {
                    break;
                };
                // SAFETY: conn.dpy is this thread's own live connection; the
                // call only reads its transport fd.
                let fd = unsafe { ffi::XConnectionNumber(conn.dpy) };
                let mut pf = ffi::PollFd {
                    fd,
                    events: ffi::POLLIN,
                    revents: 0,
                };
                // SAFETY: pf is one local PollFd, matching the count of 1.
                let ready_now = unsafe { ffi::poll(&mut pf, 1, 25) };
                if ready_now < 0 {
                    break;
                }
                if ready_now == 0 {
                    continue;
                }
                // SAFETY: conn.dpy is live and used by this thread only.
                while unsafe { ffi::XPending(conn.dpy) } > 0 {
                    let mut buf = [0u64; 24];
                    // SAFETY: conn.dpy is this thread's live connection and
                    // `buf.as_mut_ptr()` points to a local buffer that lives
                    // for the call.
                    unsafe {
                        ffi::XNextEvent(conn.dpy, buf.as_mut_ptr() as *mut raw::c_void);
                    }
                    // SAFETY: XNextEvent filled buf; every XEvent starts with
                    // its int type, and a [u64; 24] is aligned for it.
                    let event_type = unsafe { *(buf.as_ptr() as *const raw::c_int) };
                    if event_type == ffi::SELECTION_REQUEST {
                        serve_selection_request(conn, backend.text.as_deref(), &buf);
                    }
                }
            }
        });
        wait_for_owner(&ready);
        // The rk9_clip shape: a fresh reader - a different window, as on the
        // host - must see the owner's text, not the mark the owner left on its
        // own window while reading the external owner.
        let mut outsider = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(
            outsider.get_text().unwrap().as_deref(),
            Some("mine"),
            "an external reader sees the owner's text, not its stale mark"
        );
        stop.store(true, Ordering::Relaxed);
        reader.join().unwrap();
        stop_owner.store(true, Ordering::Relaxed);
        owner.join().unwrap();
    }

    #[test]
    fn a_slow_hint_answer_does_not_stall_the_reader() {
        // The hint ask is capped at HINT_TIMEOUT: an owner that answers the
        // hint late (past the cap) must not hold the worker - the text request
        // proceeds without the hint and the text still arrives.
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let (owner, stop, ready) = spawn_password_owner(xserver.display.clone(), true, b"secret");
        wait_for_owner(&ready);
        let mut reader = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        assert_eq!(
            reader.get_text().unwrap().as_deref(),
            Some("hunter2"),
            "the hint answer is capped at HINT_TIMEOUT; the text request proceeds without it"
        );
        stop.store(true, Ordering::Relaxed);
        owner.join().unwrap();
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

    /// Ask `owner`'s clipboard which formats it offers, as GTK, Qt and the
    /// browsers do before they paste, while `serve` keeps the owner answering.
    fn offered_targets(display: &str, mut serve: impl FnMut()) -> Vec<ffi::Atom> {
        let asker = Conn::open(Some(display)).unwrap();
        let targets = intern(asker.dpy, "TARGETS");
        // SAFETY: asker.dpy is live and owns the window and the atoms.
        unsafe {
            ffi::XConvertSelection(
                asker.dpy,
                asker.clipboard,
                targets,
                targets,
                asker.window,
                ffi::CURRENT_TIME,
            );
            ffi::XFlush(asker.dpy);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            serve();
            // SAFETY: asker.dpy is live; buf has an XEvent's size.
            while unsafe { ffi::XPending(asker.dpy) } > 0 {
                let mut buf = [0u64; 24];
                // SAFETY: see above.
                unsafe { ffi::XNextEvent(asker.dpy, buf.as_mut_ptr() as *mut raw::c_void) };
                // SAFETY: every XEvent starts with its type.
                if unsafe { *(buf.as_ptr() as *const raw::c_int) } != ffi::SELECTION_NOTIFY {
                    continue;
                }
                // SAFETY: the type says it is a SelectionNotify.
                let notify = unsafe { &*(buf.as_ptr() as *const ffi::SelectionEvent) };
                if notify.property == 0 {
                    return Vec::new();
                }
                let (mut kind, mut format, mut n, mut after) = (0, 0, 0, 0);
                let mut data: *mut raw::c_uchar = std::ptr::null_mut();
                // SAFETY: every output is an initialized local; format 32
                // items are C longs, copied out before XFree.
                unsafe {
                    ffi::XGetWindowProperty(
                        asker.dpy,
                        asker.window,
                        notify.property,
                        0,
                        1024,
                        0,
                        ffi::ANY_PROPERTY_TYPE,
                        &mut kind,
                        &mut format,
                        &mut n,
                        &mut after,
                        &mut data,
                    );
                    assert_eq!((kind, format), (ffi::XA_ATOM, 32));
                    let list = std::slice::from_raw_parts(data as *const ffi::Atom, n as usize);
                    let list = list.to_vec();
                    ffi::XFree(data as *mut raw::c_void);
                    return list;
                }
            }
        }
        panic!("the clipboard owner never answered TARGETS");
    }

    /// rhY, 24 December 2026: the text arrived on the other computer, and no
    /// program could paste it, because nobody answered TARGETS.
    #[test]
    fn programs_are_told_that_the_clipboard_holds_text() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut clip = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        clip.set_text("from the laptop").unwrap();
        let offered = offered_targets(&xserver.display, || {
            let _ = clip.get_text();
        });
        let conn = TestConn::open(&xserver.display).unwrap();
        for name in ["TARGETS", "UTF8_STRING", "text/plain;charset=utf-8"] {
            let atom = intern(conn.dpy, name);
            assert!(offered.contains(&atom), "{name} is not offered");
        }
    }

    /// The end of a session frees only what the session still owns: a copy
    /// made by another program in the meantime stays.
    #[test]
    fn the_end_of_a_session_leaves_a_newer_copy_alone() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let mut session = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        session.set_text("from the session").unwrap();
        let mut other = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        other.set_text("copied afterwards").unwrap();
        // One round trip, so the server has seen the newer owner.
        assert!(other.get_text().unwrap().is_some());
        drop(session);
        assert_eq!(
            other.get_text().unwrap().as_deref(),
            Some("copied afterwards")
        );
    }
}
