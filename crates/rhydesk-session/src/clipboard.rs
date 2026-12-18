//! The session clipboard seam: the text clipboard for one session, and the
//! rule both platforms share (design section 06: "Clipboard text is
//! separately approved and session-scoped").
//!
//! The seam owns what is the same everywhere - the grant (off unless the host
//! granted clipboard for this session), the [`CLIPBOARD_MAX_BYTES`] bound on
//! untrusted text, and the session-scoped release when the session ends - and
//! delegates the platform calls to a backend: the X11 CLIPBOARD selection
//! owner ([`crate::clipboard_x11`]) on desktop Unix, the Win32 clipboard
//! ([`crate::win::clipboard`]) on Windows. Every operation is refused with
//! [`SessionError::NotGranted`] unless the grant is on, and with
//! [`SessionError::TooLarge`] past the bound, before any platform call.

use crate::{Result, SessionError, CLIPBOARD_MAX_BYTES};

#[cfg(all(unix, not(target_os = "android")))]
use crate::clipboard_x11::Backend;
#[cfg(target_os = "windows")]
use crate::win::clipboard::Backend;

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

/// The one size rule the clipboard applies on every platform: untrusted text
/// is at most [`CLIPBOARD_MAX_BYTES`] bytes, checked before any platform call.
/// The backends re-check with this so the bound holds at their layer too.
pub(crate) fn within_bound(text: &str) -> bool {
    text.len() <= CLIPBOARD_MAX_BYTES
}

/// The session's text clipboard. Created per session with the host's grant;
/// the platform backend is opened lazily on the first granted operation, so a
/// denied session never touches the desktop.
pub struct SessionClipboard {
    grant: ClipboardGrant,
    backend: Backend,
}

impl SessionClipboard {
    /// Desktop Unix: `display` is `None` for `$DISPLAY`, and tests pass a
    /// private Xvfb name (never read from the environment).
    #[cfg(all(unix, not(target_os = "android")))]
    pub fn new(display: Option<&str>, grant: ClipboardGrant) -> Self {
        Self {
            grant,
            backend: Backend::new(display),
        }
    }

    /// Windows: the process's own clipboard. There is no display name to
    /// pass - the clipboard belongs to the session's desktop, not to a
    /// server - so a session is constructed from the grant alone.
    #[cfg(target_os = "windows")]
    pub fn new(grant: ClipboardGrant) -> Self {
        Self {
            grant,
            backend: Backend::new(),
        }
    }

    pub fn is_granted(&self) -> bool {
        self.grant.is_granted()
    }

    /// Grant clipboard text for this session (the host's consent decision).
    pub fn grant(&mut self) {
        self.grant = ClipboardGrant::Granted;
    }

    /// Revoke: refusal from here on, and the session's text off the desktop
    /// clipboard so it does not linger past the session.
    pub fn revoke(&mut self) {
        self.grant = ClipboardGrant::Denied;
        self.backend.release();
    }

    /// Put text on the clipboard. Refused unless granted; payloads over
    /// [`CLIPBOARD_MAX_BYTES`] are refused before the backend sees them
    /// (bounded untrusted input).
    pub fn set_text(&mut self, text: &str) -> Result<()> {
        if !self.grant.is_granted() {
            return Err(SessionError::NotGranted);
        }
        if !within_bound(text) {
            return Err(SessionError::TooLarge);
        }
        self.backend.set_text(text)
    }

    /// Read the clipboard as UTF-8 text. Refused unless granted. `Ok(None)`
    /// means the desktop holds no text this session can serve.
    pub fn get_text(&mut self) -> Result<Option<String>> {
        if !self.grant.is_granted() {
            return Err(SessionError::NotGranted);
        }
        self.backend.get_text()
    }
}

impl Drop for SessionClipboard {
    fn drop(&mut self) {
        // Session-scoped: the release is what keeps a session's text from
        // outliving the session on the desktop clipboard.
        self.backend.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same seam on both platforms: the grant gate and the bound are
    /// platform-independent, so their tests are too. The display name is a
    /// private Xvfb on Unix and does not exist on Windows.
    #[cfg(all(unix, not(target_os = "android")))]
    fn session(grant: ClipboardGrant) -> SessionClipboard {
        SessionClipboard::new(Some(":99999"), grant)
    }

    #[cfg(target_os = "windows")]
    fn session(grant: ClipboardGrant) -> SessionClipboard {
        SessionClipboard::new(grant)
    }

    #[test]
    fn a_denied_session_cannot_set_text() {
        assert_eq!(
            session(ClipboardGrant::Denied).set_text("x").unwrap_err(),
            SessionError::NotGranted
        );
    }

    #[test]
    fn a_denied_session_cannot_get_text() {
        assert_eq!(
            session(ClipboardGrant::Denied).get_text().unwrap_err(),
            SessionError::NotGranted
        );
    }

    #[test]
    fn the_grant_starts_denied_and_toggles() {
        let mut clip = session(ClipboardGrant::Denied);
        assert!(!clip.is_granted());
        clip.grant();
        assert!(clip.is_granted());
        clip.revoke();
        assert!(!clip.is_granted());
    }

    #[test]
    fn revoking_before_any_use_is_safe() {
        let mut clip = session(ClipboardGrant::Granted);
        clip.revoke();
        assert!(!clip.is_granted());
        assert_eq!(clip.set_text("x").unwrap_err(), SessionError::NotGranted);
    }

    #[test]
    fn oversized_text_is_refused_before_any_platform_call() {
        let mut clip = session(ClipboardGrant::Granted);
        let big = "x".repeat(CLIPBOARD_MAX_BYTES + 1);
        assert_eq!(clip.set_text(&big).unwrap_err(), SessionError::TooLarge);
    }

    #[test]
    fn the_size_bound_is_inclusive() {
        assert!(within_bound(&"x".repeat(CLIPBOARD_MAX_BYTES)));
        assert!(!within_bound(&"x".repeat(CLIPBOARD_MAX_BYTES + 1)));
    }
}
