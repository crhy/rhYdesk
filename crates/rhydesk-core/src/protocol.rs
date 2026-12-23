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
//! * [`KIND_INPUT`] — an [`InputEvent`] from the controller,
//! * [`KIND_ENDPOINTS`] — the host's [`EndpointList`] of reachable addresses,
//!   offered once right after the handshake (design 04),
//! * [`KIND_KEYFRAME`] — the controller's request for a keyframe (issue #17),
//! * [`KIND_CLIPBOARD`] — one side's copied text, in either direction (issue
//!   #20), carried as plain UTF-8 bytes capped at [`CLIPBOARD_TEXT_MAX_BYTES`].
//!
//! Untrusted input is bounded before parsing (AGENTS.md): the hello exchange is
//! capped at [`HELLO_MAX_BYTES`], frame chunks at [`MAX_CHUNK_BODY`], reassembled
//! frames at [`MAX_FRAME_BYTES`] and [`MAX_FRAME_CHUNKS`], input text at
//! [`INPUT_TEXT_MAX_BYTES`], and unknown kinds or variants are rejected.
//! Consent decisions only ever come from the local host UI — there is no wire
//! message by which a remote session can approve itself.
//!
//! The transport splits any message larger than its payload limit into several
//! messages (task rd22), so a frame bigger than one message would arrive
//! fragmented. [`Frame::chunks`] therefore cuts every frame into messages no
//! larger than the transport's own limit, and [`FrameAssembler`] reassembles
//! them with bounded memory: a frame that exceeds [`MAX_FRAME_BYTES`] or
//! [`MAX_FRAME_CHUNKS`], or whose chunks arrive out of order, is dropped and
//! counted, never buffered without bound.

use serde::{Deserialize, Serialize};

use crate::CoreError;

/// Version of the plaintext hello exchange this daemon writes and accepts.
pub const HELLO_VERSION: u8 = 1;

/// Largest accepted hello (or hello-ack) frame, in bytes.
pub const HELLO_MAX_BYTES: usize = 512;

/// Kind byte: the controller's session request.
pub const KIND_REQUEST: u8 = 0x01;

/// Kind byte: the host's consent decision.
pub const KIND_CONSENT: u8 = 0x02;

/// Seconds a host may take to answer the consent prompt before it denies (the
/// host's rule, design 06). The controller waits past this window plus a grace
/// before it gives up on a decision, so both ends share one constant.
pub const CONSENT_TIMEOUT_SECS: u64 = 60;

/// Kind byte: a streamed video frame.
pub const KIND_FRAME: u8 = 0x03;

/// Kind byte: a controller input event.
pub const KIND_INPUT: u8 = 0x04;

/// Kind byte: the host's endpoint hints, offered once right after the
/// handshake so the controller re-learns the host's reachable addresses
/// (design 04). The controller never trusts an address it has not seen inside
/// a verified session.
pub const KIND_ENDPOINTS: u8 = 0x05;

/// Kind byte: the controller asks the host for a keyframe (issue #17). The
/// host encodes the next frame as a keyframe, so a viewer whose decoder lost a
/// reference resyncs at once instead of waiting for the next periodic one. It
/// carries no payload; a host that does not understand it ignores the record.
pub const KIND_KEYFRAME: u8 = 0x06;

/// Kind byte: one side's copied clipboard text (issue #20). Either end sends
/// it when its clipboard changed and the session was granted clipboard; the
/// payload is the text's UTF-8 bytes and nothing else. A peer that does not
/// understand the kind ignores the record.
pub const KIND_CLIPBOARD: u8 = 0x07;

/// Largest clipboard text one [`KIND_CLIPBOARD`] message carries (issue #20):
/// it fits one transport message with room for the kind byte, and larger texts
/// stay local. The session's clipboard worker uses the same bound, so a text
/// that arrives is one the sender could send.
pub const CLIPBOARD_TEXT_MAX_BYTES: usize = 60 * 1024;

/// Largest endpoint-hint message the controller accepts, in bytes.
pub const ENDPOINTS_MAX_BYTES: usize = 1024;

/// Most endpoint hints one session offers (design 04: a bounded list).
pub const MAX_ENDPOINTS: usize = 8;

/// Codec byte: the frame was encoded with VP8.
pub const CODEC_VP8: u8 = 1;

/// Codec byte: the frame was encoded with VP9.
pub const CODEC_VP9: u8 = 2;

/// Codec byte: the frame is H.264 (Annex B, Constrained Baseline; the host
/// encodes it on an NVIDIA GPU through NVENC).
pub const CODEC_H264: u8 = 3;

/// Most codec bytes a session request may list (bounded untrusted input).
pub const MAX_REQUEST_CODECS: usize = 8;

/// The highest viewer display rate a session request may advertise in Hz
/// (issue #33, bounded untrusted input): anything above is treated as this.
pub const MAX_VIEWER_RATE_HZ: u16 = 240;

/// The codecs this build's viewer decodes, best first, as sent in a
/// [`SessionRequest`]. Desktop builds decode H.264 (openh264); the Android
/// controller is built without it for now.
pub fn viewer_codecs() -> &'static [u8] {
    #[cfg(not(target_os = "android"))]
    {
        &[CODEC_H264, CODEC_VP9, CODEC_VP8]
    }
    #[cfg(target_os = "android")]
    {
        &[CODEC_VP9, CODEC_VP8]
    }
}

/// Size of the frame message header: kind, codec, seq, pts, width, height,
/// chunk count and chunk index (task rd22).
pub const FRAME_HEADER_LEN: usize = 1 + 1 + 4 + 8 + 4 + 4 + 4 + 4;

/// Most chunks one frame may have (task rd22: bounded reassembly).
pub const MAX_FRAME_CHUNKS: usize = 128;

/// Largest reassembled frame the controller will buffer, in bytes (task rd22:
/// a frame above this is dropped, never grown without bound).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Largest video chunk body carried inside one transport message, so the
/// transport never has to split a frame chunk further (task rd22).
pub const MAX_CHUNK_BODY: usize = rhydesk_transport::MAX_PAYLOAD_BYTES - FRAME_HEADER_LEN;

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
    /// The codec bytes the viewer can decode, best first. Absent (an older
    /// viewer, or the phone) means VP8/VP9 only. A host before this field
    /// refuses a request that carries it (`deny_unknown_fields`), so new
    /// viewers need hosts from the same release; the formats are not frozen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub codecs: Vec<u8>,
    /// The viewer's display refresh in Hz (issue #33): the rate the viewer
    /// presents frames at, which the host caps its capture by. Absent (an
    /// older viewer) means the host keeps its default schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_hz: Option<u16>,
    /// The viewer's display size in pixels, advertised with the rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl SessionRequest {
    /// A request for the named scopes, with no codec list (VP8/VP9 only) and
    /// no display preferences.
    pub fn new(scope: &[String]) -> Self {
        Self {
            scope: scope.to_vec(),
            codecs: Vec::new(),
            rate_hz: None,
            width: None,
            height: None,
        }
    }

    /// A request for the named scopes that lists the codecs this build's
    /// viewer decodes.
    pub fn with_viewer_codecs(scope: &[String]) -> Self {
        Self {
            scope: scope.to_vec(),
            codecs: viewer_codecs().to_vec(),
            rate_hz: None,
            width: None,
            height: None,
        }
    }

    /// Whether the viewer said it decodes `codec`. A list longer than
    /// [`MAX_REQUEST_CODECS`] is treated as no list at all.
    pub fn accepts(&self, codec: u8) -> bool {
        if self.codecs.len() > MAX_REQUEST_CODECS {
            return codec == CODEC_VP8 || codec == CODEC_VP9;
        }
        if self.codecs.is_empty() {
            return codec == CODEC_VP8 || codec == CODEC_VP9;
        }
        self.codecs.contains(&codec)
    }

    /// The capture rate the viewer asked for (issue #33), bounded: `None`
    /// when the viewer advertised no rate or an unusable one, else its rate
    /// clamped to 1..=[`MAX_VIEWER_RATE_HZ`].
    pub fn desired_rate_hz(&self) -> Option<u16> {
        self.rate_hz
            .filter(|rate| *rate > 0)
            .map(|rate| rate.min(MAX_VIEWER_RATE_HZ))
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

/// One side's copied text as a [`KIND_CLIPBOARD`] message (issue #20): the kind
/// byte followed by the text's UTF-8 bytes, and nothing else. Text longer than
/// [`CLIPBOARD_TEXT_MAX_BYTES`] is refused, so a sender never frames more than
/// one transport message carries.
pub fn clipboard_message(text: &str) -> Result<Vec<u8>, CoreError> {
    if text.len() > CLIPBOARD_TEXT_MAX_BYTES {
        return Err(CoreError::Argument(format!(
            "clipboard text exceeds {CLIPBOARD_TEXT_MAX_BYTES} bytes"
        )));
    }
    let mut message = Vec::with_capacity(1 + text.len());
    message.push(KIND_CLIPBOARD);
    message.extend_from_slice(text.as_bytes());
    Ok(message)
}

/// The text of a [`KIND_CLIPBOARD`] message: bounded before it is used and
/// checked as UTF-8 (AGENTS.md: untrusted input is bounded before parsing).
pub fn clipboard_text(message: &[u8]) -> Result<String, CoreError> {
    let bytes = message
        .get(1..)
        .ok_or_else(|| CoreError::Protocol("an empty clipboard message".into()))?;
    if bytes.len() > CLIPBOARD_TEXT_MAX_BYTES {
        return Err(CoreError::Protocol(format!(
            "clipboard text exceeds {CLIPBOARD_TEXT_MAX_BYTES} bytes"
        )));
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|_| CoreError::Protocol("clipboard text is not UTF-8".into()))
}

/// The host's reachable addresses, offered once right after the handshake
/// (design 04): concrete dialable `host:port` strings at the daemon's port,
/// never a wildcard. The controller learns a changed address only through a
/// session it has verified.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointList {
    pub endpoints: Vec<String>,
}

/// The endpoint hints for `port`: every address in `addresses` as a concrete
/// `host:port` string, capped at [`MAX_ENDPOINTS`]. An unspecified address is
/// never a hint — it is not a route a peer can answer on.
pub fn endpoint_hints(addresses: &[std::net::IpAddr], port: u16) -> Vec<String> {
    addresses
        .iter()
        .filter(|addr| !addr.is_unspecified())
        .take(MAX_ENDPOINTS)
        .map(|addr| std::net::SocketAddr::from((*addr, port)).to_string())
        .collect()
}

/// One streamed video frame: a seq, a presentation timestamp in milliseconds,
/// the frame size, the codec that encoded it ([`CODEC_VP8`] or [`CODEC_VP9`]),
/// and the encoded packet bytes (the rd10 encoder's output).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub seq: u32,
    pub pts_ms: u64,
    pub width: u32,
    pub height: u32,
    pub codec: u8,
    pub bytes: Vec<u8>,
}

impl Frame {
    /// A VP9 frame with the given metadata and packet bytes.
    pub fn new(seq: u32, pts_ms: u64, width: u32, height: u32, bytes: Vec<u8>) -> Self {
        Self::with_codec(CODEC_VP9, seq, pts_ms, width, height, bytes)
    }

    /// A frame with the given metadata, codec and packet bytes.
    pub fn with_codec(
        codec: u8,
        seq: u32,
        pts_ms: u64,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            seq,
            pts_ms,
            width,
            height,
            codec,
            bytes,
        }
    }

    /// How many transport messages this frame is cut into (task rd22).
    pub fn chunk_count(&self) -> usize {
        self.bytes.len().div_ceil(MAX_CHUNK_BODY).max(1)
    }

    /// The frame as one or more transport messages, each no larger than the
    /// transport's own payload limit, so the transport never splits a chunk
    /// further (task rd22). Every message carries the full header plus one
    /// slice of the packet bytes.
    pub fn chunks(&self) -> Vec<Vec<u8>> {
        let total = self.chunk_count();
        let mut out = Vec::with_capacity(total);
        for index in 0..total {
            let start = index * MAX_CHUNK_BODY;
            let end = (start + MAX_CHUNK_BODY).min(self.bytes.len());
            let mut message = Vec::with_capacity(FRAME_HEADER_LEN + end - start);
            message.push(KIND_FRAME);
            message.push(self.codec);
            message.extend_from_slice(&self.seq.to_be_bytes());
            message.extend_from_slice(&self.pts_ms.to_be_bytes());
            message.extend_from_slice(&self.width.to_be_bytes());
            message.extend_from_slice(&self.height.to_be_bytes());
            message.extend_from_slice(&(total as u32).to_be_bytes());
            message.extend_from_slice(&(index as u32).to_be_bytes());
            message.extend_from_slice(&self.bytes[start..end]);
            out.push(message);
        }
        out
    }

    /// The full wire message as a single chunk. Only valid for frames up to
    /// [`MAX_CHUNK_BODY`] bytes; larger frames go through [`Frame::chunks`].
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + self.bytes.len());
        out.push(KIND_FRAME);
        out.push(self.codec);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.pts_ms.to_be_bytes());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }

    /// Parse a single-chunk frame message, checking every length, the kind
    /// byte and that the message carries exactly one chunk.
    pub fn decode(message: &[u8]) -> Result<Self, CoreError> {
        let header = frame_header(message)?;
        if header.chunk_count != 1 || header.chunk_index != 0 {
            return Err(CoreError::Protocol(
                "a complete frame message carries exactly one chunk".into(),
            ));
        }
        Ok(Self {
            seq: header.seq,
            pts_ms: header.pts_ms,
            width: header.width,
            height: header.height,
            codec: header.codec,
            bytes: message[FRAME_HEADER_LEN..].to_vec(),
        })
    }
}

/// The parsed header of one frame chunk message (task rd22).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameHeader {
    codec: u8,
    seq: u32,
    pts_ms: u64,
    width: u32,
    height: u32,
    chunk_count: usize,
    chunk_index: usize,
}

/// Parse and bound-check a frame chunk header: kind, codec, seq, pts, size and
/// chunk fields, all big-endian (task rd22).
fn frame_header(message: &[u8]) -> Result<FrameHeader, CoreError> {
    if message.len() < FRAME_HEADER_LEN {
        return Err(CoreError::Protocol("truncated frame message".into()));
    }
    if message[0] != KIND_FRAME {
        return Err(CoreError::Protocol("not a frame message".into()));
    }
    Ok(FrameHeader {
        codec: message[1],
        seq: u32::from_be_bytes(message[2..6].try_into().expect("length checked")),
        pts_ms: u64::from_be_bytes(message[6..14].try_into().expect("length checked")),
        width: u32::from_be_bytes(message[14..18].try_into().expect("length checked")),
        height: u32::from_be_bytes(message[18..22].try_into().expect("length checked")),
        chunk_count: u32::from_be_bytes(message[22..26].try_into().expect("length checked"))
            as usize,
        chunk_index: u32::from_be_bytes(message[26..30].try_into().expect("length checked"))
            as usize,
    })
}

/// One frame still being reassembled from its chunks (task rd22).
struct PendingFrame {
    codec: u8,
    seq: u32,
    pts_ms: u64,
    width: u32,
    height: u32,
    chunk_count: usize,
    next_index: usize,
    bytes: Vec<u8>,
}

/// Reassembles chunked frame messages into complete [`Frame`]s with bounded
/// memory (task rd22): at most one frame is in flight, its bytes are capped at
/// [`MAX_FRAME_BYTES`], and a frame that overflows the chunk count, exceeds the
/// size cap, or whose chunks arrive out of order is dropped and counted.
#[derive(Default)]
pub struct FrameAssembler {
    pending: Option<PendingFrame>,
    dropped: u64,
    /// True once a frame was dropped for exceeding [`MAX_FRAME_BYTES`]: the
    /// rest of that frame's chunks arrive next (messages keep their order) and
    /// are discarded without counting again, so `dropped` counts frames, not
    /// chunk events. A chunk zero or a complete frame resets it.
    overflow_dropped: bool,
}

impl FrameAssembler {
    /// A new empty assembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many frames were dropped (overflow, out of order or superseded).
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Feed one frame chunk message. `Ok(None)` while a frame is incomplete,
    /// `Ok(Some(frame))` when its last chunk lands, `Err` on a malformed or
    /// wrong-kind message.
    pub fn feed(&mut self, message: &[u8]) -> Result<Option<Frame>, CoreError> {
        let header = frame_header(message)?;
        let chunk_count = header.chunk_count;
        let chunk_index = header.chunk_index;

        // Bounds first (task rd22): a frame that can never fit is refused whole.
        if chunk_count == 0 || chunk_count > MAX_FRAME_CHUNKS {
            self.drop_pending();
            self.overflow_dropped = false;
            return Ok(None);
        }
        if chunk_count == 1 {
            // A complete frame supersedes anything half-received.
            self.drop_pending();
            self.overflow_dropped = false;
            return Ok(Some(Frame::with_codec(
                header.codec,
                header.seq,
                header.pts_ms,
                header.width,
                header.height,
                message[FRAME_HEADER_LEN..].to_vec(),
            )));
        }
        if chunk_index >= chunk_count {
            self.drop_pending();
            return Ok(None);
        }

        // In-order append, or the slot restarts with chunk zero.
        let appendable = self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.next_index == chunk_index);
        if !appendable {
            if self.pending.is_some() || (chunk_index != 0 && !self.overflow_dropped) {
                // An incomplete frame was abandoned, or a stray chunk arrived.
                self.dropped += 1;
            }
            self.pending = None;
        }

        if chunk_index == 0 {
            // Chunk zero starts the frame and carries its first body slice.
            self.overflow_dropped = false;
            self.pending = Some(PendingFrame {
                codec: header.codec,
                seq: header.seq,
                pts_ms: header.pts_ms,
                width: header.width,
                height: header.height,
                chunk_count,
                next_index: 1,
                bytes: message[FRAME_HEADER_LEN..].to_vec(),
            });
        } else {
            // A non-zero chunk only appends into its own matching slot; a
            // stray one (no frame, or a gap) was already counted above.
            let Some(pending) = self.pending.as_mut() else {
                return Ok(None);
            };
            let chunk = &message[FRAME_HEADER_LEN..];
            if pending.bytes.len() + chunk.len() > MAX_FRAME_BYTES {
                // The frame cannot fit: drop it and stop buffering it.
                self.pending = None;
                self.dropped += 1;
                self.overflow_dropped = true;
                return Ok(None);
            }
            pending.bytes.extend_from_slice(chunk);
            pending.next_index += 1;
        }

        if let Some(pending) = self.pending.as_ref() {
            if pending.next_index == pending.chunk_count {
                let done = self.pending.take().expect("just checked");
                return Ok(Some(Frame {
                    codec: done.codec,
                    seq: done.seq,
                    pts_ms: done.pts_ms,
                    width: done.width,
                    height: done.height,
                    bytes: done.bytes,
                }));
            }
        }
        Ok(None)
    }

    /// Abandon the half-received frame, counting it as dropped.
    fn drop_pending(&mut self) {
        if self.pending.take().is_some() {
            self.dropped += 1;
        }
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
    pub fn decode(message: &[u8]) -> Result<Self, CoreError> {
        let event: Self = serde_json::from_slice(message)
            .map_err(|error| CoreError::Protocol(format!("malformed input event: {error}")))?;
        if let Self::Text { text } = &event {
            if text.len() > INPUT_TEXT_MAX_BYTES {
                return Err(CoreError::Protocol(format!(
                    "input text exceeds {INPUT_TEXT_MAX_BYTES} bytes"
                )));
            }
        }
        Ok(event)
    }
}

/// The kind byte that starts a session message.
pub fn message_kind(message: &[u8]) -> Result<u8, CoreError> {
    message
        .first()
        .copied()
        .ok_or_else(|| CoreError::Protocol("empty session message".into()))
}

/// Write a length-prefixed message, refusing to write more than `max` bytes.
pub fn write_bounded(
    stream: &mut impl std::io::Write,
    bytes: &[u8],
    max: usize,
) -> Result<(), CoreError> {
    if bytes.len() > max {
        return Err(CoreError::Protocol(format!(
            "message of {} bytes exceeds the limit of {max}",
            bytes.len()
        )));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| CoreError::Protocol("message too long to frame".into()))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()?;
    Ok(())
}

/// Read a length-prefixed message, rejecting a declared length above `max`
/// before reading any body bytes.
pub fn read_bounded(stream: &mut impl std::io::Read, max: usize) -> Result<Vec<u8>, CoreError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let declared = u32::from_be_bytes(len_buf);
    let len = usize::try_from(declared)
        .map_err(|_| CoreError::Protocol("message length out of range".into()))?;
    if len > max {
        return Err(CoreError::Protocol(format!(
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

    #[test]
    fn a_session_request_without_codecs_means_vp8_and_vp9_only() {
        let old: SessionRequest = serde_json::from_str(r#"{"scope":["view"]}"#).unwrap();
        assert!(old.accepts(CODEC_VP9) && old.accepts(CODEC_VP8));
        assert!(!old.accepts(CODEC_H264));
        // And a request without codecs serializes exactly as before.
        let json = serde_json::to_string(&SessionRequest::new(&["view".into()])).unwrap();
        assert_eq!(json, r#"{"scope":["view"]}"#);
    }

    #[test]
    fn a_session_request_lists_the_viewer_codecs_and_bounds_them() {
        let request = SessionRequest::with_viewer_codecs(&["view".into()]);
        let round: SessionRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert_eq!(round.codecs, viewer_codecs());
        #[cfg(not(target_os = "android"))]
        assert!(round.accepts(CODEC_H264));
        let flood = SessionRequest {
            scope: vec!["view".into()],
            codecs: vec![CODEC_H264; MAX_REQUEST_CODECS + 1],
            rate_hz: None,
            width: None,
            height: None,
        };
        assert!(!flood.accepts(CODEC_H264), "an oversized list is ignored");
        assert!(flood.accepts(CODEC_VP9));
    }

    #[test]
    fn a_session_request_advertises_the_viewer_rate_and_size() {
        // Issue #33: the rate and size are optional; an older viewer sends
        // neither and the wire form is exactly what it was before.
        let old: SessionRequest = serde_json::from_str(r#"{"scope":["view"]}"#).unwrap();
        assert_eq!(old.rate_hz, None);
        assert_eq!(old.width, None);
        assert_eq!(old.height, None);
        assert_eq!(old.desired_rate_hz(), None);

        let request = SessionRequest {
            scope: vec!["view".into()],
            codecs: vec![CODEC_H264],
            rate_hz: Some(120),
            width: Some(2560),
            height: Some(1440),
        };
        let json = serde_json::to_string(&request).unwrap();
        let round: SessionRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(round.rate_hz, Some(120));
        assert_eq!(round.width, Some(2560));
        assert_eq!(round.height, Some(1440));
        assert_eq!(round.desired_rate_hz(), Some(120));

        // The bounds on untrusted input: zero is no preference, and a rate
        // above the cap is treated as the cap.
        let zero = SessionRequest {
            rate_hz: Some(0),
            ..SessionRequest::new(&["view".into()])
        };
        assert_eq!(zero.desired_rate_hz(), None);
        let wild = SessionRequest {
            rate_hz: Some(u16::MAX),
            ..SessionRequest::new(&["view".into()])
        };
        assert_eq!(wild.desired_rate_hz(), Some(MAX_VIEWER_RATE_HZ));
    }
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
    fn endpoint_hints_are_concrete_routes_and_never_a_wildcard() {
        // design 04: hints are concrete dialable addresses at the service
        // port; an unspecified address is not a route. IPv6 carries brackets.
        let addresses = vec![
            std::net::IpAddr::from(std::net::Ipv4Addr::new(10, 0, 0, 5)),
            std::net::IpAddr::from(std::net::Ipv4Addr::UNSPECIFIED),
            std::net::IpAddr::from(std::net::Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1)),
        ];
        assert_eq!(
            endpoint_hints(&addresses, 21001),
            vec!["10.0.0.5:21001".to_string(), "[fd00::1]:21001".to_string()],
        );
    }

    #[test]
    fn endpoint_lists_are_bounded() {
        // At most MAX_ENDPOINTS hints, and the encoded form stays within
        // ENDPOINTS_MAX_BYTES; unknown fields are refused.
        let addresses: Vec<std::net::IpAddr> = (0..20)
            .map(|i| std::net::IpAddr::from(std::net::Ipv4Addr::new(10, 0, i, 1)))
            .collect();
        let hints = endpoint_hints(&addresses, 21001);
        assert_eq!(hints.len(), MAX_ENDPOINTS);
        let encoded = serde_json::to_vec(&EndpointList { endpoints: hints }).unwrap();
        assert!(encoded.len() <= ENDPOINTS_MAX_BYTES);

        let unknown = br#"{"endpoints":[],"extra":1}"#;
        assert!(serde_json::from_slice::<EndpointList>(unknown).is_err());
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
    fn chunk_bodies_are_capped_below_the_transport_payload_limit() {
        const { assert!(MAX_CHUNK_BODY < rhydesk_transport::MAX_PAYLOAD_BYTES) };
        assert_eq!(
            MAX_CHUNK_BODY,
            rhydesk_transport::MAX_PAYLOAD_BYTES - FRAME_HEADER_LEN
        );
    }

    /// One VP9 chunk message at pts 0 with the given header fields and body
    /// (task rd22).
    fn chunk_message(
        seq: u32,
        width: u32,
        height: u32,
        count: u32,
        index: u32,
        body: &[u8],
    ) -> Vec<u8> {
        let mut message = vec![KIND_FRAME, CODEC_VP9];
        message.extend_from_slice(&seq.to_be_bytes());
        message.extend_from_slice(&0u64.to_be_bytes());
        message.extend_from_slice(&width.to_be_bytes());
        message.extend_from_slice(&height.to_be_bytes());
        message.extend_from_slice(&count.to_be_bytes());
        message.extend_from_slice(&index.to_be_bytes());
        message.extend_from_slice(body);
        message
    }

    #[test]
    fn frames_reassemble_from_chunks_in_order() {
        let frame = Frame::with_codec(CODEC_VP9, 9, 500, 640, 480, vec![0xAB; 300]);
        let mut assembler = FrameAssembler::new();
        let chunks = frame.chunks();
        assert_eq!(chunks.len(), 1); // 300 bytes fit one chunk
        assert_eq!(assembler.feed(&chunks[0]).unwrap(), Some(frame));
        assert_eq!(assembler.dropped(), 0);

        // A multi-chunk frame: cut it beyond one chunk's body.
        let big = Frame::with_codec(
            CODEC_VP8,
            10,
            533,
            1920,
            1080,
            vec![7u8; MAX_CHUNK_BODY + 5],
        );
        let chunks = big.chunks();
        assert_eq!(chunks.len(), 2);
        assert!(assembler.feed(&chunks[0]).unwrap().is_none());
        let done = assembler
            .feed(&chunks[1])
            .unwrap()
            .expect("last chunk completes");
        assert_eq!(done, big);
    }

    #[test]
    fn a_1080p_keyframe_round_trips_through_bounded_chunks() {
        // Task rd22: prove with a large 1080p keyframe that the chunks stay
        // within the transport's message limit, the chunk count stays bounded,
        // the total stays within the frame cap, and reassembly is exact.
        let keyframe = Frame::with_codec(CODEC_VP9, 0, 0, 1920, 1080, vec![0x5A; 600_000]);
        let chunks = keyframe.chunks();
        assert!(chunks.len() <= MAX_FRAME_CHUNKS);
        for chunk in &chunks {
            assert!(
                chunk.len() <= rhydesk_transport::MAX_PAYLOAD_BYTES,
                "a chunk of {} bytes would be split further by the transport",
                chunk.len()
            );
        }
        assert!(keyframe.bytes.len() <= MAX_FRAME_BYTES);

        let mut assembler = FrameAssembler::new();
        let mut done = None;
        for chunk in &chunks {
            done = assembler.feed(chunk).unwrap().or(done);
        }
        assert_eq!(done, Some(keyframe));
        assert_eq!(assembler.dropped(), 0);
    }

    #[test]
    fn a_frame_with_more_chunks_than_the_maximum_is_dropped() {
        let mut assembler = FrameAssembler::new();
        let message = chunk_message(1, 640, 480, MAX_FRAME_CHUNKS as u32 + 1, 0, &[1]);
        assert!(assembler.feed(&message).unwrap().is_none());
        assert_eq!(assembler.dropped(), 0); // nothing was buffered to drop

        // A half frame superseded by one that can never fit counts as dropped.
        let half = chunk_message(2, 640, 480, 3, 0, &[2]);
        assert!(assembler.feed(&half).unwrap().is_none());
        let too_many = chunk_message(3, 640, 480, MAX_FRAME_CHUNKS as u32 + 1, 0, &[3]);
        assert!(assembler.feed(&too_many).unwrap().is_none());
        assert_eq!(assembler.dropped(), 1);
    }

    #[test]
    fn a_frame_larger_than_the_maximum_is_dropped_not_buffered() {
        // Task rd22: chunks that would push the frame past MAX_FRAME_BYTES are
        // dropped at the cap, so memory stays bounded.
        let mut assembler = FrameAssembler::new();
        let count = (MAX_FRAME_BYTES / MAX_CHUNK_BODY) as u32 + 2;
        assert!((count as usize) <= MAX_FRAME_CHUNKS);
        let mut done = None;
        for index in 0..count {
            done = assembler
                .feed(&chunk_message(
                    4,
                    1920,
                    1080,
                    count,
                    index,
                    &[9; MAX_CHUNK_BODY],
                ))
                .unwrap()
                .or(done);
        }
        assert!(done.is_none());
        assert_eq!(assembler.dropped(), 1);
    }

    #[test]
    fn out_of_order_chunks_drop_the_frame() {
        let mut assembler = FrameAssembler::new();
        let frame = Frame::with_codec(CODEC_VP9, 5, 100, 640, 480, vec![3u8; MAX_CHUNK_BODY + 10]);
        let chunks = frame.chunks();
        assert_eq!(chunks.len(), 2);

        // The second chunk arrives first: nothing can be appended yet.
        assert!(assembler.feed(&chunks[1]).unwrap().is_none());
        assert_eq!(assembler.dropped(), 1); // the stray chunk
                                            // Chunk zero starts a fresh frame; chunk one completes it.
        assert!(assembler.feed(&chunks[0]).unwrap().is_none());
        assert_eq!(assembler.feed(&chunks[1]).unwrap(), Some(frame));
        assert_eq!(assembler.dropped(), 1);
    }

    #[test]
    fn a_new_frame_supersedes_an_incomplete_one() {
        let mut assembler = FrameAssembler::new();
        let partial = chunk_message(6, 640, 480, 3, 0, &[1; 10]);
        assert!(assembler.feed(&partial).unwrap().is_none());
        let whole = Frame::new(7, 33, 640, 480, vec![2; 20]);
        assert_eq!(assembler.feed(&whole.encode()).unwrap(), Some(whole));
        assert_eq!(assembler.dropped(), 1); // the superseded partial
    }

    #[test]
    fn a_multi_chunk_message_is_not_a_complete_frame() {
        // decode() only accepts single-chunk messages (task rd22).
        let message = chunk_message(1, 640, 480, 2, 0, &[1]);
        assert!(Frame::decode(&message).is_err());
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

    /// Issue #20: a copied text rides one message as plain UTF-8, unchanged -
    /// accents, a non-Latin script, several lines and an emoji.
    #[test]
    fn clipboard_text_round_trips_unchanged() {
        let text = "café ✓ 日本語\nsecond line 🎉";
        let message = clipboard_message(text).unwrap();
        assert_eq!(message[0], KIND_CLIPBOARD);
        assert_eq!(message.len(), 1 + text.len());
        assert_eq!(clipboard_text(&message).unwrap(), text);
    }

    /// The bound is checked on both sides: a sender refuses more than one
    /// message carries, and a receiver refuses a peer that sends more.
    #[test]
    fn oversized_clipboard_text_is_refused_before_and_after() {
        let big = "x".repeat(CLIPBOARD_TEXT_MAX_BYTES + 1);
        assert!(clipboard_message(&big).is_err());
        assert!(clipboard_message(&"x".repeat(CLIPBOARD_TEXT_MAX_BYTES)).is_ok());

        let mut oversized = vec![KIND_CLIPBOARD];
        oversized.extend_from_slice(big.as_bytes());
        assert!(clipboard_text(&oversized).is_err());
        assert!(clipboard_text(&[KIND_CLIPBOARD]).unwrap().is_empty());
        assert!(clipboard_text(b"").is_err());
        assert!(clipboard_text(&[KIND_CLIPBOARD, 0xFF]).is_err());
    }
}
