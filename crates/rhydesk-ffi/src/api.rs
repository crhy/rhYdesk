//! The exported bridge functions (task rd14). Every function is a thin
//! wrapper over the existing crates: the directory lists, the status words,
//! the invitation issue, the identity vault and the `rhydesk`/`rhydeskd`
//! binaries. Nothing here implements a parallel protocol or storage.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use flutter_rust_bridge::frb;
use rhydesk_daemon::hub::DEFAULT_PORT;
use rhydesk_directory::{Computers, GrantStore, PeerRecord, ScopeFlag, TicketEpoch};
use rhydesk_identity::{Identity, Vault, VaultError};
use rhydesk_invite::{
    encode_qr, seal, EndpointHint, InvitationBook, InvitationWords, IssueSpec, Mode,
    MonotonicClock, Permissions, MAX_EXPIRY_SECS,
};
use rhydesk_mesh::{
    cancel_phone_key, mesh_owner_for_invite, phone_nodes, revoke_phone_node, HEADSCALE_SHA256,
};
use rhydesk_status::{Path as StatusPath, Status, ONLINE_WINDOW};
use rhydesk_transport::StaticKeys;
use zeroize::Zeroize;

use crate::machine::{self, MachineConfig};
use crate::session::SessionState;
use crate::spawn;

/// An error shown to the user; the message is already human-readable.
#[derive(Debug)]
pub struct FfiError {
    /// The message the UI shows.
    pub message: String,
}

impl FfiError {
    /// Wrap any displayable error into the UI error.
    pub fn new<E: std::fmt::Display>(error: E) -> Self {
        Self {
            message: error.to_string(),
        }
    }
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FfiError {}

/// This machine, as the bottom strip shows it.
#[derive(Clone, Debug)]
pub struct MachineInfo {
    /// The pinned device ID (base32 groups).
    pub device_id: String,
    /// The short fingerprint shown beside duplicate names.
    pub fingerprint: String,
    /// The display name asked at first run.
    pub display_name: String,
    /// The incoming policy: connections start disabled.
    pub incoming_enabled: bool,
    /// Whether the user switched incoming off by hand (task rn2): showing a
    /// code opens the way by itself unless the hand was deliberate, in which
    /// case the share window asks once in friendly words.
    pub incoming_off_by_user: bool,
    /// The theme word: "system", "light" or "dark".
    pub theme: String,
    /// Whether the host announces connected sessions on the desktop (task
    /// rd44): the host user's setting, default On.
    pub notify_connected: bool,
}

/// One row of the Computers list (design 01).
#[derive(Clone, Debug)]
pub struct ComputerRow {
    /// The pinned device ID.
    pub device_id: String,
    /// The short fingerprint.
    pub fingerprint: String,
    /// The local alias.
    pub alias: String,
    /// The name the peer advertises.
    pub advertised_name: String,
    /// The verified platform word.
    pub platform: String,
    /// Pinned favorites sort first.
    pub pinned: bool,
    /// Remembered routes.
    pub routes: Vec<String>,
    /// Unix seconds of the last authenticated contact, if any.
    pub last_authenticated_secs: Option<u32>,
    /// The identity changed and blocks reconnection.
    pub identity_changed: bool,
    /// The status word from [`rhydesk_status`].
    pub status: String,
    /// The hint under the word ("No direct route from here.").
    pub status_hint: Option<String>,
    /// What this computer runs (issue #5), one word per field:
    /// `os:distro:like,like` ("linux:spaced:debian"). `None` for a computer that
    /// has not said yet: the list shows the plain monitor.
    pub system: Option<String>,
}

/// One row of the Access tab: who can connect here (design 06).
#[derive(Clone, Debug)]
pub struct AccessRow {
    /// The device the grant allows.
    pub subject: String,
    /// The client's name at approval time.
    pub subject_name: String,
    /// The short fingerprint of the subject.
    pub fingerprint: String,
    /// The allowed capabilities: View, Control, Clipboard.
    pub scopes: Vec<String>,
    /// Unix seconds of expiry, `None` when it does not expire.
    pub expires_at_secs: Option<u32>,
    /// Revoked grants close sessions at once.
    pub revoked: bool,
    /// End of the unattended window in Unix seconds, `None` when the device
    /// is asked for every session (design 06, issue #16).
    pub unattended_until_secs: Option<u32>,
    /// The phone that passed this grant on (issue #39): its device ID when
    /// the grant came from the phone's wallet, `None` for a direct pairing.
    pub via: Option<String>,
}

/// One phone that joined the owner's mesh (task rd58c): a row of the host UI's
/// joined-phone list, each with its Revoke. Public values only - the phone's
/// preauth key never rides here; only its node, which [`revoke_mesh_phone`]
/// expires.
#[derive(Clone, Debug)]
pub struct MeshPhoneRow {
    /// The phone's tagged mesh user name (`phone-<random>`).
    pub username: String,
    /// The node's id, which [`revoke_mesh_phone`] expires.
    pub node_id: u64,
    /// The node's hostname as Headscale reports it.
    pub hostname: String,
}

/// This device's mesh state for the phone's Settings screen (task rd58b):
/// the join flow's progress and, once joined, this phone's own 100.64
/// address. Public values only - the record behind it never holds a key.
#[derive(Clone, Debug)]
pub struct MeshStatus {
    /// One of "not joined", "connecting" or "joined".
    pub phase: String,
    /// This phone's own 100.64 mesh address, `None` until it is joined.
    pub address: Option<String>,
}

/// A fresh invitation for "Share this computer" (design 03).
#[derive(Clone, Debug)]
pub struct InvitationInfo {
    /// This machine's device ID.
    pub device_id: String,
    /// The host display name the peer sees.
    pub display_name: String,
    /// The QR text: an invitation, or a protected envelope.
    pub qr_text: String,
    /// The twelve words, only for a protected invitation.
    pub words: Option<String>,
    /// Seconds until the invitation expires (five minutes).
    pub expires_in_secs: u16,
}

/// Whether the host daemon this app started is alive.
#[derive(Clone, Debug)]
pub struct DaemonStatus {
    /// True while the started daemon process runs.
    pub running: bool,
}

static DAEMON_CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// True until first run has created the identity vault.
#[frb(sync)]
pub fn first_run_needed() -> bool {
    match machine::data_dir() {
        Ok(dir) => matches!(Vault::new(&dir).load(), Err(VaultError::Missing)),
        Err(_) => true,
    }
}

/// Task rd57 (issue #26): whether this device itself holds an address on the
/// rhYdesk mesh (100.64.0.0/10). The phone uses it to explain a failed join -
/// a phone without a mesh address is not on the mesh yet - and the host's
/// Share screen warns when it has no mesh address to offer.
#[frb(sync)]
pub fn device_on_mesh() -> bool {
    rhydesk_cli::interface_addresses()
        .iter()
        .any(|addr| rhydesk_cli::is_mesh_address(*addr))
}

/// Task rd58b (issue #26): this phone's mesh state for the Settings screen -
/// "not joined" until a version-3 share QR has joined the owner's mesh,
/// "connecting" while the join runs, then "joined" with the phone's own
/// 100.64 address. The membership record lives in the app's private data
/// directory, so the state survives restarts.
#[frb(sync)]
pub fn mesh_status() -> MeshStatus {
    match machine::data_dir() {
        Ok(dir) => crate::meshjoin::status(&dir),
        // Without a data directory there is no membership record either.
        Err(_) => MeshStatus {
            phase: crate::meshjoin::MESH_PHASE_NOT_JOINED.to_string(),
            address: None,
        },
    }
}

/// The mesh owner - the pinned headscale binary and its configuration - that the
/// phone invites run against (task rd58c), resolved from the owner pointer the
/// owner setup wrote into the rhYdesk directory. An error when this machine is
/// not the mesh owner, so the host UI reports why there is no phone to list,
/// cancel or revoke.
fn mesh_owner_for_phone(dir: &Path) -> Result<(PathBuf, PathBuf), FfiError> {
    match mesh_owner_for_invite(dir).map_err(FfiError::new)? {
        Some(owner) => Ok(owner),
        None => Err(FfiError::new(
            "this machine is not the mesh owner; run the owner setup first",
        )),
    }
}

/// The phones that joined the owner's mesh (task rd58c): the host UI lists them
/// with a Revoke. Only the pinned headscale CLI is asked, never the database.
#[frb(sync)]
pub fn list_mesh_phones() -> Result<Vec<MeshPhoneRow>, FfiError> {
    list_mesh_phones_in(&machine::data_dir()?)
}

/// The joined-phone list against an explicit directory (tests).
pub(crate) fn list_mesh_phones_in(dir: &Path) -> Result<Vec<MeshPhoneRow>, FfiError> {
    let (binary, config_path) = mesh_owner_for_phone(dir)?;
    let phones = phone_nodes(&binary, &config_path, HEADSCALE_SHA256).map_err(FfiError::new)?;
    Ok(phones
        .into_iter()
        .map(|phone| MeshPhoneRow {
            username: phone.username,
            node_id: phone.node_id,
            hostname: phone.hostname,
        })
        .collect())
}

/// Cancel the pending phone invite now (task rd58c): the host UI's Cancel
/// expires the single-use preauth key by its id, closing the fifteen-minute
/// window early so a key the owner abandoned can never be spent. The spent
/// invite is also cleared from the share state, so the app's share polling
/// does not bring the cancelled pending row back.
#[frb(sync)]
pub fn cancel_mesh_invite(key_id: u64) -> Result<(), FfiError> {
    cancel_mesh_invite_in(&machine::data_dir()?, key_id)?;
    crate::flows::clear_mesh_invite();
    Ok(())
}

/// Cancel the pending invite against an explicit directory (tests).
pub(crate) fn cancel_mesh_invite_in(dir: &Path, key_id: u64) -> Result<(), FfiError> {
    let (binary, config_path) = mesh_owner_for_phone(dir)?;
    cancel_phone_key(&binary, &config_path, key_id, HEADSCALE_SHA256).map_err(FfiError::new)
}

/// Revoke one joined phone now (task rd58c): the host UI's Revoke expires its
/// node, forcing it to reauthenticate; with the single-use invite key already
/// spent, the phone is off the mesh.
#[frb(sync)]
pub fn revoke_mesh_phone(node_id: u64) -> Result<(), FfiError> {
    revoke_mesh_phone_in(&machine::data_dir()?, node_id)
}

/// Revoke one phone against an explicit directory (tests).
pub(crate) fn revoke_mesh_phone_in(dir: &Path, node_id: u64) -> Result<(), FfiError> {
    let (binary, config_path) = mesh_owner_for_phone(dir)?;
    revoke_phone_node(&binary, &config_path, node_id, HEADSCALE_SHA256).map_err(FfiError::new)
}

/// Android startup (task rd27): the app passes its private files directory
/// and this installs the Android key store sealer for the identity vault.
/// Desktop builds never call this; the call is refused there with a plain
/// message.
#[frb(sync)]
pub fn set_android_data_dir(path: String) -> Result<(), FfiError> {
    #[cfg(target_os = "android")]
    {
        if path.trim().is_empty() {
            return Err(FfiError::new("the data directory is empty"));
        }
        machine::set_data_dir_override(Some(std::path::PathBuf::from(path)));
        rhydesk_identity::set_sealer(Some(std::sync::Arc::new(crate::keystore::KeystoreSealer)));
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = path;
        Err(FfiError::new(
            "this call is for the Android app's private directory",
        ))
    }
}

/// First run: create the identity locally, keep the display name, and leave
/// incoming connections disabled (design 01).
#[frb(sync)]
pub fn complete_first_run(display_name: &str) -> Result<MachineInfo, FfiError> {
    complete_first_run_in(machine::data_dir()?, display_name)
}

/// First run against an explicit directory (tests).
pub fn complete_first_run_in(dir: PathBuf, display_name: &str) -> Result<MachineInfo, FfiError> {
    let name = rhydesk_directory::validate_name(display_name).map_err(FfiError::new)?;
    // Before the identity is written, never between writing and reading it: a
    // vault saved plain cannot be read once the sealer is there (Win32 error
    // 13). `data_dir` does this for the app; a caller with its own directory
    // did not, and raced with whoever called `data_dir` first.
    rhydesk_identity::install_platform_sealer();
    let vault = Vault::new(&dir);
    match vault.load() {
        Ok(_) => {
            // Already initialized: keep the identity, update the display name.
            let mut config =
                machine::load_config(&dir)?.unwrap_or_else(|| MachineConfig::first_run(&name));
            config.display_name = name;
            machine::save_config(&dir, &config)?;
            machine_info_in(&dir, &config)
        }
        Err(VaultError::Missing) => {
            let identity = Identity::generate();
            let keys = StaticKeys::generate();
            vault
                .save(&identity, keys.secret())
                .map_err(FfiError::new)?;
            let config = MachineConfig::first_run(&name);
            machine::save_config(&dir, &config)?;
            machine_info_in(&dir, &config)
        }
        Err(error) => Err(FfiError::new(error)),
    }
}

/// This machine's record, `None` before first run.
#[frb(sync)]
pub fn machine_info() -> Result<Option<MachineInfo>, FfiError> {
    machine_info_for(&machine::data_dir()?)
}

/// The Computers list, pinned first then alphabetical (the directory order).
#[frb(sync)]
pub fn list_computers() -> Result<Vec<ComputerRow>, FfiError> {
    list_computers_in(&machine::data_dir()?)
}

/// The Computers list against an explicit directory (tests).
pub(crate) fn list_computers_in(dir: &Path) -> Result<Vec<ComputerRow>, FfiError> {
    let computers = Computers::open(dir).map_err(FfiError::new)?;
    let now = now_unix_secs();
    Ok(computers
        .list()
        .iter()
        .map(|record| computer_row_from(record, now))
        .collect())
}

/// Search across alias and advertised name (Ctrl+F, design 01).
#[frb(sync)]
pub fn search_computers(query: &str) -> Result<Vec<ComputerRow>, FfiError> {
    search_computers_in(&machine::data_dir()?, query)
}

/// Search against an explicit directory (tests).
pub(crate) fn search_computers_in(dir: &Path, query: &str) -> Result<Vec<ComputerRow>, FfiError> {
    let computers = Computers::open(dir).map_err(FfiError::new)?;
    let now = now_unix_secs();
    Ok(computers
        .search(query)
        .iter()
        .map(|record| computer_row_from(record, now))
        .collect())
}

/// Rename by pencil or F2; the directory rules (trim, no empty or control
/// characters, at most 64 visible characters) apply and trust never changes.
#[frb(sync)]
pub fn rename_computer(device_id: &str, name: &str) -> Result<(), FfiError> {
    rename_computer_in(&machine::data_dir()?, device_id, name)
}

/// Rename against an explicit directory (tests).
pub(crate) fn rename_computer_in(dir: &Path, device_id: &str, name: &str) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    Computers::open(dir)
        .map_err(FfiError::new)?
        .rename(&id, name)
        .map_err(FfiError::new)?;
    Ok(())
}

/// Remember a manual route for a computer (task rd28): the reachable address
/// the user supplies when the session screen offers "Update address" after a
/// route loss. The shape is validated when stored (design 04); a DNS name is
/// resolved only when a session dials it. Returns the stored form.
#[frb(sync)]
pub fn update_computer_route(device_id: &str, route: &str) -> Result<String, FfiError> {
    update_computer_route_in(&machine::data_dir()?, device_id, route)
}

/// Update a manual route against an explicit directory (tests).
pub(crate) fn update_computer_route_in(
    dir: &Path,
    device_id: &str,
    route: &str,
) -> Result<String, FfiError> {
    let id = parse_device_id(device_id)?;
    Computers::open(dir)
        .map_err(FfiError::new)?
        .add_manual_route(&id, route)
        .map_err(FfiError::new)
}

/// Pin or unpin a favorite (menu, design 01).
#[frb(sync)]
pub fn set_pinned(device_id: &str, pinned: bool) -> Result<(), FfiError> {
    set_pinned_in(&machine::data_dir()?, device_id, pinned)
}

/// Pin against an explicit directory (tests).
pub(crate) fn set_pinned_in(dir: &Path, device_id: &str, pinned: bool) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    Computers::open(dir)
        .map_err(FfiError::new)?
        .pin(&id, pinned)
        .map_err(FfiError::new)?;
    Ok(())
}

/// Forget removes the outgoing record (the menu, design 01).
#[frb(sync)]
pub fn forget_computer(device_id: &str) -> Result<(), FfiError> {
    forget_computer_in(&machine::data_dir()?, device_id)
}

/// Forget against an explicit directory (tests).
pub(crate) fn forget_computer_in(dir: &Path, device_id: &str) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    Computers::open(dir)
        .map_err(FfiError::new)?
        .forget(&id)
        .map_err(FfiError::new)?;
    Ok(())
}

/// The Access list: who can connect here (design 06).
#[frb(sync)]
pub fn list_access() -> Result<Vec<AccessRow>, FfiError> {
    list_access_in(&machine::data_dir()?)
}

/// The Access list against an explicit directory (tests).
pub(crate) fn list_access_in(dir: &Path) -> Result<Vec<AccessRow>, FfiError> {
    let store = GrantStore::open(dir).map_err(FfiError::new)?;
    Ok(store.grants().iter().map(access_row_from).collect())
}

/// Revoke one client now; returns the device IDs whose sessions must close.
#[frb(sync)]
pub fn revoke_access(device_id: &str) -> Result<Vec<String>, FfiError> {
    revoke_access_in(&machine::data_dir()?, device_id)
}

/// Revoke against an explicit directory (tests).
pub(crate) fn revoke_access_in(dir: &Path, device_id: &str) -> Result<Vec<String>, FfiError> {
    let id = parse_device_id(device_id)?;
    let (closed, _) = GrantStore::open(dir)
        .map_err(FfiError::new)?
        .revoke(&id)
        .map_err(FfiError::new)?;
    Ok(closed
        .iter()
        .map(std::string::ToString::to_string)
        .collect())
}

/// Revoke a phone and everything it passed on now (issue #39): the phone's own
/// grant, every grant it passed on, and its ticket epoch, so the tickets it
/// issued before now stay void. Returns the device IDs whose sessions must
/// close. The app's revoke offers this for a phone that passed grants on; the
/// Flutter binding regeneration wires it (as meshjoin's pending exports do).
#[frb(sync)]
pub fn revoke_phone_access(device_id: &str) -> Result<Vec<String>, FfiError> {
    revoke_phone_access_in(&machine::data_dir()?, device_id)
}

/// Revoke-phone against an explicit directory (tests).
pub(crate) fn revoke_phone_access_in(dir: &Path, device_id: &str) -> Result<Vec<String>, FfiError> {
    let id = parse_device_id(device_id)?;
    let (closed, _) = GrantStore::open(dir)
        .map_err(FfiError::new)?
        .revoke_phone(&id)
        .map_err(FfiError::new)?;
    TicketEpoch::open(dir)
        .map_err(FfiError::new)?
        .set(&id, now_unix_secs())
        .map_err(FfiError::new)?;
    Ok(closed
        .iter()
        .map(std::string::ToString::to_string)
        .collect())
}

/// Revoke every client now; returns the device IDs whose sessions must close.
#[frb(sync)]
pub fn revoke_all_access() -> Result<Vec<String>, FfiError> {
    revoke_all_access_in(&machine::data_dir()?)
}

/// Revoke-all against an explicit directory (tests).
pub(crate) fn revoke_all_access_in(dir: &Path) -> Result<Vec<String>, FfiError> {
    let store = GrantStore::open(dir).map_err(FfiError::new)?;
    // Issue #39: every phone's ticket epoch rises too, so the tickets they
    // issued before now stay void when a phone is paired again.
    let phones: Vec<rhydesk_identity::DeviceId> = store
        .grants()
        .iter()
        .filter(|grant| grant.is_standing() && grant.via().is_none())
        .map(|grant| grant.subject())
        .collect();
    let (closed, _) = store.revoke_all().map_err(FfiError::new)?;
    let mut epoch = TicketEpoch::open(dir).map_err(FfiError::new)?;
    let now = now_unix_secs();
    for phone in phones {
        epoch.set(&phone, now).map_err(FfiError::new)?;
    }
    Ok(closed
        .iter()
        .map(std::string::ToString::to_string)
        .collect())
}

/// Allow or withdraw unattended access for one controller (design 06, issue
/// #16): `days` is None to ask again for every session, or 1..=366 to serve
/// the device without the consent prompt for that many days. The app's
/// confirmation dialog stands in for the CLI's `yes`; a window written while
/// a remote session is live is withdrawn by the daemon, as with the CLI.
#[frb(sync)]
pub fn set_unattended(device_id: &str, days: Option<u32>) -> Result<(), FfiError> {
    set_unattended_in(&machine::data_dir()?, device_id, days)
}

/// Set unattended access against an explicit directory (tests).
pub(crate) fn set_unattended_in(
    dir: &Path,
    device_id: &str,
    days: Option<u32>,
) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    let store = GrantStore::open(dir).map_err(FfiError::new)?;
    let now = now_unix_secs();
    match days {
        None => {
            store
                .set_unattended(&id, None, now)
                .map_err(FfiError::new)?;
        }
        Some(days) => {
            let days = u64::from(days);
            if days == 0 || days > rhydesk_cli::MAX_UNATTENDED_DAYS {
                return Err(FfiError::new(format!(
                    "the unattended window must be between 1 and {}",
                    rhydesk_cli::MAX_UNATTENDED_DAYS
                )));
            }
            let until = now + days * 86_400;
            store
                .set_unattended(&id, Some(until), now)
                .map_err(FfiError::new)?;
        }
    }
    Ok(())
}

/// Switch clipboard text on or off for one already-approved controller
/// (issue #20): the owner can allow clipboard for a device approved for
/// view/control without re-prompting. The app's Access tab offers this as a
/// switch; a denied or missing grant is refused by the store.
#[frb(sync)]
pub fn set_clipboard(device_id: &str, enabled: bool) -> Result<(), FfiError> {
    set_clipboard_in(&machine::data_dir()?, device_id, enabled)
}

/// Switch clipboard against an explicit directory (tests).
pub(crate) fn set_clipboard_in(dir: &Path, device_id: &str, enabled: bool) -> Result<(), FfiError> {
    let id = parse_device_id(device_id)?;
    let store = GrantStore::open(dir).map_err(FfiError::new)?;
    store
        .set_clipboard(&id, enabled, now_unix_secs())
        .map_err(FfiError::new)?;
    Ok(())
}

/// "Share this computer": issue a fresh invitation (design 03). `protected`
/// seals it into an envelope and returns the twelve words separately.
#[frb(sync)]
pub fn share_computer(protected: bool) -> Result<InvitationInfo, FfiError> {
    issue_invitation_in(&machine::data_dir()?, protected, false)
}

/// "New QR code": cancel every outstanding invitation and show a fresh one
/// (design 08).
#[frb(sync)]
pub fn new_qr_code() -> Result<InvitationInfo, FfiError> {
    issue_invitation_in(&machine::data_dir()?, false, true)
}

/// Issue or regenerate an invitation against an explicit directory (tests).
pub(crate) fn issue_invitation_in(
    dir: &Path,
    protected: bool,
    regenerate: bool,
) -> Result<InvitationInfo, FfiError> {
    let (identity, mut static_secret) = Vault::new(dir).load().map_err(FfiError::new)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    let public_static = keys.public().to_owned();
    static_secret.zeroize();
    let config =
        machine::load_config(dir)?.unwrap_or_else(|| MachineConfig::first_run("this computer"));
    let book = InvitationBook::new();
    let clock = MonotonicClock::new();
    let spec = IssueSpec {
        mode: if protected {
            Mode::Protected
        } else {
            Mode::Quick
        },
        display_name: config.display_name.clone(),
        hints: rhydesk_cli::interface_addresses()
            .into_iter()
            .map(|addr| EndpointHint::new(addr, DEFAULT_PORT))
            .collect(),
        expires_in_secs: MAX_EXPIRY_SECS,
        // Issue #39 step 4: a new QR gives view, control and clipboard.
        permissions: Permissions::VIEW | Permissions::CONTROL | Permissions::CLIPBOARD,
        mesh_invite: None,
    };
    let invitation = if regenerate {
        book.regenerate(&identity, &public_static, &clock, &spec)
            .map_err(FfiError::new)?
    } else {
        book.issue(&identity, &public_static, &clock, &spec)
            .map_err(FfiError::new)?
    };
    let (qr_text, words) = if protected {
        let words = InvitationWords::generate();
        let envelope = seal(&invitation, &identity, &words);
        (envelope.qr_text().to_string(), Some(words.to_words()))
    } else {
        (encode_qr(&invitation, &identity).to_string(), None)
    };
    Ok(InvitationInfo {
        device_id: identity.device_id().to_string(),
        display_name: config.display_name.clone(),
        qr_text,
        words,
        expires_in_secs: invitation.expires_in_secs(),
    })
}

/// Double-click a computer: open the in-app session (task rd26). The flow
/// walks Connecting -> Waiting for host approval -> Viewing on one screen,
/// with no external viewer spawned; poll [`session_status`] for progress and
/// [`session_frame`] for frames. The state reports the peer's name and the
/// granted scopes; a missing first run fails here with a plain error.
#[frb(sync)]
pub fn connect_computer(name: &str) -> Result<SessionState, FfiError> {
    let dir = machine::data_dir()?;
    crate::session::start_session_in(&dir, name)
}

/// "Add computer": redeem a pasted invitation with `rhydesk add`, the same
/// pairing code the CLI uses.
#[frb(sync)]
pub fn add_computer(invitation: &str, words: Option<String>) -> Result<(), FfiError> {
    let program = spawn::resolve_binary("rhydesk")?;
    let mut args = vec!["add".to_string(), invitation.to_string()];
    if let Some(words) = words {
        args.push("--words".to_string());
        args.push(words);
    }
    spawn::spawn(program, args)?;
    Ok(())
}

/// Start the host daemon (`rhydeskd`) this app supervises.
#[frb(sync)]
pub fn start_daemon() -> Result<(), FfiError> {
    let program = spawn::resolve_binary("rhydeskd")?;
    let child = spawn::spawn(program, Vec::new())?;
    *DAEMON_CHILD.lock().unwrap() = Some(child);
    Ok(())
}

/// Whether the supervised daemon is running.
#[frb(sync)]
pub fn daemon_status() -> Result<DaemonStatus, FfiError> {
    let mut guard = DAEMON_CHILD.lock().unwrap();
    let running = match guard.as_mut() {
        Some(child) => match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                guard.take();
                false
            }
        },
        None => false,
    };
    Ok(DaemonStatus { running })
}

/// Stop the supervised daemon; outstanding grants are untouched.
#[frb(sync)]
pub fn stop_daemon() -> Result<(), FfiError> {
    if let Some(mut child) = DAEMON_CHILD.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// The theme choice (design 01: persistent manual override).
#[frb(sync)]
pub fn set_theme(theme: &str) -> Result<(), FfiError> {
    set_theme_in(&machine::data_dir()?, theme)
}

/// Set the theme against an explicit directory (tests).
pub(crate) fn set_theme_in(dir: &Path, theme: &str) -> Result<(), FfiError> {
    let mut config = require_config(dir)?;
    config.theme = machine::ThemeChoice::parse(theme);
    machine::save_config(dir, &config)
}

/// The incoming policy of the bottom strip (design 01).
#[frb(sync)]
pub fn set_incoming_enabled(enabled: bool) -> Result<(), FfiError> {
    set_incoming_enabled_in(&machine::data_dir()?, enabled)
}

/// Set the incoming policy against an explicit directory (tests).
pub(crate) fn set_incoming_enabled_in(dir: &Path, enabled: bool) -> Result<(), FfiError> {
    let mut config = require_config(dir)?;
    config.incoming_enabled = enabled;
    // Task rn2: a hand switch off is the one case where showing a code does
    // not open the way by itself - the share window asks once instead.
    config.incoming_off_by_user = !enabled;
    machine::save_config(dir, &config)
}

/// Whether the host announces connected sessions on the desktop (task rd44):
/// the host user's setting, default On.
#[frb(sync)]
pub fn set_notify_connected(enabled: bool) -> Result<(), FfiError> {
    set_notify_connected_in(&machine::data_dir()?, enabled)
}

/// Set the notification setting against an explicit directory (tests).
pub(crate) fn set_notify_connected_in(dir: &Path, enabled: bool) -> Result<(), FfiError> {
    let mut config = require_config(dir)?;
    config.notify_connected = enabled;
    machine::save_config(dir, &config)
}

fn machine_info_for(dir: &Path) -> Result<Option<MachineInfo>, FfiError> {
    match Vault::new(dir).load() {
        Ok(_) => {
            let config = machine::load_config(dir)?
                .unwrap_or_else(|| MachineConfig::first_run("this computer"));
            machine_info_in(dir, &config).map(Some)
        }
        Err(VaultError::Missing) => Ok(None),
        Err(error) => Err(FfiError::new(error)),
    }
}

fn machine_info_in(dir: &Path, config: &MachineConfig) -> Result<MachineInfo, FfiError> {
    let (identity, _) = Vault::new(dir).load().map_err(FfiError::new)?;
    Ok(MachineInfo {
        device_id: identity.device_id().to_string(),
        fingerprint: identity.device_id().short_fingerprint(),
        display_name: config.display_name.clone(),
        incoming_enabled: config.incoming_enabled,
        incoming_off_by_user: config.incoming_off_by_user,
        theme: config.theme.as_str().to_string(),
        notify_connected: config.notify_connected,
    })
}

fn require_config(dir: &Path) -> Result<MachineConfig, FfiError> {
    machine::load_config(dir)?
        .ok_or_else(|| FfiError::new("complete first run before changing settings"))
}

fn parse_device_id(text: &str) -> Result<rhydesk_identity::DeviceId, FfiError> {
    text.parse().map_err(FfiError::new)
}

fn computer_row_from(record: &PeerRecord, now_secs: u64) -> ComputerRow {
    let status = status_for(record, now_secs);
    ComputerRow {
        device_id: record.device_id().to_string(),
        fingerprint: record.device_id().short_fingerprint(),
        alias: record.alias().to_string(),
        advertised_name: record.advertised_name().to_string(),
        platform: record.platform().as_str().to_string(),
        pinned: record.is_pinned(),
        routes: record.routes().to_vec(),
        last_authenticated_secs: record
            .last_authenticated()
            .and_then(|secs| u32::try_from(secs).ok()),
        identity_changed: record.is_identity_changed(),
        status: status.to_string(),
        status_hint: status.hint().map(str::to_string),
        system: record.system().map(system_word),
    }
}

/// One word for what a computer runs (issue #5): `os:distro:like,like`. The
/// fields are already bounded and cleaned when they were stored, and the colon
/// and comma cannot appear in them, so the app splits this without guessing.
pub(crate) fn system_word(system: &rhydesk_directory::System) -> String {
    format!("{}:{}:{}", system.os, system.distro, system.like.join(","))
}

fn access_row_from(grant: &rhydesk_directory::Grant) -> AccessRow {
    AccessRow {
        subject: grant.subject().to_string(),
        subject_name: grant.subject_name().to_string(),
        fingerprint: grant.subject().short_fingerprint(),
        scopes: grant.scope().flags().into_iter().map(scope_word).collect(),
        expires_at_secs: grant.expiry().and_then(|secs| u32::try_from(secs).ok()),
        revoked: grant.is_revoked(),
        unattended_until_secs: grant
            .unattended_until()
            .and_then(|secs| u32::try_from(secs).ok()),
        via: grant.via().map(|device| device.to_string()),
    }
}

fn scope_word(flag: ScopeFlag) -> String {
    match flag {
        ScopeFlag::View => "View",
        ScopeFlag::Control => "Control",
        ScopeFlag::Clipboard => "Clipboard",
    }
    .to_string()
}

/// The status word for one record against `now` (Unix seconds).
///
/// Without the probe scheduler (rd15) the chip reflects the directory:
/// Identity changed blocks; never authenticated is Checking, or Ready when the
/// record carries a pairing ticket (issue #39 step 2); a contact inside the
/// online window counts as Online on the remembered route; older evidence is
/// Unreachable with its last contact, per design 04.
pub(crate) fn status_for(record: &PeerRecord, now_secs: u64) -> Status {
    if record.is_identity_changed() {
        return Status::IdentityChanged;
    }
    match record.last_authenticated() {
        None if record.ticket().is_some() => Status::Ready,
        None => Status::Checking,
        Some(last) => {
            let elapsed = now_secs.saturating_sub(last);
            if elapsed <= ONLINE_WINDOW.as_secs() {
                Status::Online {
                    path: route_path(record.routes()),
                }
            } else {
                Status::Unreachable {
                    last_contact: Some(std::time::Duration::from_secs(elapsed)),
                }
            }
        }
    }
}

/// Local network when a remembered route is private, otherwise Direct.
pub(crate) fn route_path(routes: &[String]) -> StatusPath {
    let local = routes.iter().any(|route| {
        let host = route
            .rsplit_once(':')
            .map_or(route.as_str(), |(head, _)| head);
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .map(is_local_address)
            .unwrap_or(false)
    });
    if local {
        StatusPath::LocalNetwork
    } else {
        StatusPath::Direct
    }
}

/// Loopback, private ranges and link-local addresses: "local network".
fn is_local_address(addr: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match addr {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || (v4.octets()[0] == 10)
                || (v4.octets()[0] == 172 && (16..=31).contains(&v4.octets()[1]))
                || (v4.octets()[0] == 192 && v4.octets()[1] == 168)
                || (v4.octets()[0] == 169 && v4.octets()[1] == 254)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback() || (v6.octets()[0] & 0xfe) == 0xfc || (v6.octets()[0] & 0xfe) == 0xfe
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // The recorder channel belongs to the Unix-only spawn test below.
    #[cfg(unix)]
    use std::sync::mpsc;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-{}-{}-{}",
            name,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A fresh peer identity and its directory record.
    fn peer(alias: &str) -> (rhydesk_identity::DeviceId, PeerRecord) {
        let identity = Identity::generate();
        let record = PeerRecord::new(
            *identity.device_id(),
            *identity.public_key().as_bytes(),
            [7u8; 32],
            alias,
            alias,
            rhydesk_directory::Platform::Linux,
        );
        (*identity.device_id(), record)
    }

    #[test]
    fn first_run_creates_the_identity_and_starts_incoming_disabled() {
        let dir = temp_dir("first-run");
        let info = complete_first_run_in(dir.to_path_buf(), "Road laptop").unwrap();
        assert_eq!(info.display_name, "Road laptop");
        assert!(!info.incoming_enabled);
        assert_eq!(info.theme, "system");
        assert!(!info.device_id.is_empty());
        // The identity survives: a second first run keeps it.
        let again = complete_first_run_in(dir.to_path_buf(), "Road laptop 2").unwrap();
        assert_eq!(again.device_id, info.device_id);
        assert_eq!(again.display_name, "Road laptop 2");
        assert!(Vault::new(&dir).load().is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_blank_display_name_is_refused() {
        let dir = temp_dir("blank-name");
        assert!(complete_first_run_in(dir.to_path_buf(), "   ").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_mesh_phone_flows_report_why_when_this_machine_is_not_the_owner() {
        // task rd58c: the phone invite, cancel and revoke all run against the
        // owner's mesh, resolved from the owner pointer the owner setup wrote.
        // Without it the host UI is told why - it is never shown an empty list
        // that looks like "no phones joined" when it is really "not the owner".
        let dir = temp_dir("mesh-not-owner");
        let listed = list_mesh_phones_in(&dir);
        assert!(listed.is_err(), "no owner pointer means no phone list");
        assert!(
            listed.unwrap_err().message.contains("mesh owner"),
            "the refusal must say why"
        );
        assert!(cancel_mesh_invite_in(&dir, 3).is_err());
        assert!(revoke_mesh_phone_in(&dir, 42).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_notify_setting_starts_on_and_round_trips_through_the_record() {
        // task rd44 step 4: the host user turns the connected notifications
        // off and on in settings; the setting persists in machine.json and
        // starts On.
        let dir = temp_dir("notify-setting");
        let info = complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        assert!(info.notify_connected, "the setting starts On");
        set_notify_connected_in(&dir, false).unwrap();
        assert!(!machine_info_for(&dir).unwrap().unwrap().notify_connected);
        set_notify_connected_in(&dir, true).unwrap();
        assert!(machine_info_for(&dir).unwrap().unwrap().notify_connected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn status_words_follow_the_record_and_the_clock() {
        let dir = temp_dir("status");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let clock = std::sync::Arc::new(rhydesk_directory::FixedClock::new(1_000_000));
        let (id, record) = peer("Studio");
        let mut computers = Computers::open_with(&dir, clock.clone()).unwrap();
        computers.add(record).unwrap();
        computers.note_authenticated(&id).unwrap();
        let noted = computers.get(&id).unwrap().clone();
        assert_eq!(status_for(&noted, 1_000_010).to_string(), "Online");
        let stale = status_for(&noted, 1_000_300);
        assert_eq!(stale.to_string(), "Unreachable");
        assert_eq!(stale.hint(), Some("No direct route from here."));

        // A record that has never authenticated is Checking.
        let (id2, record2) = peer("Road annex");
        let mut computers = Computers::open_with(&dir, clock.clone()).unwrap();
        computers.add(record2).unwrap();
        let fresh = computers.get(&id2).unwrap().clone();
        assert_eq!(status_for(&fresh, 1_000_010).to_string(), "Checking");

        // A record carrying a pairing ticket and never authenticated is
        // Ready (issue #39 step 2): the client can connect without the host
        // asking.
        let (id3, record3) = peer("Ready annex");
        let mut computers = Computers::open_with(&dir, clock.clone()).unwrap();
        computers.add(record3).unwrap();
        computers.set_ticket(&id3, vec![7; 64]).unwrap();
        let ready = computers.get(&id3).unwrap().clone();
        assert_eq!(status_for(&ready, 1_000_010).to_string(), "Ready");

        // A changed public key blocks the record until re-pairing.
        let other = Identity::generate();
        let mut computers = Computers::open_with(&dir, clock).unwrap();
        let _ = computers.update_public_key(&id, *other.public_key().as_bytes());
        let blocked = computers.get(&id).unwrap().clone();
        assert_eq!(
            status_for(&blocked, 1_000_010).to_string(),
            "Identity changed"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn private_routes_read_local_network_and_public_read_direct() {
        assert_eq!(
            route_path(&["192.168.1.20:21001".to_string()]),
            StatusPath::LocalNetwork
        );
        assert_eq!(
            route_path(&["10.0.0.5:21001".to_string()]),
            StatusPath::LocalNetwork
        );
        assert_eq!(
            route_path(&["203.0.113.9:21001".to_string()]),
            StatusPath::Direct
        );
        assert_eq!(route_path(&[]), StatusPath::Direct);
    }

    #[test]
    fn rename_pin_and_forget_go_through_the_directory() {
        let dir = temp_dir("rename");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let (id, record) = peer("Studio PC");
        Computers::open(&dir).unwrap().add(record).unwrap();
        let word = id.to_string();
        rename_computer_in(&dir, &word, "Studio").unwrap();
        set_pinned_in(&dir, &word, true).unwrap();
        let rows = list_computers_in(&dir).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].alias, "Studio");
        assert!(rows[0].pinned);
        assert!(rename_computer_in(&dir, &word, "").is_err());
        assert!(rename_computer_in(&dir, &word, "bad\u{0}name").is_err());
        forget_computer_in(&dir, &word).unwrap();
        assert!(list_computers_in(&dir).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_manual_route_is_stored_for_the_update_address_flow() {
        // task rd28: "Update address" on the session screen stores a manual
        // route — the shape is validated when stored, the stored form comes
        // back, and a malformed route is refused.
        let dir = temp_dir("manual-route");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let (id, record) = peer("Studio PC");
        Computers::open(&dir).unwrap().add(record).unwrap();
        let word = id.to_string();
        let stored = update_computer_route_in(&dir, &word, "203.0.113.9:21001").unwrap();
        assert_eq!(stored, "203.0.113.9:21001");
        let held = Computers::open(&dir).unwrap().get(&id).unwrap().clone();
        assert_eq!(held.manual_routes(), ["203.0.113.9:21001"]);
        // Adding the same route again changes nothing.
        assert_eq!(
            update_computer_route_in(&dir, &word, "203.0.113.9:21001").unwrap(),
            "203.0.113.9:21001"
        );
        assert!(update_computer_route_in(&dir, &word, "not a route").is_err());
        assert!(update_computer_route_in(&dir, "not-an-id", "203.0.113.9:21001").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn access_lists_scopes_and_revoke_reports_closed_devices() {
        let dir = temp_dir("access");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let issuer = Identity::generate();
        let subject = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *issuer.device_id(),
                *subject.device_id(),
                "Studio PC",
                rhydesk_directory::ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                Some(42),
            )
            .unwrap();
        let rows = list_access_in(&dir).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject_name, "Studio PC");
        assert_eq!(
            rows[0].scopes,
            vec!["View".to_string(), "Control".to_string()]
        );
        assert_eq!(rows[0].expires_at_secs, Some(42));
        assert!(!rows[0].revoked);
        let subject_word = subject.device_id().to_string();
        let closed = revoke_access_in(&dir, &subject_word).unwrap();
        assert_eq!(closed, vec![subject_word.clone()]);
        let after = list_access_in(&dir).unwrap();
        assert!(after[0].revoked);
        // Revoke-all reports nothing further for an already revoked client.
        assert!(revoke_all_access_in(&dir).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn revoke_phone_takes_the_phone_and_everything_it_passed_on() {
        // Issue #39 steps 3-4 in the app path: revoking a phone revokes it and
        // every grant it passed on and raises its ticket epoch; revoke-all
        // raises the epoch of every phone too, so old tickets stay void.
        let dir = temp_dir("revoke-phone");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let issuer = Identity::generate();
        let phone = Identity::generate();
        let passed = Identity::generate();
        let view = rhydesk_directory::ScopeFlags::from_flags([ScopeFlag::View]);
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *issuer.device_id(),
                *phone.device_id(),
                "Phone",
                view,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *issuer.device_id(),
                *passed.device_id(),
                "Passed laptop",
                view,
                None,
                Some(*phone.device_id()),
            )
            .unwrap();

        let phone_word = phone.device_id().to_string();
        let passed_word = passed.device_id().to_string();
        let closed = revoke_phone_access_in(&dir, &phone_word).unwrap();
        assert_eq!(closed, vec![phone_word.clone(), passed_word.clone()]);
        let rows = list_access_in(&dir).unwrap();
        assert!(rows.iter().all(|row| row.revoked));
        let epoch = TicketEpoch::open(&dir).unwrap();
        assert!(epoch.cutoff(phone.device_id()) > 0, "the epoch was raised");

        // Revoke-all raises the epoch of every phone.
        let dir_all = temp_dir("revoke-all-epoch");
        complete_first_run_in(dir_all.to_path_buf(), "Road").unwrap();
        GrantStore::open(&dir_all)
            .unwrap()
            .issue_standing(
                *issuer.device_id(),
                *phone.device_id(),
                "Phone",
                view,
                None,
                None,
            )
            .unwrap();
        assert_eq!(revoke_all_access_in(&dir_all).unwrap().len(), 1);
        let epoch_all = TicketEpoch::open(&dir_all).unwrap();
        assert!(
            epoch_all.cutoff(phone.device_id()) > 0,
            "the epoch was raised"
        );

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&dir_all).unwrap();
    }

    #[test]
    fn unattended_access_is_set_and_withdrawn_per_device() {
        let dir = temp_dir("unattended");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let issuer = Identity::generate();
        let subject = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *issuer.device_id(),
                *subject.device_id(),
                "Studio PC",
                rhydesk_directory::ScopeFlags::from_flags([ScopeFlag::View]),
                None,
            )
            .unwrap();
        let word = subject.device_id().to_string();
        // The list starts attended: no unattended window.
        assert_eq!(list_access_in(&dir).unwrap()[0].unattended_until_secs, None);
        // A window outside 1..=366 days is refused before anything is written.
        assert!(set_unattended_in(&dir, &word, Some(0)).is_err());
        assert!(set_unattended_in(&dir, &word, Some(367)).is_err());
        assert!(set_unattended_in(&dir, "not-an-id", Some(90)).is_err());
        // Approving a bounded window writes it onto the grant.
        set_unattended_in(&dir, &word, Some(90)).unwrap();
        let until = list_access_in(&dir).unwrap()[0]
            .unattended_until_secs
            .unwrap();
        let now = now_unix_secs() as u32;
        assert!(until > now);
        assert!(until <= now + 90 * 86_400);
        // Withdrawing always succeeds, even without a window to withdraw.
        set_unattended_in(&dir, &word, None).unwrap();
        assert_eq!(list_access_in(&dir).unwrap()[0].unattended_until_secs, None);
        set_unattended_in(&dir, &word, None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clipboard_is_switched_on_and_off_per_device() {
        // Issue #20: the owner switches clipboard for an already-approved
        // device; the Access list reflects it and a missing grant is refused.
        let dir = temp_dir("clipboard");
        complete_first_run_in(dir.to_path_buf(), "Road").unwrap();
        let issuer = Identity::generate();
        let subject = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *issuer.device_id(),
                *subject.device_id(),
                "Studio PC",
                rhydesk_directory::ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();
        let word = subject.device_id().to_string();
        assert!(!list_access_in(&dir).unwrap()[0]
            .scopes
            .contains(&"Clipboard".to_string()));
        assert!(set_clipboard_in(&dir, "not-an-id", true).is_err());
        set_clipboard_in(&dir, &word, true).unwrap();
        assert!(list_access_in(&dir).unwrap()[0]
            .scopes
            .contains(&"Clipboard".to_string()));
        set_clipboard_in(&dir, &word, false).unwrap();
        assert!(!list_access_in(&dir).unwrap()[0]
            .scopes
            .contains(&"Clipboard".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sharing_issues_a_qr_and_protected_shares_the_words_separately() {
        let dir = temp_dir("share");
        complete_first_run_in(dir.to_path_buf(), "Studio").unwrap();
        let quick = issue_invitation_in(&dir, false, false).unwrap();
        assert!(quick.qr_text.starts_with(rhydesk_invite::QR_PREFIX));
        assert!(quick.words.is_none());
        assert_eq!(quick.display_name, "Studio");
        assert_eq!(quick.expires_in_secs, 300);
        let protected = issue_invitation_in(&dir, true, false).unwrap();
        let words = protected.words.as_ref().unwrap();
        assert_eq!(words.split(' ').count(), rhydesk_invite::WORD_COUNT);
        assert!(protected
            .qr_text
            .starts_with(rhydesk_invite::ENVELOPE_QR_PREFIX));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The fake binaries are POSIX shell scripts and the recorder spawns
    // /bin/true, so this spawn test runs on Unix only.
    #[cfg(unix)]
    #[test]
    fn connect_add_and_daemon_spawn_the_existing_binaries() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        // The session run slot is shared with the session tests: hold its
        // lock so a concurrent session test is not cancelled here.
        let _session_lock = crate::session::RUN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_dir("spawn");
        let bin = temp_dir("spawn-bin");
        write_script(&bin, "rhydesk", "exit 0");
        write_script(&bin, "rhydeskd", "sleep 30");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);
        crate::machine::set_data_dir_override(Some(dir.clone()));

        // The recorder proves the app still spawns the CLI for pairing with
        // the same arguments, never a parallel implementation. Connecting no
        // longer spawns (task rd26): the in-app session starts here, and a
        // missing first run is a plain error, not a spawn.
        let (sender, receiver) = mpsc::channel::<(PathBuf, Vec<String>)>();
        spawn::set_spawn_override(Some(Box::new(
            move |program: PathBuf, args: Vec<String>| {
                sender.send((program, args)).unwrap();
                std::process::Command::new("/bin/true").spawn()
            },
        )));
        let error = connect_computer("Studio PC").unwrap_err();
        assert!(error.message.contains("first run"));
        assert!(receiver.try_recv().is_err());
        add_computer("rhYdesk:abc", Some("abandon abandon about".to_string())).unwrap();
        let (_, args) = receiver.recv().unwrap();
        assert_eq!(
            args,
            vec![
                "add".to_string(),
                "rhYdesk:abc".to_string(),
                "--words".to_string(),
                "abandon abandon about".to_string()
            ]
        );
        spawn::set_spawn_override(None);
        crate::machine::set_data_dir_override(None);

        // The daemon is really spawned, supervised and stopped.
        assert!(!daemon_status().unwrap().running);
        start_daemon().unwrap();
        assert!(daemon_status().unwrap().running);
        stop_daemon().unwrap();
        assert!(!daemon_status().unwrap().running);

        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&bin).unwrap();
    }

    /// Writes the fake binary through a short-lived `/bin/sh` subprocess
    /// (task rd40b): a parallel test's fork inherits every open fd (CLOEXEC
    /// only applies at execve), and execve of a file a process still holds
    /// open for writing fails with ETXTBSY. The write, sync, chmod and
    /// rename all happen in the subprocess, so the test process never holds
    /// a write fd on the fake binary and no inherited writer can block its
    /// exec.
    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let path = dir.join(name);
        let staging = dir.join(format!("{name}.staging"));
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        drop(stdin);
        assert!(
            child.wait().unwrap().success(),
            "writing the fake binary {} failed",
            path.display()
        );
    }

    #[test]
    fn a_missing_binary_names_the_fix() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let error = spawn::resolve_binary("rhydesk-definitely-not-installed").unwrap_err();
        assert!(error.message.contains(spawn::BIN_DIR_VAR));
    }
}
