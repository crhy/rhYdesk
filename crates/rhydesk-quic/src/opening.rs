//! Opening from both sides (design [direct-p2p.md](../../../docs/design/direct-p2p.md) §5):
//! both send knocks to all candidates of the other, every 50 ms at first then
//! slower, for at most 8 s. The first pair of addresses which works in both
//! directions wins: our knock reaches a candidate and its answer reaches us, so
//! that UDP path works both ways and the session dials it.
//!
//! The schedule is driven by an injected clock (AGENTS.md: a test moves the clock
//! by hand and never sleeps), and the send budget from [`crate::candidates`]
//! bounds how many datagrams one candidate list can make us send.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::candidates::{sanitize, SendBudget};
use crate::knock::{build_knock, KnockKey, KNOCK_LEN};

/// The first phase lasts this long: a knock round every [`OPEN_INTERVAL_MS`].
pub const FIRST_PHASE_MS: u64 = 1_000;
/// The interval between rounds during the first phase.
pub const OPEN_INTERVAL_MS: u64 = 50;
/// The interval after the first phase: slower (design §5).
pub const SLOW_PHASE_MS: u64 = 250;
/// The opening runs for at most 8 s (design §5).
pub const OPEN_MAX_MS: u64 = 8_000;

/// The opener's clock, in milliseconds, and how it waits between rounds. A test
/// injects one it moves by hand and whose `sleep` does nothing (AGENTS.md).
pub trait Clock: Send + Sync {
    /// The current instant, in milliseconds.
    fn now_millis(&self) -> u64;
    /// Wait for `millis`. The system clock really sleeps; a test clock does not.
    fn sleep(&self, millis: u64);
}

/// The system clock: real milliseconds, real sleeping.
#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn sleep(&self, millis: u64) {
        std::thread::sleep(std::time::Duration::from_millis(millis));
    }
}

/// The interval between rounds at elapsed `elapsed` millis: 50 ms at first, then
/// slower (design §5).
fn interval(elapsed: u64) -> u64 {
    if elapsed < FIRST_PHASE_MS {
        OPEN_INTERVAL_MS
    } else {
        SLOW_PHASE_MS
    }
}

/// Open a way to the peer's candidates: send knocks to all of them on the
/// schedule until one answers, and hand back that candidate — the first pair of
/// addresses which works in both directions. `clock` sets the schedule.
pub struct Opener {
    socket: std::net::UdpSocket,
    candidates: Vec<std::net::SocketAddr>,
    key: KnockKey,
    clock: Arc<dyn Clock>,
    budget: SendBudget,
    start: u64,
    /// The address a knock from the peer arrived on: the outside address the peer
    /// mapped us to, which its own candidate list cannot know (design §6: a DHT
    /// node tells a caller its outside address; here the peer's knock does).
    observed: Option<std::net::SocketAddr>,
}

impl Opener {
    /// The candidates are sanitised (capped, unusable addresses dropped) before
    /// the first round, so the schedule and the budget see the clean list.
    pub fn new(
        socket: std::net::UdpSocket,
        candidates: Vec<std::net::SocketAddr>,
        key: KnockKey,
        clock: Arc<dyn Clock>,
    ) -> Self {
        // The round loop reads answers with a plain recv and treats WouldBlock as
        // "no answer this round", so the socket must be non-blocking.
        let _ = socket.set_nonblocking(true);
        let candidates = sanitize(&candidates);
        let start = clock.now_millis();
        Opener {
            socket,
            candidates,
            key,
            clock,
            budget: SendBudget::new(),
            start,
            observed: None,
        }
    }

    /// The outside address a knock from the peer arrived on, if one did: the
    /// address the peer mapped us to, which no candidate list carries.
    pub fn observed(&self) -> Option<std::net::SocketAddr> {
        self.observed
    }

    /// One round: send a knock to every candidate, then collect the answers. The
    /// nonce names the candidate, so the first answer that comes back says which
    /// candidate won. Returns that candidate, or none when the budget is spent.
    fn send_round(&mut self) -> Option<std::net::SocketAddr> {
        let count = self.candidates.len();
        if count == 0 || !self.budget.try_send(count) {
            return None;
        }
        let source = self.socket.local_addr().ok()?;
        let stamp = self.clock.now_millis() / 1000;
        for (i, &candidate) in self.candidates.iter().enumerate() {
            let mut nonce = [0u8; 12];
            nonce[..4].copy_from_slice(&(i as u32).to_be_bytes());
            let packet = build_knock(&self.key, source, stamp, nonce);
            let _ = self.socket.send_to(&packet, candidate);
        }
        // Collect answers: each echoes its nonce, which names the candidate. A
        // knock from the peer arrives on our own socket from the outside address
        // the peer mapped us to; that address is recorded, because it is the one
        // address neither candidate list can carry (design §6).
        let mut buf = [0u8; 2048];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) => {
                    if n >= KNOCK_LEN {
                        let index = u32::from_be_bytes([buf[3], buf[4], buf[5], buf[6]]) as usize;
                        if let Some(&candidate) = self.candidates.get(index) {
                            return Some(candidate);
                        }
                        if self.observed.is_none()
                            && from != self.socket.local_addr().unwrap_or(from)
                        {
                            self.observed = Some(from);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return None,
                Err(_) => return None,
            }
        }
    }

    /// The socket the opener used, for dialing the winning candidate on the same
    /// source the knocks left from (the host's knock filter has marked it).
    pub fn into_socket(self) -> std::net::UdpSocket {
        self.socket
    }

    /// Run the opening: send rounds on the schedule until a candidate answers, or
    /// the 8 s and the budget run out. Returns the candidate that won, the first
    /// pair of addresses which works in both directions.
    pub fn run(&mut self) -> Option<std::net::SocketAddr> {
        let mut next = self.start;
        loop {
            let now = self.clock.now_millis();
            if now.saturating_sub(self.start) >= OPEN_MAX_MS {
                return None;
            }
            if now >= next {
                if let Some(candidate) = self.send_round() {
                    return Some(candidate);
                }
                next = now + interval(now.saturating_sub(self.start));
            }
            let wait = next.saturating_sub(self.clock.now_millis());
            if wait > 0 {
                self.clock.sleep(wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knock::KnockKey;
    use std::net::{SocketAddr, UdpSocket};
    use std::sync::Mutex;

    /// A clock the test moves by hand: `sleep` does nothing, so a round fires as
    /// soon as the test advances the clock (AGENTS.md: never sleep in tests).
    struct FakeClock(Mutex<u64>);
    impl FakeClock {
        fn new(start: u64) -> Self {
            FakeClock(Mutex::new(start))
        }
        fn advance(&self, millis: u64) {
            *self.0.lock().unwrap() += millis;
        }
    }
    impl Clock for FakeClock {
        fn now_millis(&self) -> u64 {
            *self.0.lock().unwrap()
        }
        fn sleep(&self, _millis: u64) {}
    }

    fn opener_with(
        socket: UdpSocket,
        candidates: Vec<SocketAddr>,
        clock: Arc<FakeClock>,
    ) -> Opener {
        let key = KnockKey::from_statics(&[3u8; 32], &[4u8; 32]);
        Opener::new(socket, candidates, key, clock)
    }

    /// The first round returns the candidate whose answer came back. The answer
    /// is pre-armed in the opener's socket with the nonce naming candidate 0, so
    /// the test is deterministic without sleeping.
    #[test]
    fn the_first_round_returns_the_candidate_that_answered() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let peer: SocketAddr = "10.0.0.9:4100".parse().unwrap();
        // Pre-arm an answer: 39 bytes, nonce naming candidate 0 (index 0 in the
        // first four nonce bytes), stamp whatever. send_round reads it back.
        let mut answer = [0u8; KNOCK_LEN];
        answer[..2].copy_from_slice(&crate::knock::KNOCK_MAGIC);
        answer[2] = crate::knock::KNOCK_VERSION;
        answer[3..7].copy_from_slice(&0u32.to_be_bytes()); // candidate index 0
        socket
            .send_to(&answer, socket.local_addr().unwrap())
            .unwrap();
        let clock = Arc::new(FakeClock::new(1000));
        let mut opener = opener_with(socket, vec![peer], Arc::clone(&clock));
        assert_eq!(opener.send_round(), Some(peer));
    }

    /// The schedule: 50 ms at first, then slower, for at most 8 s. With no answer
    /// the opener stops after 8 s and sends none after the budget is spent.
    #[test]
    fn the_opening_stops_after_eight_seconds_with_no_answer() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        // A candidate that never answers: an address nothing listens on.
        let dead: SocketAddr = "127.0.0.1:47777".parse().unwrap();
        let clock = Arc::new(FakeClock::new(0));
        let mut opener = opener_with(socket, vec![dead], Arc::clone(&clock));
        // Advance past 8 s so run() returns None.
        clock.advance(OPEN_MAX_MS + 1);
        assert_eq!(opener.run(), None);
    }

    /// The send budget bounds the rounds: once spent, no more datagrams go out.
    #[test]
    fn the_budget_bounds_the_rounds() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let a: SocketAddr = "10.0.0.1:4200".parse().unwrap();
        let b: SocketAddr = "10.0.0.2:4201".parse().unwrap();
        let clock = Arc::new(FakeClock::new(0));
        let mut opener = opener_with(socket, vec![a, b], Arc::clone(&clock));
        // Two candidates: the budget allows MAX_SENDS_PER_LIST / 2 rounds.
        let mut rounds = 0;
        while opener.budget.remaining() > 0 {
            opener.send_round();
            rounds += 1;
            if rounds % 16 == 0 {
                eprintln!("round {rounds}, remaining {}", opener.budget.remaining());
            }
            clock.advance(OPEN_INTERVAL_MS);
        }
        assert_eq!(rounds, crate::candidates::MAX_SENDS_PER_LIST / 2);
        assert_eq!(opener.budget.remaining(), 0);
    }

    /// The interval schedule: 50 ms in the first phase, slower after.
    #[test]
    fn the_interval_is_fifty_ms_at_first_then_slower() {
        assert_eq!(interval(0), OPEN_INTERVAL_MS);
        assert_eq!(interval(FIRST_PHASE_MS - 1), OPEN_INTERVAL_MS);
        assert_eq!(interval(FIRST_PHASE_MS), SLOW_PHASE_MS);
        assert_eq!(interval(OPEN_MAX_MS), SLOW_PHASE_MS);
    }
}
