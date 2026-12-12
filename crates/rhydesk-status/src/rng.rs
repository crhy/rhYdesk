//! A small seeded RNG for probe jitter.
//!
//! This is scheduling noise, not crypto: AGENTS.md's "never hand-rolled
//! crypto" rule covers secrets, and this crate keeps zero dependencies. Tests
//! seed [`SeededRng`] so jitter is reproducible (task rd05 step 3).

/// A uniform source of random values.
pub trait Rng {
    /// A uniform u64.
    fn next_u64(&mut self) -> u64;

    /// A uniform value in `0..n`. `n` must be greater than zero.
    fn below(&mut self, n: u64) -> u64 {
        debug_assert!(n > 0);
        self.next_u64() % n
    }
}

/// Deterministic splitmix64: same seed, same sequence.
#[derive(Clone, Copy, Debug)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }
}

impl Rng for SeededRng {
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Production jitter source, seeded from the OS clock plus an atomic counter.
/// Jitter needs no cryptographic strength; secrets never come from here.
#[derive(Debug)]
pub struct SystemRng {
    inner: SeededRng,
}

impl SystemRng {
    pub fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seed = nanos
            ^ COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Self {
            inner: SeededRng::new(seed),
        }
    }
}

impl Default for SystemRng {
    fn default() -> Self {
        Self::new()
    }
}

impl Rng for SystemRng {
    fn next_u64(&mut self) -> u64 {
        self.inner.next_u64()
    }
}

#[cfg(test)]
mod tests {
    use super::{Rng, SeededRng, SystemRng};

    #[test]
    fn seeded_rng_is_deterministic() {
        let mut a = SeededRng::new(123);
        let mut b = SeededRng::new(123);
        for _ in 0..10 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn below_stays_in_range() {
        let mut rng = SeededRng::new(9);
        for _ in 0..200 {
            assert!(rng.below(6001) < 6001);
        }
    }

    #[test]
    fn system_rng_produces_values() {
        let mut rng = SystemRng::new();
        let _ = rng.next_u64();
    }
}
