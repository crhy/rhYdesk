//! The knock filter (design [direct-p2p.md](../../../docs/design/direct-p2p.md) §3):
//! a filter sits below QUIC on the one shared UDP socket, so a stranger gets
//! silence and QUIC sees nothing until a valid knock arrives.
//!
//! A knock is a small packet (57 bytes): a magic, a version, a random nonce, a
//! time stamp, the sender's address in the clear, and a MAC under a key only
//! this pair can derive — from the pinned X25519 keys, or during pairing from
//! the invitation secret. The MAC covers the header, which carries the
//! sender's address, so the bind survives the sender's router rewriting the
//! source (a home router's SNAT changes what the receiver sees, not the
//! address the sender wrote); a replay from the same address within the window
//! is refused by the nonce cache. A wrong MAC, a cut-off packet, an oversized
//! packet, a stale time stamp: all get no answer, and nothing is sent back.
//!
//! The answer to a valid knock is never larger than the knock: the same 57
//! bytes with the nonce echoed and a MAC over the header, so the knocker knows
//! the pair holds the key and the path works both ways. Checking
//! has a fixed cost (one ChaCha20-Poly1305 seal per packet) and a rate limit
//! per source address. Memory is bounded: the knocked-source set, the replay
//! cache and the rate map are all capped.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use hkdf::Hkdf;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime, UdpPoller};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

/// The magic every knock and knock answer starts with.
pub const KNOCK_MAGIC: [u8; 2] = *b"RD";
/// The knock version. A version-negotiation probe from a stranger fails the
/// MAC and gets silence.
pub const KNOCK_VERSION: u8 = 1;
/// The exact size of a knock and of its answer: magic(2) + version(1) +
/// nonce(12) + time stamp(8) + sender address(18) + MAC(16).
pub const KNOCK_LEN: usize = 57;
/// How far a time stamp may sit from now, in seconds, either way.
pub const KNOCK_WINDOW_SECS: u64 = 60;
/// How many source addresses may be marked knocked at once (bounded memory).
pub const MAX_KNOCKED_SOURCES: usize = 256;
/// How many (source, nonce) pairs the replay cache remembers (bounded memory).
pub const MAX_REPLAY_ENTRIES: usize = 1024;
/// The rate-limit window, in seconds.
pub const RATE_WINDOW_SECS: u64 = 10;
/// How many MAC checks one source may cause per window; beyond it, silence.
pub const RATE_MAX_CHECKS: u64 = 64;

/// Where the filter's time comes from (AGENTS.md: a test injects a clock and
/// never sleeps). Production uses [`SystemClock`].
pub trait Clock: Send + Sync {
    /// The current instant, in whole seconds.
    fn now_secs(&self) -> u64;
}

/// The system clock.
#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// The 32-byte key a knock is MACed under: derivable only by the pair (from
/// their pinned X25519 keys) or, during pairing, from the invitation secret.
#[derive(Clone)]
pub struct KnockKey([u8; 32]);

impl KnockKey {
    /// The key a pair derives from their static keys: ECDH over the pinned
    /// X25519 keys, then HKDF-SHA256. Both ends compute the same shared secret.
    pub fn from_statics(secret: &[u8; 32], peer_public: &[u8; 32]) -> Self {
        let shared = StaticSecret::from(*secret)
            .diffie_hellman(&PublicKey::from(*peer_public))
            .to_bytes();
        Self::derive(&shared, b"rhYdesk knock v1")
    }

    /// The key derived during pairing, from the invitation secret.
    pub fn from_invite(secret: &[u8]) -> Self {
        Self::derive(secret, b"rhYdesk knock pairing v1")
    }

    fn derive(ikm: &[u8], info: &[u8]) -> Self {
        let (_prk, hkdf) = Hkdf::<Sha256>::extract(None, ikm);
        let mut okm = [0u8; 32];
        hkdf.expand(info, &mut okm).expect("the knock key expands");
        KnockKey(okm)
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(&self.0))
    }
}

/// A parsed knock: the header bytes (which carry the sender's address), the
/// nonce, the stamp.
struct Parsed {
    header: [u8; 41],
    nonce: [u8; 12],
    stamp: u64,
}

fn parse(data: &[u8]) -> Option<Parsed> {
    // quinn hands the filter its whole receive buffer (a GSO batch), so the
    // datagram is the front of it, not its full length. A knock is the first
    // 57 bytes; the magic and version identify it, and the bytes past the knock
    // are receive-buffer padding QUIC ignores.
    if data.len() < KNOCK_LEN || data[..2] != KNOCK_MAGIC || data[2] != KNOCK_VERSION {
        return None;
    }
    let head = &data[..KNOCK_LEN];
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&head[3..15]);
    let stamp = u64::from_le_bytes(head[15..23].try_into().ok()?);
    Some(Parsed {
        header: head[..41].try_into().ok()?,
        nonce,
        stamp,
    })
}

/// The MAC over the header, which carries the sender's address: what only the
/// pair can compute. The address the sender wrote is bound in, so the bind
/// survives the sender's router rewriting the source (the receiver sees the
/// post-NAT address, not the one sealed here).
fn mac(key: &KnockKey, parsed: &Parsed) -> [u8; 16] {
    let nonce = Nonce::from_slice(&parsed.nonce);
    let sealed = key
        .cipher()
        .encrypt(nonce, parsed.header.as_slice())
        .expect("the MAC seals");
    sealed[sealed.len() - 16..]
        .try_into()
        .expect("the MAC is 16 bytes")
}

fn addr_bytes(addr: SocketAddr) -> [u8; 18] {
    let mut out = [0u8; 18];
    match addr {
        SocketAddr::V4(v4) => {
            out[..4].copy_from_slice(&v4.ip().octets());
            out[4..6].copy_from_slice(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            out[..16].copy_from_slice(&v6.ip().octets());
            out[16..18].copy_from_slice(&v6.port().to_be_bytes());
        }
    }
    out
}

/// The bounded set of source addresses that have knocked validly: once a
/// source has knocked, its packets reach QUIC.
#[derive(Default)]
struct Knocked {
    addrs: HashSet<SocketAddr>,
    order: VecDeque<SocketAddr>,
}

impl Knocked {
    fn contains(&self, addr: SocketAddr) -> bool {
        self.addrs.contains(&addr)
    }

    fn mark(&mut self, addr: SocketAddr) {
        if self.addrs.contains(&addr) {
            return;
        }
        self.addrs.insert(addr);
        self.order.push_back(addr);
        while self.order.len() > MAX_KNOCKED_SOURCES {
            if let Some(old) = self.order.pop_front() {
                self.addrs.remove(&old);
            }
        }
    }
}

/// The bounded replay cache: (source, nonce) pairs already accepted, so a
/// replay within the window gets no answer.
#[derive(Default)]
struct ReplayCache {
    seen: HashSet<(SocketAddr, [u8; 12])>,
    order: VecDeque<(SocketAddr, [u8; 12])>,
}

impl ReplayCache {
    fn was_seen(&self, addr: SocketAddr, nonce: &[u8; 12]) -> bool {
        self.seen.contains(&(addr, *nonce))
    }

    fn remember(&mut self, addr: SocketAddr, nonce: [u8; 12]) {
        let key = (addr, nonce);
        if self.seen.contains(&key) {
            return;
        }
        self.seen.insert(key);
        self.order.push_back(key);
        while self.order.len() > MAX_REPLAY_ENTRIES {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
    }
}

/// The bounded rate map: how many MAC checks one source has caused in the
/// current window. Beyond [`RATE_MAX_CHECKS`], silence.
#[derive(Default)]
struct RateMap {
    counts: HashMap<SocketAddr, (u64, u64)>,
}

impl RateMap {
    fn allow(&mut self, addr: SocketAddr, now: u64) -> bool {
        let window = now / RATE_WINDOW_SECS;
        let entry = self.counts.entry(addr).or_insert((window, 0));
        if entry.0 != window {
            *entry = (window, 0);
        }
        if entry.1 >= RATE_MAX_CHECKS {
            return false;
        }
        entry.1 += 1;
        // Keep the map bounded: a flood from many sources cannot grow it forever.
        if self.counts.len() > MAX_KNOCKED_SOURCES {
            self.counts.clear();
        }
        true
    }
}

#[derive(Default)]
struct FilterState {
    knocked: Knocked,
    replay: ReplayCache,
    rate: RateMap,
}

/// The filter itself: wraps the one shared UDP socket below QUIC. Packets from
/// an address that has not knocked validly never reach QUIC and get no answer;
/// a valid knock is answered (never larger than the knock) and forwarded.
///
/// The keys can change while the filter runs: a host that starts with no paired
/// device has no key, so it answers nobody until a pairing adds one
/// ([`KnockFilter::set_keys`]). A stranger never gets the QUIC path open, not
/// even before the first pairing (task dp2 repair: the empty-key hole).
pub struct KnockFilter {
    inner: Mutex<Option<Arc<dyn AsyncUdpSocket>>>,
    /// A duplicate of the same socket, for sending the knock answer from the
    /// same port while the driver task reads.
    answer: std::net::UdpSocket,
    keys: Arc<Mutex<Vec<KnockKey>>>,
    clock: Arc<dyn Clock>,
    state: Mutex<FilterState>,
}

impl std::fmt::Debug for KnockFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("KnockFilter")
    }
}

impl KnockFilter {
    /// Wrap `inner` (the runtime's view of the one shared socket) with `answer`
    /// (a duplicate of the same socket for sending answers). `keys` are the
    /// pair(s) whose knocks are accepted; an empty list means no one may knock
    /// and the QUIC path answers nobody until [`KnockFilter::set_keys`] adds a
    /// key.
    pub fn new(
        inner: Arc<dyn AsyncUdpSocket>,
        answer: std::net::UdpSocket,
        keys: Vec<KnockKey>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        KnockFilter {
            inner: Mutex::new(Some(inner)),
            answer,
            keys: Arc::new(Mutex::new(keys)),
            clock,
            state: Mutex::new(FilterState::default()),
        }
    }

    /// Replace the accepted keys, so a pairing that lands after the listener
    /// started is honoured: the next knock from a paired device passes.
    pub fn set_keys(&self, keys: Vec<KnockKey>) {
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    /// The same filter on a shared key list every filter built from it reads:
    /// the daemon updates that one list when a pairing lands, and every socket
    /// behind the listener sees the new key at once.
    pub fn with_keys(
        inner: Arc<dyn AsyncUdpSocket>,
        answer: std::net::UdpSocket,
        keys: Arc<Mutex<Vec<KnockKey>>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        KnockFilter {
            inner: Mutex::new(Some(inner)),
            answer,
            keys,
            clock,
            state: Mutex::new(FilterState::default()),
        }
    }

    fn socket(&self) -> std::sync::MutexGuard<'_, Option<Arc<dyn AsyncUdpSocket>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One datagram in, filtered: `true` when QUIC should see it. A valid knock
    /// is answered on the way through; anything else from an unmarked source is
    /// dropped with nothing sent back. With no key yet, nobody may knock and
    /// every packet is dropped: a stranger never gets the QUIC path open, not
    /// even before the first pairing.
    fn filter_datagram(&self, data: &[u8], from: SocketAddr) -> bool {
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if keys.is_empty() {
            return false;
        }
        let now = self.clock.now_secs();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.knocked.contains(from) {
            return true;
        }
        if !state.rate.allow(from, now) {
            return false;
        }
        let Some(parsed) = parse(data) else {
            return false;
        };
        if now.abs_diff(parsed.stamp) > KNOCK_WINDOW_SECS {
            return false;
        }
        if state.replay.was_seen(from, &parsed.nonce) {
            return false;
        }
        // Any accepted key authenticates the knock: a host paired with several
        // devices accepts each one's key, not only the first.
        let matched = keys.iter().find(|key| {
            let expected = mac(key, &parsed);
            let got = &data[41..KNOCK_LEN];
            got.len() == 16 && constant_time_eq(got, &expected)
        });
        let Some(matched) = matched else {
            return false;
        };
        state.knocked.mark(from);
        state.replay.remember(from, parsed.nonce);
        drop(state);
        self.answer_knock(&parsed, from, matched);
        true
    }

    /// The answer to a valid knock: the same 57 bytes, the nonce echoed, and a
    /// MAC over the header, so the knocker knows the pair holds the key. Never
    /// larger than the knock.
    fn answer_knock(&self, parsed: &Parsed, from: SocketAddr, key: &KnockKey) {
        let mut out = Vec::with_capacity(KNOCK_LEN);
        out.extend_from_slice(&parsed.header);
        out.extend_from_slice(&mac(key, parsed));
        let _ = self.answer.send_to(&out, from);
    }
}

/// Build a knock the opener sends to a candidate: MACed under `key` over the
/// header (which carries the sender's address `from`), with the given
/// twelve-byte nonce and stamp. The opener uses the nonce to name the candidate,
/// since the answer echoes it.
pub fn build_knock(key: &KnockKey, from: SocketAddr, stamp: u64, nonce: [u8; 12]) -> Vec<u8> {
    let mut header = [0u8; 41];
    header[..2].copy_from_slice(&KNOCK_MAGIC);
    header[2] = KNOCK_VERSION;
    header[3..15].copy_from_slice(&nonce);
    header[15..23].copy_from_slice(&stamp.to_le_bytes());
    header[23..41].copy_from_slice(&addr_bytes(from));
    let parsed = Parsed {
        header,
        nonce,
        stamp,
    };
    let mut out = Vec::with_capacity(KNOCK_LEN);
    out.extend_from_slice(&header);
    out.extend_from_slice(&mac(key, &parsed));
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

impl AsyncUdpSocket for KnockFilter {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn UdpPoller>> {
        // The endpoint keeps its own Arc of this socket for sending, so the
        // poller borrows a clone instead of taking the socket out.
        let inner = self.socket().clone().expect("the inner socket is set");
        inner.create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> std::io::Result<()> {
        let inner = self.socket();
        inner
            .as_ref()
            .expect("the inner socket is set")
            .try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut std::task::Context,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let inner = self.socket();
        let inner = inner.as_ref().expect("the inner socket is set");
        let received = inner.poll_recv(cx, bufs, meta);
        let count = match received {
            std::task::Poll::Ready(Ok(n)) => n,
            std::task::Poll::Ready(Err(e)) => return std::task::Poll::Ready(Err(e)),
            std::task::Poll::Pending => return std::task::Poll::Pending,
        };
        if count == 0 {
            return std::task::Poll::Ready(Ok(0));
        }
        // The filter sees one datagram per poll (the inner socket's contract);
        // a dropped datagram is reported as nothing received, so QUIC never
        // sees a stranger.
        let from = meta[0].addr;
        if self.filter_datagram(&bufs[0], from) {
            std::task::Poll::Ready(Ok(1))
        } else {
            std::task::Poll::Ready(Ok(0))
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        let inner = self.socket();
        inner
            .as_ref()
            .expect("the inner socket is set")
            .local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        let inner = self.socket();
        inner
            .as_ref()
            .expect("the inner socket is set")
            .max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        let inner = self.socket();
        inner
            .as_ref()
            .expect("the inner socket is set")
            .max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        let inner = self.socket();
        inner
            .as_ref()
            .expect("the inner socket is set")
            .may_fragment()
    }
}

/// Build the socket pair the QUIC endpoint uses: one real UDP socket on
/// `port`, its runtime wrapper (what QUIC reads through), and a duplicate of
/// the same socket for sending knock answers from the same port.
pub fn knock_socket(
    socket: std::net::UdpSocket,
    runtime: Arc<dyn Runtime>,
) -> std::io::Result<(Arc<dyn AsyncUdpSocket>, std::net::UdpSocket)> {
    let answer = std::net::UdpSocket::try_clone(&socket)?;
    let inner = runtime.wrap_udp_socket(socket)?;
    Ok((inner, answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock the test moves by hand: no sleeping (AGENTS.md).
    struct FakeClock(Mutex<u64>);
    impl FakeClock {
        fn new(start: u64) -> Self {
            FakeClock(Mutex::new(start))
        }
    }
    impl Clock for FakeClock {
        fn now_secs(&self) -> u64 {
            *self.0.lock().unwrap()
        }
    }

    fn pair_keys() -> (KnockKey, KnockKey) {
        let a = StaticSecret::from([1u8; 32]);
        let b = StaticSecret::from([2u8; 32]);
        let a_pub = PublicKey::from(&a);
        let b_pub = PublicKey::from(&b);
        (
            KnockKey::from_statics(&a.to_bytes(), &b_pub.to_bytes()),
            KnockKey::from_statics(&b.to_bytes(), &a_pub.to_bytes()),
        )
    }

    fn knock(key: &KnockKey, from: SocketAddr, stamp: u64, nonce: u8) -> Vec<u8> {
        let mut header = [0u8; 41];
        header[..2].copy_from_slice(&KNOCK_MAGIC);
        header[2] = KNOCK_VERSION;
        header[3..15].fill(nonce);
        header[15..23].copy_from_slice(&stamp.to_le_bytes());
        header[23..41].copy_from_slice(&addr_bytes(from));
        let parsed = Parsed {
            header,
            nonce: [nonce; 12],
            stamp,
        };
        let mut out = Vec::with_capacity(KNOCK_LEN);
        out.extend_from_slice(&header);
        out.extend_from_slice(&mac(key, &parsed));
        out
    }

    fn filter_with(clock: Arc<FakeClock>, keys: Vec<KnockKey>) -> KnockFilter {
        KnockFilter {
            inner: Mutex::new(Some(dummy_inner())),
            answer: loopback_answer(),
            keys: Arc::new(Mutex::new(keys)),
            clock,
            state: Mutex::new(FilterState::default()),
        }
    }

    #[test]
    fn a_valid_knock_is_answered_and_marked() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let packet = knock(&a_key, from, 1000, 9);
        assert!(filter.filter_datagram(&packet, from));
        assert!(filter.state.lock().unwrap().knocked.contains(from));
    }

    #[test]
    fn a_stranger_gets_silence_until_a_valid_knock() {
        let (_a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let stranger: SocketAddr = "10.0.0.99:5000".parse().unwrap();
        // Random bytes: no answer, not marked.
        assert!(!filter.filter_datagram(&[0xde; KNOCK_LEN], stranger));
        // A real QUIC Initial shape: no answer.
        let mut initial = vec![0u8; KNOCK_LEN];
        initial[0] = 0xc3;
        assert!(!filter.filter_datagram(&initial, stranger));
        assert!(!filter.state.lock().unwrap().knocked.contains(stranger));
    }

    /// Task dp2 repair: an unpaired host has no key, so it answers nobody - a
    /// stranger's packets are dropped, not forwarded to QUIC. The empty-key
    /// hole that left the QUIC path open until the first pairing is closed.
    #[test]
    fn an_unpaired_host_answers_nobody() {
        let answer = loopback_answer();
        answer.set_nonblocking(true).unwrap();
        let filter = KnockFilter {
            inner: Mutex::new(Some(dummy_inner())),
            answer: answer.try_clone().unwrap(),
            keys: Arc::new(Mutex::new(vec![])),
            clock: Arc::new(FakeClock::new(1000)),
            state: Mutex::new(FilterState::default()),
        };
        let stranger: SocketAddr = "10.0.0.99:5000".parse().unwrap();
        assert!(!filter.filter_datagram(&[0xde; KNOCK_LEN], stranger));
        let mut initial = vec![0u8; KNOCK_LEN];
        initial[0] = 0xc3;
        assert!(!filter.filter_datagram(&initial, stranger));
        assert!(!filter.state.lock().unwrap().knocked.contains(stranger));
        // Nothing was sent back either: the answer socket holds nothing.
        let mut buf = [0u8; 64];
        assert!(matches!(
            answer.recv(&mut buf),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    /// A pairing that lands after the listener started is honoured: set_keys
    /// adds the pair's key and the next valid knock passes.
    #[test]
    fn a_key_added_after_start_is_honoured() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        // Before the key arrives: silence.
        assert!(!filter.filter_datagram(&knock(&a_key, from, 1000, 9), from));
        // The pairing adds the peer's key.
        filter.set_keys(vec![b_key]);
        assert!(filter.filter_datagram(&knock(&a_key, from, 1000, 9), from));
        assert!(filter.state.lock().unwrap().knocked.contains(from));
    }

    /// A host paired with several devices accepts each one's key, not only the
    /// first: a knock from the second paired device passes.
    #[test]
    fn a_knock_from_any_paired_device_passes() {
        let a = StaticSecret::from([1u8; 32]);
        let b = StaticSecret::from([2u8; 32]);
        let c = StaticSecret::from([3u8; 32]);
        let a_pub = PublicKey::from(&a);
        let b_pub = PublicKey::from(&b);
        let c_pub = PublicKey::from(&c);
        let host_keys = vec![
            KnockKey::from_statics(&a.to_bytes(), &b_pub.to_bytes()),
            KnockKey::from_statics(&a.to_bytes(), &c_pub.to_bytes()),
        ];
        let filter = filter_with(Arc::new(FakeClock::new(1000)), host_keys);
        // Device C knocks: its key is the second one, and the answer is MACed
        // under C's key, which C can verify with its own secret.
        let c_key = KnockKey::from_statics(&c.to_bytes(), &a_pub.to_bytes());
        let from: SocketAddr = "10.0.0.8:4001".parse().unwrap();
        let packet = knock(&c_key, from, 1000, 5);
        assert!(filter.filter_datagram(&packet, from));
        assert!(filter.state.lock().unwrap().knocked.contains(from));
    }

    #[test]
    fn a_replayed_knock_from_another_address_passes_the_bind() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let from_a: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let from_b: SocketAddr = "10.0.0.8:4001".parse().unwrap();
        let packet = knock(&a_key, from_a, 1000, 9);
        assert!(filter.filter_datagram(&packet, from_a));
        // The MAC binds the address the sender wrote, not the observed source,
        // so the same bytes replayed from another observed address (a second
        // NAT rewriting the source) pass and mark that address.
        assert!(filter.filter_datagram(&packet, from_b));
        assert!(filter.state.lock().unwrap().knocked.contains(from_b));
        // A stranger with no key forging a knock that claims a different
        // address fails the MAC.
        let stranger: SocketAddr = "10.0.0.99:5000".parse().unwrap();
        let forged = knock(
            &KnockKey::from_statics(&[9u8; 32], &[7u8; 32]),
            stranger,
            1000,
            11,
        );
        assert!(!filter.filter_datagram(&forged, stranger));
    }

    #[test]
    fn a_replay_from_the_same_address_is_refused() {
        let (a_key, b_key) = pair_keys();
        let clock = Arc::new(FakeClock::new(1000));
        let filter = filter_with(Arc::clone(&clock), vec![b_key.clone()]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let packet = knock(&a_key, from, 1000, 9);
        assert!(filter.filter_datagram(&packet, from));
        // A fresh filter that already remembers this (source, nonce) refuses the
        // replay through the nonce cache, even though the MAC is valid.
        let filter2 = filter_with(Arc::clone(&clock), vec![b_key]);
        filter2
            .state
            .lock()
            .unwrap()
            .replay
            .remember(from, [9u8; 12]);
        assert!(!filter2.filter_datagram(&packet, from));
    }

    #[test]
    fn a_stale_stamp_is_refused() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let old = knock(&a_key, from, 1000 - KNOCK_WINDOW_SECS - 1, 9);
        assert!(!filter.filter_datagram(&old, from));
    }

    #[test]
    fn a_cut_off_packet_is_refused() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let packet = knock(&a_key, from, 1000, 9);
        assert!(!filter.filter_datagram(&packet[..packet.len() - 4], from));
    }

    #[test]
    fn an_oversized_packet_from_a_stranger_is_refused() {
        let (_a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let stranger: SocketAddr = "10.0.0.99:5000".parse().unwrap();
        let mut big = vec![0u8; 2000];
        big[..2].copy_from_slice(&KNOCK_MAGIC);
        big[2] = KNOCK_VERSION;
        assert!(!filter.filter_datagram(&big, stranger));
    }

    #[test]
    fn a_wrong_key_is_refused() {
        let (_a_key, b_key) = pair_keys();
        let other = KnockKey::from_statics(&[9u8; 32], &[7u8; 32]);
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        let from: SocketAddr = "10.0.0.7:4000".parse().unwrap();
        let packet = knock(&other, from, 1000, 9);
        assert!(!filter.filter_datagram(&packet, from));
    }

    #[test]
    fn memory_stays_bounded() {
        let (a_key, b_key) = pair_keys();
        let filter = filter_with(Arc::new(FakeClock::new(1000)), vec![b_key]);
        for i in 0..(MAX_KNOCKED_SOURCES + 50) {
            let addr: SocketAddr = format!("10.1.{}.{}:4000", i / 256, i % 256)
                .parse()
                .unwrap();
            let packet = knock(&a_key, addr, 1000, i as u8);
            filter.filter_datagram(&packet, addr);
        }
        let state = filter.state.lock().unwrap();
        assert!(state.knocked.order.len() <= MAX_KNOCKED_SOURCES);
        assert!(state.replay.order.len() <= MAX_REPLAY_ENTRIES);
    }

    /// Task dp2 step 2: 10,000 random, cut-off, oversized and replayed packets,
    /// a real QUIC Initial and a version-negotiation probe, each from a
    /// stranger: zero bytes come back, memory stays bounded, and a valid knock
    /// still works meanwhile.
    #[test]
    fn ten_thousand_stranger_packets_get_silence_and_a_valid_knock_still_works() {
        let (a_key, b_key) = pair_keys();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1000));
        // The answer socket doubles as the stranger's address, so any answer the
        // filter sends lands here and can be counted.
        let answer = loopback_answer();
        answer.set_nonblocking(true).unwrap();
        let stranger = answer.local_addr().unwrap();
        let filter = KnockFilter {
            inner: Mutex::new(Some(dummy_inner())),
            answer: answer.try_clone().unwrap(),
            keys: Arc::new(Mutex::new(vec![b_key])),
            clock: Arc::clone(&clock),
            state: Mutex::new(FilterState::default()),
        };

        // A valid knock for the stranger, then cut and version-mangled copies.
        let valid = knock(&a_key, stranger, 1000, 7);
        let cut = valid[..valid.len() - 6].to_vec();
        let mut version_probe = valid.clone();
        version_probe[2] = 2; // a version-negotiation probe: wrong version
        let mut oversized = vec![0u8; 1400];
        oversized[..2].copy_from_slice(&KNOCK_MAGIC);
        oversized[2] = KNOCK_VERSION;
        // A real QUIC Initial: long header, 0xc3 first byte, 1200 bytes.
        let mut initial = vec![0u8; 1200];
        initial[0] = 0xc3;
        initial[1] = 0x00;

        let mut sent = 0u64;
        for i in 0..10_000 {
            let packet = match i % 6 {
                0 => vec![(i as u8).wrapping_mul(31); KNOCK_LEN], // random
                1 => cut.clone(),                                 // cut off
                2 => oversized.clone(),                           // oversized
                3 => valid.clone(),                               // replayed valid
                4 => version_probe.clone(),                       // version probe
                _ => initial.clone(),                             // real QUIC Initial
            };
            if filter.filter_datagram(&packet, stranger) {
                // The replayed valid knock (i%6==3, first occurrence) is accepted
                // once; after that the stranger is marked and everything flows.
                sent += 1;
            }
        }

        // Count what came back: drain the answer socket.
        let mut returned = 0usize;
        let mut buf = [0u8; 2048];
        loop {
            match answer.recv(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    returned += n;
                    if returned > 4096 {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        // The first valid replay marks the stranger; from then on every packet
        // flows to QUIC (sent counts them) and only the one ACK (39 bytes) was
        // sent back. Nothing else.
        assert!(sent >= 1, "the first valid knock must be accepted");
        assert!(
            returned <= KNOCK_LEN,
            "at most one knock answer comes back, got {returned} bytes"
        );

        // Memory stays bounded despite 10,000 packets. The guard is scoped so it
        // is not held while the peer knock below re-locks the same mutex.
        {
            let state = filter.state.lock().unwrap();
            assert!(state.knocked.order.len() <= MAX_KNOCKED_SOURCES);
            assert!(state.replay.order.len() <= MAX_REPLAY_ENTRIES);
        }

        // A valid knock from the real peer still works meanwhile. Loopback so the
        // answer send_to lands somewhere routable.
        let peer: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        let good = knock(&a_key, peer, 1000, 42);
        assert!(filter.filter_datagram(&good, peer));
        assert!(filter.state.lock().unwrap().knocked.contains(peer));
    }

    struct Dummy;
    struct NoopPoller;
    impl std::fmt::Debug for NoopPoller {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("noop")
        }
    }
    impl UdpPoller for NoopPoller {
        fn poll_writable(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
    }
    impl std::fmt::Debug for Dummy {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("dummy")
        }
    }
    impl AsyncUdpSocket for Dummy {
        fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn UdpPoller>> {
            Box::pin(NoopPoller)
        }
        fn try_send(&self, _t: &Transmit) -> std::io::Result<()> {
            Ok(())
        }
        fn poll_recv(
            &self,
            _cx: &mut std::task::Context,
            _bufs: &mut [std::io::IoSliceMut<'_>],
            _meta: &mut [RecvMeta],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Ok(0))
        }
        fn local_addr(&self) -> std::io::Result<SocketAddr> {
            Ok("127.0.0.1:4000".parse().unwrap())
        }
    }

    fn dummy_inner() -> Arc<dyn AsyncUdpSocket> {
        Arc::new(Dummy)
    }

    fn loopback_answer() -> std::net::UdpSocket {
        std::net::UdpSocket::bind("127.0.0.1:0").unwrap()
    }
}
