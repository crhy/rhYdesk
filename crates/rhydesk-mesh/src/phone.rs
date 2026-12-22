//! Inviting a phone to the owner's mesh (task rd58c, issue #26): the host's
//! share QR carries the owner's own Headscale login server URL and a single-use
//! preauth key, so the phone joins the owner's mesh through the built-in client
//! - no Tailscale app, no VPN permission, no third-party coordination server.
//!
//! Three rules hold the invite:
//!
//! * the phone's mesh user is tagged: its name starts with [`PHONE_USER_PREFIX`],
//!   so phone invites are recognisable among the owner's mesh users and nothing
//!   else is ever expired or listed as a phone;
//! * the preauth key is single-use and short-lived: the headscale CLI creates it
//!   non-reusable and it expires after [`PHONE_INVITE_KEY_EXPIRY`] (fifteen
//!   minutes); a stale or used key is refused by Headscale itself at join time;
//! * the key is secret: it is never logged and is zeroized on drop, like every
//!   other secret in the workspace.
//!
//! Everything runs through the pinned headscale CLI on the owner's unix socket
//! ([`crate::invite`]); the database is never touched. The owner pointer
//! ([`MeshOwnerPointer`]) is what lets the host CLI and the app find the owner's
//! binary and data directory without extra flags.

use std::fmt;
use std::path::{Path, PathBuf};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::invite::{
    config_string_value, headscale_cli, json_str, json_u64, login_server, validate_member_name,
};
use crate::pin::verify_binary;
use crate::MeshError;

/// How long a phone invite key stays valid: fifteen minutes (task rd58c). The
/// key is single use - the headscale CLI creates it non-reusable unless asked
/// otherwise, and nothing here asks.
pub const PHONE_INVITE_KEY_EXPIRY: &str = "15m";

/// The phone mesh user tag: every phone invite user is named
/// `phone-<random>`, so the owner's phone invites are recognisable among the
/// mesh users and only phone users are ever listed or expired here.
pub const PHONE_USER_PREFIX: &str = "phone-";

/// One phone invite (task rd58c): the tagged mesh user, the owner's login
/// server URL and the single-use preauth key that carries it into the share
/// QR. The auth key is secret - single use and short-lived: never log it,
/// zeroize on drop. The login server URL and the user tag are public
/// information of the owner's own mesh.
#[derive(Clone, Eq, PartialEq)]
pub struct PhoneInvite {
    /// The phone's mesh user name (`phone-<random>`), the phone tag.
    username: String,
    /// The owner's Headscale login server URL. Public: safe to log.
    login_server: String,
    /// The single-use preauth key. Secret: never log it, zeroize on drop.
    auth_key: String,
    /// The preauth key's id, which [`cancel_phone_key`] expires.
    key_id: u64,
}

impl PhoneInvite {
    /// The phone's mesh user name (`phone-<random>`). Public: safe to log.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The owner's Headscale login server URL. Public: safe to log.
    pub fn login_server(&self) -> &str {
        &self.login_server
    }

    /// The single-use preauth key. Read-only access; never log it.
    pub fn auth_key(&self) -> &str {
        &self.auth_key
    }

    /// The preauth key's id, for [`cancel_phone_key`].
    pub fn key_id(&self) -> u64 {
        self.key_id
    }
}

impl Drop for PhoneInvite {
    fn drop(&mut self) {
        self.auth_key.zeroize();
    }
}

impl fmt::Debug for PhoneInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneInvite")
            .field("username", &self.username)
            .field("login_server", &self.login_server)
            .field("key_id", &self.key_id)
            .field("auth_key", &"[redacted]")
            .finish()
    }
}

/// One phone that joined the owner's mesh (task rd58c): its tagged mesh user
/// and its node, which [`revoke_phone_node`] expires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PhoneNode {
    /// The phone's mesh user name (`phone-<random>`).
    pub username: String,
    /// The node's id, which [`revoke_phone_node`] expires.
    pub node_id: u64,
    /// The node's hostname as Headscale reports it.
    pub hostname: String,
}

/// The owner's mesh setup as the host CLI and the app find it: the pinned
/// headscale binary and the data directory its configuration lives in
/// (task rd58c). Written into the rhYdesk directory by the owner setup so
/// neither caller needs extra flags.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeshOwnerPointer {
    /// The pinned headscale binary the owner runs.
    pub binary: PathBuf,
    /// The owner's mesh data directory (config.yaml and mesh.json live here).
    pub data_dir: PathBuf,
}

/// The file name of the owner pointer inside the rhYdesk directory.
pub const OWNER_POINTER_FILE: &str = "mesh-owner.json";

impl MeshOwnerPointer {
    /// The pointer's path inside the rhYdesk directory.
    pub fn path(directory: &Path) -> PathBuf {
        directory.join(OWNER_POINTER_FILE)
    }

    /// The owner's Headscale configuration path inside the data directory.
    pub fn config_path(&self) -> PathBuf {
        self.data_dir.join("config.yaml")
    }

    /// Load the owner pointer; `Ok(None)` when this machine is not the mesh
    /// owner (no pointer) - the phone invite flows then have nothing to carry.
    pub fn load(directory: &Path) -> Result<Option<MeshOwnerPointer>, MeshError> {
        let path = Self::path(directory);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let pointer: MeshOwnerPointer = serde_json::from_slice(&bytes)?;
                Ok(Some(pointer))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Write the owner pointer into the rhYdesk directory.
    pub fn save(directory: &Path, pointer: &MeshOwnerPointer) -> Result<(), MeshError> {
        std::fs::create_dir_all(directory)?;
        std::fs::write(Self::path(directory), serde_json::to_vec_pretty(pointer)?)?;
        Ok(())
    }
}

/// The mesh owner of the rhYdesk directory `directory`, resolved for a phone
/// invite (task rd58c): `Some` with the headscale binary and its config path
/// when this machine is the mesh owner and the mesh is enabled; `None` when
/// there is no owner pointer (this machine is not the mesh owner, so there is
/// no mesh invite to carry). An error when the pointer exists but the mesh is
/// disabled or the owner configuration is missing - the caller reports why.
pub fn mesh_owner_for_invite(directory: &Path) -> Result<Option<(PathBuf, PathBuf)>, MeshError> {
    let Some(pointer) = MeshOwnerPointer::load(directory)? else {
        return Ok(None);
    };
    if !mesh_enabled(&pointer.data_dir)? {
        return Err(MeshError::Argument(
            "the mesh is not enabled on this machine; turn it on before inviting a phone"
                .to_string(),
        ));
    }
    let config = pointer.config_path();
    if !config.is_file() {
        return Err(MeshError::Argument(format!(
            "{} not found - run the owner setup first",
            config.display()
        )));
    }
    Ok(Some((pointer.binary, config)))
}

/// Whether the mesh is enabled in the owner data directory's settings record.
fn mesh_enabled(data_dir: &Path) -> Result<bool, MeshError> {
    let settings = crate::config::settings_path(data_dir);
    match std::fs::read_to_string(&settings) {
        Ok(text) => {
            let settings: crate::config::MeshSettings = serde_json::from_str(&text)?;
            Ok(settings.enabled)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Invite one phone to the owner's mesh (task rd58c). `binary` is the pinned
/// headscale program (verified against `expected_sha256` before it runs, like
/// every other start in this crate), `config_path` the owner configuration the
/// CLI reads its unix socket and server URL from. Creates a mesh user tagged
/// [`PHONE_USER_PREFIX`] and a single-use preauth key that expires after
/// [`PHONE_INVITE_KEY_EXPIRY`], and returns the phone invite: the login server
/// URL and the single-use key for the share QR.
pub fn invite_phone(
    binary: &Path,
    config_path: &Path,
    expected_sha256: &str,
) -> Result<PhoneInvite, MeshError> {
    verify_binary(binary, expected_sha256)?;
    let config = std::fs::read_to_string(config_path)?;
    let server_url = config_string_value(&config, "server_url").ok_or_else(|| {
        MeshError::Argument(format!(
            "{} has no server_url - run the owner setup first",
            config_path.display()
        ))
    })?;
    let username = phone_username()?;
    let created = headscale_cli(binary, config_path, &["users", "create", &username])?;
    let user_id = json_u64(&created, "id").ok_or_else(|| {
        MeshError::Argument("the headscale CLI did not report the new user's id".to_string())
    })?;
    let key = headscale_cli(
        binary,
        config_path,
        &[
            "preauthkeys",
            "create",
            "--user",
            &user_id.to_string(),
            "--expiration",
            PHONE_INVITE_KEY_EXPIRY,
        ],
    )?;
    let key_id = json_u64(&key, "id").ok_or_else(|| {
        MeshError::Argument("the headscale CLI did not report the preauth key's id".to_string())
    })?;
    let auth_key = json_str(&key, "key").ok_or_else(|| {
        MeshError::Argument("the headscale CLI did not report the preauth key".to_string())
    })?;
    Ok(PhoneInvite {
        username,
        login_server: login_server(&server_url).to_string(),
        auth_key,
        key_id,
    })
}

/// A fresh phone mesh user name: the [`PHONE_USER_PREFIX`] tag plus bytes from
/// the OS random source, so every invite is distinct and unguessable. The
/// result always passes headscale's username rule (a letter, then letters,
/// digits and hyphens), which [`invite_phone`] relies on.
fn phone_username() -> Result<String, MeshError> {
    let mut bytes = [0u8; 6];
    OsRng.fill_bytes(&mut bytes);
    let mut username = String::with_capacity(PHONE_USER_PREFIX.len() + bytes.len() * 2);
    username.push_str(PHONE_USER_PREFIX);
    for byte in bytes {
        use std::fmt::Write;
        write!(&mut username, "{byte:02x}")
            .map_err(|error| MeshError::Argument(error.to_string()))?;
    }
    validate_member_name(&username)?;
    Ok(username)
}

/// Expire a phone invite's preauth key now (task rd58c): the host UI's Cancel
/// on a pending invite. The key is single use and short-lived anyway, but
/// cancelling it at once closes the fifteen-minute window early, so a key the
/// owner abandoned can never be spent.
pub fn cancel_phone_key(
    binary: &Path,
    config_path: &Path,
    key_id: u64,
    expected_sha256: &str,
) -> Result<(), MeshError> {
    verify_binary(binary, expected_sha256)?;
    let key_id = key_id.to_string();
    headscale_cli(
        binary,
        config_path,
        &["preauthkeys", "expire", "-i", &key_id],
    )?;
    Ok(())
}

/// The phones that joined the owner's mesh (task rd58c): every mesh user tagged
/// [`PHONE_USER_PREFIX`] that has a node, with the node's id and hostname. The
/// host UI lists them with a Revoke. Only the CLI is asked, never the database.
pub fn phone_nodes(
    binary: &Path,
    config_path: &Path,
    expected_sha256: &str,
) -> Result<Vec<PhoneNode>, MeshError> {
    verify_binary(binary, expected_sha256)?;
    let users = headscale_cli(binary, config_path, &["users", "list"])?;
    let mut phones = Vec::new();
    for username in phone_usernames(&users) {
        let listing = headscale_cli(binary, config_path, &["nodes", "list", "-u", &username])?;
        for node in listing_array(&listing) {
            let Some(node_id) = json_id(&node) else {
                continue;
            };
            phones.push(PhoneNode {
                username: username.clone(),
                node_id,
                hostname: json_name(&node).unwrap_or_default(),
            });
        }
    }
    Ok(phones)
}

/// Whether the mesh address `address` belongs to the phone user `username`:
/// only then is a claim from that address the phone the invite was made for.
pub fn phone_has_address(
    binary: &Path,
    config_path: &Path,
    username: &str,
    address: std::net::IpAddr,
    expected_sha256: &str,
) -> Result<bool, MeshError> {
    verify_binary(binary, expected_sha256)?;
    let listing = headscale_cli(binary, config_path, &["nodes", "list", "-u", username])?;
    Ok(listing_array(&listing)
        .iter()
        .any(|node| holds_address(node, address)))
}

/// Headscale's field names have drifted across versions, so any string in the
/// node that parses to the same address counts.
fn holds_address(value: &serde_json::Value, address: std::net::IpAddr) -> bool {
    match value {
        serde_json::Value::String(text) => text.parse() == Ok(address),
        serde_json::Value::Array(items) => items.iter().any(|item| holds_address(item, address)),
        serde_json::Value::Object(fields) => {
            fields.values().any(|field| holds_address(field, address))
        }
        _ => false,
    }
}

/// Expire (log out) a phone node now (task rd58c): the host UI's Revoke on a
/// joined phone. Expiring forces the phone to reauthenticate; with the
/// single-use invite key already spent, the phone is off the mesh.
pub fn revoke_phone_node(
    binary: &Path,
    config_path: &Path,
    node_id: u64,
    expected_sha256: &str,
) -> Result<(), MeshError> {
    verify_binary(binary, expected_sha256)?;
    let node_id = node_id.to_string();
    headscale_cli(binary, config_path, &["nodes", "expire", "-i", &node_id])?;
    Ok(())
}

/// The mesh user names tagged [`PHONE_USER_PREFIX`] from a `users list -o json`
/// listing. Headscale's field names have drifted across versions, so the walk
/// is by content: any string field equal to a `phone-` name is a phone user.
fn phone_usernames(listing: &str) -> Vec<String> {
    listing_array(listing)
        .iter()
        .filter_map(json_name)
        .filter(|name| name.starts_with(PHONE_USER_PREFIX))
        .collect()
}

/// The JSON array of objects from a headscale CLI listing: the shape the
/// pinned CLI emits is a bare array, but a one-key object wrapping an array is
/// accepted too, so a format drift does not silently drop every phone.
fn listing_array(text: &str) -> Vec<serde_json::Value> {
    if let Ok(values) = serde_json::from_str::<Vec<serde_json::Value>>(text) {
        return values;
    }
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text) {
        for value in map.values() {
            if let Some(items) = value.as_array() {
                return items.clone();
            }
        }
    }
    Vec::new()
}

/// The `id` of a node or user object, whether Headscale reports it as a number
/// or a string (the field type has drifted across versions).
fn json_id(value: &serde_json::Value) -> Option<u64> {
    match value.get("id")? {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// The `name` of a node or user object, when present.
fn json_name(value: &serde_json::Value) -> Option<String> {
    value
        .get("name")
        .and_then(|name| name.as_str())
        .map(str::to_string)
}

// The fake headscale these tests drive is a POSIX shell script run through
// /bin/sh and made executable (the rd38 pattern invite.rs uses), so every
// phone test runs on Unix only. The production flow is unchanged on Windows;
// its coverage needs a Windows fake CLI the harness does not have.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sha256_of;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-phone-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A fake headscale CLI: a shell script that records every argument it
    /// receives and answers with canned JSON, so the tests never need the
    /// network or the real binary. Written through a short-lived `/bin/sh`
    /// subprocess (the rd40b pattern) so the test never holds a write fd on it.
    fn fake_headscale(dir: &Path, record: &Path, script: &str) -> PathBuf {
        let binary = dir.join("fake-headscale");
        let contents = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\n{script}",
            record.display()
        );
        let staging = dir.join("fake-headscale.staging");
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&binary)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(contents.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        binary
    }

    fn owner_config(dir: &Path, server_url: &str) -> PathBuf {
        let config = dir.join("config.yaml");
        std::fs::write(
            &config,
            format!(
                "server_url: \"{server_url}\"\nunix_socket: \"{}/headscale.sock\"\n",
                dir.display()
            ),
        )
        .unwrap();
        config
    }

    fn recorded(record: &Path) -> Vec<String> {
        std::fs::read_to_string(record)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn invite_phone_creates_a_tagged_user_and_a_single_use_fifteen_minute_key() {
        let dir = temp_dir("invite");
        let record = dir.join("args.txt");
        // The fake CLI: `users create` answers a user id, `preauthkeys create`
        // answers a key id and the single-use key.
        let binary = fake_headscale(
            &dir,
            &record,
            "case \"$*\" in\n  *\"users create\"*) echo '{\"id\": 7, \"name\": \"phone-abc\"}' ;;\n  *preauthkeys*) echo '{\"id\": 3, \"key\": \"nodekey-xyz\", \"reusable\": false}' ;;\nesac\n",
        );
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        let invite = invite_phone(&binary, &config, &expected).unwrap();
        assert!(
            invite.username().starts_with(PHONE_USER_PREFIX),
            "the phone user must be tagged: {}",
            invite.username()
        );
        assert_eq!(invite.login_server(), "https://owner.example");
        assert_eq!(invite.auth_key(), "nodekey-xyz");
        assert_eq!(invite.key_id(), 3);
        let args = recorded(&record);
        assert!(
            args.windows(2)
                .any(|w| w == ["--expiration", PHONE_INVITE_KEY_EXPIRY]),
            "the key must expire after fifteen minutes: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "--reusable"),
            "the key must stay single use: {args:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invite_phone_keeps_a_non_default_port_in_the_login_server() {
        let dir = temp_dir("port");
        let record = dir.join("args.txt");
        let binary = fake_headscale(
            &dir,
            &record,
            "case \"$*\" in\n  *\"users create\"*) echo '{\"id\": 7}' ;;\n  *preauthkeys*) echo '{\"id\": 3, \"key\": \"k\"}' ;;\nesac\n",
        );
        let config = owner_config(&dir, "https://127.0.0.1:8443");
        let expected = sha256_of(&binary).unwrap();
        let invite = invite_phone(&binary, &config, &expected).unwrap();
        assert_eq!(invite.login_server(), "https://127.0.0.1:8443");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invite_phone_refuses_a_binary_that_is_not_the_pin() {
        let dir = temp_dir("tamper");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record, "exit 0\n");
        let config = owner_config(&dir, "https://owner.example:443");
        match invite_phone(&binary, &config, crate::HEADSCALE_SHA256) {
            Err(MeshError::HashMismatch { .. }) => {}
            other => panic!("a non-pinned binary must be refused, got {other:?}"),
        }
        assert!(
            !record.exists(),
            "the CLI must never run a non-pinned binary"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn phone_usernames_are_always_tagged_and_pass_the_mesh_name_rule() {
        // The generated name is the phone tag plus OS-random hex, so it is
        // always distinct and always a valid mesh name.
        for _ in 0..16 {
            let username = phone_username().unwrap();
            assert!(username.starts_with(PHONE_USER_PREFIX));
            validate_member_name(&username).expect("a generated phone name must be valid");
        }
    }

    #[test]
    fn phone_nodes_lists_only_tagged_phone_users_that_joined() {
        let dir = temp_dir("nodes");
        let record = dir.join("args.txt");
        // users list carries a phone user and a non-phone member; the phone
        // user has one node, the member is never queried.
        let binary = fake_headscale(
            &dir,
            &record,
            "case \"$*\" in\n  *\"users list\"*) echo '[{\"id\": 1, \"name\": \"phone-abc\"}, {\"id\": 2, \"name\": \"laptop\"}]' ;;\n  *\"nodes list\"*) echo '[{\"id\": 42, \"name\": \"pixel\"}]' ;;\nesac\n",
        );
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        let phones = phone_nodes(&binary, &config, &expected).unwrap();
        assert_eq!(
            phones.len(),
            1,
            "only the tagged phone user's node is listed"
        );
        assert_eq!(phones[0].username, "phone-abc");
        assert_eq!(phones[0].node_id, 42);
        assert_eq!(phones[0].hostname, "pixel");
        let args = recorded(&record);
        assert!(
            !args.iter().any(|a| a == "laptop"),
            "a non-phone user must never be queried: {args:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_phone_key_expires_the_key_by_id() {
        let dir = temp_dir("cancel");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record, "exit 0\n");
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        cancel_phone_key(&binary, &config, 3, &expected).unwrap();
        let args = recorded(&record);
        assert!(
            args.windows(4)
                .any(|w| w == ["preauthkeys", "expire", "-i", "3"]),
            "cancel must expire the preauth key by id: {args:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn revoke_phone_node_expires_the_node_by_id() {
        let dir = temp_dir("revoke");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record, "exit 0\n");
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        revoke_phone_node(&binary, &config, 42, &expected).unwrap();
        let args = recorded(&record);
        assert!(
            args.windows(4)
                .any(|w| w == ["nodes", "expire", "-i", "42"]),
            "revoke must expire the node by id: {args:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_owner_pointer_round_trips_and_is_absent_when_unwritten() {
        let dir = temp_dir("pointer");
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        assert!(MeshOwnerPointer::load(&directory).unwrap().is_none());
        let pointer = MeshOwnerPointer {
            binary: dir.join("headscale"),
            data_dir: dir.join("owner"),
        };
        MeshOwnerPointer::save(&directory, &pointer).unwrap();
        let loaded = MeshOwnerPointer::load(&directory)
            .unwrap()
            .expect("the pointer");
        assert_eq!(loaded, pointer);
        assert_eq!(loaded.config_path(), dir.join("owner").join("config.yaml"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_mesh_invite_needs_the_owner_pointer_and_an_enabled_mesh() {
        let dir = temp_dir("owner-invite");
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        // No pointer: this machine is not the mesh owner.
        assert!(mesh_owner_for_invite(&directory).unwrap().is_none());
        // Pointer, but the mesh is not enabled: a refusal, not a silent drop.
        let data_dir = dir.join("owner");
        MeshOwnerPointer::save(
            &directory,
            &MeshOwnerPointer {
                binary: dir.join("headscale"),
                data_dir: data_dir.clone(),
            },
        )
        .unwrap();
        assert!(mesh_owner_for_invite(&directory).is_err());
        // Pointer and an enabled mesh with a config: the owner is resolved.
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join("config.yaml"), "server_url: \"https://o\"\n").unwrap();
        std::fs::write(
            crate::config::settings_path(&data_dir),
            r#"{"enabled": true}"#,
        )
        .unwrap();
        let (binary, config) = mesh_owner_for_invite(&directory)
            .unwrap()
            .expect("the owner");
        assert_eq!(binary, dir.join("headscale"));
        assert_eq!(config, data_dir.join("config.yaml"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_phone_debug_never_shows_the_auth_key() {
        let invite = PhoneInvite {
            username: "phone-abc".to_string(),
            login_server: "https://owner.example".to_string(),
            auth_key: "super-secret-key".to_string(),
            key_id: 3,
        };
        let debug = format!("{invite:?}");
        assert!(debug.contains("phone-abc"));
        assert!(debug.contains("https://owner.example"));
        assert!(
            !debug.contains("super-secret-key"),
            "the auth key must never appear in Debug: {debug}"
        );
    }
}
