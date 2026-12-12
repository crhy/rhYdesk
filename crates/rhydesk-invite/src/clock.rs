use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A monotonic time source, injected into every time-based check (design
/// section 03: expiry runs on the host's monotonic clock, never the wall
/// clock).
pub trait Clock {
    /// Seconds on this monotonic clock.
    fn now_secs(&self) -> u64;
}

/// The host's monotonic clock: a process-lifetime `Instant`. A host restart
/// starts a new clock epoch, and a fresh [`crate::InvitationBook`] holds no
/// invitations, so outstanding invitations never survive a restart.
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    epoch: Instant,
}

impl MonotonicClock {
    /// A clock whose epoch starts now.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now_secs(&self) -> u64 {
        self.epoch.elapsed().as_secs()
    }
}

/// A fake clock for tests and tools; it never sleeps and is `Sync`, so a
/// racing thread pair can share one.
#[derive(Debug)]
pub struct FakeClock {
    secs: AtomicU64,
}

impl FakeClock {
    /// A clock reading `start_secs`.
    pub fn new(start_secs: u64) -> Self {
        Self {
            secs: AtomicU64::new(start_secs),
        }
    }

    /// Move the clock forward.
    pub fn advance(&self, delta_secs: u64) {
        self.secs.fetch_add(delta_secs, Ordering::AcqRel);
    }

    /// Set the clock reading.
    pub fn set(&self, secs: u64) {
        self.secs.store(secs, Ordering::Release);
    }
}

impl Clock for FakeClock {
    fn now_secs(&self) -> u64 {
        self.secs.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_clock_never_goes_backwards() {
        let clock = MonotonicClock::new();
        let first = clock.now_secs();
        let second = clock.now_secs();
        assert!(second >= first);
    }

    #[test]
    fn fake_clock_can_be_moved_by_tests() {
        let clock = FakeClock::new(100);
        assert_eq!(clock.now_secs(), 100);
        clock.advance(5);
        assert_eq!(clock.now_secs(), 105);
        clock.set(0);
        assert_eq!(clock.now_secs(), 0);
    }
}
