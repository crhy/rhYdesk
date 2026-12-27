//! X11 backend: XTEST injection and pointer query through raw libX11/libXtst.
//!
//! The injection approach follows RustDesk's enigo (button numbers, scroll
//! semantics and key set adapted from `libs/enigo/src/linux/xdo.rs` @
//! c8fcee54fa301850cbe22190e0c2dc38ba4f67bf, AGPL-3.0); the raw-extern style
//! follows RustDesk's `libs/scrap/src/x11/ffi.rs` @ the same commit.

use std::os::raw;

use super::Backend;
use crate::ffi;
use crate::{Result, SessionError};

/// Injects into one X11 display. The daemon keeps one controller behind its
/// session mutex, so a single thread injects through it at a time; the capture
/// thread opens its own display and never shares a connection (see the `Send`
/// impl below).
pub struct X11Backend {
    dpy: *mut ffi::Display,
    screen: raw::c_int,
    root: ffi::Window,
}

// SAFETY: the daemon serializes the one controller behind a mutex, so only one
// thread is inside a backend at a time; `init_x_threads` guards Xlib's
// process-wide state; the capture thread opens its own `Display` and never
// shares this pointer. Moving a backend between threads therefore never runs
// two Xlib calls on one connection concurrently.
unsafe impl Send for X11Backend {}

impl X11Backend {
    /// Open a display: `None` uses `$DISPLAY`, `Some(name)` opens that display
    /// explicitly (tests use a private Xvfb name and never `$DISPLAY`).
    pub fn open(display: Option<&str>) -> Result<Self> {
        let dpy = crate::open_display(display)?;
        let screen = unsafe {
            // SAFETY: dpy is a live display (open_display errors on null);
            // XDefaultScreen only reads the screen number.
            ffi::XDefaultScreen(dpy)
        };
        let root = unsafe {
            // SAFETY: dpy is the same live display; XDefaultRootWindow
            // returns its root window id.
            ffi::XDefaultRootWindow(dpy)
        };
        Ok(Self { dpy, screen, root })
    }

    /// The raw display pointer (for the session layer's clipboard sharing).
    pub fn display(&self) -> *mut ffi::Display {
        self.dpy
    }
}

impl Backend for X11Backend {
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<()> {
        unsafe {
            // SAFETY: self.dpy is the live connection this backend opened and
            // owns; XTestFakeMotionEvent and XFlush take no other state.
            ffi::XTestFakeMotionEvent(self.dpy, self.screen, x, y, 0);
            ffi::XFlush(self.dpy);
        }
        Ok(())
    }

    fn pointer_position(&mut self) -> Result<(i32, i32)> {
        let mut root = 0u64;
        let mut child = 0u64;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0u32;
        let ok = unsafe {
            // SAFETY: self.dpy and self.root are live (open set them from the
            // same display); every out-parameter is a valid &mut local.
            ffi::XQueryPointer(
                self.dpy,
                self.root,
                &mut root,
                &mut child,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            )
        };
        if ok == 0 {
            return Err(SessionError::Backend("XQueryPointer failed".into()));
        }
        Ok((root_x, root_y))
    }

    fn button_event(&mut self, button: u32, down: bool) -> Result<()> {
        unsafe {
            // SAFETY: self.dpy is the live connection this backend opened and
            // owns; XTestFakeButtonEvent and XFlush take no other state.
            ffi::XTestFakeButtonEvent(self.dpy, button, raw::c_int::from(down), 0);
            ffi::XFlush(self.dpy);
        }
        Ok(())
    }

    fn key_event(&mut self, keysym: u64, down: bool) -> Result<()> {
        let keycode = unsafe {
            // SAFETY: self.dpy is the live connection; XKeysymToKeycode only
            // reads the keymap and returns 0 when the keysym is unmapped.
            ffi::XKeysymToKeycode(self.dpy, keysym)
        };
        if keycode == 0 {
            return Err(SessionError::KeysymNotInKeymap(keysym));
        }
        unsafe {
            // SAFETY: self.dpy is the live connection this backend opened and
            // owns; the keycode came from the same display's keymap and the
            // XTest call takes no other state.
            ffi::XTestFakeKeyEvent(
                self.dpy,
                raw::c_uint::from(keycode),
                raw::c_int::from(down),
                0,
            );
            ffi::XFlush(self.dpy);
        }
        Ok(())
    }
}

impl Drop for X11Backend {
    fn drop(&mut self) {
        if !self.dpy.is_null() {
            unsafe {
                // SAFETY: the guard above ensures dpy is non-null; this Drop
                // runs once and closes the connection this backend opened.
                ffi::XCloseDisplay(self.dpy);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{InputController, Key, MouseButton};
    use crate::xvfb::{
        self, TestConn, TestWindow, BUTTON_PRESS, BUTTON_RELEASE, KEY_PRESS, KEY_RELEASE,
    };

    /// A backend on a private Xvfb, the reader connection and the focused
    /// window. `None` (skip) when Xvfb is not installed.
    ///
    /// Fields drop top to bottom, so the server is declared last: every X
    /// connection closes while the server is still alive.
    struct Setup {
        input: InputController<X11Backend>,
        conn: TestConn,
        window: TestWindow,
        _server: xvfb::Xvfb,
    }

    fn xvfb_setup() -> Option<Setup> {
        let server = xvfb::Xvfb::start()?;
        let conn = TestConn::open(&server.display)?;
        let window = TestWindow::new(&conn);
        let backend = X11Backend::open(Some(&server.display)).ok()?;
        Some(Setup {
            input: InputController::new(backend),
            _server: server,
            conn,
            window,
        })
    }
    #[test]
    fn pointer_move_to_reads_back_via_query_pointer() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(123, 456).unwrap();
        assert_eq!(setup.input.pointer_position().unwrap(), (123, 456));
        setup.input.move_to(0, 0).unwrap();
        assert_eq!(setup.input.pointer_position().unwrap(), (0, 0));
    }

    #[test]
    fn pointer_move_relative_follows_the_current_position() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.move_relative(50, -30).unwrap();
        assert_eq!(setup.input.pointer_position().unwrap(), (150, 70));
    }

    #[test]
    fn button_down_and_up_reach_the_window_under_the_pointer() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.button_down(MouseButton::Left).unwrap();
        let press = xvfb::next_event(&setup.conn);
        assert_eq!(press.event_type(), BUTTON_PRESS);
        assert_eq!(press.button().button, 1);
        assert_eq!(
            press.button().window,
            setup.window.window,
            "the click landed on the test window"
        );
        setup.input.button_up(MouseButton::Left).unwrap();
        let release = xvfb::next_event(&setup.conn);
        assert_eq!(release.event_type(), BUTTON_RELEASE);
        assert_eq!(release.button().button, 1);
        assert!(!xvfb::pending(&setup.conn));
    }

    #[test]
    fn click_sends_press_then_release() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.click(MouseButton::Right).unwrap();
        let press = xvfb::next_event(&setup.conn);
        assert_eq!(press.event_type(), BUTTON_PRESS);
        assert_eq!(press.button().button, 3);
        let release = xvfb::next_event(&setup.conn);
        assert_eq!(release.event_type(), BUTTON_RELEASE);
        assert_eq!(release.button().button, 3);
    }

    #[test]
    fn scroll_y_positive_sends_wheel_down_clicks() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.scroll_y(2).unwrap();
        for _ in 0..2 {
            let press = xvfb::next_event(&setup.conn);
            assert_eq!(press.event_type(), BUTTON_PRESS);
            assert_eq!(press.button().button, 5);
            let release = xvfb::next_event(&setup.conn);
            assert_eq!(release.event_type(), BUTTON_RELEASE);
            assert_eq!(release.button().button, 5);
        }
    }

    #[test]
    fn scroll_y_negative_sends_wheel_up_clicks() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.scroll_y(-1).unwrap();
        let press = xvfb::next_event(&setup.conn);
        assert_eq!(press.event_type(), BUTTON_PRESS);
        assert_eq!(press.button().button, 4);
        let release = xvfb::next_event(&setup.conn);
        assert_eq!(release.event_type(), BUTTON_RELEASE);
        assert_eq!(release.button().button, 4);
    }

    #[test]
    fn type_text_arrives_in_the_focused_window() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.type_text("Hi").unwrap();
        // 'H' is Shift + 'h': Shift press, 'h' press, 'h' release, Shift
        // release, then 'i' press and release.
        let mut typed = String::new();
        for _ in 0..6 {
            let ev = xvfb::next_event(&setup.conn);
            if ev.event_type() == KEY_PRESS {
                assert_eq!(
                    ev.key().window,
                    setup.window.window,
                    "the key went to the test window"
                );
                let (text, _keysym) = xvfb::lookup_string(&ev);
                typed.push_str(&text);
            }
        }
        assert_eq!(typed, "Hi");
    }

    #[test]
    fn held_shift_types_uppercase() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.key_down(Key::Shift).unwrap();
        setup.input.tap(Key::Char('a')).unwrap();
        setup.input.key_up(Key::Shift).unwrap();
        let mut uppercase = String::new();
        for _ in 0..4 {
            let ev = xvfb::next_event(&setup.conn);
            if ev.event_type() == KEY_PRESS {
                let (text, _keysym) = xvfb::lookup_string(&ev);
                uppercase.push_str(&text);
            }
        }
        assert_eq!(uppercase, "A");
    }

    /// The wire holds Shift (keysym 0xffe1), then text "A!a" arrives. The
    /// X11 window receives exactly "A!a": uppercase 'A' uses the wrap (Shift
    /// already held, wrap's release skipped), '!' is shifted punctuation
    /// (Shift held gives '!'), and lowercase 'a' has Shift released around it
    /// and restored so it arrives without Shift. No doubled or lost shift.
    #[test]
    fn held_shift_text_arrives_exactly() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.keysym_down(0xffe1).unwrap(); // Shift held from the wire
        setup.input.type_text("A!a").unwrap();
        setup.input.keysym_up(0xffe1).unwrap();
        let mut typed = String::new();
        while xvfb::pending(&setup.conn) {
            let ev = xvfb::next_event(&setup.conn);
            if ev.event_type() == KEY_PRESS {
                let (text, _keysym) = xvfb::lookup_string(&ev);
                typed.push_str(&text);
            }
        }
        assert_eq!(typed, "A!a");
    }

    /// A password-style test: a window that reads key events (not XIM text)
    /// receives "Pa$$W0rd!" typed with Shift held. Every character arrives
    /// with the right case and the right shifted punctuation.
    #[test]
    fn password_field_receives_shift_typed_password() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.keysym_down(0xffe1).unwrap();
        setup.input.type_text("Pa$$W0rd!").unwrap();
        setup.input.keysym_up(0xffe1).unwrap();
        let mut typed = String::new();
        while xvfb::pending(&setup.conn) {
            let ev = xvfb::next_event(&setup.conn);
            if ev.event_type() == KEY_PRESS {
                let (text, _keysym) = xvfb::lookup_string(&ev);
                typed.push_str(&text);
            }
        }
        assert_eq!(typed, "Pa$$W0rd!");
    }

    #[test]
    fn release_all_releases_held_keys_and_buttons_on_drop() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.move_to(100, 100).unwrap();
        setup.input.key_down(Key::Char('a')).unwrap();
        setup.input.button_down(MouseButton::Left).unwrap();
        // Transport loss: release everything.
        setup.input.release_all().unwrap();
        assert!(setup.input.held_keys().is_empty());
        assert!(setup.input.held_buttons().is_empty());
        let mut kinds = Vec::new();
        for _ in 0..4 {
            let ev = xvfb::next_event(&setup.conn);
            kinds.push(ev.event_type());
        }
        assert_eq!(
            kinds,
            vec![
                KEY_PRESS,      // 'a' down
                BUTTON_PRESS,   // Left down
                KEY_RELEASE,    // 'a' up (released by release_all)
                BUTTON_RELEASE, // Left up (released by release_all)
            ],
        );
    }

    #[test]
    fn release_all_clears_the_shift_wrap_so_later_text_is_lowercase() {
        let Some(mut setup) = xvfb_setup() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        setup.input.key_down(Key::Char('A')).unwrap();
        setup.input.release_all().unwrap();
        // A stuck wrap Shift would make the next 'a' arrive as 'A'.
        setup.input.tap(Key::Char('a')).unwrap();
        let mut last_press = String::new();
        for _ in 0..6 {
            let ev = xvfb::next_event(&setup.conn);
            if ev.event_type() == KEY_PRESS {
                let (text, _keysym) = xvfb::lookup_string(&ev);
                last_press = text;
            }
        }
        assert_eq!(last_press, "a");
    }

    #[test]
    fn keysyms_resolve_to_keycodes_on_xvfb() {
        let Some(xserver) = xvfb::Xvfb::start() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let backend = X11Backend::open(Some(&xserver.display)).unwrap();
        let keys = [
            Key::Char('a'),
            Key::Char('z'),
            Key::Char('1'),
            Key::Char('9'),
            Key::Char(' '),
            Key::Char('-'),
            Key::Char('.'),
            Key::Backspace,
            Key::Tab,
            Key::Return,
            Key::Escape,
            Key::Shift,
            Key::Control,
            Key::Alt,
            Key::Meta,
            Key::UpArrow,
            Key::DownArrow,
            Key::LeftArrow,
            Key::RightArrow,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Delete,
            Key::Insert,
            Key::F1,
            Key::F12,
        ];
        for key in keys {
            let keycode = unsafe {
                // SAFETY: backend.display() is the live private-Xvfb connection
                // this test holds under x_access; the call only reads the
                // keymap.
                ffi::XKeysymToKeycode(backend.display(), key.keysym())
            };
            assert_ne!(keycode, 0, "{key:?} has no keycode in the Xvfb keymap");
        }
    }

    /// The daemon moves one controller behind its session mutex (task rd22),
    /// so the backend must be `Send`; this pins that guarantee at compile time.
    #[test]
    fn x11_backend_is_send_for_the_daemon_session_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<X11Backend>();
    }
}
