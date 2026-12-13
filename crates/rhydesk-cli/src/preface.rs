//! The plaintext preface exchanged before the Noise handshake, plus the
//! bounded framing around it. Untrusted input is bounded before parsing
//! (AGENTS.md); the preface carries only public values: the client's identity
//! public key and the invitation ID (QR flow) or the words secret (words
//! flow). Secrets inside the session stay encrypted.

use std::io::{Read, Write};

use rhydesk_identity::VerifyingKey;
use serde::{Deserialize, Serialize};

use crate::{hex_decode, CliError};

/// Largest accepted preface frame, in bytes.
pub const PREFACE_MAX_BYTES: usize = 512;

/// Preface format version this CLI writes and accepts.
pub const PREFACE_VERSION: u8 = 1;

/// Length of the pairing secret and of the invitation ID, in bytes.
const SECRET_LEN: usize = 16;

/// The client's introduction: its public key plus the invitation ID or the
/// words secret. Exactly one of the two identifying fields is set.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPreface {
    pub v: u8,
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// The host's answer: which invitation the session is bound to, the host key
/// it pins, and the host display name the client stores as its alias.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostPreface {
    pub v: u8,
    pub invitation: String,
    pub public_key: String,
    pub name: String,
}

/// The host's refusal to start the handshake (one generic message, no oracle).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostError {
    pub v: u8,
    pub error: String,
}

/// A validated client preface.
pub struct ClaimedIdentity {
    pub public_key: VerifyingKey,
    pub invitation_id: Option<rhydesk_invite::InvitationId>,
    pub words_secret: Option<[u8; SECRET_LEN]>,
}

/// Parse and validate the client preface with every limit checked: version,
/// hex shapes, key validity, and exactly one identifying field.
pub fn parse_client_preface(bytes: &[u8]) -> Result<ClaimedIdentity, CliError> {
    let preface: ClientPreface = serde_json::from_slice(bytes)
        .map_err(|error| CliError::Protocol(format!("malformed preface: {error}")))?;
    if preface.v != PREFACE_VERSION {
        return Err(CliError::Protocol(format!(
            "unsupported preface version {}",
            preface.v
        )));
    }
    let public_key = parse_key(&preface.public_key, "public key")?;

    let invitation_id = match &preface.invitation {
        Some(text) => {
            let bytes = hex_array(text, "invitation id")?;
            Some(rhydesk_invite::InvitationId::from_bytes(bytes))
        }
        None => None,
    };
    let words_secret = match &preface.secret {
        Some(text) => Some(hex_array(text, "words secret")?),
        None => None,
    };
    match (&invitation_id, &words_secret) {
        (Some(_), Some(_)) => {
            return Err(CliError::Protocol(
                "preface carries both an ID and a secret".into(),
            ));
        }
        (None, None) => {
            return Err(CliError::Protocol(
                "preface carries neither an ID nor a secret".into(),
            ));
        }
        (Some(_), None) | (None, Some(_)) => {}
    }
    Ok(ClaimedIdentity {
        public_key,
        invitation_id,
        words_secret,
    })
}

fn parse_key(text: &str, label: &str) -> Result<VerifyingKey, CliError> {
    let bytes =
        hex_decode(text).ok_or_else(|| CliError::Protocol(format!("{label} is not hex")))?;
    let array: [u8; 32] = bytes.try_into().map_err(|_| {
        CliError::Protocol(format!("{label} has the wrong length, expected 32 bytes"))
    })?;
    VerifyingKey::from_bytes(&array).map_err(|_| CliError::Protocol(format!("{label} is invalid")))
}

fn hex_array(text: &str, label: &str) -> Result<[u8; SECRET_LEN], CliError> {
    let bytes =
        hex_decode(text).ok_or_else(|| CliError::Protocol(format!("{label} is not hex")))?;
    let array: [u8; SECRET_LEN] = bytes.try_into().map_err(|_| {
        CliError::Protocol(format!("{label} has the wrong length, expected 16 bytes"))
    })?;
    Ok(array)
}

/// Write one bounded preface frame: big-endian length then payload.
pub fn write_preface<W: Write>(writer: &mut W, message: &impl Serialize) -> Result<(), CliError> {
    let json = serde_json::to_vec(message)?;
    if json.len() > PREFACE_MAX_BYTES {
        return Err(CliError::Protocol("preface is over the size limit".into()));
    }
    writer.write_all(&(json.len() as u32).to_be_bytes())?;
    writer.write_all(&json)?;
    writer.flush()?;
    Ok(())
}

/// Read one bounded preface frame; an oversized declaration is rejected
/// before any payload is read. Reads exactly the declared bytes and never
/// more, so the caller can hand the same stream to the Noise handshake.
pub fn read_preface<R: Read>(reader: &mut R) -> Result<Vec<u8>, CliError> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length)?;
    let declared = usize::try_from(u32::from_be_bytes(length))
        .map_err(|_| CliError::Protocol("preface declares an oversized length".into()))?;
    if declared > PREFACE_MAX_BYTES {
        return Err(CliError::Protocol(format!(
            "preface declares {declared} bytes, over the {PREFACE_MAX_BYTES}-byte limit"
        )));
    }
    let mut payload = vec![0u8; declared];
    reader.read_exact(&mut payload)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_identity::Identity;

    fn identity_key_hex() -> String {
        crate::hex_encode(Identity::generate().public_key().as_bytes())
    }

    fn preface_json(public_key: &str, invitation: Option<&str>, secret: Option<&str>) -> Vec<u8> {
        let mut text = format!("{{\"v\":1,\"public_key\":\"{public_key}\"");
        if let Some(invitation) = invitation {
            text.push_str(&format!(",\"invitation\":\"{invitation}\""));
        }
        if let Some(secret) = secret {
            text.push_str(&format!(",\"secret\":\"{secret}\""));
        }
        text.push('}');
        text.into_bytes()
    }

    #[test]
    fn qr_preface_validates_to_an_invitation_id() {
        let bytes = preface_json(&identity_key_hex(), Some(&"ab".repeat(SECRET_LEN)), None);
        let claimed = parse_client_preface(&bytes).unwrap();
        assert_eq!(
            claimed.invitation_id,
            Some(rhydesk_invite::InvitationId::from_bytes([0xab; SECRET_LEN]))
        );
        assert_eq!(claimed.words_secret, None);
    }

    #[test]
    fn words_preface_validates_to_a_secret() {
        let bytes = preface_json(&identity_key_hex(), None, Some(&"11".repeat(SECRET_LEN)));
        let claimed = parse_client_preface(&bytes).unwrap();
        assert_eq!(claimed.words_secret, Some([0x11; SECRET_LEN]));
        assert!(claimed.invitation_id.is_none());
    }

    #[test]
    fn preface_rejects_unknown_fields_bad_version_and_bad_shapes() {
        let key = identity_key_hex();
        // Unknown field.
        assert!(
            parse_client_preface(br#"{"v":1,"public_key":"aa","extra":1}"#.as_slice()).is_err()
        );
        // Wrong version.
        let wrong_version = format!(
            "{{\"v\":2,\"public_key\":\"{key}\",\"invitation\":\"{}\"}}",
            "ab".repeat(SECRET_LEN)
        );
        assert!(parse_client_preface(wrong_version.as_bytes()).is_err());
        // Neither field.
        assert!(parse_client_preface(&preface_json(&key, None, None)).is_err());
        // Both fields.
        assert!(parse_client_preface(&preface_json(
            &key,
            Some(&"ab".repeat(SECRET_LEN)),
            Some(&"cd".repeat(SECRET_LEN))
        ))
        .is_err());
        // Wrong-length invitation id.
        assert!(parse_client_preface(&preface_json(&key, Some(&"ab".repeat(15)), None)).is_err());
        // Invalid public key.
        assert!(parse_client_preface(&preface_json(
            &"zz".repeat(32),
            Some(&"ab".repeat(SECRET_LEN)),
            None
        ))
        .is_err());
    }

    #[test]
    fn oversized_preface_declaration_is_rejected_before_reading_the_payload() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&(PREFACE_MAX_BYTES as u32 + 1).to_be_bytes());
        let mut reader = frame.as_slice();
        assert!(read_preface(&mut reader).is_err());
    }

    #[test]
    fn preface_round_trips_through_the_framing() {
        let message = HostPreface {
            v: PREFACE_VERSION,
            invitation: "cd".repeat(SECRET_LEN),
            public_key: identity_key_hex(),
            name: "Studio PC".to_string(),
        };
        let mut buffer = Vec::new();
        write_preface(&mut buffer, &message).unwrap();
        let mut reader = buffer.as_slice();
        let bytes = read_preface(&mut reader).unwrap();
        let parsed: HostPreface = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.invitation, message.invitation);
        assert_eq!(parsed.public_key, message.public_key);
        assert_eq!(parsed.name, message.name);
    }
}
