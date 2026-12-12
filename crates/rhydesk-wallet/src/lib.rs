//! The rhYdesk desktop wallet (design section 08, rhY 11 December 2026).
//!
//! The Android app is a wallet of remote desktops: it adds a desktop by
//! scanning its Show QR code (or a transfer QR, or an invitation file) and
//! can send one, a few selected, or all of them to any rhYdesk client
//! instantly. The host still asks - a client the wallet sent still needs the
//! host's approval on first connect.
//!
//! - [`WalletEntry`]: a desktop's PUBLIC card only - device ID, Ed25519
//!   public key, display name, platform and endpoint hints. There is no field
//!   for passwords, invitation secrets or grants, so it is impossible to put
//!   a secret in a wallet entry; a lost phone reveals names and addresses
//!   only.
//! - [`Wallet`]: add from a decoded invitation (the pairing secret is dropped),
//!   list, rename, remove, wipe. The same device ID with a different public
//!   key is refused with `IdentityChanged` and never overwritten. Persisted as
//!   JSON, atomic, mode 0600, with a version field.
//! - [`Wallet::bundle`]: [`Selection`] (One / Some / All) resolved to entries,
//!   a random 16-byte bundle ID, issue and expiry of at most 300 seconds on an
//!   injected clock, signed with the phone's own identity. Canonical encoding,
//!   at most 256 entries, at most 64 KiB; QR text "RHYDW1:" plus base64 only
//!   when it fits in one QR (at most 1024 bytes), otherwise file/link form.
//! - [`import`]: the client verifies signature, version, sizes, expiry and the
//!   replay log, then adds each entry to rhydesk-directory as Pending - never
//!   approved, no grant. Existing peers are left untouched; a known device ID
//!   with a new key is reported as IdentityChanged, not overwritten.

mod bundle;
mod entry;
mod hex;
mod import;
mod store;
mod wallet;

pub use bundle::{
    BundleError, BundleId, Selection, WalletBundle, BUNDLE_ID_LEN, BUNDLE_QR_PREFIX,
    BUNDLE_VERSION, MAX_BUNDLE_BYTES, MAX_ENTRIES, MAX_EXPIRY_SECS, MAX_QR_BYTES,
};
pub use entry::{Hint, WalletEntry, WalletError, MAX_HINTS, MAX_NAME_GRAPHEMES};
pub use import::{import, import_qr_text, ImportError, ImportSummary};
pub use wallet::Wallet;

/// The format version written into every persisted wallet file.
pub const FORMAT_VERSION: u32 = store::FORMAT_VERSION;
