//! The optional managed mesh (design section 05, "Managed mesh setup"): a
//! version-pinned Headscale coordination server on one owner PC and a
//! Tailscale client on the members, with a default-deny ACL policy generated
//! from the rhYdesk directory and no public DERP.
//!
//! Three rules hold the mesh to the design:
//!
//! * the owner PC runs the pinned binary only - [`pin`] verifies the sha256
//!   recorded in [`crate::HEADSCALE_PIN_FILE`] before anything starts, and
//!   [`config`] renders a Headscale configuration whose embedded DERP runs on
//!   the owner PC only (loopback STUN) and lists no public DERP regions;
//! * the policy is default-deny: [`policy`] turns every live rhYdesk grant
//!   into one allow rule to the daemon's desk port, and a directory without
//!   grants yields an empty rule set, which Headscale reads as deny-all;
//! * mesh membership never authorizes control: the mesh is transport only,
//!   and a session still needs the rhYdesk grant the host daemon checks at
//!   hello (the daemon refuses a mesh peer without a grant - see the
//!   rhydesk-daemon hub tests).
//!
//! Off by default: nothing here runs unless the user starts it. [`config`]
//! carries the [`MeshSettings`] record whose `enabled` flag defaults to
//! false; [`service`] starts the owner process only through an explicit call.

pub mod config;
pub mod invite;
pub mod owner;
pub mod pairing;
pub mod phone;
pub mod pin;
pub mod policy;
pub mod prereq;
pub mod service;

pub use config::{MeshSettings, OwnerConfig};
pub use invite::{invite_member, issue_member_key};
pub use pairing::{bind_phone, PairingWindow, PAIRING_WINDOW_SECS};
pub use phone::{
    cancel_phone_key, invite_phone, mesh_owner_for_invite, phone_has_address, phone_nodes,
    revoke_phone_node, MeshOwnerPointer, PhoneInvite, PhoneNode, OWNER_POINTER_FILE,
    PHONE_INVITE_KEY_EXPIRY, PHONE_USER_PREFIX,
};
pub use pin::{verify_binary, HEADSCALE_SHA256, HEADSCALE_VERSION};
pub use policy::{
    mesh_username, policy_for_directory, policy_for_directory_with_clock, render_policy, MeshRule,
    DESK_PORT,
};
pub use service::{check_running_owner, running_headscale_config, spawn, spawn_pinned};

use std::path::Path;
use thiserror::Error;

/// The file recording the pinned release (version, sha256, asset name).
pub const HEADSCALE_PIN_FILE: &str = include_str!("../headscale.pin");

/// Every error the mesh crate reports.
#[derive(Debug, Error)]
pub enum MeshError {
    #[error("mesh I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("mesh JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("rhYdesk directory error: {0}")]
    Directory(#[from] rhydesk_directory::AccessError),
    #[error("{} is not the pinned binary: expected sha256 {expected}, found {found}", .path.display())]
    HashMismatch {
        path: std::path::PathBuf,
        expected: String,
        found: String,
    },
    #[error("{0}")]
    Argument(String),
}

/// The sha256 of `path`, lower-case hex.
pub fn sha256_of(path: &Path) -> Result<String, MeshError> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path)?;
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        write!(&mut text, "{byte:02x}").map_err(|error| MeshError::Argument(error.to_string()))?;
    }
    Ok(text)
}
