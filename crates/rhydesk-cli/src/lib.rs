//! The rhYdesk developer CLI (task rd08): pair two machines end to end.
//!
//! `rhydesk init` creates the install identity in `$XDG_DATA_HOME/rhydesk`;
//! `rhydesk share` issues an invitation on the host (Quick QR, or a protected
//! envelope with `--words`), listens on a TCP port and answers claims over the
//! real [`rhydesk_transport`] session; `rhydesk add` redeems it on the client;
//! `rhydesk receipt` re-fetches a lost grant receipt for an approved device.
//! Both ends print the same verification phrase; a claim that proves the
//! invitation secret is approved at once (issue #39: a valid QR code is the
//! permission), the host issues the inbound grant through
//! [`rhydesk_directory`], and both machines save each other.
//!
//! The pairing runs over the reviewed transport with one addition: the signed
//! invitation carries the host's static X25519 key beside its Ed25519 key, so
//! the client pins the host BEFORE connecting and the Noise XK handshake
//! authenticates that exact host. The invitation secret never rides in the
//! clear preface; inside the encrypted session the client proves possession of
//! it with a MAC over the handshake hash, and the host consumes the
//! invitation only after local approval — atomically, so a refused claimant
//! leaves it usable.

mod client;
mod commands;
mod connect;
mod discovery;
mod host;
mod mesh;
mod status;
// The window viewer draws decoded frames on X11; Android is a controller only,
// Windows has no X display (its host is the app), and the app shows frames in
// its own session screen. Public so the end-to-end clipboard test drives the
// same viewer the CLI runs.
#[cfg(all(unix, not(target_os = "android")))]
pub mod viewer;

pub use rhydesk_core::messages;
pub use rhydesk_core::preface;
use rhydesk_core::routes;

pub use client::{run_add, run_receipt, AddOptions, ReceiptOptions};
pub use commands::{
    run_access, run_init, run_list, run_revoke, run_route_add, run_route_list, run_route_remove,
    run_unattended, UnattendedChange, MAX_UNATTENDED_DAYS,
};
pub use connect::{run_connect, ConnectOptions};
pub use discovery::{discovered_host, DISCOVER_TIMEOUT};
pub use host::{run_share, ClaimOutcome, ShareOptions, DEFAULT_PORT, DEFAULT_TIMEOUT_SECS};
pub use mesh::{run_mesh_join, run_mesh_leave, run_mesh_status};
pub use rhydesk_core::preface::{read_preface, write_preface, PREFACE_MAX_BYTES};
pub use rhydesk_core::routes::{
    connect_bounded, interface_addresses, is_mesh_address, usable_interface_addresses,
    InterfaceAddress, RouteResolver, CONNECT_TIMEOUT_SECS,
};
pub use status::{run_status, StatusOptions};

use std::fs;
use std::path::{Path, PathBuf};

use rhydesk_core::CoreError;
use rhydesk_identity::{Identity, Vault, VaultError};
use thiserror::Error;

/// Failures of the CLI.
#[derive(Debug, Error)]
pub enum CliError {
    #[error("no identity yet: run `rhydesk init` first")]
    NotInitialized,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid input: {0}")]
    Argument(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("transport failed: {0}")]
    Transport(#[from] rhydesk_transport::TransportError),
    #[error("session backend error: {0}")]
    Session(#[from] rhydesk_session::SessionError),
    #[error("invitation rejected: {0}")]
    Invite(#[from] rhydesk_invite::DecodeError),
    #[error("words rejected: {0}")]
    Words(#[from] rhydesk_invite::WordsError),
    #[error("envelope rejected: {0}")]
    Envelope(#[from] rhydesk_invite::EnvelopeQrError),
    #[error("discovery failed: {0}")]
    Discovery(#[from] rhydesk_discovery::DiscoveryError),
    #[error(transparent)]
    Computers(#[from] rhydesk_directory::ComputersError),
    #[error(transparent)]
    Access(#[from] rhydesk_directory::AccessError),
    #[error(transparent)]
    Grant(#[from] rhydesk_directory::GrantStoreError),
    #[error("vault error: {0}")]
    Vault(#[from] rhydesk_identity::VaultError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// The portable core's failures map onto the CLI's: a moved preface or route
/// module keeps its own error type, and `?` lifts it into [`CliError`] unchanged.
impl From<CoreError> for CliError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Io(error) => CliError::Io(error),
            CoreError::Transport(error) => CliError::Transport(error),
            CoreError::Computers(error) => CliError::Computers(error),
            CoreError::Protocol(message) => CliError::Protocol(message),
            CoreError::Argument(message) => CliError::Argument(message),
            CoreError::Json(error) => CliError::Json(error),
        }
    }
}

/// The scope flag names in canonical order, for display.
pub(crate) fn scope_names(scope: rhydesk_directory::ScopeFlags) -> Vec<String> {
    use rhydesk_directory::ScopeFlag;
    scope
        .flags()
        .into_iter()
        .map(|flag| match flag {
            ScopeFlag::View => "view".to_string(),
            ScopeFlag::Control => "control".to_string(),
            ScopeFlag::Clipboard => "clipboard".to_string(),
        })
        .collect()
}

/// Where this machine keeps its identity and directory files:
/// `$XDG_DATA_HOME/rhydesk`, defaulting to `~/.local/share/rhydesk`. On Windows
/// the per-user local app data directory (task rd29) — not roaming, so the
/// identity does not follow the account to another machine.
pub fn data_dir() -> Result<PathBuf, CliError> {
    #[cfg(target_os = "windows")]
    let base: PathBuf = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| CliError::Argument("LOCALAPPDATA is not set".into()))?;
    #[cfg(not(target_os = "windows"))]
    let base: PathBuf = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| CliError::Argument("neither XDG_DATA_HOME nor HOME is set".into()))?;
    Ok(base.join("rhydesk"))
}

/// Load this install's identity and its Noise static secret from the vault;
/// a missing vault is the "run `rhydesk init` first" error. The static secret
/// rebuilds the install's persistent [`StaticKeys`], so invitations signed by
/// this install carry a key it can reproduce.
pub(crate) fn load_identity(data_dir: &Path) -> Result<(Identity, [u8; 32]), CliError> {
    let vault = Vault::new(data_dir);
    match vault.load() {
        Ok(pair) => Ok(pair),
        Err(VaultError::Missing) => Err(CliError::NotInitialized),
        Err(VaultError::Io(error)) => Err(CliError::Io(error)),
        Err(other) => Err(CliError::Argument(other.to_string())),
    }
}

/// The local host name, used as the default display name.
pub fn local_hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty() && name.chars().count() <= 64)
        .unwrap_or_else(|| "rhYdesk".to_string())
}

/// The name this install sends for itself when it pairs (issue #16): the
/// display name its first run chose, else the hostname. `add` labels the
/// claimant with it, so the host shows a name a person picked instead of a
/// hostname like "bigboy".
pub fn claimant_name(data_dir: &Path) -> String {
    installed_name(data_dir).unwrap_or_else(local_hostname)
}

/// The display name in this install's `machine.json` - the record the app's
/// first run writes - when the file is there and carries a usable name. A
/// record that cannot be read is no reason to fail a pairing.
fn installed_name(data_dir: &Path) -> Option<String> {
    let contents = fs::read(data_dir.join("machine.json")).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&contents).ok()?;
    rhydesk_directory::validate_name(record.get("display_name")?.as_str()?).ok()
}

/// Lowercase hex display.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Parse lowercase or uppercase hex; odd length or non-hex is `None`.
pub(crate) fn hex_decode(text: &str) -> Option<Vec<u8>> {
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
    fn hex_round_trips() {
        let bytes = [0x00, 0x0f, 0xff, 0xa5];
        let encoded = hex_encode(&bytes);
        assert_eq!(encoded, "000fffa5");
        assert_eq!(hex_decode(&encoded), Some(bytes.to_vec()));
        assert_eq!(hex_decode(&encoded.to_uppercase()), Some(bytes.to_vec()));
    }

    #[test]
    fn hex_decode_rejects_odd_length_and_non_hex() {
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode(""), Some(Vec::new()));
    }

    #[test]
    fn data_dir_follows_xdg_data_home() {
        // The environment is process-wide; this test only checks the shape.
        let dir = data_dir();
        assert!(dir.is_ok());
        assert!(dir.unwrap().ends_with("rhydesk"));
    }
}
