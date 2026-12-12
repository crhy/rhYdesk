use base64ct::{Base64UrlUnpadded, Encoding};
use rhydesk_identity::{Identity, Signature};

use crate::invitation::{
    parse_canonical, signed_bytes, DecodeError, Invitation, MAX_INPUT_BYTES, SIGNATURE_LEN,
};

/// The prefix every invitation QR text carries. Anything else is rejected;
/// scanned content is never interpreted as a URL or a command.
pub const QR_PREFIX: &str = "RHYD1:";

/// Encode a signed invitation as QR text: the prefix plus URL-safe base64
/// (no padding) of the canonical bytes and the host signature.
pub fn encode_qr(invitation: &Invitation, identity: &Identity) -> String {
    let payload = signed_bytes(invitation, identity);
    format!("{QR_PREFIX}{}", Base64UrlUnpadded::encode_string(&payload))
}

/// Decode untrusted QR text strictly.
///
/// Order of checks: the 1 KiB size limit first (before any decoding), then
/// the prefix, base64, payload length, canonical structure with every limit
/// re-checked, and finally the host signature. Content is never interpreted
/// as a URL or a command.
pub fn decode_qr(text: &str) -> Result<Invitation, DecodeError> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::InputTooLong(text.len()));
    }
    let body = text
        .strip_prefix(QR_PREFIX)
        .ok_or(DecodeError::UnknownPrefix)?;
    let payload = Base64UrlUnpadded::decode_vec(body).map_err(|_| DecodeError::InvalidBase64)?;
    if payload.len() < SIGNATURE_LEN {
        return Err(DecodeError::PayloadTooShort(payload.len()));
    }
    if payload.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::PayloadTooLong(payload.len()));
    }
    let (canonical, signature) = payload.split_at(payload.len() - SIGNATURE_LEN);
    let signature = Signature::from_bytes(signature.try_into().expect("length checked above"));
    let invitation = parse_canonical(canonical)?;
    if !Identity::verify(invitation.host_public_key(), canonical, &signature) {
        return Err(DecodeError::BadSignature);
    }
    Ok(invitation)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use rhydesk_identity::Identity;

    use super::*;
    use crate::book::InvitationBook;
    use crate::clock::FakeClock;
    use crate::invitation::{
        canonical_bytes, EndpointHint, IssueSpec, Mode, Permissions, ID_LEN, PUBLIC_KEY_LEN,
    };

    fn identity() -> Identity {
        Identity::generate()
    }

    fn spec() -> IssueSpec {
        IssueSpec {
            mode: Mode::Quick,
            display_name: "Studio PC".to_string(),
            hints: vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
        }
    }

    fn issued() -> (Identity, Invitation) {
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let invitation = book.issue(&id, &clock, &spec()).unwrap();
        (id, invitation)
    }

    fn qr_text(payload: &[u8]) -> String {
        format!("{QR_PREFIX}{}", Base64UrlUnpadded::encode_string(payload))
    }

    #[test]
    fn invitation_round_trips_through_qr() {
        let (id, invitation) = issued();
        let text = encode_qr(&invitation, &id);
        assert!(text.starts_with(QR_PREFIX));
        let decoded = decode_qr(&text).unwrap();
        assert_eq!(decoded, invitation);
        assert_eq!(decoded.version(), 1);
        assert_eq!(decoded.mode(), Mode::Quick);
        assert_eq!(decoded.id(), invitation.id());
        assert_eq!(decoded.host_public_key(), &id.public_key());
        assert_eq!(decoded.display_name(), "Studio PC");
        assert_eq!(decoded.hints(), invitation.hints());
        assert_eq!(decoded.expires_in_secs(), 300);
        assert_eq!(decoded.issue_counter(), 1);
        assert_eq!(
            decoded.permissions(),
            Permissions::VIEW | Permissions::CONTROL
        );
        assert_eq!(decoded.pairing_secret(), invitation.pairing_secret());
    }

    #[test]
    fn input_over_1024_bytes_is_rejected_before_decoding() {
        let too_long = format!(
            "{QR_PREFIX}{}",
            "A".repeat(MAX_INPUT_BYTES + 1 - QR_PREFIX.len())
        );
        assert_eq!(too_long.len(), MAX_INPUT_BYTES + 1);
        assert_eq!(
            decode_qr(&too_long),
            Err(DecodeError::InputTooLong(MAX_INPUT_BYTES + 1))
        );
        // Exactly 1 KiB passes the size gate (it fails later, elsewhere).
        let at_limit = format!(
            "{QR_PREFIX}{}",
            "A".repeat(MAX_INPUT_BYTES - QR_PREFIX.len())
        );
        assert_eq!(at_limit.len(), MAX_INPUT_BYTES);
        assert!(!matches!(
            decode_qr(&at_limit),
            Err(DecodeError::InputTooLong(_))
        ));
    }

    #[test]
    fn altered_endpoint_fails_signature() {
        let (id, invitation) = issued();
        let signed = signed_bytes(&invitation, &id);
        // Offset of the first IPv4 hint's port: fixed fields, name, hint
        // header, family byte and 4 address bytes.
        let port_offset =
            1 + 1 + ID_LEN + PUBLIC_KEY_LEN + 2 + invitation.display_name().len() + 1 + 1 + 4;
        let mut tampered = signed.clone();
        tampered[port_offset] ^= 0x01;
        assert_eq!(
            decode_qr(&qr_text(&tampered)),
            Err(DecodeError::BadSignature)
        );
    }

    #[test]
    fn wrong_version_is_rejected() {
        let (id, invitation) = issued();
        let mut tampered = signed_bytes(&invitation, &id);
        tampered[0] = 2;
        assert_eq!(
            decode_qr(&qr_text(&tampered)),
            Err(DecodeError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn wrong_mode_is_rejected() {
        let (id, invitation) = issued();
        let mut tampered = signed_bytes(&invitation, &id);
        tampered[1] = 3;
        assert_eq!(
            decode_qr(&qr_text(&tampered)),
            Err(DecodeError::UnknownMode(3))
        );
    }

    #[test]
    fn trailing_bytes_are_rejected() {
        let (id, invitation) = issued();
        let mut padded = signed_bytes(&invitation, &id);
        padded.push(0xff);
        assert_eq!(
            decode_qr(&qr_text(&padded)),
            Err(DecodeError::TrailingBytes(1))
        );
    }

    #[test]
    fn bad_signature_is_rejected() {
        let (_id, invitation) = issued();
        let stranger = identity();
        let canonical = canonical_bytes(&invitation);
        let forged = stranger.sign(&canonical);
        let mut payload = canonical.clone();
        payload.extend_from_slice(&forged.to_bytes());
        assert_eq!(
            decode_qr(&qr_text(&payload)),
            Err(DecodeError::BadSignature)
        );
    }

    #[test]
    fn unknown_prefix_is_rejected_and_never_read_as_a_url() {
        for text in [
            "",
            "RHYD1",
            "RHYD2:AA",
            "https://example.com/pair",
            "rhYd1:AA",
            " rm -rf /",
        ] {
            assert_eq!(
                decode_qr(text),
                Err(DecodeError::UnknownPrefix),
                "input {text:?}"
            );
        }
    }

    #[test]
    fn invalid_base64_is_rejected() {
        assert_eq!(
            decode_qr(&format!("{QR_PREFIX}!!!!")),
            Err(DecodeError::InvalidBase64)
        );
        assert_eq!(
            decode_qr(&format!("{QR_PREFIX}AAAA\n")),
            Err(DecodeError::InvalidBase64)
        );
    }

    #[test]
    fn payload_too_short_is_rejected() {
        let short = vec![0u8; SIGNATURE_LEN - 1];
        assert_eq!(
            decode_qr(&qr_text(&short)),
            Err(DecodeError::PayloadTooShort(SIGNATURE_LEN - 1))
        );
    }

    #[test]
    fn qr_text_is_url_safe_and_within_the_limit_even_at_worst_case() {
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let mut worst = spec();
        worst.display_name = "é".repeat(64); // 64 chars, 128 UTF-8 bytes
        worst.hints = (0..8)
            .map(|i| {
                EndpointHint::new(
                    IpAddr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, i]),
                    21000,
                )
            })
            .collect();
        let invitation = book.issue(&id, &clock, &worst).unwrap();
        let text = encode_qr(&invitation, &id);
        assert!(text.len() <= MAX_INPUT_BYTES);
        let body = &text[QR_PREFIX.len()..];
        assert!(
            body.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "QR body must be URL-safe base64"
        );
        let decoded = decode_qr(&text).unwrap();
        assert_eq!(decoded.display_name().chars().count(), 64);
        assert_eq!(decoded.hints().len(), 8);
    }
}
