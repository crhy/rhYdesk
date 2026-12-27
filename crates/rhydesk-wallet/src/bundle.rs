use std::fmt;

use base64ct::{Base64UrlUnpadded, Encoding};
use rhydesk_directory::Platform;
use rhydesk_identity::{DeviceId, Identity, Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

use crate::entry::{Hint, WalletEntry, MAX_HINTS, MAX_NAME_GRAPHEMES};
use crate::import::ImportError;

/// Wallet bundle format version this crate writes. Version 2 carries, per
/// entry, the optional pairing ticket the phone issued for it (issue #39
/// step 2); version 1 bundles (no tickets) are still accepted on import.
pub const BUNDLE_VERSION: u8 = 2;

/// Length of the random bundle ID.
pub const BUNDLE_ID_LEN: usize = 16;

/// Length of the Ed25519 signature appended after the canonical bytes.
pub const SIGNATURE_LEN: usize = 64;

/// A bundle carries at most 256 entries (task rule; the wallet itself may
/// hold more, only the send is capped).
pub const MAX_ENTRIES: usize = 256;

/// The whole signed bundle is bounded to 64 KiB (task rule).
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024;

/// One QR holds at most 1024 bytes; a bundle that does not fit travels as a
/// file or link only (task rule).
pub const MAX_QR_BYTES: usize = 1024;

/// A bundle lives at most five minutes (design section 08: "an expiry of five
/// minutes").
pub const MAX_EXPIRY_SECS: u64 = 300;

/// The prefix every wallet-bundle QR text carries.
pub const BUNDLE_QR_PREFIX: &str = "RHYDW1:";

/// Why building a bundle failed.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum BundleError {
    #[error("selection names device {0}, which the wallet does not hold")]
    NotFound(DeviceId),
    #[error("bundle has {0} entries, over the {MAX_ENTRIES} limit")]
    TooManyEntries(usize),
    #[error("signed bundle is {0} bytes, over the {MAX_BUNDLE_BYTES}-byte limit")]
    TooLarge(usize),
    #[error("bundle carries {tickets} tickets for {entries} entries")]
    TicketCountMismatch { tickets: usize, entries: usize },
}

/// Which desktops the phone sends (design section 08: one, a few or all).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Selection {
    /// Exactly one desktop, by device ID.
    One(DeviceId),
    /// Several desktops, by device ID.
    Some(Vec<DeviceId>),
    /// Every desktop in the wallet.
    All,
}

impl Selection {
    pub(crate) fn resolve<'a>(
        &self,
        entries: &'a [WalletEntry],
    ) -> Result<Vec<&'a WalletEntry>, BundleError> {
        match self {
            Self::All => Ok(entries.iter().collect()),
            Self::One(device_id) => Ok(vec![find(entries, device_id)?]),
            Self::Some(device_ids) => device_ids
                .iter()
                .map(|device_id| find(entries, device_id))
                .collect(),
        }
    }
}

fn find<'a>(
    entries: &'a [WalletEntry],
    device_id: &DeviceId,
) -> Result<&'a WalletEntry, BundleError> {
    entries
        .iter()
        .find(|entry| entry.device_id() == device_id)
        .ok_or(BundleError::NotFound(*device_id))
}

/// The random ID of one bundle; 16 bytes from the OS random source. Not
/// secret: clients remember it to reject replays.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct BundleId([u8; BUNDLE_ID_LEN]);

impl BundleId {
    /// Wrap 16 raw bytes.
    pub fn from_bytes(bytes: [u8; BUNDLE_ID_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8; BUNDLE_ID_LEN] {
        &self.0
    }

    /// Lowercase hex display.
    pub fn to_hex(&self) -> String {
        crate::hex::encode(&self.0)
    }
}

impl fmt::Display for BundleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for BundleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for BundleId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for BundleId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_bundle_id(&text)
            .ok_or_else(|| serde::de::Error::custom("expected 32 hexadecimal characters"))
    }
}

fn parse_bundle_id(text: &str) -> Option<BundleId> {
    if text.len() != BUNDLE_ID_LEN * 2 {
        return None;
    }
    let mut bytes = [0u8; BUNDLE_ID_LEN];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        bytes[index] = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
    }
    Some(BundleId(bytes))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A signed wallet bundle (design section 08): the phone signs its own
/// identity key, the selected public cards, an expiry of at most five minutes
/// and a random bundle ID. Clients verify the signature and size limits, then
/// add each desktop as Pending - never as approved.
#[derive(Clone, Debug)]
pub struct WalletBundle {
    version: u8,
    bundle_id: BundleId,
    sender_public_key: [u8; 32],
    issued_secs: u64,
    expires_secs: u64,
    entries: Vec<WalletEntry>,
    /// The pairing ticket per entry, parallel to `entries`; `None` when the
    /// phone is not paired with that host (version 2 only).
    tickets: Vec<Option<Vec<u8>>>,
    /// The exact bytes to deliver: canonical encoding plus the 64-byte
    /// signature over exactly those canonical bytes.
    signed_payload: Vec<u8>,
}

impl WalletBundle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        bundle_id: BundleId,
        sender_public_key: [u8; 32],
        issued_secs: u64,
        expires_secs: u64,
        entries: Vec<WalletEntry>,
        tickets: Vec<Option<Vec<u8>>>,
        phone_identity: &Identity,
    ) -> Result<Self, BundleError> {
        if entries.len() > MAX_ENTRIES {
            return Err(BundleError::TooManyEntries(entries.len()));
        }
        if tickets.len() != entries.len() {
            return Err(BundleError::TicketCountMismatch {
                tickets: tickets.len(),
                entries: entries.len(),
            });
        }
        let canonical = canonical_bytes(
            BUNDLE_VERSION,
            &bundle_id,
            &sender_public_key,
            issued_secs,
            expires_secs,
            &entries,
            &tickets,
        );
        let signature = phone_identity.sign(&canonical);
        let mut signed_payload = canonical;
        signed_payload.extend_from_slice(&signature.to_bytes());
        if signed_payload.len() > MAX_BUNDLE_BYTES {
            return Err(BundleError::TooLarge(signed_payload.len()));
        }
        Ok(Self {
            version: BUNDLE_VERSION,
            bundle_id,
            sender_public_key,
            issued_secs,
            expires_secs,
            entries,
            tickets,
            signed_payload,
        })
    }

    /// The format version (2 here).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// The random bundle ID clients check against their replay log.
    pub fn bundle_id(&self) -> &BundleId {
        &self.bundle_id
    }

    /// The phone's public key that signed this bundle.
    pub fn sender_public_key(&self) -> &[u8; 32] {
        &self.sender_public_key
    }

    /// When the bundle was issued, Unix seconds.
    pub fn issued_secs(&self) -> u64 {
        self.issued_secs
    }

    /// When the bundle expires, Unix seconds; at most 300 s after issue.
    pub fn expires_secs(&self) -> u64 {
        self.expires_secs
    }

    /// The selected public cards, at most 256.
    pub fn entries(&self) -> &[WalletEntry] {
        &self.entries
    }

    /// The pairing ticket per entry, parallel to [`Self::entries`]; version 1
    /// bundles read as none.
    pub fn tickets(&self) -> &[Option<Vec<u8>>] {
        &self.tickets
    }

    /// The exact bytes to deliver (QR payload or file contents).
    pub fn signed_bytes(&self) -> &[u8] {
        &self.signed_payload
    }

    /// The QR text when the whole bundle fits in one QR (at most 1024
    /// bytes); `None` when it does not, and the bundle then travels only as a
    /// file or link.
    pub fn qr_text(&self) -> Option<String> {
        let body = Base64UrlUnpadded::encode_string(&self.signed_payload);
        let text = format!("{BUNDLE_QR_PREFIX}{body}");
        (text.len() <= MAX_QR_BYTES).then_some(text)
    }
}

/// The canonical byte encoding: big-endian, fixed field order.
///
/// ```text
/// u8          version (1 or 2)
/// [u8; 16]    bundle ID
/// [u8; 32]    sender (phone) public key
/// u64         issued, Unix seconds
/// u64         expires, Unix seconds (at most 300 s after issued)
/// u16         entry count (<= 256)
/// per entry:
///   [u8; 32]  device ID as compact base32 display characters
///   [u8; 32]  desktop public key
///   u16       display name byte length + UTF-8 bytes (<= 64 visible chars)
///   u8        platform (0 Linux, 1 Windows, 2 Android, 3 Unknown)
///   u8        hint count (<= 8)
///   per hint: u8 family (4 or 6), address bytes (4 or 16), u16 port
///   version 2 only:
///     u8      has ticket (0 or 1)
///     when 1: u16 ticket byte length + the signed ticket bytes
/// ```
///
/// The phone signs exactly these bytes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn canonical_bytes(
    version: u8,
    bundle_id: &BundleId,
    sender_public_key: &[u8; 32],
    issued_secs: u64,
    expires_secs: u64,
    entries: &[WalletEntry],
    tickets: &[Option<Vec<u8>>],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(version);
    out.extend_from_slice(bundle_id.as_bytes());
    out.extend_from_slice(sender_public_key);
    out.extend_from_slice(&issued_secs.to_be_bytes());
    out.extend_from_slice(&expires_secs.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    for (index, entry) in entries.iter().enumerate() {
        out.extend_from_slice(compact_device_id(entry.device_id()).as_bytes());
        out.extend_from_slice(entry.public_key());
        let name = entry.display_name().as_bytes();
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name);
        out.push(platform_byte(entry.platform()));
        out.push(entry.hints().len() as u8);
        for hint in entry.hints() {
            match hint.addr() {
                std::net::IpAddr::V4(v4) => {
                    out.push(4);
                    out.extend_from_slice(&v4.octets());
                }
                std::net::IpAddr::V6(v6) => {
                    out.push(6);
                    out.extend_from_slice(&v6.octets());
                }
            }
            out.extend_from_slice(&hint.port().to_be_bytes());
        }
        if version >= 2 {
            match &tickets[index] {
                None => out.push(0),
                Some(ticket) => {
                    out.push(1);
                    out.extend_from_slice(&(ticket.len() as u16).to_be_bytes());
                    out.extend_from_slice(ticket);
                }
            }
        }
    }
    out
}

fn compact_device_id(device_id: &DeviceId) -> String {
    device_id.to_string().replace('-', "")
}

fn platform_byte(platform: Platform) -> u8 {
    match platform {
        Platform::Linux => 0,
        Platform::Windows => 1,
        Platform::Android => 2,
        Platform::Unknown => 3,
    }
}

fn platform_from_byte(byte: u8) -> Option<Platform> {
    match byte {
        0 => Some(Platform::Linux),
        1 => Some(Platform::Windows),
        2 => Some(Platform::Android),
        3 => Some(Platform::Unknown),
        _ => None,
    }
}

/// Parse the exact delivered bytes with every limit re-checked: size first,
/// then version, structure, entry count, names, hints and the expiry window.
/// The signature itself is checked separately by [`crate::import`].
pub(crate) fn parse_bundle(raw: &[u8]) -> Result<WalletBundle, ImportError> {
    if raw.len() > MAX_BUNDLE_BYTES {
        return Err(ImportError::InputTooLong(raw.len()));
    }
    if raw.len() < SIGNATURE_LEN {
        return Err(ImportError::PayloadTooShort(raw.len()));
    }
    let split = raw.len() - SIGNATURE_LEN;
    let (canonical, _) = raw.split_at(split);

    let mut reader = Reader::new(canonical);
    let version = reader.u8()?;
    if version != 1 && version != BUNDLE_VERSION {
        return Err(ImportError::UnsupportedVersion(version));
    }
    let bundle_id = BundleId::from_bytes(reader.array::<BUNDLE_ID_LEN>()?);
    let sender_public_key = reader.array::<32>()?;
    VerifyingKey::from_bytes(&sender_public_key).map_err(|_| ImportError::InvalidPublicKey)?;
    let issued_secs = reader.u64()?;
    let expires_secs = reader.u64()?;
    if expires_secs < issued_secs {
        return Err(ImportError::ExpiryBeforeIssue);
    }
    let expires_in = expires_secs - issued_secs;
    if expires_in > MAX_EXPIRY_SECS {
        return Err(ImportError::ExpiryTooLong(expires_in));
    }
    let count = usize::from(reader.u16()?);
    if count > MAX_ENTRIES {
        return Err(ImportError::TooManyEntries(count));
    }
    let mut entries = Vec::with_capacity(count);
    let mut tickets = Vec::with_capacity(count);
    for _ in 0..count {
        entries.push(parse_entry(&mut reader)?);
        if version >= 2 {
            tickets.push(parse_ticket(&mut reader)?);
        }
    }
    if reader.remaining() > 0 {
        return Err(ImportError::TrailingBytes(reader.remaining()));
    }
    Ok(WalletBundle {
        version,
        bundle_id,
        sender_public_key,
        issued_secs,
        expires_secs,
        entries,
        tickets,
        signed_payload: raw.to_vec(),
    })
}

/// One entry's ticket in a version-2 bundle: a has-ticket byte and, when
/// present, the length-bounded signed ticket bytes (the ticket format itself
/// is checked by [`rhydesk_directory::Ticket::parse`] on the client).
fn parse_ticket(reader: &mut Reader<'_>) -> Result<Option<Vec<u8>>, ImportError> {
    match reader.u8()? {
        0 => Ok(None),
        1 => {
            let len = usize::from(reader.u16()?);
            Ok(Some(reader.take(len)?.to_vec()))
        }
        other => Err(ImportError::InvalidTicketFlag(other)),
    }
}

fn parse_entry(reader: &mut Reader<'_>) -> Result<WalletEntry, ImportError> {
    let id_bytes = reader.array::<32>()?;
    let id_text = std::str::from_utf8(&id_bytes).map_err(|_| ImportError::InvalidDeviceId)?;
    let device_id = id_text.parse().map_err(|_| ImportError::InvalidDeviceId)?;
    let public_key = reader.array::<32>()?;
    let name_len = usize::from(reader.u16()?);
    let display_name =
        String::from_utf8(reader.take(name_len)?.to_vec()).map_err(|_| ImportError::InvalidName)?;
    let name_graphemes = display_name.graphemes(true).count();
    if name_graphemes > MAX_NAME_GRAPHEMES {
        return Err(ImportError::NameTooLong(name_graphemes));
    }
    let platform_byte = reader.u8()?;
    let platform =
        platform_from_byte(platform_byte).ok_or(ImportError::InvalidPlatform(platform_byte))?;
    let hint_count = reader.u8()?;
    if usize::from(hint_count) > MAX_HINTS {
        return Err(ImportError::TooManyHints(usize::from(hint_count)));
    }
    let mut hints = Vec::with_capacity(usize::from(hint_count));
    for _ in 0..hint_count {
        let family = reader.u8()?;
        let addr = match family {
            4 => std::net::IpAddr::from(reader.array::<4>()?),
            6 => std::net::IpAddr::from(reader.array::<16>()?),
            _ => return Err(ImportError::InvalidEndpoint),
        };
        let port = reader.u16()?;
        hints.push(Hint::new(addr, port));
    }
    Ok(WalletEntry::new(
        device_id,
        public_key,
        &display_name,
        platform,
        hints,
    )?)
}

/// Verify the bundle signature against the sender public key inside the
/// canonical bytes.
pub(crate) fn verify_signature(bundle: &WalletBundle) -> Result<(), ImportError> {
    let payload = bundle.signed_bytes();
    let split = payload.len() - SIGNATURE_LEN;
    let (canonical, signature) = payload.split_at(split);
    let key = VerifyingKey::from_bytes(bundle.sender_public_key())
        .map_err(|_| ImportError::InvalidPublicKey)?;
    let signature =
        Signature::from_bytes(signature.try_into().expect("payload length checked above"));
    if Identity::verify(&key, canonical, &signature) {
        Ok(())
    } else {
        Err(ImportError::BadSignature)
    }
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

    fn u8(&mut self) -> Result<u8, ImportError> {
        let byte = *self.bytes.get(self.pos).ok_or(ImportError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, ImportError> {
        let slice = self.take(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn u64(&mut self) -> Result<u64, ImportError> {
        let slice = self.take(8)?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(slice);
        Ok(u64::from_be_bytes(buf))
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ImportError> {
        Ok(self.take(N)?.try_into().expect("slice of the right length"))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ImportError> {
        let end = self.pos.checked_add(len).ok_or(ImportError::Truncated)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(ImportError::Truncated)?;
        self.pos = end;
        Ok(slice)
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }
}
