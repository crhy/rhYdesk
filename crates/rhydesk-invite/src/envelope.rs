use base64ct::{Base64UrlUnpadded, Encoding};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use rhydesk_identity::Identity;
use sha2::Sha256;
use thiserror::Error;
use zeroize::Zeroize;

use crate::invitation::{signed_bytes, Invitation, Mode};
use crate::words::InvitationWords;

/// The protected-envelope format version this crate writes and accepts.
pub const ENVELOPE_VERSION: u8 = 1;

/// The prefix every protected-envelope QR text carries. Anything else is
/// rejected; scanned content is never interpreted as a URL or a command.
pub const ENVELOPE_QR_PREFIX: &str = "RHYD1P:";

/// Length of the fresh HKDF salt, in bytes.
pub const SALT_LEN: usize = 16;

/// Length of the fresh XChaCha20-Poly1305 nonce, in bytes.
pub const NONCE_LEN: usize = 24;

/// The envelope is bounded to 1 KiB, like the invitation QR input (design
/// section 03: parse untrusted input with explicit size limits before
/// anything else).
pub const MAX_ENVELOPE_BYTES: usize = 1024;

/// The envelope QR text is bounded: the prefix plus the URL-safe base64 of
/// at most [`MAX_ENVELOPE_BYTES`] bytes. Checked before any decoding, like
/// every untrusted input (design section 03).
pub const MAX_ENVELOPE_QR_TEXT: usize =
    ENVELOPE_QR_PREFIX.len() + 4 * MAX_ENVELOPE_BYTES.div_ceil(3);

/// HKDF info context, dedicated to this envelope (design section 03).
const HKDF_INFO: &[u8] = b"rhYdesk invitation envelope v1";

/// Length of the XChaCha20-Poly1305 key, in bytes (256 bits).
const KEY_LEN: usize = 32;

/// Bytes before the ciphertext: version, mode, salt and nonce.
const HEADER_LEN: usize = 1 + 1 + SALT_LEN + NONCE_LEN;

/// A sealed protected invitation (design section 03).
///
/// The QR carries the encrypted envelope; the twelve words are shown
/// separately and unlock it. The envelope's own bytes and QR text are produced
/// together by [`seal`].
pub struct SealedEnvelope {
    bytes: Vec<u8>,
    qr_text: String,
}

impl SealedEnvelope {
    /// The envelope bytes: `version || mode || salt || nonce || ciphertext`.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The QR text: [`ENVELOPE_QR_PREFIX`] plus URL-safe base64 of the bytes.
    pub fn qr_text(&self) -> &str {
        &self.qr_text
    }
}

/// Errors while opening a protected envelope.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum OpenError {
    /// The envelope is over the size limit, checked before anything else.
    #[error("envelope is {0} bytes, over the {MAX_ENVELOPE_BYTES}-byte limit")]
    TooLong(usize),
    /// The envelope cannot be opened: the words are wrong, a bit is flipped
    /// anywhere, or the version or mode byte changed. This is one generic
    /// error, so a caller cannot learn which part was wrong (no oracle).
    #[error("envelope cannot be opened with these words")]
    CannotOpen,
}

/// Seal an invitation into a protected envelope (design section 03).
///
/// The invitation's own pairing secret is independent of the words: the words
/// only unlock the envelope, they are not the pairing secret. A fresh salt and
/// a fresh nonce are generated for every seal, so sealing the same invitation
/// twice yields different bytes. The key is HKDF-SHA-256 over a fresh salt and
/// the words secret, and the cipher is XChaCha20-Poly1305 authenticated with
/// the outer version and mode bytes.
pub fn seal(
    invitation: &Invitation,
    identity: &Identity,
    words: &InvitationWords,
) -> SealedEnvelope {
    let plaintext = signed_bytes(invitation, identity);
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);

    let mut key = [0u8; KEY_LEN];
    derive_key(&salt, words, &mut key);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(&key));
    key.zeroize();

    let aad = [ENVELOPE_VERSION, Mode::Protected.as_byte()];
    let ciphertext = cipher
        .encrypt(
            &XNonce::clone_from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .expect("encrypting a bounded message with XChaCha20-Poly1305 cannot fail");

    let mut bytes = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    bytes.push(ENVELOPE_VERSION);
    bytes.push(Mode::Protected.as_byte());
    bytes.extend_from_slice(&salt);
    bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&ciphertext);

    let qr_text = format!(
        "{ENVELOPE_QR_PREFIX}{}",
        Base64UrlUnpadded::encode_string(&bytes)
    );
    SealedEnvelope { bytes, qr_text }
}

/// Open a protected envelope with the invitation words (design section 03).
///
/// The size limit is checked first (at most [`MAX_ENVELOPE_BYTES`]), then the
/// envelope is decrypted. Wrong words, a flipped bit anywhere, or a changed
/// version or mode byte all fail with [`OpenError::CannotOpen`], one generic
/// error, so nothing leaks which part was wrong. Returns the decrypted signed
/// invitation bytes; the caller parses and verifies them as a normal
/// invitation.
pub fn open(envelope: &[u8], words: &InvitationWords) -> Result<Vec<u8>, OpenError> {
    if envelope.len() > MAX_ENVELOPE_BYTES {
        return Err(OpenError::TooLong(envelope.len()));
    }
    if envelope.len() < HEADER_LEN {
        return Err(OpenError::CannotOpen);
    }
    let aad = &envelope[..2];
    let salt = &envelope[2..2 + SALT_LEN];
    let nonce = XNonce::clone_from_slice(&envelope[2 + SALT_LEN..HEADER_LEN]);
    let ciphertext = &envelope[HEADER_LEN..];

    let mut key = [0u8; KEY_LEN];
    derive_key(salt, words, &mut key);
    let cipher = XChaCha20Poly1305::new(&Key::clone_from_slice(&key));
    key.zeroize();

    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| OpenError::CannotOpen)
}

/// HKDF-SHA-256 over a fresh salt and the words secret, with a dedicated
/// context (design section 03).
fn derive_key(salt: &[u8], words: &InvitationWords, out: &mut [u8; KEY_LEN]) {
    let hkdf = Hkdf::<Sha256>::new(Some(salt), words.as_bytes());
    hkdf.expand(HKDF_INFO, out)
        .expect("32 bytes is a valid HKDF-SHA-256 output length");
}

/// Errors while decoding a protected-envelope QR text.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum EnvelopeQrError {
    /// The QR text is over the size limit, checked before anything else.
    #[error("envelope QR text is {0} bytes, over the {MAX_ENVELOPE_QR_TEXT}-byte limit")]
    InputTooLong(usize),
    /// The text does not carry the protected prefix.
    #[error("envelope QR text does not start with the rhYdesk protected prefix")]
    UnknownPrefix,
    /// The payload is not URL-safe base64.
    #[error("envelope QR payload is not valid URL-safe base64")]
    InvalidBase64,
    /// The envelope itself cannot be opened: wrong words or a flipped bit
    /// anywhere ([`OpenError::CannotOpen`], the one generic error).
    #[error(transparent)]
    Open(#[from] OpenError),
}

/// Open a protected-envelope QR text with the twelve invitation words.
///
/// Order of checks: the size limit first (before any decoding), then the
/// prefix, base64, and the envelope itself. Wrong words, a flipped bit or a
/// changed version byte all fail with [`OpenError::CannotOpen`], the one
/// generic error. Returns the decrypted signed invitation bytes; the caller
/// parses and verifies them with [`crate::parse_signed`].
pub fn open_envelope_qr(text: &str, words: &InvitationWords) -> Result<Vec<u8>, EnvelopeQrError> {
    if text.len() > MAX_ENVELOPE_QR_TEXT {
        return Err(EnvelopeQrError::InputTooLong(text.len()));
    }
    let body = text
        .strip_prefix(ENVELOPE_QR_PREFIX)
        .ok_or(EnvelopeQrError::UnknownPrefix)?;
    let bytes = Base64UrlUnpadded::decode_vec(body).map_err(|_| EnvelopeQrError::InvalidBase64)?;
    open(&bytes, words).map_err(EnvelopeQrError::Open)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use base64ct::{Base64UrlUnpadded, Encoding};
    use rhydesk_identity::Identity;

    use super::*;
    use crate::book::InvitationBook;
    use crate::clock::FakeClock;
    use crate::invitation::{
        EndpointHint, IssueSpec, MeshInvite, Permissions, BINARY_INVITE_VERSION, STATIC_KEY_LEN,
    };

    fn sample() -> (Identity, Invitation) {
        let identity = Identity::generate();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let spec = IssueSpec {
            mode: Mode::Protected,
            display_name: "Studio PC".to_string(),
            hints: vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
            mesh_invite: None,
        };
        let invitation = book
            .issue(&identity, &[0x5a; STATIC_KEY_LEN], &clock, &spec)
            .unwrap();
        (identity, invitation)
    }

    #[test]
    fn sealed_invitation_round_trips_through_the_words() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        assert!(sealed.qr_text().starts_with(ENVELOPE_QR_PREFIX));
        let opened = open(sealed.bytes(), &words).unwrap();
        assert_eq!(opened, signed_bytes(&invitation, &identity));
    }

    #[test]
    fn a_mesh_invite_survives_the_protected_envelope() {
        // The mesh invite rides inside the sealed payload: the words unlock
        // it and the parsed invitation comes back as version 3 with the
        // owner's login server and single-use preauth key intact.
        let identity = Identity::generate();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let spec = IssueSpec {
            mode: Mode::Protected,
            display_name: "Studio PC".to_string(),
            hints: vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
            mesh_invite: Some(MeshInvite::new(
                "https://mesh.example.org:443".to_string(),
                "hsk_phone_single_use_key".to_string(),
            )),
        };
        let invitation = book
            .issue(&identity, &[0x5a; STATIC_KEY_LEN], &clock, &spec)
            .unwrap();
        assert_eq!(invitation.version(), BINARY_INVITE_VERSION);
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        let opened = open(sealed.bytes(), &words).unwrap();
        let parsed = crate::parse_signed(&opened).unwrap();
        assert_eq!(parsed.version(), BINARY_INVITE_VERSION);
        assert_eq!(
            parsed.mesh_invite().unwrap().login_server(),
            "https://mesh.example.org:443"
        );
        assert_eq!(
            parsed.mesh_invite().unwrap().auth_key(),
            "hsk_phone_single_use_key"
        );
    }

    #[test]
    fn qr_text_is_url_safe_base64_of_the_envelope() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        let body = &sealed.qr_text()[ENVELOPE_QR_PREFIX.len()..];
        let decoded = Base64UrlUnpadded::decode_vec(body).unwrap();
        assert_eq!(decoded, sealed.bytes());
    }

    #[test]
    fn wrong_words_fail_with_the_generic_error() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        let stranger = InvitationWords::generate();
        assert_eq!(open(sealed.bytes(), &stranger), Err(OpenError::CannotOpen));
    }

    #[test]
    fn a_flipped_bit_anywhere_fails() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);

        // A bit in the ciphertext (the last byte is part of the auth tag).
        let mut tampered = sealed.bytes().to_vec();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(open(&tampered, &words), Err(OpenError::CannotOpen));

        // A bit in the salt changes the derived key.
        let mut tampered_salt = sealed.bytes().to_vec();
        tampered_salt[2] ^= 0x01;
        assert_eq!(open(&tampered_salt, &words), Err(OpenError::CannotOpen));

        // A bit in the nonce changes the cipher input.
        let mut tampered_nonce = sealed.bytes().to_vec();
        tampered_nonce[2 + SALT_LEN] ^= 0x01;
        assert_eq!(open(&tampered_nonce, &words), Err(OpenError::CannotOpen));
    }

    #[test]
    fn a_changed_version_or_mode_byte_fails_as_the_same_error() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);

        let mut tampered_version = sealed.bytes().to_vec();
        tampered_version[0] = 2;
        let mut tampered_mode = sealed.bytes().to_vec();
        tampered_mode[1] = 1;

        // Wrong words, a changed version and a changed mode all yield the one
        // generic error: no oracle about which part was wrong.
        let wrong_words = open(sealed.bytes(), &InvitationWords::generate()).unwrap_err();
        let version = open(&tampered_version, &words).unwrap_err();
        let mode = open(&tampered_mode, &words).unwrap_err();
        assert_eq!(wrong_words, OpenError::CannotOpen);
        assert_eq!(wrong_words, version);
        assert_eq!(wrong_words, mode);
    }

    #[test]
    fn two_seals_of_the_same_invitation_differ() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let first = seal(&invitation, &identity, &words);
        let second = seal(&invitation, &identity, &words);
        // Fresh salt and nonce every seal.
        assert_ne!(first.bytes(), second.bytes());
        assert_ne!(first.qr_text(), second.qr_text());
        // Both still open with the same words.
        assert_eq!(
            open(first.bytes(), &words).unwrap(),
            signed_bytes(&invitation, &identity)
        );
        assert_eq!(
            open(second.bytes(), &words).unwrap(),
            signed_bytes(&invitation, &identity)
        );
    }

    #[test]
    fn an_envelope_over_1024_bytes_is_rejected() {
        let words = InvitationWords::generate();
        assert_eq!(
            open(&vec![0u8; MAX_ENVELOPE_BYTES + 1], &words),
            Err(OpenError::TooLong(MAX_ENVELOPE_BYTES + 1))
        );
        // Exactly 1 KiB passes the size gate (it fails later, elsewhere).
        let at_limit = vec![0u8; MAX_ENVELOPE_BYTES];
        assert!(!matches!(
            open(&at_limit, &words),
            Err(OpenError::TooLong(_))
        ));
    }

    #[test]
    fn a_truncated_envelope_fails_without_panicking() {
        let words = InvitationWords::generate();
        assert_eq!(open(&[], &words), Err(OpenError::CannotOpen));
        assert_eq!(open(&[0u8; 10], &words), Err(OpenError::CannotOpen));
    }

    #[test]
    fn envelope_qr_text_round_trips_with_the_words() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        assert!(sealed.qr_text().starts_with(ENVELOPE_QR_PREFIX));
        let opened = open_envelope_qr(sealed.qr_text(), &words).unwrap();
        assert_eq!(opened, signed_bytes(&invitation, &identity));
    }

    #[test]
    fn envelope_qr_text_rejects_bad_prefix_base64_and_length() {
        let words = InvitationWords::generate();
        assert_eq!(
            open_envelope_qr("RHYD1:AA", &words),
            Err(EnvelopeQrError::UnknownPrefix)
        );
        assert_eq!(
            open_envelope_qr(&format!("{ENVELOPE_QR_PREFIX}!!!!"), &words),
            Err(EnvelopeQrError::InvalidBase64)
        );
        let too_long = format!(
            "{ENVELOPE_QR_PREFIX}{}",
            "A".repeat(MAX_ENVELOPE_QR_TEXT + 1 - ENVELOPE_QR_PREFIX.len())
        );
        assert_eq!(
            open_envelope_qr(&too_long, &words),
            Err(EnvelopeQrError::InputTooLong(too_long.len()))
        );
    }

    #[test]
    fn envelope_qr_text_with_wrong_words_fails_generically() {
        let (identity, invitation) = sample();
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &identity, &words);
        assert_eq!(
            open_envelope_qr(sealed.qr_text(), &InvitationWords::generate()),
            Err(EnvelopeQrError::Open(OpenError::CannotOpen))
        );
    }
}
