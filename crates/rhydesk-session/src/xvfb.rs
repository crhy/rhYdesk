//! Private Xvfb displays and the X11 bindings the tests need.
//!
//! Every test that needs X spawns its own Xvfb on a free display number and
//! connects by explicit name; `$DISPLAY` is never read, so rhY's desktop is
//! never touched. Tests skip (return early) when Xvfb is not installed.
//!
//! These bindings exist only for tests: reading events back and focusing a
//! window is something production never does, so they stay out of
//! [`crate::ffi`] and out of the shipped crate.

use std::os::raw;
use std::process::{Child, Command, Stdio};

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
}

/// A private Xvfb server; killed and cleaned up when dropped.
pub struct Xvfb {
    child: Child,
    /// The display number, e.g. `91`.
    number: u32,
    /// The display name, e.g. `":91"`.
    pub display: String,
}

static CLAIMED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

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

fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

impl Xvfb {
    /// Start a private Xvfb on a free display number. `None` when Xvfb is not
    /// installed or no display number is free (the test then skips).
    pub fn start() -> Option<Xvfb> {
        let number = claim_display_number()?;
        let display = format!(":{number}");
        let child = Command::new("Xvfb")
            .arg(&display)
            .arg("-screen")
            .arg("0")
            .arg("1024x768x24")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // Wait until the display answers: the socket file appears first, then
        // XOpenDisplay succeeds. Bounded tight loop, no sleeps.
        let socket = socket_path(number);
        for _ in 0..1_000_000 {
            if socket.exists() {
                if let Some(dpy) = open_raw(&display) {
                    unsafe {
                        ffi::XCloseDisplay(dpy);
                    }
                    return Some(Xvfb {
                        child,
                        number,
                        display,
                    });
                }
            }
        }
        // Never came up: do not leak the display number.
        let _ = std::fs::remove_file(&socket);
        let _ = std::fs::remove_file(lock_path(number));
        None
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Xvfb is SIGKILLed and cannot clean up after itself, so remove its
        // socket and lock files here. Otherwise every test leaks them and the
        // display-number range fills up with dead numbers.
        let _ = std::fs::remove_file(socket_path(self.number));
        let _ = std::fs::remove_file(lock_path(self.number));
    }
}

fn claim_display_number() -> Option<u32> {
    let mut claimed = CLAIMED.lock().unwrap();
    for number in 90..=199u32 {
        if claimed.contains(&number) {
            continue;
        }
        let socket = socket_path(number);
        let lock = lock_path(number);
        if socket.exists() || lock.exists() {
            // Files here mean either a live server or a leftover from a crashed
            // one. The lock file names the server's PID, so a dead PID means
            // stale: clean it up and reuse the number. A live PID (the fleet's
            // :102, rhY's desktop) is never touched.
            match lock_pid(number) {
                Some(pid) if pid_alive(pid) => continue,
                _ => {
                    let _ = std::fs::remove_file(&socket);
                    let _ = std::fs::remove_file(&lock);
                }
            }
        }
        claimed.push(number);
        return Some(number);
    }
    None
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
                ffi::XCloseDisplay(self.dpy);
            }
        }
    }
}

pub fn open_raw(display: &str) -> Option<*mut ffi::Display> {
    let name = std::ffi::CString::new(display).ok()?;
    let dpy = unsafe { ffi::XOpenDisplay(name.as_ptr()) };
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
        let root = unsafe { ffi::XDefaultRootWindow(conn.dpy) };
        let window = unsafe { ffi::XCreateSimpleWindow(conn.dpy, root, 40, 40, 300, 200, 0, 0, 0) };
        let mask = KEY_PRESS_MASK | KEY_RELEASE_MASK | BUTTON_PRESS_MASK | BUTTON_RELEASE_MASK;
        unsafe {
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
        unsafe { *(self.0.as_ptr() as *const raw::c_int) }
    }
    pub fn key(&self) -> &KeyEvent {
        unsafe { &*(self.0.as_ptr() as *const KeyEvent) }
    }
    pub fn button(&self) -> &ButtonEvent {
        unsafe { &*(self.0.as_ptr() as *const ButtonEvent) }
    }
    fn as_ptr(&self) -> *mut raw::c_void {
        self.0.as_ptr() as *mut raw::c_void
    }
}

/// Block for the next event on the connection.
pub fn next_event(conn: &TestConn) -> RawEvent {
    let ev = RawEvent([0; 24]);
    unsafe {
        ffi::XNextEvent(conn.dpy, ev.as_ptr());
    }
    ev
}

/// True when at least one event is queued.
pub fn pending(conn: &TestConn) -> bool {
    unsafe { ffi::XPending(conn.dpy) > 0 }
}

/// XLookupString on a raw event: the text and keysym the server resolved.
pub fn lookup_string(ev: &RawEvent) -> (String, u64) {
    let mut buf = [0u8; 32];
    let mut keysym: ffi::KeySym = 0;
    let mut status = [0u64; 8];
    let count = unsafe {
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
