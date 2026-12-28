//! The plaintext preface exchanged before the Noise handshake, plus the
//! bounded framing around it. Untrusted input is bounded before parsing
//! (AGENTS.md); the preface carries only public values: the client's identity
//! public key plus the invitation ID (pairing flow) or the receipt request
//! (receipt recovery). The invitation secret is never in the clear: the
//! client proves possession of it inside the encrypted session.

use std::io::{Read, Write};

use rhydesk_identity::VerifyingKey;
use serde::{Deserialize, Serialize};

use crate::{hex_decode, CoreError};

/// Largest accepted preface frame, in bytes.
pub const PREFACE_MAX_BYTES: usize = 512;

/// Preface format version this CLI writes and accepts. Version 2 dropped the
/// words secret from the clear preface and added the receipt request; the
/// pairing flow introduces only the invitation ID.
pub const PREFACE_VERSION: u8 = 2;

/// Length of the invitation ID, in bytes (one hex pair per byte).
const ID_LEN: usize = rhydesk_invite::ID_LEN;

/// The client's introduction: its public key plus either the invitation ID
/// (pairing flow) or the receipt flag (receipt recovery). Exactly one of the
/// two identifying fields is set.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPreface {
    pub v: u8,
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<bool>,
}

/// The host's answer: which invitation the session is bound to, or `None`
/// for the receipt recovery flow. The client already knows the host key —
/// from the signed invitation or its own stored record — so the host key is
/// never repeated here.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostPreface {
    pub v: u8,
    pub invitation: Option<String>,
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
    pub receipt: bool,
}

/// Parse and validate the client preface with every limit checked: version,
/// hex shapes, key validity, and exactly one identifying field.
pub fn parse_client_preface(bytes: &[u8]) -> Result<ClaimedIdentity, CoreError> {
    let preface: ClientPreface = serde_json::from_slice(bytes)
        .map_err(|error| CoreError::Protocol(format!("malformed preface: {error}")))?;
    if preface.v != PREFACE_VERSION {
        return Err(CoreError::Protocol(format!(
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
    let receipt = preface.receipt.unwrap_or(false);
    match (&invitation_id, preface.receipt) {
        (Some(_), Some(_)) => {
            return Err(CoreError::Protocol(
                "preface carries both an ID and a receipt request".into(),
            ));
        }
        (None, None) => {
            return Err(CoreError::Protocol(
                "preface carries neither an ID nor a receipt request".into(),
            ));
        }
        (Some(_), None) | (None, Some(_)) => {}
    }
    Ok(ClaimedIdentity {
        public_key,
        invitation_id,
        receipt,
    })
}

fn parse_key(text: &str, label: &str) -> Result<VerifyingKey, CoreError> {
    let bytes =
        hex_decode(text).ok_or_else(|| CoreError::Protocol(format!("{label} is not hex")))?;
    let array: [u8; 32] = bytes.try_into().map_err(|_| {
        CoreError::Protocol(format!("{label} has the wrong length, expected 32 bytes"))
    })?;
    VerifyingKey::from_bytes(&array).map_err(|_| CoreError::Protocol(format!("{label} is invalid")))
}

fn hex_array(text: &str, label: &str) -> Result<[u8; ID_LEN], CoreError> {
    let bytes =
        hex_decode(text).ok_or_else(|| CoreError::Protocol(format!("{label} is not hex")))?;
    let array: [u8; ID_LEN] = bytes.try_into().map_err(|_| {
        CoreError::Protocol(format!(
            "{label} has the wrong length, expected {ID_LEN} bytes"
        ))
    })?;
    Ok(array)
}

/// Write one bounded preface frame: big-endian length then payload.
pub fn write_preface<W: Write>(writer: &mut W, message: &impl Serialize) -> Result<(), CoreError> {
    let json = serde_json::to_vec(message)?;
    write_raw_frame(writer, &json)
}

/// Write one bounded frame of raw bytes: big-endian length then payload. The
/// sealed preface (task rz2b step 5) rides this framing; its version byte
/// tells the host apart from the old JSON preface, which begins with `{`.
pub fn write_raw_frame<W: Write>(writer: &mut W, bytes: &[u8]) -> Result<(), CoreError> {
    if bytes.len() > PREFACE_MAX_BYTES {
        return Err(CoreError::Protocol("preface is over the size limit".into()));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()?;
    Ok(())
}

/// Read one bounded preface frame with an absolute deadline across the whole
/// read: a slow sender is cut off at the deadline, never kept alive by
/// trickled bytes (task rz2 step 5).
pub fn read_preface_deadline(
    stream: &mut rhydesk_transport::Link,
    deadline: std::time::Instant,
) -> Result<Vec<u8>, CoreError> {
    let mut length = [0u8; 4];
    crate::protocol::read_exact_by(stream, &mut length, deadline)?;
    let declared = u32::from_be_bytes(length);
    if usize::try_from(declared)
        .map_err(|_| CoreError::Protocol("preface length out of range".into()))?
        > PREFACE_MAX_BYTES
    {
        return Err(CoreError::Protocol(format!(
            "preface declares {declared} bytes, over the {PREFACE_MAX_BYTES}-byte limit"
        )));
    }
    let mut payload = vec![0u8; declared as usize];
    crate::protocol::read_exact_by(stream, &mut payload, deadline)?;
    Ok(payload)
}

/// Read one bounded preface frame; an oversized declaration is rejected
/// before any payload is read. Reads exactly the declared bytes and never
/// more, so the caller can hand the same stream to the Noise handshake.
pub fn read_preface<R: Read>(reader: &mut R) -> Result<Vec<u8>, CoreError> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length)?;
    let declared = usize::try_from(u32::from_be_bytes(length))
        .map_err(|_| CoreError::Protocol("preface declares an oversized length".into()))?;
    if declared > PREFACE_MAX_BYTES {
        return Err(CoreError::Protocol(format!(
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

    fn preface_json(public_key: &str, invitation: Option<&str>, receipt: Option<bool>) -> Vec<u8> {
        let mut text = format!("{{\"v\":2,\"public_key\":\"{public_key}\"");
        if let Some(invitation) = invitation {
            text.push_str(&format!(",\"invitation\":\"{invitation}\""));
        }
        if let Some(receipt) = receipt {
            text.push_str(&format!(",\"receipt\":{receipt}"));
        }
        text.push('}');
        text.into_bytes()
    }

    #[test]
    fn pairing_preface_validates_to_an_invitation_id() {
        let bytes = preface_json(&identity_key_hex(), Some(&"ab".repeat(ID_LEN)), None);
        let claimed = parse_client_preface(&bytes).unwrap();
        assert_eq!(
            claimed.invitation_id,
            Some(rhydesk_invite::InvitationId::from_bytes([0xab; ID_LEN]))
        );
        assert!(!claimed.receipt);
    }

    #[test]
    fn receipt_preface_validates_to_a_receipt_request() {
        let bytes = preface_json(&identity_key_hex(), None, Some(true));
        let claimed = parse_client_preface(&bytes).unwrap();
        assert!(claimed.invitation_id.is_none());
        assert!(claimed.receipt);
    }

    #[test]
    fn preface_rejects_unknown_fields_bad_version_and_bad_shapes() {
        let key = identity_key_hex();
        // Unknown field.
        assert!(
            parse_client_preface(br#"{"v":2,"public_key":"aa","extra":1}"#.as_slice()).is_err()
        );
        // Wrong version: both the old v1 and a future v3 are refused.
        let v1 = format!(
            "{{\"v\":1,\"public_key\":\"{key}\",\"invitation\":\"{}\"}}",
            "ab".repeat(ID_LEN)
        );
        assert!(parse_client_preface(v1.as_bytes()).is_err());
        let v3 = format!(
            "{{\"v\":3,\"public_key\":\"{key}\",\"invitation\":\"{}\"}}",
            "ab".repeat(ID_LEN)
        );
        assert!(parse_client_preface(v3.as_bytes()).is_err());
        // Neither field.
        assert!(parse_client_preface(&preface_json(&key, None, None)).is_err());
        // Both fields.
        assert!(
            parse_client_preface(&preface_json(&key, Some(&"ab".repeat(ID_LEN)), Some(true)))
                .is_err()
        );
        // Wrong-length invitation id.
        assert!(
            parse_client_preface(&preface_json(&key, Some(&"ab".repeat(ID_LEN - 1)), None))
                .is_err()
        );
        // Invalid public key.
        assert!(parse_client_preface(&preface_json(
            &"zz".repeat(32),
            Some(&"ab".repeat(ID_LEN)),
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
            invitation: Some("cd".repeat(ID_LEN)),
        };
        let mut buffer = Vec::new();
        write_preface(&mut buffer, &message).unwrap();
        let mut reader = buffer.as_slice();
        let bytes = read_preface(&mut reader).unwrap();
        let parsed: HostPreface = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.invitation, message.invitation);

        // The receipt flow answers with no invitation binding.
        let none = HostPreface {
            v: PREFACE_VERSION,
            invitation: None,
        };
        let mut buffer = Vec::new();
        write_preface(&mut buffer, &none).unwrap();
        let mut reader = buffer.as_slice();
        let bytes = read_preface(&mut reader).unwrap();
        let parsed: HostPreface = serde_json::from_slice(&bytes).unwrap();
        assert!(parsed.invitation.is_none());
    }
}
