//! The portable rhYdesk core (task rd26): the wire protocol, the plaintext
//! preface, the in-session messages, the route resolver and the host's
//! interface hints — everything the daemon, the CLI and the Flutter FFI bridge
//! share before a session is established.
//!
//! This crate carries no platform backends. It is pure protocol and routing,
//! so the FFI bridge can drive a session in-process without spawning the Unix
//! CLI or the X11 viewer. Platform adapters (capture, input, consent, secure
//! identity storage) live behind [`crate::platform`] and fail explicitly where
//! a backend is unsupported.

pub mod iface;
pub mod messages;
pub mod preface;
pub mod protocol;
pub mod routes;

use thiserror::Error;

/// The daemon's default service port (design section 04).
pub const DEFAULT_PORT: u16 = 21001;

/// Failures of the portable core. The daemon and the CLI each map this onto
/// their own error type (the `From` impls live in those crates), so a moved
/// module keeps its original error surface for its callers.
#[derive(Debug, Error)]
pub enum CoreError {
    /// The underlying stream or file failed at the IO layer.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// A wire message or preface was malformed or unexpected.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// An input value was out of range or malformed.
    #[error("invalid input: {0}")]
    Argument(String),
    /// A JSON message could not be parsed or written.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub use protocol::{hex_decode, hex_encode};
