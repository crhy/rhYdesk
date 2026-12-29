//! What one meeting client finds, for the network bench (task dp5 step 5): bind
//! against the given routers, refresh twice the way `connect` does, and print
//! the outside address the DHT nodes agree on and the peer's candidates.
//!
//! Usage: `rhydesk-meeting-probe <comma-separated routers> <port>`.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use rhydesk_meeting::client::{system_clock, MeetingClient, Refresh, Refreshed};
use tokio::net::UdpSocket;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let routers: Vec<SocketAddr> = args
        .next()
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let port: u16 = args.next().and_then(|s| s.parse().ok()).unwrap_or(41000);
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .expect("the probe binds a UDP socket");
    let mut client = MeetingClient::bind(socket, &routers, system_clock()).expect("the DHT builds");
    // Warm up on the system clock the way the bench does, so the report below is
    // about a DHT that has had time to learn the net.
    let warm = std::time::Instant::now();
    while warm.elapsed() < Duration::from_secs(3) {
        client.pump_now().await;
    }
    let (nodes, get_peers_in, get_in) = client.dht_size();
    println!(
        "probe: warm-up done, routing table nodes={nodes}, get_peers_in={get_peers_in}, get_in={get_in}"
    );
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let runner = tokio::spawn(async move { client.run(rx).await });

    let mut external: Option<IpAddr> = None;
    for attempt in 0..2 {
        let mut own = vec![SocketAddr::from(([10, 0, 0, 5], port))];
        if let Some(addr) = external {
            own.push(SocketAddr::new(addr, port));
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<Refreshed>();
        let command = Refresh {
            shared: [7u8; 32],
            local_id: vec![1u8; 32],
            // The peer id is our own, so the note we publish is the note we look
            // for: what comes back proves the round trip through the DHT.
            peer_id: vec![1u8; 32],
            candidates: own,
            now_secs,
            reply: reply_tx,
        };
        if tx.send(command).await.is_err() {
            break;
        }
        let start = std::time::Instant::now();
        if let Ok(Ok(refreshed)) = tokio::time::timeout(Duration::from_secs(6), reply_rx).await {
            if external.is_none() {
                external = refreshed.external;
            }
            println!(
                "probe: attempt {} in {}s external={:?} candidates={:?}",
                attempt,
                start.elapsed().as_secs(),
                refreshed.external,
                refreshed.candidates
            );
        } else {
            println!("probe: attempt {} timed out after 6s", attempt);
        }
    }
    runner.abort();
}
