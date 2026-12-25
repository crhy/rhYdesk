use base64ct::{Base64UrlUnpadded, Encoding};
use rhydesk_identity::Identity;

use crate::invitation::{parse_signed, signed_bytes, DecodeError, Invitation, MAX_INPUT_BYTES};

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
/// the prefix, base64, and [`parse_signed`] for the payload length, canonical
/// structure with every limit re-checked, and finally the host signature.
/// Content is never interpreted as a URL or a command.
pub fn decode_qr(text: &str) -> Result<Invitation, DecodeError> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::InputTooLong(text.len()));
    }
    let body = text
        .strip_prefix(QR_PREFIX)
        .ok_or(DecodeError::UnknownPrefix)?;
    let payload = Base64UrlUnpadded::decode_vec(body).map_err(|_| DecodeError::InvalidBase64)?;
    parse_signed(&payload)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use rhydesk_identity::Identity;

    use super::*;
    use crate::book::InvitationBook;
    use crate::clock::FakeClock;
    use crate::invitation::{
        canonical_bytes, EndpointHint, IssueSpec, MeshInvite, Mode, Permissions,
        BINARY_INVITE_VERSION, ID_LEN, INVITE_VERSION, MAX_AUTH_KEY_BYTES, MAX_LOGIN_SERVER_BYTES,
        MAX_NAME_CHARS, MAX_NAME_CHARS_V4, PUBLIC_KEY_LEN, SIGNATURE_LEN, STATIC_KEY_LEN,
    };

    const HOST_STATIC_KEY: [u8; STATIC_KEY_LEN] = [0x5a; STATIC_KEY_LEN];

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
            mesh_invite: None,
        }
    }

    fn issued() -> (Identity, Invitation) {
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let invitation = book.issue(&id, &HOST_STATIC_KEY, &clock, &spec()).unwrap();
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
        assert_eq!(decoded.version(), BINARY_INVITE_VERSION);
        assert_eq!(decoded.mode(), Mode::Quick);
        assert_eq!(decoded.id(), invitation.id());
        assert_eq!(decoded.host_public_key(), &id.public_key());
        assert_eq!(decoded.host_static_key(), &HOST_STATIC_KEY);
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

    /// The exact QR text `rhydesk share --name rd42-cam` printed during the
    /// Android release task (rd42). The emulator's virtual camera could not
    /// present it in a decodable form, so this fixture proves the strict decode
    /// path against a real host share: the QR image itself was independently
    /// decoded (zxing-cpp) to exactly this text. The share is ephemeral and
    /// long expired by the time this runs; the fixture carries only the public
    /// invitation material and a one-time secret that never worked again.
    const LIVE_SHARE_QR: &str = "RHYD1:AgE3Axstn6yz-skdz6fBD6wm0-A96O2Qvk0hNjlQgajAKQtv7qIphspWGhBz8B24k1TD-PbKb1OxPKl2vwUkPsSgye7PfpYwrxnxu15G3QPEUgAIcmQ0Mi1jYW0DBMCoWNpSCARkQAABUggG_XoRXKHgAAAAAAAAAAAAAVIIASwAAAAAAAAAAQMLzjTpYh5OioA5hueaIoYYIcQROD2gSo_JQcaWdGqdkCHTvwWMipMEr6LPlG8FoEfjhnzx5TpzOVO83ImCODqid-FLvkaCBlJXyhcIybmQAQ";

    #[test]
    fn decode_qr_accepts_the_real_host_share_qr() {
        let decoded = decode_qr(LIVE_SHARE_QR).expect("live share QR must decode");
        assert_eq!(decoded.version(), INVITE_VERSION);
        assert_eq!(decoded.mode(), Mode::Quick);
        assert_eq!(decoded.display_name(), "rd42-cam");
        assert_eq!(decoded.expires_in_secs(), 300);
        assert_eq!(
            decoded.permissions(),
            Permissions::VIEW | Permissions::CONTROL
        );
        assert!(decoded
            .hints()
            .contains(&EndpointHint::new(IpAddr::from([192, 168, 88, 218]), 21000)));
        assert_eq!(decoded.hints().len(), 3);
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
        // Offset of the first IPv4 hint's port: fixed fields (including the
        // static key), name, hint header, family byte and 4 address bytes.
        let port_offset = 1
            + 1
            + ID_LEN
            + PUBLIC_KEY_LEN
            + STATIC_KEY_LEN
            + 2
            + invitation.display_name().len()
            + 1
            + 1
            + 4;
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
        // One past the version this crate accepts (the binary version).
        tampered[0] = BINARY_INVITE_VERSION + 1;
        assert_eq!(
            decode_qr(&qr_text(&tampered)),
            Err(DecodeError::UnsupportedVersion(BINARY_INVITE_VERSION + 1))
        );
    }

    #[test]
    fn a_mesh_invite_round_trips_through_qr() {
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let mut spec = spec();
        spec.mesh_invite = Some(MeshInvite::new(
            "https://mesh.example.org:443".to_string(),
            "hsk_phone_single_use_key".to_string(),
        ));
        let invitation = book.issue(&id, &HOST_STATIC_KEY, &clock, &spec).unwrap();
        assert_eq!(invitation.version(), BINARY_INVITE_VERSION);
        let text = encode_qr(&invitation, &id);
        assert!(text.len() <= MAX_INPUT_BYTES);
        let decoded = decode_qr(&text).unwrap();
        assert_eq!(decoded, invitation);
        assert_eq!(decoded.version(), BINARY_INVITE_VERSION);
        assert_eq!(
            decoded.mesh_invite().unwrap().login_server(),
            "https://mesh.example.org:443"
        );
        assert_eq!(
            decoded.mesh_invite().unwrap().auth_key(),
            "hsk_phone_single_use_key"
        );
    }

    #[test]
    fn a_version_4_invite_caps_the_name_at_32_characters() {
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let mut spec = spec();
        spec.display_name = "n".repeat(MAX_NAME_CHARS); // 64 characters
        let invitation = book.issue(&id, &HOST_STATIC_KEY, &clock, &spec).unwrap();
        let decoded = decode_qr(&encode_qr(&invitation, &id)).unwrap();
        assert_eq!(decoded.display_name().chars().count(), MAX_NAME_CHARS_V4);
        assert_eq!(decoded.version(), BINARY_INVITE_VERSION);
    }

    #[test]
    fn the_version_4_signed_bytes_parse_without_the_prefix_and_are_shorter() {
        let (id, invitation) = issued();
        let signed = signed_bytes(&invitation, &id);
        // The QR image carries these raw bytes; the text form adds the
        // prefix and the base64 expansion on top of them.
        let decoded = parse_signed(&signed).unwrap();
        assert_eq!(decoded, invitation);
        let text = encode_qr(&invitation, &id);
        assert!(signed.len() < text.len());
        // The u32 counter is four bytes shorter than the u64 older codes.
        assert_eq!(
            signed.len(),
            canonical_bytes(&invitation).len() + SIGNATURE_LEN
        );
    }

    #[test]
    fn worst_case_with_a_mesh_invite_stays_within_the_qr_limit() {
        // The existing worst case (64 four-byte UTF-8 characters and eight
        // IPv6 hints) plus every mesh field at its cap must still fit the
        // 1 KiB QR input limit, or issue would hand out an unscannable QR.
        let id = identity();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let mut worst = spec();
        worst.display_name = "\u{10437}".repeat(MAX_NAME_CHARS); // 4-byte UTF-8 chars
        worst.hints = (0..8)
            .map(|i| {
                EndpointHint::new(
                    IpAddr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, i]),
                    21000,
                )
            })
            .collect();
        worst.mesh_invite = Some(MeshInvite::new(
            "s".repeat(MAX_LOGIN_SERVER_BYTES),
            "k".repeat(MAX_AUTH_KEY_BYTES),
        ));
        let invitation = book.issue(&id, &HOST_STATIC_KEY, &clock, &worst).unwrap();
        let text = encode_qr(&invitation, &id);
        assert!(
            text.len() <= MAX_INPUT_BYTES,
            "QR text is {} bytes",
            text.len()
        );
        let decoded = decode_qr(&text).unwrap();
        assert_eq!(decoded.display_name().chars().count(), MAX_NAME_CHARS_V4);
        assert_eq!(decoded.hints().len(), 8);
        assert_eq!(
            decoded.mesh_invite().unwrap().auth_key().len(),
            MAX_AUTH_KEY_BYTES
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
        // The live version-2 fixture: its payload ends at the pairing
        // secret, so one appended byte is a clean trailing-bytes error.
        let body = LIVE_SHARE_QR.strip_prefix(QR_PREFIX).unwrap();
        let mut payload = Base64UrlUnpadded::decode_vec(body).unwrap();
        payload.push(0xff);
        assert_eq!(
            decode_qr(&qr_text(&payload)),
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
        let invitation = book.issue(&id, &HOST_STATIC_KEY, &clock, &worst).unwrap();
        let text = encode_qr(&invitation, &id);
        assert!(text.len() <= MAX_INPUT_BYTES);
        let body = &text[QR_PREFIX.len()..];
        assert!(
            body.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "QR body must be URL-safe base64"
        );
        let decoded = decode_qr(&text).unwrap();
        assert_eq!(decoded.display_name().chars().count(), MAX_NAME_CHARS_V4);
        assert_eq!(decoded.hints().len(), 8);
    }
}
