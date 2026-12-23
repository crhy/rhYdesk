//! Clipboard sync for one session (0.1.1, rhY 2026-12-18: copy and paste
//! between computers, granted with Allow control, on Linux and Windows).
//!
//! A worker thread owns the [`SessionClipboard`] for the session. Clipboard
//! calls can block (an X11 owner has [`PUMP_INTERVAL`]-scale latency and a
//! slow owner up to 1.5 s), so they never run on the session pump: the pump
//! hands the worker text that arrived from the peer ([`ClipboardSync::set_remote`])
//! and takes the local changes it saw ([`ClipboardSync::take_local_change`]).
//!
//! The worker polls the local clipboard every [`PUMP_INTERVAL`]. On X11 the
//! poll is also what serves paste requests while this session owns the
//! CLIPBOARD selection, so it never stops while the session lives. A text the
//! worker set from the peer is remembered and never reported back (no echo).
//! Local text up to [`CLIPBOARD_SYNC_MAX_BYTES`] (1 MB, chunked on the wire by
//! the transport) is reported; text beyond that stays local and sets the flag
//! [`ClipboardSync::take_too_large`] reads, so the session bar can note it
//! instead of the text vanishing silently (task rk3b step 6). Dropping the
//! sync stops the worker; the session-scoped release then frees the selection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{ClipboardGrant, SessionClipboard, SessionError, PUMP_INTERVAL};

/// The largest clipboard text one sync reports: the total bound of a chunked
/// send (task rk3b step 6, issue #20) - the transport splits it into several
/// messages of 60 KB each. Larger texts stay local and set the too-large flag.
pub const CLIPBOARD_SYNC_MAX_BYTES: usize = 1 << 20;

/// Back-off after the platform clipboard could not be opened (no display).
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// The clipboard worker of one session.
pub struct ClipboardSync {
    remote_tx: Sender<String>,
    changes_rx: Receiver<String>,
    too_large: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ClipboardSync {
    /// Start the worker. `display` is the X11 display (`None` = `$DISPLAY`);
    /// Windows ignores it.
    pub fn start(display: Option<String>) -> Self {
        let (remote_tx, remote_rx) = mpsc::channel::<String>();
        let (changes_tx, changes_rx) = mpsc::channel::<String>();
        let too_large = Arc::new(AtomicBool::new(false));
        let too_large_worker = Arc::clone(&too_large);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("rhydesk-clipboard".into())
            .spawn(move || {
                worker(
                    display,
                    &remote_rx,
                    &changes_tx,
                    &too_large_worker,
                    &worker_stop,
                )
            })
            .ok();
        Self {
            remote_tx,
            changes_rx,
            too_large,
            stop,
            handle,
        }
    }

    /// Text the peer copied: put it on the local clipboard.
    pub fn set_remote(&self, text: String) {
        let _ = self.remote_tx.send(text);
    }

    /// The newest local clipboard change since the last call, if any.
    pub fn take_local_change(&self) -> Option<String> {
        let mut latest = None;
        while let Ok(text) = self.changes_rx.try_recv() {
            latest = Some(text);
        }
        latest
    }

    /// Whether a local copy arrived since the last call that is too large to
    /// sync (over [`CLIPBOARD_SYNC_MAX_BYTES`]); read and clear, so the session
    /// bar can note it once per copy (task rk3b step 6).
    pub fn take_too_large(&self) -> bool {
        self.too_large.swap(false, Ordering::Relaxed)
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn open(display: Option<&str>) -> SessionClipboard {
    #[cfg(target_os = "windows")]
    {
        let _ = display;
        SessionClipboard::new(ClipboardGrant::Granted)
    }
    #[cfg(not(target_os = "windows"))]
    {
        SessionClipboard::new(display, ClipboardGrant::Granted)
    }
}

fn worker(
    display: Option<String>,
    remote_rx: &Receiver<String>,
    changes_tx: &Sender<String>,
    too_large: &AtomicBool,
    stop: &AtomicBool,
) {
    let mut clip = open(display.as_deref());
    // The text both sides already agree on: what the worker last set from the
    // peer or last reported. Seeded with the clipboard as the session found
    // it, so starting a session does not push whatever was copied earlier.
    let mut known: Option<String> = clip.get_text().ok().flatten();
    while !stop.load(Ordering::Relaxed) {
        loop {
            match remote_rx.try_recv() {
                Ok(text) => {
                    if clip.set_text(&text).is_ok() {
                        known = Some(text);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let probed = clip.get_text();
        match probed {
            Ok(Some(text)) => {
                if known.as_deref() != Some(text.as_str()) {
                    known = Some(text.clone());
                    if text.len() > CLIPBOARD_SYNC_MAX_BYTES {
                        // Too large to sync in all: flag it so the session bar
                        // can note it, rather than dropping the copy silently.
                        too_large.store(true, Ordering::Relaxed);
                    } else if changes_tx.send(text).is_err() {
                        return;
                    }
                }
            }
            Ok(None) => {}
            Err(SessionError::TooLarge) => {
                // The clipboard holds text over the 1 MB bound: too large to
                // sync in all. Flag it so the session bar can note it instead
                // of the copy vanishing silently (task rk3b step 6).
                too_large.store(true, Ordering::Relaxed);
            }
            Err(_) => {
                // No display yet, or the clipboard is busy: try again later.
                sleep_unless_stopped(RETRY_INTERVAL, stop);
                continue;
            }
        }
        sleep_unless_stopped(PUMP_INTERVAL, stop);
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(step);
        waited += step;
    }
}

#[cfg(all(test, unix, not(target_os = "android")))]
mod tests {
    use super::*;
    use crate::ffi;
    use crate::xvfb::{self, TestConn};
    use std::os::raw;
    use std::time::Instant;

    fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Text from the peer lands on the host clipboard where any program can
    /// paste it, and a local copy is reported once - never echoed back.
    #[test]
    fn remote_text_is_pasteable_and_local_copies_are_reported_once() {
        xvfb::init_x_threads();
        let Some(xserver) = xvfb::Xvfb::start() else {
            assert!(
                std::env::var_os("RHYDESK_REQUIRE_XVFB").is_none(),
                "RHYDESK_REQUIRE_XVFB is set but Xvfb could not start"
            );
            eprintln!("skipping: no Xvfb");
            return;
        };
        let sync = ClipboardSync::start(Some(xserver.display.clone()));
        // Let the worker take the (empty) starting clipboard.
        std::thread::sleep(PUMP_INTERVAL * 2);

        // Peer -> host: another program on the host pastes the text.
        sync.set_remote("from the laptop".to_string());
        let mut other = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        let pasted = wait_for("the remote text on the host clipboard", || {
            other
                .get_text()
                .ok()
                .flatten()
                .filter(|text| text == "from the laptop")
        });
        assert_eq!(pasted, "from the laptop");
        // ...and it is not reported back to the peer.
        std::thread::sleep(PUMP_INTERVAL * 3);
        assert_eq!(sync.take_local_change(), None);

        // Host -> peer: a program on the host copies new text.
        other.set_text("copied on the host").unwrap();
        let reported = wait_for("the local copy", || {
            // Keep `other` serving the selection while the worker reads it.
            let _ = other.get_text();
            sync.take_local_change()
        });
        assert_eq!(reported, "copied on the host");
    }

    /// A raw selection owner on its own connection: owns CLIPBOARD, serves
    /// UTF8_STRING with `utf8` and, when `hint` is given, the
    /// `x-kde-passwordManagerHint` target with it (otherwise answers the hint
    /// ask with property 0). `ready` is set once ownership is claimed; `stop`
    /// ends the serve loop so the test joins the thread.
    fn spawn_raw_owner(
        display: String,
        utf8: Vec<u8>,
        hint: Option<Vec<u8>>,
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
            let clipboard = intern_atom(conn.dpy, "CLIPBOARD");
            let utf8_atom = intern_atom(conn.dpy, "UTF8_STRING");
            let hint_atom = intern_atom(conn.dpy, "x-kde-passwordManagerHint");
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
                    let value: Option<&[u8]> = if req.target == hint_atom {
                        hint.as_deref()
                    } else if req.target == utf8_atom {
                        Some(utf8.as_slice())
                    } else {
                        None
                    };
                    let property = if req.property != 0 {
                        req.property
                    } else {
                        req.target
                    };
                    if let Some(bytes) = value {
                        // SAFETY: conn.dpy is live and bytes is a slice of
                        // exactly the length passed, which Xlib copies.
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
                    }
                    let notify_property = value.map(|_| property).unwrap_or(0);
                    let notify = ffi::SelectionEvent::selection_notify(
                        conn.dpy,
                        req.requestor,
                        req.selection,
                        req.target,
                        notify_property,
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

    fn intern_atom(dpy: *mut ffi::Display, name: &str) -> ffi::Atom {
        let c = std::ffi::CString::new(name).expect("atom name is a static string");
        // SAFETY: dpy is the owner thread's live connection and `c.as_ptr()`
        // points to a NUL-terminated string that lives for the whole call;
        // only_copy=0 means Xlib does not retain it.
        unsafe { ffi::XInternAtom(dpy, c.as_ptr(), 0) }
    }

    /// Wait (bounded spin) until the owner claims the selection.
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
    fn oversized_local_text_stays_local() {
        xvfb::init_x_threads();
        let Some(xserver) = xvfb::Xvfb::start() else {
            assert!(std::env::var_os("RHYDESK_REQUIRE_XVFB").is_none());
            return;
        };
        let sync = ClipboardSync::start(Some(xserver.display.clone()));
        std::thread::sleep(PUMP_INTERVAL * 2);
        // The seam refuses text over the 1 MB bound, so the oversized copy is
        // put on the selection by a raw owner: the worker reads it, finds it
        // over the bound, and flags it instead of dropping it silently.
        let (owner, stop, ready) = spawn_raw_owner(
            xserver.display.clone(),
            vec![b'x'; CLIPBOARD_SYNC_MAX_BYTES + 1],
            None,
        );
        wait_for_owner(&ready);
        wait_for("the too-large flag", || sync.take_too_large().then_some(()));
        assert_eq!(
            sync.take_local_change(),
            None,
            "oversized text is not reported as a change"
        );
        stop.store(true, Ordering::Relaxed);
        owner.join().unwrap();
    }

    #[test]
    fn text_between_the_old_bound_and_the_total_is_reported() {
        // Task rk3b step 6: a copy over the old 60 KB single-message bound but
        // within the 1 MB total rides the wire chunked, so the worker reports
        // it like any other copy.
        xvfb::init_x_threads();
        let Some(xserver) = xvfb::Xvfb::start() else {
            assert!(std::env::var_os("RHYDESK_REQUIRE_XVFB").is_none());
            return;
        };
        let sync = ClipboardSync::start(Some(xserver.display.clone()));
        std::thread::sleep(PUMP_INTERVAL * 2);
        let text = "y".repeat(100 * 1024);
        let mut other = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        other.set_text(&text).unwrap();
        let reported = wait_for("the large local copy", || {
            let _ = other.get_text();
            sync.take_local_change()
        });
        assert_eq!(reported, text);
        assert!(!sync.take_too_large());
    }
}
