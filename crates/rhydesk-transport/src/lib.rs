//! Mutually authenticated encrypted transport for rhYdesk (design section 03).
//!
//! Two installs pair through an invitation, then talk over a Noise XK handshake
//! ([`snow`], never a hand-rolled one). The initiator pins the host's static
//! X25519 key from the invitation before connecting, so the handshake
//! authenticates that exact host and a different host fails. Each install's
//! static X25519 key is signed by its Ed25519 identity, so the pinned device ID
//! pins the static key too. The handshake is bound to the invitation ID through
//! the prologue; after it, both ends exchange identity-signed proofs and check
//! the peer against the pinned key before any application data, closing with
//! [`TransportError::IdentityMismatch`] on a mismatch.
//!
//! Both people derive the same five-word [`verification_phrase`] from the
//! handshake transcript and compare it over a separate channel, which detects a
//! man-in-the-middle. The framed stream caps every frame at
//! [`MAX_FRAME_BYTES`], rekeys after [`REKEY_AFTER`] messages, and ends with a
//! clean close message.

mod error;
mod keys;
mod link;
mod phrase;
mod session;

pub use error::TransportError;
pub use keys::{StaticKeys, STATIC_KEY_LEN};
pub use link::{Link, QuicLink};
pub use phrase::{verification_phrase, PHRASE_WORD_COUNT};
pub use session::{
    accept, connect, dial, read_record, write_record, Session, SessionConfig, MAX_FRAME_BYTES,
    MAX_PAYLOAD_BYTES, REKEY_AFTER,
};
