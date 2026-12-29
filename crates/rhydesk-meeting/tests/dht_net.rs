//! An integration test over a private DHT: several frostwire nodes on
//! 127.0.0.1, bootstrapped against each other, driven with an injected clock.
//! One node publishes a meeting note under its BEP 44 label; a peer looks the
//! same label up and opens the note. A stranger with a different shared secret
//! looks under a different label and finds nothing. No public DHT is touched.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use frostwire_dht::{
    bencode::Entry,
    ed25519::create_keypair,
    events::Event,
    item::Item,
    settings::DhtSettings,
    time::{Clock, ManualClock},
    tracker::{Dht, SocketId},
    types::SequenceNumber,
};

use rhydesk_meeting::meeting::{open_note, seal_note, MeetingKeys};

const HOUR: u64 = 492_000;
const NOW_SECS: u64 = HOUR * 3600 + 60;

struct Node {
    dht: Dht,
    socket: UdpSocket,
    id: SocketId,
    addr: SocketAddr,
}

/// The buffer every node socket gets: the default loopback buffers (a few
/// hundred kB) overflow when a saturated machine delivers the DHT's query
/// bursts late, and `round` drops what it cannot send or receive - a note then
/// never converges and the test fails on its own setup, not on the DHT (task
/// rf1). 8 MiB each way absorbs the bursts.
const SOCKET_BUFFER: usize = 8 * 1024 * 1024;

fn build_net(count: usize, clock: &ManualClock) -> Vec<Node> {
    let sockets: Vec<UdpSocket> = (0..count)
        .map(|i| {
            let s = UdpSocket::bind(format!("127.{}.0.1:0", i + 1)).unwrap();
            s.set_nonblocking(true).unwrap();
            let raw = socket2::Socket::from(s);
            raw.set_recv_buffer_size(SOCKET_BUFFER).unwrap();
            raw.set_send_buffer_size(SOCKET_BUFFER).unwrap();
            raw.into()
        })
        .collect();
    let addrs: Vec<SocketAddr> = sockets.iter().map(|s| s.local_addr().unwrap()).collect();
    let now = clock.now();
    sockets
        .into_iter()
        .zip(addrs)
        .map(|(socket, addr)| {
            let mut dht = Dht::builder(DhtSettings::default()).build();
            let id = dht.add_socket(addr, Some(addr.ip()), now);
            dht.start(now);
            Node {
                dht,
                socket,
                id,
                addr,
            }
        })
        .collect()
}

fn bootstrap(nodes: &mut [Node], clock: &ManualClock) {
    let now = clock.now();
    for i in 0..nodes.len() {
        let seeds: Vec<SocketAddr> = nodes
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, n)| n.addr)
            .collect();
        nodes[i].dht.bootstrap(&seeds, now);
    }
}

/// Drive the whole net one round: every node runs its timers, sends what it has
/// and receives what arrived, then the clock moves on.
fn round(nodes: &mut [Node], clock: &ManualClock) {
    let now = clock.now();
    for node in nodes.iter_mut() {
        node.dht.poll(now);
        while let Some(dg) = node.dht.poll_transmit() {
            let _ = node.socket.send_to(&dg.payload, dg.to);
        }
    }
    let mut buf = vec![0u8; 2048];
    for node in nodes.iter_mut() {
        loop {
            match node.socket.recv_from(&mut buf) {
                Ok((n, from)) => {
                    node.dht.incoming_packet(node.id, from, &buf[..n], now);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }
    clock.advance(Duration::from_secs(1));
}

fn run_rounds(nodes: &mut [Node], clock: &ManualClock, rounds: usize) {
    for _ in 0..rounds {
        round(nodes, clock);
    }
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// A node publishes its note and a peer finds and opens it; a stranger under a
/// different shared secret finds nothing.
#[test]
fn a_peer_finds_the_note_and_a_stranger_does_not() {
    let clock = ManualClock::new();
    let mut nodes = build_net(8, &clock);
    bootstrap(&mut nodes, &clock);
    run_rounds(&mut nodes, &clock, 12);

    let shared = [7u8; 32];
    let owner = b"device-a";
    let keys = MeetingKeys::derive(&shared, owner, HOUR);
    let candidates = vec![addr("10.0.0.5:4000"), addr("[fd00::9]:4001")];
    let frame = seal_note(&keys, NOW_SECS, &candidates);
    let (pk, sk) = create_keypair(&keys.sign_seed());
    let item = Item::signed(
        Entry::Str(frame.to_vec()),
        &keys.salt(),
        SequenceNumber((NOW_SECS / 60) as i64),
        &pk,
        &sk,
    )
    .unwrap();

    // Node 0 publishes; node 1 looks the same label up.
    nodes[0].dht.put_mutable_item(
        pk,
        &keys.salt(),
        Arc::new(move |stored: &mut Item| {
            *stored = item.clone();
        }),
        clock.now(),
    );

    // Let the note land before anyone looks for it.
    for _ in 0..10 {
        round(&mut nodes, &clock);
    }

    let peer_keys = MeetingKeys::derive(&shared, owner, HOUR);
    let (peer_pk, _) = create_keypair(&peer_keys.sign_seed());
    nodes[1]
        .dht
        .get_mutable_item(peer_pk, &peer_keys.salt(), clock.now());

    let stranger_shared = [9u8; 32];
    let stranger_keys = MeetingKeys::derive(&stranger_shared, owner, HOUR);
    let (stranger_pk, _) = create_keypair(&stranger_keys.sign_seed());
    nodes[2]
        .dht
        .get_mutable_item(stranger_pk, &stranger_keys.salt(), clock.now());

    // Drive until both lookups have an authoritative answer.
    let mut peer_result: Option<Option<Vec<u8>>> = None;
    let mut stranger_result: Option<Option<Vec<u8>>> = None;
    for _ in 0..40 {
        round(&mut nodes, &clock);
        if peer_result.is_none() {
            peer_result = authoritative_item(&mut nodes[1].dht);
        }
        if stranger_result.is_none() {
            stranger_result = authoritative_item(&mut nodes[2].dht);
        }
        if peer_result.is_some() && stranger_result.is_some() {
            break;
        }
    }

    let peer_frame = peer_result
        .and_then(|r| r)
        .expect("the peer found the note");
    let opened = open_note(&peer_keys, NOW_SECS, &peer_frame).unwrap();
    assert_eq!(opened, candidates);

    // The stranger looked under a different label: no note of ours is there.
    assert_eq!(
        stranger_result,
        Some(None),
        "the stranger found something under its own label"
    );
}

/// Drain a node's events and return its authoritative mutable-get result:
/// `None` while none has arrived, `Some(None)` for an empty one, `Some(Some(b))`
/// for one carrying bytes.
fn authoritative_item(dht: &mut Dht) -> Option<Option<Vec<u8>>> {
    let mut found = None;
    while let Some(event) = dht.poll_event() {
        if let Event::Operation { result, .. } = event {
            if let Event::GetItemDone {
                item,
                authoritative,
                ..
            } = *result
            {
                if authoritative {
                    found = Some(match item.value() {
                        Entry::Str(b) => Some(b.clone()),
                        _ => None,
                    });
                }
            }
        }
    }
    found
}

/// Publish a note for one owner and hour from one node, sealed at `now_secs`
/// and signed with the minute sequence the client uses, so a later publish
/// replaces the stored note on the nodes that hold it.
fn publish(
    node: &mut Node,
    clock: &ManualClock,
    keys: &MeetingKeys,
    now_secs: u64,
    candidates: Vec<SocketAddr>,
) {
    let frame = seal_note(keys, now_secs, &candidates);
    let (pk, sk) = create_keypair(&keys.sign_seed());
    let item = Item::signed(
        Entry::Str(frame.to_vec()),
        &keys.salt(),
        SequenceNumber((now_secs / 60) as i64),
        &pk,
        &sk,
    )
    .unwrap();
    node.dht.put_mutable_item(
        pk,
        &keys.salt(),
        Arc::new(move |stored: &mut Item| {
            *stored = item.clone();
        }),
        clock.now(),
    );
}

/// Start a lookup from one node and drive the net until its authoritative
/// answer arrives; return the note frame it carried.
fn find(
    nodes: &mut [Node],
    clock: &ManualClock,
    who: usize,
    shared: &[u8; 32],
    owner: &[u8],
    hour: u64,
) -> Option<Vec<u8>> {
    let keys = MeetingKeys::derive(shared, owner, hour);
    let (pk, _) = create_keypair(&keys.sign_seed());
    nodes[who]
        .dht
        .get_mutable_item(pk, &keys.salt(), clock.now());
    for _ in 0..20 {
        round(nodes, clock);
        if let Some(frame) = authoritative_item(&mut nodes[who].dht) {
            return frame;
        }
    }
    None
}

/// Two hosts behind closed routers - they reach each other only through the DHT,
/// never directly - and one's address changes. The pair finds the new address
/// through the meeting note within the fifteen-second budget.
#[test]
fn two_hosts_behind_closed_routers_reconnect_within_fifteen_seconds() {
    let clock = ManualClock::new();
    let mut nodes = build_net(20, &clock);
    bootstrap(&mut nodes, &clock);
    run_rounds(&mut nodes, &clock, 14);

    let shared = [7u8; 32];
    let owner = b"host-a";
    let hour = HOUR;
    let keys = MeetingKeys::derive(&shared, owner, hour);

    // Host A publishes its first address; host B finds it through the DHT.
    let addr1 = addr("10.0.0.5:4000");
    publish(&mut nodes[0], &clock, &keys, NOW_SECS, vec![addr1]);
    run_rounds(&mut nodes, &clock, 8);
    let first = find(&mut nodes, &clock, 1, &shared, owner, hour)
        .and_then(|frame| open_note(&keys, hour * 3600 + 60, &frame).ok())
        .expect("host B found host A's first note");
    assert_eq!(first, vec![addr1]);

    // A minute passes; host A's address changes behind its closed router and
    // it republishes under the new minute's sequence, which replaces the
    // stored note on the nodes that hold it.
    clock.advance(Duration::from_secs(60));
    let addr2 = addr("10.0.0.9:5000");
    let republished_at = clock.now().as_duration().as_secs();
    publish(&mut nodes[0], &clock, &keys, NOW_SECS + 60, vec![addr2]);

    // Let the new note propagate to the nodes closest to the label, then host
    // B looks it up: the answer must carry the new address within fifteen
    // seconds of the republish.
    run_rounds(&mut nodes, &clock, 6);
    let (peer_pk, _) = create_keypair(&keys.sign_seed());
    nodes[1]
        .dht
        .get_mutable_item(peer_pk, &keys.salt(), clock.now());
    let mut frame = None;
    while frame.is_none() {
        round(&mut nodes, &clock);
        frame = authoritative_item(&mut nodes[1].dht).and_then(|r| r);
        if clock.now().as_duration().as_secs() - republished_at > 15 {
            break;
        }
    }
    let elapsed = clock.now().as_duration().as_secs() - republished_at;
    let second = frame
        .and_then(|frame| open_note(&keys, hour * 3600 + 120, &frame).ok())
        .expect("host B found host A's new note");
    assert_eq!(second, vec![addr2]);
    assert!(
        elapsed <= 15,
        "the pair reconnected in {elapsed}s, over the fifteen-second budget"
    );
}
