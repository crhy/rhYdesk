//! The meeting point (design [direct-p2p.md](../../../docs/design/direct-p2p.md)
//! §6.4): a small sealed note in the BitTorrent mainline DHT, under a label only
//! this pair can compute and which changes with time. A stranger sees random
//! bytes and that some address uses the DHT. OFF until rhY decides otherwise.
//!
//! The pair's shared secret is the ECDH over their pinned X25519 keys (the same
//! secret the knock key comes from). Each side owns a note: it stores its note
//! under its own label and looks for the peer's. From the shared secret, per
//! owner and per hour:
//! - the label: the BEP 44 mutable-item target `sha1(signing_pub || salt)`,
//! - the note key and nonce: XChaCha20-Poly1305 sealing of the note,
//! - the signing key: an Ed25519 key over the note frame, never the device key.
//!
//! The two owners' labels differ (the owner id is in the key derivation), so a
//! pair's two notes never collide. The note frame is a fixed
//! [`MEETING_NOTE_LEN`] bytes: a version, the hour it was made for, a signature,
//! and the sealed blob (a time and a bounded address list). Notes whose time
//! sits outside the window, or whose hour does not match the keys they are
//! opened with, are ignored; a replayed older hour loses to a newer one by the
//! BEP 44 sequence number and by the time window.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use hkdf::Hkdf;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::net::SocketAddr;
use thiserror::Error;
use zeroize::Zeroize;

/// The wire version byte of a meeting note frame.
pub const MEETING_NOTE_VERSION: u8 = 1;
/// The fixed size of a meeting note frame on the wire:
/// version(1) + hour(4) + signature(64) + sealed blob(197) = 266 bytes.
pub const MEETING_NOTE_LEN: usize = 1 + 4 + 64 + 197;
/// How many addresses a note carries.
pub const MEETING_NOTE_CANDIDATES: usize = 8;
/// The sealed plaintext is fixed: time(4) + count(1) + candidates(8 * 22).
const NOTE_PLAIN_LEN: usize = 4 + 1 + MEETING_NOTE_CANDIDATES * 22;
/// The sealed blob: plaintext plus the 16-byte AEAD tag.
const SEALED_LEN: usize = NOTE_PLAIN_LEN + 16;
/// How far a note's time may sit from now, in seconds, either way. Two hours,
/// so a pair whose clocks are off by an hour still finds each other.
pub const NOTE_TIME_WINDOW_SECS: u64 = 2 * 3600;
/// The hours tried around the current one, for clocks which are off: the
/// previous, the current, and the next.
pub const HOUR_SPAN: i64 = 1;

/// One generic error, so a failed opening leaks nothing about which part was
/// wrong.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum NoteError {
    /// The frame is not a meeting note, its time is outside the window, its
    /// hour does not match the keys, or its signature or seal does not verify.
    #[error("meeting note does not open")]
    CannotOpen,
}

/// The hours to try around `hour`: the previous, the current, and the next.
/// A clock an hour off still lands on one of them.
pub fn hours_around(hour: u64) -> Vec<u64> {
    let prev = hour.saturating_sub(HOUR_SPAN as u64);
    vec![prev, hour, hour + HOUR_SPAN as u64]
}

/// The pair's keys for one note owner and one hour, derived from their shared
/// secret. Both ends compute the same keys for a given owner (the owner id is
/// in the derivation, the hour is the wall-clock hour).
#[derive(Clone)]
pub struct MeetingKeys {
    /// The wall-clock hour index (`unix_secs / 3600`) this set is for.
    pub hour: u64,
    /// The Ed25519 signing key over the note frame, per owner and hour. Never
    /// the device key.
    sign: SigningKey,
    /// The XChaCha20-Poly1305 key that seals the note.
    note_key: [u8; 32],
    /// The nonce that seals the note (fixed per hour, so one note per hour).
    note_nonce: [u8; 24],
    /// The BEP 44 salt, per pair (not per hour).
    salt: [u8; 8],
}

impl MeetingKeys {
    /// Derive the keys for one note owner and hour from the pair's shared
    /// secret (the ECDH over their pinned X25519 keys).
    pub fn derive(shared: &[u8], owner: &[u8], hour: u64) -> Self {
        let (_prk, hkdf) = Hkdf::<Sha256>::extract(None, shared);

        let mut seed = [0u8; 32];
        let mut info = Vec::new();
        info.extend_from_slice(b"rhYdesk meeting sign v1|");
        info.extend_from_slice(owner);
        info.extend_from_slice(b"|");
        info.extend_from_slice(&hour.to_be_bytes());
        hkdf.expand(&info, &mut seed)
            .expect("the signing seed expands");
        let sign = SigningKey::from_bytes(&seed);
        seed.zeroize();

        let mut material = [0u8; 56];
        let mut info = Vec::new();
        info.extend_from_slice(b"rhYdesk meeting note v1|");
        info.extend_from_slice(owner);
        info.extend_from_slice(b"|");
        info.extend_from_slice(&hour.to_be_bytes());
        hkdf.expand(&info, &mut material)
            .expect("the note material expands");
        let (note_key, note_nonce) = material.split_at(32);
        let note_key: [u8; 32] = note_key.try_into().expect("32 bytes");
        let note_nonce: [u8; 24] = note_nonce.try_into().expect("24 bytes");
        material.zeroize();

        let mut salt = [0u8; 8];
        hkdf.expand(b"rhYdesk meeting salt v1", &mut salt)
            .expect("the salt expands");

        MeetingKeys {
            hour,
            sign,
            note_key,
            note_nonce,
            salt,
        }
    }

    /// The Ed25519 seed the signing key is derived from: the BEP 44 key pair
    /// and the frame signature come from the same seed.
    pub fn sign_seed(&self) -> [u8; 32] {
        self.sign.to_bytes()
    }

    /// The Ed25519 public key that signs the note (and the BEP 44 mutable-item
    /// key).
    pub fn signing_public(&self) -> [u8; 32] {
        self.sign.verifying_key().to_bytes()
    }

    /// The BEP 44 salt.
    pub fn salt(&self) -> [u8; 8] {
        self.salt
    }

    /// The DHT label: the BEP 44 mutable-item target `sha1(signing_pub ||
    /// salt)`. Only the pair can compute it; it changes every hour, and the two
    /// owners of a pair have different labels.
    pub fn label(&self) -> [u8; 20] {
        let mut hasher = Sha1::new();
        hasher.update(self.signing_public());
        hasher.update(self.salt);
        hasher.finalize().into()
    }
}

/// Seal a meeting note for one owner and hour: a fixed-size frame carrying the
/// time and a bounded address list, sealed under the hour's note key and signed
/// under the hour's signing key.
pub fn seal_note(
    keys: &MeetingKeys,
    time_secs: u64,
    candidates: &[SocketAddr],
) -> [u8; MEETING_NOTE_LEN] {
    let mut plain = [0u8; NOTE_PLAIN_LEN];
    plain[0..4].copy_from_slice(&(time_secs as u32).to_be_bytes());
    let count = candidates.len().min(MEETING_NOTE_CANDIDATES);
    plain[4] = count as u8;
    let mut i = 5;
    for &addr in candidates.iter().take(count) {
        match addr {
            SocketAddr::V4(v4) => {
                plain[i] = 4;
                plain[i + 1..i + 5].copy_from_slice(&v4.ip().octets());
                plain[i + 5..i + 7].copy_from_slice(&v4.port().to_be_bytes());
                i += 7;
            }
            SocketAddr::V6(v6) => {
                plain[i] = 6;
                plain[i + 1..i + 17].copy_from_slice(&v6.ip().octets());
                plain[i + 17..i + 19].copy_from_slice(&v6.port().to_be_bytes());
                i += 19;
            }
        }
    }

    let mut aad = vec![MEETING_NOTE_VERSION];
    aad.extend_from_slice(&(keys.hour as u32).to_be_bytes());
    let cipher = XChaCha20Poly1305::new(Key::from_slice(&keys.note_key));
    let nonce = XNonce::clone_from_slice(&keys.note_nonce);
    let sealed = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .expect("encrypting a bounded message with XChaCha20-Poly1305 cannot fail");

    let mut frame = [0u8; MEETING_NOTE_LEN];
    frame[0] = MEETING_NOTE_VERSION;
    frame[1..5].copy_from_slice(&(keys.hour as u32).to_be_bytes());
    frame[69..].copy_from_slice(&sealed);
    // The signature covers the hour and the sealed blob, not the signature.
    let mut msg = Vec::with_capacity(4 + SEALED_LEN);
    msg.extend_from_slice(&frame[1..5]);
    msg.extend_from_slice(&frame[69..]);
    let sig: Signature = keys.sign.sign(&msg);
    frame[5..69].copy_from_slice(sig.to_bytes().as_slice());
    frame
}

/// Open a meeting note with the keys of its owner and hour: the frame must be
/// the fixed size, carry that hour, verify under that hour's signing key, open
/// under that hour's note key, and its time must sit within the window of
/// `now_secs`. Anything else is ignored. Returns the address-only list.
pub fn open_note(
    keys: &MeetingKeys,
    now_secs: u64,
    frame: &[u8],
) -> Result<Vec<SocketAddr>, NoteError> {
    if frame.len() != MEETING_NOTE_LEN || frame[0] != MEETING_NOTE_VERSION {
        return Err(NoteError::CannotOpen);
    }
    let hour = u32::from_be_bytes(frame[1..5].try_into().map_err(|_| NoteError::CannotOpen)?);
    if u64::from(hour) != keys.hour {
        return Err(NoteError::CannotOpen);
    }
    let sig = Signature::from_bytes(frame[5..69].try_into().map_err(|_| NoteError::CannotOpen)?);
    // The signature covers the hour and the sealed blob, not the signature.
    let mut msg = Vec::with_capacity(4 + SEALED_LEN);
    msg.extend_from_slice(&frame[1..5]);
    msg.extend_from_slice(&frame[69..]);
    keys.sign
        .verifying_key()
        .verify(&msg, &sig)
        .map_err(|_| NoteError::CannotOpen)?;

    let mut aad = vec![MEETING_NOTE_VERSION];
    aad.extend_from_slice(&(keys.hour as u32).to_be_bytes());
    let cipher = XChaCha20Poly1305::new(Key::from_slice(&keys.note_key));
    let nonce = XNonce::clone_from_slice(&keys.note_nonce);
    let plain = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &frame[69..],
                aad: &aad,
            },
        )
        .map_err(|_| NoteError::CannotOpen)?;

    let time =
        u32::from_be_bytes(plain[0..4].try_into().map_err(|_| NoteError::CannotOpen)?) as u64;
    if now_secs.abs_diff(time) > NOTE_TIME_WINDOW_SECS {
        return Err(NoteError::CannotOpen);
    }
    let count = plain[4] as usize;
    let mut out = Vec::new();
    let mut i = 5;
    for _ in 0..count.min(MEETING_NOTE_CANDIDATES) {
        let family = plain[i];
        let addr = match family {
            4 => {
                let octets: [u8; 4] = plain[i + 1..i + 5]
                    .try_into()
                    .map_err(|_| NoteError::CannotOpen)?;
                let port = u16::from_be_bytes(
                    plain[i + 5..i + 7]
                        .try_into()
                        .map_err(|_| NoteError::CannotOpen)?,
                );
                SocketAddr::from((octets, port))
            }
            6 => {
                let octets: [u8; 16] = plain[i + 1..i + 17]
                    .try_into()
                    .map_err(|_| NoteError::CannotOpen)?;
                let port = u16::from_be_bytes(
                    plain[i + 17..i + 19]
                        .try_into()
                        .map_err(|_| NoteError::CannotOpen)?,
                );
                SocketAddr::from((octets, port))
            }
            _ => return Err(NoteError::CannotOpen),
        };
        // A zero-padded slot (no address) ends the list.
        if addr.ip().is_unspecified() && addr.port() == 0 {
            break;
        }
        out.push(addr);
        i += if family == 4 { 7 } else { 19 };
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use x25519_dalek::{PublicKey, StaticSecret};

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn shared() -> [u8; 32] {
        // The pair's ECDH shared secret, as both ends compute it.
        let a = StaticSecret::from([1u8; 32]);
        let b = StaticSecret::from([2u8; 32]);
        let b_pub = PublicKey::from(&b);
        a.diffie_hellman(&b_pub).to_bytes()
    }

    /// Both ends derive the same keys for an owner and hour, and the two
    /// owners of a pair have different labels (their notes never collide).
    #[test]
    fn both_ends_derive_the_same_keys_and_owners_differ() {
        let shared = shared();
        let a = b"device-a";
        let b = b"device-b";
        let hour = 492_000;
        let a_keys = MeetingKeys::derive(&shared, a, hour);
        let b_keys = MeetingKeys::derive(&shared, b, hour);
        // Each end, deriving the peer's keys, gets the same as the owner.
        assert_eq!(
            a_keys.label(),
            MeetingKeys::derive(&shared, a, hour).label()
        );
        assert_ne!(a_keys.label(), b_keys.label());
        assert_eq!(
            a_keys.signing_public(),
            MeetingKeys::derive(&shared, a, hour).signing_public()
        );
    }

    /// The label changes every hour.
    #[test]
    fn the_label_changes_every_hour() {
        let shared = shared();
        let k0 = MeetingKeys::derive(&shared, b"a", 100);
        let k1 = MeetingKeys::derive(&shared, b"a", 101);
        assert_ne!(k0.label(), k1.label());
    }

    /// A note sealed for one owner and hour opens with those keys and yields
    /// the address list; the addresses are not in the clear.
    #[test]
    fn a_note_opens_only_with_its_owner_and_hour_keys() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let list = vec![addr("10.0.0.5:4000"), addr("[fd00::9]:4001")];
        let now = 100 * 3600 + 60;
        let frame = seal_note(&keys, now, &list);
        assert_eq!(frame.len(), MEETING_NOTE_LEN);
        let opened = open_note(&keys, now, &frame).unwrap();
        assert_eq!(opened, list);
        assert!(
            !frame.windows(4).any(|w| w == [10u8, 0, 0, 5]),
            "the address is not in the clear"
        );
    }

    /// The next hour's keys do not open a note made for this hour.
    #[test]
    fn another_hours_keys_do_not_open_the_note() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let next = MeetingKeys::derive(&shared, b"a", 101);
        let frame = seal_note(&keys, 100 * 3600 + 60, &[addr("10.0.0.5:4000")]);
        assert!(open_note(&next, 101 * 3600, &frame).is_err());
    }

    /// A note whose time sits outside the window is ignored, even with the
    /// right keys: an old or replayed note does not reopen.
    #[test]
    fn an_old_note_is_ignored() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let frame = seal_note(&keys, 100 * 3600, &[addr("10.0.0.5:4000")]);
        // Two hours later: outside the window.
        assert!(open_note(&keys, 102 * 3600 + 60, &frame).is_err());
        // One hour later: still inside.
        assert!(open_note(&keys, 101 * 3600, &frame).is_ok());
    }

    /// A stranger without the shared secret derives different keys and cannot
    /// open the note.
    #[test]
    fn a_stranger_cannot_open_the_note() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let frame = seal_note(&keys, 100 * 3600 + 60, &[addr("10.0.0.5:4000")]);
        let stranger_shared = [9u8; 32];
        let stranger = MeetingKeys::derive(&stranger_shared, b"a", 100);
        assert!(open_note(&stranger, 100 * 3600 + 60, &frame).is_err());
    }

    /// A flipped byte in the sealed blob does not open.
    #[test]
    fn a_tampered_note_does_not_open() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let mut frame = seal_note(&keys, 100 * 3600 + 60, &[addr("10.0.0.5:4000")]);
        frame[MEETING_NOTE_LEN - 1] ^= 1;
        assert!(open_note(&keys, 100 * 3600 + 60, &frame).is_err());
    }

    /// The hours tried around the current one cover a clock an hour off.
    #[test]
    fn hours_around_covers_neighbouring_hours() {
        assert_eq!(hours_around(100), vec![99, 100, 101]);
        assert_eq!(hours_around(0), vec![0, 0, 1]);
    }

    /// A note carries at most eight addresses.
    #[test]
    fn a_note_carries_at_most_eight_addresses() {
        let shared = shared();
        let keys = MeetingKeys::derive(&shared, b"a", 100);
        let list: Vec<SocketAddr> = (0..20)
            .map(|i| addr(&format!("10.0.0.{}:4000", i + 1)))
            .collect();
        let frame = seal_note(&keys, 100 * 3600 + 60, &list);
        let opened = open_note(&keys, 100 * 3600 + 60, &frame).unwrap();
        assert_eq!(opened.len(), MEETING_NOTE_CANDIDATES);
        assert_eq!(opened[0], addr("10.0.0.1:4000"));
    }
}
