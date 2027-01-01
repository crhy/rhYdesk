//! Per-install identity for rhYdesk (design section 03).
//!
//! Every install owns one long-lived Ed25519 signing identity ([`Identity`]).
//! The [`DeviceId`] is a pinned digest of the public key: the first 20 bytes
//! of SHA-256 over a domain-separated input, shown as base32 in groups of four.
//! [`Vault`] stores the identity and its Noise static secret in a 0600 file;
//! it reports `secure_storage() == false` for the plain-file backend, and the
//! design disables persistent unattended access without secure storage. An
//! installed [`Sealer`] (Android's OS key store, task rd27) makes the stored
//! secret unreadable without the key store's non-exportable key. Windows seals
//! the vault with DPAPI (task rd29), installed by [`install_platform_sealer`].

mod device_id;
mod identity;
mod vault;
#[cfg(target_os = "windows")]
mod win_sealer;

pub use device_id::{DeviceId, DeviceIdError};
pub use ed25519_dalek::{Signature, VerifyingKey};
pub use identity::Identity;
pub use vault::{active_sealer, ensure_private_dir, set_sealer, Sealer, Vault, VaultError};

/// Install this platform's secure store sealer at a production entry point.
///
/// Windows seals the vault with DPAPI (task rd29); the Android app installs its
/// own key store sealer through `set_android_data_dir` (task rd27) and every
/// other platform keeps the plain-file backend, so this is a no-op there. An
/// already installed sealer is never replaced: the app's key store and a test's
/// fake both win, and the call is safe to repeat.
pub fn install_platform_sealer() {
    #[cfg(target_os = "windows")]
    if active_sealer().is_none() {
        set_sealer(Some(std::sync::Arc::new(win_sealer::DpapiSealer)));
    }
}
