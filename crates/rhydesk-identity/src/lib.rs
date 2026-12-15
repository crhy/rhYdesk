//! Per-install identity for rhYdesk (design section 03).
//!
//! Every install owns one long-lived Ed25519 signing identity ([`Identity`]).
//! The [`DeviceId`] is a pinned digest of the public key: the first 20 bytes
//! of SHA-256 over a domain-separated input, shown as base32 in groups of four.
//! [`Vault`] stores the identity and its Noise static secret in a 0600 file;
//! it reports `secure_storage() == false` for the plain-file backend, and the
//! design disables persistent unattended access without secure storage. An
//! installed [`Sealer`] (Android's OS key store, task rd27) makes the stored
//! secret unreadable without the key store's non-exportable key.

mod device_id;
mod identity;
mod vault;

pub use device_id::{DeviceId, DeviceIdError};
pub use ed25519_dalek::{Signature, VerifyingKey};
pub use identity::Identity;
pub use vault::{active_sealer, set_sealer, Sealer, Vault, VaultError};
