use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Domain separator for the device ID digest (design section 03: pinned public key digest).
const DEVICE_ID_DOMAIN: &[u8] = b"rhYdesk device id v1";

/// Digest bytes kept in a device ID.
const DEVICE_ID_BYTES: usize = 20;

/// Base32 (RFC 4648) alphabet, no padding.
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 20 bytes encode to exactly 32 base32 characters (160 bits / 5 bits).
const DEVICE_ID_BASE32_LEN: usize = 32;

/// Display group length.
const GROUP_LEN: usize = 4;

/// Groups in a short fingerprint.
const FINGERPRINT_GROUPS: usize = 4;

/// A pinned device identity: the first 20 bytes of
/// SHA-256(`b"rhYdesk device id v1"` || public key).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DeviceId([u8; DEVICE_ID_BYTES]);

impl DeviceId {
    /// Derive the device ID from a 32-byte Ed25519 public key.
    pub fn from_public_key(public_key: &[u8; 32]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(DEVICE_ID_DOMAIN);
        hasher.update(public_key);
        let digest = hasher.finalize();
        let mut bytes = [0u8; DEVICE_ID_BYTES];
        bytes.copy_from_slice(&digest[..DEVICE_ID_BYTES]);
        Self(bytes)
    }

    /// The raw digest bytes.
    pub fn as_bytes(&self) -> &[u8; DEVICE_ID_BYTES] {
        &self.0
    }

    /// The first four display groups; tells duplicate names apart.
    pub fn short_fingerprint(&self) -> String {
        let encoded = base32_encode(&self.0);
        encoded
            .as_bytes()
            .chunks(GROUP_LEN)
            .take(FINGERPRINT_GROUPS)
            .map(|group| String::from_utf8_lossy(group).into_owned())
            .collect::<Vec<_>>()
            .join("-")
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encoded = base32_encode(&self.0);
        for (index, group) in encoded.as_bytes().chunks(GROUP_LEN).enumerate() {
            if index > 0 {
                f.write_str("-")?;
            }
            f.write_str(base32_chunk_str(group))?;
        }
        Ok(())
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string())
    }
}

impl FromStr for DeviceId {
    type Err = DeviceIdError;

    /// Parse the grouped base32 display form. Dash separators are allowed
    /// anywhere; the 32 data characters must be RFC 4648 uppercase alphabet.
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let compact: Vec<char> = input.chars().filter(|&c| c != '-').collect();
        if compact.len() != DEVICE_ID_BASE32_LEN {
            return Err(DeviceIdError::InvalidLength(compact.len()));
        }
        let mut bytes = [0u8; DEVICE_ID_BYTES];
        let mut buffer: u32 = 0;
        let mut bits: u32 = 0;
        let mut index = 0usize;
        for c in compact {
            let value = match c {
                'A'..='Z' => u32::from(c as u8 - b'A'),
                '2'..='7' => u32::from(c as u8 - b'2') + 26,
                _ => return Err(DeviceIdError::InvalidCharacter(c)),
            };
            buffer = (buffer << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                bytes[index] = ((buffer >> bits) & 0xff) as u8;
                index += 1;
            }
        }
        debug_assert_eq!(index, DEVICE_ID_BYTES);
        Ok(Self(bytes))
    }
}

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum DeviceIdError {
    #[error("device id needs 32 base32 characters, got {0}")]
    InvalidLength(usize),
    #[error("device id contains invalid character {0:?}")]
    InvalidCharacter(char),
}

/// RFC 4648 base32 encode, no padding. 20 bytes give exactly 32 characters.
fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((buffer >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[index] as char);
        }
    }
    if bits > 0 {
        let index = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[index] as char);
    }
    out
}

fn base32_chunk_str(chunk: &[u8]) -> &str {
    // base32_encode only emits ASCII, so this never fails.
    std::str::from_utf8(chunk).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Groups in a full device ID display.
    const GROUPS: usize = DEVICE_ID_BASE32_LEN / GROUP_LEN;

    fn sample_device_id() -> DeviceId {
        DeviceId::from_public_key(&[7u8; 32])
    }

    #[test]
    fn device_id_display_and_parse_round_trip() {
        let id = sample_device_id();
        let text = id.to_string();
        assert_eq!(text.len(), DEVICE_ID_BASE32_LEN + GROUPS - 1);
        assert_eq!(text.matches('-').count(), GROUPS - 1);
        assert_eq!(DeviceId::from_str(&text).unwrap(), id);
    }

    #[test]
    fn device_id_rejects_bad_length() {
        assert!(matches!(
            DeviceId::from_str("AAAA"),
            Err(DeviceIdError::InvalidLength(4))
        ));
        let too_long = "A".repeat(DEVICE_ID_BASE32_LEN + 1);
        assert!(matches!(
            DeviceId::from_str(&too_long),
            Err(DeviceIdError::InvalidLength(33))
        ));
        assert!(DeviceId::from_str("").is_err());
    }

    #[test]
    fn device_id_rejects_bad_characters() {
        let base = base32_encode(&[7u8; 20]);
        for bad in ['1', '8', '9', '0', '!', 'a', ' '] {
            let mut chars: Vec<char> = base.chars().collect();
            chars[0] = bad;
            let text: String = chars.into_iter().collect();
            assert!(
                DeviceId::from_str(&text).is_err(),
                "character {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn short_fingerprint_is_the_first_four_groups() {
        let id = sample_device_id();
        let text = id.to_string();
        let groups: Vec<&str> = text.split('-').collect();
        assert_eq!(groups.len(), GROUPS);
        assert_eq!(
            id.short_fingerprint(),
            groups[..FINGERPRINT_GROUPS].join("-")
        );
        assert_eq!(
            id.short_fingerprint().matches('-').count(),
            FINGERPRINT_GROUPS - 1
        );
    }

    #[test]
    fn device_id_serializes_as_its_display_string() {
        let id = sample_device_id();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{}\"", id));
        assert_eq!(serde_json::from_str::<DeviceId>(&json).unwrap(), id);
    }
}
