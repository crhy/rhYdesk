//! The meeting point in the daemon (task dp5, design direct-p2p.md §6.4).
//!
//! While the `meeting` setting is on, every paired computer gets a meeting
//! client: it stores this machine's sealed note under its hourly label in the
//! mainline DHT and looks for the peer's, so a pair that has lost each other's
//! address finds it again through the DHT. The candidates a note yields are kept
//! behind `PairMeeting::candidates`, for the knock path to open the way to.
//! While the setting is off, nothing is bound and not one packet leaves.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rhydesk_identity::DeviceId;
use tokio::net::UdpSocket as AsyncUdpSocket;
use tokio::sync::{mpsc, oneshot};
use x25519_dalek::{PublicKey, StaticSecret};

use rhydesk_meeting::client::{system_clock, MeetingClient, Refresh, Refreshed};

/// How often a paired computer refreshes its note once it has found the peer:
/// publish ours and look for theirs. The label changes hourly, so two minutes
/// keeps the note fresh without asking much of the DHT.
const REFRESH_EVERY: Duration = Duration::from_secs(120);
/// How often while the pair has not found each other yet: a computer that is
/// still looking refreshes every couple of seconds, so a peer that published a
/// new address is picked up at once and the note carries the outside address
/// the DHT nodes agree on (which the first refresh cannot know yet).
const LOOKING_EVERY: Duration = Duration::from_secs(2);
/// How long one refresh waits for its answer before the loop goes on.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// The DHT bootstrap nodes a meeting client seeds from: the public mainline
/// routers, or `RHYDESK_DHT_ROUTERS` when set, so a test seeds a private net.
pub fn routers() -> Vec<SocketAddr> {
    rhydesk_meeting::client::routers()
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
/// UDP socket, seed the DHT from `routers`, and refresh every `REFRESH_EVERY`.
/// Each refresh publishes our note (the given candidates plus, once the DHT
/// nodes agree on it, our outside address at `service_port`) and looks for the
/// peer's. The peer's candidates are stored behind `candidates` and handed to
/// `on_found` when they change, so the daemon can open the way to them.
#[allow(clippy::too_many_arguments)]
pub fn start_pair(
    secret: &[u8; 32],
    local_id: DeviceId,
    peer_id: DeviceId,
    peer_static: &[u8; 32],
    candidates: Vec<SocketAddr>,
    service_port: u16,
    routers: &[SocketAddr],
    on_found: Arc<dyn Fn(DeviceId, Vec<SocketAddr>) + Send + Sync>,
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
            println!(
                "meeting: client for {} started, {} routers",
                peer_id.short_fingerprint(),
                routers.len()
            );
            let (tx, rx) = mpsc::channel(16);
            let runner = tokio::spawn(async move {
                let mut client = client;
                client.run(rx).await;
            });
            let mut external: Option<IpAddr> = None;
            let mut last_found: Vec<SocketAddr> = Vec::new();
            // How many reads in a row have returned the same candidate list. The
            // pair publishes its note in two steps (the interface addresses first,
            // the outside address once the DHT nodes agree on it), so the list
            // keeps changing for a few seconds after the first find; only once it
            // has settled does the refresh drop to the idle cadence.
            let mut stable = 0usize;
            loop {
                tokio::time::sleep(if last_found.is_empty() || stable < 2 {
                    LOOKING_EVERY
                } else {
                    REFRESH_EVERY
                })
                .await;
                // Publish our candidates, plus the outside address the DHT nodes
                // agree on at the service port once it is trusted.
                let mut publish = candidates.clone();
                if let Some(addr) = external {
                    let candidate = SocketAddr::new(addr, service_port);
                    if !publish.contains(&candidate) {
                        publish.push(candidate);
                    }
                }
                let (reply_tx, reply_rx) = oneshot::channel::<Refreshed>();
                let command = Refresh {
                    shared,
                    local_id: local_id.as_bytes().to_vec(),
                    peer_id: peer_id.as_bytes().to_vec(),
                    candidates: publish,
                    now_secs: unix_now(),
                    reply: reply_tx,
                };
                if tx.send(command).await.is_err() {
                    break;
                }
                // A refresh whose answer never arrives must not stall the loop:
                // the next one goes out on the same schedule.
                let refreshed = match tokio::time::timeout(REPLY_TIMEOUT, reply_rx).await {
                    Ok(Ok(refreshed)) => refreshed,
                    _ => continue,
                };
                if external.is_none() {
                    external = refreshed.external;
                    if let Some(addr) = external {
                        println!(
                            "meeting: outside address agreed for {}: {}",
                            peer_id.short_fingerprint(),
                            addr
                        );
                    }
                }
                if !refreshed.candidates.is_empty() {
                    if refreshed.candidates != last_found {
                        last_found = refreshed.candidates.clone();
                        *sink.lock().unwrap() = refreshed.candidates.clone();
                        stable = 0;
                        on_found(peer_id, refreshed.candidates);
                    } else {
                        stable += 1;
                    }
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
#[allow(clippy::too_many_arguments)]
pub fn start_all(
    data_dir: &std::path::Path,
    secret: &[u8; 32],
    local_id: &DeviceId,
    peers: &[(DeviceId, [u8; 32])],
    candidates: Vec<SocketAddr>,
    service_port: u16,
    routers: &[SocketAddr],
    on_found: Arc<dyn Fn(DeviceId, Vec<SocketAddr>) + Send + Sync>,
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
                service_port,
                routers,
                Arc::clone(&on_found),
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
        let on_found = Arc::new(|_: DeviceId, _: Vec<SocketAddr>| {});
        let started = start_all(
            &dir,
            &[9u8; 32],
            &device(0),
            &peers,
            vec![],
            21001,
            &[],
            on_found,
        );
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
        let on_found = Arc::new(|_: DeviceId, _: Vec<SocketAddr>| {});
        let started = start_all(
            &dir,
            &[9u8; 32],
            &device(0),
            &peers,
            vec![],
            21001,
            &[],
            on_found,
        );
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
