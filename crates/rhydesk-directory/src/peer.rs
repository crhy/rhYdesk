use std::fmt;

use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};

use crate::system::System;

/// The verified platform of a paired computer (design section 01: cards show
/// the platform; the value is what the pairing verified, never a guess).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Linux,
    Windows,
    Android,
    Unknown,
}

impl Platform {
    /// The display name of the platform.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows => "Windows",
            Self::Android => "Android",
            Self::Unknown => "Unknown",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a remembered working address was learned (design direct-p2p.md §6).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteKind {
    /// Learned from a live session: the address the peer answered on.
    Observed,
    /// Handed over by the phone or a paired device while pairing or reconnecting
    /// (design §6.2 and §6.3): addresses only, never session data.
    Given,
}

/// One remembered working address (task dp3 step 3): where it is, when it last
/// worked, and how it was learned. Kept newest first, at most [`MAX_ROUTES`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RouteEntry {
    pub addr: String,
    pub when: u64,
    pub kind: RouteKind,
}

/// One computer in the outgoing list (design sections 01 and 06,
/// "Records and recovery"): what the local machine knows about a peer it can
/// connect to. Stored in `computers.json`.
///
/// The record is anchored by the device ID; the public key is kept beside it
/// so a peer whose key changed can be flagged [`Computers::update_public_key`]
/// as IdentityChanged and blocked until explicitly replaced. The static
/// Noise X25519 key is kept beside it too: this machine pins it when it
/// initiates a session to the peer, so the handshake authenticates that exact
/// host. Renaming only ever changes [`PeerRecord::alias`].
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PeerRecord {
    pub(crate) device_id: DeviceId,
    #[serde(with = "crate::hex")]
    pub(crate) public_key: [u8; 32],
    #[serde(with = "crate::hex")]
    pub(crate) static_key: [u8; 32],
    pub(crate) alias: String,
    pub(crate) advertised_name: String,
    pub(crate) platform: Platform,
    pub(crate) pinned: bool,
    pub(crate) routes: Vec<String>,
    /// The last working addresses with their time and kind (task dp3 step 3),
    /// newest first, at most eight. Additive: an older computer file without it
    /// loads with an empty log. Cleared when the pairing is removed.
    #[serde(default)]
    pub(crate) route_log: Vec<RouteEntry>,
    #[serde(default)]
    pub(crate) manual_routes: Vec<String>,
    pub(crate) last_authenticated: Option<u64>,
    pub(crate) grant_ref: Option<DeviceId>,
    pub(crate) identity_changed: bool,
    /// The pairing ticket the phone passed on with this computer (issue #39
    /// step 3): the client presents it on connect, so the host lets it in on
    /// the grant the ticket's own use issued. Older computer files read as
    /// ticketless.
    #[serde(default)]
    pub(crate) ticket: Option<Vec<u8>>,
    /// Whether the owner renamed this computer by hand (issue #5 step 4): a
    /// renamed record keeps the name the owner chose, and the name a device says
    /// it goes by never overwrites it. Older computer files read as not renamed.
    #[serde(default)]
    pub(crate) renamed: bool,
    /// What this computer runs (issue #5), learned from its last connection: the
    /// family, the distribution and the families it derives from. `None` for a
    /// computer that has not said yet, or one from before the field: the list
    /// shows the plain monitor then. Refreshed at every connection.
    #[serde(default)]
    pub(crate) system: Option<System>,
}

impl PeerRecord {
    /// A record for a paired peer. The alias and advertised name are stored
    /// as given; [`crate::Computers::add`] enforces the name rules.
    /// `static_key` is the peer's static Noise X25519 public key, learned
    /// during the handshake and pinned on every later session this machine
    /// initiates to the peer.
    pub fn new(
        device_id: DeviceId,
        public_key: [u8; 32],
        static_key: [u8; 32],
        alias: &str,
        advertised_name: &str,
        platform: Platform,
    ) -> Self {
        Self {
            device_id,
            public_key,
            static_key,
            alias: alias.to_string(),
            advertised_name: advertised_name.to_string(),
            platform,
            pinned: false,
            routes: Vec::new(),
            route_log: Vec::new(),
            manual_routes: Vec::new(),
            last_authenticated: None,
            grant_ref: None,
            identity_changed: false,
            ticket: None,
            renamed: false,
            system: None,
        }
    }

    /// The pinned device ID anchoring this record.
    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// The 32-byte public key verified for this peer.
    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    /// The peer's static Noise X25519 public key, pinned when this machine
    /// initiates a session to the peer.
    pub fn static_key(&self) -> &[u8; 32] {
        &self.static_key
    }

    /// The local alias shown in the computer list.
    pub fn alias(&self) -> &str {
        &self.alias
    }

    /// The name the peer advertises about itself.
    pub fn advertised_name(&self) -> &str {
        &self.advertised_name
    }

    /// The verified platform.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Whether the peer is pinned (favorites list first).
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// The last good routes, most recent first, at most eight.
    pub fn routes(&self) -> &[String] {
        &self.routes
    }

    /// The last working addresses with their time and kind (task dp3 step 3),
    /// newest first, at most eight.
    pub fn route_log(&self) -> &[RouteEntry] {
        &self.route_log
    }

    /// The manual routes the user supplied for this peer, in the order added
    /// (design 04: "user-supplied reachable addresses"). Every entry has the
    /// validated shape `ip:port`, `[ipv6]:port` or `name:port`; a DNS name is
    /// resolved only when a session dials it.
    pub fn manual_routes(&self) -> &[String] {
        &self.manual_routes
    }

    /// When the peer last authenticated successfully, in Unix seconds.
    pub fn last_authenticated(&self) -> Option<u64> {
        self.last_authenticated
    }

    /// The device ID of the access grant governing this peer, if any.
    /// The grant is looked up by subject in the access list; `None` means no
    /// grant references this peer.
    pub fn grant_ref(&self) -> Option<DeviceId> {
        self.grant_ref
    }

    /// Whether the peer's public key changed since it was last verified;
    /// a flagged record is blocked until explicitly replaced.
    pub fn is_identity_changed(&self) -> bool {
        self.identity_changed
    }

    /// The pairing ticket passed on with this computer (issue #39 step 3),
    /// when the wallet bundle carried one for it.
    pub fn ticket(&self) -> Option<&[u8]> {
        self.ticket.as_deref()
    }

    /// Whether the owner renamed this computer by hand (issue #5 step 4): a
    /// renamed record keeps that name when the device says a different one.
    pub fn is_renamed(&self) -> bool {
        self.renamed
    }

    /// What this computer runs, learned from its last connection (issue #5).
    /// `None` when it has not said yet: the list shows the plain monitor.
    pub fn system(&self) -> Option<&System> {
        self.system.as_ref()
    }
}
