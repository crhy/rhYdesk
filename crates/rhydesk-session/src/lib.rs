//! Session-side input injection and clipboard for rhYdesk (design section 06:
//! "Start with screen viewing and optional pointer and keyboard input.
//! Clipboard text is separately approved and session-scoped", and "Release held
//! keys and buttons immediately on transport loss").
//!
//! - [`input`]: pointer move, buttons and scroll; keysym-correct keyboard with
//!   modifiers, held-state bookkeeping and [`InputController::release_all`] for
//!   transport loss. Injection goes through XTEST on desktop Unix and
//!   SendInput on Windows; the controller is generic over a [`Backend`] so
//!   tests drive it without a display.
//! - [`clipboard`]: the text clipboard for one session, on both host
//!   platforms. It is off unless the host granted clipboard for the session
//!   and session-scoped: the platform backend gives the text up when the
//!   session ends, so it does not linger on the desktop. The X11 selection
//!   owner is [`clipboard_x11`] and the Win32 clipboard is [`win::clipboard`];
//!   the grant, the size bound and the release live in the seam.
//! - [`capture`]: screen capture over X11 MIT-SHM, BGRA frames with injected
//!   timestamps (the RustDesk scrap side); [`win::capture`] is the Windows GDI
//!   capturer. Both hand [`Frame`]s (see [`frame`]) to the daemon's encoder.
//! - [`encode`]: VP8/VP9 video encoding and decoding over libvpx, plus the
//!   BGRA <-> I420 conversion and a PSNR helper.
//! - [`bmp`]: the 24-bit bottom-up BMP a decoded frame becomes for the app's
//!   `Image.memory`, so the controller shows frames without a codec dependency
//!   on the Dart side.
//! - [`win`]: the Windows host adapters — the pure keysym/coordinate mapping
//!   ([`win::winmap`]) on every platform, and the GDI capturer and SendInput
//!   injector behind the Windows gate (task rd29).
//! - [`xvfb`]: the private Xvfb servers and X11 bindings the crate's tests and
//!   the CLI's end-to-end test drive; production code never calls them.
//!
//! Screen capture and video encoding live in the same crate as input and
//! clipboard on the RustDesk side; all four share this module (design
//! ARCHITECTURE).
//!
//! Android is a controller only: the X11-backed modules (capture, the XTEST
//! backend, the Xvfb harness) are not built for it and the bridge carries no
//! X11 link dependency; the phone decodes frames and sends input events over
//! the transport.

pub mod bmp;
pub mod codec;
// Android is a controller only: screen capture, the X11 input backend and the
// Xvfb harness live on the computer. The phone decodes frames and sends input
// events over the transport, so those modules are not built for it and the
// bridge carries no X11 link dependency. The clipboard seam is built on both
// host platforms - Windows has its own backend under `win` - so only the X11
// modules stay Unix-only.
#[cfg(all(unix, not(target_os = "android")))]
pub mod capture;
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
mod clipboard;
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
pub mod clipboard_sync;
#[cfg(all(unix, not(target_os = "android")))]
mod clipboard_x11;
pub mod encode;
pub mod frame;
// H.264 decoding (openh264, built from bundled source) is for the desktop
// viewers; the Android controller is not built with it yet and keeps
// advertising VP8/VP9 only.
#[cfg(not(target_os = "android"))]
pub mod h264;
pub mod input;
// NVENC is loaded at run time from the NVIDIA driver on Linux hosts.
#[cfg(target_os = "linux")]
pub mod nvenc;
#[cfg(target_os = "linux")]
#[rustfmt::skip]
mod nvenc_sys;
pub mod win;

// The Xvfb harness and its raw-fd plumbing exist only to drive the crate's X11
// tests and the CLI's end-to-end test; Android has no X11 server to drive and
// Windows has no X11 at all.
#[cfg(all(unix, not(target_os = "android")))]
pub mod xvfb;

#[cfg(all(unix, not(target_os = "android")))]
mod ffi;
mod vpx;

#[cfg(all(unix, not(target_os = "android")))]
pub use capture::{display_info, Capturer};
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
pub use clipboard::{ClipboardGrant, SessionClipboard};
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
pub use clipboard_sync::{ClipboardSync, CLIPBOARD_SYNC_MAX_BYTES};
pub use codec::{StreamCodec, VideoDecoder, VideoEncoder};
pub use encode::{
    bgra_to_i420_packed, bgra_to_i444_packed, i420_to_bgra_into, psnr_bgra, DecodedFrame, Decoder,
    Encoder, Packet, VideoCodec,
};
pub use frame::{Frame, SystemTimestamp, TimestampSource};
#[cfg(not(target_os = "android"))]
pub use h264::H264Decoder;
#[cfg(all(unix, not(target_os = "android")))]
pub use input::X11Backend;
pub use input::{Backend, InputController, Key, MouseButton};
#[cfg(target_os = "linux")]
pub use nvenc::NvencEncoder;
#[cfg(target_os = "windows")]
pub use win::capture::WindowsCapturer;
#[cfg(target_os = "windows")]
pub use win::input::WinInputBackend;

/// How often the worker looks at the local clipboard (and, on X11, serves
/// paste requests for text it owns).
/// Android has no clipboard worker, but its session loop keeps the same rate.
pub const PUMP_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// Upper bound on clipboard text, applied before any X11 call and before any
/// property is read back (bounded untrusted input).
pub const CLIPBOARD_MAX_BYTES: usize = 1 << 20;

/// What can go wrong in a session: clipboard refused, display gone, a key the
/// layout has no code for, oversized clipboard text, or a failed backend call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// The host did not grant this capability for the session.
    NotGranted,
    /// The desktop could not be opened or was lost.
    Connection(String),
    /// The input backend has no key or code for this keysym, so it cannot
    /// inject it.
    KeysymNotInKeymap(u64),
    /// Clipboard text exceeds [`CLIPBOARD_MAX_BYTES`].
    TooLarge,
    /// A platform backend call failed.
    Backend(String),
    /// The screen changed size since the capturer opened it (a resolution
    /// change): reopen the capturer, and the encoder, at the new size.
    GeometryChanged { width: u32, height: u32 },
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::NotGranted => write!(f, "the host did not grant this for the session"),
            SessionError::Connection(what) => write!(f, "desktop connection: {what}"),
            SessionError::KeysymNotInKeymap(keysym) => {
                write!(f, "no keycode for keysym {keysym:#x}")
            }
            SessionError::TooLarge => {
                write!(
                    f,
                    "clipboard text is larger than {CLIPBOARD_MAX_BYTES} bytes"
                )
            }
            SessionError::Backend(what) => write!(f, "backend call failed: {what}"),
            SessionError::GeometryChanged { width, height } => {
                write!(f, "the screen is now {width}x{height}")
            }
        }
    }
}

impl std::error::Error for SessionError {}

/// The crate's result type.
pub type Result<T> = std::result::Result<T, SessionError>;

/// Initialize Xlib for use from more than one thread. This must run before the
/// first X11 call in a process whose capture thread and session thread both
/// touch X (the daemon does); it is idempotent. Desktop Unix only.
#[cfg(all(unix, not(target_os = "android")))]
pub fn init_x_threads() {
    ffi::init_x_threads();
}

/// X protocol errors seen since the process started (see
/// [`install_x_error_handler`]).
#[cfg(all(unix, not(target_os = "android")))]
static X_ERRORS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many X protocol errors the process has seen. A failed request still
/// reports its failure through its own return value; this is for diagnostics.
#[cfg(all(unix, not(target_os = "android")))]
pub fn x_error_count() -> u64 {
    X_ERRORS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Xlib's error hook, installed once by [`install_x_error_handler`].
///
/// # Safety
///
/// Xlib calls this with a live `Display` and an event pointer it owns for the
/// duration of the call; the handler reads neither (both are `_`) and only
/// bumps a process-wide atomic counter, so it is safe to call from any thread.
#[cfg(all(unix, not(target_os = "android")))]
unsafe extern "C" fn record_x_error(
    _dpy: *mut ffi::Display,
    _event: *mut std::os::raw::c_void,
) -> std::os::raw::c_int {
    X_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    0
}

/// Xlib's connection-loss handler (issue #20): a dead X server - the Xvfb a
/// test kills at teardown, a host's session ending under it - must not take
/// the daemon down. Xlib runs this, then the display's exit handler, which by
/// default calls `exit(1)`; [`open_display`] replaces that too.
///
/// SAFETY: it reads neither its argument nor any other memory.
#[cfg(all(unix, not(target_os = "android")))]
unsafe extern "C" fn record_x_io_error(_dpy: *mut ffi::Display) -> std::os::raw::c_int {
    0
}

/// The per-display handler Xlib runs after the connection-loss handler; the
/// default exits the process. Returning keeps the daemon alive on a dead
/// display; the failing X call still reports its failure through its return.
///
/// SAFETY: it reads neither argument nor any other memory.
#[cfg(all(unix, not(target_os = "android")))]
unsafe extern "C" fn survive_x_io_error(
    _dpy: *mut ffi::Display,
    _user_data: *mut std::os::raw::c_void,
) {
}

/// Replace Xlib's default error handler, which prints the error and EXITS the
/// process, with one that only counts it. A host daemon must survive a
/// protocol error: a resolution change made the next `XShmGetImage` fail with
/// BadMatch, and the default handler took the whole daemon down. The failing
/// request still returns its failure status, so callers see an ordinary error.
/// Installed once, before the first display opens; it is process-wide.
#[cfg(all(unix, not(target_os = "android")))]
pub(crate) fn install_x_error_handler() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        // SAFETY: XSetErrorHandler and XSetIOErrorHandler only store the
        // function pointers; the handlers are plain `extern "C"` functions
        // with the Xlib signatures that touch nothing but an atomic counter.
        unsafe {
            ffi::XSetErrorHandler(Some(record_x_error));
            ffi::XSetIOErrorHandler(Some(record_x_io_error));
        }
    });
}

/// Open an X display: `None` uses `$DISPLAY`, `Some(name)` opens that display
/// by name (tests use a private Xvfb and never read `$DISPLAY`).
#[cfg(all(unix, not(target_os = "android")))]
pub(crate) fn open_display(display: Option<&str>) -> Result<*mut ffi::Display> {
    install_x_error_handler();
    let name = match display {
        Some(name) => Some(
            std::ffi::CString::new(name)
                .map_err(|_| SessionError::Connection("display name contains NUL".into()))?,
        ),
        None => None,
    };
    let dpy = unsafe {
        // SAFETY: `name` is a live CString that outlives the call and
        // XOpenDisplay copies the name; a null pointer means `$DISPLAY` per
        // the Xlib contract.
        ffi::XOpenDisplay(match &name {
            Some(c) => c.as_ptr(),
            None => std::ptr::null(),
        })
    };
    if dpy.is_null() {
        return Err(SessionError::Connection(format!(
            "XOpenDisplay({:?}) failed",
            display
        )));
    }
    // SAFETY: `dpy` is the live display XOpenDisplay returned; Xlib stores the
    // handler pointer on it. The handler touches nothing but the process's
    // survival, so a dead X server does not exit the daemon (issue #20).
    unsafe {
        ffi::XSetIOErrorExitHandler(dpy, Some(survive_x_io_error), std::ptr::null_mut());
    }
    Ok(dpy)
}

#[cfg(all(unix, not(target_os = "android")))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_grant_is_denied_by_default() {
        assert!(!ClipboardGrant::default().is_granted());
        assert!(ClipboardGrant::Granted.is_granted());
    }

    #[test]
    fn a_granted_session_can_be_revoked_back_to_denied() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Denied);
        assert!(!clip.is_granted());
        clip.grant();
        assert!(clip.is_granted());
        clip.revoke();
        assert!(!clip.is_granted());
    }

    #[test]
    fn an_unopenable_display_is_reported_as_a_connection_error() {
        let _access = crate::xvfb::x_access();
        crate::xvfb::init_x_threads();
        assert!(matches!(
            open_display(Some(":99999")),
            Err(SessionError::Connection(_))
        ));
    }

    #[test]
    fn a_display_name_with_a_nul_is_refused_before_opening() {
        assert!(matches!(
            open_display(Some("bad\0display")),
            Err(SessionError::Connection(_))
        ));
    }

    #[test]
    fn oversized_clipboard_text_is_refused() {
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Granted);
        assert_eq!(
            clip.set_text(&"x".repeat(CLIPBOARD_MAX_BYTES + 1))
                .unwrap_err(),
            SessionError::TooLarge
        );
    }

    #[test]
    fn session_errors_describe_themselves() {
        for err in [
            SessionError::NotGranted,
            SessionError::Connection("gone".into()),
            SessionError::KeysymNotInKeymap(0x4e2d),
            SessionError::TooLarge,
            SessionError::Backend("XQueryPointer failed".into()),
        ] {
            assert!(!err.to_string().is_empty(), "{err:?}");
            let _: &dyn std::error::Error = &err;
        }
    }

    #[test]
    fn a_released_display_does_not_keep_session_text() {
        // Session-scoped: the clipboard owns the selection only while the
        // session lives, and a denied session can never own it.
        let mut clip = SessionClipboard::new(Some(":99999"), ClipboardGrant::Denied);
        assert_eq!(clip.set_text("x").unwrap_err(), SessionError::NotGranted);
    }
}
