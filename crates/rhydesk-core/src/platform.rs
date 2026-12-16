//! Platform adapters (task rd26, extended for Windows in task rd29): the four
//! seams the rhYdesk app needs from the host OS — screen capture, input
//! injection, the host consent prompt and secure identity storage. A backend
//! exists only where the target provides one; the support matrix below is the
//! single source of truth, and every adapter fails explicitly with
//! [`PlatformError::Unsupported`] where there is none (AGENTS.md: no silent
//! fallback, no half-working backend).
//!
//! The concrete backends live with the crates that own them: the daemon wires
//! X11 MIT-SHM capture and XTEST input through [`rhydesk_session`] on desktop
//! Unix and GDI BitBlt capture with SendInput injection on Windows; the consent
//! prompt is the daemon's own portable stdio UI (with the optional GTK strip on
//! desktop Unix); the
//! identity file vault lives in [`rhydesk_identity`] and seals through the
//! platform's native store (file permissions on Unix, DPAPI on Windows). This
//! module declares the seams and the matrix so the portable core, the daemon
//! and the FFI bridge agree on what each target can do, and so an unsupported
//! target fails loudly instead of degrading.

use crate::protocol::InputEvent;

/// Why an adapter cannot serve this target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    /// No backend exists for this adapter on this target.
    Unsupported(&'static str),
    /// The backend exists but failed at runtime.
    Backend(String),
}

impl std::fmt::Display for PlatformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(what) => write!(f, "no {what} backend on this platform"),
            Self::Backend(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for PlatformError {}

/// Whether this target has a screen-capture backend: X11 MIT-SHM on a desktop
/// Unix, GDI BitBlt on Windows. None on Android (a controller, not a host).
pub const fn supports_capture() -> bool {
    cfg!(any(all(unix, not(target_os = "android")), windows))
}

/// Whether this target has an input-injection backend: XTEST on a desktop Unix,
/// SendInput on Windows. None on Android (a controller, not a host).
pub const fn supports_input() -> bool {
    cfg!(any(all(unix, not(target_os = "android")), windows))
}

/// Whether this target has a host consent prompt: the daemon's stdio UI, which
/// is portable across desktop Unix and Windows. A controller never prompts.
pub const fn supports_consent() -> bool {
    cfg!(any(unix, windows))
}

/// Whether this target has a secure identity store: the file vault at rest,
/// sealed by the platform store (file permissions on desktop Unix, DPAPI on
/// Windows, the Android Keystore through the FFI bridge on a controller).
pub const fn supports_identity_store() -> bool {
    cfg!(any(unix, windows))
}

/// Screen capture seam: the host's desktop, encoded as video frames.
pub trait CaptureBackend {
    /// Whether a capture backend exists on this target.
    fn available() -> bool {
        supports_capture()
    }
    /// One encoded desktop frame (a VP8/VP9 packet's bytes).
    fn capture(&self) -> Result<Vec<u8>, PlatformError>;
}

/// Input-injection seam: forward a controller event into the host desktop.
pub trait InputBackend {
    /// Whether an input backend exists on this target.
    fn available() -> bool {
        supports_input()
    }
    /// Inject one input event.
    fn send(&self, event: &InputEvent) -> Result<(), PlatformError>;
}

/// Host consent seam: ask the human at the host whether to allow a session.
pub trait ConsentBackend {
    /// Whether a consent prompt exists on this target.
    fn available() -> bool {
        supports_consent()
    }
    /// Ask the host human; the returned scope names are what was granted (empty
    /// means denied). The name and requested scope come from the local inbound
    /// list, never from remote input.
    fn prompt(&self, name: &str, scope: &[String]) -> Result<Vec<String>, PlatformError>;
}

/// Secure identity storage seam: the install's secret material at rest.
pub trait IdentityStoreBackend {
    /// Whether a secure store exists on this target.
    fn available() -> bool {
        supports_identity_store()
    }
    /// Load the install's secret material; the caller zeroizes it after use.
    fn load(&self) -> Result<Vec<u8>, PlatformError>;
    /// Store the install's secret material.
    fn store(&self, secret: &[u8]) -> Result<(), PlatformError>;
}

/// The backend that does not exist on this target: every operation fails
/// explicitly with [`PlatformError::Unsupported`], and it never reports itself
/// available. The FFI bridge and the daemon fall back to this where the support
/// matrix says the target has no backend, so an unsupported platform fails
/// loudly rather than degrading silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

impl CaptureBackend for Unavailable {
    fn available() -> bool {
        false
    }
    fn capture(&self) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::Unsupported("screen capture"))
    }
}

impl InputBackend for Unavailable {
    fn available() -> bool {
        false
    }
    fn send(&self, _event: &InputEvent) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("input injection"))
    }
}

impl ConsentBackend for Unavailable {
    fn available() -> bool {
        false
    }
    fn prompt(&self, _name: &str, _scope: &[String]) -> Result<Vec<String>, PlatformError> {
        Err(PlatformError::Unsupported("consent prompt"))
    }
}

impl IdentityStoreBackend for Unavailable {
    fn available() -> bool {
        false
    }
    fn load(&self) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::Unsupported("secure identity storage"))
    }
    fn store(&self, _secret: &[u8]) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("secure identity storage"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_support_matrix_matches_the_target() {
        // The matrix is the single source of truth: the hosts (desktop Unix with
        // X11, Windows with GDI/SendInput) have capture and input backends;
        // Android is a controller and has neither. Consent and the identity vault
        // exist on every host target. This assertion holds on every target it
        // runs on.
        assert_eq!(
            supports_capture(),
            cfg!(any(all(unix, not(target_os = "android")), windows))
        );
        assert_eq!(
            supports_input(),
            cfg!(any(all(unix, not(target_os = "android")), windows))
        );
        assert_eq!(supports_consent(), cfg!(any(unix, windows)));
        assert_eq!(supports_identity_store(), cfg!(any(unix, windows)));
    }

    #[test]
    fn the_unavailable_backend_never_reports_itself_available() {
        assert!(!<Unavailable as CaptureBackend>::available());
        assert!(!<Unavailable as InputBackend>::available());
        assert!(!<Unavailable as ConsentBackend>::available());
        assert!(!<Unavailable as IdentityStoreBackend>::available());
    }

    #[test]
    fn an_unsupported_backend_fails_explicitly_by_name() {
        // AGENTS.md: no silent fallback. Each adapter names what is missing.
        let backend = Unavailable;
        assert_eq!(
            backend.capture().unwrap_err(),
            PlatformError::Unsupported("screen capture")
        );
        assert_eq!(
            backend
                .send(&InputEvent::Text { text: "x".into() })
                .unwrap_err(),
            PlatformError::Unsupported("input injection")
        );
        assert_eq!(
            backend
                .prompt("Studio PC", &["view".to_string()])
                .unwrap_err(),
            PlatformError::Unsupported("consent prompt")
        );
        assert_eq!(
            backend.load().unwrap_err(),
            PlatformError::Unsupported("secure identity storage")
        );
        assert_eq!(
            backend.store(&[0u8; 32]).unwrap_err(),
            PlatformError::Unsupported("secure identity storage")
        );
    }

    #[test]
    fn a_platform_error_describes_itself() {
        assert_eq!(
            PlatformError::Unsupported("screen capture").to_string(),
            "no screen capture backend on this platform"
        );
        assert_eq!(
            PlatformError::Backend("display refused".into()).to_string(),
            "display refused"
        );
    }
}
