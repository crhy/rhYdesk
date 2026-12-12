//! Probe scheduling (design 04, "What the status means"):
//!
//! - Checking appears on launch, wake and network changes; probe visible peers
//!   first, at most eight concurrent.
//! - Refresh visible active peers every 15 s with +/- 20 % jitter.
//! - Back off unreachable peers, doubling up to five minutes.
//! - Refresh on demand: `refresh_now` overrides the backoff.
//!
//! Pure scheduling: no threads, no sleeps, no sockets. The networking layer (a
//! later task) hands out [`Scheduler::probes_to_start`] and reports each
//! outcome with `probe_succeeded` / `probe_timed_out`; the status events go to
//! the peer table separately.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::clock::Clock;
use crate::rng::Rng;
use crate::table::PeerId;

/// Design 04: "up to eight concurrent checks".
pub const MAX_CONCURRENT_PROBES: usize = 8;

/// Design 04: "Refresh visible active peers every 15 seconds with jitter."
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(15);

/// Design 04: "Back off unreachable peers to five minutes."
pub const BACKOFF_CAP: Duration = Duration::from_secs(5 * 60);

/// The backoff starts at the refresh interval and doubles: 15 s, 30 s, 60 s,
/// 120 s, 240 s, then the 5 minute cap. Backoff itself is not jittered.
pub const INITIAL_BACKOFF: Duration = REFRESH_INTERVAL;

/// One peer's probe schedule.
#[derive(Clone, Copy, Debug)]
struct PeerSchedule {
    visible: bool,
    in_flight: bool,
    next_probe: Option<Duration>,
    backoff: Duration,
}

/// Decides when each peer is probed next, with the injected clock and a seeded
/// RNG so tests are deterministic (task rd05 step 3).
pub struct Scheduler<'a> {
    clock: &'a dyn Clock,
    rng: Box<dyn Rng>,
    peers: BTreeMap<PeerId, PeerSchedule>,
}

impl<'a> Scheduler<'a> {
    pub fn new(clock: &'a dyn Clock, rng: Box<dyn Rng>) -> Self {
        Self {
            clock,
            rng,
            peers: BTreeMap::new(),
        }
    }

    /// Register a peer. A new peer is visible and due for its first probe now.
    pub fn add_peer(&mut self, id: PeerId) {
        self.peers.insert(
            id,
            PeerSchedule {
                visible: true,
                in_flight: false,
                next_probe: Some(self.clock.now()),
                backoff: Duration::ZERO,
            },
        );
    }

    /// Show or hide a peer in the list. Only visible peers are probed; a peer
    /// whose time has come is due again as soon as it is visible.
    pub fn set_visible(&mut self, id: PeerId, visible: bool) {
        if let Some(schedule) = self.peers.get_mut(&id) {
            schedule.visible = visible;
        }
    }

    /// Stop probing a peer (design 04 statuses that must not be polled: an
    /// authenticated graceful shutdown, access revoked, identity changed). The
    /// next launch/wake/network-change wave or [`Scheduler::refresh_now`]
    /// probes it again.
    pub fn stop_probing(&mut self, id: PeerId) {
        if let Some(schedule) = self.peers.get_mut(&id) {
            schedule.next_probe = None;
        }
    }

    /// Design 04: "Checking appears on launch, wake and network changes. Probe
    /// visible peers first." Every visible peer becomes due now; the eight
    /// concurrent cap decides how many actually go out. A peer's backoff chain
    /// is kept for its next failure.
    pub fn note_launch_or_wake_or_network_change(&mut self) {
        let now = self.clock.now();
        for schedule in self.peers.values_mut() {
            if schedule.visible {
                schedule.next_probe = Some(now);
            }
        }
    }

    /// Hand out up to [`MAX_CONCURRENT_PROBES`] peers that are visible, due now
    /// and not already probing, earliest-due first. The caller probes them over
    /// the network and reports each outcome.
    pub fn probes_to_start(&mut self) -> Vec<PeerId> {
        let now = self.clock.now();
        let capacity = MAX_CONCURRENT_PROBES.saturating_sub(self.in_flight_count());
        if capacity == 0 {
            return Vec::new();
        }
        let mut due: Vec<(Duration, PeerId)> = self
            .peers
            .iter()
            .filter(|(_, schedule)| {
                schedule.visible
                    && !schedule.in_flight
                    && schedule.next_probe.is_some_and(|at| at <= now)
            })
            .map(|(&id, schedule)| (schedule.next_probe.unwrap(), id))
            .collect();
        due.sort();
        due.truncate(capacity);
        for &(_, id) in &due {
            self.peers.get_mut(&id).unwrap().in_flight = true;
        }
        due.into_iter().map(|(_, id)| id).collect()
    }

    /// A probe got an authenticated response: the peer is active. Reset the
    /// backoff and schedule the next refresh 15 s away with jitter.
    pub fn probe_succeeded(&mut self, id: PeerId) {
        if !self.peers.contains_key(&id) {
            return;
        }
        let now = self.clock.now();
        let refresh = self.jittered_refresh();
        if let Some(schedule) = self.peers.get_mut(&id) {
            schedule.in_flight = false;
            schedule.backoff = Duration::ZERO;
            schedule.next_probe = Some(now + refresh);
        }
    }

    /// A probe timed out: the peer is unreachable. Double the backoff (capped
    /// at five minutes) and schedule the next attempt.
    pub fn probe_timed_out(&mut self, id: PeerId) {
        let now = self.clock.now();
        if let Some(schedule) = self.peers.get_mut(&id) {
            schedule.in_flight = false;
            schedule.backoff = if schedule.backoff.is_zero() {
                INITIAL_BACKOFF
            } else {
                (schedule.backoff * 2).min(BACKOFF_CAP)
            };
            schedule.next_probe = Some(now + schedule.backoff);
        }
    }

    /// Design 04: "Refresh on demand." A manual refresh makes the peer due now
    /// and restarts its backoff chain from [`INITIAL_BACKOFF`].
    pub fn refresh_now(&mut self, id: PeerId) {
        let now = self.clock.now();
        if let Some(schedule) = self.peers.get_mut(&id) {
            schedule.next_probe = Some(now);
            schedule.backoff = Duration::ZERO;
        }
    }

    /// When the peer is next due, if scheduled (for tests and debugging).
    pub fn next_probe_at(&self, id: PeerId) -> Option<Duration> {
        self.peers.get(&id).and_then(|schedule| schedule.next_probe)
    }

    /// The peer's current backoff delay (for tests and debugging).
    pub fn backoff_for(&self, id: PeerId) -> Duration {
        self.peers
            .get(&id)
            .map_or(Duration::ZERO, |schedule| schedule.backoff)
    }

    /// How many probes are outstanding right now.
    pub fn in_flight_count(&self) -> usize {
        self.peers
            .values()
            .filter(|schedule| schedule.in_flight)
            .count()
    }

    /// REFRESH_INTERVAL +/- 20 %, in whole milliseconds, from the seeded RNG.
    fn jittered_refresh(&mut self) -> Duration {
        let base_ms = REFRESH_INTERVAL.as_millis();
        let jitter_ms = base_ms * 20 / 100;
        let span = 2 * jitter_ms + 1;
        let offset_ms = self.rng.below(span as u64) as i128 - jitter_ms as i128;
        let total_ms = base_ms as i128 + offset_ms;
        Duration::from_millis(total_ms as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::rng::SeededRng;
    use std::time::Duration;

    fn seeded_scheduler(clock: &FakeClock, seed: u64) -> Scheduler<'_> {
        Scheduler::new(clock, Box::new(SeededRng::new(seed)))
    }

    #[test]
    fn probe_visible_peers_first_at_most_eight_concurrent() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 1);
        for id in 1..=10u64 {
            scheduler.add_peer(id);
        }
        // All ten are due now, but only eight checks run at once.
        let first = scheduler.probes_to_start();
        assert_eq!(first.len(), MAX_CONCURRENT_PROBES);
        assert_eq!(scheduler.in_flight_count(), MAX_CONCURRENT_PROBES);
        // No ninth probe can start while eight are in flight.
        assert!(scheduler.probes_to_start().is_empty());
        // Finish one: exactly one more can start, and it is an unprobed peer.
        scheduler.probe_timed_out(first[0]);
        let next = scheduler.probes_to_start();
        assert_eq!(next.len(), 1);
        assert!(!first.contains(&next[0]));
    }

    #[test]
    fn launch_wake_or_network_change_makes_visible_peers_due_first() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 2);
        scheduler.add_peer(1);
        scheduler.add_peer(2);
        scheduler.probes_to_start(); // start 1 and 2
        scheduler.probe_succeeded(1); // next refresh ~12-18 s away
        scheduler.probe_timed_out(2); // next attempt 15 s away
        clock.advance(Duration::from_secs(5));
        // Neither peer is due yet at +5 s.
        assert!(scheduler.probes_to_start().is_empty());
        // The launch wave makes every visible peer due now, ahead of the rhythm.
        scheduler.note_launch_or_wake_or_network_change();
        assert_eq!(scheduler.next_probe_at(1), Some(clock.now()));
        assert_eq!(scheduler.next_probe_at(2), Some(clock.now()));
        assert_eq!(scheduler.probes_to_start(), vec![1, 2]);
    }

    #[test]
    fn hidden_peers_are_not_probed() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 3);
        scheduler.add_peer(1);
        scheduler.add_peer(2);
        scheduler.set_visible(2, false);
        assert_eq!(scheduler.probes_to_start(), vec![1]);
        // A hidden peer whose time has come is due as soon as it is shown.
        scheduler.set_visible(2, true);
        assert_eq!(scheduler.probes_to_start(), vec![2]);
    }

    #[test]
    fn refresh_visible_active_peers_every_15_seconds_with_jitter() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 42);
        scheduler.add_peer(1);
        scheduler.probes_to_start();
        scheduler.probe_succeeded(1);
        let refresh = scheduler.next_probe_at(1).unwrap() - clock.now();
        // 15 s +/- 20 % => between 12 s and 18 s.
        assert!(
            refresh >= Duration::from_secs(12),
            "refresh {refresh:?} below 12 s"
        );
        assert!(
            refresh <= Duration::from_secs(18),
            "refresh {refresh:?} above 18 s"
        );
    }

    #[test]
    fn jitter_stays_within_plus_minus_20_percent() {
        let clock = FakeClock::new();
        let mut seen = std::collections::BTreeSet::new();
        for seed in 1..=20u64 {
            let mut scheduler = seeded_scheduler(&clock, seed);
            scheduler.add_peer(1);
            scheduler.probes_to_start();
            scheduler.probe_succeeded(1);
            let refresh = scheduler.next_probe_at(1).unwrap();
            assert!(refresh >= Duration::from_secs(12) && refresh <= Duration::from_secs(18));
            seen.insert(refresh);
        }
        // The jitter actually varies between seeds.
        assert!(seen.len() >= 2);
    }

    #[test]
    fn seeded_rng_makes_the_jitter_deterministic() {
        let clock = FakeClock::new();
        let refresh_for = |seed: u64| {
            let mut scheduler = seeded_scheduler(&clock, seed);
            scheduler.add_peer(1);
            scheduler.probes_to_start();
            scheduler.probe_succeeded(1);
            scheduler.next_probe_at(1).unwrap()
        };
        assert_eq!(refresh_for(7), refresh_for(7));
    }

    #[test]
    fn back_off_unreachable_peers_doubling_up_to_five_minutes() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 5);
        scheduler.add_peer(1);
        let mut now = clock.now();
        // 15, 30, 60, 120, 240, then the five minute cap.
        for wait in [15u64, 30, 60, 120, 240, 300, 300] {
            scheduler.probes_to_start();
            scheduler.probe_timed_out(1);
            assert_eq!(scheduler.backoff_for(1), Duration::from_secs(wait));
            assert_eq!(
                scheduler.next_probe_at(1),
                Some(now + Duration::from_secs(wait))
            );
            clock.advance(Duration::from_secs(wait));
            now += Duration::from_secs(wait);
        }
    }

    #[test]
    fn refresh_now_overrides_the_backoff() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 6);
        scheduler.add_peer(1);
        // Drive the peer to the five minute cap.
        for _ in 0..6 {
            scheduler.probes_to_start();
            scheduler.probe_timed_out(1);
            clock.advance(scheduler.backoff_for(1));
        }
        assert_eq!(scheduler.backoff_for(1), BACKOFF_CAP);
        // A manual refresh is due now and restarts the backoff chain.
        scheduler.refresh_now(1);
        assert_eq!(scheduler.next_probe_at(1), Some(clock.now()));
        assert_eq!(scheduler.backoff_for(1), Duration::ZERO);
        assert_eq!(scheduler.probes_to_start(), vec![1]);
    }

    #[test]
    fn stop_probing_keeps_a_peer_out_of_the_schedule() {
        let clock = FakeClock::new();
        let mut scheduler = seeded_scheduler(&clock, 8);
        scheduler.add_peer(1);
        scheduler.add_peer(2);
        // A peer that shut down gracefully is not polled.
        scheduler.stop_probing(1);
        assert_eq!(scheduler.probes_to_start(), vec![2]);
        // The next launch wave brings it back.
        scheduler.note_launch_or_wake_or_network_change();
        assert_eq!(scheduler.probes_to_start(), vec![1]);
    }
}
