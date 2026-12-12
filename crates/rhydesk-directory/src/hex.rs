use serde::{de, Deserialize, Deserializer, Serializer};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Serialize a 32-byte key as 64 lowercase hex characters.
pub(crate) fn serialize<S: Serializer>(key: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
    let mut out = String::with_capacity(64);
    for &byte in key {
        out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    serializer.serialize_str(&out)
}

/// Deserialize 64 hex characters (either case) into a 32-byte key.
pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<[u8; 32], D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_hex(&text).ok_or_else(|| de::Error::custom("expected 64 hexadecimal characters"))
}

fn parse_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        key[index] = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
    }
    Some(key)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Wrapper {
        #[serde(with = "crate::hex")]
        key: [u8; 32],
    }

    #[test]
    fn hex_round_trips_through_json() {
        let key = [
            0xab, 0x01, 0xff, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x0f, 0xee,
            0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
            0xfe, 0xdc, 0xba, 0x98,
        ];
        let json = serde_json::to_string(&Wrapper { key }).unwrap();
        assert_eq!(json, format!("{{\"key\":\"{}\"}}", hex_of(&key)));
        let restored: Wrapper = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.key, key);
    }

    fn hex_of(key: &[u8; 32]) -> String {
        key.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn parse_hex_accepts_both_cases_and_rejects_bad_input() {
        let lower = "ab01ff00123456789abcdef00feeddcba987654321fedcba9876543210abcdef";
        assert_eq!(lower.len(), 64);
        let parsed = parse_hex(lower).unwrap();
        assert_eq!(parsed[0], 0xab);
        assert_eq!(parsed[31], 0xef);
        let upper = lower.to_uppercase();
        assert_eq!(parse_hex(&upper).unwrap(), parsed);
        assert!(parse_hex("short").is_none());
        assert!(parse_hex(&"z".repeat(64)).is_none());
    }
}
