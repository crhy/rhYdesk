//! Signed invitations for rhYdesk (design sections 02 and 03).
//!
//! An invitation lets one PC add another. It arrives as untrusted input from
//! a camera, so [`decode_qr`] parses strictly: a size limit first, then the
//! prefix, base64, canonical structure, versions, limits and the host
//! signature. Content is never interpreted as a URL or a command.
//!
//! The canonical byte encoding is hand-written, big-endian, fixed field
//! order; the host signs exactly those bytes with its [`rhydesk_identity`]
//! identity. [`InvitationBook`] keeps the host's live invitations on an
//! injected monotonic [`Clock`]; [`InvitationBook::regenerate`] cancels every
//! outstanding invitation at once (design section 08, "Instant revoke and
//! new QR").

mod book;
mod clock;
mod invitation;
mod qr;

pub use book::{InvitationBook, IssueError, RedeemError};
pub use clock::{Clock, FakeClock, MonotonicClock};
pub use invitation::{
    canonical_bytes, signed_bytes, DecodeError, EndpointHint, Invitation, InvitationId, IssueSpec,
    Mode, Permissions, ID_LEN, INVITE_VERSION, MAX_EXPIRY_SECS, MAX_HINTS, MAX_INPUT_BYTES,
    MAX_NAME_CHARS, PUBLIC_KEY_LEN, SECRET_LEN, SIGNATURE_LEN,
};
pub use qr::{decode_qr, encode_qr, QR_PREFIX};
