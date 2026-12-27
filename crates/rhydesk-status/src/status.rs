//! The status word shown for each peer in the computer list (design section
//! 04, "What the status means").

use std::fmt;
use std::time::Duration;

/// Design 04: "Online requires an authenticated response within 45 seconds."
pub const ONLINE_WINDOW: Duration = Duration::from_secs(45);

/// The route an authenticated response arrived over. Design 04: "Display Local
/// network, Direct or Mesh direct."
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Path {
    LocalNetwork,
    Direct,
    MeshDirect,
}

impl Path {
    /// The exact words the list shows for this route.
    pub fn as_str(&self) -> &'static str {
        match self {
            Path::LocalNetwork => "Local network",
            Path::Direct => "Direct",
            Path::MeshDirect => "Mesh direct",
        }
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The status of one peer.
///
/// `last_contact` is the time of the peer's last authenticated contact on the
/// injected clock, or `None` when the peer has never authenticated. Design 04:
/// Offline and Unreachable "Show last contact".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Online {
        path: Path,
    },
    /// Carries a pairing ticket and has never authenticated: the client can
    /// connect without the host asking (issue #39 step 2).
    Ready,
    Checking,
    Offline {
        last_contact: Option<Duration>,
    },
    Unreachable {
        last_contact: Option<Duration>,
    },
    Pending,
    AccessRevoked,
    IdentityChanged,
}

impl Status {
    /// True only for [`Status::Online`], whatever the route.
    pub fn is_online(&self) -> bool {
        matches!(self, Status::Online { .. })
    }

    /// The extra explanation shown under the status word. Design 04:
    /// Unreachable gets "No direct route from here."; no other status has a
    /// hint.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Status::Unreachable { .. } => Some("No direct route from here."),
            _ => None,
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = match self {
            Status::Online { .. } => "Online",
            Status::Ready => "Ready",
            Status::Checking => "Checking",
            Status::Offline { .. } => "Offline",
            Status::Unreachable { .. } => "Unreachable",
            Status::Pending => "Pending",
            Status::AccessRevoked => "Access revoked",
            Status::IdentityChanged => "Identity changed",
        };
        f.write_str(word)
    }
}

#[cfg(test)]
mod tests {
    use super::{Path, Status};

    #[test]
    fn display_strings_are_exact() {
        assert_eq!(
            Status::Online {
                path: Path::LocalNetwork
            }
            .to_string(),
            "Online"
        );
        assert_eq!(Status::Checking.to_string(), "Checking");
        assert_eq!(
            Status::Offline { last_contact: None }.to_string(),
            "Offline"
        );
        assert_eq!(
            Status::Unreachable { last_contact: None }.to_string(),
            "Unreachable"
        );
        assert_eq!(Status::Pending.to_string(), "Pending");
        assert_eq!(Status::AccessRevoked.to_string(), "Access revoked");
        assert_eq!(Status::IdentityChanged.to_string(), "Identity changed");
    }

    #[test]
    fn online_displays_the_route_words() {
        // "Display Local network, Direct or Mesh direct."
        assert_eq!(Path::LocalNetwork.to_string(), "Local network");
        assert_eq!(Path::Direct.to_string(), "Direct");
        assert_eq!(Path::MeshDirect.to_string(), "Mesh direct");
        assert_eq!(Path::LocalNetwork.as_str(), "Local network");
        assert_eq!(Path::Direct.as_str(), "Direct");
        assert_eq!(Path::MeshDirect.as_str(), "Mesh direct");
    }

    #[test]
    fn unreachable_explains_no_direct_route_from_here() {
        // "Explain 'No direct route from here.'" - only Unreachable has a hint.
        assert_eq!(
            Status::Unreachable { last_contact: None }.hint(),
            Some("No direct route from here.")
        );
        assert_eq!(Status::Online { path: Path::Direct }.hint(), None);
        assert_eq!(Status::Checking.hint(), None);
        assert_eq!(Status::Offline { last_contact: None }.hint(), None);
        assert_eq!(Status::Pending.hint(), None);
        assert_eq!(Status::AccessRevoked.hint(), None);
        assert_eq!(Status::IdentityChanged.hint(), None);
    }

    #[test]
    fn is_online_only_for_online() {
        assert!(Status::Online {
            path: Path::MeshDirect
        }
        .is_online());
        assert!(!Status::Checking.is_online());
        assert!(!Status::Pending.is_online());
    }
}
