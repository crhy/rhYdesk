//! A private DHT for the network bench (task dp5 step 5): N frostwire nodes on
//! N addresses inside one namespace, bootstrapped against each other and pumped
//! on the system clock. The meeting scenario seeds its hosts from these nodes,
//! never from the public DHT.
//!
//! Usage: `rhydesk-dht-net <comma-separated host:port list>`, e.g.
//! `rhydesk-dht-net 10.77.0.20:6881,10.78.0.20:6881,...`.

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use frostwire_dht::{
    settings::DhtSettings,
    time::{Clock, SystemClock},
    tracker::Dht,
};

struct Node {
    dht: Dht,
    socket: UdpSocket,
    id: frostwire_dht::tracker::SocketId,
}

fn main() {
    let addrs: Vec<SocketAddr> = std::env::args()
        .nth(1)
        .expect("usage: rhydesk-dht-net <comma-separated host:port list>")
        .split(',')
        .filter_map(|a| a.trim().parse().ok())
        .collect();
    let clock = SystemClock::new();
    let mut nodes: Vec<Node> = addrs
        .iter()
        .map(|addr| {
            let socket = UdpSocket::bind(*addr).expect("bind the DHT node address");
            socket
                .set_nonblocking(true)
                .expect("the DHT socket is non-blocking");
            let mut dht = Dht::builder(DhtSettings::default()).build();
            let id = dht.add_socket(*addr, Some(addr.ip()), clock.now());
            dht.start(clock.now());
            Node { dht, socket, id }
        })
        .collect();
    // Every node seeds from all the others, so the net is one connected DHT.
    for node in nodes.iter_mut() {
        node.dht.bootstrap(&addrs, clock.now());
    }
    let mut buf = vec![0u8; 2048];
    loop {
        let now = clock.now();
        for node in nodes.iter_mut() {
            node.dht.poll(now);
        }
        for node in nodes.iter_mut() {
            while let Some(dg) = node.dht.poll_transmit() {
                let _ = node.socket.send_to(&dg.payload, dg.to);
            }
            while let Ok((n, from)) = node.socket.recv_from(&mut buf) {
                node.dht.incoming_packet(node.id, from, &buf[..n], now);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
