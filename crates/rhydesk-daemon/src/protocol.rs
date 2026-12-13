//! The wire protocol the daemon and a connected controller speak over an
//! established [`rhydesk_transport`] session (task rd12).
//!
//! Before the Noise handshake the controller introduces itself with a bounded
//! plaintext [`Hello`] (its identity public key only); the daemon answers with
//! a [`HelloAck`] before either side runs the handshake. Inside the session
//! every message starts with one kind byte:
//!
//! * [`KIND_REQUEST`] — the controller's [`SessionRequest`] (requested scope),
//! * [`KIND_CONSENT`] — the host's [`ConsentResult`] decision,
//! * [`KIND_FRAME`] — a [`Frame`] video packet streamed to the controller,
//! * [`KIND_INPUT`] — an [`InputEvent`] from the controller.
//!
//! Untrusted input is bounded before parsing (AGENTS.md): the hello exchange is
//! capped at [`HELLO_MAX_BYTES`], frame bodies at [`MAX_FRAME_BODY`], input text
//! at [`INPUT_TEXT_MAX_BYTES`], and unknown kinds or variants are rejected.
//! Consent decisions only ever come from the local host UI — there is no wire
//! message by which a remote session can approve itself.

use serde::{Deserialize, Serialize};

use crate::DaemonError;

/// Version of the plaintext hello exchange this daemon writes and accepts.
pub const HELLO_VERSION: u8 = 1;

/// Largest accepted hello (or hello-ack) frame, in bytes.
pub const HELLO_MAX_BYTES: usize = 512;

/// Kind byte: the controller's session request.
pub const KIND_REQUEST: u8 = 0x01;

/// Kind byte: the host's consent decision.
pub const KIND_CONSENT: u8 = 0x02;

/// Kind byte: a streamed video frame.
pub const KIND_FRAME: u8 = 0x03;

/// Kind byte: a controller input event.
pub const KIND_INPUT: u8 = 0x04;

/// Size of the frame message header: kind, seq, pts, width, height.
pub const FRAME_HEADER_LEN: usize = 1 + 4 + 8 + 4 + 4;

/// Largest video packet body carried inside one transport message.
pub const MAX_FRAME_BODY: usize = rhydesk_transport::MAX_PAYLOAD_BYTES - FRAME_HEADER_LEN;

/// Largest input text event, in bytes.
pub const INPUT_TEXT_MAX_BYTES: usize = 4096;

/// Status strings of the hello ack.
pub const HELLO_STATUS_OK: &str = "ok";
pub const HELLO_STATUS_REFUSED: &str = "refused";

/// The controller's introduction before the handshake: its identity public key
/// (lowercase hex, 32 bytes). The daemon pins exactly this key; the handshake
/// attestation proves the controller holds it, and the grant check binds it to
/// the granted device ID.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u8,
    pub public_key: String,
}

/// The daemon's answer to a hello, sent before the handshake: `ok` starts it,
/// `refused` closes the connection with a reason.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HelloAck {
    pub v: u8,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl HelloAck {
    /// An ack that starts the handshake.
    pub fn ok() -> Self {
        Self {
            v: HELLO_VERSION,
            status: HELLO_STATUS_OK.to_string(),
            reason: None,
        }
    }

    /// An ack that refuses the connection.
    pub fn refused(reason: impl Into<String>) -> Self {
        Self {
            v: HELLO_VERSION,
            status: HELLO_STATUS_REFUSED.to_string(),
            reason: Some(reason.into()),
        }
    }

    /// Whether the ack starts the handshake.
    pub fn is_ok(&self) -> bool {
        self.v == HELLO_VERSION && self.status == HELLO_STATUS_OK
    }
}

/// The controller's request inside the session: the capabilities it wants.
/// Scope names are the canonical ones: `view`, `control`, `clipboard`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRequest {
    pub scope: Vec<String>,
}

impl SessionRequest {
    /// A request for the named scopes.
    pub fn new(scope: &[String]) -> Self {
        Self {
            scope: scope.to_vec(),
        }
    }
}

/// The host's consent decision inside the session. `granted` carries the scope
/// names that were approved; `denied` carries the reason and no scope.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentResult {
    pub granted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ConsentResult {
    /// An approval with the granted scope names.
    pub fn approved(granted: &[String]) -> Self {
        Self {
            granted: granted.to_vec(),
            reason: None,
        }
    }

    /// A denial with the reason.
    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            granted: Vec::new(),
            reason: Some(reason.into()),
        }
    }

    /// Whether the decision approves anything.
    pub fn is_approved(&self) -> bool {
        !self.granted.is_empty()
    }
}

/// One streamed video frame: a seq, a presentation timestamp in milliseconds,
/// the frame size, and the encoded packet bytes (the rd10 encoder's output).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub seq: u32,
    pub pts_ms: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

impl Frame {
    /// A frame with the given metadata and packet bytes.
    pub fn new(seq: u32, pts_ms: u64, width: u32, height: u32, bytes: Vec<u8>) -> Self {
        Self {
            seq,
            pts_ms,
            width,
            height,
            bytes,
        }
    }

    /// The full wire message: kind byte, then the big-endian header fields,
    /// then the packet bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + self.bytes.len());
        out.push(KIND_FRAME);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.pts_ms.to_be_bytes());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }

    /// Parse a frame message, checking every length and the kind byte.
    pub fn decode(message: &[u8]) -> Result<Self, DaemonError> {
        if message.len() < FRAME_HEADER_LEN {
            return Err(DaemonError::Protocol("truncated frame message".into()));
        }
        if message[0] != KIND_FRAME {
            return Err(DaemonError::Protocol("not a frame message".into()));
        }
        let seq = u32::from_be_bytes(message[1..5].try_into().expect("length checked"));
        let pts_ms = u64::from_be_bytes(message[5..13].try_into().expect("length checked"));
        let width = u32::from_be_bytes(message[13..17].try_into().expect("length checked"));
        let height = u32::from_be_bytes(message[17..21].try_into().expect("length checked"));
        Ok(Self {
            seq,
            pts_ms,
            width,
            height,
            bytes: message[FRAME_HEADER_LEN..].to_vec(),
        })
    }
}

/// The mouse buttons an input event can name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// One input event from the controller (design section 06: pointer, keyboard,
/// scroll; text is mapped to keysyms by the input backend).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputEvent {
    PointerMove { x: u16, y: u16 },
    Button { button: MouseButton, down: bool },
    Scroll { delta: i32 },
    Key { keysym: u32, down: bool },
    Text { text: String },
}

impl InputEvent {
    /// Parse an input event message, enforcing the text bound.
    pub fn decode(message: &[u8]) -> Result<Self, DaemonError> {
        let event: Self = serde_json::from_slice(message)
            .map_err(|error| DaemonError::Protocol(format!("malformed input event: {error}")))?;
        if let Self::Text { text } = &event {
            if text.len() > INPUT_TEXT_MAX_BYTES {
                return Err(DaemonError::Protocol(format!(
                    "input text exceeds {INPUT_TEXT_MAX_BYTES} bytes"
                )));
            }
        }
        Ok(event)
    }
}

/// The kind byte that starts a session message.
pub fn message_kind(message: &[u8]) -> Result<u8, DaemonError> {
    message
        .first()
        .copied()
        .ok_or_else(|| DaemonError::Protocol("empty session message".into()))
}

/// Write a length-prefixed message, refusing to write more than `max` bytes.
pub fn write_bounded(
    stream: &mut impl std::io::Write,
    bytes: &[u8],
    max: usize,
) -> Result<(), DaemonError> {
    if bytes.len() > max {
        return Err(DaemonError::Protocol(format!(
            "message of {} bytes exceeds the limit of {max}",
            bytes.len()
        )));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| DaemonError::Protocol("message too long to frame".into()))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()?;
    Ok(())
}

/// Read a length-prefixed message, rejecting a declared length above `max`
/// before reading any body bytes.
pub fn read_bounded(stream: &mut impl std::io::Read, max: usize) -> Result<Vec<u8>, DaemonError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let declared = u32::from_be_bytes(len_buf);
    let len = usize::try_from(declared)
        .map_err(|_| DaemonError::Protocol("message length out of range".into()))?;
    if len > max {
        return Err(DaemonError::Protocol(format!(
            "message of {len} bytes exceeds the limit of {max}"
        )));
    }
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Lowercase hex display.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Parse lowercase or uppercase hex; odd length or non-hex is `None`.
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = (bytes[index] as char).to_digit(16)?;
        let low = (bytes[index + 1] as char).to_digit(16)?;
        out.push((high * 16 + low) as u8);
        index += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn hello_acks_round_trip_and_reject_unknown_fields() {
        let ok = serde_json::to_vec(&HelloAck::ok()).unwrap();
        let parsed: HelloAck = serde_json::from_slice(&ok).unwrap();
        assert!(parsed.is_ok());

        let refused = serde_json::to_vec(&HelloAck::refused("access revoked")).unwrap();
        let parsed: HelloAck = serde_json::from_slice(&refused).unwrap();
        assert!(!parsed.is_ok());
        assert_eq!(parsed.reason.as_deref(), Some("access revoked"));

        let unknown = br#"{"v":1,"status":"ok","extra":1}"#;
        assert!(serde_json::from_slice::<HelloAck>(unknown).is_err());
    }

    #[test]
    fn frames_round_trip_and_reject_truncation() {
        let frame = Frame::new(7, 123_456, 1920, 1080, vec![0xAA; 100]);
        let encoded = frame.encode();
        let decoded = Frame::decode(&encoded).unwrap();
        assert_eq!(decoded, frame);

        assert!(Frame::decode(&encoded[..FRAME_HEADER_LEN - 1]).is_err());
        assert!(Frame::decode(b"not a frame").is_err());
    }

    #[test]
    fn frame_body_is_capped_below_the_transport_payload_limit() {
        const { assert!(MAX_FRAME_BODY < rhydesk_transport::MAX_PAYLOAD_BYTES) };
        assert_eq!(
            MAX_FRAME_BODY,
            rhydesk_transport::MAX_PAYLOAD_BYTES - FRAME_HEADER_LEN
        );
    }

    #[test]
    fn every_input_event_variant_round_trips() {
        let events = [
            InputEvent::PointerMove { x: 10, y: 20 },
            InputEvent::Button {
                button: MouseButton::Left,
                down: true,
            },
            InputEvent::Scroll { delta: -2 },
            InputEvent::Key {
                keysym: 0x61,
                down: false,
            },
            InputEvent::Text {
                text: "hi".to_string(),
            },
        ];
        for event in &events {
            let json = serde_json::to_vec(event).unwrap();
            let parsed = InputEvent::decode(&json).unwrap();
            assert_eq!(&parsed, event);
        }
    }

    #[test]
    fn unknown_input_kinds_and_oversized_text_are_rejected() {
        assert!(InputEvent::decode(br#"{"kind":"teleport","x":1}"#).is_err());
        assert!(InputEvent::decode(b"{}").is_err());
        let long = "x".repeat(INPUT_TEXT_MAX_BYTES + 1);
        let json = serde_json::to_vec(&InputEvent::Text { text: long }).unwrap();
        assert!(InputEvent::decode(&json).is_err());
    }

    #[test]
    fn bounded_framing_round_trips_and_rejects_oversized_declarations() {
        let mut buffer = Vec::new();
        write_bounded(&mut buffer, b"hello", HELLO_MAX_BYTES).unwrap();
        let mut cursor = Cursor::new(buffer);
        assert_eq!(
            read_bounded(&mut cursor, HELLO_MAX_BYTES).unwrap(),
            b"hello"
        );

        let mut lying = Vec::new();
        lying.extend_from_slice(&600u32.to_be_bytes());
        lying.extend_from_slice(b"short");
        let mut cursor = Cursor::new(lying);
        assert!(read_bounded(&mut cursor, HELLO_MAX_BYTES).is_err());
    }

    #[test]
    fn hex_round_trips_and_rejects_odd_length() {
        assert_eq!(hex_encode(&[0x00, 0xff, 0xa5]), "00ffa5");
        assert_eq!(hex_decode("00FFA5"), Some(vec![0x00, 0xff, 0xa5]));
        assert_eq!(hex_decode("abc"), None);
    }
}
