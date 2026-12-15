//! Session-side input injection and clipboard for rhYdesk (design section 06:
//! "Start with screen viewing and optional pointer and keyboard input.
//! Clipboard text is separately approved and session-scoped", and "Release held
//! keys and buttons immediately on transport loss").
//!
//! - [`input`]: pointer move, buttons and scroll; keysym-correct keyboard with
//!   modifiers, held-state bookkeeping and [`InputController::release_all`] for
//!   transport loss. Injection goes through XTEST on X11; the controller is
//!   generic over a [`Backend`] so tests drive it without a display.
//! - [`clipboard`]: the text clipboard for one session. It is off unless the
//!   host granted clipboard for the session and session-scoped: ownership of
//!   the CLIPBOARD selection is released when the session ends.
//! - [`capture`]: screen capture over X11 MIT-SHM, BGRA frames with injected
//!   timestamps (the RustDesk scrap side).
//! - [`encode`]: VP8/VP9 video encoding and decoding over libvpx, plus the
//!   BGRA <-> I420 conversion and a PSNR helper.
//! - [`bmp`]: the 24-bit bottom-up BMP a decoded frame becomes for the app's
//!   `Image.memory`, so the controller shows frames without a codec dependency
//!   on the Dart side.
//! - [`xvfb`]: the private Xvfb servers and X11 bindings the crate's tests and
//!   the CLI's end-to-end test drive; production code never calls them.
//!
//! Screen capture and video encoding live in the same crate as input and
//! clipboard on the RustDesk side; all four share this module (design
//! ARCHITECTURE).

pub mod bmp;
// Android is a controller only: screen capture, the clipboard and the X11
// input backend live on the computer. The phone decodes frames and sends
// input events over the transport, so the X11-backed modules are not built
// for it and the bridge carries no X11 link dependency.
#[cfg(not(target_os = "android"))]
pub mod capture;
#[cfg(not(target_os = "android"))]
pub mod clipboard;
pub mod encode;
pub mod input;

// The Xvfb harness and its raw-fd plumbing exist only to drive the crate's X11
// tests and the CLI's end-to-end test; Android has no X11 server to drive.
#[cfg(all(unix, not(target_os = "android")))]
pub mod xvfb;

#[cfg(not(target_os = "android"))]
mod ffi;
mod vpx;

#[cfg(not(target_os = "android"))]
pub use capture::{Capturer, Frame, SystemTimestamp, TimestampSource};
#[cfg(not(target_os = "android"))]
pub use clipboard::{ClipboardGrant, SessionClipboard};
pub use encode::{psnr_bgra, DecodedFrame, Decoder, Encoder, Packet, VideoCodec};
#[cfg(not(target_os = "android"))]
pub use input::X11Backend;
pub use input::{Backend, InputController, Key, MouseButton};

/// Upper bound on clipboard text, applied before any X11 call and before any
/// property is read back (bounded untrusted input).
pub const CLIPBOARD_MAX_BYTES: usize = 1 << 20;

/// What can go wrong in a session: clipboard refused, display gone, a key the
/// layout has no keycode for, oversized clipboard text, or a failed X call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// The host did not grant this capability for the session.
    NotGranted,
    /// The X display could not be opened or was lost.
    Connection(String),
    /// The keyboard layout has no keycode for this keysym, so XTEST cannot
    /// inject it.
    KeysymNotInKeymap(u64),
    /// Clipboard text exceeds [`CLIPBOARD_MAX_BYTES`].
    TooLarge,
    /// An X11 call failed.
    Backend(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::NotGranted => write!(f, "the host did not grant this for the session"),
            SessionError::Connection(what) => write!(f, "X connection: {what}"),
            SessionError::KeysymNotInKeymap(keysym) => {
                write!(f, "no keycode for keysym {keysym:#x}")
            }
            SessionError::TooLarge => {
                write!(
                    f,
                    "clipboard text is larger than {CLIPBOARD_MAX_BYTES} bytes"
                )
            }
            SessionError::Backend(what) => write!(f, "X11 call failed: {what}"),
        }
    }
}

impl std::error::Error for SessionError {}

/// The crate's result type.
pub type Result<T> = std::result::Result<T, SessionError>;

/// Initialize Xlib for use from more than one thread. This must run before the
/// first X11 call in a process whose capture thread and session thread both
/// touch X (the daemon does); it is idempotent.
#[cfg(not(target_os = "android"))]
pub fn init_x_threads() {
    ffi::init_x_threads();
}

/// Open an X display: `None` uses `$DISPLAY`, `Some(name)` opens that display
/// by name (tests use a private Xvfb and never read `$DISPLAY`).
#[cfg(not(target_os = "android"))]
pub(crate) fn open_display(display: Option<&str>) -> Result<*mut ffi::Display> {
    let name = match display {
        Some(name) => Some(
            std::ffi::CString::new(name)
                .map_err(|_| SessionError::Connection("display name contains NUL".into()))?,
        ),
        None => None,
    };
    let dpy = unsafe {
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
    Ok(dpy)
}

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
