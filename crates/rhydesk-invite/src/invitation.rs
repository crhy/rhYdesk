use std::fmt;
use std::net::IpAddr;

use rhydesk_identity::{Identity, Signature, VerifyingKey};
use thiserror::Error;
use zeroize::Zeroize;

/// Invitation format version this crate writes and accepts. Version 2 adds
/// the host's static X25519 key beside the Ed25519 public key, so the client
/// can pin the host before connecting and the handshake authenticates that
/// exact host.
pub const INVITE_VERSION: u8 = 2;

/// The invitation and its QR input are bounded to 1 KiB (design section 03).
pub const MAX_INPUT_BYTES: usize = 1024;

/// Maximum number of endpoint hints in one invitation.
pub const MAX_HINTS: usize = 8;

/// Maximum host display name length in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// Maximum expiry, in seconds from issue.
pub const MAX_EXPIRY_SECS: u16 = 300;

/// Length of the random invitation ID.
pub const ID_LEN: usize = 16;

/// Length of the random pairing secret.
pub const SECRET_LEN: usize = 16;

/// Length of an Ed25519 public key.
pub const PUBLIC_KEY_LEN: usize = 32;

/// Length of the host's static Noise X25519 public key. The invitation
/// carries it beside the Ed25519 key so the client pins the host before
/// connecting: the XK handshake authenticates that exact static key, so a
/// different host fails.
pub const STATIC_KEY_LEN: usize = 32;

/// Length of an Ed25519 signature appended after the canonical bytes.
pub const SIGNATURE_LEN: usize = 64;

/// How the invitation travels to the destination PC (design section 03).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Mode {
    /// A fresh single-use secret rides directly in the QR.
    Quick = 1,
    /// The QR carries an encrypted envelope; the envelope itself is a later
    /// task. The mode byte is authenticated like everything else.
    Protected = 2,
}

impl Mode {
    /// The wire byte for this mode.
    pub fn as_byte(&self) -> u8 {
        *self as u8
    }

    /// Parse a wire byte; only 1 (Quick) and 2 (Protected) exist.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Quick),
            2 => Some(Self::Protected),
            _ => None,
        }
    }
}

/// The permission ceiling an invitation may carry (design sections 03 and
/// 06): the most the host will grant through this invitation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Permissions(u8);

impl Permissions {
    /// No permissions at all.
    pub const NONE: Self = Self(0);
    /// Screen viewing only.
    pub const VIEW: Self = Self(1);
    /// Pointer and keyboard input.
    pub const CONTROL: Self = Self(2);
    /// Clipboard text.
    pub const CLIPBOARD: Self = Self(4);

    /// Bits that exist; anything else is an error.
    const KNOWN_BITS: u8 = Self::VIEW.0 | Self::CONTROL.0 | Self::CLIPBOARD.0;

    /// Parse wire bits; unknown bits are rejected.
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::KNOWN_BITS == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// The wire bits.
    pub const fn as_bits(&self) -> u8 {
        self.0
    }

    /// Whether this ceiling includes every bit of `other`.
    pub const fn contains(&self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the ceiling is empty.
    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Permissions {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitAnd for Permissions {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// One endpoint hint: an IP address and a port. Hostnames are never allowed
/// (design section 03: compact endpoint hints).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct EndpointHint {
    addr: IpAddr,
    port: u16,
}

impl EndpointHint {
    /// A hint for `addr:port`.
    pub fn new(addr: IpAddr, port: u16) -> Self {
        Self { addr, port }
    }

    /// The IP address.
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }
}

/// The random ID of one invitation; 16 bytes from the OS random source.
/// Not secret: it is safe to log and display.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct InvitationId([u8; ID_LEN]);

impl InvitationId {
    /// Wrap 16 raw bytes.
    pub fn from_bytes(bytes: [u8; ID_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8; ID_LEN] {
        &self.0
    }

    /// Lowercase hex display.
    pub fn to_hex(&self) -> String {
        hex_encode(&self.0)
    }
}

impl fmt::Display for InvitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for InvitationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The contents of an invitation, before the host stamps it with an issue
/// counter, ID and pairing secret (design section 03).
#[derive(Clone, Debug)]
pub struct IssueSpec {
    /// How the invitation travels.
    pub mode: Mode,
    /// The host display name the peer sees; at most 64 characters.
    pub display_name: String,
    /// Endpoint hints; at most 8, IPs and ports only.
    pub hints: Vec<EndpointHint>,
    /// Seconds from issue until expiry; at most 300.
    pub expires_in_secs: u16,
    /// The permission ceiling.
    pub permissions: Permissions,
}

/// One signed invitation (design section 03), bounded to 1 KiB.
///
/// Invariants, enforced at construction and again by [`parse_canonical`]:
/// version 2, a known mode, a display name of at most 64 characters, at most
/// 8 endpoint hints, an expiry of at most 300 seconds and known permission
/// bits. The pairing secret comes from the OS random source, is zeroized on
/// drop and is never printed by `Debug`.
#[derive(Clone, PartialEq)]
pub struct Invitation {
    version: u8,
    mode: Mode,
    id: InvitationId,
    host_public_key: VerifyingKey,
    host_static_key: [u8; STATIC_KEY_LEN],
    display_name: String,
    hints: Vec<EndpointHint>,
    expires_in_secs: u16,
    issue_counter: u64,
    permissions: Permissions,
    pairing_secret: [u8; SECRET_LEN],
}

impl Invitation {
    /// Assemble a validated invitation. The caller must have enforced the
    /// limits; [`crate::InvitationBook::issue`] validates before calling this
    /// and [`parse_canonical`] validates while parsing.
    pub(crate) fn from_parts(
        spec: &IssueSpec,
        issue_counter: u64,
        id: InvitationId,
        pairing_secret: [u8; SECRET_LEN],
        host_public_key: VerifyingKey,
        host_static_key: [u8; STATIC_KEY_LEN],
    ) -> Self {
        Self {
            version: INVITE_VERSION,
            mode: spec.mode,
            id,
            host_public_key,
            host_static_key,
            display_name: spec.display_name.clone(),
            hints: spec.hints.clone(),
            expires_in_secs: spec.expires_in_secs,
            issue_counter,
            permissions: spec.permissions,
            pairing_secret,
        }
    }

    /// The format version (always 2 here).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// How the invitation travels.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The random invitation ID.
    pub fn id(&self) -> &InvitationId {
        &self.id
    }

    /// The host's public verification key.
    pub fn host_public_key(&self) -> &VerifyingKey {
        &self.host_public_key
    }

    /// The host's static Noise X25519 public key. The client pins it before
    /// connecting so the handshake authenticates that exact host. Public
    /// value: safe to log and store.
    pub fn host_static_key(&self) -> &[u8; STATIC_KEY_LEN] {
        &self.host_static_key
    }

    /// The host display name the peer sees before approving.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Endpoint hints for the host.
    pub fn hints(&self) -> &[EndpointHint] {
        &self.hints
    }

    /// Seconds from issue until the invitation expires.
    pub fn expires_in_secs(&self) -> u16 {
        self.expires_in_secs
    }

    /// The host-side issuance counter stamped at issue time.
    pub fn issue_counter(&self) -> u64 {
        self.issue_counter
    }

    /// The permission ceiling.
    pub fn permissions(&self) -> Permissions {
        self.permissions
    }

    /// The pairing secret. Read-only access; never log it.
    pub fn pairing_secret(&self) -> &[u8; SECRET_LEN] {
        &self.pairing_secret
    }
}

impl Drop for Invitation {
    fn drop(&mut self) {
        self.pairing_secret.zeroize();
    }
}

impl fmt::Debug for Invitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invitation")
            .field("version", &self.version)
            .field("mode", &self.mode)
            .field("id", &self.id)
            .field("host_key", &hex_encode(self.host_public_key.as_bytes()))
            .field("host_static_key", &hex_encode(&self.host_static_key))
            .field("display_name", &self.display_name)
            .field("hints", &self.hints)
            .field("expires_in_secs", &self.expires_in_secs)
            .field("issue_counter", &self.issue_counter)
            .field("permissions", &self.permissions)
            .field("pairing_secret", &"[redacted]")
            .finish()
    }
}

/// The canonical byte encoding: big-endian, fixed field order.
///
/// ```text
/// u8        version (2)
/// u8        mode (1 Quick, 2 Protected)
/// [u8; 16]  invitation ID
/// [u8; 32]  host public key
/// [u8; 32]  host static X25519 key
/// u16       display name byte length + UTF-8 bytes (<= 64 chars)
/// u8        hint count (<= 8)
/// per hint: u8 family (4 or 6), address bytes (4 or 16), u16 port
/// u16       expiry seconds from issue (<= 300)
/// u64       issue counter
/// u8        permission bits
/// [u8; 16]  pairing secret
/// ```
///
/// The host signs exactly these bytes.
pub fn canonical_bytes(invitation: &Invitation) -> Vec<u8> {
    let name = invitation.display_name.as_bytes();
    let mut out = Vec::with_capacity(96 + name.len() + invitation.hints.len() * 19);
    out.push(invitation.version);
    out.push(invitation.mode.as_byte());
    out.extend_from_slice(invitation.id.as_bytes());
    out.extend_from_slice(invitation.host_public_key.as_bytes());
    out.extend_from_slice(&invitation.host_static_key);
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name);
    out.push(invitation.hints.len() as u8);
    for hint in invitation.hints() {
        match hint.addr() {
            IpAddr::V4(v4) => {
                out.push(4);
                out.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                out.push(6);
                out.extend_from_slice(&v6.octets());
            }
        }
        out.extend_from_slice(&hint.port().to_be_bytes());
    }
    out.extend_from_slice(&invitation.expires_in_secs.to_be_bytes());
    out.extend_from_slice(&invitation.issue_counter.to_be_bytes());
    out.push(invitation.permissions.as_bits());
    out.extend_from_slice(invitation.pairing_secret());
    out
}

/// The bytes that go into the QR: canonical encoding plus the 64-byte
/// Ed25519 signature over exactly those canonical bytes.
pub fn signed_bytes(invitation: &Invitation, identity: &Identity) -> Vec<u8> {
    let canonical = canonical_bytes(invitation);
    let signature = identity.sign(&canonical);
    let mut out = Vec::with_capacity(canonical.len() + SIGNATURE_LEN);
    out.extend_from_slice(&canonical);
    out.extend_from_slice(&signature.to_bytes());
    out
}

/// Parse signed invitation bytes: the canonical encoding plus the 64-byte
/// Ed25519 signature over exactly those bytes. Size limits, structure and
/// the host signature are all checked here, so every path that trusts a
/// scanned QR or an envelope-decrypted payload funnels through this one
/// function.
pub fn parse_signed(bytes: &[u8]) -> Result<Invitation, DecodeError> {
    if bytes.len() < SIGNATURE_LEN {
        return Err(DecodeError::PayloadTooShort(bytes.len()));
    }
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::PayloadTooLong(bytes.len()));
    }
    let (canonical, signature) = bytes.split_at(bytes.len() - SIGNATURE_LEN);
    let signature = Signature::from_bytes(signature.try_into().expect("length checked above"));
    let invitation = parse_canonical(canonical)?;
    if !Identity::verify(invitation.host_public_key(), canonical, &signature) {
        return Err(DecodeError::BadSignature);
    }
    Ok(invitation)
}

/// Parse canonical bytes with every limit re-checked. Trailing bytes, unknown
/// versions or modes, over-limit names, hints and expiries are errors.
pub(crate) fn parse_canonical(bytes: &[u8]) -> Result<Invitation, DecodeError> {
    let mut reader = Reader::new(bytes);
    let version = reader.u8()?;
    if version != INVITE_VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    let mode_byte = reader.u8()?;
    let mode = Mode::from_byte(mode_byte).ok_or(DecodeError::UnknownMode(mode_byte))?;
    let id = InvitationId::from_bytes(array_of(reader.take(ID_LEN)?));
    let host_public_key = VerifyingKey::from_bytes(&array_of(reader.take(PUBLIC_KEY_LEN)?))
        .map_err(|_| DecodeError::InvalidPublicKey)?;
    let host_static_key = array_of(reader.take(STATIC_KEY_LEN)?);
    let name_len = usize::from(reader.u16()?);
    let display_name =
        String::from_utf8(reader.take(name_len)?.to_vec()).map_err(|_| DecodeError::InvalidName)?;
    let name_chars = display_name.chars().count();
    if name_chars > MAX_NAME_CHARS {
        return Err(DecodeError::NameTooLong(name_chars));
    }
    let hint_count = reader.u8()?;
    if usize::from(hint_count) > MAX_HINTS {
        return Err(DecodeError::TooManyHints(usize::from(hint_count)));
    }
    let mut hints = Vec::with_capacity(usize::from(hint_count));
    for _ in 0..hint_count {
        let family = reader.u8()?;
        let addr = match family {
            4 => IpAddr::from(array_of::<4>(reader.take(4)?)),
            6 => IpAddr::from(array_of::<16>(reader.take(16)?)),
            _ => return Err(DecodeError::InvalidEndpoint),
        };
        let port = reader.u16()?;
        hints.push(EndpointHint::new(addr, port));
    }
    let expires_in_secs = reader.u16()?;
    if expires_in_secs > MAX_EXPIRY_SECS {
        return Err(DecodeError::ExpiryTooLong(expires_in_secs));
    }
    let issue_counter = reader.u64()?;
    let permission_bits = reader.u8()?;
    let permissions = Permissions::from_bits(permission_bits)
        .ok_or(DecodeError::InvalidPermissions(permission_bits))?;
    let pairing_secret = array_of(reader.take(SECRET_LEN)?);
    if reader.remaining() > 0 {
        return Err(DecodeError::TrailingBytes(reader.remaining()));
    }
    let spec = IssueSpec {
        mode,
        display_name,
        hints,
        expires_in_secs,
        permissions,
    };
    Ok(Invitation::from_parts(
        &spec,
        issue_counter,
        id,
        pairing_secret,
        host_public_key,
        host_static_key,
    ))
}

/// Errors while parsing untrusted invitation input (QR text, files).
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum DecodeError {
    #[error("QR input is {0} bytes, over the {MAX_INPUT_BYTES}-byte limit")]
    InputTooLong(usize),
    #[error("QR text does not start with the rhYdesk invitation prefix")]
    UnknownPrefix,
    #[error("QR payload is not valid URL-safe base64")]
    InvalidBase64,
    #[error("signed payload is {0} bytes, too short to hold a signature")]
    PayloadTooShort(usize),
    #[error("signed payload is {0} bytes, over the {MAX_INPUT_BYTES}-byte limit")]
    PayloadTooLong(usize),
    #[error("unsupported invitation version {0}")]
    UnsupportedVersion(u8),
    #[error("unknown invitation mode {0}")]
    UnknownMode(u8),
    #[error("invalid host public key")]
    InvalidPublicKey,
    #[error("host display name is not valid UTF-8")]
    InvalidName,
    #[error("host display name has {0} characters, over the {MAX_NAME_CHARS}-character limit")]
    NameTooLong(usize),
    #[error("invitation has {0} endpoint hints, over the {MAX_HINTS} limit")]
    TooManyHints(usize),
    #[error("invalid endpoint hint")]
    InvalidEndpoint,
    #[error("expiry is {0} seconds, over the {MAX_EXPIRY_SECS}-second limit")]
    ExpiryTooLong(u16),
    #[error("unknown permission bits {0}")]
    InvalidPermissions(u8),
    #[error("canonical invitation has {0} trailing bytes")]
    TrailingBytes(usize),
    #[error("canonical invitation is truncated")]
    Truncated,
    #[error("invitation signature is invalid")]
    BadSignature,
}

/// A bounds-checked big-endian reader over canonical bytes.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        let byte = *self.bytes.get(self.pos).ok_or(DecodeError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        let slice = self.take(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        let slice = self.take(8)?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(slice);
        Ok(u64::from_be_bytes(buf))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.pos.checked_add(len).ok_or(DecodeError::Truncated)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(slice)
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }
}

fn array_of<const N: usize>(slice: &[u8]) -> [u8; N] {
    // Readers hand out slices of exactly N bytes.
    slice
        .try_into()
        .expect("reader returned a slice of the right length")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use rhydesk_identity::Identity;

    use super::*;

    fn sample_invitation() -> Invitation {
        let id = InvitationId::from_bytes([0xab; ID_LEN]);
        let secret = [0x11; SECRET_LEN];
        let spec = IssueSpec {
            mode: Mode::Quick,
            display_name: "Studio PC".to_string(),
            hints: vec![
                EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000),
                EndpointHint::new(
                    IpAddr::from([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
                    21000,
                ),
            ],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
        };
        Invitation::from_parts(
            &spec,
            7,
            id,
            secret,
            Identity::generate().public_key(),
            [0x22; STATIC_KEY_LEN],
        )
    }

    #[test]
    fn canonical_encoding_round_trips() {
        let invitation = sample_invitation();
        let parsed = parse_canonical(&canonical_bytes(&invitation)).unwrap();
        assert_eq!(parsed, invitation);
    }

    #[test]
    fn debug_output_never_shows_the_pairing_secret() {
        // The sample's secret is sixteen 0x11 bytes: neither its hex nor its decimal bytes may appear.
        let shown = format!("{:?}", sample_invitation());
        assert!(shown.contains("[redacted]"), "{shown}");
        assert!(!shown.contains(&"11".repeat(SECRET_LEN)), "{shown}");
        assert!(!shown.contains("17, 17"), "{shown}");
    }

    #[test]
    fn canonical_encoding_is_bounded_to_1_kib() {
        // Worst case: 64 four-byte UTF-8 characters and eight IPv6 hints.
        let long_name = "a".repeat(MAX_NAME_CHARS);
        let hints: Vec<EndpointHint> = (0..MAX_HINTS)
            .map(|i| {
                EndpointHint::new(
                    IpAddr::from([
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        u8::try_from(i).unwrap(),
                    ]),
                    21000,
                )
            })
            .collect();
        let spec = IssueSpec {
            mode: Mode::Protected,
            display_name: long_name,
            hints,
            expires_in_secs: MAX_EXPIRY_SECS,
            permissions: Permissions::VIEW | Permissions::CONTROL | Permissions::CLIPBOARD,
        };
        let invitation = Invitation::from_parts(
            &spec,
            u64::MAX,
            InvitationId::from_bytes([2; ID_LEN]),
            [3; SECRET_LEN],
            Identity::generate().public_key(),
            [4; STATIC_KEY_LEN],
        );
        assert!(canonical_bytes(&invitation).len() + SIGNATURE_LEN <= MAX_INPUT_BYTES);
    }

    #[test]
    fn parse_signed_round_trips_and_rejects_forgery_and_truncation() {
        let identity = Identity::generate();
        let spec = IssueSpec {
            mode: Mode::Quick,
            display_name: "Studio".to_string(),
            hints: Vec::new(),
            expires_in_secs: 300,
            permissions: Permissions::VIEW,
        };
        let invitation = Invitation::from_parts(
            &spec,
            1,
            InvitationId::from_bytes([1; ID_LEN]),
            [2; SECRET_LEN],
            identity.public_key(),
            [3; STATIC_KEY_LEN],
        );
        let signed = signed_bytes(&invitation, &identity);
        let parsed = parse_signed(&signed).unwrap();
        assert_eq!(parsed, invitation);
        assert_eq!(parsed.host_static_key(), &[3; STATIC_KEY_LEN]);

        // A forged signature fails.
        let stranger = Identity::generate();
        let forged = stranger.sign(&canonical_bytes(&invitation));
        let mut payload = canonical_bytes(&invitation);
        payload.extend_from_slice(&forged.to_bytes());
        assert_eq!(parse_signed(&payload), Err(DecodeError::BadSignature));

        // A truncated payload and an oversized one are rejected.
        assert!(matches!(
            parse_signed(&signed[..signed.len() - 1]),
            Err(DecodeError::Truncated)
        ));
        assert!(matches!(
            parse_signed(&[0u8; SIGNATURE_LEN - 1]),
            Err(DecodeError::PayloadTooShort(_))
        ));
        assert!(matches!(
            parse_signed(&vec![0u8; MAX_INPUT_BYTES + 1]),
            Err(DecodeError::PayloadTooLong(_))
        ));
    }

    #[test]
    fn canonical_parse_rejects_trailing_bytes() {
        let mut bytes = canonical_bytes(&sample_invitation());
        bytes.push(0xff);
        assert_eq!(parse_canonical(&bytes), Err(DecodeError::TrailingBytes(1)));
    }

    #[test]
    fn canonical_parse_rejects_truncated_input() {
        let bytes = canonical_bytes(&sample_invitation());
        assert_eq!(
            parse_canonical(&bytes[..bytes.len() - 1]),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn permissions_reject_unknown_bits_and_combine() {
        assert_eq!(Permissions::from_bits(0x08), None);
        assert_eq!(Permissions::from_bits(0xff), None);
        let ceiling = Permissions::VIEW | Permissions::CLIPBOARD;
        assert!(ceiling.contains(Permissions::VIEW));
        assert!(!ceiling.contains(Permissions::CONTROL));
        assert_eq!(ceiling & Permissions::VIEW, Permissions::VIEW);
        assert!(Permissions::NONE.is_empty());
    }

    #[test]
    fn mode_parses_only_known_bytes() {
        assert_eq!(Mode::from_byte(1), Some(Mode::Quick));
        assert_eq!(Mode::from_byte(2), Some(Mode::Protected));
        assert_eq!(Mode::from_byte(0), None);
        assert_eq!(Mode::from_byte(3), None);
        assert_eq!(Mode::from_byte(255), None);
    }
}
