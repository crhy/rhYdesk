use std::io;

use thiserror::Error;

/// Failures of the authenticated transport.
#[derive(Debug, Error)]
pub enum TransportError {
    /// The underlying stream failed at the IO layer.
    #[error("stream error: {0}")]
    Io(#[from] io::Error),

    /// The Noise handshake or transport rejected a message: wrong keys,
    /// tampering, or an unexpected state.
    #[error("noise error: {0}")]
    Noise(#[from] snow::Error),

    /// The peer presented an Ed25519 identity that is not the pinned key.
    /// Raised before any application data is exchanged.
    #[error("peer identity is not the pinned key")]
    IdentityMismatch,

    /// The initiator tried to connect without pinning the responder's static
    /// key. The XK pattern authenticates the host by that known key, so an
    /// initiator that does not pin it cannot authenticate the host.
    #[error("initiator must pin the responder's static key")]
    MissingRemoteStaticKey,

    /// The peer's proof did not bind its static key to the handshake hash,
    /// or its signature did not verify.
    #[error("identity proof failed verification")]
    InvalidAttestation,

    /// A frame declared more bytes than the protocol maximum.
    #[error("frame of {0} bytes exceeds the maximum of {1}")]
    FrameTooLong(usize, usize),

    /// The session was closed, cleanly or by the peer.
    #[error("session is closed")]
    Closed,

    /// A message arrived in an unexpected state or carried an unknown type.
    #[error("protocol error: {0}")]
    Protocol(&'static str),
}
