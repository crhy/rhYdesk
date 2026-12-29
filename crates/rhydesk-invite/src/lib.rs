//! Signed invitations for rhYdesk (design sections 02 and 03).
//!
//! An invitation lets one PC add another. It arrives as untrusted input from
//! a camera, so [`decode_qr`] and [`open_envelope_qr`] parse strictly: a size
//! limit first, then the prefix, base64, canonical structure, versions,
//! limits and the host signature, all through [`parse_signed`]. Content is
//! never interpreted as a URL or a command.
//!
//! A version-3 invitation additionally carries the owner's [`MeshInvite`]:
//! the login server URL and the single-use preauth key a phone uses to join
//! the owner's own Headscale (task rd58c). A plain version-2 invitation, the
//! format every earlier QR used, stays byte-identical.
//!
//! The canonical byte encoding is hand-written, big-endian, fixed field
//! order; the host signs exactly those bytes with its [`rhydesk_identity`]
//! identity. The invitation carries the host's static X25519 key beside its
//! Ed25519 key, so the client pins the host before connecting. The pairing
//! secret is proved inside the encrypted session with [`seal_proof`] /
//! [`open_proof`], never in the clear. [`InvitationBook`] keeps the host's
//! live invitations on an injected monotonic [`Clock`]; [`InvitationBook::peek`]
//! checks without consuming and [`InvitationBook::consume`] is atomic, so a
//! refused claimant leaves the invitation usable (design section 08,
//! "Instant revoke and new QR").

mod book;
mod candidate_note;
mod clock;
mod envelope;
mod invitation;
mod proof;
mod qr;
mod sealed;
mod words;

pub use book::{InvitationBook, IssueError, RedeemError};
pub use candidate_note::{
    open_candidates, seal_candidates, seal_candidates_with, NoteError, CANDIDATE_NOTE_VERSION,
    MAX_NOTE_CANDIDATES,
};
pub use clock::{Clock, FakeClock, MonotonicClock};
pub use envelope::{
    open, open_envelope_qr, seal, EnvelopeQrError, OpenError, SealedEnvelope, ENVELOPE_QR_PREFIX,
    ENVELOPE_VERSION, MAX_ENVELOPE_BYTES, MAX_ENVELOPE_QR_TEXT, NONCE_LEN, SALT_LEN,
};
pub use invitation::{
    canonical_bytes, parse_signed, signed_bytes, DecodeError, EndpointHint, Invitation,
    InvitationId, IssueSpec, MeshInvite, Mode, Permissions, BINARY_INVITE_VERSION, ID_LEN,
    INVITE_VERSION, MAX_AUTH_KEY_BYTES, MAX_EXPIRY_SECS, MAX_HINTS, MAX_INPUT_BYTES,
    MAX_LOGIN_SERVER_BYTES, MAX_NAME_CHARS, MAX_NAME_CHARS_V4, MESH_INVITE_VERSION, PUBLIC_KEY_LEN,
    SECRET_LEN, SIGNATURE_LEN, STATIC_KEY_LEN,
};
pub use proof::{open_proof, seal_proof, ProofError};
pub use qr::{decode_qr, encode_qr, QR_PREFIX};
pub use sealed::{
    open_preface, seal_preface, sealed_preface_id, SealedError, SEALED_PREFACE_LEN,
    SEALED_PREFACE_VERSION,
};
pub use words::{parse_words, InvitationWords, WordsError, WORD_COUNT};
