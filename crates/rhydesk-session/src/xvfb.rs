//! Private Xvfb displays and the X11 bindings the tests and the CLI's
//! end-to-end test need.
//!
//! Every test that needs X spawns its own Xvfb and connects by explicit name;
//! `$DISPLAY` is never read, so rhY's desktop is never touched. The server is
//! started with `-displayfd`: Xvfb picks a free display number itself (it walks
//! the numbers until one binds, skipping any whose socket a live server
//! answers, so parallel tests and other X servers can never collide) and
//! writes the number to the pipe only once it is ready to accept
//! connections. The test waits on that write instead of polling for a socket
//! file, so a server is never used while it is still starting. Tests skip
//! (return early) when Xvfb is not installed or never announces a display -
//! unless `RHYDESK_REQUIRE_XVFB=1` is set, where the same absence fails them
//! (docs/BUILDING.md "System packages").
//!
//! These bindings back this crate's tests and the CLI's end-to-end test, which
//! drives a real daemon and a real viewer against private Xvfb servers.
//! Production never calls them - reading events back and focusing a window is
//! not something a session does - so they live here rather than in
//! [`crate::ffi`].

use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::raw;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::ffi;

pub const KEY_PRESS: raw::c_int = 2;
pub const KEY_RELEASE: raw::c_int = 3;
pub const BUTTON_PRESS: raw::c_int = 4;
pub const BUTTON_RELEASE: raw::c_int = 5;

pub const KEY_PRESS_MASK: raw::c_long = 1;
pub const KEY_RELEASE_MASK: raw::c_long = 2;
pub const BUTTON_PRESS_MASK: raw::c_long = 4;
pub const BUTTON_RELEASE_MASK: raw::c_long = 8;

pub const REVERT_TO_PARENT: raw::c_int = 2;

/// Key event layout (Xlib.h); the fields the tests read.
#[repr(C)]
pub struct KeyEvent {
    pub event_type: raw::c_int,
    _pad0: raw::c_int,
    pub serial: u64,
    pub send_event: raw::c_int,
    _pad1: raw::c_int,
    pub display: *mut ffi::Display,
    pub window: ffi::Window,
    pub root: ffi::Window,
    pub subwindow: ffi::Window,
    pub time: ffi::Time,
    pub x: raw::c_int,
    pub y: raw::c_int,
    pub x_root: raw::c_int,
    pub y_root: raw::c_int,
    pub state: raw::c_uint,
    pub keycode: raw::c_uchar,
    pub same_screen: raw::c_int,
}

/// Button event layout (Xlib.h); the fields the tests read.
#[repr(C)]
pub struct ButtonEvent {
    pub event_type: raw::c_int,
    _pad0: raw::c_int,
    pub serial: u64,
    pub send_event: raw::c_int,
    _pad1: raw::c_int,
    pub display: *mut ffi::Display,
    pub window: ffi::Window,
    pub root: ffi::Window,
    pub subwindow: ffi::Window,
    pub time: ffi::Time,
    pub x: raw::c_int,
    pub y: raw::c_int,
    pub x_root: raw::c_int,
    pub y_root: raw::c_int,
    pub state: raw::c_uint,
    pub button: raw::c_uint,
    pub same_screen: raw::c_int,
}

#[link(name = "X11")]
extern "C" {
    pub fn XSync(dpy: *mut ffi::Display, discard: raw::c_int);
    pub fn XSelectInput(
        dpy: *mut ffi::Display,
        w: ffi::Window,
        event_mask: raw::c_long,
    ) -> raw::c_int;
    pub fn XMapWindow(dpy: *mut ffi::Display, w: ffi::Window) -> raw::c_int;
    pub fn XSetInputFocus(
        dpy: *mut ffi::Display,
        w: ffi::Window,
        revert_to: raw::c_int,
        time: ffi::Time,
    ) -> raw::c_int;
    // XLookupString is exported by libX11 but absent from this system's
    // Xlib.h; the signature is the stable public one. `status` may be a
    // zeroed buffer (XComposeStatus is opaque).
    pub fn XLookupString(
        event: *mut raw::c_void,
        buffer_return: *mut raw::c_char,
        bytes_buffer: raw::c_int,
        keysym_return: *mut ffi::KeySym,
        status_in_out: *mut raw::c_void,
    ) -> raw::c_int;
    // Drawing for the capture tests' known pattern (Xlib.h).
    fn XCreateGC(
        dpy: *mut ffi::Display,
        d: ffi::Window,
        mask: raw::c_ulong,
        values: *mut raw::c_void,
    ) -> *mut raw::c_void;
    fn XSetForeground(
        dpy: *mut ffi::Display,
        gc: *mut raw::c_void,
        foreground: raw::c_ulong,
    ) -> raw::c_int;
    fn XFillRectangle(
        dpy: *mut ffi::Display,
        d: ffi::Window,
        gc: *mut raw::c_void,
        x: raw::c_int,
        y: raw::c_int,
        width: raw::c_uint,
        height: raw::c_uint,
    ) -> raw::c_int;
    fn XFreeGC(dpy: *mut ffi::Display, gc: *mut raw::c_void) -> raw::c_int;
}

/// Fill a rectangle on the root window with an X color (0xRRGGBB) and make
/// it visible; the capture and end-to-end tests draw their known pattern
/// with this.
pub fn fill_rect(conn: &TestConn, x: i32, y: i32, width: u32, height: u32, rgb: u32) {
    unsafe {
        // SAFETY: conn.dpy is a live connection the test opened; the GC is
        // created and freed within this block and every drawing call takes
        // only valid arguments from it.
        let root = ffi::XDefaultRootWindow(conn.dpy);
        let gc = XCreateGC(conn.dpy, root, 0, std::ptr::null_mut());
        XSetForeground(conn.dpy, gc, rgb as raw::c_ulong);
        XFillRectangle(conn.dpy, root, gc, x, y, width, height);
        XFreeGC(conn.dpy, gc);
        XSync(conn.dpy, 0);
    }
}

/// How long `start` waits for Xvfb to announce its display. The announcement
/// normally arrives within a fraction of a second; the bound only fires when
/// the server is broken or the machine is wedged.
const START_TIMEOUT: Duration = Duration::from_secs(10);

extern "C" {
    // pipe(2): the displayfd channel between the test and the Xvfb child.
    fn pipe(fds: *mut raw::c_int) -> raw::c_int;
}

/// The production Xlib thread initializer, re-exported for the tests (see
/// [`crate::ffi::init_x_threads`]).
pub use crate::ffi::init_x_threads;

static X_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Xlib is single-threaded by contract (the session keeps one thread on the
/// controller, see [`crate::input::x11`]), but `cargo test` runs tests in
/// parallel threads, so two tests can be inside Xlib at once. That races and
/// corrupts Xlib's heap - glibc aborts with a corrupted tcache, or a thread
/// segfaults in free - even though [`init_x_threads`] reduces the internal
/// races. Holding this lock for the whole of an X test serializes every Xlib
/// call, so only one test is ever inside Xlib. Poisoning is recovered so one
/// panicking test cannot cascade into the rest.
pub fn x_access() -> std::sync::MutexGuard<'static, ()> {
    X_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A private Xvfb server; killed and cleaned up when dropped.
pub struct Xvfb {
    child: Child,
    /// The display number, e.g. `91`.
    number: u32,
    /// The display name, e.g. `":91"`.
    pub display: String,
    /// The [`x_access`] guard [`Xvfb::start`] took, held until the server
    /// drops so the whole test is the only one inside Xlib. `None` when
    /// [`Xvfb::start_unlocked`] left the caller holding the lock itself.
    _access: Option<std::sync::MutexGuard<'static, ()>>,
}

fn socket_path(number: u32) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/.X11-unix/X{number}"))
}

fn lock_path(number: u32) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/.X{number}-lock"))
}

/// The server PID recorded in the display's lock file, if there is one.
fn lock_pid(number: u32) -> Option<u32> {
    std::fs::read_to_string(lock_path(number))
        .ok()?
        .trim()
        .parse()
        .ok()
}

impl Xvfb {
    /// Start a private Xvfb, taking [`x_access`] for the whole test: the guard
    /// is held until the server drops, so no other test is inside Xlib
    /// meanwhile. `None` when Xvfb is not installed or the server never
    /// announces a display (the test then skips) - unless
    /// `RHYDESK_REQUIRE_XVFB=1` is set, where the absence fails the test.
    pub fn start() -> Option<Xvfb> {
        Self::spawn(Some(x_access()), 1024, 768)
    }

    /// Start a private Xvfb without taking [`x_access`]. A test that drives two
    /// displays at once cannot take the process lock twice, so it holds
    /// [`x_access`] itself for the whole test and starts each server with this.
    /// The same `RHYDESK_REQUIRE_XVFB=1` rule applies as in [`Xvfb::start`].
    pub fn start_unlocked() -> Option<Xvfb> {
        Self::spawn(None, 1024, 768)
    }

    /// As [`Xvfb::start`], on a screen of `width` x `height` (task tr2's
    /// 1080p/1440p capture bench): the same skip-or-fail rule applies.
    pub fn start_at(width: u32, height: u32) -> Option<Xvfb> {
        Self::spawn(Some(x_access()), width, height)
    }

    /// As [`Xvfb::start_unlocked`], on a screen of `width` x `height`.
    pub fn start_unlocked_at(width: u32, height: u32) -> Option<Xvfb> {
        Self::spawn(None, width, height)
    }

    fn spawn(
        access: Option<std::sync::MutexGuard<'static, ()>>,
        width: u32,
        height: u32,
    ) -> Option<Xvfb> {
        init_x_threads();
        let mut fds: [raw::c_int; 2] = [0; 2];
        if unsafe {
            // SAFETY: fds is a valid [c_int; 2] owned by this scope; pipe(2)
            // writes two file descriptors into it and returns 0 on success.
            pipe(fds.as_mut_ptr())
        } != 0
        {
            return missing("pipe(2) failed");
        }
        // The write end becomes the child's stdin: Xvfb writes the display
        // number to fd 0 once it is ready to accept connections. Xvfb picks
        // the number itself, so parallel tests and other X servers can never
        // collide on a display.
        //
        // -noreset: by default Xvfb tears itself down when its last client
        // disconnects, and a client whose connect lands in the same epoll
        // batch as that disconnect is accepted and then killed before its
        // setup request is read, so the next XOpenDisplay only sees EOF.
        // Tests here close one connection and open another back to back;
        // -noreset keeps the server serving. The tests' assertions do not
        // depend on the reset - selection ownership is released when the
        // client disconnects either way.
        let stdin_file = unsafe {
            // SAFETY: pipe(2) succeeded above, so fds[1] is a valid write-end
            // fd owned by this scope; ownership transfers to the child's
            // stdin, which is the displayfd channel.
            std::fs::File::from_raw_fd(fds[1])
        };
        let child = Command::new("Xvfb")
            .arg("-displayfd")
            .arg("0")
            .arg("-noreset")
            .arg("-screen")
            .arg("0")
            .arg(format!("{width}x{height}x24"))
            .stdin(Stdio::from(stdin_file))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(_) => return missing("Xvfb could not be started (is it installed?)"),
        };
        let mut announced = unsafe {
            // SAFETY: pipe(2) succeeded, so fds[0] is a valid read-end fd;
            // ownership transfers to this File for the announcement read.
            std::fs::File::from_raw_fd(fds[0])
        };
        match read_announced_display(&mut announced) {
            Some(number) => Some(Xvfb {
                child,
                number,
                display: format!(":{number}"),
                _access: access,
            }),
            None => {
                // Never came up: kill it so neither the server nor its display
                // number leaks.
                let _ = child.kill();
                let _ = child.wait();
                missing("the X server never announced a display")
            }
        }
    }
}

/// CI sets `RHYDESK_REQUIRE_XVFB=1` so a missing X server fails the X11 tests
/// instead of skipping them (docs/BUILDING.md): a run that silently skips every
/// X test is not a green run.
fn xvfb_required() -> bool {
    std::env::var("RHYDESK_REQUIRE_XVFB")
        .ok()
        .as_deref()
        .is_some_and(|value| value == "1")
}

/// The skip-or-fail decision every `None` path of [`Xvfb::spawn`] goes
/// through: skip by default, fail when CI requires Xvfb.
fn missing(reason: &str) -> Option<Xvfb> {
    if xvfb_required() {
        panic!("RHYDESK_REQUIRE_XVFB=1 needs Xvfb, but {reason}");
    }
    None
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Xvfb is SIGKILLed and cannot clean up after itself, so remove its
        // socket and lock files here - but only while they still name our
        // server: the moment it dies its display number is free again, and a
        // server that claimed it since must keep its own files. -displayfd
        // puts the server in nolock mode, so there is normally no lock file
        // and nothing is removed; the stale socket path is harmless - the
        // next -displayfd server unlinks and rebinds it, and a live server's
        // socket is never stolen from (its number is skipped).
        if lock_pid(self.number) == Some(self.child.id()) {
            let _ = std::fs::remove_file(socket_path(self.number));
            let _ = std::fs::remove_file(lock_path(self.number));
        }
    }
}

/// Read the display number Xvfb announces on the pipe. The write happens when
/// the server is ready to accept connections, so an announced number means the
/// display answers; `None` on timeout, server death, or garbage.
fn read_announced_display(announced: &mut std::fs::File) -> Option<u32> {
    let deadline = Instant::now() + START_TIMEOUT;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16];
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let mut pf = ffi::PollFd {
            fd: announced.as_raw_fd(),
            events: ffi::POLLIN,
            revents: 0,
        };
        let ready = unsafe {
            // SAFETY: pf is a live PollFd owned by this scope; poll reads
            // exactly one entry, as told.
            ffi::poll(&mut pf, 1, 250)
        };
        if ready < 0 {
            return None;
        }
        if ready == 0 {
            continue;
        }
        let read = match announced.read(&mut chunk) {
            Ok(0) => return None, // the server died before announcing
            Ok(n) => n,
            Err(_) => return None,
        };
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.contains(&b'\n') {
            break;
        }
        if bytes.len() > chunk.len() {
            return None; // not a display number
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let number = text
        .split('\n')
        .next()?
        .trim()
        .trim_start_matches(':')
        .parse()
        .ok()?;
    Some(number)
}

/// A test-owned X connection, closed on drop.
pub struct TestConn {
    pub dpy: *mut ffi::Display,
}

impl TestConn {
    pub fn open(display: &str) -> Option<TestConn> {
        let dpy = open_raw(display)?;
        Some(TestConn { dpy })
    }
}

impl Drop for TestConn {
    fn drop(&mut self) {
        if !self.dpy.is_null() {
            unsafe {
                // SAFETY: the guard above ensures dpy is non-null and this
                // Drop runs once; the connection was opened by open_raw and
                // is not shared.
                ffi::XCloseDisplay(self.dpy);
            }
        }
    }
}

pub fn open_raw(display: &str) -> Option<*mut ffi::Display> {
    let name = std::ffi::CString::new(display).ok()?;
    let dpy = unsafe {
        // SAFETY: name is a live CString owned by this scope and outlives the
        // call; XOpenDisplay copies the name.
        ffi::XOpenDisplay(name.as_ptr())
    };
    if dpy.is_null() {
        None
    } else {
        Some(dpy)
    }
}

/// A mapped, focused test window that receives key and button events.
pub struct TestWindow {
    pub window: ffi::Window,
}

impl TestWindow {
    pub fn new(conn: &TestConn) -> TestWindow {
        let root = unsafe {
            // SAFETY: conn.dpy is a live connection the test opened under
            // x_access; XDefaultRootWindow only reads the screen.
            ffi::XDefaultRootWindow(conn.dpy)
        };
        let window = unsafe {
            // SAFETY: root came from the same live connection; the window is
            // created on it with valid geometry.
            ffi::XCreateSimpleWindow(conn.dpy, root, 40, 40, 300, 200, 0, 0, 0)
        };
        let mask = KEY_PRESS_MASK | KEY_RELEASE_MASK | BUTTON_PRESS_MASK | BUTTON_RELEASE_MASK;
        unsafe {
            // SAFETY: window was just created on the same live connection and
            // the test holds x_access, so no other thread is inside Xlib.
            XSelectInput(conn.dpy, window, mask);
            XMapWindow(conn.dpy, window);
            XSync(conn.dpy, 0);
            XSetInputFocus(conn.dpy, window, REVERT_TO_PARENT, ffi::CURRENT_TIME);
            XSync(conn.dpy, 0);
        }
        TestWindow { window }
    }
}

/// One raw XEvent (the 192-byte union), parsed on demand.
pub struct RawEvent([u64; 24]);

impl RawEvent {
    pub fn event_type(&self) -> raw::c_int {
        unsafe {
            // SAFETY: self.0 is a valid RawEvent buffer that next_event filled
            // via XNextEvent; the first 4 bytes are the event type field of
            // the XEvent union (repr(C) layout, Xlib.h).
            *(self.0.as_ptr() as *const raw::c_int)
        }
    }
    pub fn key(&self) -> &KeyEvent {
        unsafe {
            // SAFETY: as in event_type: the buffer came from XNextEvent into
            // a valid union, KeyEvent matches the repr(C) layout of the
            // union's key-event member, and the reference lives as long as
            // &self.
            &*(self.0.as_ptr() as *const KeyEvent)
        }
    }
    pub fn button(&self) -> &ButtonEvent {
        unsafe {
            // SAFETY: as in key(): the buffer came from XNextEvent and
            // ButtonEvent matches the repr(C) layout of the union's
            // button-event member; the reference lives as long as &self.
            &*(self.0.as_ptr() as *const ButtonEvent)
        }
    }
    fn as_ptr(&self) -> *mut raw::c_void {
        self.0.as_ptr() as *mut raw::c_void
    }
}

/// Block for the next event on the connection.
pub fn next_event(conn: &TestConn) -> RawEvent {
    let ev = RawEvent([0; 24]);
    unsafe {
        // SAFETY: conn.dpy is a live connection the test opened under
        // x_access and ev.as_ptr() points at the 192-byte RawEvent buffer;
        // XNextEvent fills exactly that union.
        ffi::XNextEvent(conn.dpy, ev.as_ptr());
    }
    ev
}

/// True when at least one event is queued.
pub fn pending(conn: &TestConn) -> bool {
    unsafe {
        // SAFETY: conn.dpy is a live connection the test opened under
        // x_access; XPending only reads the event queue.
        ffi::XPending(conn.dpy) > 0
    }
}

/// XLookupString on a raw event: the text and keysym the server resolved.
pub fn lookup_string(ev: &RawEvent) -> (String, u64) {
    let mut buf = [0u8; 32];
    let mut keysym: ffi::KeySym = 0;
    let mut status = [0u64; 8];
    let count = unsafe {
        // SAFETY: ev.as_ptr() is the live RawEvent buffer, buf and status are
        // valid locals of the sizes told to the call, and the return value is
        // bounded by bytes_buffer so len stays within buf.
        XLookupString(
            ev.as_ptr(),
            buf.as_mut_ptr() as *mut raw::c_char,
            buf.len() as raw::c_int,
            &mut keysym,
            status.as_mut_ptr() as *mut raw::c_void,
        )
    };
    let len = if count > 0 {
        (count as usize).min(buf.len())
    } else {
        0
    };
    (String::from_utf8_lossy(&buf[..len]).into_owned(), keysym)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test that drives two displays at once cannot take the process lock
    /// twice, so it holds [`x_access`] itself and starts each server unlocked.
    #[test]
    fn two_displays_run_in_one_test_with_the_lock_held_by_the_test() {
        let _access = x_access();
        let Some(host) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let Some(viewer) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        assert_ne!(host.display, viewer.display);
        let host_conn = TestConn::open(&host.display).expect("the host display answers");
        let viewer_conn = TestConn::open(&viewer.display).expect("the viewer display answers");
        assert!(host_conn.dpy != viewer_conn.dpy);
    }
}
