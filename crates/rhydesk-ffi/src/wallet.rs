//! The Android wallet bridge (task rd16, design section 08): the app is a
//! wallet of remote desktops. It adds a desktop from its Show QR, a transfer
//! QR or an invitation file, sends one, a few selected, or all of them to any
//! rhYdesk client, and links the phone once to a computer so it can deliver
//! bundles over an authenticated link.
//!
//! Nothing here reimplements the wallet, the bundle, the import or the
//! pairing protocol: every call is a thin wrapper over [`rhydesk_wallet`],
//! the reviewed [`rhydesk_transport`] session and the `rhydesk-cli`
//! preface/pairing wire types. The wallet holds public cards only - no
//! invitation secret, password or grant - so a lost phone opens nothing.
//!
//! The link (design section 08, "the phone may deliver invitations only"):
//! the computer issues a single-use [`Permissions::NONE`] invitation,
//! listens, shows a temporary code and QR, and waits for local approval. The
//! phone scans the QR, proves possession of the secret inside the Noise
//! session and waits for the computer's decision. Only after approval the
//! computer consumes the invitation and saves the phone's public card; the
//! phone then delivers bundles over pinned sessions, and the computer imports
//! each one as Pending - never approved. Both devices show the same
//! verification phrase.

use std::collections::HashMap;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// The bridge's generated code reaches these through `crate::wallet::*`, so the
// types an exported function carries must be public here (task rd58b).
pub use rhydesk_identity::Identity;
pub use rhydesk_invite::{Invitation, InvitationBook};
pub use rhydesk_transport::StaticKeys;
pub use std::net::TcpListener;
pub use std::path::{Path, PathBuf};

use flutter_rust_bridge::frb;
use rand_core::{OsRng, RngCore};
use rhydesk_cli::messages::{SessionMessage, SessionOutcome};
use rhydesk_cli::preface::{
    parse_client_preface, read_preface, write_preface, ClientPreface, HostError, HostPreface,
    PREFACE_VERSION,
};
#[cfg(test)]
use rhydesk_cli::CONNECT_TIMEOUT_SECS;
use rhydesk_cli::{connect_bounded, interface_addresses, RouteResolver};
use rhydesk_core::protocol::{
    MeshReply, SessionRequest, KIND_ENDPOINTS, KIND_MESH_REPLY, KIND_OBSERVED, KIND_REQUEST,
};
use rhydesk_directory::{
    validate_name, Clock, Computers, MeshTicket, PeerRecord, Platform, ScopeFlag, ScopeFlags,
    SystemClock, Ticket, TicketId, TICKET_ID_LEN,
};
use rhydesk_identity::{DeviceId, Vault, VaultError, VerifyingKey};
use rhydesk_invite::{
    decode_qr, encode_qr, open_envelope_qr, open_proof, parse_signed, parse_words, seal_proof,
    EndpointHint, IssueSpec, Mode, MonotonicClock, Permissions, RedeemError, ENVELOPE_QR_PREFIX,
    MAX_ENVELOPE_QR_TEXT, MAX_EXPIRY_SECS,
};
use rhydesk_transport::{
    accept, connect, Link, Session, SessionConfig, TransportError, MAX_PAYLOAD_BYTES,
};
use rhydesk_wallet::{
    import as import_bundle, import_qr_text, ImportSummary, Selection, Wallet, WalletBundle,
    WalletEntry, MAX_BUNDLE_BYTES,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::api::FfiError;
use crate::machine;

/// The link window: how long the computer waits for the phone's claim, in
/// seconds. It matches the invitation expiry exactly.
pub const LINK_WINDOW_SECS: u64 = MAX_EXPIRY_SECS as u64;

/// The link is not running.
pub const LINK_PHASE_IDLE: &str = "idle";
/// The computer listens and shows its code; the phone has not claimed yet.
pub const LINK_PHASE_WAITING: &str = "waiting";
/// A claimant is in the session; both devices show the verification phrase
/// and the computer waits for the local answer.
pub const LINK_PHASE_PHRASE: &str = "phrase";
/// The computer approved; the phone is linked and may deliver bundles.
pub const LINK_PHASE_LINKED: &str = "linked";
/// The link failed; `error` says why.
pub const LINK_PHASE_FAILED: &str = "failed";

/// Deliver the bundle as a QR on this device's screen.
pub const TARGET_QR: &str = "qr";
/// Deliver the bundle as a file at `target_path`.
pub const TARGET_FILE: &str = "file";
/// Deliver the bundle over the link to a linked computer.
pub const TARGET_COMPUTER: &str = "computer";

/// The persisted linked-computer cards, beside the wallet and vault.
const LINKS_FILE: &str = "links.json";
/// The format version of the link card file.
const LINKS_FORMAT_VERSION: u32 = 1;

/// One desktop in the wallet: its public card only (design section 08).
#[derive(Clone, Debug)]
pub struct WalletRow {
    /// The pinned device ID.
    pub device_id: String,
    /// The short fingerprint shown beside duplicate names.
    pub fingerprint: String,
    /// The display name the desktop advertises.
    pub display_name: String,
    /// The verified platform word.
    pub platform: String,
    /// Endpoint hints as "ip:port" strings.
    pub hints: Vec<String>,
    /// Whether the phone claimed this host's invitation (issue #39 step 1):
    /// a paired entry carries a ticket on send and connects without the
    /// host asking.
    pub paired: bool,
    /// Where the entry's background claim stands (issue #39 step 2): what the
    /// row shows while the host is being reached.
    pub claim: WalletClaim,
}

/// What was added to the wallet.
#[derive(Clone, Debug)]
pub struct WalletAdded {
    /// The pinned device ID.
    pub device_id: String,
    /// The short fingerprint.
    pub fingerprint: String,
    /// The display name the desktop advertises.
    pub display_name: String,
    /// Whether the claim against the host succeeded at add time (issue #39
    /// step 1): `false` means the host was unreachable and the entry waits
    /// unpaired, so a send carries no ticket for it. Issue #39 step 2: the
    /// add never waits, so this is `false` and [`WalletRow::claim`] says where
    /// the background claim stands.
    pub paired: bool,
}

/// Where an entry's background claim stands (issue #39 step 2): the add
/// returns at once and the row polls this, so scanning a code never freezes
/// the window.
#[derive(Clone, Debug)]
pub struct WalletClaim {
    /// One of the `CLAIM_STATE_*` words.
    pub state: String,
    /// The unix second the invitation stops being good - when the row turns to
    /// "Scan the code again" - and `0` once the entry is paired.
    pub deadline_secs: u64,
}

impl Default for WalletClaim {
    fn default() -> Self {
        Self {
            state: CLAIM_STATE_PAIRING.to_string(),
            deadline_secs: 0,
        }
    }
}

/// The claim is running; the row says "Pairing...".
pub const CLAIM_STATE_PAIRING: &str = "pairing";
/// The host answered: the entry carries a ticket and the row is Ready.
pub const CLAIM_STATE_READY: &str = "ready";
/// The host did not answer. The claim tries again every
/// [`CLAIM_RETRY_SECS`] while the invitation is good.
pub const CLAIM_STATE_RETRYING: &str = "retrying";
/// The invitation's window ended; the row says "Scan the code again".
pub const CLAIM_STATE_EXPIRED: &str = "expired";

/// What one send produced (design section 08).
#[derive(Clone, Debug)]
pub struct SendInfo {
    /// The random bundle ID (hex); clients remember it to reject replays.
    pub bundle_id: String,
    /// How many desktops the bundle carries.
    pub entry_count: u64,
    /// The bundle's QR text, when it fits in one QR.
    pub qr_text: Option<String>,
    /// Seconds until the bundle expires (at most 300).
    pub expires_in_secs: u64,
    /// Where it was delivered: "qr", "file" or "computer".
    pub delivered_to: String,
    /// Whether the signed tickets carry no mesh block, so a client that
    /// imports them works on the same network only (issue #39 step 1): the
    /// host was unreachable when the ticket was signed, or the delivery
    /// carries no known client to ask. The phone says so.
    pub same_network_only: bool,
}

/// What an import did on the receiving computer.
#[derive(Clone, Debug, Default)]
pub struct ImportInfo {
    /// Desktops added as Pending - never approved.
    pub added: u64,
    /// Desktops already in the client's list.
    pub already_present: u64,
    /// Desktops the bundle carried a ticket for, so they connect without the
    /// host asking (issue #39 step 2).
    pub ready: u64,
    /// Known device IDs whose key changed, reported without overwriting.
    pub identity_changed: Vec<String>,
}

/// What the app asks [`wallet_send`] to do.
#[derive(Clone, Debug)]
pub struct WalletSendRequest {
    /// The desktops to send; `None` sends all of them.
    pub device_ids: Option<Vec<String>>,
    /// One of the `TARGET_*` words.
    pub target_kind: String,
    /// The linked computer's device ID, when the target is a computer.
    pub target_device_id: Option<String>,
    /// The file path, when the target is a file.
    pub target_path: Option<String>,
}

/// The state of the one-time phone link (design section 08).
#[derive(Clone, Debug)]
pub struct LinkState {
    /// One of the `LINK_PHASE_*` words.
    pub phase: String,
    /// The temporary code both devices show (computer side).
    pub code: Option<String>,
    /// The QR text the phone scans (computer side).
    pub qr_text: Option<String>,
    /// The computer's device ID.
    pub host_device_id: Option<String>,
    /// The computer's display name the phone sees.
    pub host_name: Option<String>,
    /// The verification phrase both devices show.
    pub phrase: Option<String>,
    /// The phone's name the computer sees, once claimed (computer side).
    pub peer_name: Option<String>,
    /// The last failure, when the flow failed.
    pub error: Option<String>,
    /// The addresses the join dialled, in the order it tried them, when every
    /// candidate failed (task rd57). Empty unless the whole list was tried,
    /// so the phone can name the routes it reached for without parsing the
    /// error text.
    pub tried_addresses: Vec<String>,
    /// The last delivery's result (computer side), once linked.
    pub last_delivery: Option<ImportInfo>,
    /// One pending Quick invitation. Never persisted or dialled on receipt.
    pub pending_invitation: Option<String>,
    pub pending_host: Option<String>,
}

impl Default for LinkState {
    fn default() -> Self {
        Self {
            phase: LINK_PHASE_IDLE.to_string(),
            code: None,
            qr_text: None,
            host_device_id: None,
            host_name: None,
            phrase: None,
            peer_name: None,
            error: None,
            tried_addresses: Vec::new(),
            last_delivery: None,
            pending_invitation: None,
            pending_host: None,
        }
    }
}

/// A linked computer's public card, as the phone stores it. Public values
/// only: the device ID, both public keys, the name and the dialed address.
#[derive(Clone, Serialize, Deserialize)]
struct LinkCard {
    device_id: String,
    public_key: String,
    static_key: String,
    name: String,
    addr: String,
}

/// The persisted link card file.
#[derive(Serialize, Deserialize)]
struct LinksFile {
    version: u32,
    links: Vec<LinkCard>,
}

/// The computer's decision on the phone's claim.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkAnswer {
    Approved,
    Denied,
}

/// What the computer's wait for an answer resolved to.
enum WaitResult {
    Answered(LinkAnswer),
    Cancelled,
    Expired,
}

/// The slot the UI answers into; the claim thread waits on it.
struct ApprovalSlot {
    answer: Mutex<Option<LinkAnswer>>,
    cv: Condvar,
}

/// What one claim of the link invitation resolved to.
enum ClaimResult {
    /// Approved: the phone's identity key and its proved static key.
    Linked(VerifyingKey, [u8; 32]),
    /// Refused or failed; the window stays open for another claim.
    Retry,
    /// Cancelled or expired; the window closes with this reason.
    Stop(String),
}

/// What one join candidate resolved to.
enum JoinResult {
    /// Approved and saved: the computer's card.
    Linked(LinkCard),
    /// The computer answered with a decision; the join stops.
    Decided(String),
    /// This candidate could not be reached or answered; try the next.
    Failed(String),
}

/// The computer's answer to one delivered bundle.
#[derive(Serialize, Deserialize)]
struct DeliveryOutcome {
    r#type: String,
    added: usize,
    already_present: usize,
    ready: usize,
    identity_changed: Vec<String>,
    detail: Option<String>,
}

/// A spawned link host: its state, the answer slot, the cancel flag and the
/// thread handle.
struct LinkRun {
    state: Arc<Mutex<LinkState>>,
    approval: Arc<ApprovalSlot>,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// A spawned link join: its state, the cancel flag and the thread handle.
struct JoinRun {
    state: Arc<Mutex<LinkState>>,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// A spawned wallet claim: its state, the cancel flag and the thread handle
/// (issue #39 step 2).
struct ClaimRun {
    state: Arc<Mutex<WalletClaim>>,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// One entry's claim, by device ID, so a row can be added twice and the newer
/// claim replaces the older one.
static CLAIM_RUNS: LazyLock<Mutex<HashMap<String, ClaimRun>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static LINK_RUN: Mutex<Option<LinkRun>> = Mutex::new(None);
static JOIN_RUN: Mutex<Option<JoinRun>> = Mutex::new(None);

/// Serializes the link tests: they share the two run slots above.
#[cfg(any(test, feature = "integration"))]
pub static RUN_LOCK: Mutex<()> = Mutex::new(());

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Lowercase hex display (the wallet crate keeps its own private hex).
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Parse lowercase or uppercase hex; `None` for an odd length or a bad digit.
fn hex_decode(text: &str) -> Option<Vec<u8>> {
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

/// Decode hex into a fixed-size array, or fail with a UI message.
fn hex_to_array<const N: usize>(text: &str) -> Result<[u8; N], FfiError> {
    let bytes = hex_decode(text).ok_or_else(|| FfiError::new("the stored value is not hex"))?;
    bytes
        .try_into()
        .map_err(|_| FfiError::new("the stored value has the wrong length"))
}

/// Load this device's identity and its Noise static secret from the vault.
fn load_vault_identity(dir: &Path) -> Result<(Identity, [u8; 32]), FfiError> {
    match Vault::new(dir).load() {
        Ok(pair) => Ok(pair),
        Err(VaultError::Missing) => {
            Err(FfiError::new("complete first run before using the wallet"))
        }
        Err(error) => Err(FfiError::new(error)),
    }
}

/// The display name stored at first run, for the pair message and the link.
fn machine_name(dir: &Path) -> String {
    machine::load_config(dir)
        .ok()
        .flatten()
        .map(|config| config.display_name)
        .unwrap_or_else(|| "this device".to_string())
}

/// One wallet entry as a UI row: the public card only.
fn wallet_row(entry: &WalletEntry) -> WalletRow {
    WalletRow {
        device_id: entry.device_id().to_string(),
        fingerprint: entry.device_id().short_fingerprint(),
        display_name: entry.display_name().to_string(),
        platform: entry.platform().to_string(),
        hints: entry
            .hints()
            .iter()
            .map(|hint| format!("{}:{}", hint.addr(), hint.port()))
            .collect(),
        paired: entry.is_paired(),
        claim: claim_of(entry),
    }
}

/// What a decoded invitation added to the wallet.
fn wallet_added_from(invitation: &Invitation, paired: bool) -> WalletAdded {
    let device_id = DeviceId::from_public_key(invitation.host_public_key().as_bytes());
    WalletAdded {
        device_id: device_id.to_string(),
        fingerprint: device_id.short_fingerprint(),
        display_name: invitation.display_name().to_string(),
        paired,
    }
}

/// Parse a device ID text into the pinned ID.
fn parse_device_id(text: &str) -> Result<DeviceId, FfiError> {
    text.parse().map_err(FfiError::new)
}

/// The import summary as the UI info.
fn import_info(summary: &ImportSummary) -> ImportInfo {
    ImportInfo {
        added: summary.added() as u64,
        already_present: summary.already_present() as u64,
        ready: summary.ready() as u64,
        identity_changed: summary
            .identity_changed()
            .iter()
            .map(ToString::to_string)
            .collect(),
    }
}

/// The request's selection: `None` sends all, one ID sends one, several send
/// the selection.
fn selection_from(request: &WalletSendRequest) -> Result<Selection, FfiError> {
    match &request.device_ids {
        None => Ok(Selection::All),
        Some(ids) if ids.is_empty() => Err(FfiError::new("select at least one desktop")),
        Some(ids) => {
            let device_ids = ids
                .iter()
                .map(|text| parse_device_id(text))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(match device_ids.len() {
                1 => Selection::One(device_ids[0]),
                _ => Selection::Some(device_ids),
            })
        }
    }
}

/// Resolve the invitation from a QR text and optional words: a Quick QR
/// carries the signed invitation, a protected envelope carries the encrypted
/// form the words unlock (design section 03). The size limit is checked
/// before any decoding.
fn resolve_invitation(qr_text: &str, words: Option<&str>) -> Result<Invitation, FfiError> {
    if qr_text.len() > MAX_ENVELOPE_QR_TEXT {
        return Err(FfiError::new("the QR text is over the size limit"));
    }
    if qr_text.starts_with(ENVELOPE_QR_PREFIX) {
        let words_text =
            words.ok_or_else(|| FfiError::new("a protected invitation needs the twelve words"))?;
        let invitation_words = parse_words(words_text).map_err(FfiError::new)?;
        let signed = open_envelope_qr(qr_text, &invitation_words).map_err(FfiError::new)?;
        parse_signed(&signed).map_err(FfiError::new)
    } else {
        if words.is_some() {
            return Err(FfiError::new("the words belong to a protected invitation"));
        }
        decode_qr(qr_text).map_err(FfiError::new)
    }
}

/// Read a file bounded by `limit`, one byte at a time; an overlong file is
/// refused before any parsing (AGENTS.md).
fn read_bounded_file(path: &Path, limit: usize) -> Result<Vec<u8>, FfiError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| FfiError::new(format!("cannot open {}", path.display())))?;
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match file.read(&mut byte) {
            Ok(0) => return Ok(out),
            Ok(_) => {
                if out.len() >= limit {
                    return Err(FfiError::new(format!(
                        "the file is over the {limit}-byte limit"
                    )));
                }
                out.push(byte[0]);
            }
            Err(error) => {
                return Err(FfiError::new(format!(
                    "cannot read {}: {error}",
                    path.display()
                )));
            }
        }
    }
}

/// Whether a bundle fits in one link message: the transport frames at
/// [`MAX_PAYLOAD_BYTES`] and the link's receive reads a single frame, so a
/// bigger bundle cannot travel over the link.
fn link_payload_fits(len: usize) -> bool {
    len <= MAX_PAYLOAD_BYTES
}

/// Make a file owner-only (0600), like the wallet and vault stores.
fn set_owner_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Save the linked-computer cards atomically, owner-only.
fn save_links(dir: &Path, links: &[LinkCard]) -> Result<(), FfiError> {
    let file = LinksFile {
        version: LINKS_FORMAT_VERSION,
        links: links.to_vec(),
    };
    let path = dir.join(LINKS_FILE);
    let temp = dir.join(format!("{LINKS_FILE}.tmp"));
    let json = serde_json::to_vec(&file).map_err(FfiError::new)?;
    std::fs::write(&temp, json)
        .map_err(|error| FfiError::new(format!("cannot write the link card: {error}")))?;
    set_owner_only(&temp);
    std::fs::rename(&temp, &path)
        .map_err(|error| FfiError::new(format!("cannot save the link card: {error}")))?;
    Ok(())
}

/// Load the linked-computer cards. A missing or corrupt card file reads as
/// "no links yet": a corrupt card is not a route (design section 04).
fn load_links(dir: &Path) -> Result<Vec<LinkCard>, FfiError> {
    match std::fs::read(dir.join(LINKS_FILE)) {
        Ok(raw) => match serde_json::from_slice::<LinksFile>(&raw) {
            Ok(file) if file.version == LINKS_FORMAT_VERSION => Ok(file.links),
            Ok(_) | Err(_) => Ok(Vec::new()),
        },
        Err(_) => Ok(Vec::new()),
    }
}

/// Save one linked-computer card, replacing any card for the same device.
fn save_link_card(dir: &Path, card: LinkCard) -> Result<(), FfiError> {
    let mut links = load_links(dir)?;
    links.retain(|existing| existing.device_id != card.device_id);
    links.push(card);
    save_links(dir, &links)
}

/// Record the linked computer in the directory so the ordinary connect flow
/// can reach it (design 04: the directory is where routes live). The route is
/// the computer's address at the session service port, not the link's
/// temporary listener, which dies with the link. Task rd57: the QR can carry
/// more than one address (the LAN and the mesh); every one of them is kept -
/// `others` are the candidates that did not win the join race - so a later
/// connect retries all of them, the one that worked last first. A record
/// already held for the same device keeps its identity and gains the
/// refreshed routes; a record whose key differs means the device's identity
/// changed, which is never overwritten silently.
fn save_linked_computer(
    dir: &Path,
    card: &LinkCard,
    others: &[SocketAddr],
) -> Result<(), FfiError> {
    let device_id = parse_device_id(&card.device_id)?;
    let public_key = hex_to_array::<32>(&card.public_key)?;
    let static_key = hex_to_array::<32>(&card.static_key)?;
    let mut computers = Computers::open(dir).map_err(FfiError::new)?;
    let identity_conflict = computers
        .get(&device_id)
        .is_some_and(|existing| existing.public_key() != &public_key);
    if identity_conflict {
        return Err(FfiError::new(
            "this computer's identity changed; remove it here and link again",
        ));
    }
    if computers.get(&device_id).is_none() {
        let name = validate_name(&card.name).unwrap_or_else(|_| "Computer".to_string());
        computers
            .add(PeerRecord::new(
                device_id,
                public_key,
                static_key,
                &name,
                &name,
                Platform::Unknown,
            ))
            .map_err(FfiError::new)?;
    }
    computers
        .complete_pending_pairing(&device_id, public_key, static_key)
        .map_err(FfiError::new)?;
    // add_route inserts most recent first: the losing candidates go in first,
    // the dialed address last, so the route that worked comes first.
    for addr in others {
        let route = service_route(&addr.to_string());
        computers
            .add_route(&device_id, &route)
            .map_err(FfiError::new)?;
    }
    let route = service_route(&card.addr);
    computers
        .add_route(&device_id, &route)
        .map_err(FfiError::new)?;
    computers
        .note_authenticated(&device_id)
        .map_err(FfiError::new)?;
    Ok(())
}

/// The address a session dials: the linked computer's IP at the session
/// service port. A LAN link answered on a temporary listener port that is gone
/// once the link ends; the host daemon answers on [`DEFAULT_PORT`]. A loopback
/// link is the daemon itself, so the answering port is the service port.
fn service_route(addr: &str) -> String {
    match addr.parse::<SocketAddr>() {
        Ok(parsed) if parsed.ip().is_loopback() => parsed.to_string(),
        Ok(parsed) => SocketAddr::from((parsed.ip(), rhydesk_core::DEFAULT_PORT)).to_string(),
        Err(_) => addr.to_string(),
    }
}
/// The desktops in the wallet (design section 08).
#[frb(sync)]
pub fn wallet_list() -> Result<Vec<WalletRow>, FfiError> {
    wallet_list_in(&machine::data_dir()?)
}

/// List the wallet against an explicit directory (tests).
pub(crate) fn wallet_list_in(dir: &Path) -> Result<Vec<WalletRow>, FfiError> {
    let wallet = Wallet::open(dir).map_err(FfiError::new)?;
    Ok(wallet.list().iter().map(wallet_row).collect())
}

/// Where one entry's claim stands (issue #39 step 2): a paired entry is ready,
/// a running claim reports its own state, and a row with no run - after a
/// restart, say - reads as pairing until it is added again.
fn claim_of(entry: &WalletEntry) -> WalletClaim {
    if entry.is_paired() {
        return WalletClaim {
            state: CLAIM_STATE_READY.to_string(),
            deadline_secs: 0,
        };
    }
    let id = entry.device_id().to_string();
    if let Some(run) = CLAIM_RUNS.lock().unwrap().get(&id) {
        return run.state.lock().unwrap().clone();
    }
    WalletClaim::default()
}

/// Add a desktop from its Show QR, a transfer QR or a protected envelope.
#[frb(sync)]
pub fn wallet_add_qr(qr_text: &str, words: Option<String>) -> Result<WalletAdded, FfiError> {
    wallet_add_qr_in(&machine::data_dir()?, qr_text, words.as_deref())
}

/// Add from a QR against an explicit directory (tests).
pub(crate) fn wallet_add_qr_in(
    dir: &Path,
    qr_text: &str,
    words: Option<&str>,
) -> Result<WalletAdded, FfiError> {
    wallet_add_qr_in_with(dir, qr_text, words, ClaimEnv::live())
}

/// Add from a QR with an injected claim environment (tests, issue #39 step 2):
/// the clock, the wait between attempts and the dial come from the caller, so a
/// test drives the retry window without sleeping.
pub(crate) fn wallet_add_qr_in_with(
    dir: &Path,
    qr_text: &str,
    words: Option<&str>,
    env: ClaimEnv,
) -> Result<WalletAdded, FfiError> {
    let invitation = resolve_invitation(qr_text, words)?;
    let mut wallet = Wallet::open(dir).map_err(FfiError::new)?;
    wallet
        .add_from_invitation(&invitation)
        .map_err(FfiError::new)?;
    // Issue #39 step 2: the add never dials, so the window never freezes. The
    // entry is stored unpaired and a claim runs on its own thread (issue #39
    // step 1): a successful claim marks it paired and a send carries its
    // ticket; an unreachable host leaves it waiting, and the row says so.
    let device_id = DeviceId::from_public_key(invitation.host_public_key().as_bytes());
    start_claim(dir, &invitation, &device_id, env);
    Ok(wallet_added_from(&invitation, false))
}

/// How long a claim waits between attempts while the invitation is good, in
/// seconds (issue #39 step 2). The app polls the row, so the wait is the
/// thread's, not the window's.
const CLAIM_RETRY_SECS: u64 = 10;

/// What one claim uses: the clock, the wait between attempts and the dial.
/// Production dials and waits for real; the tests inject a clock the wait
/// moves, so no test sleeps (design rule).
#[derive(Clone)]
pub(crate) struct ClaimEnv {
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    wait: Arc<dyn Fn(Duration) + Send + Sync>,
    dial: Arc<JoinDial>,
}

impl ClaimEnv {
    /// The production environment: the system clock, a real wait and the
    /// bounded connect the join race uses.
    fn live() -> Self {
        Self {
            now: Arc::new(|| SystemClock.now_unix_secs()),
            wait: Arc::new(|duration: Duration| std::thread::sleep(duration)),
            dial: Arc::new(|addr: SocketAddr| {
                connect_bounded(addr, Duration::from_secs(CLAIM_TIMEOUT_SECS))
            }),
        }
    }

    /// An environment from the three pieces (tests).
    #[cfg(test)]
    fn new(
        now: Arc<dyn Fn() -> u64 + Send + Sync>,
        wait: Arc<dyn Fn(Duration) + Send + Sync>,
        dial: Arc<JoinDial>,
    ) -> Self {
        Self { now, wait, dial }
    }
}

/// Start one entry's claim (issue #39 step 2): the thread dials the
/// invitation's hints, marks the entry paired when the host answers and retries
/// every [`CLAIM_RETRY_SECS`] until the invitation's window ends - the app in
/// the background or the host asleep changes nothing here. Adding the same
/// desktop twice replaces its earlier claim.
fn start_claim(dir: &Path, invitation: &Invitation, device_id: &DeviceId, env: ClaimEnv) {
    let id = device_id.to_string();
    let state = Arc::new(Mutex::new(WalletClaim::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut runs = CLAIM_RUNS.lock().unwrap();
    if let Some(previous) = runs.insert(
        id.clone(),
        ClaimRun {
            state: Arc::clone(&state),
            cancel: Arc::clone(&cancel),
            handle: None,
        },
    ) {
        previous.cancel.store(true, Ordering::Relaxed);
    }
    let deadline_secs = (env.now)().saturating_add(u64::from(invitation.expires_in_secs()));
    let dir_owned = dir.to_path_buf();
    let invitation_owned = invitation.clone();
    let name = machine_name(dir);
    let (thread_state, thread_cancel, thread_env) =
        (Arc::clone(&state), Arc::clone(&cancel), env.clone());
    let handle = std::thread::spawn(move || {
        run_claim(
            dir_owned,
            invitation_owned,
            name,
            deadline_secs,
            thread_state,
            thread_cancel,
            thread_env,
        )
    });
    if let Some(run) = runs.get_mut(&id) {
        run.handle = Some(handle);
    }
}

/// One entry's claim thread: try the hints, mark the entry paired when the
/// host answers, and retry while the invitation is good. When the window ends
/// the state says so and the row asks for a new code.
fn run_claim(
    dir: PathBuf,
    invitation: Invitation,
    name: String,
    deadline_secs: u64,
    state: Arc<Mutex<WalletClaim>>,
    cancel: Arc<AtomicBool>,
    env: ClaimEnv,
) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if (env.now)() >= deadline_secs {
            *state.lock().unwrap() = WalletClaim {
                state: CLAIM_STATE_EXPIRED.to_string(),
                deadline_secs,
            };
            return;
        }
        let paired =
            claim_pair(&dir, &invitation, &name, &env).is_ok() && pair_entry(&dir, &invitation);
        *state.lock().unwrap() = WalletClaim {
            state: if paired {
                CLAIM_STATE_READY.to_string()
            } else {
                CLAIM_STATE_RETRYING.to_string()
            },
            deadline_secs,
        };
        if paired {
            return;
        }
        (env.wait)(Duration::from_secs(CLAIM_RETRY_SECS));
    }
}

/// Mark one wallet entry paired once its host answered (issue #39 step 2).
fn pair_entry(dir: &Path, invitation: &Invitation) -> bool {
    let device_id = DeviceId::from_public_key(invitation.host_public_key().as_bytes());
    Wallet::open(dir)
        .map_err(FfiError::new)
        .and_then(|mut wallet| wallet.mark_paired(&device_id).map_err(FfiError::new))
        .is_ok()
}

/// How long the add-time claim waits on one candidate, in seconds. The link
/// flow waits the whole window; the add must not hang the camera.
const CLAIM_TIMEOUT_SECS: u64 = 5;

/// Claim the invitation against the host (issue #39 step 1): dial each hint
/// with a short budget, prove possession of the pairing secret inside the
/// session and take the host's decision. The host's share listener approves a
/// proving claim at once and issues the phone's standing grant; an unreachable
/// host is the error the caller turns into "not reachable yet". One pass per
/// attempt: the claim thread repeats it while the invitation is good
/// (issue #39 step 2), so a host that missed a pass gets the next one.
fn claim_pair(
    dir: &Path,
    invitation: &Invitation,
    name: &str,
    env: &ClaimEnv,
) -> Result<(), FfiError> {
    let (identity, mut secret) = load_vault_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(secret);
    secret.zeroize();
    let mut last = String::from("the host did not answer");
    for hint in invitation.hints() {
        let addr = SocketAddr::from((hint.addr(), hint.port()));
        let stream = match (env.dial)(addr) {
            Ok(stream) => stream,
            Err(error) => {
                last = format!("cannot reach {addr}: {error}");
                continue;
            }
        };
        let state = Arc::new(Mutex::new(LinkState::default()));
        match join_over_stream(
            stream,
            addr,
            &identity,
            &keys,
            invitation,
            name,
            &state,
            Duration::from_secs(CLAIM_TIMEOUT_SECS),
        ) {
            JoinResult::Linked(_) => return Ok(()),
            JoinResult::Decided(reason) => return Err(FfiError::new(reason)),
            JoinResult::Failed(reason) => last = reason,
        }
    }
    Err(FfiError::new(last))
}

/// Add a desktop from an invitation file (design section 08).
#[frb(sync)]
pub fn wallet_add_file(path: &str, words: Option<String>) -> Result<WalletAdded, FfiError> {
    wallet_add_file_in(&machine::data_dir()?, Path::new(path), words.as_deref())
}

/// Add from a file against an explicit directory (tests).
pub(crate) fn wallet_add_file_in(
    dir: &Path,
    path: &Path,
    words: Option<&str>,
) -> Result<WalletAdded, FfiError> {
    let raw = read_bounded_file(path, MAX_ENVELOPE_QR_TEXT)?;
    let text =
        String::from_utf8(raw).map_err(|_| FfiError::new("the invitation file is not text"))?;
    wallet_add_qr_in(dir, text.trim(), words)
}

/// Rename a desktop in the wallet.
#[frb(sync)]
pub fn wallet_rename(device_id: &str, name: &str) -> Result<(), FfiError> {
    rename_wallet_in(&machine::data_dir()?, device_id, name)
}

/// Rename against an explicit directory (tests).
pub(crate) fn rename_wallet_in(dir: &Path, device_id: &str, name: &str) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    let mut wallet = Wallet::open(dir).map_err(FfiError::new)?;
    wallet.rename(&id, name).map_err(FfiError::new)
}

/// Remove one desktop from the wallet.
#[frb(sync)]
pub fn wallet_remove(device_id: &str) -> Result<(), FfiError> {
    remove_wallet_in(&machine::data_dir()?, device_id)
}

/// Remove against an explicit directory (tests).
pub(crate) fn remove_wallet_in(dir: &Path, device_id: &str) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    let mut wallet = Wallet::open(dir).map_err(FfiError::new)?;
    wallet.remove(&id).map_err(FfiError::new)
}

/// Wipe the wallet: every desktop card is gone (design section 08).
#[frb(sync)]
pub fn wallet_wipe() -> Result<(), FfiError> {
    wipe_wallet_in(&machine::data_dir()?)
}

/// Wipe against an explicit directory (tests).
pub(crate) fn wipe_wallet_in(dir: &Path) -> Result<(), FfiError> {
    let mut wallet = Wallet::open(dir).map_err(FfiError::new)?;
    wallet.wipe().map_err(FfiError::new)
}

/// Send one, a selection or all desktops to any rhYdesk client (design
/// section 08). Every entry the phone paired with carries a pairing ticket,
/// so its client connects without the host asking (issue #39 step 2); an
/// unpaired entry still needs the host's approval on first connect.
#[frb(sync)]
pub fn wallet_send(request: &WalletSendRequest) -> Result<SendInfo, FfiError> {
    wallet_send_in(&machine::data_dir()?, request)
}

/// Send against an explicit directory (tests).
pub(crate) fn wallet_send_in(
    dir: &Path,
    request: &WalletSendRequest,
) -> Result<SendInfo, FfiError> {
    let (identity, mut static_secret) = load_vault_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let wallet = Wallet::open(dir).map_err(FfiError::new)?;
    let selection = selection_from(request)?;
    // Issue #39 step 2: one ticket per paired entry, parallel to the resolved
    // entries; the rest carry none. A ticket binds the phone's identity, the
    // host, every scope a QR can give and - for a linked-computer delivery -
    // the linked computer as the client. The host narrows it to the phone's
    // current grant, so clipboard passes on when the phone holds it.
    let ids = wallet.resolve_ids(&selection).map_err(FfiError::new)?;
    let client = match request.target_kind.as_str() {
        TARGET_COMPUTER => request
            .target_device_id
            .as_deref()
            .map(parse_device_id)
            .transpose()?,
        _ => None,
    };
    let entries = wallet.list();
    let mut tickets: Vec<Option<Vec<u8>>> = Vec::with_capacity(ids.len());
    // Issue #39 step 1: a ticket signed without a mesh block means the client
    // works on the same network only; the phone says so.
    let mut same_network_only = false;
    for id in &ids {
        let paired = entries
            .iter()
            .any(|entry| entry.device_id() == id && entry.is_paired());
        if !paired {
            tickets.push(None);
            continue;
        }
        // Issue #39 step 1: before signing a ticket for a known client, ask the
        // host for a single-use mesh key over the phone's own session. The host
        // creates a tagged mesh user and returns the login server, auth key and
        // its tailnet address. None when the host is unreachable or has no mesh;
        // the ticket goes without the mesh block and the phone says "Works on the
        // same network only".
        let mesh = if let Some(client_id) = client {
            request_mesh_key_from_host(dir, &identity, &keys, *id, client_id)
        } else {
            None
        };
        same_network_only |= mesh.is_none();
        let mut ticket_id = [0u8; TICKET_ID_LEN];
        OsRng.fill_bytes(&mut ticket_id);
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id),
            &identity,
            *id,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
            client,
            SystemClock.now_unix_secs(),
            mesh,
        );
        tickets.push(Some(ticket.signed_bytes().to_vec()));
    }
    let bundle = wallet
        .bundle(selection, tickets, &identity, &SystemClock)
        .map_err(FfiError::new)?;
    let delivered_to = match request.target_kind.as_str() {
        TARGET_FILE => {
            deliver_to_file(request, &bundle)?;
            TARGET_FILE
        }
        TARGET_COMPUTER => {
            deliver_to_computer(dir, &identity, &keys, request, &bundle)?;
            TARGET_COMPUTER
        }
        TARGET_QR => {
            if bundle.qr_text().is_none() {
                return Err(FfiError::new(
                    "the bundle does not fit in one QR; send it as a file",
                ));
            }
            TARGET_QR
        }
        other => return Err(FfiError::new(format!("unknown delivery target: {other}"))),
    };
    Ok(SendInfo {
        bundle_id: bundle.bundle_id().to_hex(),
        entry_count: bundle.entries().len() as u64,
        qr_text: bundle.qr_text(),
        expires_in_secs: bundle.expires_secs().saturating_sub(bundle.issued_secs()),
        delivered_to: delivered_to.to_string(),
        same_network_only,
    })
}

/// Write the signed bundle to the requested file.
fn deliver_to_file(request: &WalletSendRequest, bundle: &WalletBundle) -> Result<(), FfiError> {
    let path = request
        .target_path
        .as_deref()
        .ok_or_else(|| FfiError::new("pass the file path to write the bundle to"))?;
    std::fs::write(path, bundle.signed_bytes())
        .map_err(|error| FfiError::new(format!("cannot write the bundle: {error}")))
}

/// Deliver the bundle over the link to a linked computer, which imports it
/// as Pending and answers. The link carries one message per session and the
/// transport frames at [`MAX_PAYLOAD_BYTES`], so a bigger bundle cannot
/// travel this way: the phone sends it by QR or file instead.
fn deliver_to_computer(
    dir: &Path,
    identity: &Identity,
    keys: &StaticKeys,
    request: &WalletSendRequest,
    bundle: &WalletBundle,
) -> Result<(), FfiError> {
    if !link_payload_fits(bundle.signed_bytes().len()) {
        return Err(FfiError::new(format!(
            "the bundle is over the {MAX_PAYLOAD_BYTES}-byte link limit; send it by QR or file"
        )));
    }
    send_link_payload(
        dir,
        identity,
        keys,
        request.target_device_id.as_deref(),
        bundle.signed_bytes(),
    )
}

// Only the approved phone link accepts this message. A share QR remains a
// one-use invitation, never a grant. Mesh enrollment keys belong to the
// scanning device and must never be copied to another machine.
const HANDOFF: &[u8] = b"RHYDESK-HANDOFF-1\0";

fn handoff_host(qr: &str, target: &str) -> Result<String, FfiError> {
    let invitation = resolve_invitation(qr, None)?;
    if invitation.mesh_invite().is_some() {
        return Err(FfiError::new(
            "Turn off phone mesh enrollment and scan a fresh Share QR.",
        ));
    }
    if invitation.permissions().is_empty() || invitation.hints().is_empty() {
        return Err(FfiError::new(
            "Scan a Quick Share QR with a reachable address.",
        ));
    }
    if DeviceId::from_public_key(invitation.host_public_key().as_bytes()).to_string() == target {
        return Err(FfiError::new("Scan the other computer's Share QR."));
    }
    Ok(invitation.display_name().to_string())
}

/// Send a fresh invitation to the computer that just approved this phone.
/// Runs on the bridge worker pool so network delays cannot freeze the camera.
pub fn forward_invitation(target: String, qr: String) -> Result<(), FfiError> {
    forward_in(&machine::data_dir()?, &target, &qr)
}

fn forward_in(dir: &Path, target: &str, qr: &str) -> Result<(), FfiError> {
    handoff_host(qr, target)?;
    let payload = [HANDOFF, qr.as_bytes()].concat();
    if !link_payload_fits(payload.len()) {
        return Err(FfiError::new("Invitation too large"));
    }
    let (identity, mut secret) = load_vault_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(secret);
    secret.zeroize();
    send_link_payload(dir, &identity, &keys, Some(target), &payload)
}

fn receive_handoff(state: &Mutex<LinkState>, bytes: &[u8]) -> DeliveryOutcome {
    let mut link = state.lock().unwrap();
    let result = (|| {
        if link.phase != LINK_PHASE_LINKED || link.pending_invitation.is_some() {
            return Err(FfiError::new("Finish the current handoff first."));
        }
        let qr = std::str::from_utf8(bytes).map_err(|_| FfiError::new("Invalid invitation"))?;
        let host = handoff_host(qr, link.host_device_id.as_deref().unwrap_or_default())?;
        link.pending_host = Some(host);
        link.pending_invitation = Some(qr.to_owned());
        Ok(())
    })();
    DeliveryOutcome {
        r#type: if result.is_ok() {
            "imported"
        } else {
            "rejected"
        }
        .to_string(),
        added: 0,
        already_present: 0,
        ready: 0,
        identity_changed: Vec::new(),
        detail: result.err().map(|e| e.message),
    }
}

fn send_link_payload(
    dir: &Path,
    identity: &Identity,
    keys: &StaticKeys,
    target: Option<&str>,
    payload: &[u8],
) -> Result<(), FfiError> {
    let links = load_links(dir)?;
    let card = match target {
        Some(device_id) => links
            .iter()
            .find(|card| card.device_id == device_id)
            .ok_or_else(|| FfiError::new("no linked computer with that device ID"))?,
        None => match links.as_slice() {
            [only] => only,
            [] => return Err(FfiError::new("no linked computer yet; link one first")),
            _ => return Err(FfiError::new("pick a linked computer")),
        },
    };
    let addr: SocketAddr = card
        .addr
        .parse()
        .map_err(|_| FfiError::new("the linked computer's stored address is invalid"))?;
    let host_key = VerifyingKey::from_bytes(&hex_to_array::<32>(&card.public_key)?)
        .map_err(|_| FfiError::new("the linked computer's stored key is invalid"))?;
    let static_key: [u8; 32] = hex_to_array(&card.static_key)?;
    let mut stream = crate::meshjoin::dial_saved(addr)
        .map_err(|error| FfiError::new(format!("cannot reach the linked computer: {error}")))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(FfiError::new)?;
    let config = SessionConfig::new(host_key).with_remote_static_key(&static_key);
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(FfiError::new)?;
    let mut session = connect(identity, keys, &config, stream).map_err(|error| {
        FfiError::new(format!("the linked computer refused the bundle: {error}"))
    })?;
    session.send(payload).map_err(FfiError::new)?;
    let mut buffer = Vec::new();
    session.recv(&mut buffer).map_err(FfiError::new)?;
    let outcome: DeliveryOutcome = serde_json::from_slice(&buffer)
        .map_err(|_| FfiError::new("the linked computer sent a malformed answer"))?;
    let _ = session.close();
    if outcome.r#type != "imported" {
        let detail = outcome
            .detail
            .unwrap_or_else(|| "the delivery failed".to_string());
        return Err(FfiError::new(detail));
    }
    Ok(())
}

/// Request a single-use mesh key from the host for a known client (issue #39
/// step 1). The host is a wallet entry - a desktop the phone paired with by QR -
/// so every one of its addresses is tried, the mesh one too, and the session is
/// the one `rhydesk-core` runs: the bounded plaintext hello and its ack, the
/// Noise handshake pinning the entry's static key, then a request that says
/// "mesh key only". The host serves that without taking the session slot, so
/// the key arrives although another computer is connected. None when the host
/// is unreachable or has no mesh; the ticket goes without the mesh block and
/// the phone says "Works on the same network only".
fn request_mesh_key_from_host(
    dir: &Path,
    identity: &Identity,
    keys: &StaticKeys,
    host_device_id: DeviceId,
    client: DeviceId,
) -> Option<MeshTicket> {
    let wallet = Wallet::open(dir).ok()?;
    let entry = wallet
        .list()
        .into_iter()
        .find(|entry| entry.device_id() == &host_device_id)?;
    let host_key = VerifyingKey::from_bytes(entry.public_key()).ok()?;
    let pinned_static = *entry.static_key();
    let dial = |addr: SocketAddr| crate::meshjoin::dial_saved(addr);
    let request = SessionRequest {
        mesh_key_for: Some(client.to_string()),
        ..SessionRequest::new(&[])
    };
    let mut message = vec![KIND_REQUEST];
    message.extend_from_slice(&serde_json::to_vec(&request).ok()?);

    for hint in entry.hints() {
        let addr = SocketAddr::from((hint.addr(), hint.port()));
        let (mut session, _viewer) = match rhydesk_core::client::handshake_candidate(
            addr,
            identity,
            keys,
            &host_key,
            &pinned_static,
            None,
            "",
            true,
            &dial,
        ) {
            Ok(session) => session,
            Err(_) => continue,
        };
        if session.send(&message).is_err() {
            let _ = session.close();
            continue;
        }
        let reply = match recv_mesh_reply(&mut session) {
            Some(reply) => reply,
            None => {
                let _ = session.close();
                continue;
            }
        };
        let _ = session.close();
        let host_addr: std::net::Ipv4Addr = reply.host_addr?.parse().ok()?;
        return Some(MeshTicket {
            login_server: reply.login_server?,
            auth_key: reply.auth_key?,
            host_addr,
        });
    }
    None
}

/// How long the phone waits for the host's mesh key: the headscale command runs
/// on the host's own thread, and a slow owner is still answered.
const MESH_KEY_TIMEOUT: Duration = Duration::from_secs(30);

/// Wait for the host's KIND_MESH_REPLY, skipping the endpoint hints and the
/// observed address it offers first. The session's read timeout is short, so a
/// wait that blocks is checked against the deadline; any other message ends the
/// attempt.
fn recv_mesh_reply(session: &mut Session<Link>) -> Option<MeshReply> {
    let deadline = Instant::now() + MESH_KEY_TIMEOUT;
    let mut buffer = Vec::new();
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => {
                let kind = *buffer.first()?;
                if kind == KIND_MESH_REPLY {
                    return serde_json::from_slice(&buffer[1..]).ok();
                }
                if kind != KIND_ENDPOINTS && kind != KIND_OBSERVED {
                    return None;
                }
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

/// Import a bundle QR on this machine (design section 08): every desktop is
/// added as Pending - never approved, no grant.
#[frb(sync)]
pub fn wallet_import_qr(qr_text: &str) -> Result<ImportInfo, FfiError> {
    wallet_import_qr_in(&machine::data_dir()?, qr_text)
}

/// Import a bundle QR against an explicit directory (tests).
pub(crate) fn wallet_import_qr_in(dir: &Path, qr_text: &str) -> Result<ImportInfo, FfiError> {
    let mut computers = Computers::open(dir).map_err(FfiError::new)?;
    let summary = import_qr_text(qr_text, &mut computers, &SystemClock).map_err(FfiError::new)?;
    Ok(import_info(&summary))
}

/// Import a bundle file on this machine.
#[frb(sync)]
pub fn wallet_import_file(path: &str) -> Result<ImportInfo, FfiError> {
    wallet_import_file_in(&machine::data_dir()?, Path::new(path))
}

/// Import a bundle file against an explicit directory (tests).
pub(crate) fn wallet_import_file_in(dir: &Path, path: &Path) -> Result<ImportInfo, FfiError> {
    let raw = read_bounded_file(path, MAX_BUNDLE_BYTES)?;
    let mut computers = Computers::open(dir).map_err(FfiError::new)?;
    let summary = import_bundle(&raw, &mut computers, &SystemClock).map_err(FfiError::new)?;
    Ok(import_info(&summary))
}
/// Start the one-time link: this computer issues a single-use invitation
/// with no permissions, listens, shows a temporary code and QR, and waits
/// for the phone's claim and the local approval (design section 08).
#[frb(sync)]
pub fn wallet_link_start() -> Result<LinkState, FfiError> {
    let dir = machine::data_dir()?;
    // Task rk11 step 5 (rz2b rejection): the link listener is dual-stack like
    // the daemon's and the CLI's - one IPv6 socket with IPV6_V6ONLY off, or the
    // two-listener fallback - so a phone on either stack reaches the same port.
    let listeners = rhydesk_core::dualstack::Listeners::bind(0).map_err(FfiError::new)?;
    let addr = listeners.local_addr().map_err(FfiError::new)?;
    let hints = interface_addresses()
        .into_iter()
        .map(|ip| EndpointHint::new(ip, addr.port()))
        .collect();
    start_link_in(&dir, listeners, hints)
}

/// Start a link against an explicit listener and hints (tests).
pub(crate) fn start_link_in(
    dir: &Path,
    listeners: rhydesk_core::dualstack::Listeners,
    hints: Vec<EndpointHint>,
) -> Result<LinkState, FfiError> {
    cancel_link_run()?;
    let (identity, mut static_secret) = load_vault_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let name = machine_name(dir);
    let clock = MonotonicClock::new();
    let book = InvitationBook::new();
    let invitation = book
        .issue(
            &identity,
            keys.public(),
            &clock,
            &IssueSpec {
                mode: Mode::Quick,
                display_name: name.clone(),
                hints,
                expires_in_secs: MAX_EXPIRY_SECS,
                // The link delivers invitations only; it grants nothing.
                permissions: Permissions::NONE,
                mesh_invite: None,
            },
        )
        .map_err(FfiError::new)?;
    start_link_with_listeners_in(
        dir.to_path_buf(),
        listeners,
        Arc::new(identity),
        Arc::new(keys),
        book,
        invitation,
    )
}

/// Start a link from an invitation the test issued itself (task rd58b): the
/// mesh-join tests drive the host side of the join race against a version-3
/// invitation carrying the owner's mesh invite, so the book that issued it -
/// and consumes the claim - rides along. The enrollment integration test
/// (issue #27) drives it against a real owner. The listener arrives as the
/// single `TcpListener` the bridge carries and is wrapped the way
/// [`rhydesk_core::dualstack::Listeners`] yields them.
pub fn start_link_with_invitation_in(
    dir: PathBuf,
    listener: TcpListener,
    identity: Arc<Identity>,
    keys: Arc<StaticKeys>,
    book: InvitationBook,
    invitation: Invitation,
) -> Result<LinkState, FfiError> {
    let listeners = rhydesk_core::dualstack::Listeners::from(listener).map_err(FfiError::new)?;
    start_link_with_listeners_in(dir, listeners, identity, keys, book, invitation)
}

/// The link body over one or two listeners (task rk11 step 5).
fn start_link_with_listeners_in(
    dir: PathBuf,
    listeners: rhydesk_core::dualstack::Listeners,
    identity: Arc<Identity>,
    keys: Arc<StaticKeys>,
    book: InvitationBook,
    invitation: Invitation,
) -> Result<LinkState, FfiError> {
    cancel_link_run()?;
    let state = Arc::new(Mutex::new(LinkState {
        phase: LINK_PHASE_WAITING.to_string(),
        code: Some(link_code(&invitation)),
        qr_text: Some(encode_qr(&invitation, &identity)),
        host_device_id: Some(identity.device_id().to_string()),
        host_name: Some(machine_name(&dir)),
        ..Default::default()
    }));
    let approval = Arc::new(ApprovalSlot {
        answer: Mutex::new(None),
        cv: Condvar::new(),
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let dir_owned = dir.to_path_buf();
    let (thread_state, thread_approval, thread_cancel) = (
        Arc::clone(&state),
        Arc::clone(&approval),
        Arc::clone(&cancel),
    );
    let handle = std::thread::spawn(move || {
        run_link(
            dir_owned,
            listeners,
            identity,
            keys,
            book,
            MonotonicClock::new(),
            thread_state,
            thread_approval,
            thread_cancel,
        )
    });
    let current = state.lock().unwrap().clone();
    *LINK_RUN.lock().unwrap() = Some(LinkRun {
        state,
        approval,
        cancel,
        handle: Some(handle),
    });
    Ok(current)
}

/// Join a link: the phone scans the computer's QR, proves the invitation
/// secret inside the session and waits for the computer's approval.
#[frb(sync)]
pub fn wallet_link_join(qr_text: &str, words: Option<String>) -> Result<LinkState, FfiError> {
    let dir = machine::data_dir()?;
    // Task rd58b: a version-3 share QR joins the owner's mesh in-process, so
    // the join carries an embedded mesh client. A plain invitation never
    // touches it. On a computer whose daemon runs (task rk3n step 5) the one
    // membership is the daemon's: the app asks the daemon to join and dials over
    // the same membership. The phone, with no daemon, keeps its own node.
    let mesh: Arc<dyn crate::meshjoin::MeshClient> = if crate::meshjoin::daemon_running() {
        Arc::new(crate::meshjoin::DaemonMeshClient::new(&dir))
    } else {
        Arc::new(crate::meshjoin::TsnetMeshClient::new(&dir))
    };
    join_link_in_with_mesh(
        &dir,
        qr_text,
        words.as_deref(),
        default_join_dial,
        Some(mesh),
    )
}

/// The dialer the join race uses for one candidate: a bounded connect. The
/// real path is the saved mesh or OS route; tests inject their own to drive the race
/// deterministically (task rd57).
type JoinDial = dyn Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync;

/// The default join dialer: the same bounded connect the route resolver uses.
fn default_join_dial(addr: SocketAddr) -> std::io::Result<Link> {
    crate::meshjoin::dial_saved(addr)
}

/// Join a link against an explicit directory (tests).
#[cfg(test)]
pub(crate) fn join_link_in(
    dir: &Path,
    qr_text: &str,
    words: Option<&str>,
) -> Result<LinkState, FfiError> {
    join_link_in_with(dir, qr_text, words, default_join_dial)
}

/// Join a link with an injected dialer (tests): the join race and its
/// fallback dial every candidate through `dial` (task rd57).
#[cfg(test)]
pub(crate) fn join_link_in_with<F>(
    dir: &Path,
    qr_text: &str,
    words: Option<&str>,
    dial: F,
) -> Result<LinkState, FfiError>
where
    F: Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync + 'static,
{
    join_link_in_with_mesh(dir, qr_text, words, dial, None)
}

/// Join a link with an injected dialer and the phone's embedded mesh client
/// (task rd58b): a version-3 invitation carrying the owner's mesh invite
/// joins the owner's Headscale first - through `mesh`, the phone's own
/// node - and then races the candidates: the 100.64.x.x ones are dialled
/// through that node, the LAN ones through `dial`. A plain invitation never
/// touches the mesh, and the tests inject a fake, so no mesh server is
/// needed to prove it.
pub fn join_link_in_with_mesh<F>(
    dir: &Path,
    qr_text: &str,
    words: Option<&str>,
    dial: F,
    mesh: Option<Arc<dyn crate::meshjoin::MeshClient>>,
) -> Result<LinkState, FfiError>
where
    F: Fn(SocketAddr) -> std::io::Result<Link> + Send + Sync + 'static,
{
    cancel_join_run()?;
    let invitation = resolve_invitation(qr_text, words)?;
    let (identity, mut static_secret) = load_vault_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let name = machine_name(dir);
    let state = Arc::new(Mutex::new(LinkState {
        phase: LINK_PHASE_WAITING.to_string(),
        // The host's device id is always kept: a Share QR pairs this phone
        // directly, and the handoff names the host with it (issue #39 step 2).
        // Only a Wallet link keeps a delivery listener open after the claim.
        host_device_id: Some(
            DeviceId::from_public_key(invitation.host_public_key().as_bytes()).to_string(),
        ),
        host_name: Some(invitation.display_name().to_string()),
        ..Default::default()
    }));
    let cancel = Arc::new(AtomicBool::new(false));
    let dir_owned = dir.to_path_buf();
    let dial: Arc<JoinDial> = Arc::new(dial);
    let (thread_state, thread_cancel, thread_dial) =
        (Arc::clone(&state), Arc::clone(&cancel), Arc::clone(&dial));
    let handle = std::thread::spawn(move || {
        run_join(
            dir_owned,
            Arc::new(identity),
            Arc::new(keys),
            invitation,
            name,
            thread_state,
            thread_cancel,
            thread_dial,
            mesh,
        )
    });
    let current = state.lock().unwrap().clone();
    *JOIN_RUN.lock().unwrap() = Some(JoinRun {
        state,
        cancel,
        handle: Some(handle),
    });
    Ok(current)
}

/// The link state: the join flow first (the phone), then the host flow.
#[frb(sync)]
pub fn wallet_link_status() -> Result<LinkState, FfiError> {
    if let Some(run) = JOIN_RUN.lock().unwrap().as_ref() {
        return Ok(run.state.lock().unwrap().clone());
    }
    if let Some(run) = LINK_RUN.lock().unwrap().as_ref() {
        return Ok(run.state.lock().unwrap().clone());
    }
    Ok(LinkState::default())
}

/// The host's link state (tests).
#[cfg(any(test, feature = "integration"))]
pub fn link_status() -> LinkState {
    LINK_RUN
        .lock()
        .unwrap()
        .as_ref()
        .map(|run| run.state.lock().unwrap().clone())
        .unwrap_or_default()
}

/// The phone's join state (tests).
#[cfg(any(test, feature = "integration"))]
pub fn join_status() -> LinkState {
    JOIN_RUN
        .lock()
        .unwrap()
        .as_ref()
        .map(|run| run.state.lock().unwrap().clone())
        .unwrap_or_default()
}

/// Answer the computer's pending link prompt.
#[frb(sync)]
pub fn wallet_link_approve(answer: &str) -> Result<(), FfiError> {
    let run = LINK_RUN.lock().unwrap();
    let run = run
        .as_ref()
        .ok_or_else(|| FfiError::new("no link is waiting"))?;
    if run.state.lock().unwrap().phase != LINK_PHASE_PHRASE {
        return Err(FfiError::new("no link is waiting for an answer"));
    }
    let approved = matches!(
        answer.trim().to_lowercase().as_str(),
        "yes" | "y" | "approved" | "allow"
    );
    *run.approval.answer.lock().unwrap() = Some(if approved {
        LinkAnswer::Approved
    } else {
        LinkAnswer::Denied
    });
    run.approval.cv.notify_all();
    Ok(())
}

/// Cancel the link: the state goes back to idle and the threads notice the
/// flag and exit on their own; joining here could block on a session
/// mid-handshake, so the handles are detached.
#[frb(sync)]
pub fn wallet_link_cancel() -> Result<(), FfiError> {
    cancel_link_run()?;
    cancel_join_run()?;
    Ok(())
}

fn cancel_link_run() -> Result<(), FfiError> {
    if let Some(run) = LINK_RUN.lock().unwrap().as_mut() {
        run.cancel.store(true, Ordering::Relaxed);
        run.handle.take();
        *run.state.lock().unwrap() = LinkState::default();
    }
    Ok(())
}

fn cancel_join_run() -> Result<(), FfiError> {
    if let Some(run) = JOIN_RUN.lock().unwrap().as_mut() {
        run.cancel.store(true, Ordering::Relaxed);
        run.handle.take();
        *run.state.lock().unwrap() = LinkState::default();
    }
    Ok(())
}

/// The temporary code both devices show: the first eight hex characters of
/// the invitation ID, uppercased. It changes with every link and is only a
/// human check beside the verification phrase - never a secret.
fn link_code(invitation: &Invitation) -> String {
    let hex = invitation.id().to_hex();
    hex[..8].to_uppercase()
}

/// On the mesh owner's computer, let the phones that already joined the mesh
/// reach this link's listener while it runs (issue #29). Without it a phone
/// away from home joins the mesh and then times out here. Anything that goes
/// wrong leaves the link working on the local network, as before.
fn mesh_window(
    dir: &Path,
    identity: &Identity,
    listeners: &rhydesk_core::dualstack::Listeners,
) -> Option<rhydesk_mesh::PairingWindow> {
    let (binary, config) = rhydesk_mesh::mesh_owner_for_invite(dir).ok()??;
    let mut phones = rhydesk_mesh::phone_nodes(&binary, &config, rhydesk_mesh::HEADSCALE_SHA256)
        .ok()?
        .into_iter()
        .map(|phone| phone.username)
        .collect::<Vec<_>>();
    phones.dedup();
    let port = listeners.local_addr().ok()?.port();
    rhydesk_mesh::PairingWindow::open(dir, &SystemClock, &phones, identity.device_id(), port).ok()
}

fn keep_open(window: &mut Option<rhydesk_mesh::PairingWindow>) {
    if let Some(window) = window {
        if window.needs_renewal(&SystemClock) {
            // Failing to renew ends the window, which is the safe side.
            let _ = window.renew(&SystemClock);
        }
    }
}

/// The computer's link thread: phase one claims the invitation, phase two
/// delivers bundles over pinned sessions until cancelled.
#[allow(clippy::too_many_arguments)]
fn run_link(
    dir: PathBuf,
    listeners: rhydesk_core::dualstack::Listeners,
    identity: Arc<Identity>,
    keys: Arc<StaticKeys>,
    book: InvitationBook,
    clock: MonotonicClock,
    state: Arc<Mutex<LinkState>>,
    approval: Arc<ApprovalSlot>,
    cancel: Arc<AtomicBool>,
) {
    let deadline = Instant::now() + Duration::from_secs(LINK_WINDOW_SECS);
    // The listeners are non-blocking from `Listeners::bind`/`from`, so the
    // loop below polls them with its single sleep.
    let mut mesh_window = mesh_window(&dir, &identity, &listeners);
    let phone: (VerifyingKey, [u8; 32]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            fail(&state, "link cancelled");
            return;
        }
        if Instant::now() >= deadline {
            fail(&state, "the link window expired");
            return;
        }
        keep_open(&mut mesh_window);
        match listeners.accept() {
            Ok((stream, peer_addr)) => {
                stream.set_nonblocking(false).ok();
                stream
                    .set_read_timeout(Some(Duration::from_secs(LINK_WINDOW_SECS)))
                    .ok();
                let stream = rhydesk_transport::Link::tcp(stream);
                match handle_claim(
                    stream, peer_addr, &identity, &keys, &book, &clock, &dir, &state, &approval,
                    &cancel, deadline,
                ) {
                    ClaimResult::Linked(public_key, static_key) => {
                        phone = (public_key, static_key);
                        break;
                    }
                    ClaimResult::Retry => continue,
                    ClaimResult::Stop(reason) => {
                        fail(&state, &reason);
                        return;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                fail(&state, "the listener failed");
                return;
            }
        }
    }
    let (phone_key, phone_static) = phone;
    while !cancel.load(Ordering::Relaxed) {
        keep_open(&mut mesh_window);
        match listeners.accept() {
            Ok((stream, _peer)) => {
                stream.set_nonblocking(false).ok();
                stream
                    .set_read_timeout(Some(Duration::from_secs(LINK_WINDOW_SECS)))
                    .ok();
                let config = SessionConfig::new(phone_key).with_remote_static_key(&phone_static);
                if let Ok(mut session) = accept(&identity, &keys, &config, stream) {
                    let mut buffer = Vec::new();
                    if session.recv(&mut buffer).is_ok() {
                        let handoff = buffer.strip_prefix(HANDOFF);
                        let outcome = match handoff {
                            Some(bytes) => receive_handoff(&state, bytes),
                            None => import_delivery(&dir, &buffer),
                        };
                        if let Ok(reply) = serde_json::to_vec(&outcome) {
                            let _ = session.send(&reply);
                        }
                        if handoff.is_some() {
                            let _ = session.close();
                            continue;
                        }
                        let mut guard = state.lock().unwrap();
                        guard.last_delivery = Some(ImportInfo {
                            added: outcome.added as u64,
                            already_present: outcome.already_present as u64,
                            ready: outcome.ready as u64,
                            identity_changed: outcome.identity_changed.clone(),
                        });
                    }
                    let _ = session.close();
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
}

/// Handle one claim of the link invitation: peek without consuming, answer
/// the preface, run the handshake, verify the in-session possession proof,
/// then wait for the local answer. The invitation is consumed only after
/// approval, so a refused claimant leaves it usable until expiry.
#[allow(clippy::too_many_arguments)]
fn handle_claim(
    mut stream: Link,
    peer_addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    book: &InvitationBook,
    clock: &MonotonicClock,
    dir: &Path,
    state: &Arc<Mutex<LinkState>>,
    approval: &Arc<ApprovalSlot>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> ClaimResult {
    let bytes = match read_preface(&mut stream) {
        Ok(bytes) => bytes,
        Err(_) => return ClaimResult::Retry,
    };
    let claimed = match parse_client_preface(&bytes) {
        Ok(claimed) => claimed,
        Err(_) => {
            refuse(&mut stream, "malformed claim");
            return ClaimResult::Retry;
        }
    };
    let invitation_id = match claimed.invitation_id {
        Some(id) => id,
        None => {
            refuse(&mut stream, "malformed claim");
            return ClaimResult::Retry;
        }
    };
    let peeked = match book.peek(&invitation_id, clock) {
        Ok(invitation) => invitation,
        Err(error) => {
            refuse(&mut stream, &redeem_reason(&error));
            return ClaimResult::Retry;
        }
    };
    let host_preface = HostPreface {
        v: PREFACE_VERSION,
        invitation: Some(invitation_id.to_hex()),
    };
    if write_preface(&mut stream, &host_preface).is_err() {
        return ClaimResult::Retry;
    }
    let config = SessionConfig::new(claimed.public_key);
    let mut session = match accept(identity, keys, &config, stream) {
        Ok(session) => session,
        Err(_) => return ClaimResult::Retry,
    };
    {
        let mut guard = state.lock().unwrap();
        guard.phrase = Some(session.phrase().to_string());
        guard.phase = LINK_PHASE_PHRASE.to_string();
    }
    let mut buffer = Vec::new();
    if session.recv(&mut buffer).is_err() {
        return ClaimResult::Retry;
    }
    let message: SessionMessage = match serde_json::from_slice(&buffer) {
        Ok(message) => message,
        Err(_) => return ClaimResult::Retry,
    };
    if message.r#type != "pair" {
        return ClaimResult::Retry;
    }
    let name = match message
        .name
        .as_deref()
        .and_then(|name| validate_name(name).ok())
    {
        Some(name) => name.to_string(),
        None => return ClaimResult::Retry,
    };
    let proof = match message.proof.as_deref().and_then(hex_decode) {
        Some(proof) => proof,
        None => return ClaimResult::Retry,
    };
    if open_proof(peeked.pairing_secret(), session.handshake_hash(), &proof).is_err() {
        send_outcome(
            &mut session,
            &SessionOutcome::denied("possession proof does not verify"),
        );
        return ClaimResult::Retry;
    }
    {
        let mut guard = state.lock().unwrap();
        guard.peer_name = Some(name.clone());
    }
    match wait_for_answer(approval, cancel, deadline) {
        WaitResult::Answered(LinkAnswer::Approved) => {
            if book.consume(&invitation_id, clock).is_err() {
                send_outcome(
                    &mut session,
                    &SessionOutcome::denied("the invitation is no longer usable"),
                );
                return ClaimResult::Retry;
            }
            let card = LinkCard {
                device_id: DeviceId::from_public_key(claimed.public_key.as_bytes()).to_string(),
                public_key: hex_encode(claimed.public_key.as_bytes()),
                static_key: hex_encode(session.peer_static_key()),
                name: name.clone(),
                addr: peer_addr.to_string(),
            };
            if save_link_card(dir, card).is_err() {
                send_outcome(
                    &mut session,
                    &SessionOutcome::denied("the link card could not be saved"),
                );
                return ClaimResult::Retry;
            }
            send_outcome(&mut session, &SessionOutcome::approved(&[]));
            let _ = session.close();
            {
                let mut guard = state.lock().unwrap();
                guard.phase = LINK_PHASE_LINKED.to_string();
                guard.qr_text = None;
                guard.error = None;
            }
            ClaimResult::Linked(claimed.public_key, *session.peer_static_key())
        }
        WaitResult::Answered(LinkAnswer::Denied) => {
            send_outcome(&mut session, &SessionOutcome::denied("not approved"));
            let _ = session.close();
            ClaimResult::Retry
        }
        WaitResult::Cancelled => ClaimResult::Stop("link cancelled".to_string()),
        WaitResult::Expired => ClaimResult::Stop("the link window expired".to_string()),
    }
}

/// Wait for the computer's answer, the cancel flag or the deadline, polling
/// every 100 ms so a cancel is noticed promptly.
fn wait_for_answer(approval: &ApprovalSlot, cancel: &AtomicBool, deadline: Instant) -> WaitResult {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return WaitResult::Cancelled;
        }
        if Instant::now() >= deadline {
            return WaitResult::Expired;
        }
        let guard = approval.answer.lock().unwrap();
        if let Some(answer) = *guard {
            return WaitResult::Answered(answer);
        }
        let (waited, _) = approval
            .cv
            .wait_timeout(guard, Duration::from_millis(100))
            .unwrap();
        drop(waited);
    }
}

/// The phone's join thread: race the invitation's hints, prove the secret
/// and save the computer's card once it approves. Task rd57: the candidates
/// are raced, not tried one by one, so an unreachable address never blocks a
/// reachable one; when every candidate fails the tried addresses are recorded
/// so the phone can name the routes it reached for.
#[allow(clippy::too_many_arguments)]
fn run_join(
    dir: PathBuf,
    identity: Arc<Identity>,
    keys: Arc<StaticKeys>,
    invitation: Invitation,
    name: String,
    state: Arc<Mutex<LinkState>>,
    cancel: Arc<AtomicBool>,
    dial: Arc<JoinDial>,
    mesh: Option<Arc<dyn crate::meshjoin::MeshClient>>,
) {
    // Task rd58b: a version-3 invitation carries the owner's mesh invite
    // (task rd58c) - the phone joins the owner's own Headscale in-process
    // first, and the 100.64.x.x candidates below are dialled through that
    // embedded node. A plain invitation never touches the mesh.
    let dial = match invitation.mesh_invite() {
        None => dial,
        Some(mesh_invite) => {
            let mesh = match mesh {
                Some(mesh) => mesh,
                None => {
                    fail(&state, &crate::meshjoin::no_mesh_client().message);
                    return;
                }
            };
            let login_server = mesh_invite.login_server().to_string();
            let auth_key = mesh_invite.auth_key().to_string();
            let hostname = name.clone();
            match crate::meshjoin::ensure_mesh_joined(
                &dir,
                &mesh,
                &login_server,
                &auth_key,
                &hostname,
            ) {
                Ok(_) => {
                    let base_dial = Arc::clone(&dial);
                    Arc::new(move |addr: SocketAddr| -> std::io::Result<Link> {
                        if rhydesk_cli::is_mesh_address(addr.ip()) {
                            mesh.dial_tcp(addr).map(Link::tcp)
                        } else {
                            base_dial(addr)
                        }
                    }) as Arc<JoinDial>
                }
                Err(error) => {
                    fail(&state, &error.message());
                    return;
                }
            }
        }
    };
    let candidates = {
        let mut resolver = RouteResolver::new();
        resolver.hints(invitation.hints());
        resolver.build()
    };
    if candidates.is_empty() {
        fail(&state, "the invitation carries no reachable address");
        return;
    }
    // Save the winner's card and keep every QR address as a route: the one
    // that answered is dialed last so it lands first (add_route inserts at 0).
    let finish = |card: LinkCard, dialed: SocketAddr| -> Result<(), FfiError> {
        let others: Vec<SocketAddr> = candidates
            .iter()
            .copied()
            .filter(|addr| *addr != dialed)
            .collect();
        save_link_card(&dir, card.clone()).and_then(|()| save_linked_computer(&dir, &card, &others))
    };
    let (winner_addr, stream) = match race_join_connects(&candidates, &cancel, &dial) {
        Ok(winner) => winner,
        Err(failures) => {
            if cancel.load(Ordering::Relaxed) {
                fail(&state, "link cancelled");
            } else {
                let reason = failures
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "no candidate answered".to_string());
                fail_join(&state, &reason, &candidates);
            }
            return;
        }
    };
    match join_over_stream(
        stream,
        winner_addr,
        &identity,
        &keys,
        &invitation,
        &name,
        &state,
        Duration::from_secs(LINK_WINDOW_SECS),
    ) {
        JoinResult::Linked(card) => {
            if let Err(error) = finish(card, winner_addr) {
                fail(&state, &error.message);
                return;
            }
            let mut guard = state.lock().unwrap();
            guard.phase = LINK_PHASE_LINKED.to_string();
            guard.error = None;
        }
        JoinResult::Decided(reason) => fail(&state, &reason),
        JoinResult::Failed(reason) => {
            // The winning candidate answered but the pairing flow did not
            // complete: fall back to the remaining candidates one by one, as
            // before the race (design 04: keep trying the next route).
            let mut last_error = reason;
            for addr in candidates.iter().copied().filter(|a| *a != winner_addr) {
                if cancel.load(Ordering::Relaxed) {
                    fail(&state, "link cancelled");
                    return;
                }
                match attempt_join(&identity, &keys, &invitation, &name, &state, addr, &dial) {
                    JoinResult::Linked(card) => {
                        if let Err(error) = finish(card, addr) {
                            fail(&state, &error.message);
                            return;
                        }
                        let mut guard = state.lock().unwrap();
                        guard.phase = LINK_PHASE_LINKED.to_string();
                        guard.error = None;
                        return;
                    }
                    JoinResult::Decided(reason) => {
                        fail(&state, &reason);
                        return;
                    }
                    JoinResult::Failed(reason) => last_error = reason,
                }
            }
            fail_join(&state, &last_error, &candidates);
        }
    }
}

/// Race the join candidates (design 04: "the design races viable paths"):
/// every candidate's connect runs on its own thread and the first one to
/// answer wins, its stream carrying the pairing flow. The losers are
/// abandoned - a bounded connect ends on its own. When every candidate fails,
/// every reason comes back in completion order so the failure can name them.
fn race_join_connects(
    candidates: &[SocketAddr],
    cancel: &AtomicBool,
    dial: &Arc<JoinDial>,
) -> Result<(SocketAddr, Link), Vec<String>> {
    let (tx, rx) = mpsc::channel();
    for &addr in candidates {
        let tx = tx.clone();
        let dial = Arc::clone(dial);
        std::thread::spawn(move || {
            let _ = tx.send((addr, dial(addr)));
        });
    }
    // Drop the original sender: the channel closes once every candidate has
    // answered, so the wait below ends even when none of them connects.
    drop(tx);
    let mut failures = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((addr, Ok(stream))) => return Ok((addr, stream)),
            Ok((addr, Err(error))) => failures.push(format!("cannot reach {addr}: {error}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(failures);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Err(failures)
}

/// One join candidate: dial it and run the pairing flow over the stream. Used
/// by the join fallback after the race winner dead-ends (task rd57).
fn attempt_join(
    identity: &Identity,
    keys: &StaticKeys,
    invitation: &Invitation,
    name: &str,
    state: &Arc<Mutex<LinkState>>,
    addr: SocketAddr,
    dial: &Arc<JoinDial>,
) -> JoinResult {
    let stream = match dial(addr) {
        Ok(stream) => stream,
        Err(error) => return JoinResult::Failed(format!("cannot reach {addr}: {error}")),
    };
    join_over_stream(
        stream,
        addr,
        identity,
        keys,
        invitation,
        name,
        state,
        Duration::from_secs(LINK_WINDOW_SECS),
    )
}

/// The pairing flow over one connected candidate's stream: preface, pinned
/// handshake, the verification phrase, the in-session possession proof and
/// the computer's decision. Split from the connect so the join race can dial
/// first and hand the winning stream here (task rd57).
#[allow(clippy::too_many_arguments)]
fn join_over_stream(
    mut stream: Link,
    addr: SocketAddr,
    identity: &Identity,
    keys: &StaticKeys,
    invitation: &Invitation,
    name: &str,
    state: &Arc<Mutex<LinkState>>,
    timeout: Duration,
) -> JoinResult {
    stream.set_read_timeout(Some(timeout)).ok();
    let preface = ClientPreface {
        v: PREFACE_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
        invitation: Some(invitation.id().to_hex()),
        receipt: None,
    };
    if write_preface(&mut stream, &preface).is_err() {
        return JoinResult::Failed("cannot send the preface".to_string());
    }
    let bytes = match read_preface(&mut stream) {
        Ok(bytes) => bytes,
        Err(_) => return JoinResult::Failed("the computer did not answer".to_string()),
    };
    if let Ok(error) = serde_json::from_slice::<HostError>(&bytes) {
        return JoinResult::Decided(error.error);
    }
    let host_preface: HostPreface = match serde_json::from_slice(&bytes) {
        Ok(preface) => preface,
        Err(_) => return JoinResult::Failed("malformed computer answer".to_string()),
    };
    if host_preface.invitation.as_deref() != Some(invitation.id().to_hex().as_str()) {
        return JoinResult::Decided(
            "the computer answered with a different invitation".to_string(),
        );
    }
    let config = SessionConfig::new(*invitation.host_public_key())
        .with_remote_static_key(invitation.host_static_key());
    let mut session = match connect(identity, keys, &config, stream) {
        Ok(session) => session,
        Err(TransportError::IdentityMismatch) => {
            return JoinResult::Decided(
                "the computer's key does not match the invitation".to_string(),
            );
        }
        Err(error) => return JoinResult::Failed(format!("handshake failed: {error}")),
    };
    {
        let mut guard = state.lock().unwrap();
        guard.phrase = Some(session.phrase().to_string());
        guard.phase = LINK_PHASE_PHRASE.to_string();
    }
    let proof = seal_proof(invitation.pairing_secret(), session.handshake_hash());
    let message = SessionMessage {
        r#type: "pair".to_string(),
        name: Some(name.to_string()),
        proof: Some(hex_encode(&proof)),
    };
    if session
        .send(&serde_json::to_vec(&message).unwrap_or_default())
        .is_err()
    {
        return JoinResult::Failed("cannot send the pair message".to_string());
    }
    let mut buffer = Vec::new();
    if session.recv(&mut buffer).is_err() {
        return JoinResult::Failed("the computer did not answer".to_string());
    }
    let outcome: SessionOutcome = match serde_json::from_slice(&buffer) {
        Ok(outcome) => outcome,
        Err(_) => return JoinResult::Failed("malformed computer answer".to_string()),
    };
    match outcome.r#type.as_str() {
        "approved" => JoinResult::Linked(LinkCard {
            device_id: DeviceId::from_public_key(invitation.host_public_key().as_bytes())
                .to_string(),
            public_key: hex_encode(invitation.host_public_key().as_bytes()),
            static_key: hex_encode(session.peer_static_key()),
            name: invitation.display_name().to_string(),
            addr: addr.to_string(),
        }),
        "denied" => JoinResult::Decided(
            outcome
                .reason
                .unwrap_or_else(|| "the computer refused the link".to_string()),
        ),
        other => JoinResult::Decided(format!("unexpected answer: {other}")),
    }
}

/// Refuse a claim before the handshake with one generic message, no oracle.
fn refuse(stream: &mut Link, reason: &str) {
    let error = HostError {
        v: PREFACE_VERSION,
        error: reason.to_string(),
    };
    let _ = write_preface(stream, &error);
}

/// The UI reason for a redeem failure.
fn redeem_reason(error: &RedeemError) -> String {
    match error {
        RedeemError::Cancelled => "invitation is unknown or was cancelled".to_string(),
        RedeemError::AlreadyRedeemed => "invitation was already redeemed".to_string(),
        RedeemError::Expired { .. } => "invitation expired".to_string(),
    }
}

/// Mark the link failed with a reason.
fn fail(state: &Arc<Mutex<LinkState>>, reason: &str) {
    let mut guard = state.lock().unwrap();
    guard.phase = LINK_PHASE_FAILED.to_string();
    guard.error = Some(reason.to_string());
}

/// Mark the join failed after every candidate was tried: the reason is the
/// last failure and `tried` records the routes the phone reached for, so the
/// failure panel can name them without parsing the error text (task rd57).
fn fail_join(state: &Arc<Mutex<LinkState>>, reason: &str, tried: &[SocketAddr]) {
    let mut guard = state.lock().unwrap();
    guard.phase = LINK_PHASE_FAILED.to_string();
    guard.error = Some(reason.to_string());
    guard.tried_addresses = tried.iter().map(ToString::to_string).collect();
}

/// Send one JSON outcome over the session, ignoring a broken pipe.
fn send_outcome(session: &mut Session<Link>, outcome: &SessionOutcome) {
    if let Ok(reply) = serde_json::to_vec(outcome) {
        let _ = session.send(&reply);
    }
}

/// Import one delivered bundle on the computer: added as Pending - never
/// approved, no grant (design section 08).
fn import_delivery(dir: &Path, raw: &[u8]) -> DeliveryOutcome {
    let mut computers = match Computers::open(dir) {
        Ok(computers) => computers,
        Err(error) => {
            return DeliveryOutcome {
                r#type: "rejected".to_string(),
                added: 0,
                already_present: 0,
                ready: 0,
                identity_changed: Vec::new(),
                detail: Some(error.to_string()),
            };
        }
    };
    match import_bundle(raw, &mut computers, &SystemClock) {
        Ok(summary) => DeliveryOutcome {
            r#type: "imported".to_string(),
            added: summary.added(),
            already_present: summary.already_present(),
            ready: summary.ready(),
            identity_changed: summary
                .identity_changed()
                .iter()
                .map(ToString::to_string)
                .collect(),
            detail: None,
        },
        Err(error) => DeliveryOutcome {
            r#type: "rejected".to_string(),
            added: 0,
            already_present: 0,
            ready: 0,
            identity_changed: Vec::new(),
            detail: Some(error.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_core::dualstack::Listeners;
    use rhydesk_core::iface::route_addresses;
    #[cfg(unix)]
    use rhydesk_core::protocol::{
        read_bounded, write_bounded, Hello, HelloAck, HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT,
    };
    #[cfg(unix)]
    use rhydesk_daemon::hub::DaemonHub;
    #[cfg(unix)]
    use rhydesk_directory::GrantStore;
    use rhydesk_directory::{Access, FixedClock};
    use rhydesk_invite::{seal, InvitationWords};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// The clock's reading at the start of the claim tests, so the deadline is
    /// a readable number and not the machine's time (issue #39 step 2).
    const BASE_SECS: u64 = 1_000_000;
    /// When the late host starts answering, in clock seconds.
    const LATE_HOST_SECS: u64 = 15;

    /// How long the tests wait for a link thread, bounded; never sleeps.
    const TEST_DEADLINE: Duration = Duration::from_secs(10);

    /// Hold the run lock across the link tests, tolerating a poison from an
    /// earlier failed test so one failure does not cascade into the next.
    fn run_lock() -> std::sync::MutexGuard<'static, ()> {
        RUN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-wallet-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Spin until `check` holds, bounded by [`TEST_DEADLINE`]; never sleeps.
    fn spin_until(label: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + TEST_DEADLINE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::yield_now();
        }
    }

    /// First-run a directory and issue a Quick invitation from its identity.
    fn issue_host_invitation(
        dir: &Path,
        name: &str,
        hints: Vec<EndpointHint>,
    ) -> (Identity, Invitation) {
        crate::api::complete_first_run_in(dir.to_path_buf(), name).unwrap();
        let (identity, mut static_secret) = Vault::new(dir).load().unwrap();
        let keys = StaticKeys::from_secret_bytes(static_secret);
        static_secret.zeroize();
        let invitation = InvitationBook::new()
            .issue(
                &identity,
                keys.public(),
                &MonotonicClock::new(),
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: name.to_string(),
                    hints,
                    expires_in_secs: MAX_EXPIRY_SECS,
                    permissions: Permissions::VIEW | Permissions::CONTROL,
                    mesh_invite: None,
                },
            )
            .unwrap();
        (identity, invitation)
    }

    fn file_request(path: &Path, device_ids: Option<Vec<String>>) -> WalletSendRequest {
        WalletSendRequest {
            device_ids,
            target_kind: TARGET_FILE.to_string(),
            target_device_id: None,
            target_path: Some(path.to_string_lossy().into_owned()),
        }
    }

    /// First-run a host directory, bind nothing and issue a Quick invitation
    /// whose hint is `addr`: the host the wallet's claim dials, with the book
    /// that holds it and the keys the host side needs (issue #39 step 2).
    fn issue_host_at(
        dir: &Path,
        name: &str,
        addr: SocketAddr,
    ) -> (Identity, StaticKeys, Invitation, InvitationBook) {
        crate::api::complete_first_run_in(dir.to_path_buf(), name).unwrap();
        let (identity, mut static_secret) = Vault::new(dir).load().unwrap();
        let keys = StaticKeys::from_secret_bytes(static_secret);
        static_secret.zeroize();
        let book = InvitationBook::new();
        let invitation = book
            .issue(
                &identity,
                keys.public(),
                &MonotonicClock::new(),
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: name.to_string(),
                    hints: vec![EndpointHint::new(
                        IpAddr::from(Ipv4Addr::LOCALHOST),
                        addr.port(),
                    )],
                    expires_in_secs: MAX_EXPIRY_SECS,
                    permissions: Permissions::VIEW | Permissions::CONTROL,
                    mesh_invite: None,
                },
            )
            .unwrap();
        (identity, keys, invitation, book)
    }

    /// One row's claim state, by device ID (issue #39 step 2).
    fn row_claim_state(dir: &Path, device_id: &str) -> String {
        wallet_list_in(dir)
            .unwrap()
            .into_iter()
            .find(|row| row.device_id == device_id)
            .map(|row| row.claim.state)
            .unwrap_or_default()
    }

    /// Issue #39 step 2: scanning a code never freezes the window. The add
    /// returns at once with the entry unpaired, and the row's claim says the
    /// host is not reachable yet.
    #[test]
    fn the_add_returns_at_once_when_the_host_never_answers() {
        let host_dir = temp_dir("quick-add-host");
        let phone_dir = temp_dir("quick-add-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let (host_identity, invitation) = issue_host_invitation(
            &host_dir,
            "Studio PC",
            vec![EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), 1)],
        );
        let qr_text = encode_qr(&invitation, &host_identity);

        // Nothing answers port 1, so every dial is refused at once and the
        // wait between attempts is a real one: the thread sleeps, it does not
        // spin while the test measures the add.
        let env = ClaimEnv::new(
            Arc::new(|| SystemClock.now_unix_secs()),
            Arc::new(|duration: Duration| std::thread::sleep(duration)),
            Arc::new(|_addr: SocketAddr| -> std::io::Result<Link> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "nothing answers",
                ))
            }),
        );

        let started = Instant::now();
        let added = wallet_add_qr_in_with(&phone_dir, &qr_text, None, env).unwrap();
        let elapsed = started.elapsed();
        assert!(!added.paired, "the add never waits for the host");
        assert!(
            elapsed < Duration::from_millis(200),
            "the add took {elapsed:?}; the window froze on the host"
        );

        let rows = wallet_list_in(&phone_dir).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_name, "Studio PC");
        // The claim's first attempt has failed, so the row asks for patience
        // and carries the invitation's window end as its deadline.
        spin_until("the row says the host is not reachable", || {
            row_claim_state(&phone_dir, &added.device_id) == CLAIM_STATE_RETRYING
        });
        let rows = wallet_list_in(&phone_dir).unwrap();
        assert_eq!(rows[0].claim.state, CLAIM_STATE_RETRYING);
        assert!(
            rows[0].claim.deadline_secs > SystemClock.now_unix_secs(),
            "the row carries no deadline for the app to count down"
        );

        cleanup(&host_dir);
        cleanup(&phone_dir);
    }

    /// Issue #39 step 2: the claim keeps trying while the invitation is good,
    /// so a host that appears later is paired without another scan. The clock
    /// moves only when the claim waits, so nothing sleeps here.
    #[test]
    fn a_host_that_appears_after_the_first_attempts_is_paired_without_another_scan() {
        let _lock = run_lock();
        let host_dir = temp_dir("late-host");
        let phone_dir = temp_dir("late-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The host listens on loopback and approves the proving claim at once.
        // Its dial is refused until the clock passes 15 s: the attempts at 0 s
        // and 10 s fail and the one at 20 s lands on it.
        let host = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = host.local_addr().unwrap();
        let (host_identity, host_keys, invitation, book) =
            issue_host_at(&host_dir, "Studio PC", addr);
        let qr_text = encode_qr(&invitation, &host_identity);

        let approval = Arc::new(ApprovalSlot {
            answer: Mutex::new(Some(LinkAnswer::Approved)),
            cv: Condvar::new(),
        });
        let host_state = Arc::new(Mutex::new(LinkState::default()));
        let host_cancel = Arc::new(AtomicBool::new(false));
        let host_dir_owned = host_dir.clone();
        std::thread::spawn(move || {
            for accepted in host.incoming() {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
                let peer = stream.peer_addr().unwrap_or(addr);
                stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
                let stream = rhydesk_transport::Link::tcp(stream);
                let result = handle_claim(
                    stream,
                    peer,
                    &host_identity,
                    &host_keys,
                    &book,
                    &MonotonicClock::new(),
                    &host_dir_owned,
                    &host_state,
                    &approval,
                    &host_cancel,
                    Instant::now() + Duration::from_secs(LINK_WINDOW_SECS),
                );
                if matches!(result, ClaimResult::Linked(_, _)) {
                    return;
                }
            }
        });

        let clock = Arc::new(FixedClock::new(BASE_SECS));
        let ticking = Arc::clone(&clock);
        let waiting = Arc::clone(&clock);
        let dialing = Arc::clone(&clock);
        let env = ClaimEnv::new(
            Arc::new(move || ticking.get()),
            Arc::new(move |duration: Duration| waiting.advance(duration.as_secs().max(1))),
            Arc::new(move |target: SocketAddr| -> std::io::Result<Link> {
                if dialing.get() < BASE_SECS + LATE_HOST_SECS {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::HostUnreachable,
                        "the host is not up yet",
                    ));
                }
                connect_bounded(target, Duration::from_secs(CLAIM_TIMEOUT_SECS))
            }),
        );

        let added = wallet_add_qr_in_with(&phone_dir, &qr_text, None, env).unwrap();
        assert!(!added.paired, "the add never waits for the host");

        spin_until("the late host is paired", || {
            row_claim_state(&phone_dir, &added.device_id) == CLAIM_STATE_READY
        });
        let rows = wallet_list_in(&phone_dir).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].claim.state, CLAIM_STATE_READY);
        assert_eq!(
            rows[0].claim.deadline_secs, 0,
            "a paired row shows no deadline"
        );
        assert!(
            Wallet::open(&phone_dir).unwrap().list()[0].is_paired(),
            "the entry carries a ticket without another scan"
        );
        assert!(
            clock.get() >= BASE_SECS + LATE_HOST_SECS,
            "the clock moved only through the claim's own waits"
        );

        cleanup(&host_dir);
        cleanup(&phone_dir);
    }

    #[test]
    fn wallet_add_from_qr_keeps_only_the_public_card() {
        let host_dir = temp_dir("add-host");
        let phone_dir = temp_dir("add-phone");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);
        let qr_text = encode_qr(&invitation, &host_identity);

        let added = wallet_add_qr_in(&phone_dir, &qr_text, None).unwrap();
        let rows = wallet_list_in(&phone_dir).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].device_id, added.device_id);
        assert_eq!(rows[0].display_name, "Studio PC");

        // The pairing secret never appears in the persisted wallet file.
        let secret_hex: String = invitation
            .pairing_secret()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let file_text = std::fs::read_to_string(phone_dir.join("wallet.json")).unwrap();
        assert!(!file_text.contains(&secret_hex));
        assert!(!file_text.contains(&secret_hex.to_uppercase()));

        cleanup(&host_dir);
        cleanup(&phone_dir);
    }

    #[test]
    fn wallet_add_rejects_an_oversized_file_before_parsing() {
        let dir = temp_dir("oversized-file");
        let path = dir.join("invite.txt");
        std::fs::write(&path, vec![b'a'; MAX_ENVELOPE_QR_TEXT + 1]).unwrap();
        let error = wallet_add_file_in(&dir, &path, None).unwrap_err();
        assert!(error.message.contains("over the"));
        cleanup(&dir);
    }

    #[test]
    fn wallet_rename_remove_and_wipe_go_through_the_store() {
        let host_dir = temp_dir("rename-host");
        let phone_dir = temp_dir("rename-phone");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);
        let qr_text = encode_qr(&invitation, &host_identity);
        let added = wallet_add_qr_in(&phone_dir, &qr_text, None).unwrap();

        rename_wallet_in(&phone_dir, &added.device_id, "Office PC").unwrap();
        let rows = wallet_list_in(&phone_dir).unwrap();
        assert_eq!(rows[0].display_name, "Office PC");

        remove_wallet_in(&phone_dir, &added.device_id).unwrap();
        assert!(wallet_list_in(&phone_dir).unwrap().is_empty());

        wallet_add_qr_in(&phone_dir, &qr_text, None).unwrap();
        wipe_wallet_in(&phone_dir).unwrap();
        assert!(wallet_list_in(&phone_dir).unwrap().is_empty());

        cleanup(&host_dir);
        cleanup(&phone_dir);
    }

    #[test]
    fn send_one_selected_and_all_follow_the_selection() {
        let host_a = temp_dir("send-host-a");
        let host_b = temp_dir("send-host-b");
        let phone_dir = temp_dir("send-phone");
        let bundle_dir = temp_dir("send-bundle");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let bundle_path = bundle_dir.join("bundle.bin");
        let (identity_a, invitation_a) = issue_host_invitation(&host_a, "Studio PC", vec![]);
        let (identity_b, invitation_b) = issue_host_invitation(&host_b, "Laptop", vec![]);
        let added_a =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation_a, &identity_a), None).unwrap();
        let added_b =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation_b, &identity_b), None).unwrap();

        let all = wallet_send_in(&phone_dir, &file_request(&bundle_path, None)).unwrap();
        assert_eq!(all.entry_count, 2);
        assert_eq!(all.delivered_to, TARGET_FILE);

        let one = wallet_send_in(
            &phone_dir,
            &file_request(&bundle_path, Some(vec![added_a.device_id.clone()])),
        )
        .unwrap();
        assert_eq!(one.entry_count, 1);

        let some = wallet_send_in(
            &phone_dir,
            &file_request(
                &bundle_path,
                Some(vec![added_a.device_id.clone(), added_b.device_id.clone()]),
            ),
        )
        .unwrap();
        assert_eq!(some.entry_count, 2);

        // An unknown device is refused, not silently dropped.
        let unknown = DeviceId::from_public_key(&[99; 32]).to_string();
        assert!(
            wallet_send_in(&phone_dir, &file_request(&bundle_path, Some(vec![unknown])),).is_err()
        );

        cleanup(&host_a);
        cleanup(&host_b);
        cleanup(&phone_dir);
        cleanup(&bundle_dir);
    }

    #[test]
    fn a_paired_entry_carries_a_ticket_and_the_import_counts_it_ready() {
        let host_dir = temp_dir("ticket-host");
        let phone_dir = temp_dir("ticket-phone");
        let computer_dir = temp_dir("ticket-computer");
        let bundle_dir = temp_dir("ticket-bundle");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let bundle_path = bundle_dir.join("bundle.bin");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);
        let added =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation, &host_identity), None).unwrap();
        assert!(!added.paired, "the invitation carries no reachable address");

        // Pair the entry directly, as the successful add-time claim would.
        let id = parse_device_id(&added.device_id).unwrap();
        Wallet::open(&phone_dir).unwrap().mark_paired(&id).unwrap();

        let sent = wallet_send_in(
            &phone_dir,
            &file_request(&bundle_path, Some(vec![added.device_id.clone()])),
        )
        .unwrap();
        assert_eq!(sent.entry_count, 1);

        let raw = std::fs::read(&bundle_path).unwrap();
        let mut computers = Computers::open(&computer_dir).unwrap();
        let summary = import_bundle(&raw, &mut computers, &SystemClock).unwrap();
        assert_eq!(summary.added(), 1);
        assert_eq!(summary.ready(), 1, "the paired entry carries a ticket");
        assert!(computers.get(&id).unwrap().ticket().is_some());

        cleanup(&host_dir);
        cleanup(&phone_dir);
        cleanup(&computer_dir);
        cleanup(&bundle_dir);
    }

    /// dp6 (issue #39's "12 words" row, which had no test): the typed twelve
    /// words open a protected invitation end to end. The controller types the
    /// host's words instead of scanning with a phone; the entry pairs and
    /// carries a ticket exactly like a scanned QR.
    #[test]
    fn typed_twelve_words_pair_a_protected_invitation_and_carry_a_ticket() {
        let host_dir = temp_dir("words-host");
        let phone_dir = temp_dir("words-phone");
        let computer_dir = temp_dir("words-computer");
        let bundle_dir = temp_dir("words-bundle");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let bundle_path = bundle_dir.join("bundle.bin");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);

        // What the host's words share prints (crates/rhydesk-cli/src/host.rs):
        // the sealed envelope QR and its fresh twelve words.
        let words = InvitationWords::generate();
        let sealed = seal(&invitation, &host_identity, &words);
        assert!(sealed.qr_text().starts_with(ENVELOPE_QR_PREFIX));

        let added =
            wallet_add_qr_in(&phone_dir, sealed.qr_text(), Some(&words.to_words())).unwrap();
        assert!(!added.paired, "the invitation carries no reachable address");

        // Pair the entry directly, as the successful add-time claim would.
        let id = parse_device_id(&added.device_id).unwrap();
        Wallet::open(&phone_dir).unwrap().mark_paired(&id).unwrap();

        let sent = wallet_send_in(
            &phone_dir,
            &file_request(&bundle_path, Some(vec![added.device_id.clone()])),
        )
        .unwrap();
        assert_eq!(sent.entry_count, 1);

        let raw = std::fs::read(&bundle_path).unwrap();
        let mut computers = Computers::open(&computer_dir).unwrap();
        let summary = import_bundle(&raw, &mut computers, &SystemClock).unwrap();
        assert_eq!(summary.added(), 1);
        assert_eq!(summary.ready(), 1, "the paired entry carries a ticket");
        assert!(computers.get(&id).unwrap().ticket().is_some());

        cleanup(&host_dir);
        cleanup(&phone_dir);
        cleanup(&computer_dir);
        cleanup(&bundle_dir);
    }

    /// Issue #39 step 1: the host is unreachable when the ticket is signed, so
    /// the ticket carries no mesh block and the phone says the bundle works on
    /// the same network only.
    #[test]
    fn an_unreachable_host_sends_the_bundle_without_a_mesh_block() {
        let host_dir = temp_dir("nomesh-host");
        let phone_dir = temp_dir("nomesh-phone");
        let computer_dir = temp_dir("nomesh-computer");
        let bundle_dir = temp_dir("nomesh-bundle");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let bundle_path = bundle_dir.join("bundle.bin");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);
        let added =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation, &host_identity), None).unwrap();
        let id = parse_device_id(&added.device_id).unwrap();
        Wallet::open(&phone_dir).unwrap().mark_paired(&id).unwrap();

        let sent = wallet_send_in(
            &phone_dir,
            &file_request(&bundle_path, Some(vec![added.device_id.clone()])),
        )
        .unwrap();
        assert!(
            sent.same_network_only,
            "the host is unreachable, so the ticket carries no mesh block"
        );

        let raw = std::fs::read(&bundle_path).unwrap();
        let mut computers = Computers::open(&computer_dir).unwrap();
        import_bundle(&raw, &mut computers, &SystemClock).unwrap();
        let ticket = computers.get(&id).unwrap().ticket().unwrap().to_vec();
        assert!(
            Ticket::parse(&ticket).unwrap().mesh().is_none(),
            "the ticket carries a mesh block although the host never answered"
        );

        cleanup(&host_dir);
        cleanup(&phone_dir);
        cleanup(&computer_dir);
        cleanup(&bundle_dir);
    }

    /// The host UI the test's daemon uses: it approves every consent and keeps
    /// the strip, so a test reads the host's state instead of watching a screen.
    #[cfg(unix)]
    struct ApproveUi;

    #[cfg(unix)]
    impl rhydesk_daemon::ui::HostUi for ApproveUi {
        fn ask_consent(
            &self,
            _request: &rhydesk_daemon::consent::ConsentRequest,
        ) -> rhydesk_daemon::consent::ConsentDecision {
            rhydesk_daemon::consent::ConsentDecision::approved(ScopeFlags::from_flags([
                ScopeFlag::View,
                ScopeFlag::Control,
            ]))
        }

        fn show_strip(&self, _name: &str, _scope: &[String]) {}

        fn hide_strip(&self) {}
    }

    /// The owner's mesh the host's headscale commands run against (issue #39):
    /// a fake CLI that answers `users create` and `preauthkeys create` with a
    /// single-use key, the owner config, the host's mesh membership and the
    /// pointer the hub reads to find them.
    #[cfg(unix)]
    fn fake_headscale_owner(dir: &Path) -> PathBuf {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let owner = dir.join("owner");
        std::fs::create_dir_all(&owner).unwrap();
        std::fs::write(
            owner.join("config.yaml"),
            "server_url: \"https://owner.example:443\"\n",
        )
        .unwrap();
        std::fs::write(
            owner.join("mesh.json"),
            serde_json::to_vec(&serde_json::json!({
                "enabled": true,
                "server_url": "https://owner.example:443",
                "listen_addr": "0.0.0.0:8080",
                "headscale_version": rhydesk_mesh::HEADSCALE_VERSION,
            }))
            .unwrap(),
        )
        .unwrap();

        let binary = dir.join("fake-headscale");
        let mut file = std::fs::File::create(&binary).unwrap();
        file.write_all(
            b"#!/bin/sh\ncase \"$*\" in\n  *\"users create\"*) echo '{\"id\": 7, \"name\": \"phone\"}' ;;\n  *preauthkeys*) echo '{\"id\": 3, \"key\": \"nodekey-xyz\", \"reusable\": false}' ;;\nesac\n",
        )
        .unwrap();
        file.flush().unwrap();
        drop(file);
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        rhydesk_daemon::mesh::save(
            dir,
            &rhydesk_daemon::mesh::MeshMember {
                version: rhydesk_daemon::mesh::MESH_MEMBER_VERSION,
                login_server: "https://owner.example".to_string(),
                address: "100.64.0.7".to_string(),
                hostname: "Studio PC".to_string(),
            },
        )
        .unwrap();
        rhydesk_mesh::MeshOwnerPointer::save(
            dir,
            &rhydesk_mesh::MeshOwnerPointer {
                binary: binary.clone(),
                data_dir: owner,
            },
        )
        .unwrap();
        binary
    }

    /// Issue #39 step 1: the host is a real daemon on loopback, the phone is a
    /// wallet entry from its QR, and another computer holds the session. The
    /// phone still gets its mesh key - its request says "mesh key only", which
    /// the host serves without taking the session slot - so the ticket carries
    /// the mesh block and the phone does not say "works on the same network
    /// only", and the running session is untouched.
    #[cfg(unix)]
    #[test]
    fn a_reachable_host_answers_the_mesh_request_and_the_ticket_carries_the_key() {
        let host_dir = temp_dir("meshreq-host");
        let phone_dir = temp_dir("meshreq-phone");
        let computer_dir = temp_dir("meshreq-computer");
        let receive_dir = temp_dir("meshreq-receive");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        crate::api::complete_first_run_in(computer_dir.to_path_buf(), "Office PC").unwrap();
        crate::api::complete_first_run_in(host_dir.to_path_buf(), "Studio PC").unwrap();
        // Online mode: the host accepts connections, so a controller gets in.
        crate::api::set_incoming_enabled_in(&host_dir, true).unwrap();

        let (host_identity, mut host_secret) = Vault::new(&host_dir).load().unwrap();
        let host_keys = StaticKeys::from_secret_bytes(host_secret);
        host_secret.zeroize();
        let host_key = VerifyingKey::from_bytes(host_identity.public_key().as_bytes()).unwrap();

        // The real daemon, listening where the invitation says.
        let listener = DaemonHub::bind(0).unwrap();
        let host_addr = listener.local_addr().unwrap();
        let binary = fake_headscale_owner(&host_dir);
        let hub = DaemonHub::new_with_clock(
            host_identity.clone(),
            StaticKeys::from_secret_bytes(*host_keys.secret()),
            host_dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        let hub_for_thread = hub.clone();
        std::thread::spawn(move || {
            let source: Arc<dyn rhydesk_daemon::source::FrameSource> =
                Arc::new(rhydesk_daemon::source::NullFrameSource);
            let _ = hub_for_thread.run(
                listener,
                Arc::new(ApproveUi),
                source,
                Arc::new(rhydesk_daemon::source::NoopInputSink),
            );
        });

        // The invitation the phone scans carries the daemon's address, so the
        // wallet entry's hint is a route the phone can really dial.
        let invitation = InvitationBook::new()
            .issue(
                &host_identity,
                host_keys.public(),
                &MonotonicClock::new(),
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: "Studio PC".to_string(),
                    hints: vec![EndpointHint::new(
                        IpAddr::from([127, 0, 0, 1]),
                        host_addr.port(),
                    )],
                    expires_in_secs: MAX_EXPIRY_SECS,
                    permissions: Permissions::VIEW | Permissions::CONTROL,
                    mesh_invite: None,
                },
            )
            .unwrap();

        // The phone's own standing grant: a device paired directly by QR is
        // who may ask for a mesh key.
        let (phone_identity, mut phone_secret) = load_vault_identity(&phone_dir).unwrap();
        phone_secret.zeroize();
        let phone_key = VerifyingKey::from_bytes(phone_identity.public_key().as_bytes()).unwrap();
        GrantStore::open(&host_dir)
            .unwrap()
            .issue_standing(
                *host_identity.device_id(),
                *phone_identity.device_id(),
                "Pixel",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
                None,
            )
            .unwrap();

        // Another computer is connected and holds the one session slot.
        let (other_identity, mut other_secret) = load_vault_identity(&computer_dir).unwrap();
        let other_keys = StaticKeys::from_secret_bytes(other_secret);
        other_secret.zeroize();
        GrantStore::open(&host_dir)
            .unwrap()
            .issue_standing(
                *host_identity.device_id(),
                *other_identity.device_id(),
                "Office PC",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
                None,
            )
            .unwrap();
        let mut other_stream = std::net::TcpStream::connect(host_addr).unwrap();
        other_stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(other_identity.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        write_bounded(
            &mut other_stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack: HelloAck =
            serde_json::from_slice(&read_bounded(&mut other_stream, HELLO_MAX_BYTES).unwrap())
                .unwrap();
        assert!(ack.is_ok(), "the running computer must get in");
        let mut other_session = connect(
            &other_identity,
            &other_keys,
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            other_stream,
        )
        .unwrap();
        let mut request_message = vec![KIND_REQUEST];
        request_message.extend_from_slice(
            &serde_json::to_vec(&SessionRequest::new(&[
                "view".to_string(),
                "control".to_string(),
            ]))
            .unwrap(),
        );
        other_session.send(&request_message).unwrap();
        let mut buffer = Vec::new();
        let mut consented = false;
        while !consented {
            other_session.recv(&mut buffer).unwrap();
            match buffer[0] {
                KIND_CONSENT => consented = true,
                KIND_ENDPOINTS | KIND_OBSERVED => {}
                other => panic!("the running computer must be approved, got {other}"),
            }
        }
        assert!(consented, "the running computer is approved");
        assert_eq!(
            hub.active_device(),
            Some(*other_identity.device_id()),
            "the computer holds the session"
        );

        // The phone scans the host's QR and claims it.
        let added =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation, &host_identity), None).unwrap();
        let host_id = parse_device_id(&added.device_id).unwrap();
        Wallet::open(&phone_dir)
            .unwrap()
            .mark_paired(&host_id)
            .unwrap();

        // The computer that receives the bundle, and its keys.
        let computer_id = DeviceId::from_public_key(other_identity.public_key().as_bytes());
        let computer_public_hex = hex_encode(other_identity.public_key().as_bytes());
        let computer_static_hex = hex_encode(other_keys.public());
        let computer_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let computer_addr = computer_listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let other_for_delivery = other_identity.clone();
        let computer_thread = std::thread::spawn(move || {
            let (stream, _) = computer_listener.accept().unwrap();
            let mut session = accept(
                &other_for_delivery,
                &other_keys,
                &SessionConfig::new(phone_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            received_clone.lock().unwrap().extend_from_slice(&buffer);
            let outcome = DeliveryOutcome {
                r#type: "imported".to_string(),
                added: 1,
                already_present: 0,
                ready: 1,
                identity_changed: Vec::new(),
                detail: None,
            };
            session
                .send(&serde_json::to_vec(&outcome).unwrap())
                .unwrap();
            let _ = session.close();
        });

        save_link_card(
            &phone_dir,
            LinkCard {
                device_id: computer_id.to_string(),
                public_key: computer_public_hex,
                static_key: computer_static_hex,
                name: "Office PC".to_string(),
                addr: computer_addr.to_string(),
            },
        )
        .unwrap();

        let sent = wallet_send_in(
            &phone_dir,
            &WalletSendRequest {
                device_ids: Some(vec![added.device_id.clone()]),
                target_kind: TARGET_COMPUTER.to_string(),
                target_device_id: Some(computer_id.to_string()),
                target_path: None,
            },
        )
        .unwrap();
        assert!(
            !sent.same_network_only,
            "the host answered the mesh request, so the ticket carries the mesh block"
        );
        assert_eq!(sent.delivered_to, TARGET_COMPUTER);
        assert_eq!(
            hub.active_device(),
            Some(*other_identity.device_id()),
            "the phone's key request did not take the session slot"
        );

        computer_thread.join().unwrap();

        // The delivered bundle's ticket carries the mesh block the host's own
        // headscale issued.
        let raw = received.lock().unwrap().clone();
        let mut computers = Computers::open(&receive_dir).unwrap();
        import_bundle(&raw, &mut computers, &SystemClock).unwrap();
        let ticket = computers.get(&host_id).unwrap().ticket().unwrap().to_vec();
        let parsed = Ticket::parse(&ticket).unwrap();
        let mesh = parsed.mesh().expect("the ticket carries a mesh block");
        assert_eq!(mesh.login_server, "https://owner.example");
        assert_eq!(mesh.auth_key, "nodekey-xyz");
        assert_eq!(mesh.host_addr.to_string(), "100.64.0.7");

        drop(other_session);
        cleanup(&host_dir);
        cleanup(&phone_dir);
        cleanup(&computer_dir);
        cleanup(&receive_dir);
    }

    #[test]
    fn importing_a_delivered_bundle_adds_pending_desktops_with_no_grant() {
        let host_dir = temp_dir("import-host");
        let phone_dir = temp_dir("import-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();
        let computer_dir = temp_dir("import-computer");
        let bundle_dir = temp_dir("import-bundle");
        let bundle_path = bundle_dir.join("bundle.bin");
        let (host_identity, invitation) = issue_host_invitation(&host_dir, "Studio PC", vec![]);
        let added =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation, &host_identity), None).unwrap();

        let sent = wallet_send_in(
            &phone_dir,
            &file_request(&bundle_path, Some(vec![added.device_id.clone()])),
        )
        .unwrap();
        assert_eq!(sent.entry_count, 1);
        assert!(bundle_path.exists());

        let info = wallet_import_file_in(&computer_dir, &bundle_path).unwrap();
        assert_eq!(info.added, 1);

        // The desktop is in the computer's list, with no grant: Pending.
        let device_id = parse_device_id(&added.device_id).unwrap();
        let computers = Computers::open(&computer_dir).unwrap();
        assert!(computers.get(&device_id).is_some());
        let access = Access::open(&computer_dir).unwrap();
        assert!(access.list().is_empty());

        // A replay of the same bundle is refused.
        assert!(wallet_import_file_in(&computer_dir, &bundle_path).is_err());

        cleanup(&host_dir);
        cleanup(&phone_dir);
        cleanup(&computer_dir);
        cleanup(&bundle_dir);
    }

    #[test]
    fn the_link_payload_guard_refuses_what_one_frame_cannot_carry() {
        assert!(link_payload_fits(MAX_PAYLOAD_BYTES));
        assert!(!link_payload_fits(MAX_PAYLOAD_BYTES + 1));
    }

    #[test]
    fn the_link_invitation_carries_no_permissions_and_a_derived_code() {
        let _lock = run_lock();
        let dir = temp_dir("link-invite");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Studio PC").unwrap();
        let listener = Listeners::from(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let hints = vec![EndpointHint::new(
            IpAddr::from(Ipv4Addr::LOCALHOST),
            addr.port(),
        )];
        let state = start_link_in(&dir, listener, hints).unwrap();

        // The QR decodes to an invitation with no permissions: the link
        // delivers invitations only and grants nothing.
        let qr_text = state.qr_text.clone().unwrap();
        let invitation = decode_qr(&qr_text).unwrap();
        assert_eq!(invitation.permissions(), Permissions::NONE);
        assert_eq!(invitation.permissions().as_bits(), 0);

        // The temporary code is the first eight hex characters of the ID.
        assert_eq!(
            state.code.as_deref(),
            Some(invitation.id().to_hex()[..8].to_uppercase().as_str())
        );
        assert_eq!(state.phase, LINK_PHASE_WAITING);

        wallet_link_cancel().unwrap();
        cleanup(&dir);
    }

    /// Task rk11 step 5 (rz2b rejection): `wallet_link_start` carries the same
    /// explicit dual-stack listener as the daemon's and the CLI's - one IPv6
    /// socket with `IPV6_V6ONLY` off, or the two-listener fallback - so a dial
    /// on either stack reaches the same link port.
    #[test]
    fn the_wallet_link_listener_answers_a_dial_on_each_stack() {
        let _lock = run_lock();
        let dir = temp_dir("link-dualstack");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Studio PC").unwrap();
        machine::set_data_dir_override(Some(dir.to_path_buf()));
        let state = wallet_link_start().unwrap();
        let invitation = decode_qr(state.qr_text.as_deref().unwrap()).unwrap();
        let port = invitation
            .hints()
            .first()
            .map(|hint| hint.port())
            .expect("the link QR carries an endpoint hint with the listener port");
        // The IPv4 dial lands on the dual-stack listener's port: the "::"
        // socket carries IPV6_V6ONLY off, so 127.0.0.1 arrives as a mapped
        // address on Linux and Windows alike.
        let v4 = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        drop(v4);
        // The IPv6 dial reaches the same port on the same listener (task rz2b:
        // every listener answers both stacks), which an IPv4-only bind never
        // does.
        let v6 = std::net::TcpStream::connect((Ipv6Addr::LOCALHOST, port)).unwrap();
        drop(v6);
        wallet_link_cancel().unwrap();
        machine::set_data_dir_override(None);
        cleanup(&dir);
    }

    #[test]
    fn the_full_link_round_trip_links_the_phone_and_delivers_a_bundle() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("link-desktop");
        let computer_dir = temp_dir("link-computer");
        let phone_dir = temp_dir("link-phone");
        crate::api::complete_first_run_in(computer_dir.to_path_buf(), "Office PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The phone's wallet holds the desktop's public card.
        let (desktop_identity, invitation) = issue_host_invitation(
            &desktop_dir,
            "Studio PC",
            vec![EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), 4444)],
        );
        let added =
            wallet_add_qr_in(&phone_dir, &encode_qr(&invitation, &desktop_identity), None).unwrap();

        // The computer starts the link on loopback with an explicit hint.
        let listener = Listeners::from(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let hints = vec![EndpointHint::new(
            IpAddr::from(Ipv4Addr::LOCALHOST),
            addr.port(),
        )];
        let state = start_link_in(&computer_dir, listener, hints).unwrap();
        assert_eq!(state.phase, LINK_PHASE_WAITING);
        let link_qr = state.qr_text.clone().unwrap();

        // The phone joins.
        let join = join_link_in(&phone_dir, &link_qr, None).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);

        // Both devices reach the phrase phase with the same phrase; the
        // computer also knows the phone's name once the pair message lands.
        spin_until("both devices show the phrase", || {
            let host = link_status();
            host.phase == LINK_PHASE_PHRASE
                && host.peer_name.is_some()
                && join_status().phase == LINK_PHASE_PHRASE
        });
        let host = link_status();
        let phone = join_status();
        assert_eq!(host.phrase, phone.phrase);
        assert!(host.phrase.is_some());
        assert_eq!(host.peer_name.as_deref(), Some("Pixel"));

        // The computer approves; both reach linked.
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        let target = join_status().host_device_id.unwrap();
        let qr = encode_qr(&invitation, &desktop_identity);
        assert!(forward_in(&phone_dir, &target, "invalid").is_err());
        forward_in(&phone_dir, &target, &qr).unwrap();
        assert_eq!(link_status().pending_host.as_deref(), Some("Studio PC"));
        assert_eq!(link_status().pending_invitation.as_ref(), Some(&qr));
        assert!(Access::open(&computer_dir).unwrap().list().is_empty());
        assert!(forward_in(&phone_dir, &target, &qr).is_err());

        // The phone delivers its bundle to the linked computer.
        let sent = wallet_send_in(
            &phone_dir,
            &WalletSendRequest {
                device_ids: None,
                target_kind: TARGET_COMPUTER.to_string(),
                target_device_id: None,
                target_path: None,
            },
        )
        .unwrap();
        assert_eq!(sent.entry_count, 1);
        assert_eq!(sent.delivered_to, TARGET_COMPUTER);

        // The computer imported it as Pending: in the list, no grant.
        spin_until("the bundle is imported", || {
            link_status().last_delivery.is_some()
        });
        let delivery = link_status().last_delivery.unwrap();
        assert_eq!(delivery.added, 1);
        let device_id = parse_device_id(&added.device_id).unwrap();
        let computers = Computers::open(&computer_dir).unwrap();
        assert!(computers.get(&device_id).is_some());
        let access = Access::open(&computer_dir).unwrap();
        assert!(access.list().is_empty());

        // Cancelling ends the link: the state is idle again.
        wallet_link_cancel().unwrap();
        assert_eq!(link_status().phase, LINK_PHASE_IDLE);
        cleanup(&desktop_dir);
        cleanup(&computer_dir);
        cleanup(&phone_dir);
    }

    /// Issue #39 step 2: a phone linked to a computer by a Quick Share QR
    /// (view, control, clipboard - never empty permissions) keeps the host's
    /// device id, so the handoff button can name the host and pass the
    /// computer on. The old gate kept it only for a Wallet link, which hid
    /// the button for exactly the QR a person scans.
    #[test]
    fn a_quick_share_qr_link_keeps_the_host_device_id_for_the_handoff() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("handoff-desktop");
        let phone_dir = temp_dir("handoff-phone");
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        let (desktop_identity, invitation) = issue_host_invitation(
            &desktop_dir,
            "Studio PC",
            vec![EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), 4444)],
        );
        let qr = encode_qr(&invitation, &desktop_identity);
        let join = join_link_in(&phone_dir, &qr, None).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);

        let host_device_id = join_status().host_device_id;
        assert!(
            host_device_id.is_some(),
            "a Quick Share QR link must keep the host's device id for the handoff"
        );
        assert_eq!(
            host_device_id.as_deref(),
            Some(desktop_identity.device_id().to_string().as_str())
        );
        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Design 04: a linked computer is recorded in the directory, with the
    /// address it answered on, so the ordinary connect flow can reach it.
    #[test]
    fn a_linked_computer_is_recorded_in_the_directory_with_its_route() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("link-directory-desktop");
        let phone_dir = temp_dir("link-directory-phone");
        crate::api::complete_first_run_in(desktop_dir.to_path_buf(), "Studio PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        let listener = Listeners::from(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let hints = vec![EndpointHint::new(
            IpAddr::from(Ipv4Addr::LOCALHOST),
            addr.port(),
        )];
        let state = start_link_in(&desktop_dir, listener, hints).unwrap();
        assert_eq!(state.phase, LINK_PHASE_WAITING);
        let link_qr = state.qr_text.clone().unwrap();

        let join = join_link_in(&phone_dir, &link_qr, None).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        let (desktop_identity, _) = load_vault_identity(&desktop_dir).unwrap();
        let device_id = desktop_identity.device_id();
        let computers = Computers::open(&phone_dir).unwrap();
        let record = computers.get(device_id).unwrap();
        assert_eq!(record.alias(), "Studio PC");
        // A loopback link answered on the daemon itself, so the route is the
        // computer's address at the port that answered, not DEFAULT_PORT.
        assert_eq!(record.routes(), [addr.to_string()].as_slice());
        assert!(record.last_authenticated().is_some());
        assert!(computers.connectable(device_id).is_ok());

        // Re-linking the same computer refreshes its route instead of failing.
        let card = LinkCard {
            device_id: device_id.to_string(),
            public_key: hex_encode(desktop_identity.public_key().as_bytes()),
            static_key: hex_encode(record.static_key()),
            name: "Studio PC".to_string(),
            addr: "10.0.0.5:9999".to_string(),
        };
        save_linked_computer(&phone_dir, &card, &[]).unwrap();
        let computers = Computers::open(&phone_dir).unwrap();
        let refreshed = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 5), rhydesk_core::DEFAULT_PORT));
        assert_eq!(
            computers.get(device_id).unwrap().routes()[0],
            refreshed.to_string()
        );

        // A different static key is not a route refresh.
        let changed = LinkCard {
            static_key: hex_encode(&[5u8; 32]),
            ..card
        };
        assert!(save_linked_computer(&phone_dir, &changed, &[]).is_err());
        let blocked = Computers::open(&phone_dir).unwrap();
        assert!(blocked.get(device_id).unwrap().is_identity_changed());
        assert_eq!(
            blocked.get(device_id).unwrap().static_key(),
            record.static_key()
        );

        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Task rd57, issue #26: the phone's QR carries the LAN and the mesh
    /// address. A phone away from home blackholes the LAN hint — the join
    /// must not wait out that candidate's 5 s connect timeout before the
    /// mesh one is dialled.
    #[test]
    fn an_unreachable_lan_address_never_blocks_the_mesh_candidate() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("race-desktop");
        let phone_dir = temp_dir("race-phone");
        crate::api::complete_first_run_in(desktop_dir.to_path_buf(), "Studio PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The host listens on every interface, so the phone can reach it on
        // the mesh address as well as on loopback.
        let listener = Listeners::from(TcpListener::bind("0.0.0.0:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();

        // The QR lists the LAN hint first, as a real host's getifaddrs order
        // does, then the mesh one. 192.0.2.1 is TEST-NET-1: it has the default
        // route and nothing answers past the router, so the connect hangs —
        // the blackhole a phone away from home meets. The mesh address is the
        // host's own 100.64.x.x address (the 100.100.100.100 probe yields it
        // on a tailnet-joined host); without a tailnet the loopback stands in,
        // and the race is what the test is really about.
        let mesh_addr = route_addresses()
            .into_iter()
            .find(|addr| match addr {
                IpAddr::V4(v4) => v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]),
                IpAddr::V6(_) => false,
            })
            .unwrap_or_else(|| IpAddr::from(Ipv4Addr::LOCALHOST));
        let hints = vec![
            EndpointHint::new(IpAddr::from(Ipv4Addr::new(192, 0, 2, 1)), addr.port()),
            EndpointHint::new(mesh_addr, addr.port()),
        ];
        let state = start_link_in(&desktop_dir, listener, hints).unwrap();
        let link_qr = state.qr_text.clone().unwrap();

        let started = Instant::now();
        let join = join_link_in(&phone_dir, &link_qr, None).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes over the mesh", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });
        let elapsed = started.elapsed();

        // The reachable candidate wins the race in milliseconds; the
        // unreachable LAN address never blocks it for more than ~2 s.
        assert!(
            elapsed < Duration::from_secs(2),
            "the join took {elapsed:?}; the unreachable LAN address blocked the mesh candidate"
        );
        wallet_link_cancel().unwrap();
        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Task rd57, issue #26: a QR carrying the LAN and the mesh address, a
    /// phone with no LAN reach. The injected dialer records every address the
    /// join dials: the mesh address must be dialled, not skipped because the
    /// LAN hint comes first or because it is unreachable.
    #[test]
    fn a_phone_without_lan_reach_dials_the_mesh_address() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("mesh-dial-desktop");
        let phone_dir = temp_dir("mesh-dial-phone");
        crate::api::complete_first_run_in(desktop_dir.to_path_buf(), "Studio PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        let listener = Listeners::from(TcpListener::bind("0.0.0.0:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let mesh_addr = route_addresses()
            .into_iter()
            .find(|addr| match addr {
                IpAddr::V4(v4) => v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]),
                IpAddr::V6(_) => false,
            })
            .unwrap_or_else(|| IpAddr::from(Ipv4Addr::LOCALHOST));
        let mesh_endpoint = SocketAddr::from((mesh_addr, addr.port()));
        let lan = IpAddr::from(Ipv4Addr::new(192, 0, 2, 1));
        let hints = vec![
            EndpointHint::new(lan, addr.port()),
            EndpointHint::new(mesh_addr, addr.port()),
        ];
        let state = start_link_in(&desktop_dir, listener, hints).unwrap();
        let link_qr = state.qr_text.clone().unwrap();

        // The dialer records every address the join dials. The LAN hint is a
        // blackhole for a phone away from home, so it is refused at once here;
        // the mesh hint is dialled for real against the host's listener.
        let dialed = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&dialed);
        let join = join_link_in_with(&phone_dir, &link_qr, None, move |addr| {
            recorder.lock().unwrap().push(addr);
            if addr.ip() == lan {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "no route to the LAN address from here",
                ));
            }
            connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
        })
        .unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes over the mesh", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        assert!(
            dialed.lock().unwrap().contains(&mesh_endpoint),
            "the mesh address {mesh_endpoint} was never dialled"
        );
        wallet_link_cancel().unwrap();
        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Task rd57: when the candidate that won the race answers but the pairing
    /// flow does not complete, the join falls back to the remaining candidates
    /// one by one - the old "try the next route" behaviour, kept.
    #[test]
    fn a_candidate_that_dead_ends_falls_back_to_the_next() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("fallback-desktop");
        let phone_dir = temp_dir("fallback-phone");
        crate::api::complete_first_run_in(desktop_dir.to_path_buf(), "Studio PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        // The real host the phone must end up linked to.
        let host = Listeners::from(TcpListener::bind("127.0.0.1:0").unwrap()).unwrap();
        let host_addr = host.local_addr().unwrap();

        // A dead end: it accepts the TCP connect and closes at once, so a
        // candidate landing on it wins the race but the pairing flow fails.
        let dead_end = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_end_addr = dead_end.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in dead_end.incoming() {
                drop(stream);
            }
        });

        // The QR lists the dead end first; the real host second.
        let hints = vec![
            EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), dead_end_addr.port()),
            EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), host_addr.port()),
        ];
        let state = start_link_in(&desktop_dir, host, hints).unwrap();
        let link_qr = state.qr_text.clone().unwrap();

        // The dead end connects at once and wins the race; the real host is
        // dialled a beat later so the fallback is what completes the join.
        let dead_end_port = dead_end_addr.port();
        let join = join_link_in_with(&phone_dir, &link_qr, None, move |addr| {
            if addr.port() == dead_end_port {
                connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
            } else {
                std::thread::sleep(Duration::from_millis(100));
                connect_bounded(addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
            }
        })
        .unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes through the fallback", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });
        wallet_link_cancel().unwrap();
        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Task rd57: a linked computer keeps every address its QR carried, not
    /// just the one the join dialled, so a later connect can retry them all -
    /// the route that worked last first.
    #[test]
    fn a_linked_computer_remembers_every_address_its_qr_carried() {
        let _lock = run_lock();
        let desktop_dir = temp_dir("routes-desktop");
        let phone_dir = temp_dir("routes-phone");
        crate::api::complete_first_run_in(desktop_dir.to_path_buf(), "Studio PC").unwrap();
        crate::api::complete_first_run_in(phone_dir.to_path_buf(), "Pixel").unwrap();

        let listener = Listeners::from(TcpListener::bind("0.0.0.0:0").unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        // The QR carries a dead LAN hint and the reachable one; the race
        // dials both and the reachable one answers.
        let hints = vec![
            EndpointHint::new(IpAddr::from(Ipv4Addr::new(192, 0, 2, 1)), addr.port()),
            EndpointHint::new(IpAddr::from(Ipv4Addr::LOCALHOST), addr.port()),
        ];
        let state = start_link_in(&desktop_dir, listener, hints).unwrap();
        let link_qr = state.qr_text.clone().unwrap();

        let join = join_link_in(&phone_dir, &link_qr, None).unwrap();
        assert_eq!(join.phase, LINK_PHASE_WAITING);
        spin_until("both devices show the phrase", || {
            link_status().phase == LINK_PHASE_PHRASE && join_status().phase == LINK_PHASE_PHRASE
        });
        wallet_link_approve("yes").unwrap();
        spin_until("the link completes", || {
            link_status().phase == LINK_PHASE_LINKED && join_status().phase == LINK_PHASE_LINKED
        });

        // The phone's directory holds both addresses, the one that answered
        // first: the loopback one at the port that answered, the LAN one at the
        // session service port.
        let (desktop_identity, _) = load_vault_identity(&desktop_dir).unwrap();
        let computers = Computers::open(&phone_dir).unwrap();
        let record = computers.get(desktop_identity.device_id()).unwrap();
        let loopback_service = SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port()));
        let lan_service =
            SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), rhydesk_core::DEFAULT_PORT));
        assert_eq!(record.routes()[0], loopback_service.to_string());
        assert!(record.routes().contains(&lan_service.to_string()));
        wallet_link_cancel().unwrap();
        cleanup(&desktop_dir);
        cleanup(&phone_dir);
    }

    /// Design 04: a record whose key differs from the linked card's key is
    /// never overwritten silently; the link is refused.
    #[test]
    fn a_changed_identity_is_not_overwritten_by_a_link() {
        let dir = temp_dir("link-identity-change");
        let old_key = [7u8; 32];
        let new_key = [9u8; 32];
        let device_id = DeviceId::from_public_key(&old_key);
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                old_key,
                [4u8; 32],
                "Old PC",
                "Old PC",
                Platform::Unknown,
            ))
            .unwrap();
        drop(computers);

        // The card claims the same device ID with a different public key.
        let card = LinkCard {
            device_id: device_id.to_string(),
            public_key: hex_encode(&new_key),
            static_key: hex_encode(&[5u8; 32]),
            name: "New PC".to_string(),
            addr: "127.0.0.1:9999".to_string(),
        };
        let error = save_linked_computer(&dir, &card, &[]).unwrap_err();
        assert!(error.message.contains("identity changed"));

        let computers = Computers::open(&dir).unwrap();
        let record = computers.get(&device_id).unwrap();
        assert_eq!(record.public_key(), &old_key);
        assert_eq!(record.alias(), "Old PC");
        cleanup(&dir);
    }
}
