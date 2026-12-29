//! The meeting-point DHT client: the frostwire sans-IO core driven over one
//! UDP socket, with our own clock and our own outside-address quorum. Each
//! paired computer stores its sealed note under its own BEP 44 mutable-item
//! label for the current hour and looks for the peer's note for the hours
//! around it, so a clock an hour off still finds the peer. The outside address
//! the DHT nodes report counts only once at least three different networks
//! agree on it (first address: three networks, two thirds of the votes); it is
//! only a candidate, the knock decides.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use frostwire_dht::{
    bencode::Entry,
    ed25519::create_keypair,
    events::Event,
    item::Item,
    settings::DhtSettings,
    time::{Clock, SystemClock, Time},
    tracker::{Dht, SocketId},
    types::SequenceNumber,
};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

use crate::meeting::{hours_around, open_note, seal_note, MeetingKeys};

/// How long one publish or lookup waits for the DHT before giving up.
pub const OP_TIMEOUT: Duration = Duration::from_secs(8);
/// How long the client lets its bootstrap fill the routing table before it takes
/// the first command: a DHT with no nodes answers a lookup at once with nothing,
/// so a refresh sent before that finds no note even when one is stored. Bounded,
/// so a net that never answers only costs the wait.
const BOOTSTRAP_WAIT: Duration = Duration::from_secs(3);
/// How often the drive loop wakes to let the DHT run its timers.
const TICK: Duration = Duration::from_millis(50);
/// The biggest datagram the client reads (the crate reads 2048).
const RECV_BUFFER: usize = 2048;
/// How many different networks must agree on an outside address before it is
/// trusted, and the share of the votes it must hold.
const MIN_NETWORKS: usize = 3;

/// What the daemon asks the client to do on its tick.
pub struct Refresh {
    /// The pair's shared secret (ECDH over their pinned X25519 keys).
    pub shared: [u8; 32],
    /// This device's id and the peer's id, in bytes.
    pub local_id: Vec<u8>,
    pub peer_id: Vec<u8>,
    /// The addresses this side might be reached at.
    pub candidates: Vec<SocketAddr>,
    /// The wall-clock seconds now (injected, so a test never sleeps).
    pub now_secs: u64,
    /// Where the found candidates and the agreed outside address go.
    pub reply: oneshot::Sender<Refreshed>,
}

/// What a refresh found.
pub struct Refreshed {
    /// The peer's candidates, from the newest note that opens. Empty when no
    /// note of the peer was found in the hours tried.
    pub candidates: Vec<SocketAddr>,
    /// Our outside address as the DHT nodes agree on it (three networks), if
    /// any agreed yet. Only a candidate; the knock decides.
    pub external: Option<IpAddr>,
}

/// One refresh in flight: the put and the peer-hour gets, resolved into one
/// reply.
struct Aggregate {
    shared: [u8; 32],
    peer_id: Vec<u8>,
    now_secs: u64,
    /// How many peer-hour gets are still outstanding.
    remaining: usize,
    /// The frame bytes found per hour (None when that hour held no note).
    items: Vec<(u64, Option<Vec<u8>>)>,
    reply: oneshot::Sender<Refreshed>,
}

enum Pending {
    Put,
    Get(usize, u64),
}

/// The outside-address quorum: the DHT nodes each report the address they see
/// us at (the `ip` key of a message that arrived on our socket). An address is
/// trusted once at least [`MIN_NETWORKS`] different networks vote for it and it
/// holds two thirds of the votes; until then it is None. The crate surfaces each
/// report as an [`Event::ExternalAddress`]; the counting is ours.
#[derive(Default)]
struct ExternalVoter {
    votes: Vec<(IpAddr, IpAddr)>,
    agreed: Option<IpAddr>,
}

impl ExternalVoter {
    fn new() -> Self {
        Self::default()
    }

    /// Count one report; return the agreed address once the quorum is met.
    fn cast(&mut self, addr: IpAddr, source: IpAddr) -> Option<IpAddr> {
        if self.agreed.is_some() {
            return self.agreed;
        }
        self.votes.push((addr, source));
        let total = self.votes.len();
        let mut counts: HashMap<IpAddr, (usize, HashSet<(u8, u8)>)> = HashMap::new();
        for (a, s) in &self.votes {
            let entry = counts.entry(*a).or_insert((0, HashSet::new()));
            entry.0 += 1;
            entry.1.insert(network(*s));
        }
        let (addr, (n, nets)) = counts.into_iter().max_by_key(|(_, (n, _))| *n)?;
        if nets.len() >= MIN_NETWORKS && n * 3 >= total * 2 {
            self.agreed = Some(addr);
        }
        self.agreed
    }

    fn external_address(&self) -> Option<IpAddr> {
        self.agreed
    }
}

/// The network a source sits on: its first two octets, so hosts behind the same
/// router share one and hosts on different connections differ.
fn network(ip: IpAddr) -> (u8, u8) {
    match ip {
        IpAddr::V4(v4) => (v4.octets()[0], v4.octets()[1]),
        IpAddr::V6(v6) => {
            let o = v6.octets();
            (o[0], o[1])
        }
    }
}

/// The meeting-point client: one UDP socket, one DHT, one outside-address
/// voter. The daemon owns it in a task and feeds it [`Refresh`] commands.
pub struct MeetingClient {
    dht: Dht,
    socket: UdpSocket,
    socket_id: SocketId,
    voter: ExternalVoter,
    clock: Arc<dyn Clock + Send + Sync>,
    pending: HashMap<u64, Pending>,
    aggregates: Vec<Aggregate>,
    /// Whether the bootstrap warm-up has already run, so the drive loop does not
    /// wait through it twice when the caller warmed the client itself.
    warmed: bool,
}

impl MeetingClient {
    /// Bind the socket, build the DHT and seed it from `routers`. Nothing is
    /// sent until the drive loop runs.
    pub fn bind(
        socket: UdpSocket,
        routers: &[SocketAddr],
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Result<Self, std::io::Error> {
        let local = socket.local_addr()?;
        let now = clock.now();
        let mut dht = Dht::builder(DhtSettings::default()).build();
        let socket_id = dht.add_socket(local, None, now);
        dht.start(now);
        if !routers.is_empty() {
            dht.bootstrap(routers, now);
        }
        Ok(MeetingClient {
            dht,
            socket,
            socket_id,
            voter: ExternalVoter::new(),
            clock,
            pending: HashMap::new(),
            aggregates: Vec::new(),
            warmed: false,
        })
    }

    fn now(&self) -> Time {
        self.clock.now()
    }

    /// The outside address the DHT nodes agree on (three networks), if any.
    pub fn external_address(&self) -> Option<IpAddr> {
        self.voter.external_address()
    }

    /// What the DHT knows, for the bench: the nodes in our routing table and the
    /// messages we have sent and received.
    #[must_use]
    pub fn dht_size(&self) -> (usize, u64, u64) {
        let nodes = self
            .dht
            .node(self.socket_id)
            .map(|node| node.size().0)
            .unwrap_or(0);
        let counters = self.dht.node_counters();
        (nodes, counters.get_peers_in, counters.get_in)
    }

    /// Run the client until the command channel closes: read the socket, feed
    /// the DHT, send what it has, handle its events (the address votes and the
    /// operation results), and let its timers run on the tick.
    pub async fn run(&mut self, mut cmds: mpsc::Receiver<Refresh>) {
        let mut buf = vec![0u8; RECV_BUFFER];
        // Let the bootstrap fill the routing table and let the DHT nodes report
        // our outside address, so the first refresh asks nodes that know
        // something and the address vote has reached its quorum. Bounded by
        // BOOTSTRAP_WAIT, so a net that never answers only costs the wait. A
        // caller that warmed the client itself skips this.
        if !self.warmed {
            self.warm().await;
        }
        let mut tick = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                received = self.socket.recv_from(&mut buf) => {
                    let Ok((n, peer)) = received else { break };
                    let now = self.now();
                    self.dht.incoming_packet(self.socket_id, peer, &buf[..n], now);
                    self.pump(now);
                }
                cmd = cmds.recv() => {
                    let Some(cmd) = cmd else { break };
                    self.refresh(cmd);
                    self.pump(self.now());
                }
                _ = tick.tick() => {
                    let now = self.now();
                    self.dht.poll(now);
                    self.pump(now);
                }
            }
        }
    }

    /// Run the bootstrap warm-up on its own: pump the DHT until the routing
    /// table has nodes and the address vote has reached its quorum, bounded by
    /// [`BOOTSTRAP_WAIT`]. Returns the outside address the nodes agree on, so a
    /// caller can publish it with the first note. Marks the client warmed, so
    /// [`Self::run`] does not wait through it again.
    pub async fn warm(&mut self) -> Option<IpAddr> {
        let mut buf = vec![0u8; RECV_BUFFER];
        let start = tokio::time::Instant::now();
        let mut tick = tokio::time::interval(TICK);
        while start.elapsed() < BOOTSTRAP_WAIT {
            tokio::select! {
                received = self.socket.recv_from(&mut buf) => {
                    let Ok((n, peer)) = received else { break };
                    let now = self.now();
                    self.dht.incoming_packet(self.socket_id, peer, &buf[..n], now);
                    self.pump(now);
                }
                _ = tick.tick() => {
                    let now = self.now();
                    self.dht.poll(now);
                    self.pump(now);
                }
            }
        }
        self.warmed = true;
        self.voter.external_address()
    }

    /// Drive the client one cycle outside its command loop, for the bench: run
    /// the timers, send what the DHT has and take what arrived on the socket.
    pub async fn pump_now(&mut self) {
        let mut buf = vec![0u8; RECV_BUFFER];
        if let Ok(Ok((n, peer))) = tokio::time::timeout(TICK, self.socket.recv_from(&mut buf)).await
        {
            let now = self.now();
            self.dht
                .incoming_packet(self.socket_id, peer, &buf[..n], now);
        }
        let now = self.now();
        self.dht.poll(now);
        self.pump(now);
    }

    /// Store our note for the current hour and look for the peer's note for
    /// the hours around it; send what it found on the reply channel.
    fn refresh(&mut self, cmd: Refresh) {
        let hour = cmd.now_secs / 3600;
        let own = MeetingKeys::derive(&cmd.shared, &cmd.local_id, hour);
        let frame = seal_note(&own, cmd.now_secs, &cmd.candidates);
        let (pk, sk) = create_keypair(&own.sign_seed());
        let item = Item::signed(
            Entry::Str(frame.to_vec()),
            &own.salt(),
            // The sequence moves with the clock, so a newer note from either end
            // always replaces an older one stored under the same key (BEP 44 keeps
            // the higher sequence); a minute index would let two publishes inside
            // one minute tie and the stale note would win.
            SequenceNumber(cmd.now_secs as i64),
            &pk,
            &sk,
        )
        .expect("the note frame is within the BEP 44 limits");
        let put_op = self.dht.put_mutable_item(
            pk,
            &own.salt(),
            Arc::new(move |stored: &mut Item| {
                *stored = item.clone();
            }),
            self.now(),
        );
        self.pending.insert(put_op.0, Pending::Put);

        let hours = hours_around(hour);
        self.aggregates.push(Aggregate {
            shared: cmd.shared,
            peer_id: cmd.peer_id.clone(),
            now_secs: cmd.now_secs,
            remaining: hours.len(),
            items: Vec::new(),
            reply: cmd.reply,
        });
        let agg = self.aggregates.len() - 1;
        for h in hours {
            let keys = MeetingKeys::derive(&cmd.shared, &cmd.peer_id, h);
            let (pk, _sk) = create_keypair(&keys.sign_seed());
            let op = self.dht.get_mutable_item(pk, &keys.salt(), self.now());
            self.pending.insert(op.0, Pending::Get(agg, h));
        }
    }

    /// Send what the DHT has and handle its events.
    fn pump(&mut self, now: Time) {
        while let Some(datagram) = self.dht.poll_transmit() {
            let _ = self.socket.try_send_to(&datagram.payload, datagram.to);
        }
        while let Some(event) = self.dht.poll_event() {
            self.handle_event(event, now);
        }
    }

    fn handle_event(&mut self, event: Event, now: Time) {
        match event {
            Event::ExternalAddress { addr, source } => {
                if let Some(ext) = self.voter.cast(addr, source) {
                    self.dht.set_external_address(self.socket_id, ext, now);
                }
            }
            Event::Operation { op, result } => match *result {
                Event::PutDone { .. } => {
                    self.pending.remove(&op.0);
                }
                Event::GetItemDone {
                    item,
                    authoritative,
                    ..
                } => {
                    if !authoritative {
                        return;
                    }
                    if let Some(Pending::Get(agg, hour)) = self.pending.remove(&op.0) {
                        let bytes = match item.value() {
                            Entry::Str(b) => Some(b.clone()),
                            _ => None,
                        };
                        self.record_item(agg, hour, bytes);
                    }
                }
                _ => {}
            },
            Event::OperationDone { op } => {
                if let Some(Pending::Get(agg, hour)) = self.pending.remove(&op.0) {
                    self.record_item(agg, hour, None);
                }
            }
            Event::OperationCancelled { op } => {
                if let Some(Pending::Get(agg, hour)) = self.pending.remove(&op.0) {
                    self.record_item(agg, hour, None);
                }
            }
            _ => {}
        }
    }

    /// Record one peer-hour result and, when all the hours are in, open the
    /// newest note that opens and send the reply.
    fn record_item(&mut self, agg: usize, hour: u64, bytes: Option<Vec<u8>>) {
        let Some(state) = self.aggregates.get_mut(agg) else {
            return;
        };
        state.items.push((hour, bytes));
        state.remaining = state.remaining.saturating_sub(1);
        if state.remaining > 0 {
            return;
        }
        let current = state.now_secs / 3600;
        // Prefer the current hour, then the neighbouring hours.
        let mut order = vec![current];
        for h in hours_around(current) {
            if !order.contains(&h) {
                order.push(h);
            }
        }
        let mut candidates = Vec::new();
        for h in order {
            if let Some((_, Some(frame))) = state.items.iter().find(|(ih, _)| *ih == h) {
                let keys = MeetingKeys::derive(&state.shared, &state.peer_id, h);
                if let Ok(opened) = open_note(&keys, state.now_secs, frame.as_slice()) {
                    candidates = opened;
                    break;
                }
            }
        }
        let refreshed = Refreshed {
            candidates,
            external: self.voter.external_address(),
        };
        let state = self.aggregates.swap_remove(agg);
        let _ = state.reply.send(refreshed);
    }
}

/// The system clock for production; a test injects its own.
pub type SharedClock = Arc<dyn Clock + Send + Sync>;

/// The system clock.
#[must_use]
pub fn system_clock() -> SharedClock {
    Arc::new(SystemClock::new())
}

/// The public mainline DHT routers a meeting client seeds from. They are names,
/// not addresses: the mainline routers move, so the list is resolved when a
/// client is built.
const PUBLIC_ROUTERS: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
];

/// One entry of the router list, resolved: an address stays as it is, a name is
/// looked up and every address it answers with is taken. A lookup that fails or
/// comes back empty - the resolver busy under load - is retried a bounded
/// number of times, so a router name is not silently dropped from the list; an
/// entry that never resolves drops out.
fn resolve(entry: &str) -> Vec<SocketAddr> {
    for attempt in 0..3 {
        if let Ok(addrs) = entry.to_socket_addrs() {
            let addrs: Vec<SocketAddr> = addrs.collect();
            if !addrs.is_empty() {
                return addrs;
            }
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    Vec::new()
}

/// The DHT bootstrap nodes a meeting client seeds from: the public mainline
/// routers, or the comma-separated `host:port` list in `RHYDESK_DHT_ROUTERS`
/// when that is set, so a test stands up a private net instead and never
/// contacts the public DHT.
#[must_use]
pub fn routers() -> Vec<SocketAddr> {
    let list = std::env::var("RHYDESK_DHT_ROUTERS").unwrap_or_default();
    let entries: Vec<String> = if list.trim().is_empty() {
        PUBLIC_ROUTERS.iter().map(|&r| r.to_string()).collect()
    } else {
        list.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    entries.iter().flat_map(|entry| resolve(entry)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client binds and reports no outside address until driven.
    #[tokio::test]
    async fn a_client_binds_and_has_no_external_address_yet() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let clock: SharedClock = Arc::new(frostwire_dht::time::ManualClock::new());
        let client = MeetingClient::bind(socket, &[], clock).unwrap();
        assert_eq!(client.external_address(), None);
    }

    /// An outside address needs three different networks and two thirds of the
    /// votes before it is trusted.
    #[test]
    fn an_outside_address_needs_three_networks_and_two_thirds() {
        let mut voter = ExternalVoter::new();
        // Two votes from two networks: not enough networks yet.
        assert_eq!(
            voter.cast(IpAddr::from([1, 2, 3, 4]), IpAddr::from([1, 2, 3, 4])),
            None
        );
        assert_eq!(
            voter.cast(IpAddr::from([1, 2, 3, 4]), IpAddr::from([5, 6, 7, 8])),
            None
        );
        // A third network agrees: trusted.
        assert_eq!(
            voter.cast(IpAddr::from([1, 2, 3, 4]), IpAddr::from([9, 10, 11, 12])),
            Some(IpAddr::from([1, 2, 3, 4]))
        );
        assert_eq!(voter.external_address(), Some(IpAddr::from([1, 2, 3, 4])));
    }

    /// A single network's votes never agree, however many.
    #[test]
    fn one_network_alone_never_agrees() {
        let mut voter = ExternalVoter::new();
        for i in 0..10 {
            assert_eq!(
                voter.cast(IpAddr::from([1, 2, 3, 4]), IpAddr::from([1, 2, 3, i + 1])),
                None
            );
        }
        assert_eq!(voter.external_address(), None);
    }

    /// The routers come from `RHYDESK_DHT_ROUTERS` when it is set, so a test
    /// seeds a private net; the public mainline routers are the default.
    #[test]
    fn the_routers_come_from_the_environment_when_it_is_set() {
        std::env::set_var("RHYDESK_DHT_ROUTERS", "10.77.0.20:6881, 10.78.0.21:6881");
        let listed = routers();
        assert_eq!(
            listed,
            vec![
                "10.77.0.20:6881".parse().unwrap(),
                "10.78.0.21:6881".parse().unwrap(),
            ],
            "the environment list is used, spaces trimmed"
        );
        std::env::remove_var("RHYDESK_DHT_ROUTERS");
        assert_eq!(
            PUBLIC_ROUTERS.len(),
            4,
            "the public mainline routers are the default"
        );
    }

    /// An entry is resolved: an address stays as it is, a name is looked up. The
    /// public routers are names, so this is what makes them reachable at all.
    #[test]
    fn an_entry_is_resolved_whether_it_is_a_name_or_an_address() {
        assert_eq!(
            resolve("10.77.0.20:6881"),
            vec!["10.77.0.20:6881".parse().unwrap()]
        );
        let resolved = resolve("localhost:6881");
        assert!(
            resolved.contains(&SocketAddr::from(([127, 0, 0, 1], 6881))),
            "a name is looked up, not parsed: {resolved:?}"
        );
        assert!(resolve("no-such-host.rhydesk.invalid:6881").is_empty());
    }
}
