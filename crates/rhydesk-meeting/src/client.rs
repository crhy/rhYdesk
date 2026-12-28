//! The meeting-point DHT client: the frostwire sans-IO core driven over one
//! UDP socket, with our own clock and our own outside-address quorum. Each
//! paired computer stores its sealed note under its own BEP 44 mutable-item
//! label for the current hour and looks for the peer's note for the hours
//! around it, so a clock an hour off still finds the peer. The outside address
//! the DHT nodes report counts only once at least three different networks
//! agree on it (first address: three networks, two thirds of the votes); it is
//! only a candidate, the knock decides.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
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
        })
    }

    fn now(&self) -> Time {
        self.clock.now()
    }

    /// The outside address the DHT nodes agree on (three networks), if any.
    pub fn external_address(&self) -> Option<IpAddr> {
        self.voter.external_address()
    }

    /// Run the client until the command channel closes: read the socket, feed
    /// the DHT, send what it has, handle its events (the address votes and the
    /// operation results), and let its timers run on the tick.
    pub async fn run(&mut self, mut cmds: mpsc::Receiver<Refresh>) {
        let mut buf = vec![0u8; RECV_BUFFER];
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
            SequenceNumber((cmd.now_secs / 60) as i64),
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

/// The public mainline DHT routers a meeting client seeds from.
const PUBLIC_ROUTERS: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
];

/// The DHT bootstrap nodes a meeting client seeds from: the public mainline
/// routers, or the comma-separated `host:port` list in `RHYDESK_DHT_ROUTERS`
/// when that is set, so a test stands up a private net instead and never
/// contacts the public DHT.
#[must_use]
pub fn routers() -> Vec<SocketAddr> {
    let list = std::env::var("RHYDESK_DHT_ROUTERS").unwrap_or_default();
    let entries: Vec<&str> = if list.trim().is_empty() {
        PUBLIC_ROUTERS.to_vec()
    } else {
        list.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    };
    entries.iter().filter_map(|r| r.parse().ok()).collect()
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
        let defaulted = routers();
        assert_eq!(
            defaulted.len(),
            PUBLIC_ROUTERS.len(),
            "the public routers are the default"
        );
        assert!(defaulted
            .iter()
            .all(|r| r.port() == 6881 || r.port() == 25401));
    }
}
