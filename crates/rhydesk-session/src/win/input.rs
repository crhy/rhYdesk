//! Windows input injection (task rd29): `SendInput` with absolute pointer
//! moves, virtual-key codes and the Unicode path.
//!
//! Pointer moves normalise the wire coordinates over the virtual screen
//! ([`super::winmap::normalize_pointer`] with `MOUSEEVENTF_ABSOLUTE |
//! MOUSEEVENTF_VIRTUALDESK`), buttons become mouse-event flags (the scroll
//! buttons become wheel notches on the press only, Back/Forward become
//! XBUTTON events), and keys become VK codes typed by their hardware scan
//! code — extended-cluster keys carry `KEYEVENTF_SCANCEXTENDED`
//! ([`super::winmap::is_extended_key`]) — with Shift synthesised around
//! shifted punctuation, and `KEYEVENTF_UNICODE` for characters the VK table
//! does not cover (above-BMP characters as UTF-16 surrogate pairs, pressed
//! high-then-low and released low-then-high).
//!
//! UIPI is respected, never bypassed: a normal-user host cannot inject into
//! elevated windows or the secure desktop, and `SendInput` then delivers
//! fewer events than asked — this backend reports that honestly instead of
//! pretending (docs/WINDOWS.md). The mapping itself lives in [`super::winmap`]
//! and is tested on every platform's gate; this module only turns the results
//! into `SendInput` calls.

use std::os::raw;

use super::ffi;
use super::winmap::{
    button_to_input, keysym_to_input, normalize_pointer, vk_scan_flags, ButtonInput, KeyInput,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, VK_LSHIFT,
};
use crate::input::Backend;
use crate::{Result, SessionError};

/// Injects into the desktop through `SendInput`. The daemon keeps one
/// controller behind its session mutex, so a single thread injects through it
/// at a time (the same guarantee the X11 backend makes; see the `Send` impl
/// below).
pub struct WinInputBackend {
    /// The virtual screen the pointer coordinates are normalised over.
    screen: super::winmap::ScreenRect,
}

// SAFETY: the daemon serializes the one controller behind its session mutex,
// so only one thread is inside a backend at a time; `SendInput` is safe to
// call from any thread and keeps no per-connection state, so moving a backend
// between threads never runs two injections concurrently.
unsafe impl Send for WinInputBackend {}

impl WinInputBackend {
    /// Read the virtual screen (after making the process DPI aware) so pointer
    /// moves and reads agree on physical pixels.
    pub fn new() -> Result<Self> {
        let screen = super::capture::virtual_screen();
        if screen.width <= 0 || screen.height <= 0 {
            return Err(SessionError::Backend(
                "the virtual screen reports no size".into(),
            ));
        }
        Ok(Self { screen })
    }

    /// Send one event array; every event must be delivered or the call is an
    /// honest error (UIPI can block injection into higher-integrity windows).
    fn send(&self, events: &[ffi::INPUT]) -> Result<()> {
        let sent = unsafe {
            // SAFETY: `events` is a valid slice owned by the caller for the
            // duration of the call; SendInput copies the events before it
            // returns and only reads them.
            ffi::SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<ffi::INPUT>() as raw::c_int,
            )
        };
        if sent != events.len() as u32 {
            return Err(SessionError::Backend(format!(
                "SendInput delivered {sent} of {} events (UIPI may be blocking injection)",
                events.len()
            )));
        }
        Ok(())
    }

    /// One mouse event with the given data and flags.
    fn mouse(&self, mouse_data: u32, mouse_flags: u32) -> Result<()> {
        self.send(&[ffi::INPUT {
            kind: ffi::INPUT_MOUSE,
            body: ffi::INPUT_BODY {
                mouse: ffi::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouse_data,
                    mouse_flags,
                    time: 0,
                    extra_info: 0,
                },
            },
        }])
    }

    /// The scan code and `SendInput` flags that type `vk` as a real hardware
    /// key: the layout's scan code plus the extended-cluster flag when
    /// [`super::winmap::is_extended_key`] says so; the plain VK path when the
    /// layout has no key for it.
    fn vk_scan_and_flags(&self, vk: u16) -> (u16, u32) {
        let scan = unsafe {
            // SAFETY: `vk` is a plain integer; MapVirtualKeyW only reads it
            // and the map mode, keeps no state, and returns 0 on failure.
            ffi::MapVirtualKeyW(vk as u32, ffi::MAPVK_VK_TO_VSC)
        };
        vk_scan_flags(vk, scan)
    }

    /// One keyboard event: `vk` for the VK path, `scan` for a
    /// `KEYEVENTF_UNICODE` character (winuser.h: with the flag set, `wScan`
    /// carries the character and `wVk` is ignored).
    fn keyboard(&self, vk: u16, scan: u16, flags: u32) -> ffi::INPUT {
        ffi::INPUT {
            kind: ffi::INPUT_KEYBOARD,
            body: ffi::INPUT_BODY {
                keyboard: ffi::KEYBDINPUT {
                    vk,
                    scan,
                    flags,
                    time: 0,
                    extra_info: 0,
                },
            },
        }
    }
}

impl Backend for WinInputBackend {
    fn move_pointer(&mut self, x: i32, y: i32) -> Result<()> {
        let (dx, dy) = normalize_pointer(x, y, &self.screen);
        self.send(&[ffi::INPUT {
            kind: ffi::INPUT_MOUSE,
            body: ffi::INPUT_BODY {
                mouse: ffi::MOUSEINPUT {
                    dx: dx as raw::c_long,
                    dy: dy as raw::c_long,
                    mouse_data: 0,
                    mouse_flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    extra_info: 0,
                },
            },
        }])
    }

    fn pointer_position(&mut self) -> Result<(i32, i32)> {
        let mut point = ffi::POINT { x: 0, y: 0 };
        if unsafe {
            // SAFETY: `point` is a live POINT owned by this scope; GetCursorPos
            // only writes into it and returns 0 on failure.
            ffi::GetCursorPos(&mut point)
        } == 0
        {
            return Err(super::backend_error("GetCursorPos"));
        }
        // GetCursorPos reports virtual-screen coordinates — the same space the
        // wire uses (the capture covers the whole virtual screen).
        Ok((point.x, point.y))
    }

    fn button_event(&mut self, button: u32, down: bool) -> Result<()> {
        match button_to_input(button, down) {
            Some(ButtonInput::Mouse(flags)) => self.mouse(0, flags),
            // The wheel has no held state: the press sends one notch, the
            // release sends nothing (the controller always sends both).
            Some(ButtonInput::Wheel(delta)) if down => self.mouse(delta as u32, MOUSEEVENTF_WHEEL),
            Some(ButtonInput::HWheel(delta)) if down => {
                self.mouse(delta as u32, MOUSEEVENTF_HWHEEL)
            }
            Some(ButtonInput::Wheel(_)) | Some(ButtonInput::HWheel(_)) => Ok(()),
            Some(ButtonInput::XButton(id, down)) => self.mouse(
                id,
                if down {
                    MOUSEEVENTF_XDOWN
                } else {
                    MOUSEEVENTF_XUP
                },
            ),
            None => Err(SessionError::Backend(format!(
                "button {button} has no Windows mapping"
            ))),
        }
    }

    fn key_event(&mut self, keysym: u64, down: bool) -> Result<()> {
        let input = match keysym_to_input(keysym) {
            Some(input) => input,
            None => return Err(SessionError::KeysymNotInKeymap(keysym)),
        };
        let keyup = if down { 0 } else { ffi::KEYEVENTF_KEYUP };
        match input {
            // The key is typed by its hardware scan code (with the extended
            // flag when it sits on the E0-prefixed cluster); a VK the current
            // layout has no key for falls back to the plain VK path.
            KeyInput::Vk(vk) => {
                let (scan, flags) = self.vk_scan_and_flags(vk);
                self.send(&[self.keyboard(vk, scan, flags | keyup)])
            }
            // Shift is pressed before the key and released after it — the
            // same order the controller uses for the uppercase wrap.
            KeyInput::VkWithShift(vk) => {
                let (scan, flags) = self.vk_scan_and_flags(vk);
                let (shift_scan, shift_flags) = self.vk_scan_and_flags(VK_LSHIFT);
                if down {
                    self.send(&[
                        self.keyboard(VK_LSHIFT, shift_scan, shift_flags),
                        self.keyboard(vk, scan, flags),
                    ])
                } else {
                    self.send(&[
                        self.keyboard(vk, scan, flags | ffi::KEYEVENTF_KEYUP),
                        self.keyboard(VK_LSHIFT, shift_scan, shift_flags | ffi::KEYEVENTF_KEYUP),
                    ])
                }
            }
            KeyInput::Unicode(ch) => {
                self.send(&[self.keyboard(0, ch, ffi::KEYEVENTF_UNICODE | keyup)])
            }
            // Surrogate pairs are pressed high-then-low and released
            // low-then-high, so the target window sees one character.
            KeyInput::SurrogatePair(high, low) => {
                if down {
                    self.send(&[
                        self.keyboard(0, high, ffi::KEYEVENTF_UNICODE),
                        self.keyboard(0, low, ffi::KEYEVENTF_UNICODE),
                    ])
                } else {
                    self.send(&[
                        self.keyboard(0, low, ffi::KEYEVENTF_UNICODE | keyup),
                        self.keyboard(0, high, ffi::KEYEVENTF_UNICODE | keyup),
                    ])
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{InputController, Key, MouseButton};
    use std::sync::Mutex;

    /// The pointer tests move the real cursor and read it back, so two of them
    /// must never interleave (tests run in parallel threads).
    static POINTER_ACCESS: Mutex<()> = Mutex::new(());

    /// A controller on the real desktop, or `None` (skip) when the desktop is
    /// unavailable — unless `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1`, where the
    /// absence fails the test.
    fn setup() -> Option<InputController<WinInputBackend>> {
        crate::win::desktop_or_skip(
            "no desktop input",
            WinInputBackend::new().map(InputController::new),
        )
    }

    #[test]
    fn pointer_moves_to_the_screen_corners_land_exactly() {
        let _access = POINTER_ACCESS.lock().unwrap();
        let Some(mut input) = setup() else {
            return;
        };
        let screen = crate::win::capture::virtual_screen();
        // The corners normalise to 0 and 65535 exactly, so the cursor lands
        // on them exactly (DPI awareness makes both sides speak physical px).
        input
            .move_to(screen.x, screen.y)
            .expect("move to the top-left corner");
        assert_eq!(input.pointer_position().unwrap(), (screen.x, screen.y));
        input
            .move_to(screen.x + screen.width - 1, screen.y + screen.height - 1)
            .expect("move to the bottom-right corner");
        assert_eq!(
            input.pointer_position().unwrap(),
            (screen.x + screen.width - 1, screen.y + screen.height - 1)
        );
    }

    #[test]
    fn a_granted_click_and_key_inject_without_an_error() {
        let Some(mut input) = setup() else {
            return;
        };
        input.button_down(MouseButton::Left).unwrap();
        input.key_down(Key::Char('a')).unwrap();
        input.button_up(MouseButton::Left).unwrap();
        input.key_up(Key::Char('a')).unwrap();
        assert!(input.held_buttons().is_empty());
        assert!(input.held_keys().is_empty());
    }

    #[test]
    fn release_all_delivers_every_held_release() {
        let Some(mut input) = setup() else {
            return;
        };
        input.button_down(MouseButton::Right).unwrap();
        input.key_down(Key::Char('A')).unwrap(); // held as Shift + 'a'
        input.release_all().unwrap();
        assert!(input.held_keys().is_empty());
        assert!(input.held_buttons().is_empty());
    }

    #[test]
    fn text_travels_the_vk_table_the_unicode_path_and_the_surrogate_pair() {
        let Some(mut input) = setup() else {
            return;
        };
        // 'a' goes through the VK table, 'é' through KEYEVENTF_UNICODE, and
        // the emoji as a UTF-16 surrogate pair (high pressed first).
        input.type_text("aé\u{1F600}").unwrap();
    }

    #[test]
    fn scrolling_sends_wheel_notches_and_ignores_their_releases() {
        let Some(mut input) = setup() else {
            return;
        };
        input.scroll_y(2).unwrap();
        input.scroll_x(-1).unwrap();
    }

    #[test]
    fn an_unknown_button_number_is_refused() {
        let Some(mut input) = setup() else {
            return;
        };
        assert!(matches!(
            input.backend_mut().button_event(0, true),
            Err(SessionError::Backend(_))
        ));
    }

    #[test]
    fn a_keysym_the_table_lacks_is_refused_like_the_x11_backend_is() {
        let Some(mut input) = setup() else {
            return;
        };
        // A C0 control the wire should never carry: the honest failure is the
        // same KeysymNotInKeymap XTEST gives for a keysym the keymap lacks.
        assert_eq!(
            input.keysym_down(0x07).unwrap_err(),
            SessionError::KeysymNotInKeymap(0x07)
        );
    }

    /// The daemon moves one controller behind its session mutex (task rd22),
    /// so the backend must be `Send`; this pins that guarantee at compile time.
    #[test]
    fn the_windows_backend_is_send_for_the_daemon_session_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<WinInputBackend>();
    }
}
