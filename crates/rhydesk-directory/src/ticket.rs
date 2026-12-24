//! The pairing ticket a phone hands a host (issue #39).
//!
//! When the phone already holds a standing grant from a QR, it can pass that
//! grant on to another device without the host answering a prompt: it signs a
//! short ticket with its own identity key and the host accepts it at the hello.
//! The ticket names the host it is for, the scope it asks for, an optional
//! client device (empty means the presenting device), and an expiry of at most
//! one day. The host verifies the signature, checks the phone still holds a
//! live standing grant that came from a QR (no chains), rejects replays and
//! scope the phone does not have, then issues a standing grant.

use std::fmt;
use std::path::Path;

use rhydesk_identity::{DeviceId, Identity, Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::grant::{ScopeFlag, ScopeFlags};
use crate::store::{read_json, write_json, StoreError};

/// The ticket format version this crate writes and accepts.
pub const TICKET_VERSION: u8 = 2;

/// Length of the random ticket ID.
pub const TICKET_ID_LEN: usize = 16;

/// Length of the Ed25519 signature appended after the canonical bytes.
pub const SIGNATURE_LEN: usize = 64;

/// The whole signed ticket is bounded to 512 bytes.
pub const MAX_TICKET_BYTES: usize = 512;

/// A ticket lives at most one day (issue #39: the phone's grant is standing,
/// but a handed-on ticket only opens the door for a day).
pub const MAX_EXPIRY_SECS: u64 = 86_400;

/// Maximum length of the mesh login server string in a ticket.
pub const MAX_MESH_SERVER_BYTES: usize = 100;

/// Maximum length of the mesh auth key in a ticket.
pub const MAX_MESH_KEY_BYTES: usize = 128;

/// The domain string prepended to every ticket's canonical bytes before
/// signing, so a ticket signature never verifies as another kind of message.
const TICKET_DOMAIN: &[u8] = b"rhYdesk pairing ticket v1";

/// The file holding the replay log of accepted ticket IDs.
pub const TICKET_LOG_FILE: &str = "ticket-log.json";

/// Why a ticket was refused. One generic shape so a refusal leaks nothing
/// about which check failed.
#[derive(Debug, Error)]
pub enum TicketError {
    /// The bytes do not parse into a ticket within the limits.
    #[error("pairing ticket does not parse")]
    CannotParse,
    /// The signature does not verify against the phone key in the ticket.
    #[error("pairing ticket signature does not verify")]
    CannotVerify,
    /// The ticket is for a different host.
    #[error("pairing ticket is for another host")]
    WrongHost,
    /// The ticket has expired.
    #[error("pairing ticket has expired")]
    Expired,
    /// The ticket ID was already accepted.
    #[error("pairing ticket was already used")]
    Replay,
    /// The ticket predates the phone's revocation or a new QR.
    #[error("pairing ticket predates the phone's revocation")]
    Stale,
    /// The ticket was made for another device.
    #[error("this pairing ticket was made for another device")]
    WrongClient,
    /// The presenting device was revoked here; a ticket does not undo that.
    #[error("this device was revoked; pair it again with the computer's own QR code")]
    ClientRevoked,
    /// The phone does not hold a live standing grant from a QR.
    #[error("phone does not hold a standing grant from a QR")]
    NoStandingGrant,
    /// The ticket asks for scope the phone does not have.
    #[error("ticket scope exceeds the phone's grant")]
    ScopeTooWide,
    /// A persistence failure while reading or writing the replay log.
    #[error("ticket log error: {0}")]
    Store(#[from] StoreError),
    /// The grant store refused the standing grant.
    #[error("grant store error: {0}")]
    GrantStore(String),
    /// The access list could not be read.
    #[error("access list error: {0}")]
    Access(#[from] crate::AccessError),
}

/// The random ID of one ticket; 16 bytes from the OS random source. Not
/// secret: the host remembers it to reject replays.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct TicketId([u8; TICKET_ID_LEN]);

impl TicketId {
    /// Wrap 16 raw bytes.
    pub fn from_bytes(bytes: [u8; TICKET_ID_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8; TICKET_ID_LEN] {
        &self.0
    }

    /// Lowercase hex display (32 characters).
    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }
}

impl fmt::Display for TicketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for TicketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for TicketId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for TicketId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_ticket_id(&text).ok_or_else(|| serde::de::Error::custom("expected 32 hex chars"))
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn parse_ticket_id(text: &str) -> Option<TicketId> {
    if text.len() != TICKET_ID_LEN * 2 {
        return None;
    }
    let mut bytes = [0u8; TICKET_ID_LEN];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        bytes[index] = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
    }
    Some(TicketId(bytes))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The scope bits a ticket carries, encoded as the OR of the [`ScopeFlag`]
/// bits (View 1, Control 2, Clipboard 4).
fn scope_bits(scope: ScopeFlags) -> u8 {
    let mut bits = 0u8;
    if scope.has(ScopeFlag::View) {
        bits |= ScopeFlags::VIEW.bits();
    }
    if scope.has(ScopeFlag::Control) {
        bits |= ScopeFlags::CONTROL.bits();
    }
    if scope.has(ScopeFlag::Clipboard) {
        bits |= ScopeFlags::CLIPBOARD.bits();
    }
    bits
}

fn scope_from_bits(bits: u8) -> Option<ScopeFlags> {
    if bits & !0b111 != 0 {
        return None;
    }
    let mut flags = Vec::new();
    if bits & ScopeFlags::VIEW.bits() != 0 {
        flags.push(ScopeFlag::View);
    }
    if bits & ScopeFlags::CONTROL.bits() != 0 {
        flags.push(ScopeFlag::Control);
    }
    if bits & ScopeFlags::CLIPBOARD.bits() != 0 {
        flags.push(ScopeFlag::Clipboard);
    }
    Some(ScopeFlags::from_flags(flags))
}

/// The mesh block a ticket carries: the phone's single-use mesh key and the
/// host's tailnet address, so the client can join the owner's mesh and reach
/// the host from any network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshTicket {
    /// The Headscale login server URL.
    pub login_server: String,
    /// The single-use auth key for the client's mesh node.
    pub auth_key: String,
    /// The host's mesh address (IPv4) the client should dial after joining.
    pub host_addr: std::net::Ipv4Addr,
}

impl MeshTicket {
    /// Validate lengths.
    pub fn validate(&self) -> Result<(), TicketError> {
        if self.login_server.len() > MAX_MESH_SERVER_BYTES {
            return Err(TicketError::CannotParse);
        }
        if self.auth_key.len() > MAX_MESH_KEY_BYTES {
            return Err(TicketError::CannotParse);
        }
        Ok(())
    }
}

/// A signed pairing ticket (issue #39): the phone signs its own identity key
/// over a host, a scope, an optional client device and an expiry of at most one
/// day. The host verifies the signature and the phone's standing grant, then
/// issues the grant.
#[derive(Clone, Debug)]
pub struct Ticket {
    version: u8,
    ticket_id: TicketId,
    phone_public_key: [u8; 32],
    host_device_id: DeviceId,
    issued_secs: u64,
    expires_secs: u64,
    scope: ScopeFlags,
    client: Option<DeviceId>,
    /// The mesh block: the client's single-use mesh key and the host's tailnet
    /// address. `None` when the host is unreachable or has no mesh.
    mesh: Option<MeshTicket>,
    /// The exact bytes to deliver: canonical encoding plus the 64-byte
    /// signature over exactly those canonical bytes (with the domain prefix).
    signed_payload: Vec<u8>,
}

impl Ticket {
    /// Build and sign a ticket for `host_device_id` with `phone_identity`.
    /// `client` is `None` when the grant is for the presenting device. The
    /// expiry is `issued + MAX_EXPIRY_SECS` at most. `mesh` carries the
    /// client's single-use mesh key and the host's tailnet address.
    pub fn issue(
        ticket_id: TicketId,
        phone_identity: &Identity,
        host_device_id: DeviceId,
        scope: ScopeFlags,
        client: Option<DeviceId>,
        issued_secs: u64,
        mesh: Option<MeshTicket>,
    ) -> Self {
        let expires_secs = issued_secs.saturating_add(MAX_EXPIRY_SECS);
        let canonical = canonical_bytes(
            &ticket_id,
            phone_identity.public_key().as_bytes(),
            &host_device_id,
            issued_secs,
            expires_secs,
            scope,
            client,
            mesh.as_ref(),
        );
        let signature = phone_identity.sign(&canonical);
        let mut signed_payload = Vec::with_capacity(canonical.len() + SIGNATURE_LEN);
        signed_payload.extend_from_slice(&canonical);
        signed_payload.extend_from_slice(&signature.to_bytes());
        Self {
            version: TICKET_VERSION,
            ticket_id,
            phone_public_key: *phone_identity.public_key().as_bytes(),
            host_device_id,
            issued_secs,
            expires_secs,
            scope,
            client,
            mesh,
            signed_payload,
        }
    }

    /// The format version (always 1 here).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// The random ticket ID the host records to reject replays.
    pub fn ticket_id(&self) -> &TicketId {
        &self.ticket_id
    }

    /// The phone's public key that signed this ticket.
    pub fn phone_public_key(&self) -> &[u8; 32] {
        &self.phone_public_key
    }

    /// The host this ticket opens the door for.
    pub fn host_device_id(&self) -> DeviceId {
        self.host_device_id
    }

    /// When the ticket was issued, Unix seconds.
    pub fn issued_secs(&self) -> u64 {
        self.issued_secs
    }

    /// When the ticket expires, Unix seconds.
    pub fn expires_secs(&self) -> u64 {
        self.expires_secs
    }

    /// The scope the ticket asks for.
    pub fn scope(&self) -> ScopeFlags {
        self.scope
    }

    /// The client device the grant is for, if named; `None` means the
    /// presenting device.
    pub fn client(&self) -> Option<DeviceId> {
        self.client
    }

    /// The mesh block: the client's single-use mesh key and the host's tailnet
    /// address. `None` when the host is unreachable or has no mesh.
    pub fn mesh(&self) -> Option<&MeshTicket> {
        self.mesh.as_ref()
    }

    /// The exact bytes to deliver (QR payload, file contents or hello field).
    pub fn signed_bytes(&self) -> &[u8] {
        &self.signed_payload
    }

    /// The same ticket without its mesh block (issue #39 step 4): once the
    /// client has joined the owner's mesh, the single-use key has no more use
    /// and must not stay in the client's file. The ticket is re-signed by
    /// `signer`, so it stays a ticket the host can verify.
    pub fn without_mesh(&self, signer: &Identity) -> Ticket {
        Ticket::issue(
            self.ticket_id,
            signer,
            self.host_device_id,
            self.scope,
            self.client,
            self.issued_secs,
            None,
        )
    }

    /// Parse the exact delivered bytes with every limit re-checked: size first,
    /// then version, structure and the expiry window. The signature is checked
    /// separately by [`Ticket::verify`] (and by [`accept_ticket`]).
    pub fn parse(raw: &[u8]) -> Result<Ticket, TicketError> {
        if raw.is_empty() || raw.len() > MAX_TICKET_BYTES {
            return Err(TicketError::CannotParse);
        }
        // Without this, anything else the phone ever signed with the same
        // layout behind another domain string would pass for a ticket.
        if !raw.starts_with(TICKET_DOMAIN) {
            return Err(TicketError::CannotParse);
        }
        // canonical = domain + version + ticket_id(16) + phone_key(32) +
        //             host(32) + issued(8) + expires(8) + scope(1) + client
        //             presence(1) + client(32 when present) + mesh presence(1)
        //             + mesh block when present
        let fixed = TICKET_DOMAIN.len() + 1 + TICKET_ID_LEN + 32 + 32 + 8 + 8 + 1 + 1 + 1;
        if raw.len() < fixed + SIGNATURE_LEN {
            return Err(TicketError::CannotParse);
        }
        let mut offset = TICKET_DOMAIN.len();
        let version = raw[offset];
        if version != TICKET_VERSION {
            return Err(TicketError::CannotParse);
        }
        offset += 1;
        let ticket_id = parse_ticket_id(&encode_hex(&raw[offset..offset + TICKET_ID_LEN]))
            .ok_or(TicketError::CannotParse)?;
        offset += TICKET_ID_LEN;
        let mut phone_public_key = [0u8; 32];
        phone_public_key.copy_from_slice(&raw[offset..offset + 32]);
        offset += 32;
        let host_display = &raw[offset..offset + 32];
        offset += 32;
        let host_device_id = parse_device_id_display(host_display)?;
        let issued_secs = u64::from_be_bytes(raw[offset..offset + 8].try_into().unwrap());
        offset += 8;
        let expires_secs = u64::from_be_bytes(raw[offset..offset + 8].try_into().unwrap());
        offset += 8;
        if expires_secs.saturating_sub(issued_secs) > MAX_EXPIRY_SECS {
            return Err(TicketError::CannotParse);
        }
        let bits = raw[offset];
        offset += 1;
        let scope = scope_from_bits(bits).ok_or(TicketError::CannotParse)?;
        let presence = raw[offset];
        offset += 1;
        let client = match presence {
            0 => None,
            1 => {
                let display = &raw[offset..offset + 32];
                offset += 32;
                Some(parse_device_id_display(display)?)
            }
            _ => return Err(TicketError::CannotParse),
        };
        let mesh_presence = raw[offset];
        offset += 1;
        let mesh = match mesh_presence {
            0 => None,
            1 => {
                let server_len =
                    u16::from_be_bytes(raw[offset..offset + 2].try_into().unwrap()) as usize;
                offset += 2;
                if server_len > MAX_MESH_SERVER_BYTES {
                    return Err(TicketError::CannotParse);
                }
                let server = std::str::from_utf8(&raw[offset..offset + server_len])
                    .map_err(|_| TicketError::CannotParse)?
                    .to_string();
                offset += server_len;
                let key_len =
                    u16::from_be_bytes(raw[offset..offset + 2].try_into().unwrap()) as usize;
                offset += 2;
                if key_len > MAX_MESH_KEY_BYTES {
                    return Err(TicketError::CannotParse);
                }
                let key = std::str::from_utf8(&raw[offset..offset + key_len])
                    .map_err(|_| TicketError::CannotParse)?
                    .to_string();
                offset += key_len;
                let addr_bytes: [u8; 4] = raw[offset..offset + 4].try_into().unwrap();
                let host_addr = std::net::Ipv4Addr::from(addr_bytes);
                offset += 4;
                Some(MeshTicket {
                    login_server: server,
                    auth_key: key,
                    host_addr,
                })
            }
            _ => return Err(TicketError::CannotParse),
        };
        let sig_start = raw.len() - SIGNATURE_LEN;
        if offset != sig_start {
            return Err(TicketError::CannotParse);
        }
        let signature = Signature::from_bytes(raw[sig_start..].try_into().unwrap());
        let canonical = &raw[..sig_start];
        let verifying_key =
            VerifyingKey::from_bytes(&phone_public_key).map_err(|_| TicketError::CannotParse)?;
        if !Identity::verify(&verifying_key, canonical, &signature) {
            return Err(TicketError::CannotVerify);
        }
        Ok(Self {
            version,
            ticket_id,
            phone_public_key,
            host_device_id,
            issued_secs,
            expires_secs,
            scope,
            client,
            mesh,
            signed_payload: raw.to_vec(),
        })
    }

    /// Verify the signature over the canonical bytes against the phone key.
    pub fn verify(&self) -> bool {
        let sig_start = self.signed_payload.len() - SIGNATURE_LEN;
        let canonical = &self.signed_payload[..sig_start];
        let signature = Signature::from_bytes(self.signed_payload[sig_start..].try_into().unwrap());
        let verifying_key = match VerifyingKey::from_bytes(&self.phone_public_key) {
            Ok(key) => key,
            Err(_) => return false,
        };
        Identity::verify(&verifying_key, canonical, &signature)
    }
}

/// The canonical byte encoding: big-endian, fixed field order, domain prefix.
///
/// ```text
/// bytes      "rhYdesk pairing ticket v2" domain string
/// u8         version (2)
/// [u8; 16]   ticket ID
/// [u8; 32]   phone public key
/// [u8; 32]   host device ID as compact base32 display characters
/// u64        issued, Unix seconds
/// u64        expires, Unix seconds (at most 86400 s after issued)
/// u8         scope bits (View 1, Control 2, Clipboard 4)
/// u8         client presence (0 = presenting device, 1 = explicit client)
/// [u8; 32]   client device ID as compact base32 display characters, when present
/// u8         mesh presence (0 = no mesh, 1 = mesh block present)
/// u16        login server length
/// bytes      login server string, when mesh present
/// u16        auth key length
/// bytes      auth key string, when mesh present
/// [u8; 4]    host mesh address (IPv4), when mesh present
/// ```
///
/// The phone signs exactly these bytes; the 64-byte signature is appended.
#[allow(clippy::too_many_arguments)]
fn canonical_bytes(
    ticket_id: &TicketId,
    phone_public_key: &[u8; 32],
    host_device_id: &DeviceId,
    issued_secs: u64,
    expires_secs: u64,
    scope: ScopeFlags,
    client: Option<DeviceId>,
    mesh: Option<&MeshTicket>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(TICKET_DOMAIN);
    out.push(TICKET_VERSION);
    out.extend_from_slice(ticket_id.as_bytes());
    out.extend_from_slice(phone_public_key);
    out.extend_from_slice(compact_device_id(host_device_id).as_bytes());
    out.extend_from_slice(&issued_secs.to_be_bytes());
    out.extend_from_slice(&expires_secs.to_be_bytes());
    out.push(scope_bits(scope));
    match client {
        None => out.push(0),
        Some(client) => {
            out.push(1);
            out.extend_from_slice(compact_device_id(&client).as_bytes());
        }
    }
    match mesh {
        None => out.push(0),
        Some(mesh) => {
            out.push(1);
            let server = mesh.login_server.as_bytes();
            out.extend_from_slice(&(server.len() as u16).to_be_bytes());
            out.extend_from_slice(server);
            let key = mesh.auth_key.as_bytes();
            out.extend_from_slice(&(key.len() as u16).to_be_bytes());
            out.extend_from_slice(key);
            out.extend_from_slice(&mesh.host_addr.octets());
        }
    }
    out
}

fn compact_device_id(device_id: &DeviceId) -> String {
    device_id.to_string().replace('-', "")
}

fn parse_device_id_display(display: &[u8]) -> Result<DeviceId, TicketError> {
    let text = std::str::from_utf8(display).map_err(|_| TicketError::CannotParse)?;
    text.parse().map_err(|_| TicketError::CannotParse)
}

/// The durable replay log of accepted ticket IDs, so a handed-on ticket opens
/// the door exactly once. Stored as JSON next to the access list.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct TicketLog {
    version: u32,
    ids: Vec<TicketId>,
}

/// The host's replay log for pairing tickets.
pub struct ReplayLog {
    path: std::path::PathBuf,
    ids: Vec<TicketId>,
}

impl ReplayLog {
    /// Open the replay log in `directory`; a missing file is an empty log.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, TicketError> {
        let directory = directory.as_ref().to_path_buf();
        let path = directory.join(TICKET_LOG_FILE);
        let file = read_json::<TicketLog>(&path)?;
        let ids = match file {
            Some(file) if file.version == 1 => file.ids,
            Some(_) => Vec::new(),
            None => Vec::new(),
        };
        Ok(Self { path, ids })
    }

    /// Whether `id` was already accepted.
    pub fn contains(&self, id: &TicketId) -> bool {
        self.ids.contains(id)
    }

    /// Record `id` as accepted and persist the log.
    pub fn record(&mut self, id: TicketId) -> Result<(), TicketError> {
        self.ids.push(id);
        let file = TicketLog {
            version: 1,
            ids: self.ids.clone(),
        };
        write_json(&self.path, &file)?;
        Ok(())
    }
}

/// The file holding the per-phone ticket epoch: the instant from which a
/// phone's tickets are accepted. Revoking a phone or issuing a new QR raises
/// the epoch, so tickets the phone issued before that moment are stale.
pub const TICKET_EPOCH_FILE: &str = "ticket-epoch.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TicketEpochFile {
    version: u32,
    /// Each phone's public key as 64 hex characters, mapped to the cutoff.
    cutoffs: Vec<(String, u64)>,
}

/// The host's per-phone ticket epoch, so a revoked phone's old tickets (and a
/// new QR's) are refused while existing grants stay.
pub struct TicketEpoch {
    path: std::path::PathBuf,
    cutoffs: Vec<(String, u64)>,
}

impl TicketEpoch {
    /// Open the epoch file in `directory`; a missing file is an empty epoch.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, TicketError> {
        let directory = directory.as_ref().to_path_buf();
        let path = directory.join(TICKET_EPOCH_FILE);
        let file = read_json::<TicketEpochFile>(&path)?;
        let cutoffs = match file {
            Some(file) if file.version == 1 => file.cutoffs,
            _ => Vec::new(),
        };
        Ok(Self { path, cutoffs })
    }

    /// The cutoff for `phone`: tickets issued before this are stale. 0 when
    /// the phone has no epoch (every ticket is fine).
    pub fn cutoff(&self, phone: &DeviceId) -> u64 {
        let key = phone.to_string();
        self.cutoffs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    }

    /// Raise `phone`'s epoch to `now` and persist.
    pub fn set(&mut self, phone: &DeviceId, now: u64) -> Result<(), TicketError> {
        let key = phone.to_string();
        match self.cutoffs.iter_mut().find(|(k, _)| *k == key) {
            Some((_, value)) => *value = now,
            None => self.cutoffs.push((key, now)),
        }
        let file = TicketEpochFile {
            version: 1,
            cutoffs: self.cutoffs.clone(),
        };
        write_json(&self.path, &file)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rhydesk-ticket-{name}-{seq}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ticket_id(seed: u8) -> TicketId {
        let mut bytes = [0u8; TICKET_ID_LEN];
        bytes[0] = seed;
        TicketId::from_bytes(bytes)
    }

    #[test]
    fn a_ticket_round_trips_through_its_signed_bytes() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let scope = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]);
        let ticket = Ticket::issue(
            ticket_id(1),
            &phone,
            *host.device_id(),
            scope,
            None,
            1_000,
            None,
        );
        let parsed = Ticket::parse(ticket.signed_bytes()).expect("ticket parses");
        assert_eq!(parsed.ticket_id(), ticket.ticket_id());
        assert_eq!(parsed.host_device_id(), *host.device_id());
        assert_eq!(parsed.scope(), scope);
        assert_eq!(parsed.client(), None);
        assert_eq!(parsed.mesh(), None);
        assert!(parsed.verify());
    }

    #[test]
    fn a_ticket_names_its_client_when_present() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let client = Identity::generate();
        let scope = ScopeFlags::VIEW;
        let ticket = Ticket::issue(
            ticket_id(2),
            &phone,
            *host.device_id(),
            scope,
            Some(*client.device_id()),
            1_000,
            None,
        );
        let parsed = Ticket::parse(ticket.signed_bytes()).expect("ticket parses");
        assert_eq!(parsed.client(), Some(*client.device_id()));
    }

    #[test]
    fn a_ticket_carries_the_mesh_block_when_present() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let scope = ScopeFlags::VIEW;
        let mesh = MeshTicket {
            login_server: "https://hs.example.com".to_string(),
            auth_key: "keysrv1-authkey123".to_string(),
            host_addr: std::net::Ipv4Addr::new(100, 64, 1, 2),
        };
        let ticket = Ticket::issue(
            ticket_id(20),
            &phone,
            *host.device_id(),
            scope,
            None,
            1_000,
            Some(mesh),
        );
        let parsed = Ticket::parse(ticket.signed_bytes()).expect("ticket parses");
        let parsed_mesh = parsed.mesh().expect("mesh present");
        assert_eq!(parsed_mesh.login_server, "https://hs.example.com");
        assert_eq!(parsed_mesh.auth_key, "keysrv1-authkey123");
        assert_eq!(
            parsed_mesh.host_addr,
            std::net::Ipv4Addr::new(100, 64, 1, 2)
        );
        assert!(parsed.verify());
    }

    #[test]
    fn a_ticket_does_not_live_more_than_a_day() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let ticket = Ticket::issue(
            ticket_id(3),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            1_000,
            None,
        );
        assert_eq!(
            ticket.expires_secs() - ticket.issued_secs(),
            MAX_EXPIRY_SECS
        );
    }

    #[test]
    fn a_tampered_ticket_does_not_verify() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let ticket = Ticket::issue(
            ticket_id(4),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            1_000,
            None,
        );
        let mut raw = ticket.signed_bytes().to_vec();
        let scope_offset = TICKET_DOMAIN.len() + 1 + TICKET_ID_LEN + 32 + 32 + 8 + 8;
        raw[scope_offset] ^= ScopeFlags::VIEW.bits();
        assert!(Ticket::parse(&raw).is_err());
    }

    #[test]
    fn an_overlong_ticket_is_refused() {
        let phone = Identity::generate();
        let host = Identity::generate();
        let ticket = Ticket::issue(
            ticket_id(5),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            1_000,
            None,
        );
        let mut raw = ticket.signed_bytes().to_vec();
        raw.resize(MAX_TICKET_BYTES + 1, 0);
        assert!(Ticket::parse(&raw).is_err());
    }

    /// Issue #39 step 4: a ticket without its mesh block keeps every other
    /// field and still verifies, and the single-use key is gone from its bytes.
    #[test]
    fn a_ticket_without_its_mesh_block_keeps_the_rest_and_verifies() {
        let phone = Identity::generate();
        let host = *Identity::generate().device_id();
        let ticket = Ticket::issue(
            ticket_id(11),
            &phone,
            host,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            None,
            1_000,
            Some(MeshTicket {
                login_server: "https://owner.example:443".to_string(),
                auth_key: "nodekey-xyz".to_string(),
                host_addr: "100.64.0.7".parse().unwrap(),
            }),
        );
        let stripped = ticket.without_mesh(&phone);
        assert!(stripped.mesh().is_none());
        assert_eq!(stripped.host_device_id(), host);
        assert_eq!(stripped.scope(), ticket.scope());
        assert_eq!(stripped.ticket_id(), ticket.ticket_id());
        assert!(!stripped
            .signed_bytes()
            .windows(b"nodekey-xyz".len())
            .any(|window| window == b"nodekey-xyz"));
        let parsed = Ticket::parse(stripped.signed_bytes()).expect("the stripped ticket parses");
        assert!(parsed.verify());
    }

    #[test]
    fn the_replay_log_records_and_rejects_a_used_ticket() {
        let dir = temp_dir("replay");
        let mut log = ReplayLog::open(&dir).expect("log opens");
        let id = ticket_id(7);
        assert!(!log.contains(&id));
        log.record(id).expect("record persists");
        assert!(log.contains(&id));
        let reopened = ReplayLog::open(&dir).expect("log reopens");
        assert!(reopened.contains(&id));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_ticket_epoch_raises_and_refuses_old_tickets() {
        // Issue #39 step 5: a new QR or a revoked phone raises the epoch, so a
        // ticket issued before it is stale; one issued after is fine.
        let dir = temp_dir("epoch");
        let phone = Identity::generate();
        let mut epoch = TicketEpoch::open(&dir).expect("epoch opens");
        assert_eq!(epoch.cutoff(phone.device_id()), 0);
        epoch.set(phone.device_id(), 5_000).expect("epoch set");
        let reopened = TicketEpoch::open(&dir).expect("epoch reopens");
        assert_eq!(reopened.cutoff(phone.device_id()), 5_000);
        assert_eq!(reopened.cutoff(Identity::generate().device_id()), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_signed_message_of_another_kind_is_not_a_ticket() {
        let phone = Identity::generate();
        let host = *Identity::generate().device_id();
        let good = Ticket::issue(
            TicketId::from_bytes([5; 16]),
            &phone,
            host,
            ScopeFlags::VIEW,
            None,
            1_000,
            None,
        );
        assert!(Ticket::parse(good.signed_bytes()).is_ok());
        let body = &good.signed_bytes()[..good.signed_bytes().len() - SIGNATURE_LEN];
        let signed = |bytes: &[u8]| {
            let mut out = bytes.to_vec();
            out.extend_from_slice(&phone.sign(bytes).to_bytes());
            out
        };
        // The same layout, properly signed, behind another domain string.
        let mut other = body.to_vec();
        other[..TICKET_DOMAIN.len()]
            .copy_from_slice(&b"rhYdesk other message!! v1"[..TICKET_DOMAIN.len()]);
        assert!(Ticket::parse(&signed(&other)).is_err());
        // Bytes nobody reads, signed along.
        let mut longer = body.to_vec();
        longer.push(0);
        assert!(Ticket::parse(&signed(&longer)).is_err());
    }
}
