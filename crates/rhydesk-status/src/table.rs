//! The computer list's status table: one [`PeerStatus`] per peer, sharing one
//! injected clock. "Count only verified online peers" is answered here.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::clock::Clock;
use crate::event::Event;
use crate::peer::PeerStatus;
use crate::status::Status;

/// A peer in the computer list. The directory task (rd04) assigns these; the
/// status model only orders and compares them.
pub type PeerId = u64;

/// Status of every peer in the list, resolved against one injected clock.
pub struct PeerTable<'a> {
    clock: &'a dyn Clock,
    peers: BTreeMap<PeerId, PeerStatus>,
}

impl<'a> PeerTable<'a> {
    pub fn new(clock: &'a dyn Clock) -> Self {
        Self {
            clock,
            peers: BTreeMap::new(),
        }
    }

    /// Add a peer. An existing peer keeps its status: the list preserves order
    /// and state during status changes (design 01).
    pub fn add(&mut self, id: PeerId) {
        self.peers.entry(id).or_default();
    }

    /// Forget a peer (design 01: Forget removes the outgoing record).
    pub fn remove(&mut self, id: PeerId) -> Option<PeerStatus> {
        self.peers.remove(&id)
    }

    pub fn contains(&self, id: PeerId) -> bool {
        self.peers.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Feed one event for one peer at the clock's current time. Unknown peers
    /// are ignored.
    pub fn event(&mut self, id: PeerId, event: Event) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.apply(event, self.clock.now());
        }
    }

    /// Explicit re-pair for one peer (see [`PeerStatus::repaired`]).
    pub fn repair(&mut self, id: PeerId) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.repaired();
        }
    }

    /// The status the list shows for one peer, resolved against the clock.
    pub fn status(&self, id: PeerId) -> Option<Status> {
        self.peers
            .get(&id)
            .map(|peer| peer.effective_status(self.clock.now()))
    }

    /// The raw per-peer state, for the scheduler and tests.
    pub fn peer(&self, id: PeerId) -> Option<&PeerStatus> {
        self.peers.get(&id)
    }

    /// How many peers are verified Online right now (design 04: "Count only
    /// verified online peers").
    pub fn online_count(&self) -> usize {
        let now = self.clock.now();
        self.peers
            .values()
            .filter(|peer| peer.is_verified_online(now))
            .count()
    }

    /// Peer ids in list order.
    pub fn ids(&self) -> impl Iterator<Item = PeerId> + '_ {
        self.peers.keys().copied()
    }

    /// The clock's current time, for callers that resolve statuses themselves.
    pub fn now(&self) -> Duration {
        self.clock.now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::event::Event;
    use crate::status::Path;
    use std::time::Duration;

    #[test]
    fn count_only_verified_online_peers() {
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        for id in 1..=3 {
            table.add(id);
        }
        table.event(1, Event::AuthenticatedResponse { path: Path::Direct });
        table.event(3, Event::NoGrantYet);
        // Peer 1 is verified Online; peer 3 is Pending and never counts.
        assert_eq!(table.online_count(), 1);
        // Peer 1's evidence goes stale after 45 s: it stops counting.
        clock.advance(Duration::from_secs(46));
        assert_eq!(table.online_count(), 0);
        // A fresh authenticated response counts again.
        table.event(
            2,
            Event::AuthenticatedResponse {
                path: Path::MeshDirect,
            },
        );
        assert_eq!(table.online_count(), 1);
    }

    #[test]
    fn table_resolves_statuses_against_the_clock() {
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        table.add(7);
        assert_eq!(table.status(7), Some(Status::Pending));
        table.event(7, Event::AuthenticatedResponse { path: Path::Direct });
        assert_eq!(table.status(7), Some(Status::Online { path: Path::Direct }));
        clock.advance(Duration::from_secs(46));
        assert_eq!(
            table.status(7),
            Some(Status::Unreachable {
                last_contact: Some(Duration::ZERO)
            })
        );
    }

    #[test]
    fn add_keeps_an_existing_peer_status() {
        // Design 01: the list preserves order and state during status changes.
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        table.add(1);
        table.event(1, Event::AuthenticatedResponse { path: Path::Direct });
        table.add(1); // re-adding must not reset to Pending
        assert_eq!(table.status(1), Some(Status::Online { path: Path::Direct }));
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn events_for_unknown_peers_are_ignored() {
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        table.event(99, Event::AuthenticatedResponse { path: Path::Direct });
        assert!(!table.contains(99));
        assert_eq!(table.online_count(), 0);
        assert!(table.is_empty());
    }

    #[test]
    fn repair_clears_identity_changed_in_the_table() {
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        table.add(1);
        table.event(1, Event::KeyMismatch);
        assert_eq!(table.status(1), Some(Status::IdentityChanged));
        table.repair(1);
        assert_eq!(table.status(1), Some(Status::Checking));
    }

    #[test]
    fn remove_forgets_a_peer() {
        let clock = FakeClock::new();
        let mut table = PeerTable::new(&clock);
        table.add(1);
        table.event(1, Event::AuthenticatedResponse { path: Path::Direct });
        assert_eq!(table.online_count(), 1);
        assert!(table.remove(1).is_some());
        assert_eq!(table.online_count(), 0);
        assert_eq!(table.status(1), None);
    }
}
