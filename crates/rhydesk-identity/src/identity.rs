use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand_core::OsRng;

use crate::device_id::DeviceId;

/// A per-install Ed25519 signing identity.
///
/// The key is generated from the OS random source ([`OsRng`], backed by
/// getrandom) and the private material is zeroized on drop (ed25519-dalek
/// implements `ZeroizeOnDrop` for `SigningKey` with its default features).
/// `Debug` prints only the device ID, never key material.
#[derive(Clone)]
pub struct Identity {
    signing_key: SigningKey,
    device_id: DeviceId,
}

impl Identity {
    /// Generate a fresh identity from the OS random source.
    pub fn generate() -> Self {
        Self::from_signing_key(SigningKey::generate(&mut OsRng))
    }

    /// Reconstruct an identity from its 32 secret bytes. Used by the vault
    /// when loading a stored identity; the bytes are not zeroized here
    /// because the caller owns them.
    pub fn from_secret_bytes(secret: &[u8; 32]) -> Self {
        Self::from_signing_key(SigningKey::from_bytes(secret))
    }

    fn from_signing_key(signing_key: SigningKey) -> Self {
        let device_id = DeviceId::from_public_key(signing_key.verifying_key().as_bytes());
        Self {
            signing_key,
            device_id,
        }
    }

    /// The public verification key.
    pub fn public_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Sign a message.
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.signing_key.sign(message)
    }

    /// Verify a signature against a public key. Strict mode rejects
    /// malleable signatures; comparison happens inside ed25519-dalek.
    pub fn verify(public_key: &VerifyingKey, message: &[u8], signature: &Signature) -> bool {
        public_key.verify_strict(message, signature).is_ok()
    }

    /// The pinned device ID of this identity.
    pub fn device_id(&self) -> &DeviceId {
        &self.device_id
    }

    /// The 32 secret bytes. Crate-private: the vault needs them to persist
    /// the identity, and nothing outside this crate should see key material.
    pub(crate) fn secret_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_hex(identity: &Identity) -> String {
        let bytes = identity.secret_bytes();
        let mut out = String::with_capacity(64);
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    #[test]
    fn two_generated_identities_have_unique_ids() {
        let first = Identity::generate();
        let second = Identity::generate();
        assert_ne!(first.device_id(), second.device_id());
        assert_ne!(first.public_key(), second.public_key());
    }

    #[test]
    fn signature_from_another_key_fails() {
        let signer = Identity::generate();
        let other = Identity::generate();
        let message = b"rhYdesk hello";
        let signature = signer.sign(message);
        assert!(Identity::verify(&signer.public_key(), message, &signature));
        assert!(!Identity::verify(&other.public_key(), message, &signature));
    }

    #[test]
    fn tampered_message_fails_verification() {
        let identity = Identity::generate();
        let message = b"transfer 100";
        let signature = identity.sign(message);
        assert!(Identity::verify(
            &identity.public_key(),
            message,
            &signature
        ));
        let mut tampered = message.to_vec();
        tampered[0] ^= 0x01;
        assert!(!Identity::verify(
            &identity.public_key(),
            &tampered,
            &signature
        ));
    }

    #[test]
    fn debug_output_contains_no_key_bytes() {
        let identity = Identity::generate();
        let debug = format!("{identity:?}");
        let hex = secret_hex(&identity);
        assert!(
            !debug.contains(&hex),
            "lowercase secret hex must not appear in Debug"
        );
        assert!(
            !debug.contains(&hex.to_uppercase()),
            "uppercase secret hex must not appear in Debug"
        );
        assert!(debug.contains(&identity.device_id().to_string()));
    }

    #[test]
    fn identity_round_trips_through_secret_bytes() {
        let identity = Identity::generate();
        let restored = Identity::from_secret_bytes(&identity.secret_bytes());
        assert_eq!(restored.device_id(), identity.device_id());
        assert_eq!(restored.public_key(), identity.public_key());
    }
}
