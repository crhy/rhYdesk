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

fn build_net(count: usize, clock: &ManualClock) -> Vec<Node> {
    let sockets: Vec<UdpSocket> = (0..count)
        .map(|i| {
            let s = UdpSocket::bind(format!("127.{}.0.1:0", i + 1)).unwrap();
            s.set_nonblocking(true).unwrap();
            s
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
    clock.advance(Duration::from_secs(2));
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
        SequenceNumber(HOUR as i64),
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
