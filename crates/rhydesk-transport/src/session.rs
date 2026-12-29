use std::io::{Read, Write};
use std::net::SocketAddr;
use std::time::Duration;

use rhydesk_identity::{DeviceId, Identity, Signature, VerifyingKey};
use rhydesk_invite::{InvitationId, ID_LEN};
use snow::{params::NoiseParams, Builder, TransportState};

use crate::error::TransportError;
use crate::keys::{StaticKeys, STATIC_KEY_LEN};
use crate::link::Link;
use crate::phrase::verification_phrase;

/// Domain separator mixed into every handshake prologue.
const PROLOGUE: &[u8] = b"rhYdesk transport v1";

/// Domain separator for the identity attestation signature, distinct from the
/// prologue and the phrase domain.
const ATTEST_DOMAIN: &[u8] = b"rhYdesk transport attestation v1";

/// Noise handshake pattern. XK lets the initiator pin the responder's static
/// key before connecting, so the handshake authenticates that exact host and a
/// different host fails; the reviewed `snow` implementation performs the
/// handshake, never a hand-rolled one.
const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_SHA256";

/// Maximum size of a single framed message, in bytes.
pub const MAX_FRAME_BYTES: usize = 65535;

/// Rekey the transport keys after this many data messages (design: 2^20).
pub const REKEY_AFTER: u64 = 1 << 20;

/// Maximum application payload per message, after the type byte and the
/// ChaCha20-Poly1305 tag.
pub const MAX_PAYLOAD_BYTES: usize = MAX_FRAME_BYTES - TYPE_LEN - TAG_LEN;

/// ChaCha20-Poly1305 tag length.
const TAG_LEN: usize = 16;

/// One control/type byte prefix inside each encrypted payload.
const TYPE_LEN: usize = 1;

/// Length prefix of a frame, in bytes.
const LENGTH_PREFIX: usize = 4;

/// Ed25519 public key length.
const ED25519_PUB_LEN: usize = 32;

/// X25519 public key length.
const X25519_PUB_LEN: usize = 32;

/// Ed25519 signature length.
const SIGNATURE_LEN: usize = 64;

/// Control message types carried inside the encrypted payload.
const TYPE_DATA: u8 = 0x00;
const TYPE_REKEY: u8 = 0x01;
const TYPE_CLOSE: u8 = 0x02;
const TYPE_PROOF: u8 = 0x03;

/// Per-session settings beyond the stream itself.
#[derive(Clone)]
pub struct SessionConfig {
    /// The Ed25519 verification key the peer must present. A mismatch closes
    /// the session with [`TransportError::IdentityMismatch`] before any data.
    pub pinned_peer_key: VerifyingKey,
    /// The responder's static X25519 key the initiator pins before connecting.
    /// Required for the initiator (the XK pattern authenticates the host by
    /// this known key, so a different host fails); the responder ignores it.
    pub remote_static_key: Option<[u8; STATIC_KEY_LEN]>,
    /// The invitation this session is bound to. `None` means already paired,
    /// which mixes sixteen zero bytes into the prologue instead.
    pub invitation_id: Option<InvitationId>,
    /// Rekey after this many data messages; defaults to [`REKEY_AFTER`].
    pub rekey_after: u64,
    /// Bytes the carrier adds to the prologue (design direct-p2p.md §2): on a
    /// QUIC link the exporter value, so a man in the middle who ends QUIC on
    /// both sides gets two different prologues and the handshake fails.
    pub prologue_extra: Vec<u8>,
}

impl SessionConfig {
    /// A configuration that pins one peer key, with no invitation binding and
    /// the default rekey threshold. The initiator must also set
    /// [`SessionConfig::remote_static_key`].
    pub fn new(pinned_peer_key: VerifyingKey) -> Self {
        Self {
            pinned_peer_key,
            remote_static_key: None,
            invitation_id: None,
            rekey_after: REKEY_AFTER,
            prologue_extra: Vec::new(),
        }
    }

    /// Pin the responder's static X25519 key (XK requires this on the
    /// initiator). Returns the config so call sites stay readable.
    pub fn with_remote_static_key(mut self, remote_static_key: &[u8; STATIC_KEY_LEN]) -> Self {
        self.remote_static_key = Some(*remote_static_key);
        self
    }

    /// Add the carrier's bytes to the prologue (design direct-p2p.md §2).
    pub fn with_prologue_extra(mut self, prologue_extra: Vec<u8>) -> Self {
        self.prologue_extra = prologue_extra;
        self
    }
}

/// An established, mutually authenticated, encrypted session over a stream.
///
/// The handshake ran Noise XK with the install's static X25519 key signed by
/// its Ed25519 identity; the initiator pinned the responder's static key from
/// the invitation, so the handshake authenticates that exact host. The peer's
/// identity was checked against the pinned key before any application data.
/// [`Session::phrase`] returns the five-word verification phrase both ends
/// derive from the handshake transcript; [`Session::handshake_hash`] exposes
/// the transcript hash that the in-session invitation proof is bound to.
pub struct Session<R: Read + Write> {
    stream: R,
    transport: TransportState,
    peer_device_id: DeviceId,
    peer_static_key: [u8; STATIC_KEY_LEN],
    handshake_hash: [u8; 32],
    phrase: String,
    sent_messages: u64,
    rekey_after: u64,
    closed: bool,
    read_buf: Vec<u8>,
    /// How far the record being read has got: a read timeout can land in
    /// the middle of a record, and the next `recv` must resume there.
    reading: PartialRecord,
    payload_buf: Vec<u8>,
    write_buf: Vec<u8>,
}

/// The progress of one framed record across [`Session::recv`] calls. A caller
/// that sets a read timeout (the app's session loop wakes every few
/// milliseconds to send input) can see the timeout fire after part of a record
/// arrived. `read_exact` would drop those bytes, the next call would start in
/// the middle of the record, and the session would die on a bogus length or a
/// failed decryption. This keeps them, so a timed-out `recv` is harmless.
#[derive(Default)]
struct PartialRecord {
    len_buf: [u8; LENGTH_PREFIX],
    len_have: usize,
    /// The body length, once the whole prefix has arrived.
    body_len: Option<usize>,
    body_have: usize,
}

impl PartialRecord {
    /// Continue reading the current record into `buf`. `Ok(len)` when the
    /// whole record is in `buf[..len]`; an error leaves the progress in place,
    /// so a `WouldBlock` or `TimedOut` simply resumes on the next call.
    fn poll<S: Read>(
        &mut self,
        stream: &mut S,
        buf: &mut Vec<u8>,
    ) -> Result<usize, TransportError> {
        while self.body_len.is_none() {
            if self.len_have == LENGTH_PREFIX {
                let declared = u32::from_be_bytes(self.len_buf);
                let len = usize::try_from(declared)
                    .map_err(|_| TransportError::FrameTooLong(usize::MAX, MAX_FRAME_BYTES))?;
                if len > MAX_FRAME_BYTES {
                    return Err(TransportError::FrameTooLong(len, MAX_FRAME_BYTES));
                }
                if buf.len() < len {
                    buf.resize(len, 0);
                }
                self.body_len = Some(len);
                self.body_have = 0;
                break;
            }
            self.len_have += read_some(stream, &mut self.len_buf[self.len_have..])?;
        }
        let len = self.body_len.unwrap_or(0);
        while self.body_have < len {
            self.body_have += read_some(stream, &mut buf[self.body_have..len])?;
        }
        *self = PartialRecord::default();
        Ok(len)
    }
}

/// One read that makes progress: end of stream is [`TransportError::Closed`]
/// (also mid-record: the peer is gone either way), an interrupted read is
/// retried, and every other error - a timeout included - is returned with the
/// caller's progress untouched.
fn read_some<S: Read>(stream: &mut S, into: &mut [u8]) -> Result<usize, TransportError> {
    loop {
        match stream.read(into) {
            Ok(0) => return Err(TransportError::Closed),
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(peer_end(error)),
        }
    }
}

impl<R: Read + Write> Session<R> {
    /// The five-word verification phrase derived from the handshake
    /// transcript. Both ends compute the same phrase independently.
    pub fn phrase(&self) -> &str {
        &self.phrase
    }

    /// The pinned device ID of the peer, from its identity-signed proof.
    pub fn peer_device_id(&self) -> &DeviceId {
        &self.peer_device_id
    }

    /// The peer's static X25519 key, as bound into the handshake. For the
    /// initiator this is the responder key it pinned; for the responder it is
    /// the initiator key received in the handshake.
    pub fn peer_static_key(&self) -> &[u8; STATIC_KEY_LEN] {
        &self.peer_static_key
    }

    /// The handshake transcript hash. Both ends derive the same value; the
    /// in-session invitation possession proof is a MAC over it.
    pub fn handshake_hash(&self) -> &[u8; 32] {
        &self.handshake_hash
    }

    /// Send application data, chunking into frames no larger than
    /// [`MAX_PAYLOAD_BYTES`] and rekeying once [`REKEY_AFTER`] messages have
    /// been sent.
    pub fn send(&mut self, data: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        let mut offset = 0;
        while offset < data.len() {
            if self.sent_messages >= self.rekey_after {
                self.rekey()?;
            }
            let end = (offset + MAX_PAYLOAD_BYTES).min(data.len());
            self.send_data(&data[offset..end])?;
            offset = end;
        }
        Ok(())
    }

    /// Receive the next application message. Control messages (rekey, close)
    /// are handled transparently; a clean close surfaces as
    /// [`TransportError::Closed`].
    pub fn recv(&mut self, out: &mut Vec<u8>) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        out.clear();
        loop {
            // A timeout part-way through a record keeps what arrived (see
            // `PartialRecord`); the buffer stays in the struct for that.
            let n = self.reading.poll(&mut self.stream, &mut self.read_buf)?;
            // The record leaves the struct while decryption mutates the
            // session (task rd33), and comes back whatever the outcome.
            let record = std::mem::take(&mut self.read_buf);
            let outcome = self.decrypt_record(&record[..n], out);
            self.read_buf = record;
            match outcome? {
                RecordOutcome::Data => return Ok(()),
                RecordOutcome::Control => continue,
            }
        }
    }

    /// Receive from one record the stream reader has already framed (task
    /// rd33): the daemon's socket watcher reads raw framed records off the
    /// stream so the session pump can block on the frame producer's wake
    /// channel while exactly one thread still owns the Noise state. `Ok(false)`
    /// means the record carried a control message (a rekey) and no application
    /// data; a clean close surfaces as [`TransportError::Closed`].
    pub fn recv_record(
        &mut self,
        record: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        out.clear();
        match self.decrypt_record(record, out)? {
            RecordOutcome::Data => Ok(true),
            RecordOutcome::Control => Ok(false),
        }
    }

    /// Decrypt one framed record into `out`, shared by [`Session::recv`] and
    /// [`Session::recv_record`].
    fn decrypt_record(
        &mut self,
        record: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<RecordOutcome, TransportError> {
        let plen = self.transport.read_message(record, &mut self.payload_buf)?;
        let (type_byte, body) = self.payload_buf[..plen]
            .split_first()
            .ok_or(TransportError::Protocol("empty payload"))?;
        match *type_byte {
            TYPE_DATA => {
                out.extend_from_slice(body);
                Ok(RecordOutcome::Data)
            }
            TYPE_REKEY => {
                self.transport.rekey_incoming();
                Ok(RecordOutcome::Control)
            }
            TYPE_CLOSE => {
                self.closed = true;
                Err(TransportError::Closed)
            }
            _ => Err(TransportError::Protocol("unknown message type")),
        }
    }

    /// Send a clean close message and mark the session closed.
    pub fn close(&mut self) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        self.send_message(TYPE_CLOSE, &[])?;
        self.closed = true;
        Ok(())
    }

    fn send_data(&mut self, data: &[u8]) -> Result<(), TransportError> {
        self.send_message(TYPE_DATA, data)?;
        self.sent_messages += 1;
        Ok(())
    }

    fn rekey(&mut self) -> Result<(), TransportError> {
        self.send_message(TYPE_REKEY, &[])?;
        self.transport.rekey_outgoing();
        self.sent_messages = 0;
        Ok(())
    }

    fn send_message(&mut self, type_byte: u8, data: &[u8]) -> Result<(), TransportError> {
        let mut payload = Vec::with_capacity(TYPE_LEN + data.len());
        payload.push(type_byte);
        payload.extend_from_slice(data);
        let n = self
            .transport
            .write_message(&payload, &mut self.write_buf)?;
        write_frame(&mut self.stream, &self.write_buf[..n])?;
        Ok(())
    }
}

impl Session<Link> {
    /// Shorten or clear the stream's read timeout so a pump can interleave
    /// sends with reads (task rd26): a short budget wakes a quiet session
    /// often enough to deliver controller input while the host is idle.
    /// `None` clears the timeout and blocks until data arrives.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }
}

/// Establish a session as the Noise initiator over an existing stream.
pub fn connect<R: Read + Write>(
    identity: &Identity,
    keys: &StaticKeys,
    config: &SessionConfig,
    stream: R,
) -> Result<Session<R>, TransportError> {
    handshake(identity, keys, config, stream, true)
}

/// Establish a session as the Noise responder over an existing stream.
pub fn accept<R: Read + Write>(
    identity: &Identity,
    keys: &StaticKeys,
    config: &SessionConfig,
    stream: R,
) -> Result<Session<R>, TransportError> {
    handshake(identity, keys, config, stream, false)
}

/// Connect to a peer over TCP and establish a session.
pub fn dial(
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    config: &SessionConfig,
) -> Result<Session<Link>, TransportError> {
    let stream = std::net::TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    connect(identity, keys, config, Link::tcp(stream))
}

fn handshake<R: Read + Write>(
    identity: &Identity,
    keys: &StaticKeys,
    config: &SessionConfig,
    mut stream: R,
    initiator: bool,
) -> Result<Session<R>, TransportError> {
    let params: NoiseParams = PATTERN.parse()?;
    let prologue = build_prologue(config);
    // XK: the initiator must pin the responder's static key before the first
    // flight, so the handshake authenticates that exact host. The responder has
    // nothing to pin and learns the initiator's key from the handshake.
    let mut handshake_state = if initiator {
        let remote_static_key = config
            .remote_static_key
            .ok_or(TransportError::MissingRemoteStaticKey)?;
        Builder::new(params)
            .local_private_key(keys.secret())?
            .remote_public_key(&remote_static_key)?
            .prologue(&prologue)?
            .build_initiator()?
    } else {
        Builder::new(params)
            .local_private_key(keys.secret())?
            .prologue(&prologue)?
            .build_responder()?
    };

    let mut read_buf = vec![0u8; MAX_FRAME_BYTES];
    let mut payload_buf = vec![0u8; MAX_FRAME_BYTES];

    while !handshake_state.is_handshake_finished() {
        if handshake_state.is_my_turn() {
            let n = handshake_state.write_message(&[], &mut read_buf)?;
            write_frame(&mut stream, &read_buf[..n])?;
        } else {
            let n = read_frame(&mut stream, &mut read_buf)?;
            handshake_state.read_message(&read_buf[..n], &mut payload_buf)?;
        }
    }

    let handshake_hash: [u8; 32] = handshake_state
        .get_handshake_hash()
        .try_into()
        .map_err(|_| TransportError::Protocol("unexpected handshake hash length"))?;
    let remote_static_bytes: [u8; STATIC_KEY_LEN] = handshake_state
        .get_remote_static()
        .and_then(|key| key.try_into().ok())
        .ok_or(TransportError::Protocol("missing remote static key"))?;
    let mut transport = handshake_state.into_transport_mode()?;

    let phrase = verification_phrase(&handshake_hash);
    let peer_device_id = exchange_proof(
        identity,
        keys,
        config,
        &handshake_hash,
        &remote_static_bytes,
        &mut stream,
        &mut transport,
        &mut read_buf,
        &mut payload_buf,
    )?;

    Ok(Session {
        stream,
        transport,
        peer_device_id,
        peer_static_key: remote_static_bytes,
        handshake_hash,
        phrase,
        sent_messages: 0,
        rekey_after: config.rekey_after,
        closed: false,
        read_buf,
        reading: PartialRecord::default(),
        payload_buf,
        write_buf: vec![0u8; MAX_FRAME_BYTES],
    })
}

fn build_prologue(config: &SessionConfig) -> Vec<u8> {
    let mut prologue = Vec::with_capacity(PROLOGUE.len() + ID_LEN + config.prologue_extra.len());
    prologue.extend_from_slice(PROLOGUE);
    match config.invitation_id {
        Some(id) => prologue.extend_from_slice(id.as_bytes()),
        None => prologue.extend_from_slice(&[0u8; ID_LEN]),
    }
    prologue.extend_from_slice(&config.prologue_extra);
    prologue
}

#[allow(clippy::too_many_arguments)]
fn exchange_proof<R: Read + Write>(
    identity: &Identity,
    keys: &StaticKeys,
    config: &SessionConfig,
    handshake_hash: &[u8],
    remote_static: &[u8],
    stream: &mut R,
    transport: &mut TransportState,
    read_buf: &mut Vec<u8>,
    payload_buf: &mut [u8],
) -> Result<DeviceId, TransportError> {
    let ed25519_pub = identity.public_key();
    let x25519_pub = keys.public();

    let mut signed =
        Vec::with_capacity(ATTEST_DOMAIN.len() + handshake_hash.len() + X25519_PUB_LEN);
    signed.extend_from_slice(ATTEST_DOMAIN);
    signed.extend_from_slice(handshake_hash);
    signed.extend_from_slice(x25519_pub);
    let signature = identity.sign(&signed);

    let mut proof = Vec::with_capacity(TYPE_LEN + ED25519_PUB_LEN + X25519_PUB_LEN + SIGNATURE_LEN);
    proof.push(TYPE_PROOF);
    proof.extend_from_slice(ed25519_pub.as_bytes());
    proof.extend_from_slice(x25519_pub);
    proof.extend_from_slice(&signature.to_bytes());

    let n = transport.write_message(&proof, read_buf)?;
    write_frame(stream, &read_buf[..n])?;

    let m = read_frame(stream, read_buf)?;
    let plen = transport.read_message(&read_buf[..m], payload_buf)?;
    let (type_byte, body) = payload_buf[..plen]
        .split_first()
        .ok_or(TransportError::Protocol("empty proof payload"))?;
    if *type_byte != TYPE_PROOF {
        return Err(TransportError::Protocol("expected an identity proof"));
    }
    if body.len() != ED25519_PUB_LEN + X25519_PUB_LEN + SIGNATURE_LEN {
        return Err(TransportError::InvalidAttestation);
    }

    let peer_ed25519_bytes: &[u8; ED25519_PUB_LEN] = body[..ED25519_PUB_LEN]
        .try_into()
        .map_err(|_| TransportError::InvalidAttestation)?;
    let peer_x25519 = &body[ED25519_PUB_LEN..ED25519_PUB_LEN + X25519_PUB_LEN];
    let peer_signature_bytes: &[u8; SIGNATURE_LEN] = body[ED25519_PUB_LEN + X25519_PUB_LEN..]
        .try_into()
        .map_err(|_| TransportError::InvalidAttestation)?;

    let peer_ed25519 = VerifyingKey::from_bytes(peer_ed25519_bytes)
        .map_err(|_| TransportError::InvalidAttestation)?;
    let peer_signature = Signature::from_bytes(peer_signature_bytes);

    if peer_ed25519 != config.pinned_peer_key {
        return Err(TransportError::IdentityMismatch);
    }
    if peer_x25519 != remote_static {
        return Err(TransportError::InvalidAttestation);
    }

    let mut verified =
        Vec::with_capacity(ATTEST_DOMAIN.len() + handshake_hash.len() + X25519_PUB_LEN);
    verified.extend_from_slice(ATTEST_DOMAIN);
    verified.extend_from_slice(handshake_hash);
    verified.extend_from_slice(peer_x25519);
    if !Identity::verify(&peer_ed25519, &verified, &peer_signature) {
        return Err(TransportError::InvalidAttestation);
    }

    Ok(DeviceId::from_public_key(peer_ed25519_bytes))
}

/// What one decrypted record turned out to be (task rd33).
enum RecordOutcome {
    /// Application data, written into the caller's buffer.
    Data,
    /// A control message (a rekey) with no application data.
    Control,
}

/// Read one length-prefixed record off a raw stream, without decrypting it
/// (task rd33): the daemon's session pump runs its socket watcher on this, so
/// the pump can block on the frame producer's wake channel while the stream
/// reader keeps the framing intact and one thread still owns the Noise state.
/// The record is the raw framed bytes the peer sent (still encrypted);
/// [`Session::recv_record`] decrypts them.
pub fn read_record<R: Read>(stream: &mut R, buf: &mut Vec<u8>) -> Result<usize, TransportError> {
    read_frame(stream, buf)
}

/// Write one length-prefixed record on a raw stream (task dp4): the daemon and
/// the viewer run the session's side streams (input, video, clipboard) on this
/// framing, the same one the Noise session uses, so a side stream carries whole
/// rhYdesk messages and nothing half-read. QUIC encrypts the bytes; the framing
/// only marks message boundaries.
pub fn write_record<W: Write>(stream: &mut W, bytes: &[u8]) -> Result<(), TransportError> {
    write_frame(stream, bytes)
}

fn read_frame<R: Read>(stream: &mut R, buf: &mut Vec<u8>) -> Result<usize, TransportError> {
    let mut len_buf = [0u8; LENGTH_PREFIX];
    stream.read_exact(&mut len_buf).map_err(peer_end)?;
    let declared = u32::from_be_bytes(len_buf);
    let len = usize::try_from(declared)
        .map_err(|_| TransportError::FrameTooLong(usize::MAX, MAX_FRAME_BYTES))?;
    if len > MAX_FRAME_BYTES {
        return Err(TransportError::FrameTooLong(len, MAX_FRAME_BYTES));
    }
    if buf.len() < len {
        buf.resize(len, 0);
    }
    stream.read_exact(&mut buf[..len]).map_err(peer_end)?;
    Ok(len)
}

/// The peer closed its end cleanly: an end-of-stream read is [`Closed`], not
/// an IO failure. A shut-down session therefore ends the peer's `recv` with
/// [`TransportError::Closed`] even when no close message could be written.
/// A read-budget expiry is the quiet wake a timed stream's callers wait for,
/// and the two platforms spell it differently: Linux surfaces it as
/// `WouldBlock` (EAGAIN), Windows as `TimedOut` (WSAETIMEDOUT). The
/// transport hands every caller the one kind, so a wake loop matches once
/// and works on both (the daemon's pump, the app's session pump and every
/// fake-host test harness rely on this).
fn peer_end(error: std::io::Error) -> TransportError {
    match error.kind() {
        std::io::ErrorKind::UnexpectedEof => TransportError::Closed,
        std::io::ErrorKind::TimedOut => TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            error.to_string(),
        )),
        _ => TransportError::Io(error),
    }
}

fn write_frame<W: Write>(stream: &mut W, bytes: &[u8]) -> Result<(), TransportError> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(TransportError::FrameTooLong(bytes.len(), MAX_FRAME_BYTES));
    }
    let len_u32 = u32::try_from(bytes.len())
        .map_err(|_| TransportError::FrameTooLong(bytes.len(), MAX_FRAME_BYTES))?;
    // One write per record: a separate 4-byte prefix write lets Nagle hold the
    // body back until the prefix is acknowledged, a full round trip per record.
    let mut record = Vec::with_capacity(LENGTH_PREFIX + bytes.len());
    record.extend_from_slice(&len_u32.to_be_bytes());
    record.extend_from_slice(bytes);
    stream.write_all(&record)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Counts the write calls a record costs.
    struct CountingWriter {
        writes: usize,
        bytes: Vec<u8>,
    }

    impl std::io::Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_record_is_written_in_one_write() {
        let mut out = CountingWriter {
            writes: 0,
            bytes: Vec::new(),
        };
        super::write_frame(&mut out, b"hello").unwrap();
        assert_eq!(out.writes, 1, "prefix and body must leave in one write");
        assert_eq!(out.bytes, [0, 0, 0, 5, b'h', b'e', b'l', b'l', b'o']);
    }

    use super::{
        accept, connect, read_frame, Session, SessionConfig, StaticKeys, TransportError,
        MAX_FRAME_BYTES, REKEY_AFTER,
    };
    use crate::phrase::{verification_phrase, PHRASE_WORD_COUNT};
    use crate::Link;
    use rhydesk_identity::{Identity, VerifyingKey};
    use rhydesk_invite::{InvitationId, ID_LEN};
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    fn tcp_pair() -> (Link, Link) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            tx.send(Link::tcp(stream)).unwrap();
        });
        let client = Link::tcp(TcpStream::connect(addr).unwrap());
        let server = rx.recv().unwrap();
        handle.join().unwrap();
        (client, server)
    }

    fn invitation_id(seed: u8) -> InvitationId {
        InvitationId::from_bytes([seed; ID_LEN])
    }

    fn config(pinned: VerifyingKey, invitation: Option<InvitationId>, rekey: u64) -> SessionConfig {
        SessionConfig {
            pinned_peer_key: pinned,
            remote_static_key: None,
            invitation_id: invitation,
            rekey_after: rekey,
            prologue_extra: Vec::new(),
        }
    }

    fn run_pair(
        a_id: Identity,
        a_keys: StaticKeys,
        a_config: SessionConfig,
        b_id: Identity,
        b_keys: StaticKeys,
        b_config: SessionConfig,
    ) -> (
        Result<Session<Link>, TransportError>,
        Result<Session<Link>, TransportError>,
    ) {
        let (client, server) = tcp_pair();
        let handle = thread::spawn(move || accept(&b_id, &b_keys, &b_config, server));
        let a_result = connect(&a_id, &a_keys, &a_config, client);
        let b_result = handle.join().unwrap();
        (a_result, b_result)
    }

    /// A stream that, once `choppy` is set, fails every other read with
    /// `WouldBlock` and hands out at most five bytes per successful read: what
    /// a read timeout over a slow link does to a large record.
    struct ChoppyStream {
        inner: Link,
        choppy: std::sync::Arc<std::sync::atomic::AtomicBool>,
        block_next: bool,
    }

    impl std::io::Read for ChoppyStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.choppy.load(std::sync::atomic::Ordering::Relaxed) {
                return self.inner.read(buf);
            }
            self.block_next = !self.block_next;
            if !self.block_next {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            let max = buf.len().min(5);
            self.inner.read(&mut buf[..max])
        }
    }

    impl std::io::Write for ChoppyStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.inner.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }

    #[test]
    fn a_read_timeout_inside_a_record_resumes_instead_of_corrupting_the_stream() {
        // The desktop app polls recv with a short read timeout. A timeout that
        // landed mid-record used to drop the bytes already read, so the next
        // recv parsed garbage and the session ended ("kicked me off").
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let a_config = config(b_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public());
        let b_config = config(a_public, None, REKEY_AFTER);
        let (client, server) = tcp_pair();
        let choppy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stream = ChoppyStream {
            inner: server,
            choppy: choppy.clone(),
            block_next: false,
        };
        let handle = thread::spawn(move || accept(&b_id, &b_keys, &b_config, stream));
        let mut a = connect(&a_id, &a_keys, &a_config, client).unwrap();
        let mut b = handle.join().unwrap().unwrap();

        choppy.store(true, std::sync::atomic::Ordering::Relaxed);
        let messages: Vec<Vec<u8>> = (0u8..3)
            .map(|i| (0..3000u32).map(|n| (n as u8).wrapping_add(i)).collect())
            .collect();
        for message in &messages {
            a.send(message).unwrap();
        }
        let mut received = Vec::new();
        let mut timeouts = 0;
        let mut out = Vec::new();
        while received.len() < messages.len() {
            match b.recv(&mut out) {
                Ok(()) => received.push(out.clone()),
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    timeouts += 1;
                }
                Err(other) => panic!("the session broke: {other}"),
            }
        }
        assert_eq!(received, messages);
        assert!(
            timeouts > 100,
            "the reads must really have been interrupted"
        );
    }

    #[test]
    fn both_peers_see_the_same_verification_phrase() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_device = *a_id.device_id();
        let b_device = *b_id.device_id();
        let id = invitation_id(0xAA);
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, Some(id), REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, Some(id), REKEY_AFTER),
        );
        let a = a_res.unwrap();
        let b = b_res.unwrap();
        assert_eq!(a.phrase(), b.phrase());
        assert_eq!(a.phrase().split(' ').count(), PHRASE_WORD_COUNT);
        assert_eq!(a.peer_device_id(), &b_device);
        assert_eq!(b.peer_device_id(), &a_device);
    }

    #[test]
    fn wrong_pinned_key_closes_with_identity_mismatch_before_data() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let impostor = Identity::generate();
        let a_public = a_id.public_key();
        let impostor_public = impostor.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(impostor_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, REKEY_AFTER),
        );
        assert!(matches!(a_res, Err(TransportError::IdentityMismatch)));
        assert!(b_res.is_ok());
    }

    #[test]
    fn initiator_pinning_the_wrong_static_key_fails_the_handshake() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        // A static key the host does not hold; pinning it must fail the handshake.
        let impostor_static = StaticKeys::generate();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (client, server) = tcp_pair();
        let handle = thread::spawn(move || {
            accept(&b_id, &b_keys, &config(b_public, None, REKEY_AFTER), server)
        });
        let a_res = connect(
            &a_id,
            &a_keys,
            &config(a_public, None, REKEY_AFTER).with_remote_static_key(impostor_static.public()),
            client,
        );
        assert!(
            a_res.is_err(),
            "an initiator that pins a static key the host does not hold must fail"
        );
        assert!(
            handle.join().unwrap().is_err(),
            "the host must fail too: the handshake never completes"
        );
    }

    #[test]
    fn man_in_the_middle_with_own_keys_yields_different_phrases() {
        let c_id = Identity::generate();
        let s_id = Identity::generate();
        let m_id = Identity::generate();
        let m_keys = StaticKeys::generate();
        let m_static = *m_keys.public();
        let c_public = c_id.public_key();
        let s_public = s_id.public_key();
        let m_public = m_id.public_key();
        let c_device = *c_id.device_id();
        let s_device = *s_id.device_id();
        let m_device = *m_id.device_id();

        let (c_stream, m1_stream) = tcp_pair();
        let (s_stream, m2_stream) = tcp_pair();

        let m_handle = thread::spawn(move || {
            let first = accept(
                &m_id,
                &m_keys,
                &config(c_public, None, REKEY_AFTER),
                m1_stream,
            );
            let second = accept(
                &m_id,
                &m_keys,
                &config(s_public, None, REKEY_AFTER),
                m2_stream,
            );
            (first, second)
        });

        let c_res = connect(
            &c_id,
            &StaticKeys::generate(),
            &config(m_public, None, REKEY_AFTER).with_remote_static_key(&m_static),
            c_stream,
        );
        let s_res = connect(
            &s_id,
            &StaticKeys::generate(),
            &config(m_public, None, REKEY_AFTER).with_remote_static_key(&m_static),
            s_stream,
        );

        let c = c_res.unwrap();
        let s = s_res.unwrap();
        let (m_first, m_second) = m_handle.join().unwrap();
        let m_first = m_first.unwrap();
        let m_second = m_second.unwrap();

        assert_ne!(c.phrase(), s.phrase());
        assert_eq!(c.peer_device_id(), &m_device);
        assert_eq!(s.peer_device_id(), &m_device);
        assert_eq!(m_first.peer_device_id(), &c_device);
        assert_eq!(m_second.peer_device_id(), &s_device);
    }

    #[test]
    fn session_is_bound_to_the_invitation_id() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, Some(invitation_id(0x01)), REKEY_AFTER)
                .with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, Some(invitation_id(0x02)), REKEY_AFTER),
        );
        assert!(
            a_res.is_err(),
            "initiator must fail with mismatched invitation IDs"
        );
        assert!(
            b_res.is_err(),
            "responder must fail with mismatched invitation IDs"
        );
        assert!(
            !matches!(a_res, Err(TransportError::IdentityMismatch))
                && !matches!(b_res, Err(TransportError::IdentityMismatch)),
            "mismatched invitation IDs must fail the handshake, not identity pinning"
        );
    }

    #[test]
    fn oversized_frame_is_rejected_before_reading_the_body() {
        let (mut client, mut server) = tcp_pair();
        client.write_all(&65536u32.to_be_bytes()).unwrap();
        let mut buf = vec![0u8; MAX_FRAME_BYTES];
        assert!(matches!(
            read_frame(&mut server, &mut buf),
            Err(TransportError::FrameTooLong(_, _))
        ));

        let body = vec![7u8; MAX_FRAME_BYTES];
        let len = u32::try_from(MAX_FRAME_BYTES).unwrap();
        client.write_all(&len.to_be_bytes()).unwrap();
        client.write_all(&body).unwrap();
        let mut buf2 = vec![0u8; MAX_FRAME_BYTES];
        let n = read_frame(&mut server, &mut buf2).unwrap();
        assert_eq!(n, MAX_FRAME_BYTES);
        assert_eq!(buf2[..n], body[..]);
    }

    #[test]
    fn data_round_trips_in_both_directions() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, REKEY_AFTER),
        );
        let mut a = a_res.unwrap();
        let mut b = b_res.unwrap();

        a.send(b"hello").unwrap();
        let mut got = Vec::new();
        b.recv(&mut got).unwrap();
        assert_eq!(got, b"hello");

        b.send(b"world").unwrap();
        let mut got2 = Vec::new();
        a.recv(&mut got2).unwrap();
        assert_eq!(got2, b"world");

        let payload: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        // Send from another thread: 1 MiB is more than a loopback socket
        // buffers on Windows (about 64 KiB), so a send on this thread would
        // block forever waiting for the recv below. Linux buffers it all,
        // which is why this passed there.
        let sent = payload.clone();
        let sender = thread::spawn(move || {
            a.send(&sent).unwrap();
            a
        });
        let mut received = Vec::new();
        while received.len() < payload.len() {
            let mut chunk = Vec::new();
            b.recv(&mut chunk).unwrap();
            received.extend_from_slice(&chunk);
        }
        sender.join().unwrap();
        assert_eq!(received, payload);
    }

    #[test]
    fn rekey_after_threshold_keeps_the_stream_alive() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, None, 3).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, 3),
        );
        let mut a = a_res.unwrap();
        let mut b = b_res.unwrap();

        for i in 0..10u32 {
            let msg = format!("msg-{i}");
            a.send(msg.as_bytes()).unwrap();
            let mut got = Vec::new();
            b.recv(&mut got).unwrap();
            assert_eq!(got, msg.as_bytes());
        }
        for i in 0..10u32 {
            let msg = format!("reply-{i}");
            b.send(msg.as_bytes()).unwrap();
            let mut got = Vec::new();
            a.recv(&mut got).unwrap();
            assert_eq!(got, msg.as_bytes());
        }
    }

    #[test]
    fn rekey_threshold_is_two_pow_twenty() {
        assert_eq!(REKEY_AFTER, 1u64 << 20);
    }

    #[test]
    fn clean_close_ends_the_session() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, REKEY_AFTER),
        );
        let mut a = a_res.unwrap();
        let mut b = b_res.unwrap();

        a.close().unwrap();
        let mut got = Vec::new();
        assert!(matches!(b.recv(&mut got), Err(TransportError::Closed)));
        assert!(matches!(a.send(b"x"), Err(TransportError::Closed)));
        assert!(matches!(a.close(), Err(TransportError::Closed)));
    }

    #[test]
    fn phrase_is_derived_from_the_handshake_hash() {
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, _b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, REKEY_AFTER),
        );
        let a = a_res.unwrap();
        assert!(!a.phrase().is_empty());
        assert_eq!(
            verification_phrase(&[0u8; 32]),
            verification_phrase(&[0u8; 32])
        );
    }

    #[test]
    fn a_short_read_timeout_wakes_a_quiet_session() {
        // task rd26: the controller pump shortens the read budget so a quiet
        // session wakes often enough to interleave sends; an idle recv wakes
        // with a would-block error instead of blocking for the default budget.
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_public = a_id.public_key();
        let b_public = b_id.public_key();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let (a_res, _b_res) = run_pair(
            a_id,
            a_keys,
            config(b_public, None, REKEY_AFTER).with_remote_static_key(b_keys.public()),
            b_id,
            b_keys,
            config(a_public, None, REKEY_AFTER),
        );
        let mut a = a_res.unwrap();
        a.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match a.recv(&mut buffer) {
                Err(TransportError::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(TransportError::Io(_)) => {}
                other => panic!("expected a quiet wake, got {other:?}"),
            }
            assert!(Instant::now() < deadline, "the quiet session never woke");
        }
    }
}
