use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A wall-clock time source, injected into every time-based derivation so
/// tests never sleep.
///
/// Discovery tokens rotate on a shared five-minute window, so both machines
/// must read the same kind of clock: the wall clock (epoch seconds), not a
/// per-process monotonic clock. Invitation expiry stays on the monotonic
/// clock inside `rhydesk-invite`; that is a different concern.
pub trait Clock {
    /// Seconds since the Unix epoch.
    fn epoch_secs(&self) -> u64;
}

/// The system wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn epoch_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    }
}

/// A fake clock for tests and tools; it never sleeps and is `Sync`.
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
    fn epoch_secs(&self) -> u64 {
        self.secs.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_reads_epoch_seconds() {
        assert!(SystemClock.epoch_secs() > 1_700_000_000);
    }

    #[test]
    fn fake_clock_can_be_moved_by_tests() {
        let clock = FakeClock::new(100);
        assert_eq!(clock.epoch_secs(), 100);
        clock.advance(5);
        assert_eq!(clock.epoch_secs(), 105);
        clock.set(0);
        assert_eq!(clock.epoch_secs(), 0);
    }
}
