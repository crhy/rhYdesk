use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The time source every directory method uses, injected so nothing is
/// time-dependent in tests (design rule: never sleep in tests).
pub trait Clock: Send + Sync {
    /// The current time as whole seconds since the Unix epoch.
    fn now_unix_secs(&self) -> u64;
}

/// The system clock, used in production.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    }
}

/// A clock the caller controls, for deterministic tests and tools.
#[derive(Debug)]
pub struct FixedClock {
    secs: AtomicU64,
}

impl FixedClock {
    /// A fixed clock reading `secs`.
    pub fn new(secs: u64) -> Self {
        Self {
            secs: AtomicU64::new(secs),
        }
    }

    /// The current reading.
    pub fn get(&self) -> u64 {
        self.secs.load(Ordering::Relaxed)
    }

    /// Move the clock to `secs`.
    pub fn set(&self, secs: u64) {
        self.secs.store(secs, Ordering::Relaxed);
    }

    /// Move the clock forward by `delta` seconds.
    pub fn advance(&self, delta: u64) {
        self.secs.fetch_add(delta, Ordering::Relaxed);
    }
}

impl Clock for FixedClock {
    fn now_unix_secs(&self) -> u64 {
        self.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_clock_reports_what_it_was_set_to() {
        let clock = FixedClock::new(100);
        assert_eq!(clock.now_unix_secs(), 100);
        clock.advance(5);
        assert_eq!(clock.now_unix_secs(), 105);
        clock.set(7);
        assert_eq!(clock.get(), 7);
    }

    #[test]
    fn system_clock_is_after_the_epoch() {
        assert!(SystemClock.now_unix_secs() > 0);
    }
}
