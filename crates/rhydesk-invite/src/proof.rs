//! The in-session invitation possession proof (design sections 02 and 03).
//!
//! After the Noise handshake both ends hold the same handshake hash. The
//! claimant proves it holds the invitation's pairing secret with a MAC over
//! that hash, so the proof travels inside the encrypted session and the
//! secret itself never rides in the clear. The key is session-bound: the
//! handshake hash salts the derivation, so a proof never verifies on another
//! session and the same secret yields different proof material every time.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use sha2::Sha256;
use thiserror::Error;
use zeroize::Zeroize;

use crate::invitation::SECRET_LEN;

/// HKDF info context, dedicated to the possession proof.
const PROOF_INFO: &[u8] = b"rhYdesk invitation possession proof v1";

/// The authenticated plaintext: a fixed domain string. Opening it
/// successfully proves the key, and the key proves the secret and the
/// session, so the proof binds the claimant to this invitation and this
/// handshake.
const PROOF_PLAINTEXT: &[u8] = b"rhYdesk pairing possession proof v1";

/// Bytes the HKDF expands: the cipher key (32) and the cipher nonce (24).
const EXPAND_LEN: usize = 32 + 24;

/// Errors while verifying a possession proof. One generic error, so a failed
/// proof leaks nothing about which part was wrong.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum ProofError {
    /// The proof does not verify: wrong secret, wrong session, or a flipped
    /// bit anywhere in the proof.
    #[error("possession proof does not verify")]
    CannotVerify,
}

/// Seal the possession proof over a handshake hash with the invitation's
/// pairing secret: HKDF-SHA-256 derives a session-bound key and nonce, and
/// XChaCha20-Poly1305 authenticates the fixed domain string.
pub fn seal_proof(secret: &[u8; SECRET_LEN], handshake_hash: &[u8; 32]) -> Vec<u8> {
    let mut material = [0u8; EXPAND_LEN];
    let hkdf = Hkdf::<Sha256>::new(Some(handshake_hash), secret);
    hkdf.expand(PROOF_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    material.zeroize();
    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: PROOF_PLAINTEXT,
                aad: &[],
            },
        )
        .expect("encrypting a bounded message with XChaCha20-Poly1305 cannot fail")
}

/// Verify a possession proof over a handshake hash with the invitation's
/// pairing secret. Wrong secret, wrong session or a tampered proof all fail
/// with the one generic error, so nothing leaks which part was wrong.
pub fn open_proof(
    secret: &[u8; SECRET_LEN],
    handshake_hash: &[u8; 32],
    proof: &[u8],
) -> Result<(), ProofError> {
    let mut material = [0u8; EXPAND_LEN];
    let hkdf = Hkdf::<Sha256>::new(Some(handshake_hash), secret);
    hkdf.expand(PROOF_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    material.zeroize();
    let plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: proof,
                aad: &[],
            },
        )
        .map_err(|_| ProofError::CannotVerify)?;
    if plaintext != PROOF_PLAINTEXT {
        return Err(ProofError::CannotVerify);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_round_trips_over_the_handshake_hash() {
        let secret = [0x11; SECRET_LEN];
        let hash = [0x22; 32];
        let proof = seal_proof(&secret, &hash);
        assert!(open_proof(&secret, &hash, &proof).is_ok());
    }

    #[test]
    fn a_wrong_secret_or_a_wrong_session_fails_the_proof() {
        let secret = [0x11; SECRET_LEN];
        let hash = [0x22; 32];
        let proof = seal_proof(&secret, &hash);
        // Another secret: the key differs, the tag fails.
        assert_eq!(
            open_proof(&[0x33; SECRET_LEN], &hash, &proof),
            Err(ProofError::CannotVerify)
        );
        // Another session: the salt differs, the key differs.
        assert_eq!(
            open_proof(&secret, &[0x44; 32], &proof),
            Err(ProofError::CannotVerify)
        );
    }

    #[test]
    fn a_flipped_bit_anywhere_fails_the_proof() {
        let secret = [0x11; SECRET_LEN];
        let hash = [0x22; 32];
        let proof = seal_proof(&secret, &hash);
        let mut tampered = proof.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            open_proof(&secret, &hash, &tampered),
            Err(ProofError::CannotVerify)
        );
        let empty = Vec::new();
        assert_eq!(
            open_proof(&secret, &hash, &empty),
            Err(ProofError::CannotVerify)
        );
    }

    #[test]
    fn the_same_secret_yields_different_proofs_in_different_sessions() {
        let secret = [0x11; SECRET_LEN];
        let first = seal_proof(&secret, &[0x22; 32]);
        let second = seal_proof(&secret, &[0x33; 32]);
        // Session-bound: the handshake hash salts the derivation.
        assert_ne!(first, second);
        assert!(open_proof(&secret, &[0x22; 32], &first).is_ok());
        assert!(open_proof(&secret, &[0x33; 32], &second).is_ok());
    }
}
