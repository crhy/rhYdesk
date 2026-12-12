//! Clocks for the status model. Every time-based rule takes an injected clock
//! so tests never sleep (design section 04; AGENTS.md testing rule).

use std::cell::Cell;
use std::time::{Duration, Instant};

/// A monotonic time source. `now` returns any monotonically increasing
/// duration; the status model only compares it against itself.
pub trait Clock {
    fn now(&self) -> Duration;
}

/// Production clock: time elapsed since the clock was created.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Test clock: time is whatever the test sets. `FakeClock` makes every rule
/// in design section 04 checkable without waiting (task rd05 step 4).
#[derive(Debug)]
pub struct FakeClock {
    now: Cell<Duration>,
}

impl FakeClock {
    /// Starts at zero.
    pub fn new() -> Self {
        Self {
            now: Cell::new(Duration::ZERO),
        }
    }

    /// Starts at a chosen time.
    pub fn at(t: Duration) -> Self {
        Self { now: Cell::new(t) }
    }

    /// Set the current time.
    pub fn set(&self, t: Duration) {
        self.now.set(t);
    }

    /// Move the current time forward.
    pub fn advance(&self, delta: Duration) {
        self.now.set(self.now.get() + delta);
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.now.get()
    }
}

#[cfg(test)]
mod tests {
    use super::{Clock, FakeClock, SystemClock};
    use std::time::Duration;

    #[test]
    fn fake_clock_starts_at_zero_and_advances() {
        let clock = FakeClock::new();
        assert_eq!(clock.now(), Duration::ZERO);
        clock.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), Duration::from_secs(5));
        clock.set(Duration::from_secs(2));
        assert_eq!(clock.now(), Duration::from_secs(2));
    }

    #[test]
    fn system_clock_is_monotonic() {
        let clock = SystemClock::new();
        let first = clock.now();
        let second = clock.now();
        assert!(second >= first);
    }
}
