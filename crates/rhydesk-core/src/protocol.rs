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

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::time::Instant;

use rhydesk_transport::Link;

use serde::{Deserialize, Serialize};

use crate::system::System;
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

/// Kind byte: a pairing ticket, the first message of a controller whose hello
/// said it brings one (issue #39).
pub const KIND_TICKET: u8 = 0x08;

/// Largest accepted ticket message, kind byte included: a ticket of at most 512
/// bytes as hex, and the controller's name.
pub const TICKET_MESSAGE_MAX_BYTES: usize = 2048;

/// The body of a [`KIND_TICKET`] message.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketMessage {
    /// The ticket's signed bytes, lowercase hex.
    pub ticket: String,
    /// What the controller calls itself. Untrusted: the host cleans it.
    pub name: String,
}

/// Largest accepted mesh request message, kind byte included.
pub const MESH_REQUEST_MAX_BYTES: usize = 512;

/// Largest accepted mesh reply message, kind byte included.
pub const MESH_REPLY_MAX_BYTES: usize = 512;

/// The body of a [`KIND_MESH_REQUEST`] message: the controller asks the host
/// for a single-use mesh key so it can join the owner's mesh.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshRequest {
    /// The controller's device ID, so the host can name the mesh node.
    pub client: String,
    /// What the controller calls itself. Untrusted: the host cleans it.
    pub name: String,
}

/// The body of a [`KIND_MESH_REPLY`] message: the mesh block the controller
/// needs. Either the mesh fields are present, or an error string explains why
/// the host cannot issue one (no mesh, host unreachable, etc.).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeshReply {
    /// The Headscale login server URL, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_server: Option<String>,
    /// The single-use auth key for the client's mesh node, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<String>,
    /// The host's mesh address (IPv4) the client should dial, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_addr: Option<String>,
    /// The error when the host cannot issue a mesh key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Kind byte: the host's red warning that somebody else is trying to connect
/// (issue #40). The host sends it to the running session's controller so the
/// person already connected sees the attempt too; the payload is a bounded
/// [`Warning`]. An older viewer that does not understand the kind ignores the
/// record and the session carries on.
pub const KIND_WARNING: u8 = 0x09;

/// Kind byte: the controller asks the host for a single-use mesh key so it can
/// join the owner's mesh and reach the host from any network (issue #39). The
/// payload is a [`MeshRequest`]; the host answers with a [`MeshReply`] carrying
/// the login server, auth key and the host's tailnet address.
pub const KIND_MESH_REQUEST: u8 = 0x0A;

/// Kind byte: the host's answer to a [`KIND_MESH_REQUEST`]: the mesh block the
/// controller needs to join the owner's mesh. An older controller that does not
/// understand the kind ignores the record.
pub const KIND_MESH_REPLY: u8 = 0x0B;

/// Kind byte: the UDP address the sender sees the other side from (design
/// direct-p2p.md §4 item 5): "you come from X:Y" for this same UDP port. Both
/// sides send it right after the handshake and remember it, so the next opening
/// can aim at the address the path actually answered on. The payload is a
/// bounded [`Observed`]; an older peer that does not understand the kind ignores
/// the record and the session carries on.
pub const KIND_OBSERVED: u8 = 0x0C;

/// Task dp4 (design direct-p2p.md §8): on a QUIC link a new viewer runs the
/// session's classes on separate streams of the same connection, so input never
/// waits behind video and a clipboard copy never waits behind input. The control
/// stream (the Noise session) keeps requests, consent, endpoints, warnings, mesh
/// and keyframe requests; the three classes below ride side streams, tagged by
/// this first byte so the receiver knows what a stream carries. QUIC's own
/// encryption protects them (design §2): after the handshake the Noise session
/// has proved the pair, and every stream of the connection is encrypted.
///
/// Input: the controller's [`KIND_INPUT`] events, the highest priority. Mouse
/// movement keeps only the newest position; keys, buttons and releases are
/// reliable and in order, and a movement and a click stay in order so a click
/// lands where the person saw the pointer.
pub const SIDE_INPUT: u8 = 0x01;
/// Video: one stream per [`KIND_FRAME`] frame, the medium priority. A frame the
/// viewer has waited for too long is cancelled (its stream is stopped), and the
/// viewer asks for recovery with [`KIND_KEYFRAME`] on the control stream.
pub const SIDE_VIDEO: u8 = 0x02;
/// Clipboard: [`KIND_CLIPBOARD`] text in both directions, the lowest priority,
/// so a 20 MB copy never delays input or video.
pub const SIDE_CLIPBOARD: u8 = 0x03;

/// The send priorities of the three side streams (task dp4 §8): higher goes
/// first. Input above video above clipboard.
pub const SIDE_PRIORITY_INPUT: i32 = 8;
pub const SIDE_PRIORITY_VIDEO: i32 = 0;
pub const SIDE_PRIORITY_CLIPBOARD: i32 = -8;

/// Largest warning message one [`KIND_WARNING`] carries, in bytes: the who,
/// address, place, time and reason of one attempt, bounded before parsing.
pub const WARNING_MAX_BYTES: usize = 2048;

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
    /// Whether the controller brings a pairing ticket a phone handed on (issue
    /// #39). Only this word travels in the clear: the ticket itself is the
    /// first message inside the encrypted session ([`KIND_TICKET`]), after the
    /// handshake has proved the controller's key. A ticket on the open network
    /// could be copied and used by whoever read it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ticket: bool,
    /// Whether this connection only asks for a mesh key (issue #39): the phone
    /// asks the host for a single-use mesh key for the computer it is passing
    /// the host on to, while another computer holds the session. The host
    /// serves that request without taking the session slot, so the hello's
    /// busy check does not refuse it. Absent - every controller before this
    /// field - means a session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mesh_only: bool,
    /// The name the controller claims for itself (issue #40), untrusted: the
    /// host cuts it to 40 characters, drops control and direction characters
    /// and shows it as "says it is ... (not verified)". `None` when the controller sends no
    /// name, as every viewer before this field does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether this connection is only an online check (task qr4c step 1): the
    /// status probe sends the same hello a real controller does, but the host
    /// answers it without recording an attempt, warning anybody, opening a
    /// session, taking the one-controller slot or asking consent - and only when
    /// the key belongs to a device with a live grant. A stranger who sets the
    /// flag is treated as a real attempt. Absent (every controller before this
    /// field) means a real attempt, as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub probe: bool,
    /// Whether this controller runs the session's classes on separate streams of
    /// a QUIC connection (task dp4, design direct-p2p.md §8): input on the
    /// highest-priority stream, one stream per video frame, clipboard on the
    /// lowest. Absent (every controller before this field) means the single
    /// stream of task dp1, and a TCP connection always stays on one stream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mux: bool,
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
    /// The viewer decodes VP9 I444 (full-resolution chroma, issue #38). Absent
    /// (an older viewer) means I420, today's format: the host keeps working
    /// with every viewer it has ever shipped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub i444: bool,
    /// The device ID this request asks a mesh key for (issue #39): the phone
    /// passes the host on to that computer, so the host draws one single-use
    /// mesh key for it and answers at once. Present means "mesh key only": the
    /// host serves the key without taking the session slot, so a phone gets its
    /// key while another computer is connected. Absent - every controller
    /// before this field - means a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_key_for: Option<String>,
    /// What this computer calls itself (issue #5 step 4): the display name the
    /// controller's install chose, so a host that stored a wrong name at pairing
    /// can correct it at the next connection. Untrusted like every in-session
    /// value: the host cleans it and keeps it only when the owner did not rename
    /// that computer by hand. Absent - every controller before this field - means
    /// the host keeps the name pairing stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What this computer runs (issue #5): the family, the distribution and the
    /// families it derives from, so the host can show which system the viewer
    /// sits on. Absent - every controller before this field - means nothing is
    /// known, exactly as a host before this field refuses a request that carries
    /// it (the same rule as `codecs` above: the formats are not frozen). The
    /// value is untrusted: the receiver cleans it with
    /// [`System::clean`](crate::system::System::clean) before use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
}

fn is_false(value: &bool) -> bool {
    !*value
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
            i444: false,
            mesh_key_for: None,
            name: None,
            system: None,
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
            i444: false,
            mesh_key_for: None,
            name: None,
            system: None,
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
    /// What this host runs (issue #5), the answer to the controller's
    /// [`SessionRequest::system`]: the family, the distribution and the families
    /// it derives from. Absent - every host before this field - means nothing is
    /// known. Untrusted like every in-session value: the receiver cleans it with
    /// [`System::clean`](crate::system::System::clean) before use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
}

impl ConsentResult {
    /// An approval with the granted scope names.
    pub fn approved(granted: &[String]) -> Self {
        Self {
            granted: granted.to_vec(),
            reason: None,
            system: None,
        }
    }

    /// A denial with the reason.
    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            granted: Vec::new(),
            reason: Some(reason.into()),
            system: None,
        }
    }

    /// Whether the decision approves anything.
    pub fn is_approved(&self) -> bool {
        !self.granted.is_empty()
    }
}

/// The host's red warning that somebody else is trying to connect (issue
/// #40), sent to the running session's controller as a [`KIND_WARNING`]
/// message so the person already connected sees the attempt. Bounded before
/// parsing: every field is display text the host built, never remote input.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Warning {
    /// When the attempt happened, unix seconds.
    pub time: u64,
    /// Who tried: the known name for a post-handshake refusal, "says it is ...
    /// (not verified)" for a hello's unproven claim, or "Unknown device".
    pub who: String,
    /// The peer's address as the host sees it.
    pub address: String,
    /// The offline place estimate ("approximately Dublin, Ireland"), "on your
    /// own network", "over your mesh, <name>", or empty when no database is
    /// present.
    pub place: String,
    /// Why the attempt was refused, in plain words.
    pub reason: String,
    /// Whether rhYdesk knows this device (a grant exists): a known device
    /// offers "Revoke this device", an unknown one "Block this address".
    pub known: bool,
    /// Whether the visitor came over the mesh (the loopback sentinel the hub
    /// hands a tsnet peer): its block names the device, not the address
    /// (qr4b step 1).
    #[serde(default)]
    pub mesh: bool,
    /// The device ID as hex, for the revoke action; `None` for a stranger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// How many further attempts from this address were folded into this one
    /// warning ("and 14 more"); zero shows nothing extra.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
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

/// First payload byte of a chunked clipboard message (task rk3b step 6): a
/// text over [`CLIPBOARD_TEXT_MAX_BYTES`] rides several [`KIND_CLIPBOARD`]
/// messages, each headed with this marker, the chunk's sequence and the total.
/// A single-message text never starts with it, so a receiver tells the two
/// apart by the first payload byte alone.
const CLIPBOARD_CHUNK_MARK: u8 = 0x01;

/// Chunk header: marker, sequence (u16 BE) and total (u16 BE).
const CLIPBOARD_CHUNK_HEADER: usize = 1 + 2 + 2;

/// Largest text body one chunked [`KIND_CLIPBOARD`] message carries: the
/// single-message bound minus the chunk header.
pub const CLIPBOARD_CHUNK_BODY_MAX: usize = CLIPBOARD_TEXT_MAX_BYTES - CLIPBOARD_CHUNK_HEADER;

/// Largest clipboard text a session moves in all (task rk3b step 6): several
/// chunked messages, up to this. Beyond it the sender says so in the session
/// bar instead of dropping the text silently.
pub const CLIPBOARD_TOTAL_MAX_BYTES: usize = 1 << 20;

/// Most chunks one chunked clipboard send may have: the total bound over the
/// smallest chunk body, so reassembly is bounded (AGENTS.md).
pub const MAX_CLIPBOARD_CHUNKS: usize =
    CLIPBOARD_TOTAL_MAX_BYTES.div_ceil(CLIPBOARD_CHUNK_BODY_MAX);

/// One side's copied text as the [`KIND_CLIPBOARD`] messages that carry it
/// (task rk3b step 6, issue #20): text that fits one message rides it raw as
/// before - an old peer takes it as-is - and a larger text is split into
/// chunked messages, up to [`CLIPBOARD_TOTAL_MAX_BYTES`] in all. Text beyond
/// the total bound is refused, so the session bar can say so.
pub fn clipboard_messages(text: &str) -> Result<Vec<Vec<u8>>, CoreError> {
    let bytes = text.as_bytes();
    if bytes.len() > CLIPBOARD_TOTAL_MAX_BYTES {
        return Err(CoreError::Argument(format!(
            "clipboard text exceeds {CLIPBOARD_TOTAL_MAX_BYTES} bytes"
        )));
    }
    let chunked =
        bytes.len() > CLIPBOARD_CHUNK_BODY_MAX || bytes.first() == Some(&CLIPBOARD_CHUNK_MARK);
    if !chunked {
        return Ok(vec![clipboard_message(text)?]);
    }
    // Chunks split on character boundaries, so every chunk is valid UTF-8 on
    // its own and the reassembled text is too.
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    for ch in text.chars() {
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        if !current.is_empty() && current.len() + encoded.len() > CLIPBOARD_CHUNK_BODY_MAX {
            chunks.push(std::mem::take(&mut current));
        }
        current.extend_from_slice(encoded.as_bytes());
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    let total = chunks.len();
    debug_assert!(total <= MAX_CLIPBOARD_CHUNKS);
    let mut messages = Vec::with_capacity(total);
    for (seq, chunk) in chunks.into_iter().enumerate() {
        let mut message = Vec::with_capacity(CLIPBOARD_CHUNK_HEADER + 1 + chunk.len());
        message.push(KIND_CLIPBOARD);
        message.push(CLIPBOARD_CHUNK_MARK);
        message.extend_from_slice(&(seq as u16).to_be_bytes());
        message.extend_from_slice(&(total as u16).to_be_bytes());
        message.extend_from_slice(&chunk);
        messages.push(message);
    }
    Ok(messages)
}

/// One [`KIND_CLIPBOARD`] payload parsed: its text and its place in a chunked
/// send (task rk3b step 6). A single-message text is `seq` 0 of `total` 1; a
/// chunked message carries its sequence and the send's chunk count. Bounded
/// before parsing (AGENTS.md): the payload fits one transport message and the
/// chunk count fits [`MAX_CLIPBOARD_CHUNKS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardPayload<'a> {
    /// This message's text bytes, checked as UTF-8.
    pub text: &'a str,
    /// The chunk's sequence in its send (0 for a single message).
    pub seq: u16,
    /// The send's chunk count (1 for a single message).
    pub total: u16,
}

/// Parse one [`KIND_CLIPBOARD`] message into its [`ClipboardPayload`]: the
/// first payload byte tells a chunked message from a single one. Bounded and
/// checked as UTF-8 before it is used.
pub fn clipboard_payload(message: &[u8]) -> Result<ClipboardPayload<'_>, CoreError> {
    let bytes = message
        .get(1..)
        .ok_or_else(|| CoreError::Protocol("an empty clipboard message".into()))?;
    if bytes.len() > CLIPBOARD_TEXT_MAX_BYTES {
        return Err(CoreError::Protocol(format!(
            "clipboard text exceeds {CLIPBOARD_TEXT_MAX_BYTES} bytes"
        )));
    }
    if bytes.first() == Some(&CLIPBOARD_CHUNK_MARK) {
        if bytes.len() < CLIPBOARD_CHUNK_HEADER {
            return Err(CoreError::Protocol("a short clipboard chunk".into()));
        }
        let seq = u16::from_be_bytes([bytes[1], bytes[2]]);
        let total = u16::from_be_bytes([bytes[3], bytes[4]]);
        if total == 0 || usize::from(total) > MAX_CLIPBOARD_CHUNKS {
            return Err(CoreError::Protocol(
                "a clipboard chunk count is out of range".into(),
            ));
        }
        let text = std::str::from_utf8(&bytes[CLIPBOARD_CHUNK_HEADER..])
            .map_err(|_| CoreError::Protocol("clipboard text is not UTF-8".into()))?;
        Ok(ClipboardPayload { text, seq, total })
    } else {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| CoreError::Protocol("clipboard text is not UTF-8".into()))?;
        Ok(ClipboardPayload {
            text,
            seq: 0,
            total: 1,
        })
    }
}

/// Reassembles the chunks of one chunked clipboard send (task rk3b step 6):
/// chunks ride the stream in order, so a chunk whose sequence does not follow
/// the buffered ones means a new send (or a lost chunk) - what was buffered is
/// dropped and the new chunk starts the reassembly. Bounded by
/// [`MAX_CLIPBOARD_CHUNKS`], so the buffer never grows without bound.
#[derive(Default)]
pub struct ClipboardReassembler {
    parts: Vec<String>,
    total: u16,
    next: u16,
}

impl ClipboardReassembler {
    /// Push one parsed payload; yields the complete text once the last chunk
    /// of a send lands. A single-message text is complete at once.
    pub fn push(&mut self, payload: ClipboardPayload<'_>) -> Option<String> {
        if payload.total == 1 {
            self.parts.clear();
            self.total = 0;
            self.next = 0;
            return Some(payload.text.to_string());
        }
        if payload.seq != self.next || payload.total != self.total {
            // A new send, or a chunk whose predecessors are gone: start over.
            self.parts.clear();
            self.parts.push(payload.text.to_string());
            self.total = payload.total;
            self.next = payload.seq.wrapping_add(1);
            return None;
        }
        self.parts.push(payload.text.to_string());
        self.next = self.next.wrapping_add(1);
        if self.parts.len() == usize::from(payload.total) {
            let text = std::mem::take(&mut self.parts).concat();
            self.total = 0;
            self.next = 0;
            return Some(text);
        }
        None
    }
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

/// The UDP address one side sees the other from, for this session's port
/// (design direct-p2p.md §4 item 5): the observed address a paired device reports.
/// Both sides exchange it after the handshake and remember it, so the next
/// opening aims at the address the path actually answered on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observed {
    pub addr: String,
}

impl Observed {
    /// The observed message for `addr`, as the bytes a [`KIND_OBSERVED`] carries.
    pub fn message(addr: std::net::SocketAddr) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 64);
        out.push(KIND_OBSERVED);
        let Ok(encoded) = serde_json::to_vec(&Observed {
            addr: addr.to_string(),
        }) else {
            return out;
        };
        out.extend_from_slice(&encoded);
        out
    }

    /// The observed address inside one [`KIND_OBSERVED`] message, or none when the
    /// payload is malformed or too long.
    pub fn parse(message: &[u8]) -> Option<std::net::SocketAddr> {
        if message.len() < 2 || message[0] != KIND_OBSERVED || message.len() > 128 {
            return None;
        }
        let observed: Observed = serde_json::from_slice(&message[1..]).ok()?;
        observed.addr.parse().ok()
    }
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

/// Connection limits per address and in total (task rz2 step 5, rz2b step 3):
/// a flood from one address, or from everywhere at once, is dropped silently
/// once the window is full. The address is the IP, not the `ip:port`: a device
/// that reconnects gets a new port every time, and counting each port as a
/// separate address would let a flood from one machine never reach the limit.
/// The window slides on the caller's clock, which tests inject.
#[derive(Debug)]
pub struct ConnectionLimiter {
    window_secs: u64,
    per_addr_max: usize,
    total_max: usize,
    per_addr: HashMap<IpAddr, VecDeque<u64>>,
    total: VecDeque<u64>,
}

/// How long one connection counts against the limits: sixty seconds.
pub const LIMIT_WINDOW_SECS: u64 = 60;
/// How many connections one address may make per window.
pub const LIMIT_PER_ADDR_MAX: usize = 6;
/// How many connections every address may make per window.
pub const LIMIT_TOTAL_MAX: usize = 30;
/// How many addresses the limiter remembers at once: a scan from thousands of
/// addresses cannot grow the map without bound.
const LIMIT_ADDR_MAX: usize = 1000;

impl ConnectionLimiter {
    pub fn new() -> Self {
        Self {
            window_secs: LIMIT_WINDOW_SECS,
            per_addr_max: LIMIT_PER_ADDR_MAX,
            total_max: LIMIT_TOTAL_MAX,
            per_addr: HashMap::new(),
            total: VecDeque::new(),
        }
    }

    /// Whether `peer` may connect now, recording the connection when it may.
    /// The key is the peer's IP, so reconnects from new ports share one
    /// address's budget (task rz2b step 3). A connection over the limit is not
    /// recorded: the flood only counts against itself while the window holds.
    pub fn allow(&mut self, peer: SocketAddr, now: u64) -> bool {
        self.prune(now);
        let ip = peer.ip();
        let addr_count = self.per_addr.get(&ip).map_or(0, VecDeque::len);
        if addr_count >= self.per_addr_max || self.total.len() >= self.total_max {
            return false;
        }
        self.per_addr.entry(ip).or_default().push_back(now);
        self.total.push_back(now);
        if self.per_addr.len() > LIMIT_ADDR_MAX {
            // Keep only the addresses that still have a live connection.
            self.per_addr.retain(|_, times| !times.is_empty());
        }
        true
    }

    fn prune(&mut self, now: u64) {
        // A connection at time `t` counts until `now - t` exceeds the window:
        // it is dropped only when `t < horizon` (horizon saturates to 0 while
        // `now` is inside the first window, so nothing is dropped then).
        let horizon = now.saturating_sub(self.window_secs);
        while self.total.front().is_some_and(|&t| t < horizon) {
            self.total.pop_front();
        }
        self.per_addr.retain(|_, times| {
            while times.front().is_some_and(|&t| t < horizon) {
                times.pop_front();
            }
            !times.is_empty()
        });
    }
}

impl Default for ConnectionLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Read exactly `buf` against a stream, enforcing an absolute deadline across
/// the whole read: a slow sender that trickles bytes never keeps a connection
/// alive past it (task rz2 step 5). Each slice gets the remaining time as its
/// read timeout, and the deadline itself ends the wait.
pub fn read_exact_by(stream: &mut Link, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "deadline passed"));
        }
        stream.set_read_timeout(Some(deadline - now))?;
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// [`read_bounded`] against a stream with an absolute deadline: the declared
/// length and the whole body must arrive before `deadline`.
pub fn read_bounded_deadline(
    stream: &mut Link,
    max: usize,
    deadline: Instant,
) -> Result<Vec<u8>, CoreError> {
    let mut len_buf = [0u8; 4];
    read_exact_by(stream, &mut len_buf, deadline)?;
    let declared = u32::from_be_bytes(len_buf);
    let len = usize::try_from(declared)
        .map_err(|_| CoreError::Protocol("message length out of range".into()))?;
    if len > max {
        return Err(CoreError::Protocol(format!(
            "message of {len} bytes exceeds the limit of {max}"
        )));
    }
    let mut bytes = vec![0u8; len];
    read_exact_by(stream, &mut bytes, deadline)?;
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
    use crate::system::{OS_LINUX, OS_MACOS, OS_WINDOWS};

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
            i444: false,
            mesh_key_for: None,
            name: None,
            system: None,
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
            i444: false,
            mesh_key_for: None,
            name: None,
            system: None,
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

    /// Issue #38: i444 is optional; an older viewer sends nothing and keeps
    /// today's I420, a new viewer negotiates full-resolution chroma.
    #[test]
    fn a_session_request_negotiates_i444_with_an_i420_fallback() {
        let old: SessionRequest = serde_json::from_str(r#"{"scope":["view"]}"#).unwrap();
        assert!(!old.i444, "an older viewer negotiates no I444");
        let request = SessionRequest {
            i444: true,
            ..SessionRequest::new(&["view".into()])
        };
        let json = serde_json::to_string(&request).unwrap();
        let round: SessionRequest = serde_json::from_str(&json).unwrap();
        assert!(round.i444, "I444 does not survive the round trip");
    }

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

    /// Task dp2 step 5: the observed-address message round-trips, carries the
    /// kind byte, and a malformed or over-long payload parses to none.
    #[test]
    fn the_observed_address_round_trips_and_garbage_is_none() {
        let addr: std::net::SocketAddr = "10.77.0.3:41000".parse().unwrap();
        let message = Observed::message(addr);
        assert_eq!(message[0], KIND_OBSERVED);
        assert_eq!(Observed::parse(&message), Some(addr));

        // Not the observed kind, or too long: none.
        let mut wrong = message.clone();
        wrong[0] = KIND_ENDPOINTS;
        assert_eq!(Observed::parse(&wrong), None);
        let long = vec![KIND_OBSERVED; 200];
        assert_eq!(Observed::parse(&long), None);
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

    /// Task rk3b step 6: a text over the single-message bound rides several
    /// [`KIND_CLIPBOARD`] messages and reassembles into the whole text - a copy
    /// over 60 KB no longer vanishes silently.
    #[test]
    fn a_large_text_rides_several_messages_and_reassembles() {
        let text = "café ✓ 日本語\n".repeat(4000); // over 60 KB, under 1 MB
        assert!(text.len() > CLIPBOARD_TEXT_MAX_BYTES);
        let messages = clipboard_messages(&text).unwrap();
        assert!(
            messages.len() >= 2,
            "the text is split into several messages"
        );
        let mut reassembler = ClipboardReassembler::default();
        let mut complete = None;
        for message in &messages {
            assert_eq!(message[0], KIND_CLIPBOARD);
            assert!(message.len() <= CLIPBOARD_TEXT_MAX_BYTES + 1);
            let payload = clipboard_payload(message).unwrap();
            assert!(payload.total >= 2);
            if let Some(full) = reassembler.push(payload) {
                complete = Some(full);
            }
        }
        assert_eq!(complete.as_deref(), Some(text.as_str()));
    }

    /// A text that fits one message still rides it raw (an old peer takes it
    /// as-is) and the reassembler passes it through at once.
    #[test]
    fn a_small_text_rides_one_message_unchanged() {
        let text = "small copy";
        let messages = clipboard_messages(text).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(clipboard_text(&messages[0]).unwrap(), text);
        let mut reassembler = ClipboardReassembler::default();
        assert_eq!(
            reassembler
                .push(clipboard_payload(&messages[0]).unwrap())
                .as_deref(),
            Some(text)
        );
    }

    /// The total bound is the sender's: beyond 1 MB the messages are refused,
    /// so the session can say so in the session bar instead of dropping.
    #[test]
    fn text_over_the_total_bound_is_refused() {
        let huge = "x".repeat(CLIPBOARD_TOTAL_MAX_BYTES + 1);
        assert!(clipboard_messages(&huge).is_err());
        let at_bound = "x".repeat(CLIPBOARD_TOTAL_MAX_BYTES);
        let messages = clipboard_messages(&at_bound).unwrap();
        assert!(messages.len() <= MAX_CLIPBOARD_CHUNKS);
        let mut reassembler = ClipboardReassembler::default();
        let mut complete = None;
        for message in &messages {
            if let Some(full) = reassembler.push(clipboard_payload(message).unwrap()) {
                complete = Some(full);
            }
        }
        assert_eq!(complete.map(|text| text.len()), Some(at_bound.len()));
    }

    /// A chunk whose predecessors are gone (a lost chunk or a new send) drops
    /// what was buffered and starts over with the new chunk: the reassembly is
    /// bounded and never mixes two sends.
    #[test]
    fn a_lost_chunk_starts_the_reassembly_over() {
        let text = "z".repeat(CLIPBOARD_CHUNK_BODY_MAX * 2 + 10);
        let messages = clipboard_messages(&text).unwrap();
        let payloads: Vec<_> = messages
            .iter()
            .map(|message| clipboard_payload(message).unwrap())
            .collect();
        let mut reassembler = ClipboardReassembler::default();
        assert!(reassembler.push(payloads[0].clone()).is_none());
        // Chunk 2 arrives while chunk 1 is missing: the buffer is dropped and
        // chunk 2 starts a new reassembly.
        assert!(reassembler.push(payloads[2].clone()).is_none());
        // The next send's chunks complete it: chunk 0's sequence does not
        // follow, so it starts over, and the send completes whole.
        let mut complete = None;
        for payload in &payloads {
            if let Some(full) = reassembler.push(payload.clone()) {
                complete = Some(full);
            }
        }
        assert_eq!(complete.as_deref(), Some(text.as_str()));
    }

    /// The session request exactly as main 5d58235 wrote and accepted it, with
    /// its `deny_unknown_fields`, so a test can prove both directions of the
    /// `system` field (issue #5).
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Request5d58235 {
        scope: Vec<String>,
        #[serde(default)]
        codecs: Vec<u8>,
        #[serde(default)]
        rate_hz: Option<u16>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        i444: bool,
        #[serde(default)]
        mesh_key_for: Option<String>,
    }

    /// The consent decision exactly as main 5d58235 wrote and accepted it.
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Consent5d58235 {
        granted: Vec<String>,
        #[serde(default)]
        reason: Option<String>,
    }

    #[test]
    fn an_old_request_reads_with_no_system() {
        // Issue #5: a controller before the field sends exactly these bytes.
        let old_bytes = r#"{"scope":["view","control","clipboard"],"codecs":[1,2],"rate_hz":60,"width":1920,"height":1080,"i444":true,"mesh_key_for":"abc123"}"#;
        let request: SessionRequest = serde_json::from_str(old_bytes).unwrap();
        assert_eq!(request.system, None);
        assert_eq!(request.scope, vec!["view", "control", "clipboard"]);
        assert_eq!(request.rate_hz, Some(60));
        assert_eq!(request.mesh_key_for.as_deref(), Some("abc123"));
        // And the plain request an older viewer sends still reads.
        let plain: SessionRequest = serde_json::from_str(r#"{"scope":["view"]}"#).unwrap();
        assert_eq!(plain.system, None);
    }

    #[test]
    fn an_old_consent_reads_with_no_system() {
        let approved: ConsentResult =
            serde_json::from_str(r#"{"granted":["view","control"]}"#).unwrap();
        assert_eq!(approved.system, None);
        let denied: ConsentResult =
            serde_json::from_str(r#"{"granted":[],"reason":"not today"}"#).unwrap();
        assert_eq!(denied.system, None);
        assert_eq!(denied.reason.as_deref(), Some("not today"));
    }

    #[test]
    fn a_new_request_is_refused_by_an_old_host_the_way_codecs_is() {
        // The formats are not frozen: a host before `system` refuses a request
        // that carries it, exactly as it refuses one carrying `codecs`.
        let with_system = serde_json::to_string(&SessionRequest {
            scope: vec!["view".to_string()],
            system: Some(System::new(OS_LINUX, "spaced", vec!["debian".to_string()])),
            ..SessionRequest::new(&["view".to_string()])
        })
        .unwrap();
        assert!(with_system.contains("\"system\""));
        assert!(serde_json::from_str::<Request5d58235>(&with_system).is_err());
        // Without the field the same host reads it, so old to new works.
        let without = serde_json::to_string(&SessionRequest::new(&["view".to_string()])).unwrap();
        let read = serde_json::from_str::<Request5d58235>(&without).unwrap();
        assert_eq!(read.scope, vec!["view".to_string()]);
        assert_eq!(read.mesh_key_for, None);
    }

    #[test]
    fn a_new_consent_is_refused_by_an_old_host_too() {
        let with_system = serde_json::to_string(&ConsentResult {
            system: Some(System::new(OS_WINDOWS, OS_WINDOWS, Vec::new())),
            ..ConsentResult::approved(&["view".to_string()])
        })
        .unwrap();
        assert!(serde_json::from_str::<Consent5d58235>(&with_system).is_err());
        let without =
            serde_json::to_string(&ConsentResult::approved(&["view".to_string()])).unwrap();
        assert!(serde_json::from_str::<Consent5d58235>(&without).is_ok());
    }

    #[test]
    fn a_system_travels_both_ways_inside_the_session() {
        // Issue #5: the value rides in the encrypted session only, in the
        // request the controller sends and the decision the host answers.
        let request = SessionRequest {
            system: Some(System::new(OS_LINUX, "spaced", vec!["debian".to_string()])),
            ..SessionRequest::new(&["view".to_string()])
        };
        let mut bytes = vec![KIND_REQUEST];
        bytes.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        assert_eq!(message_kind(&bytes).unwrap(), KIND_REQUEST);
        let back: SessionRequest = serde_json::from_slice(&bytes[1..]).unwrap();
        assert_eq!(
            back.system,
            Some(System::new(OS_LINUX, "spaced", vec!["debian".to_string()]))
        );

        let decision = ConsentResult {
            system: Some(System::new(OS_MACOS, OS_MACOS, Vec::new())),
            ..ConsentResult::approved(&["view".to_string()])
        };
        let mut consent = vec![KIND_CONSENT];
        consent.extend_from_slice(&serde_json::to_vec(&decision).unwrap());
        assert_eq!(message_kind(&consent).unwrap(), KIND_CONSENT);
        let heard: ConsentResult = serde_json::from_slice(&consent[1..]).unwrap();
        assert_eq!(
            heard.system,
            Some(System::new(OS_MACOS, OS_MACOS, Vec::new()))
        );

        // And the clear hello carries no system at all (issue #5).
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(&[7u8; 32]),
            ticket: false,
            name: None,
            mesh_only: false,
            probe: false,
            mux: false,
        };
        let hello_json = serde_json::to_string(&hello).unwrap();
        assert!(!hello_json.contains("system"));
    }

    /// Task rz2 step 5: limits per address and in total, on an injected clock.
    /// A burst from one address is allowed up to the per-address limit; the
    /// flood beyond it is dropped; distinct addresses fill the total; once the
    /// window passes, the counts start over.
    #[test]
    fn the_limiter_allows_a_burst_and_drops_the_flood_per_address_and_in_total() {
        let mut limiter = ConnectionLimiter::new();
        let addr = SocketAddr::from(([10, 0, 0, 5], 40000));
        for i in 0..LIMIT_PER_ADDR_MAX {
            assert!(limiter.allow(addr, i as u64), "burst {i} allowed");
        }
        assert!(
            !limiter.allow(addr, LIMIT_PER_ADDR_MAX as u64),
            "the seventh from one address is dropped"
        );
        let other = SocketAddr::from(([10, 0, 0, 6], 40000));
        assert!(limiter.allow(other, 7), "another address still gets in");
        // Distinct addresses fill the total limit; once it is full, even a
        // fresh address is dropped.
        let mut now = 8u64;
        while limiter.allow(
            SocketAddr::from(([10, 1, now as u8, now as u8], 40000)),
            now,
        ) {
            now += 1;
            assert!(now < 200, "the total never exhausts");
        }
        assert!(
            !limiter.allow(addr, now),
            "the total is exhausted: everyone is dropped"
        );
        // After the window passes, the counts start over.
        assert!(limiter.allow(addr, now + LIMIT_WINDOW_SECS + 1));
    }

    /// Task rz2 step 5: a slow sender that trickles bytes is cut off at the
    /// absolute deadline — the per-read timeout never saves it from a trickle.
    #[test]
    fn a_slow_sender_is_cut_off_at_the_deadline() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let trickle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Declare a 4096-byte body, then drip ten bytes every 100 ms and
            // stop: the body never completes, so the deadline decides.
            stream.write_all(&[0, 0, 0x10, 0]).unwrap();
            for _ in 0..10 {
                stream.write_all(&[0xAA]).unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut stream = Link::tcp(std::net::TcpStream::connect(addr).unwrap());
        let deadline = Instant::now() + Duration::from_millis(600);
        let result = read_bounded_deadline(&mut stream, 8192, deadline);
        assert!(
            result.is_err(),
            "the trickle never completes the body within the deadline"
        );
        trickle.join().unwrap();
    }

    /// Task rz2 step 5: random input through every untrusted parser never
    /// crashes. Run ten minutes with `FUZZ_SECS=600` (outside the gate); the
    /// gate runs a short burst.
    #[test]
    fn fuzz_random_bytes_never_crash() {
        let secs: u64 = std::env::var("FUZZ_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(2);
        let start = Instant::now();
        let mut state = 0x243F6A8885A308D3u64;
        let mut rounds: u64 = 0;
        while start.elapsed().as_secs() < secs {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let len = (state >> 33) as usize % 700;
            let mut bytes = vec![0u8; len];
            for b in bytes.iter_mut() {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                *b = (state >> 33) as u8;
            }
            // Preface framing: declared length then body, through the reader
            // and the parser.
            let mut framed = Vec::with_capacity(len + 4);
            framed.extend_from_slice(&(len as u32).to_be_bytes());
            framed.extend_from_slice(&bytes);
            let _ = crate::preface::read_preface(&mut std::io::Cursor::new(&framed));
            let _ = crate::preface::parse_client_preface(&bytes);
            let _ = serde_json::from_slice::<Hello>(&bytes);
            let _ = serde_json::from_slice::<SessionRequest>(&bytes);
            let mut assembler = FrameAssembler::new();
            let _ = assembler.feed(&bytes);
            rounds += 1;
        }
        assert!(rounds > 0, "the fuzz loop ran at least one round");
    }
}
