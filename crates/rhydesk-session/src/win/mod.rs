//! Windows host adapters (task rd29): the Win32 declarations, the GDI screen
//! capturer and the SendInput injector, plus [`winmap`] — the pure keysym and
//! coordinate mapping every backend shares. The mapping lives outside the
//! `#[cfg(target_os = "windows")]` gate so its tests run on every platform's
//! gate; the unsafe Win32 calls live behind the gate.
//!
//! Capture grabs the whole virtual screen with DXGI Desktop Duplication, and
//! falls back to GDI `BitBlt` into a 32-bit BI_BITFIELDS DIB when the desktop
//! refuses duplication. Both land as packed BGRA — the same byte order the X11
//! capturer produces, so the encoder and the app's decoder are unchanged
//! (docs/WINDOWS.md).
//!
//! Input injects through `SendInput`: absolute pointer moves normalised over
//! the virtual screen, buttons as mouse-event flags, and keys as virtual-key
//! codes (Shift synthesised around shifted punctuation) or `KEYEVENTF_UNICODE`
//! for characters the VK table does not cover. Scroll buttons become single
//! wheel events; Back/Forward become XBUTTON events.
//!
//! The clipboard is [`clipboardmap`]'s CF_UNICODETEXT mapping plus the Win32
//! [`clipboard`] backend: text moves both ways through the same portable seam
//! ([`crate::clipboard`]) the X11 selection owner uses.
//!
//! Elevation limits are documented, never bypassed: a normal-user host cannot
//! inject into elevated windows or the secure desktop (UIPI), and the docs say
//! so plainly (docs/WINDOWS.md).

pub mod clipboardmap;
pub mod cursor;
pub mod winmap;

#[cfg(target_os = "windows")]
pub mod capture;
#[cfg(target_os = "windows")]
pub mod clipboard;
#[cfg(target_os = "windows")]
pub mod dxgi;
#[cfg(target_os = "windows")]
pub mod ffi;
#[cfg(target_os = "windows")]
pub mod input;

/// A failed platform call, reported with the OS error — the same honest
/// failure shape the X11 backends use (task rd29).
#[cfg(target_os = "windows")]
pub(crate) fn backend_error(what: &str) -> crate::SessionError {
    crate::SessionError::Backend(format!("{what}: {}", std::io::Error::last_os_error()))
}

/// Run a desktop-dependent operation for a test: `Some(value)` when it
/// worked, `None` (skip) when the desktop is unavailable — unless
/// `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1` is set, where the absence fails the
/// test. The same skip-or-fail rule as `RHYDESK_REQUIRE_XVFB` on Unix. The
/// Windows workflow leaves it unset: GitHub's hosted runners have no
/// interactive desktop, so those tests skip there, and the variable is set on
/// a real Windows desktop, where a silently skipped desktop test fails the run
/// (docs/WINDOWS.md).
#[cfg(all(target_os = "windows", test))]
pub(crate) fn desktop_or_skip<T>(what: &str, result: crate::Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(err) => {
            let required = std::env::var("RHYDESK_REQUIRE_WINDOWS_DESKTOP")
                .ok()
                .as_deref()
                .is_some_and(|value| value == "1");
            if required {
                panic!("RHYDESK_REQUIRE_WINDOWS_DESKTOP=1 needs a desktop, but {what}: {err}");
            }
            eprintln!("skipping: {what} ({err})");
            None
        }
    }
}
