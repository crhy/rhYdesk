//! The sealed first message of the pairing flow (design 01, repaired by task
//! rz2b step 5). The old plaintext preface named the claimant's public key in
//! the clear, so anyone who had seen the key once could tell rhYdesk was
//! running at the address. The sealed frame carries the invitation ID in the
//! clear - it already was - and the key sealed under the pairing secret: a
//! stranger without the secret sees one opaque blob, and the claimant proves
//! the key and the secret in the first message.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use sha2::Sha256;
use thiserror::Error;
use zeroize::Zeroize;

use crate::invitation::{InvitationId, ID_LEN, SECRET_LEN};

/// The wire version byte of a sealed preface frame. The old plaintext
/// preface begins with `{`; the two never collide, so a host can tell them
/// apart and keep answering old clients (task rz2b step 5).
pub const SEALED_PREFACE_VERSION: u8 = 3;

/// HKDF info context, dedicated to the sealed preface.
const SEALED_INFO: &[u8] = b"rhYdesk sealed preface v3";

/// Bytes the HKDF expands: the cipher key (32) and the cipher nonce (24).
const EXPAND_LEN: usize = 32 + 24;

/// The length of a sealed frame: version, ID, nonce, ciphertext with its tag.
pub const SEALED_PREFACE_LEN: usize = 1 + ID_LEN + 24 + 32 + 16;

/// Errors while opening a sealed preface. One generic error, so a failed
/// opening leaks nothing about which part was wrong.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum SealedError {
    /// The frame is not a sealed preface, its ID does not fit, or the secret
    /// does not authenticate it.
    #[error("sealed preface does not open")]
    CannotOpen,
}

/// Seal the claimant's public key under the pairing secret: HKDF-SHA-256
/// derives the key and nonce from the secret with the invitation ID as salt,
/// and XChaCha20-Poly1305 authenticates the version and ID as extra data.
/// The frame is `[3][id][nonce][ciphertext]`; the ID stays in the clear
/// because it already was, the key does not.
pub fn seal_preface(
    secret: &[u8; SECRET_LEN],
    id: &InvitationId,
    public_key: &[u8; 32],
) -> Vec<u8> {
    let mut material = [0u8; EXPAND_LEN];
    let hkdf = Hkdf::<Sha256>::new(Some(id.as_bytes()), secret);
    hkdf.expand(SEALED_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    let aad = aad(id);
    let sealed = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: public_key,
                aad: &aad,
            },
        )
        .expect("encrypting a bounded message with XChaCha20-Poly1305 cannot fail");
    let mut frame = Vec::with_capacity(SEALED_PREFACE_LEN);
    frame.push(SEALED_PREFACE_VERSION);
    frame.extend_from_slice(id.as_bytes());
    frame.extend_from_slice(nonce_bytes);
    frame.extend_from_slice(&sealed);
    material.zeroize();
    frame
}

/// Open a sealed preface frame with the pairing secret: the version and ID
/// must fit, and the secret must authenticate the frame. Returns the
/// claimant's 32-byte public key.
pub fn open_preface(
    secret: &[u8; SECRET_LEN],
    id: &InvitationId,
    frame: &[u8],
) -> Result<[u8; 32], SealedError> {
    if frame.len() != SEALED_PREFACE_LEN || frame[0] != SEALED_PREFACE_VERSION {
        return Err(SealedError::CannotOpen);
    }
    let frame_id: [u8; ID_LEN] = frame[1..1 + ID_LEN]
        .try_into()
        .map_err(|_| SealedError::CannotOpen)?;
    if InvitationId::from_bytes(frame_id) != *id {
        return Err(SealedError::CannotOpen);
    }
    let mut material = [0u8; EXPAND_LEN];
    let hkdf = Hkdf::<Sha256>::new(Some(id.as_bytes()), secret);
    hkdf.expand(SEALED_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    let aad = aad(id);
    let key = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &frame[1 + ID_LEN + 24..],
                aad: &aad,
            },
        )
        .map_err(|_| SealedError::CannotOpen)?;
    material.zeroize();
    key.try_into().map_err(|_| SealedError::CannotOpen)
}

/// The invitation ID of a sealed frame, when the frame is one: version byte
/// 3 and the ID after it. `None` for the old plaintext preface, which begins
/// with `{`, and for a frame too short to carry an ID.
pub fn sealed_preface_id(frame: &[u8]) -> Option<InvitationId> {
    if frame.len() < 1 + ID_LEN || frame[0] != SEALED_PREFACE_VERSION {
        return None;
    }
    let id: [u8; ID_LEN] = frame[1..1 + ID_LEN].try_into().ok()?;
    Some(InvitationId::from_bytes(id))
}

/// The authenticated extra data: the version byte and the invitation ID.
fn aad(id: &InvitationId) -> Vec<u8> {
    let mut aad = Vec::with_capacity(1 + ID_LEN);
    aad.push(SEALED_PREFACE_VERSION);
    aad.extend_from_slice(id.as_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: u8) -> InvitationId {
        InvitationId::from_bytes([byte; ID_LEN])
    }

    #[test]
    fn the_sealed_preface_hides_the_key_and_opens_with_the_secret() {
        let secret = [7u8; SECRET_LEN];
        let key = [9u8; 32];
        let frame = seal_preface(&secret, &id(1), &key);
        assert_eq!(frame.len(), SEALED_PREFACE_LEN);
        assert_eq!(frame[0], SEALED_PREFACE_VERSION);
        assert_eq!(sealed_preface_id(&frame), Some(id(1)));
        assert!(
            !frame.windows(32).any(|window| window == key),
            "the key is not in the clear"
        );
        assert_eq!(open_preface(&secret, &id(1), &frame).unwrap(), key);
    }

    #[test]
    fn a_wrong_secret_or_a_flipped_byte_does_not_open() {
        let secret = [7u8; SECRET_LEN];
        let frame = seal_preface(&secret, &id(1), &[9u8; 32]);
        assert!(open_preface(&[8u8; SECRET_LEN], &id(1), &frame).is_err());
        let mut flipped = frame.clone();
        flipped[SEALED_PREFACE_LEN - 1] ^= 1;
        assert!(open_preface(&secret, &id(1), &flipped).is_err());
        assert!(open_preface(&secret, &id(2), &frame).is_err());
        assert_eq!(sealed_preface_id(b"{\"v\":2}"), None);
    }
}
