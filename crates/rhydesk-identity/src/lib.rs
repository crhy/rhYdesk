//! Per-install identity for rhYdesk (design section 03).
//!
//! Every install owns one long-lived Ed25519 signing identity ([`Identity`]).
//! The [`DeviceId`] is a pinned digest of the public key: the first 20 bytes
//! of SHA-256 over a domain-separated input, shown as base32 in groups of four.
//! [`Vault`] stores the identity and its Noise static secret in a plain 0600
//! file; it reports `secure_storage() == false`, and the design disables
//! persistent unattended access without secure storage. An OS key store
//! backend comes later.

mod device_id;
mod identity;
mod vault;

pub use device_id::{DeviceId, DeviceIdError};
pub use ed25519_dalek::{Signature, VerifyingKey};
pub use identity::Identity;
pub use vault::{Vault, VaultError};
