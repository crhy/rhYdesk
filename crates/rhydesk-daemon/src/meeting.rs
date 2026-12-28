//! The meeting point in the daemon (task dp5, design direct-p2p.md §6.4).
//!
//! While the `meeting` setting is on, every paired computer gets a meeting
//! client: it stores this machine's sealed note under its hourly label in the
//! mainline DHT and looks for the peer's, so a pair that has lost each other's
//! address finds it again through the DHT. The candidates a note yields are kept
//! behind `PairMeeting::candidates`, for the knock path to open the way to.
//! While the setting is off, nothing is bound and not one packet leaves.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rhydesk_identity::DeviceId;
use tokio::net::UdpSocket as AsyncUdpSocket;
use tokio::sync::{mpsc, oneshot};
use x25519_dalek::{PublicKey, StaticSecret};

use rhydesk_meeting::client::{system_clock, MeetingClient, Refresh, Refreshed};

/// The public mainline DHT bootstrap nodes a meeting client seeds from. The
/// meeting point rides the same DHT the BitTorrent mainline uses; it is never
/// touched by the tests, which stand up a private net instead.
const ROUTERS: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
];

/// How often a paired computer refreshes its note: publish ours and look for
/// the peer's. A pair that just paired finds each other on the first refresh;
/// after that the label changes hourly, so refreshing keeps the note fresh.
const REFRESH_EVERY: Duration = Duration::from_secs(120);

/// The public mainline DHT bootstrap nodes a meeting client seeds from.
pub fn routers() -> Vec<SocketAddr> {
    ROUTERS.iter().filter_map(|r| r.parse().ok()).collect()
}

/// The wall-clock seconds now.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The pair's shared secret: the X25519 ECDH over this machine's static secret
/// and the peer's pinned key - the same secret the knock key comes from.
fn shared_secret(secret: &[u8; 32], peer_static: &[u8; 32]) -> [u8; 32] {
    StaticSecret::from(*secret)
        .diffie_hellman(&PublicKey::from(*peer_static))
        .to_bytes()
}

/// One paired computer's meeting client, driven on its own tokio runtime. The
/// daemon holds the handle; the candidates the newest note of the peer yielded
/// are behind `candidates`, so the knock path can open the way to them.
pub struct PairMeeting {
    /// The candidates the newest note of the peer yielded, refreshed in place.
    pub candidates: Arc<Mutex<Vec<SocketAddr>>>,
    join: std::thread::JoinHandle<()>,
}

impl PairMeeting {
    /// Wait for the client's thread to finish. It runs until the daemon ends,
    /// so this normally blocks for the daemon's whole life.
    pub fn join(self) {
        let _ = self.join.join();
    }
}

/// Start the meeting client for one paired device on its own runtime: bind a
/// UDP socket, seed the DHT from the public routers, and refresh every
/// `REFRESH_EVERY`, storing the peer's candidates behind `candidates`.
pub fn start_pair(
    secret: &[u8; 32],
    local_id: DeviceId,
    peer_id: DeviceId,
    peer_static: &[u8; 32],
    candidates: Vec<SocketAddr>,
    routers: &[SocketAddr],
) -> PairMeeting {
    let shared = shared_secret(secret, peer_static);
    let found = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&found);
    let routers = routers.to_vec();
    let join = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("the meeting runtime starts");
        runtime.block_on(async move {
            let socket = match AsyncUdpSocket::bind("0.0.0.0:0").await {
                Ok(socket) => socket,
                Err(_) => return,
            };
            let client = match MeetingClient::bind(socket, &routers, system_clock()) {
                Ok(client) => client,
                Err(_) => return,
            };
            let (tx, rx) = mpsc::channel(16);
            let runner = tokio::spawn(async move {
                let mut client = client;
                client.run(rx).await;
            });
            let mut tick = tokio::time::interval(REFRESH_EVERY);
            loop {
                tick.tick().await;
                let (reply_tx, reply_rx) = oneshot::channel::<Refreshed>();
                let command = Refresh {
                    shared,
                    local_id: local_id.as_bytes().to_vec(),
                    peer_id: peer_id.as_bytes().to_vec(),
                    candidates: candidates.clone(),
                    now_secs: unix_now(),
                    reply: reply_tx,
                };
                if tx.send(command).await.is_err() {
                    break;
                }
                if let Ok(refreshed) = reply_rx.await {
                    *sink.lock().unwrap() = refreshed.candidates;
                }
            }
            runner.abort();
        });
    });
    PairMeeting {
        candidates: found,
        join,
    }
}

/// Start a meeting client for every paired computer while the setting is on;
/// empty while it is off, so nothing is bound and not one packet leaves.
pub fn start_all(
    data_dir: &std::path::Path,
    secret: &[u8; 32],
    local_id: &DeviceId,
    peers: &[(DeviceId, [u8; 32])],
    candidates: Vec<SocketAddr>,
    routers: &[SocketAddr],
) -> Vec<PairMeeting> {
    if !rhydesk_core::router::meeting(data_dir) {
        return Vec::new();
    }
    peers
        .iter()
        .map(|(id, peer_static)| {
            start_pair(
                secret,
                *local_id,
                *id,
                peer_static,
                candidates.clone(),
                routers,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(byte: u8) -> DeviceId {
        DeviceId::from_public_key(&[byte; 32])
    }

    /// While the meeting setting is off, nothing is started: no socket is bound
    /// and not one packet leaves, however many computers are paired.
    #[test]
    fn while_the_setting_is_off_nothing_is_started() {
        let dir = std::env::temp_dir().join(format!("rhYdesk-meeting-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // No router.json: the meeting point is off by default.
        assert!(!rhydesk_core::router::meeting(&dir));
        let peers = vec![(device(1), [2u8; 32]), (device(2), [3u8; 32])];
        let started = start_all(&dir, &[9u8; 32], &device(0), &peers, vec![], &[]);
        assert!(started.is_empty(), "off: no meeting client is started");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// While the setting is on, one meeting client is started per paired
    /// computer. With no routers the clients bind but send nothing, so the test
    /// never touches the public DHT.
    #[test]
    fn while_the_setting_is_on_every_pair_gets_a_client() {
        let dir = std::env::temp_dir().join(format!("rhYdesk-meeting-on-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        rhydesk_core::router::set_meeting(&dir, true).unwrap();
        let peers = vec![(device(1), [2u8; 32]), (device(2), [3u8; 32])];
        let started = start_all(&dir, &[9u8; 32], &device(0), &peers, vec![], &[]);
        assert_eq!(started.len(), 2, "on: one client per paired computer");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The pair's shared secret is the ECDH over the two pinned static keys, the
    /// same secret both ends compute.
    #[test]
    fn the_shared_secret_is_the_pair_ecdh() {
        let mine = [4u8; 32];
        let theirs_static = StaticSecret::from([5u8; 32]);
        let their_public = PublicKey::from(&theirs_static);
        let shared = shared_secret(&mine, their_public.as_bytes());
        // The other end, using its secret and our public key, gets the same.
        let my_public = PublicKey::from(&StaticSecret::from(mine));
        let theirs = shared_secret(theirs_static.as_bytes(), my_public.as_bytes());
        assert_eq!(shared, theirs);
    }
}
