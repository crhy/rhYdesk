//! The per-peer status state machine (design section 04).
//!
//! Status changes only happen on events plus the injected clock. Silence is
//! never Offline: only an authenticated graceful shutdown is. Online decays to
//! Unreachable when the last authenticated response is older than 45 s.

use std::time::Duration;

use crate::event::Event;
use crate::status::{Status, ONLINE_WINDOW};

/// Status of one peer, driven by [`Event`]s at times given by the clock.
#[derive(Clone, Copy, Debug)]
pub struct PeerStatus {
    status: Status,
    last_authenticated: Option<Duration>,
}

impl Default for PeerStatus {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerStatus {
    /// A peer record starts Pending: no confirmed grant yet (design 04).
    pub fn new() -> Self {
        Self {
            status: Status::Pending,
            last_authenticated: None,
        }
    }

    /// A peer record that answered before: Pending, but carrying its last
    /// authenticated contact, so a timeout that follows keeps "Show last
    /// contact" (design 04) instead of losing what is already known.
    pub fn with_last_authenticated(last_authenticated: Option<Duration>) -> Self {
        Self {
            status: Status::Pending,
            last_authenticated,
        }
    }

    /// The status word as last set by an event, without resolving staleness.
    pub fn status(&self) -> Status {
        self.status
    }

    /// When the peer last answered with an authenticated response, or `None`
    /// if it never has.
    pub fn last_authenticated(&self) -> Option<Duration> {
        self.last_authenticated
    }

    /// The status the list shows at time `now`: Online decays to Unreachable
    /// once the last authenticated response is older than 45 s ("Online
    /// requires an authenticated response within 45 seconds"; "Unreachable
    /// follows a timeout or stale evidence").
    pub fn effective_status(&self, now: Duration) -> Status {
        match self.status {
            Status::Online { path } => match self.last_authenticated {
                Some(at) if now.saturating_sub(at) <= ONLINE_WINDOW => Status::Online { path },
                older => Status::Unreachable {
                    last_contact: older,
                },
            },
            other => other,
        }
    }

    /// True only when the peer is Online and its evidence is still fresh: the
    /// online count counts only verified Online peers (design 04).
    pub fn is_verified_online(&self, now: Duration) -> bool {
        self.effective_status(now).is_online()
    }

    /// Apply one event at time `now`. IdentityChanged is sticky until an
    /// explicit [`PeerStatus::repaired`]; every other event moves the status as
    /// the design says.
    pub fn apply(&mut self, event: Event, now: Duration) {
        if self.status == Status::IdentityChanged && event != Event::KeyMismatch {
            // Identity changed blocks reconnection until a new physical or
            // independently verified pairing (design 04).
            return;
        }
        match event {
            Event::AuthenticatedResponse { path } => {
                self.last_authenticated = Some(now);
                self.status = Status::Online { path };
            }
            Event::GracefulShutdown => {
                self.status = Status::Offline {
                    last_contact: Some(now),
                };
            }
            Event::ProbeTimeout => {
                self.status = Status::Unreachable {
                    last_contact: self.last_authenticated,
                };
            }
            Event::AuthenticatedDenial => {
                self.status = Status::AccessRevoked;
            }
            Event::KeyMismatch => {
                self.status = Status::IdentityChanged;
            }
            Event::LaunchOrWakeOrNetworkChange => {
                self.status = Status::Checking;
            }
            Event::NoGrantYet => {
                self.status = Status::Pending;
            }
        }
    }

    /// An explicit re-pair (new physical or independently verified pairing)
    /// clears the sticky IdentityChanged; the peer goes back to Checking so it
    /// is probed again before anything is assumed.
    pub fn repaired(&mut self) {
        if self.status == Status::IdentityChanged {
            self.status = Status::Checking;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::Path;
    use std::time::Duration;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn pending_has_no_confirmed_grant() {
        let mut peer = PeerStatus::new();
        assert_eq!(peer.status(), Status::Pending);
        peer.apply(Event::NoGrantYet, secs(5));
        assert_eq!(peer.status(), Status::Pending);
    }

    #[test]
    fn checking_appears_on_launch_wake_and_network_changes() {
        let mut peer = PeerStatus::new();
        peer.apply(Event::LaunchOrWakeOrNetworkChange, secs(1));
        assert_eq!(peer.status(), Status::Checking);
        // Checking is also what a re-paired peer shows until it answers again.
        let mut changed = PeerStatus::new();
        changed.apply(Event::KeyMismatch, secs(2));
        changed.repaired();
        assert_eq!(changed.status(), Status::Checking);
    }

    #[test]
    fn online_requires_an_authenticated_response_within_45_seconds() {
        let mut peer = PeerStatus::new();
        peer.apply(
            Event::AuthenticatedResponse {
                path: Path::LocalNetwork,
            },
            secs(10),
        );
        let online = Status::Online {
            path: Path::LocalNetwork,
        };
        assert_eq!(peer.effective_status(secs(54)), online);
        // Exactly 45 s after the response is still within the window.
        assert_eq!(peer.effective_status(secs(55)), online);
        // One nanosecond past: stale evidence, and the last contact is kept.
        assert_eq!(
            peer.effective_status(secs(55) + Duration::from_nanos(1)),
            Status::Unreachable {
                last_contact: Some(secs(10))
            }
        );
    }

    #[test]
    fn a_seeded_last_contact_survives_a_timeout_and_is_never_offline() {
        // design 04: "Show last contact" and "Never infer power state from
        // silence". A peer that answered before but cannot be reached now is
        // Unreachable with its last contact kept, never Offline.
        let mut peer = PeerStatus::with_last_authenticated(Some(secs(100)));
        assert_eq!(peer.last_authenticated(), Some(secs(100)));
        peer.apply(Event::ProbeTimeout, secs(700));
        assert_eq!(
            peer.status(),
            Status::Unreachable {
                last_contact: Some(secs(100))
            }
        );
        // A peer with no known contact still shows no last contact.
        let mut fresh = PeerStatus::with_last_authenticated(None);
        fresh.apply(Event::ProbeTimeout, secs(1));
        assert_eq!(fresh.status(), Status::Unreachable { last_contact: None });
    }

    #[test]
    fn unreachable_follows_a_timeout_with_last_contact() {
        let mut peer = PeerStatus::new();
        peer.apply(
            Event::AuthenticatedResponse { path: Path::Direct },
            secs(20),
        );
        peer.apply(Event::ProbeTimeout, secs(30));
        assert_eq!(
            peer.status(),
            Status::Unreachable {
                last_contact: Some(secs(20))
            }
        );
        // A peer that never answered has no last contact to show.
        let mut fresh = PeerStatus::new();
        fresh.apply(Event::ProbeTimeout, secs(1));
        assert_eq!(fresh.status(), Status::Unreachable { last_contact: None });
    }

    #[test]
    fn offline_follows_an_authenticated_graceful_shutdown_and_shows_last_contact() {
        let mut peer = PeerStatus::new();
        peer.apply(
            Event::AuthenticatedResponse {
                path: Path::MeshDirect,
            },
            secs(5),
        );
        peer.apply(Event::GracefulShutdown, secs(40));
        assert_eq!(
            peer.status(),
            Status::Offline {
                last_contact: Some(secs(40))
            }
        );
    }

    #[test]
    fn silence_is_never_offline() {
        // "Never infer power state from silence": only an authenticated
        // graceful shutdown is Offline.
        let mut peer = PeerStatus::new();
        peer.apply(Event::AuthenticatedResponse { path: Path::Direct }, secs(0));
        // Silence past the 45 s window is stale evidence: Unreachable, never
        // Offline, last contact preserved.
        assert_eq!(
            peer.effective_status(secs(46)),
            Status::Unreachable {
                last_contact: Some(secs(0))
            }
        );
        assert_eq!(
            peer.effective_status(secs(600)),
            Status::Unreachable {
                last_contact: Some(secs(0))
            }
        );
        // A peer that was Checking and never answered stays Checking in silence.
        let mut checking = PeerStatus::new();
        checking.apply(Event::LaunchOrWakeOrNetworkChange, secs(0));
        assert_eq!(checking.effective_status(secs(600)), Status::Checking);
    }

    #[test]
    fn access_revoked_follows_an_authenticated_denial() {
        let mut peer = PeerStatus::new();
        peer.apply(Event::AuthenticatedResponse { path: Path::Direct }, secs(1));
        peer.apply(Event::AuthenticatedDenial, secs(2));
        assert_eq!(peer.status(), Status::AccessRevoked);
    }

    #[test]
    fn reachable_does_not_grant_access() {
        // "A reachable device can still require approval": an authenticated
        // response is reachability (Online), never a grant. Only an
        // authenticated denial revokes access.
        let mut peer = PeerStatus::new();
        peer.apply(Event::AuthenticatedResponse { path: Path::Direct }, secs(1));
        assert_eq!(peer.status(), Status::Online { path: Path::Direct });
        assert_ne!(peer.status(), Status::AccessRevoked);
        peer.apply(Event::AuthenticatedDenial, secs(2));
        assert_eq!(peer.status(), Status::AccessRevoked);
    }

    #[test]
    fn identity_changed_is_sticky_until_an_explicit_repair() {
        let mut peer = PeerStatus::new();
        peer.apply(Event::AuthenticatedResponse { path: Path::Direct }, secs(1));
        peer.apply(Event::KeyMismatch, secs(2));
        assert_eq!(peer.status(), Status::IdentityChanged);
        // Reconnection is blocked: responses, launches, shutdowns and denials
        // are all ignored until an explicit re-pair.
        peer.apply(Event::AuthenticatedResponse { path: Path::Direct }, secs(3));
        assert_eq!(peer.status(), Status::IdentityChanged);
        peer.apply(Event::LaunchOrWakeOrNetworkChange, secs(4));
        assert_eq!(peer.status(), Status::IdentityChanged);
        peer.apply(Event::GracefulShutdown, secs(5));
        assert_eq!(peer.status(), Status::IdentityChanged);
        peer.apply(Event::AuthenticatedDenial, secs(6));
        assert_eq!(peer.status(), Status::IdentityChanged);
        // An explicit re-pair unblocks it: Checking, then Online on a response.
        peer.repaired();
        assert_eq!(peer.status(), Status::Checking);
        peer.apply(
            Event::AuthenticatedResponse {
                path: Path::LocalNetwork,
            },
            secs(7),
        );
        assert_eq!(
            peer.status(),
            Status::Online {
                path: Path::LocalNetwork
            }
        );
    }
}
