//! The sealed candidate note (design [direct-p2p.md](../../../docs/design/direct-p2p.md)
//! §6.2 and §6.3): during pairing the phone has a link to both computers and
//! hands each one the other's reachable addresses, sealed for that receiver. The
//! note carries the phone's ephemeral X25519 public key in the clear; ECDH with
//! the receiver's pinned static secret derives the sealing key, so only that
//! receiver can open it. A stranger without the static secret sees one opaque
//! blob. The plaintext is a bounded address-only list - never session data.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use rand_core::OsRng;
use sha2::Sha256;
use std::net::{IpAddr, SocketAddr};
use thiserror::Error;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

/// The wire version byte of a candidate note frame.
pub const CANDIDATE_NOTE_VERSION: u8 = 3;

/// HKDF info context, dedicated to the candidate note.
const CANDIDATE_INFO: &[u8] = b"rhYdesk candidate note v3";

/// Bytes the HKDF expands: the cipher key (32) and the cipher nonce (24).
const EXPAND_LEN: usize = 32 + 24;

/// How many addresses one note may carry, the same bound as a candidate list.
pub const MAX_NOTE_CANDIDATES: usize = 16;

/// Errors while opening a candidate note. One generic error, so a failed
/// opening leaks nothing about which part was wrong.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum NoteError {
    /// The frame is not a candidate note, its addresses do not fit, or the
    /// receiver's static secret does not authenticate it.
    #[error("candidate note does not open")]
    CannotOpen,
}

/// Seal a bounded address-only list for one receiver: an ephemeral X25519 key
/// is generated, ECDH with the receiver's pinned static public key, and HKDF-
/// SHA-256 derives the sealing key and nonce. The frame is
/// `[3][ephemeral_pub][nonce][ciphertext]`; the ephemeral key stays in the
/// clear so the receiver can derive the same key, the addresses do not.
pub fn seal_candidates(receiver_static_pub: &[u8; 32], candidates: &[SocketAddr]) -> Vec<u8> {
    let ephemeral = StaticSecret::random_from_rng(OsRng);
    seal_candidates_with(&ephemeral, receiver_static_pub, candidates)
}

/// The same seal with a caller-chosen ephemeral secret, so a test fixes the
/// key without touching the OS random source.
pub fn seal_candidates_with(
    ephemeral: &StaticSecret,
    receiver_static_pub: &[u8; 32],
    candidates: &[SocketAddr],
) -> Vec<u8> {
    let ephemeral_pub = PublicKey::from(ephemeral);
    let shared = ephemeral
        .diffie_hellman(&PublicKey::from(*receiver_static_pub))
        .to_bytes();
    let hkdf = Hkdf::<Sha256>::new(None, &shared);
    let mut material = [0u8; EXPAND_LEN];
    hkdf.expand(CANDIDATE_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    let sealed = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: &encode(candidates),
                aad: &[],
            },
        )
        .expect("encrypting a bounded message with XChaCha20-Poly1305 cannot fail");
    let mut frame = Vec::with_capacity(1 + 32 + 24 + encode(candidates).len() + 16);
    frame.push(CANDIDATE_NOTE_VERSION);
    frame.extend_from_slice(ephemeral_pub.as_bytes());
    frame.extend_from_slice(nonce_bytes);
    frame.extend_from_slice(&sealed);
    material.zeroize();
    frame
}

/// Open a candidate note with the receiver's static secret: the version and the
/// ephemeral key must fit, and the secret must authenticate the frame. Returns
/// the address-only list the phone sealed for this receiver.
pub fn open_candidates(
    receiver_static_secret: &[u8; 32],
    note: &[u8],
) -> Result<Vec<SocketAddr>, NoteError> {
    if note.len() < 1 + 32 + 24 || note[0] != CANDIDATE_NOTE_VERSION {
        return Err(NoteError::CannotOpen);
    }
    let ephemeral_bytes: [u8; 32] = note[1..33].try_into().map_err(|_| NoteError::CannotOpen)?;
    let ephemeral_pub = PublicKey::from(ephemeral_bytes);
    let shared = StaticSecret::from(*receiver_static_secret)
        .diffie_hellman(&ephemeral_pub)
        .to_bytes();
    let hkdf = Hkdf::<Sha256>::new(None, &shared);
    let mut material = [0u8; EXPAND_LEN];
    hkdf.expand(CANDIDATE_INFO, &mut material)
        .expect("56 bytes is a valid HKDF-SHA-256 output length");
    let (key_bytes, nonce_bytes) = material.split_at(32);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(key_bytes));
    let nonce = XNonce::clone_from_slice(nonce_bytes);
    let plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &note[1 + 32 + 24..],
                aad: &[],
            },
        )
        .map_err(|_| NoteError::CannotOpen)?;
    material.zeroize();
    decode(&plaintext)
}

/// Encode a bounded address-only list: a count byte, then per address a family
/// byte, the address (4 or 16 bytes) and the port in big endian.
fn encode(candidates: &[SocketAddr]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(candidates.len().min(MAX_NOTE_CANDIDATES) as u8);
    for &addr in candidates.iter().take(MAX_NOTE_CANDIDATES) {
        match addr {
            SocketAddr::V4(v4) => {
                out.push(4);
                out.extend_from_slice(&v4.ip().octets());
                out.extend_from_slice(&v4.port().to_be_bytes());
            }
            SocketAddr::V6(v6) => {
                out.push(6);
                out.extend_from_slice(&v6.ip().octets());
                out.extend_from_slice(&v6.port().to_be_bytes());
            }
        }
    }
    out
}

/// Decode the address-only list back, refusing a frame whose bytes do not fit.
fn decode(bytes: &[u8]) -> Result<Vec<SocketAddr>, NoteError> {
    let count = *bytes.first().ok_or(NoteError::CannotOpen)? as usize;
    let mut out = Vec::new();
    let mut i = 1usize;
    for _ in 0..count.min(MAX_NOTE_CANDIDATES) {
        let family = *bytes.get(i).ok_or(NoteError::CannotOpen)?;
        i += 1;
        let ip: IpAddr = match family {
            4 => {
                let octets: [u8; 4] = bytes
                    .get(i..i + 4)
                    .ok_or(NoteError::CannotOpen)?
                    .try_into()
                    .map_err(|_| NoteError::CannotOpen)?;
                IpAddr::V4(octets.into())
            }
            6 => {
                let octets: [u8; 16] = bytes
                    .get(i..i + 16)
                    .ok_or(NoteError::CannotOpen)?
                    .try_into()
                    .map_err(|_| NoteError::CannotOpen)?;
                IpAddr::V6(octets.into())
            }
            _ => return Err(NoteError::CannotOpen),
        };
        i += if family == 4 { 4 } else { 16 };
        let port: [u8; 2] = bytes
            .get(i..i + 2)
            .ok_or(NoteError::CannotOpen)?
            .try_into()
            .map_err(|_| NoteError::CannotOpen)?;
        i += 2;
        out.push(SocketAddr::from((ip, u16::from_be_bytes(port))));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// A note sealed for one receiver opens with that receiver's static secret
    /// and yields the address-only list; the addresses are not in the clear.
    #[test]
    fn a_candidate_note_opens_only_for_its_receiver() {
        let receiver = StaticSecret::from([7u8; 32]);
        let receiver_pub = PublicKey::from(&receiver).to_bytes();
        let list = vec![addr("10.0.0.5:4000"), addr("[fd00::9]:4001")];
        let note = seal_candidates(&receiver_pub, &list);
        assert_eq!(note[0], CANDIDATE_NOTE_VERSION);
        let plaintext = encode(&list);
        assert!(
            !note
                .windows(plaintext.len())
                .any(|window| window == plaintext.as_slice()),
            "the addresses are not in the clear"
        );
        assert_eq!(open_candidates(&receiver.to_bytes(), &note).unwrap(), list);
    }

    /// Another receiver's static secret does not open the note.
    #[test]
    fn another_receiver_cannot_open_a_candidate_note() {
        let receiver = StaticSecret::from([7u8; 32]);
        let receiver_pub = PublicKey::from(&receiver).to_bytes();
        let note = seal_candidates(&receiver_pub, &[addr("10.0.0.5:4000")]);
        let other = StaticSecret::from([8u8; 32]);
        assert!(open_candidates(&other.to_bytes(), &note).is_err());
        let mut flipped = note.clone();
        flipped[note.len() - 1] ^= 1;
        assert!(open_candidates(&receiver.to_bytes(), &flipped).is_err());
    }

    /// A note carries at most [`MAX_NOTE_CANDIDATES`] addresses; a longer list
    /// is cut to the bound on the wire.
    #[test]
    fn a_note_carries_at_most_sixteen_addresses() {
        let receiver = StaticSecret::from([7u8; 32]);
        let receiver_pub = PublicKey::from(&receiver).to_bytes();
        let list: Vec<SocketAddr> = (0..40)
            .map(|i| addr(&format!("10.0.0.{}:4000", i + 1)))
            .collect();
        let note = seal_candidates(&receiver_pub, &list);
        let opened = open_candidates(&receiver.to_bytes(), &note).unwrap();
        assert_eq!(opened.len(), MAX_NOTE_CANDIDATES);
        assert_eq!(opened[0], addr("10.0.0.1:4000"));
    }

    /// A frame that is not a candidate note, or is too short, does not open.
    #[test]
    fn a_malformed_frame_does_not_open() {
        let receiver = StaticSecret::from([7u8; 32]);
        assert!(open_candidates(&receiver.to_bytes(), b"").is_err());
        assert!(open_candidates(&receiver.to_bytes(), &[1u8; 10]).is_err());
        let mut wrong_version = seal_candidates(
            &PublicKey::from(&receiver).to_bytes(),
            &[addr("10.0.0.5:4000")],
        );
        wrong_version[0] = 2;
        assert!(open_candidates(&receiver.to_bytes(), &wrong_version).is_err());
    }
}
