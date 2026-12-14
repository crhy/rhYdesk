use std::fmt;

use rand_core::OsRng;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

/// Length of a static Noise X25519 key, in bytes.
pub const STATIC_KEY_LEN: usize = 32;

/// A per-install static Noise X25519 key pair.
///
/// Generated from the OS random source ([`OsRng`], backed by getrandom). The
/// private scalar is zeroized on drop and `Debug` prints only the public key,
/// never the secret. During the handshake the public key is signed by the
/// install's Ed25519 identity, so the pinned device ID still pins the static
/// key even though the static key is a separate X25519 pair.
pub struct StaticKeys {
    secret: [u8; STATIC_KEY_LEN],
    public: [u8; STATIC_KEY_LEN],
}

impl StaticKeys {
    /// Generate a fresh static key pair from the OS random source.
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self {
            secret: secret.to_bytes(),
            public: public.to_bytes(),
        }
    }

    /// Reconstruct from the 32 secret bytes, used by the vault when loading a
    /// stored key. The bytes are not zeroized here because the caller owns them.
    pub fn from_secret_bytes(secret: [u8; STATIC_KEY_LEN]) -> Self {
        let static_secret = StaticSecret::from(secret);
        let public = PublicKey::from(&static_secret);
        Self {
            secret,
            public: public.to_bytes(),
        }
    }

    /// The public X25519 key.
    pub fn public(&self) -> &[u8; STATIC_KEY_LEN] {
        &self.public
    }

    /// The private scalar bytes, for the Noise builder and vault persistence.
    /// The caller owns them and must zeroize after use; never log or display
    /// them.
    pub fn secret(&self) -> &[u8; STATIC_KEY_LEN] {
        &self.secret
    }
}

impl Drop for StaticKeys {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl fmt::Debug for StaticKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut public_hex = String::with_capacity(2 * STATIC_KEY_LEN);
        for byte in &self.public {
            public_hex.push_str(&format!("{byte:02x}"));
        }
        f.debug_struct("StaticKeys")
            .field("public", &public_hex)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_hex(keys: &StaticKeys) -> String {
        let bytes = keys.secret();
        let mut out = String::with_capacity(64);
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    #[test]
    fn two_generated_static_keys_differ() {
        let first = StaticKeys::generate();
        let second = StaticKeys::generate();
        assert_ne!(first.public(), second.public());
    }

    #[test]
    fn static_keys_round_trip_through_secret_bytes() {
        let keys = StaticKeys::generate();
        let restored = StaticKeys::from_secret_bytes(*keys.secret());
        assert_eq!(restored.public(), keys.public());
    }

    #[test]
    fn static_keys_debug_contains_no_secret() {
        let keys = StaticKeys::generate();
        let debug = format!("{keys:?}");
        let hex = secret_hex(&keys);
        assert!(
            !debug.contains(&hex),
            "lowercase secret hex must not appear in Debug"
        );
        assert!(
            !debug.contains(&hex.to_uppercase()),
            "uppercase secret hex must not appear in Debug"
        );
        let mut public_hex = String::with_capacity(64);
        for byte in keys.public() {
            public_hex.push_str(&format!("{byte:02x}"));
        }
        assert!(debug.contains(&public_hex));
    }
}
