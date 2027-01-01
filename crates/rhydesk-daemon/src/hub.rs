//! The listening hub (task rd12): one TCP port, one controller at a time,
//! and the watches that make revoke and new invitations take effect at once.
//!
//! [`DaemonHub::run`] accepts connections on a non-blocking listener and runs
//! each through [`crate::session::handle_connection`] on its own thread. Every
//! tick it reloads `access.json` when the file changed (a revoke or a
//! re-issue) and re-authorizes the live session against the current state and
//! the clock even when the file did not change: a grant can expire by time
//! alone, so the tick is a timer re-check, not only a file watch (task rd21).
//! When the grant no longer passes, the session is closed at once. The same
//! tick services [`DaemonHub::revoke_now`] (the direct signal) and
//! [`DaemonHub::stop`] (the sysvinit stop path).

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use rhydesk_directory::{
    Access, AccessError, Clock, Computers, Grant, GrantStore, MeshTicket, ReplayLog, System,
    SystemClock, Ticket, TicketEpoch, TicketError,
};
use rhydesk_identity::{DeviceId, Identity};
use rhydesk_transport::{Link, StaticKeys};

use crate::attempts::{warning_for, Attempt, AttemptLog, Gate};
use crate::block::BlockList;
use crate::lock::lock_state;
use crate::mesh;
use crate::notify::HostNotifier;
use crate::place::Place;
use crate::protocol::Warning;
use crate::session;
use crate::source::{FrameSource, InputSink};
use crate::ui::HostUi;
use crate::DaemonError;
use rhydesk_core::dualstack::Listeners;
use rhydesk_core::protocol::ConnectionLimiter;
use rhydesk_mesh;

/// How long the accept loop sleeps between polls, in milliseconds.
const ACCEPT_POLL_MS: u64 = 100;

/// Default TCP port the daemon listens on. `share` uses 21000 for pairing;
/// the daemon is its own listener, so it takes the next one. The constant lives
/// in the portable core so the FFI bridge can reach it without the daemon.
pub use rhydesk_core::DEFAULT_PORT;

/// File name of the inbound list inside the directory folder.
const ACCESS_FILE: &str = "access.json";

/// Every grant's unattended window, by controller.
type UnattendedWindows = Vec<(DeviceId, Option<u64>)>;

/// The knock filter's key list, shared with every filter the listener built
/// (task dp2 repair): the daemon updates it when a pairing lands after the
/// listener started, so the new pair's knock passes at once.
type SharedKnockKeys = Arc<Mutex<Vec<rhydesk_quic::KnockKey>>>;

/// The one active controller session.
pub struct ActiveSession {
    pub device: DeviceId,
    pub name: String,
    pub stop: mpsc::Sender<()>,
    /// A duplicate of the session's stream (task rd22): shutting it down
    /// unblocks the pump at once, so a stop, a revoke or an expiry lands in
    /// well under 300 ms even while the pump is blocked on a send over a slow
    /// link.
    pub stream: Link,
    /// Set by the session thread when its pump ends (issue #40 step 1): the
    /// slot still holds the session until `unregister` runs, so a reconnect
    /// from the same device in that window replaces its own dead session
    /// instead of being refused as busy.
    pub done: Arc<AtomicBool>,
    /// The host's red warnings for this session (issue #40 step 4): the pump
    /// drains it and sends each to the controller as a [`KIND_WARNING`]
    /// message, so the person already connected sees the attempt too.
    pub warnings: mpsc::Sender<Warning>,
}

/// The last loaded view of `access.json`: the grant list plus the file time
/// it was read at, so the tick knows when to reload (task rd21).
#[derive(Default)]
struct GrantWatch {
    access: Option<Access>,
    mtime: Option<SystemTime>,
}

/// Held while a ticket is checked and written down, and while a phone is
/// revoked, so neither can slip in between the other's steps.
static TICKETS: Mutex<()> = Mutex::new(());

/// At most this many mesh keys per phone in an hour (qr3c).
const MESH_KEYS_PER_HOUR: usize = 10;
/// The rate-limit window in seconds (qr3c).
const MESH_KEY_WINDOW_SECS: u64 = 3600;
/// Where our own knocks start their nonce counter: above the largest candidate
/// list an opener reads back, so its answer is never taken for one of its own.
const KNOCK_NOUNCE_BASE: u32 = 1024;

/// The name a stranger gave itself, fit for a list: at most 40 characters, no
/// control characters and none that turn the writing direction around.
fn clean_name(name: &str, device: &DeviceId) -> String {
    let kept: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
        .take(40)
        .collect();
    let kept = kept.trim();
    if kept.is_empty() {
        format!("Device {}", device.short_fingerprint())
    } else {
        kept.to_string()
    }
}

/// The listening hub. Clone it to hand to connection threads.
#[derive(Clone)]
pub struct DaemonHub {
    identity: Arc<Identity>,
    keys: Arc<StaticKeys>,
    data_dir: PathBuf,
    active: Arc<Mutex<Option<ActiveSession>>>,
    stop: Arc<AtomicBool>,
    close_request: Arc<Mutex<Option<DeviceId>>>,
    watch: Arc<Mutex<GrantWatch>>,
    clock: Arc<dyn Clock>,
    /// Every grant's unattended window as it stood when the live session
    /// started. An approval that appears or grows while a remote controller is
    /// connected is withdrawn: the design never accepts an approval made with
    /// input that may come from a remote session (design 06).
    unattended_snapshot: Arc<Mutex<Option<UnattendedWindows>>>,
    /// The host's "someone is connected" announcements (task rd44), set by
    /// the binary once the desktop is up. `None` until then - and in the
    /// tests that do not care - so a session simply announces nothing.
    notifier: Arc<Mutex<Option<Arc<dyn HostNotifier>>>>,
    /// Sessions arriving over the embedded mesh (task rk3m): the tailnet
    /// listener hands them over one by one, and the accept loop below picks
    /// them up between LAN polls. `None` when the machine is not on a mesh.
    mesh: Arc<Mutex<Option<mpsc::Receiver<Link>>>>,
    /// Sessions arriving over UDP at the same port as TCP (task dp1 step 5):
    /// the QUIC listener hands them over one by one, and the accept loop picks
    /// them up between polls. `None` when the port has no UDP listener.
    udp: Arc<Mutex<Option<rhydesk_quic::UdpListener>>>,
    /// The knock filter's key list, shared with every filter the listener
    /// built (task dp2 repair): the daemon updates it when a pairing lands
    /// after the listener started, so the new pair's knock passes at once.
    knock_keys_shared: Arc<Mutex<Option<SharedKnockKeys>>>,
    /// A second handle on the listener's UDP socket (design direct-p2p.md §5):
    /// the daemon opens from the very port it answers on, so the peer's router
    /// sees our knocks and the session on one outside port. `None` when the port
    /// has no UDP listener or no second handle could be taken.
    open_socket: Arc<Mutex<Option<std::net::UdpSocket>>>,
    /// The seven-day record of refused connection attempts (issue #40 step 2).
    attempts: Arc<AttemptLog>,
    /// The offline place lookup (issue #40 step 3): the user's city database
    /// when present, else the shipped country one, else nothing.
    place: Arc<Place>,
    /// The addresses the owner blocked from the red warning (issue #40 step 4):
    /// twenty-four hours each, checked before the hello is read.
    blocks: Arc<BlockList>,
    /// The X11 display the host's clipboard worker owns (issue #20): `None`
    /// means the daemon's own `$DISPLAY`. The binary leaves it alone; the
    /// end-to-end tests point it at a private Xvfb.
    display: Option<String>,
    /// The sha256 the mesh invite pins the owner's headscale binary to
    /// (qr3c): the pinned release in production, a fake CLI in the tests.
    mesh_pin: Arc<Mutex<String>>,
    /// Whether a visitor from this very computer raises the red warning too:
    /// never in production; the tests' strangers all live here.
    warn_about_itself: bool,
    /// The mesh keys each phone drew, by the second they were issued (qr3c):
    /// at most ten per hour, counted on the hub's clock.
    mesh_keys: Arc<Mutex<HashMap<DeviceId, Vec<u64>>>>,
    /// The router's mapping state while opening is on (task rz2 step 4): the
    /// daemon port is mapped while incoming connections are on, and removed
    /// when they are off. `None` until the first tick that needs it.
    router: Arc<Mutex<Option<rhydesk_core::router::Maintainer>>>,
    /// Connection limits per address and in total (task rz2 step 5): a flood
    /// is dropped silently once the window is full, counted on the hub's clock.
    limiter: Arc<Mutex<ConnectionLimiter>>,
    /// Whether a router open is in flight (task rz2 step 5): the open talks to
    /// the router over the network and can block for seconds, so it runs off
    /// the accept loop; this flag keeps one open at a time.
    router_ensuring: Arc<AtomicBool>,
    /// The meeting-point clients, one per paired computer, started while the
    /// meeting setting is on (task dp5). Empty while it is off, so nothing is
    /// bound and not one packet leaves.
    meeting: Arc<Mutex<Vec<crate::meeting::PairMeeting>>>,
}

impl DaemonHub {
    /// A hub over `identity` and its static Noise keys, reading its inbound
    /// list from `data_dir` on the system clock. The static keys are the ones
    /// the pairing invitation and the directory records pin (task rd20).
    pub fn new(identity: Identity, keys: StaticKeys, data_dir: PathBuf) -> Self {
        Self::new_with_clock(identity, keys, data_dir, Arc::new(SystemClock))
    }

    /// A hub with an injected clock: every expiry check reads this clock, so
    /// tests decide time without sleeping.
    pub fn new_with_clock(
        identity: Identity,
        keys: StaticKeys,
        data_dir: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let attempts = Arc::new(AttemptLog::open(&data_dir));
        let place = Arc::new(Place::open(
            &data_dir,
            crate::place::shipped_path().as_deref(),
        ));
        let blocks = Arc::new(BlockList::open(&data_dir));
        Self {
            identity: Arc::new(identity),
            keys: Arc::new(keys),
            data_dir,
            active: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            close_request: Arc::new(Mutex::new(None)),
            watch: Arc::new(Mutex::new(GrantWatch::default())),
            clock,
            unattended_snapshot: Arc::new(Mutex::new(None)),
            notifier: Arc::new(Mutex::new(None)),
            mesh: Arc::new(Mutex::new(None)),
            udp: Arc::new(Mutex::new(None)),
            knock_keys_shared: Arc::new(Mutex::new(None)),
            open_socket: Arc::new(Mutex::new(None)),
            attempts,
            place,
            blocks,
            display: None,
            mesh_pin: Arc::new(Mutex::new(rhydesk_mesh::HEADSCALE_SHA256.to_string())),
            warn_about_itself: false,
            mesh_keys: Arc::new(Mutex::new(HashMap::new())),
            router: Arc::new(Mutex::new(None)),
            limiter: Arc::new(Mutex::new(ConnectionLimiter::new())),
            router_ensuring: Arc::new(AtomicBool::new(false)),
            meeting: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The display the host's clipboard worker opens (issue #20). `None` is the
    /// daemon's own `$DISPLAY`; a test passes a private Xvfb name.
    pub fn with_display(mut self, display: Option<String>) -> Self {
        self.display = display;
        self
    }

    /// The sha256 the mesh invite pins the owner's headscale binary to
    /// (qr3c): production keeps the pinned release; a test points it at a
    /// fake CLI whose hash it computed.
    pub fn with_mesh_pin(self, pin: impl Into<String>) -> Self {
        *self
            .mesh_pin
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = pin.into();
        self
    }

    /// The display the host's clipboard worker owns, as [`ClipboardSync`] takes
    /// it: `None` means `$DISPLAY`.
    pub fn clipboard_display(&self) -> Option<&str> {
        self.display.as_deref()
    }

    /// Bind the listening port; `0` asks the OS for an ephemeral port. The
    /// listeners are non-blocking: [`DaemonHub::run`] polls them. They answer
    /// both stacks - the IPv6 socket carries `IPV6_V6ONLY` off explicitly, so
    /// an IPv4 dial arrives on Windows too (task rz2b step 1).
    pub fn bind(port: u16) -> Result<Listeners, DaemonError> {
        Ok(Listeners::bind(port)?)
    }

    /// Accept connections until [`DaemonHub::stop`] is signalled.
    pub fn run(
        &self,
        listener: Listeners,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> Result<(), DaemonError> {
        println!("rhydeskd listening on {}", listener.local_addr()?);
        let release = Arc::clone(&sink);
        let outcome = self.accept(listener, ui, source, sink);
        // Issue #37: the daemon going down ends every live session with it, so
        // whatever the host still holds is released before it goes. A session
        // thread that is still pumping sees the cut and releases through its
        // own teardown; this covers the one that is not.
        release.release_all();
        outcome
    }

    /// The accept loop itself: one controller at a time, the grant list watched
    /// every tick, and a close request served when one is pending.
    fn accept(
        &self,
        listener: Listeners,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> Result<(), DaemonError> {
        // The daemon's own port: a mesh session arrives on a tsnet socketpair
        // with no local address, so the port is given to each session rather
        // than read from its stream.
        let service_port = listener.local_addr()?.port();
        // Task dp2 step 1: the same port number over UDP, behind the knock
        // filter (design direct-p2p.md §3), while incoming connections are on. A
        // host that cannot bind it simply has no QUIC way; the TCP listener
        // below still answers. The knock keys are the paired devices' (empty
        // until one is paired: with no key the filter answers nobody, so a
        // stranger never gets the QUIC path open - task dp2 repair). The key
        // list is shared, so a pairing that lands later is honoured at once.
        let keys = self.knock_keys();
        if let Ok(mut sockets) = rhydesk_quic::udp_sockets(service_port) {
            // Keep a second handle on the first socket so opening leaves from the
            // port the listener answers on (design §5): the peer's router then
            // has one established entry covering both our knocks and the session.
            if let Some(first) = sockets.pop() {
                if let Ok((listening, opening)) = rhydesk_quic::dup_udp(first) {
                    sockets.push(listening);
                    *lock_state(&self.open_socket, "opening socket") = Some(opening);
                }
            }
            if let Ok((udp, shared)) = rhydesk_quic::listen_udp_knocked_on(
                sockets,
                keys,
                Arc::new(rhydesk_quic::SystemClock),
            ) {
                *lock_state(&self.udp, "udp listener") = Some(udp);
                *lock_state(&self.knock_keys_shared, "knock keys") = Some(shared);
            }
        }
        // Task dp5: while the meeting setting is on, a meeting client per paired
        // computer stores our sealed note in the mainline DHT and looks for the
        // peer's, so a pair that lost each other's address finds it again; while
        // it is off, nothing is bound and not one packet leaves. The note carries
        // our interface addresses at the service port, plus the outside address
        // the DHT nodes agree on once three networks concur; when a refresh finds
        // the peer's new candidates we open the way to them (design §5).
        let candidates: Vec<SocketAddr> = crate::iface::interface_addresses()
            .iter()
            .map(|ip| SocketAddr::new(*ip, service_port))
            .collect();
        let meeting_hub = self.clone();
        let on_found = Arc::new(move |device: DeviceId, found: Vec<SocketAddr>| {
            meeting_hub.open_toward(&device, &found);
        });
        // Resolving the DHT routers is a DNS lookup that can block for seconds
        // on a host with no resolver. While the meeting setting is off, start_all
        // returns before it uses them, so resolving them here only delays the
        // accept loop's first tick - the tick that maps the daemon's port. So the
        // lookup is skipped when the meeting is off.
        let routers = if rhydesk_core::router::meeting(&self.data_dir) {
            crate::meeting::routers()
        } else {
            Vec::new()
        };
        let meetings = crate::meeting::start_all(
            &self.data_dir,
            self.keys.secret(),
            self.identity.device_id(),
            &self.meeting_peers(),
            candidates,
            service_port,
            &routers,
            on_found,
        );
        *lock_state(&self.meeting, "meeting clients") = meetings;
        while !self.stop.load(Ordering::Relaxed) {
            self.watch_access();
            self.service_close_request();
            match listener.accept() {
                Ok((stream, peer_addr)) => {
                    // The dual-stack listener delivers an IPv4 peer as a mapped
                    // address; carry the plain form into the session.
                    let peer_addr = rhydesk_core::unmapped(peer_addr);
                    let stream = Link::tcp(stream);
                    // Task rz2b step 3: the per-address limit is applied in
                    // `handle_connection`, once the hello has proved whether the
                    // peer holds a paired key - a paired device is never counted,
                    // a stranger is. The accept loop itself stays open so the
                    // owner's own reconnects are never dropped here.
                    stream.set_blocking(true)?;
                    // Input and frame tails must not wait on Nagle.
                    stream.set_nodelay()?;
                    let hub = self.clone();
                    let ui = Arc::clone(&ui);
                    let source = Arc::clone(&source);
                    let sink = Arc::clone(&sink);
                    thread::spawn(move || {
                        if let Err(error) = session::handle_connection(
                            stream,
                            peer_addr,
                            service_port,
                            hub,
                            ui,
                            source,
                            sink,
                        ) {
                            println!("session from {peer_addr} failed: {error}");
                        }
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // A QUIC session next, so a UDP peer is served as soon as
                    // the TCP listener has nothing waiting.
                    if let Some(stream) = self.take_udp_session() {
                        self.serve_quic(
                            stream,
                            service_port,
                            Arc::clone(&ui),
                            Arc::clone(&source),
                            Arc::clone(&sink),
                        );
                        continue;
                    }
                    // A mesh session first, so a tailnet peer is served as
                    // soon as the LAN listener has nothing waiting.
                    if let Some(stream) = self.take_mesh_session() {
                        self.serve_mesh(
                            stream,
                            service_port,
                            Arc::clone(&ui),
                            Arc::clone(&source),
                            Arc::clone(&sink),
                        );
                        continue;
                    }
                    thread::sleep(Duration::from_millis(ACCEPT_POLL_MS));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Signal the hub to stop its accept loop (the sysvinit stop path).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // qr4b step 4: the shutdown write lands what the five-second throttle
        // held back.
        self.attempts.flush();
    }

    /// Close the active session now: the strip's "Stop sharing" shortcut.
    pub fn stop_active(&self) {
        let active = lock_state(&self.active, "active session");
        if let Some(active) = active.as_ref() {
            signal_close(active);
        }
    }

    /// Hand the hub the embedded mesh's sessions (task rk3m): every tailnet
    /// peer that dials this machine joins the same one-controller-at-a-time
    /// queue as the LAN ones, with the same consent.
    pub fn set_mesh_listener(&self, receiver: mpsc::Receiver<Link>) {
        let mut mesh = lock_state(&self.mesh, "mesh listener");
        *mesh = Some(receiver);
    }

    /// The next QUIC session, if one has arrived (task dp1 step 5).
    fn take_udp_session(&self) -> Option<Link> {
        let udp = lock_state(&self.udp, "udp listener");
        udp.as_ref()
            .and_then(|listener| listener.next())
            .map(Link::quic)
    }

    /// Run one QUIC session on its own thread, exactly as the TCP path does:
    /// same hello, same consent, same one-controller-at-a-time rule.
    fn serve_quic(
        &self,
        stream: Link,
        service_port: u16,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) {
        stream.set_blocking(true).ok();
        stream.set_nodelay().ok();
        let peer = stream.peer_addr();
        let hub = self.clone();
        let ui = Arc::clone(&ui);
        let source = Arc::clone(&source);
        let sink = Arc::clone(&sink);
        thread::spawn(move || {
            if let Err(error) =
                session::handle_connection(stream, peer, service_port, hub, ui, source, sink)
            {
                println!("quic session from {peer} failed: {error}");
            }
        });
    }

    /// The next mesh session, if one has arrived (task rk3m).
    fn take_mesh_session(&self) -> Option<Link> {
        let mesh = lock_state(&self.mesh, "mesh listener");
        mesh.as_ref().and_then(|receiver| receiver.try_recv().ok())
    }

    /// Run one mesh session on its own thread, exactly as the LAN path does:
    /// same hello, same consent, same one-controller-at-a-time rule. A tailnet
    /// peer has no LAN address to report, so the log line shows the loopback
    /// end; the session is authorised by its identity key, as always.
    fn serve_mesh(
        &self,
        stream: Link,
        service_port: u16,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) {
        stream.set_blocking(true).ok();
        stream.set_nodelay().ok();
        let hub = self.clone();
        let ui = Arc::clone(&ui);
        let source = Arc::clone(&source);
        let sink = Arc::clone(&sink);
        thread::spawn(move || {
            let peer: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
            if let Err(error) =
                session::handle_connection(stream, peer, service_port, hub, ui, source, sink)
            {
                println!("mesh session failed: {error}");
            }
        });
    }

    /// Mark `device` for closing: the next tick closes its session. The CLI
    /// revoke path lands here through the `access.json` watch instead.
    pub fn revoke_now(&self, device: DeviceId) {
        *lock_state(&self.close_request, "close request") = Some(device);
    }

    /// The active controller, if any (one controller at a time).
    pub fn active_device(&self) -> Option<DeviceId> {
        lock_state(&self.active, "active session")
            .as_ref()
            .map(|active| active.device)
    }

    /// Set the host's connected-notification announcements (task rd44): the
    /// binary wires the desktop notifier once the daemon is up.
    pub fn set_notifier(&self, notifier: Arc<dyn HostNotifier>) {
        *lock_state(&self.notifier, "notifier") = Some(notifier);
    }

    /// The announcements notifier, if the binary wired one.
    pub fn notifier(&self) -> Option<Arc<dyn HostNotifier>> {
        lock_state(&self.notifier, "notifier").clone()
    }

    /// The daemon's identity.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The daemon's static Noise keys: the ones the invitation and the
    /// directory records pin, presented in every handshake (task rd20).
    pub fn static_keys(&self) -> &StaticKeys {
        &self.keys
    }

    /// The directory folder holding `access.json` and the vault.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The knock keys (design direct-p2p.md §3): one per paired device, derived
    /// from this machine's static secret and the device's pinned X25519 public
    /// key. The knocked QUIC listener accepts a knock from any of them; with no
    /// paired device yet the list is empty and the filter answers nobody until
    /// a key arrives (task dp2 repair).
    pub fn knock_keys(&self) -> Vec<rhydesk_quic::KnockKey> {
        let secret = *self.keys.secret();
        Computers::open(self.data_dir.clone())
            .map(|computers| {
                computers
                    .list()
                    .iter()
                    .filter(|record| !record.static_key().iter().all(|&byte| byte == 0))
                    .map(|record| {
                        rhydesk_quic::KnockKey::from_statics(&secret, record.static_key())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The knock key for one paired device (design §3): the pair's shared key
    /// from this machine's static secret and the device's pinned X25519 key.
    /// `None` when the device is not paired or holds no static key.
    pub fn knock_key_for(&self, device: &DeviceId) -> Option<rhydesk_quic::KnockKey> {
        let secret = *self.keys.secret();
        Computers::open(self.data_dir.clone())
            .ok()
            .and_then(|computers| {
                computers
                    .get(device)
                    .filter(|record| !record.static_key().iter().all(|&byte| byte == 0))
                    .map(|record| {
                        rhydesk_quic::KnockKey::from_statics(&secret, record.static_key())
                    })
            })
    }

    /// The paired computers a meeting client serves (task dp5): each with a
    /// pinned static key, as (device id, pinned X25519 key).
    pub fn meeting_peers(&self) -> Vec<(DeviceId, [u8; 32])> {
        Computers::open(self.data_dir.clone())
            .map(|computers| {
                computers
                    .list()
                    .iter()
                    .filter(|record| !record.static_key().iter().all(|&byte| byte == 0))
                    .map(|record| (record.device_id(), *record.static_key()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The current grant for `device`, checked against the hub's clock: fails
    /// when there is no grant, it is revoked, or it has expired. The session
    /// pump re-evaluates its rights with this on every pass, so a grant change
    /// or an expiry reaches the live session (task rd21). The loaded list is
    /// refreshed by the tick whenever `access.json` changes.
    pub fn current_grant(&self, device: &DeviceId) -> Result<Grant, AccessError> {
        let mut watch = lock_state(&self.watch, "grant watch");
        if watch.access.is_none() {
            watch.mtime = file_mtime(&self.data_dir);
            watch.access = Access::open_with(&self.data_dir, self.clock.clone()).ok();
        }
        match watch.access.as_ref() {
            Some(access) => access.authorize(device).cloned(),
            None => Err(AccessError::NoGrant(*device)),
        }
    }

    /// A fresh read of the grant for `device` from disk, checked against the
    /// hub's clock. The session runs this after the consent prompt returns, so
    /// a revoke or expiry that landed during the prompt is caught (task rd21).
    pub fn authorize_fresh(&self, device: &DeviceId) -> Result<Grant, AccessError> {
        let access = Access::open_with(&self.data_dir, self.clock.clone())?;
        access.authorize(device).cloned()
    }

    /// Whether `device` may be served without the consent prompt now: a fresh
    /// read of its grant is live and carries an open unattended window on the
    /// hub's clock (design 06, `Grant::is_unattended_at`).
    pub fn is_unattended(&self, device: &DeviceId) -> bool {
        self.authorize_fresh(device)
            .is_ok_and(|grant| grant.is_unattended_at(self.clock.now_unix_secs()))
    }

    /// The live standing grant for `device` (issue #39), if it holds one: a
    /// fresh read that is live (no grant, revoked or expired fails) and marked
    /// standing. The consent phase serves it without the prompt, with the
    /// grant's own scope.
    pub fn standing_grant(&self, device: &DeviceId) -> Option<Grant> {
        self.authorize_fresh(device)
            .ok()
            .filter(|grant| grant.is_standing())
    }

    /// Correct the name a connected computer is stored under (issue #5 step 4):
    /// the computer list and its grant both take the name the device says it goes
    /// by now, unless the owner renamed that computer by hand. Best effort - a
    /// list that cannot be read changes nothing and the session goes on. `Some`
    /// when a stored name changed, so the caller can use the new word.
    pub fn correct_names(&self, device: DeviceId, name: &str) -> Option<String> {
        let mut changed = false;
        if let Ok(mut computers) = Computers::open(self.data_dir.clone()) {
            changed |= computers.refresh_name(&device, name).unwrap_or(false);
        }
        if let Ok(store) = GrantStore::open(self.data_dir.clone()) {
            changed |= store.rename_subject(&device, name).unwrap_or(false);
        }
        changed.then(|| name.to_string())
    }

    /// Remember what a connected computer runs (issue #5): the family, the
    /// distribution and the families it derives from, cleaned because they came
    /// from the other side. Refreshed at every connection, so the list draws the
    /// logo of the system the computer has now. Best effort - a list that cannot
    /// be read changes nothing and the session goes on.
    pub fn remember_system(&self, device: DeviceId, system: &System) {
        if let Ok(mut computers) = Computers::open(self.data_dir.clone()) {
            let _ = computers.set_system(&device, system);
        }
    }

    /// Remember the UDP address a connected computer is seen from (design
    /// direct-p2p.md §4 item 5): the observed address becomes a remembered route
    /// for the next opening, so the path the session actually answered on is
    /// aimed at again. Best effort - a list that cannot be read changes nothing
    /// and the session goes on.
    pub fn remember_observed(&self, device: DeviceId, addr: std::net::SocketAddr) {
        if let Ok(mut computers) = Computers::open(self.data_dir.clone()) {
            let _ = computers.add_route(&device, &addr.to_string());
        }
    }

    /// Open the way to one address of a paired computer (design
    /// direct-p2p.md §5: both sides knock, so each router has an established
    /// entry for the other's traffic before the other dials). The knocks leave
    /// from the daemon's own listener socket, on the opener's schedule, for at
    /// most 8 s, on their own thread so the session they belong to is not held
    /// up. The socket is only sent from: reading it would take QUIC packets away
    /// from the listener. The knocks carry `device`'s key, so the peer's filter
    /// accepts them.
    pub fn open_toward(&self, device: &DeviceId, addrs: &[std::net::SocketAddr]) {
        let key = match self.knock_key_for(device) {
            Some(key) => key,
            None => return,
        };
        let socket = match lock_state(&self.open_socket, "opening socket").take() {
            Some(socket) => socket,
            None => match std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)) {
                Ok(socket) => socket,
                Err(_) => return,
            },
        };
        let hub = self.clone();
        let addrs = addrs.to_vec();
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let mut round = 0u32;
            while start.elapsed() < std::time::Duration::from_millis(rhydesk_quic::OPEN_MAX_MS) {
                let nonce = {
                    let mut nonce = [0u8; 12];
                    // The opener on the other end reads the first four bytes of a
                    // knock answer as the index of the candidate that answered, so
                    // our own knocks start above the largest candidate list: the
                    // peer records the address ours arrived on instead of taking it
                    // for one of its own.
                    nonce[..4].copy_from_slice(&(round + KNOCK_NOUNCE_BASE).to_be_bytes());
                    nonce
                };
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64 / 1000)
                    .unwrap_or(0);
                // Every candidate is knocked from the one socket on the service
                // port, so the knock that reaches the peer is the reply of the
                // flow its own opener left from: its router takes it as established.
                let source = socket.local_addr().unwrap_or(addrs[0]);
                for addr in addrs.iter().copied() {
                    let _ = socket.send_to(
                        &rhydesk_quic::knock::build_knock(&key, source, stamp, nonce),
                        addr,
                    );
                }
                round = round.wrapping_add(1);
                let waited = if start.elapsed()
                    < std::time::Duration::from_millis(rhydesk_quic::FIRST_PHASE_MS)
                {
                    rhydesk_quic::OPEN_INTERVAL_MS
                } else {
                    rhydesk_quic::SLOW_PHASE_MS
                };
                std::thread::sleep(std::time::Duration::from_millis(waited));
            }
            // Give the handle back for the next opening.
            *lock_state(&hub.open_socket, "opening socket") = Some(socket);
        });
    }

    /// The name the inbound list knows for `device`, whatever its state: a
    /// refused attempt shows the owner's own word for the device, and a name
    /// means rhYdesk knows it (issue #40 step 4).
    pub fn known_name(&self, device: &DeviceId) -> Option<String> {
        Access::open_with(&self.data_dir, self.clock.clone())
            .ok()
            .and_then(|access| {
                access
                    .get(device)
                    .map(|grant| grant.subject_name().to_string())
            })
    }

    /// The hub's clock reading, so a ticket's expiry is checked on the same
    /// clock as every grant check (tests inject it).
    pub fn now(&self) -> u64 {
        self.clock.now_unix_secs()
    }

    /// Accept a pairing ticket a phone handed the presenting device (issue
    /// #39): verify the signature, check the phone still holds a live standing
    /// grant that came from a QR (no chains), reject a wrong host, an expired
    /// ticket, a replay and a scope with nothing in common with the phone's,
    /// then issue a standing grant for the ticket's client (or the presenting
    /// device) carrying the intersection of the ticket's scope and the phone's
    /// current scope - never more than the phone holds - and record the ticket
    /// ID so it opens the door exactly once.
    pub fn accept_ticket(
        &self,
        raw: &[u8],
        presenting: &DeviceId,
        name: &str,
    ) -> Result<Grant, TicketError> {
        // One ticket at a time: two devices with the same ticket would both
        // pass the replay check before either is written down.
        let _one = TICKETS.lock().unwrap_or_else(|error| error.into_inner());
        let ticket = Ticket::parse(raw)?;
        if ticket.host_device_id() != *self.identity.device_id() {
            return Err(TicketError::WrongHost);
        }
        // Five minutes for clocks that disagree; more is a ticket from the
        // future, which would outlive its day.
        if self.now() >= ticket.expires_secs()
            || ticket.issued_secs() > self.now().saturating_add(300)
        {
            return Err(TicketError::Expired);
        }
        let mut log = ReplayLog::open(&self.data_dir)?;
        if log.contains(ticket.ticket_id()) {
            return Err(TicketError::Replay);
        }
        let phone_device = DeviceId::from_public_key(ticket.phone_public_key());
        let access = Access::open_with(&self.data_dir, self.clock.clone())?;
        if ticket.client().is_some_and(|client| client != *presenting) {
            return Err(TicketError::WrongClient);
        }
        // The phone's own live standing grant comes first: a revoked phone has
        // nothing to pass on, even when the presenting device is not revoked.
        let phone_grant = access
            .get(&phone_device)
            .filter(|grant| {
                !grant.is_revoked()
                    && grant.is_standing()
                    && grant.via().is_none()
                    && grant.expiry().is_none_or(|expiry| self.now() < expiry)
            })
            .cloned();
        let Some(phone_grant) = phone_grant else {
            return Err(TicketError::NoStandingGrant);
        };
        // A revoked presenting device does not come back with any ticket, even
        // from a phone that still holds its grant.
        if access.get(presenting).is_some_and(Grant::is_revoked) {
            return Err(TicketError::ClientRevoked);
        }
        // A revoked phone or a new QR raises the epoch: tickets the phone
        // issued before that moment are stale, even though the grant list no
        // longer remembers them individually.
        let epoch = TicketEpoch::open(&self.data_dir)?;
        if ticket.issued_secs() < epoch.cutoff(&phone_device) {
            return Err(TicketError::Stale);
        }
        // The client gets the intersection of the ticket's scope and the
        // phone's current scope, never more than the phone holds; an empty
        // intersection is still ScopeTooWide (issue #39).
        let scope = ticket.scope().intersect(phone_grant.scope());
        if scope.is_empty() {
            return Err(TicketError::ScopeTooWide);
        }
        let grant = GrantStore::open(&self.data_dir)
            .map_err(|error| TicketError::GrantStore(error.to_string()))?
            .issue_standing(
                *self.identity.device_id(),
                *presenting,
                &clean_name(name, presenting),
                scope,
                None,
                Some(phone_device),
            )
            .map_err(|error| TicketError::GrantStore(error.to_string()))?;
        log.record(*ticket.ticket_id())?;
        // The session's first pump pass re-reads the grant through the watch
        // cache, which the accept loop only refreshes around connections;
        // reload it here so the grant this call just issued is visible at
        // once (issue #39 step 6).
        self.refresh_watch();
        Ok(grant)
    }

    /// Treat a visitor from this computer like one from elsewhere: for tests,
    /// also those of the other crates, whose strangers all live here.
    #[doc(hidden)]
    pub fn with_warnings_about_itself(mut self) -> Self {
        self.warn_about_itself = true;
        self
    }

    /// Whether the device is a phone paired directly by QR (qr3c): its own
    /// grant is live - not revoked, not expired - standing, and carries no
    /// `via`, so a client a phone passed its access on is not one.
    pub fn is_qr_paired_phone(&self, device: &DeviceId) -> bool {
        Access::open_with(&self.data_dir, self.clock.clone())
            .ok()
            .and_then(|access| access.get(device).cloned())
            .is_some_and(|grant| {
                !grant.is_revoked()
                    && grant.is_standing()
                    && grant.via().is_none()
                    && grant.expiry().is_none_or(|expiry| self.now() < expiry)
            })
    }

    /// Issue a single-use mesh key for a client so it can join the owner's mesh
    /// and reach the host from any network (issue #39). Returns the mesh block
    /// the ticket carries: the login server, the single-use auth key, and the
    /// host's tailnet address. `None` when the host has no mesh or the owner
    /// pointer is missing.
    ///
    /// qr3c: only a device whose own grant is live, standing and has no `via`
    /// (a phone paired directly by QR) gets a key. Everybody else is refused
    /// with "not allowed" and no key is created, and a phone draws at most
    /// [`MESH_KEYS_PER_HOUR`] keys in an hour. The headscale command runs on a
    /// caller-chosen thread so it never stops the session's frames (qr3b).
    ///
    /// `phone` is the device whose grant is checked; `client` is the device the
    /// key is drawn for and will join with it. The mesh user the key creates is
    /// recorded against `client` (issue #39 step 3), so revoking that client
    /// expires its node and nothing else.
    pub fn issue_client_mesh_key(
        &self,
        phone: &DeviceId,
        client: &DeviceId,
        _name: &str,
    ) -> Result<Option<MeshTicket>, DaemonError> {
        if !self.is_qr_paired_phone(phone) {
            return Err(DaemonError::Protocol("not allowed".into()));
        }
        // At most ten keys in an hour per phone, counted on the hub's clock
        // so an injected-clock test decides time without sleeping.
        {
            let now = self.now();
            let mut keys = self
                .mesh_keys
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let times = keys.entry(*phone).or_default();
            times.retain(|issued| now < issued.saturating_add(MESH_KEY_WINDOW_SECS));
            if times.len() >= MESH_KEYS_PER_HOUR {
                return Err(DaemonError::Protocol("not allowed".into()));
            }
            times.push(now);
        }
        // The host must have mesh membership.
        let member = mesh::load(&self.data_dir).ok_or(DaemonError::Protocol(
            "host has no mesh membership".to_string(),
        ))?;
        // Get the owner pointer (binary + config).
        let owner = rhydesk_mesh::mesh_owner_for_invite(&self.data_dir)
            .map_err(|e| DaemonError::Protocol(e.to_string()))?
            .ok_or(DaemonError::Protocol("no mesh owner pointer".to_string()))?;
        let (binary, config) = owner;
        // Create a tagged user + single-use key for the client.
        let pin = self
            .mesh_pin
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let invite = rhydesk_mesh::invite_phone(&binary, &config, &pin)
            .map_err(|e| DaemonError::Protocol(e.to_string()))?;
        // Record which mesh user this client's key created, so a revoke knows
        // which node to expire and never another one (issue #39 step 3).
        crate::mesh_clients::MeshClients::open(&self.data_dir).record(client, invite.username());
        // Parse the host's mesh address as IPv4.
        let host_addr: std::net::Ipv4Addr =
            member
                .address
                .parse()
                .map_err(|e: std::net::AddrParseError| {
                    DaemonError::Protocol(format!("host mesh address invalid: {e}"))
                })?;
        // The key is never printed or logged.
        Ok(Some(MeshTicket {
            login_server: invite.login_server().to_string(),
            auth_key: invite.auth_key().to_string(),
            host_addr,
        }))
    }

    /// Expire the mesh nodes of the revoked devices (issue #39 step 3): each
    /// device's own mesh user's node, never another one. When the mesh cannot be
    /// reached, the removal is noted and caught up by the tick.
    fn expire_mesh_nodes_for(&self, devices: &[DeviceId]) {
        let owner = match rhydesk_mesh::mesh_owner_for_invite(&self.data_dir) {
            Ok(Some(owner)) => owner,
            _ => return,
        };
        let (binary, config) = owner;
        let pin = self
            .mesh_pin
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let mut clients = crate::mesh_clients::MeshClients::open(&self.data_dir);
        let usernames: Vec<String> = devices
            .iter()
            .filter_map(|device| clients.username(device).map(str::to_string))
            .collect();
        if usernames.is_empty() {
            return;
        }
        let nodes = match rhydesk_mesh::phone_nodes(&binary, &config, &pin) {
            Ok(nodes) => nodes,
            Err(_) => {
                // The mesh is unreachable: note the removals and let the tick
                // catch them up instead of losing them.
                for username in &usernames {
                    clients.note_pending(username);
                }
                return;
            }
        };
        for username in &usernames {
            let owned: Vec<u64> = nodes
                .iter()
                .filter(|node| &node.username == username)
                .map(|node| node.node_id)
                .collect();
            let mut removed = true;
            for node_id in owned {
                if rhydesk_mesh::revoke_phone_node(&binary, &config, node_id, &pin).is_err() {
                    removed = false;
                }
            }
            if removed {
                // Forget the mapping so a later revoke of the same client does
                // not expire a node that no longer exists.
                if let Some(device) = devices
                    .iter()
                    .find(|device| clients.username(device) == Some(username.as_str()))
                {
                    clients.forget(device);
                }
            } else {
                clients.note_pending(username);
            }
        }
    }

    /// Catch up the mesh node removals noted while the mesh was unreachable
    /// (issue #39 step 3), called on every tick: expire each owed user's node and
    /// clear it once it is gone. A mesh that is still down leaves them noted.
    fn flush_pending_mesh_removals(&self) {
        let mut clients = crate::mesh_clients::MeshClients::open(&self.data_dir);
        if clients.pending().is_empty() {
            return;
        }
        let owner = match rhydesk_mesh::mesh_owner_for_invite(&self.data_dir) {
            Ok(Some(owner)) => owner,
            _ => return,
        };
        let (binary, config) = owner;
        let pin = self
            .mesh_pin
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let nodes = match rhydesk_mesh::phone_nodes(&binary, &config, &pin) {
            Ok(nodes) => nodes,
            Err(_) => return,
        };
        for username in clients.pending().to_vec() {
            let owned: Vec<u64> = nodes
                .iter()
                .filter(|node| node.username == username)
                .map(|node| node.node_id)
                .collect();
            let mut removed = true;
            for node_id in owned {
                if rhydesk_mesh::revoke_phone_node(&binary, &config, node_id, &pin).is_err() {
                    removed = false;
                }
            }
            if removed {
                clients.resolve_pending(&username);
            }
        }
    }

    /// Revoke one client now and close its session (issue #39 step 5). The
    /// tick also catches the change through `access.json`, so the session ends
    /// within a second either way.
    pub fn revoke_client(&self, device: DeviceId) -> Result<(), DaemonError> {
        let (closed, _) = GrantStore::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?
            .revoke(&device)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        for device in &closed {
            self.revoke_now(*device);
        }
        // Issue #39 step 3: the revoked client loses its mesh node - only the
        // node its own key created - and a mesh that is down is noted for later.
        self.expire_mesh_nodes_for(&closed);
        Ok(())
    }

    /// Revoke a phone and everything it passed on, and raise its ticket epoch
    /// so its unused tickets are stale (issue #39 step 5). Existing grants of
    /// other phones stay.
    pub fn revoke_phone(&self, phone: DeviceId) -> Result<(), DaemonError> {
        let _one = TICKETS.lock().unwrap_or_else(|error| error.into_inner());
        let (closed, _) = GrantStore::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?
            .revoke_phone(&phone)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        for device in &closed {
            self.revoke_now(*device);
        }
        // Issue #39 step 3: revoking a phone removes the mesh nodes of everything
        // it passed on - each one's own node, never another - and a mesh that is
        // down is noted for later.
        self.expire_mesh_nodes_for(&closed);
        TicketEpoch::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?
            .set(&phone, self.now())
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        Ok(())
    }

    /// Revoke every grant now and close the active session (issue #39 step 5).
    /// Every phone's ticket epoch rises too, so the tickets it issued before
    /// now stay void when a phone is paired again.
    pub fn revoke_all(&self) -> Result<(), DaemonError> {
        let _one = TICKETS.lock().unwrap_or_else(|error| error.into_inner());
        let store = GrantStore::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        // A phone is a standing grant that came from a QR (no via). Its epoch
        // rises with the rest, so its old tickets do not come back.
        let phones: Vec<DeviceId> = store
            .grants()
            .iter()
            .filter(|grant| grant.is_standing() && grant.via().is_none())
            .map(|grant| grant.subject())
            .collect();
        let (closed, _) = store
            .revoke_all()
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        for device in closed {
            self.revoke_now(device);
        }
        let mut epoch = TicketEpoch::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        let now = self.now();
        for phone in phones {
            epoch
                .set(&phone, now)
                .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        }
        Ok(())
    }

    /// Issue a new QR for `phone`: raise its ticket epoch so tickets it issued
    /// before now are stale. Existing grants stay (issue #39 step 5: "new QR
    /// code ends open invitations and unused tickets, not existing grants").
    pub fn new_qr(&self, phone: DeviceId) -> Result<(), DaemonError> {
        TicketEpoch::open(&self.data_dir)
            .map_err(|error| DaemonError::Protocol(error.to_string()))?
            .set(&phone, self.now())
            .map_err(|error| DaemonError::Protocol(error.to_string()))?;
        Ok(())
    }

    /// Every grant's unattended window, read fresh from disk.
    fn unattended_windows(&self) -> UnattendedWindows {
        Access::open_with(&self.data_dir, self.clock.clone())
            .map(|access| {
                access
                    .list()
                    .iter()
                    .map(|grant| (grant.subject(), grant.unattended_until()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Withdraw every unattended window that appeared or grew since the live
    /// session started: it may have been typed by the remote controller.
    fn withdraw_unattended_added_during_session(&self) {
        let snapshot = lock_state(&self.unattended_snapshot, "unattended snapshot").clone();
        let Some(snapshot) = snapshot else {
            return;
        };
        for (device, until) in self.unattended_windows() {
            let Some(until) = until else {
                continue;
            };
            let before = snapshot
                .iter()
                .find(|(known, _)| *known == device)
                .and_then(|(_, before)| *before);
            if before.is_some_and(|before| until <= before) {
                continue;
            }
            println!(
                "unattended access for {device} was approved during a remote session; withdrawn"
            );
            let withdrawn = GrantStore::open(&self.data_dir)
                .and_then(|store| store.set_unattended(&device, None, self.clock.now_unix_secs()));
            if let Err(error) = withdrawn {
                println!("could not withdraw unattended access for {device}: {error}");
            }
        }
    }

    /// Become the one active controller; fails when a session is active.
    /// `stream` is a duplicate of the session's TCP stream, kept so the hub
    /// can cut it directly (task rd22). `done` is the flag the session thread
    /// sets when its pump ends: a reconnect from the same device while the
    /// old session is dead replaces it - one connection at a time with no gap
    /// (issue #40 step 1) - and any other device is refused. `warnings` is the
    /// channel the pump drains to send the host's red warnings to the
    /// controller (issue #40 step 4).
    pub fn register(
        &self,
        device: DeviceId,
        name: String,
        stop: mpsc::Sender<()>,
        stream: Link,
        done: Arc<AtomicBool>,
        warnings: mpsc::Sender<Warning>,
    ) -> Result<(), DaemonError> {
        let mut active = lock_state(&self.active, "active session");
        if let Some(current) = active.as_ref() {
            if current.device != device || !current.done.load(Ordering::Acquire) {
                return Err(DaemonError::Argument(
                    "Somebody is already connected".into(),
                ));
            }
            // The same device's line broke: cut its dead session and take the
            // new one in the same critical section, so no gap and no warning.
            signal_close(current);
        }
        *active = Some(ActiveSession {
            device,
            name,
            stop,
            stream,
            done,
            warnings,
        });
        *lock_state(&self.unattended_snapshot, "unattended snapshot") =
            Some(self.unattended_windows());
        Ok(())
    }

    /// Drop the active slot once `device`'s session ends. Only its own dead
    /// session is dropped: a reconnect that already replaced it (its `done` is
    /// false) stays, so the old thread never clears the new session
    /// (issue #40 step 1).
    pub fn unregister(&self, device: &DeviceId) {
        let mut active = lock_state(&self.active, "active session");
        if active
            .as_ref()
            .is_some_and(|active| active.device == *device && active.done.load(Ordering::Acquire))
        {
            *active = None;
            drop(active);
            // A write that landed after the last tick is caught here.
            self.withdraw_unattended_added_during_session();
            *lock_state(&self.unattended_snapshot, "unattended snapshot") = None;
        }
    }

    /// End whatever session is active so a replacement can take the slot (task
    /// qr4c step 2): the owner chose "Let it in" for one of the owner's devices
    /// asking to connect too. The running session is signalled to close and the
    /// slot is cleared; that session's thread finds the slot already gone at
    /// unregister and leaves the newcomer's session alone.
    pub fn end_active_for_replacement(&self) {
        let mut active = lock_state(&self.active, "active session");
        if let Some(current) = active.as_ref() {
            signal_close(current);
        }
        *active = None;
    }

    /// Record one refused connection attempt and decide whether to raise a
    /// warning now (issue #40 step 2): at most one per address per minute,
    /// the rest folded into "and N more".
    pub fn record_attempt(&self, attempt: &Attempt) -> Gate {
        self.attempts.record(attempt, self.now())
    }

    /// Task rz2b step 3: whether a connection from `peer` proceeds to the
    /// handshake. A connection that proved a paired key (`paired`) is never
    /// counted and always proceeds - the owner's own devices reconnecting,
    /// several devices behind one router, and online checks all share an
    /// address. A stranger counts against the per-address limit; loopback and
    /// the mesh sentinel (127.0.0.1:0) never count.
    pub fn connection_allowed(&self, peer: SocketAddr, paired: bool) -> bool {
        if paired || peer.ip().is_loopback() {
            return true;
        }
        lock_state(&self.limiter, "connection limiter").allow(peer, self.now())
    }

    /// Whether `peer` is blocked by the owner for twenty-four hours (issue
    /// #40 step 4): the IP is the key, the port never is.
    pub fn is_blocked(&self, peer: SocketAddr) -> bool {
        self.blocks.is_blocked(&peer.ip().to_string(), self.now())
    }

    /// Block `address` for twenty-four hours (the warning's "Block this
    /// address", issue #40 step 4). "ip" or "ip:port": the IP is what is
    /// blocked, the port never is. A malformed address changes nothing.
    pub fn block_ip(&self, address: &str) {
        let ip = address
            .parse::<IpAddr>()
            .ok()
            .or_else(|| address.parse::<SocketAddr>().ok().map(|addr| addr.ip()));
        if let Some(ip) = ip {
            self.blocks.block(&ip.to_string(), self.now());
        }
    }

    /// Whether `device` is blocked by the owner for twenty-four hours (qr4b
    /// step 1): a mesh visitor's block names the device, checked after the
    /// handshake proved the key.
    pub fn is_device_blocked(&self, device: &DeviceId) -> bool {
        self.blocks
            .is_device_blocked(&device.to_string(), self.now())
    }

    /// Block the device ID `device` for twenty-four hours (the warning's "Block
    /// this device" for a mesh visitor, qr4b step 1). A malformed ID changes
    /// nothing, like every other malformed input.
    pub fn block_device(&self, device: &str) -> Result<(), DaemonError> {
        let parsed = device
            .parse::<DeviceId>()
            .map_err(|error| DaemonError::Argument(error.to_string()))?;
        self.blocks.block_device(&parsed.to_string(), self.now());
        Ok(())
    }

    /// Revoke the device the warning named, from the hex ID it carries (issue
    /// #40 step 4, the warning's "Revoke this device"). A malformed ID changes
    /// nothing, like every other malformed input.
    pub fn revoke_device_hex(&self, device: &str) -> Result<(), DaemonError> {
        let bytes = crate::protocol::hex_decode(device)
            .filter(|bytes| bytes.len() == 32)
            .ok_or_else(|| DaemonError::Argument("malformed device ID".into()))?;
        let mut array = [0u8; 32];
        array.copy_from_slice(&bytes);
        self.revoke_client(DeviceId::from_public_key(&array))
    }

    /// The kept attempt list, oldest first (issue #40 step 2).
    pub fn attempts(&self) -> Vec<Attempt> {
        self.attempts.entries()
    }

    /// The live session's warning channel, when somebody is connected: the
    /// pump drains it and sends each warning to the controller as a
    /// [`KIND_WARNING`] message (issue #40 step 4).
    pub fn warning_sender(&self) -> Option<mpsc::Sender<Warning>> {
        lock_state(&self.active, "active session")
            .as_ref()
            .map(|active| active.warnings.clone())
    }

    /// Raise the red warning for one refused attempt (issue #40 step 4): the
    /// words from the attempt, the place from the offline database, then the
    /// warning to the connected controller and to the host's screen. The gate
    /// decides when: a folded attempt is counted in the next warning, not shown.
    pub fn raise_warning(&self, attempt: &Attempt, gate: Gate, ui: &dyn HostUi) {
        if !gate.warn {
            return;
        }
        // Task rz2b step 2: a stranger - one that proved no paired key - causes
        // nothing on the owner's screen. The red warning stays for the cases
        // that mean something: a revoked device, a paired key used from two
        // places, a wrong phrase during pairing. A stranger on the local network
        // is shown calmly; one from the internet is not shown at all.
        if attempt.device.is_none() && !peer_is_on_the_lan(&attempt.peer) {
            return;
        }
        let peer = attempt.peer.parse::<SocketAddr>().ok();
        // A program on this very computer is nobody else: it is in the record,
        // but no reason to alarm the owner.
        if !self.warn_about_itself && peer.is_some_and(is_this_computer) {
            return;
        }
        // A tailnet peer arrives as the loopback sentinel (task rk3m): the hub
        // knows it came over the mesh, so its place names the mesh.
        let mesh_name = peer
            .filter(|addr| addr.ip().is_loopback() && addr.port() == 0)
            .and_then(|_| mesh::load(&self.data_dir).map(|member| member.hostname));
        let place = match peer.map(|addr| addr.ip()) {
            Some(ip) => self.place.place(ip, mesh_name.as_deref()),
            None => String::new(),
        };
        let warning = warning_for(attempt, gate.more, &place);
        if let Some(sender) = self.warning_sender() {
            let _ = sender.send(warning.clone());
        }
        ui.show_warning(&warning);
    }

    /// Close the active session when it belongs to `device`.
    fn close_active_if(&self, device: &DeviceId) {
        let active = lock_state(&self.active, "active session");
        if let Some(active) = active.as_ref() {
            if active.device == *device {
                signal_close(active);
            }
        }
    }

    /// Service a direct close request from [`DaemonHub::revoke_now`].
    fn service_close_request(&self) {
        if let Some(device) = lock_state(&self.close_request, "close request").take() {
            self.close_active_if(&device);
        }
    }

    /// Re-check the inbound list every tick: reload it when the file changed
    /// (a revoke or a re-issue), and re-authorize the live session against the
    /// current state and the clock even when the file did not change - a grant
    /// expires by time alone, which a file watch alone would never notice
    /// (task rd21). A failing check closes the session at once.
    /// Reload the grant list into the watch cache, after a write this hub
    /// made: the accept loop refreshes it only around connections, so a grant
    /// written between two connections would stay invisible to a session's
    /// first pump pass until the next one (issue #39 step 6).
    fn refresh_watch(&self) {
        let mut watch = lock_state(&self.watch, "grant watch");
        watch.mtime = file_mtime(&self.data_dir);
        match Access::open_with(&self.data_dir, self.clock.clone()) {
            Ok(access) => watch.access = Some(access),
            Err(error) => println!("watch: cannot read the access list: {error}"),
        }
    }

    fn watch_access(&self) {
        // Issue #39 step 3: catch up the mesh node removals noted while the mesh
        // was unreachable, so an unreachable mesh is done later, not lost.
        self.flush_pending_mesh_removals();
        // Task rz2 step 4: keep the router's mapping in step with the setting
        // and the incoming switch, on every tick.
        self.maintain_router_port();
        let mtime = file_mtime(&self.data_dir);
        {
            let mut watch = lock_state(&self.watch, "grant watch");
            if mtime != watch.mtime {
                watch.mtime = mtime;
                drop(watch);
                self.withdraw_unattended_added_during_session();
                watch = lock_state(&self.watch, "grant watch");
                watch.mtime = file_mtime(&self.data_dir);
                match Access::open_with(&self.data_dir, self.clock.clone()) {
                    Ok(access) => watch.access = Some(access),
                    Err(error) => println!("watch: cannot read the access list: {error}"),
                }
                // Task dp2 repair: a pairing writes the access list, so this is
                // the moment the new pair's knock key exists. Refresh the
                // filter's shared key list so the new pair's knock passes at
                // once, and a revoked device's key stops being accepted.
                if let Some(shared) = lock_state(&self.knock_keys_shared, "knock keys").clone() {
                    *shared.lock().unwrap_or_else(|e| e.into_inner()) = self.knock_keys();
                }
            }
        }

        let device = lock_state(&self.active, "active session")
            .as_ref()
            .map(|active| active.device);
        let Some(device) = device else {
            return;
        };
        if let Err(error) = self.current_grant(&device) {
            println!("access changed for {device}; closing session: {error}");
            self.close_active_if(&device);
        }
    }

    /// Keep the router's mapping in step with the opening setting (task rz2
    /// step 4): when opening is on and incoming connections are on, the daemon
    /// port is mapped (renewed at half the lifetime on the hub's clock); when
    /// incoming is off, the mapping is removed. A router that does not answer
    /// simply leaves the port closed.
    fn maintain_router_port(&self) {
        if !rhydesk_core::router::opening(&self.data_dir) {
            return;
        }
        // The open runs in a background thread and holds this lock while it
        // talks to the router; the accept loop skips a tick rather than wait
        // on it, so a waiting connection is never kept by a router that may
        // not answer.
        let Ok(mut state) = self.router.try_lock() else {
            return;
        };
        if !crate::notify::incoming_setting(&self.data_dir) {
            if let Some(maintainer) = state.as_mut() {
                maintainer.release();
            }
            return;
        }
        if state.is_none() {
            let Some(gw) = rhydesk_core::router::gateway() else {
                return;
            };
            let internal_ip = rhydesk_core::iface::interface_addresses()
                .into_iter()
                .find_map(|addr| match addr {
                    std::net::IpAddr::V4(v4) => Some(v4),
                    std::net::IpAddr::V6(_) => None,
                })
                .unwrap_or(std::net::Ipv4Addr::UNSPECIFIED);
            *state = Some(rhydesk_core::router::Maintainer::new(
                gw,
                internal_ip,
                DEFAULT_PORT,
                rhydesk_core::router::DEFAULT_LIFETIME_SECS,
            ));
        }
        // The open talks to the router over the network and can block for
        // seconds; it runs off the accept loop so a waiting connection is
        // never kept by a router that may not answer. One open at a time.
        if !self.router_ensuring.swap(true, Ordering::Relaxed) {
            let router = Arc::clone(&self.router);
            let ensuring = Arc::clone(&self.router_ensuring);
            let now = self.clock.now_unix_secs();
            thread::spawn(move || {
                let mut state = lock_state(&router, "router state");
                if let Some(maintainer) = state.as_mut() {
                    maintainer.ensure_at(now);
                }
                ensuring.store(false, Ordering::Relaxed);
            });
        }
    }
}

/// Cut an active session: signal the pump and shut the duplicate stream down,
/// so a send or recv blocked in the pump returns at once and the close lands
/// in well under 300 ms even on a slow link (task rd22). The shutdown is best
/// effort; the signal alone still ends the session.
fn signal_close(active: &ActiveSession) {
    let _ = active.stop.send(());
    let _ = active.stream.shutdown();
}

/// Whether a connection from `peer` started on this computer: only an address
/// of its own can be bound here. Port 0 on the loopback is the mesh sentinel,
/// a visitor from elsewhere.
fn is_this_computer(peer: SocketAddr) -> bool {
    peer.port() != 0 && std::net::UdpSocket::bind((peer.ip(), 0)).is_ok()
}

/// Whether `peer` is on the local network (a private range, or loopback), so
/// a stranger from it is shown calmly instead of alarming the owner (task rz2b
/// step 2). Loopback counts because mesh visitors arrive as 127.0.0.1:0: a
/// stranger from there is the owner's own machine or the mesh, never an
/// internet scanner.
fn peer_is_on_the_lan(peer: &str) -> bool {
    // Loopback counts: mesh visitors arrive as 127.0.0.1:0 (task rz2b step
    // 3), so a stranger from there is the owner's own machine or the mesh.
    peer.parse::<SocketAddr>()
        .is_ok_and(|addr| match addr.ip() {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
        })
}

/// The modification time of `access.json`, if it exists.
fn file_mtime(data_dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(data_dir.join(ACCESS_FILE))
        .ok()
        .and_then(|metadata| metadata.modified().ok())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rhydesk_directory::{
        Access, AccessError, Clock, Computers, FixedClock, GrantStore, PeerRecord, Platform,
        ScopeFlag, ScopeFlags, System, SystemClock, TicketId,
    };
    use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
    // The real controller flow (issue #39 step 2): the same code the CLI and
    // the app's bridge run, against the real daemon on loopback.
    use rhydesk_core::client::{establish_with_dial, ClientOptions, Established};
    // The whole-chain test (issue #39 step 6): the phone's wallet builds and
    // imports real bundles; its entry comes from a real invitation.
    use rhydesk_invite::{EndpointHint, FakeClock, InvitationBook, IssueSpec, Mode, Permissions};
    use rhydesk_transport::{connect, Link, Session, SessionConfig, StaticKeys, TransportError};
    use rhydesk_wallet::{import, import_qr_text, Selection, Wallet};

    use crate::attempts::AttemptReason;
    use crate::consent::{ConsentDecision, ConsentRequest};
    // Only the Xvfb end-to-end tests read the age budget, and there is no X
    // server on Windows to drive (the same gate the desktop tests use).
    #[cfg(unix)]
    use crate::desktop::VIDEO_AGE_BUDGET;
    use crate::notify::SessionMode;
    use crate::protocol::{
        hex_encode, ConsentResult, EndpointList, Frame, FrameAssembler, Hello, HelloAck,
        InputEvent, MouseButton, SessionRequest, TicketMessage, Warning, CODEC_VP9,
        HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_FRAME, KIND_INPUT,
        KIND_KEYFRAME, KIND_OBSERVED, KIND_REQUEST, KIND_TICKET, KIND_WARNING, MAX_CHUNK_BODY,
        MAX_ENDPOINTS,
    };
    use crate::source::{
        FrameQueue, FrameSource, InputSink, NoopInputSink, NullFrameSource, RecordingSink,
    };
    use crate::testutil;
    use crate::ui::{FixedHostUi, HostUi, ReplaceDecision};

    use super::*;

    /// A sink that reports applied events through a channel, so tests wait on
    /// a signal instead of sleeping (AGENTS.md: never sleep in tests).
    struct ChannelSink {
        tx: mpsc::Sender<InputEvent>,
    }

    impl InputSink for ChannelSink {
        fn apply(&self, event: &InputEvent) {
            let _ = self.tx.send(event.clone());
        }

        fn release_all(&self) {}
    }

    /// Start a hub on an ephemeral port; returns the hub and its address. The
    /// hub presents `keys` in every handshake, so tests pin them (task rd20).
    fn spawn_hub(
        dir: &Path,
        identity: Identity,
        keys: &StaticKeys,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> (DaemonHub, SocketAddr) {
        spawn_hub_with_clock(dir, identity, keys, Arc::new(SystemClock), ui, source, sink)
    }

    /// Start a hub whose expiry checks read `clock`, so a test decides time
    /// without sleeping (task rd21).
    fn spawn_hub_with_clock(
        dir: &Path,
        identity: Identity,
        keys: &StaticKeys,
        clock: Arc<dyn Clock>,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> (DaemonHub, SocketAddr) {
        let hub = DaemonHub::new_with_clock(
            identity,
            StaticKeys::from_secret_bytes(*keys.secret()),
            dir.to_path_buf(),
            clock,
        )
        // Every visitor in these tests dials from this computer.
        .with_warnings_about_itself();
        let listener = DaemonHub::bind(0).unwrap();
        // The hub listens on 0.0.0.0. Linux lets a client connect to that
        // address, Windows refuses it (os error 10049), so dial loopback.
        let mut addr = listener.local_addr().unwrap();
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        let thread_hub = hub.clone();
        std::thread::spawn(move || {
            let _ = thread_hub.run(listener, ui, source, sink);
        });
        (hub, addr)
    }

    /// Task rz2b step 4: while opening is OFF (the default) nothing talks to the
    /// router at all. The daemon builds no maintainer and spawns no open, so no
    /// PCP, NAT-PMP or UPnP packet leaves the machine.
    #[test]
    fn with_opening_off_the_daemon_talks_to_no_router() {
        let dir = testutil::temp_dir("router-off");
        let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir.clone());
        // No router.json: opening is off by default.
        assert!(!rhydesk_core::router::opening(&dir));
        hub.maintain_router_port();
        assert!(
            hub.router.lock().unwrap().is_none(),
            "opening off: no maintainer is built, so no router packet is sent"
        );
        testutil::cleanup(&dir);
    }

    /// Task rf10 issue #41: with opening ON and the meeting OFF, the daemon maps
    /// its own port on the accept loop's first tick. Resolving the DHT routers is
    /// a DNS lookup that can block for seconds on a host with no resolver; while
    /// the meeting is off `start_all` returns before it uses them, so the lookup
    /// is skipped and the first tick - the one that builds the maintainer for the
    /// daemon's port - is not delayed. Before the fix that lookup ran before the
    /// loop, so the tick never came and the port was never mapped.
    #[test]
    fn with_opening_on_and_the_meeting_off_the_daemon_maps_its_own_port() {
        let dir = testutil::temp_dir("router-on-meeting-off");
        rhydesk_core::router::set_opening(&dir, true).expect("write router.json");
        assert!(rhydesk_core::router::opening(&dir));
        assert!(
            !rhydesk_core::router::meeting(&dir),
            "opening on does not turn the meeting on, so the DHT lookup is skipped"
        );
        let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir.clone());
        hub.maintain_router_port();
        if rhydesk_core::router::gateway().is_some() {
            assert!(
                hub.router.lock().unwrap().is_some(),
                "opening on with a gateway: a maintainer for the daemon's own port is built on the first tick"
            );
        }
        testutil::cleanup(&dir);
    }

    /// Task rz2b step 3: ten reconnects of a paired device within a minute from
    /// one address are never counted, while a flood of strangers from the same
    /// address is limited to six per minute. The paired reconnects do not use up
    /// the flood's budget, and loopback and the mesh sentinel never count.
    #[test]
    fn paired_reconnects_are_not_counted_and_a_flood_from_the_same_address_is_limited() {
        let dir = testutil::temp_dir("limiter-paired");
        let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir.clone());
        // Ten reconnects of a paired device from one address: each gets a new
        // port, all proceed, none is counted against the limit.
        for port in 50_000..50_010 {
            let peer: SocketAddr = format!("10.0.0.5:{port}").parse().unwrap();
            assert!(
                hub.connection_allowed(peer, true),
                "paired reconnect {port} proceeds"
            );
        }
        // A flood of strangers from the same address: six proceed, the rest are
        // dropped. The paired reconnects above did not use up this budget.
        let flood: SocketAddr = "10.0.0.5:50000".parse().unwrap();
        let mut allowed = 0;
        for _ in 0..10 {
            if hub.connection_allowed(flood, false) {
                allowed += 1;
            }
        }
        assert_eq!(
            allowed, 6,
            "the flood is limited to six per minute per address"
        );
        // Loopback and the mesh sentinel are never counted, so they always
        // proceed.
        assert!(hub.connection_allowed("127.0.0.1:40000".parse().unwrap(), false));
        assert!(hub.connection_allowed("127.0.0.1:0".parse().unwrap(), false));
        testutil::cleanup(&dir);
    }

    /// A UI that revokes the grant while the consent prompt is open, then
    /// answers as instructed (task rd21: a revoke during the prompt denies).
    struct RevokingUi {
        dir: PathBuf,
        device: DeviceId,
        decision: ConsentDecision,
    }

    impl HostUi for RevokingUi {
        fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
            GrantStore::open(&self.dir)
                .unwrap()
                .revoke(&self.device)
                .unwrap();
            self.decision.clone()
        }

        fn show_strip(&self, _name: &str, _scope: &[String]) {}

        fn hide_strip(&self) {}
    }

    /// Connect a controller: hello, ack, handshake pinning the hub's static
    /// key, request, and the consent result the host decided (task rd20).
    fn establish(
        addr: &SocketAddr,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
    ) -> Result<(Session<Link>, ConsentResult), String> {
        let stream = Link::tcp(TcpStream::connect(addr).map_err(|error| error.to_string())?);
        establish_on(stream, controller, host_key, host_static, scope)
    }

    /// Connect over the QUIC way (task dp1 step 5): the hub listens on UDP at
    /// the TCP port, so the same address dials over QUIC and the session runs
    /// the same hello, ack and handshake, with the exporter value in the
    /// prologue (design §2).
    fn establish_quic(
        addr: &SocketAddr,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
        controller_keys: &StaticKeys,
    ) -> Result<(Session<Link>, ConsentResult), String> {
        // The real flow (design §5): the controller knocks the host first on the
        // socket it will dial on, so the host's knock filter marks the source and
        // the QUIC Initial passes it. The host's knock key comes from the
        // controller's pinned static key in its computer list.
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|error| error.to_string())?;
        let source = socket.local_addr().map_err(|error| error.to_string())?;
        let key = rhydesk_quic::KnockKey::from_statics(controller_keys.secret(), host_static);
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&0u32.to_be_bytes());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // The opener keeps knocking during the opening phase (design §5): a few
        // sends spaced out, so the knock lands once the host's filter is up even
        // if the listener thread has not bound its UDP socket yet. The clone
        // shares the same source port, so the marked source covers the dial.
        let knock_socket = socket.try_clone().map_err(|error| error.to_string())?;
        let knock = rhydesk_quic::knock::build_knock(&key, source, stamp, nonce);
        let knock_addr = *addr;
        std::thread::spawn(move || {
            for _ in 0..50 {
                if knock_socket.send_to(&knock, knock_addr).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let stream = Link::quic(
            rhydesk_quic::dial_on_socket(*addr, socket).map_err(|error| error.to_string())?,
        );
        establish_on(stream, controller, host_key, host_static, scope)
    }

    /// The handshake over an already-connected stream (task rk3m): the same
    /// hello, ack, transport connect, request and consent the LAN path runs,
    /// so a session established over the mesh tailnet is byte-for-byte the
    /// same flow.
    fn establish_on(
        mut stream: Link,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
    ) -> Result<(Session<Link>, ConsentResult), String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| error.to_string())?;

        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello)?;
        let ack = readack(&mut stream)?;
        if !ack.is_ok() {
            return Err(ack.reason.unwrap_or_else(|| "refused".to_string()));
        }

        let mut session = connect(
            controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(host_static)
                // The QUIC exporter value joins the prologue on a QUIC link
                // (design §2); nothing extra on TCP.
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .map_err(|error| error.to_string())?;
        let request = SessionRequest::new(
            &scope
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        );
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).map_err(|e| e.to_string())?);
        session.send(&message).map_err(|error| error.to_string())?;

        let consent = recv_consent(&mut session)?;
        Ok((session, consent))
    }

    fn writehello(stream: &mut Link, hello: &Hello) -> Result<(), String> {
        crate::protocol::write_bounded(
            stream,
            &serde_json::to_vec(hello).map_err(|e| e.to_string())?,
            HELLO_MAX_BYTES,
        )
        .map_err(|error| error.to_string())
    }

    fn readack(stream: &mut Link) -> Result<HelloAck, String> {
        let bytes = crate::protocol::read_bounded(stream, HELLO_MAX_BYTES)
            .map_err(|error| error.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    fn recv_consent(session: &mut Session<Link>) -> Result<ConsentResult, String> {
        let mut buffer = Vec::new();
        loop {
            session
                .recv(&mut buffer)
                .map_err(|error| error.to_string())?;
            match buffer.first().copied() {
                // The host may offer endpoint hints and its observed address
                // right after the handshake (design 04); they are not the
                // consent result.
                Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => continue,
                Some(KIND_CONSENT) => break,
                _ => return Err("expected a consent result".to_string()),
            }
        }
        serde_json::from_slice(&buffer[1..]).map_err(|e| e.to_string())
    }

    fn send_input(session: &mut Session<Link>, event: &InputEvent) {
        let mut message = vec![KIND_INPUT];
        message.extend_from_slice(&serde_json::to_vec(event).unwrap());
        session.send(&message).unwrap();
    }

    fn view_and_control() -> ScopeFlags {
        ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
    }

    /// Task rk11 step 12: the exact bytes a 0.1.0-17 viewer sends and accepts.
    /// Its hello carries only `v` and `public_key`; its request is
    /// `{"scope":["view","control"]}`; its consent parser is
    /// `deny_unknown_fields` over `{granted, reason}`. The host's `system`
    /// answer (issue #5) is an unknown field there and breaks the whole parse -
    /// "malformed consent result" - losing the session before a single frame.
    /// The host answers only a controller that announced it reads the answer, so
    /// the old viewer's approval carries no `system` and parses whole; a viewer
    /// that announces its system gets the host's answer.
    #[test]
    fn an_old_viewer_gets_the_consent_its_parser_reads() {
        let dir = testutil::temp_dir("old-viewer-consent");
        let host_keys = StaticKeys::generate();
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
                None,
            )
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            Arc::clone(&ui) as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            Arc::new(NoopInputSink),
        );

        // The old viewer's hello: only v and public_key, the exact bytes.
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = serde_json::json!({
            "v": HELLO_VERSION,
            "public_key": hex_encode(controller.public_key().as_bytes()),
        });
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack = readack(&mut stream).unwrap();
        assert!(ack.is_ok());
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            stream,
        )
        .unwrap();

        // The old viewer's request: scope only, the exact bytes.
        let request = serde_json::json!({"scope": ["view", "control"]});
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session.send(&message).unwrap();

        // The approval bytes, read raw: the old viewer's parser is a struct
        // with deny_unknown_fields over granted and reason.
        let mut buffer = Vec::new();
        loop {
            session.recv(&mut buffer).unwrap();
            match buffer.first().copied() {
                Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => continue,
                Some(KIND_CONSENT) => break,
                _ => panic!("expected a consent result"),
            }
        }
        let consent_bytes = buffer[1..].to_vec();
        let value: serde_json::Value = serde_json::from_slice(&consent_bytes).unwrap();
        assert!(
            value.get("system").is_none(),
            "the old viewer cannot read a system answer: {value}"
        );

        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OldConsentResult {
            granted: Vec<String>,
            reason: Option<String>,
        }
        let old: OldConsentResult =
            serde_json::from_slice(&consent_bytes).expect("the old viewer reads the approval");
        assert_eq!(old.granted, vec!["view".to_string(), "control".to_string()]);
        assert!(old.reason.is_none());
        let _ = session.close();

        // The one-controller slot frees when the first session's thread ends.
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.active_device().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        // A viewer that announces its system (issue #5) gets the host's answer.
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack = readack(&mut stream).unwrap();
        assert!(ack.is_ok());
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            stream,
        )
        .unwrap();
        let mut request = SessionRequest::new(&["view".to_string(), "control".to_string()]);
        request.system = Some(System::local());
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session.send(&message).unwrap();
        let consent = recv_consent(&mut session).unwrap();
        assert!(
            consent.system.is_some(),
            "an announcing viewer gets the host's system answer"
        );
        let _ = session.close();
        hub.stop();
    }

    // ---- qr3c: only a phone paired directly by QR gets a mesh key ----
    //
    // The rule: the session's controller gets a key only when its own grant
    // is live, standing and has no `via`; everybody else is refused with
    // "not allowed" and no key is created. A phone draws at most ten keys in
    // an hour, and the headscale command never stops the session's frames.

    /// The mesh setup a phone invite needs inside the daemon's directory
    /// (qr3c): a membership record, an owner pointer, the owner's settings
    /// and config, and a fake headscale CLI that sleeps `delay_secs` before
    /// answering. Returns the binary and the file the CLI records its
    /// arguments in; the hub pins the binary through `with_mesh_pin`.
    #[cfg(unix)]
    fn mesh_invite_setup(dir: &Path, delay_secs: u64) -> (PathBuf, PathBuf) {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let owner = dir.join("owner");
        std::fs::create_dir_all(&owner).unwrap();
        std::fs::write(
            owner.join("config.yaml"),
            "server_url: \"https://owner.example:443\"\n",
        )
        .unwrap();
        std::fs::write(
            owner.join("mesh.json"),
            serde_json::to_vec(&serde_json::json!({
                "enabled": true,
                "server_url": "https://owner.example:443",
                "listen_addr": "0.0.0.0:8080",
                "headscale_version": rhydesk_mesh::HEADSCALE_VERSION,
            }))
            .unwrap(),
        )
        .unwrap();

        let record = dir.join("headscale-args.txt");
        let users = dir.join("mesh-users.txt");
        let nodes = dir.join("mesh-nodes.txt");
        let binary = dir.join("fake-headscale");
        // The fake CLI answers what a revoke needs too (issue #39 step 3): each
        // `users create` records the user it was given, `users list` reports them
        // in order, `nodes list -u <user>` reports that user's node (assigned 101,
        // 102, ... in listing order), and `nodes expire` succeeds. So a revoke
        // expires exactly the node its own key made, in a predictable order.
        let contents = format!(
            "#!/bin/sh\nsleep {}\nprintf '%s\\n' \"$@\" >> {}\nUSERS={}\nNODES={}\ncase \"$*\" in\n  *\"users create\"*) u=$(printf '%s' \"$*\" | awk '{{print $NF}}'); echo \"$u\" >> \"$USERS\"; printf '{{\"id\": %s, \"name\": \"%s\"}}\\n' \"$(wc -l < \"$USERS\" | tr -d ' ')\" \"$u\" ;;\n  *preauthkeys*) printf '{{\"id\": 3, \"key\": \"nodekey-xyz\", \"reusable\": false}}\\n' ;;\n  *\"users list\"*) printf '['; first=1; if [ -f \"$USERS\" ]; then while read u; do [ \"$first\" -eq 0 ] && printf ','; printf '{{\"id\": 1, \"name\": \"%s\"}}' \"$u\"; first=0; done < \"$USERS\"; fi; printf ']\\n' ;;\n  *\"nodes list\"*) u=$(printf '%s' \"$*\" | sed -e 's/.*-u //' -e 's/ .*//'); id=$(awk -v u=\"$u\" '$1==u{{print $2}}' \"$NODES\" 2>/dev/null); if [ -z \"$id\" ]; then n=$(wc -l < \"$NODES\" 2>/dev/null | tr -d ' '); n=${{n:-0}}; n=$((n+1)); id=$((100+n)); echo \"$u $id\" >> \"$NODES\"; fi; printf '[{{\"id\": %s, \"name\": \"%s-node\", \"addresses\": [\"100.64.0.1\"]}}]\\n' \"$id\" \"$u\" ;;\n  *\"nodes expire\"*) printf '{{\"ok\": true}}\\n' ;;\nesac\n",
            delay_secs,
            record.display(),
            users.display(),
            nodes.display()
        );
        // Written through a short-lived subprocess, the pattern invite.rs
        // uses: the test process never holds a write fd on the binary, so a
        // parallel test's fork leaves no inherited writer behind.
        let staging = dir.join("fake-headscale.staging");
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&binary)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(contents.as_bytes())
            .unwrap();
        assert!(
            child.wait().unwrap().success(),
            "writing the fake CLI failed"
        );

        crate::mesh::save(
            dir,
            &crate::mesh::MeshMember {
                version: crate::mesh::MESH_MEMBER_VERSION,
                login_server: "https://owner.example".to_string(),
                address: "100.64.0.5".to_string(),
                hostname: "host".to_string(),
            },
        )
        .unwrap();
        rhydesk_mesh::MeshOwnerPointer::save(
            dir,
            &rhydesk_mesh::MeshOwnerPointer {
                binary: binary.clone(),
                data_dir: owner,
            },
        )
        .unwrap();
        (binary, record)
    }

    #[cfg(unix)]
    #[test]
    fn a_phone_paired_by_qr_gets_a_mesh_key_even_view_only() {
        // qr3c: the phone's own grant is live, standing and has no `via`, so
        // it gets a key - the view-only scope changes nothing about the rule.
        let dir = testutil::temp_dir("mesh-key-phone");
        let host = Identity::generate();
        let phone = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::from_flags([ScopeFlag::View]),
                None,
                None,
            )
            .unwrap();
        let (binary, _record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        let ticket = hub
            .issue_client_mesh_key(phone.device_id(), phone.device_id(), "Phone")
            .expect("a paired phone gets a key")
            .expect("the host has a mesh");
        assert_eq!(ticket.auth_key, "nodekey-xyz");
        assert_eq!(ticket.host_addr.to_string(), "100.64.0.5");
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_client_a_phone_passed_on_gets_no_mesh_key() {
        // qr3c: the client's grant carries a `via` - a phone passed its
        // access on - so it is not a phone and gets no key; the headscale
        // CLI never runs.
        let dir = testutil::temp_dir("mesh-key-via");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *client.device_id(),
                "Client",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        let (binary, record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        let error = hub
            .issue_client_mesh_key(client.device_id(), client.device_id(), "Client")
            .expect_err("a client with a via is not a phone");
        assert!(
            error.to_string().contains("not allowed"),
            "the refusal must say not allowed, got {error}"
        );
        assert!(!record.exists(), "the headscale CLI must never run");
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_revoked_client_loses_only_the_node_its_own_key_made() {
        // Issue #39 step 3: revoking a client expires the mesh node its own key
        // created - never another client's - and the grant is revoked. Each client
        // drew its own key, so each has its own mesh user and node.
        let dir = testutil::temp_dir("mesh-revoke-client");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client_one = Identity::generate();
        let client_two = Identity::generate();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *client_one.device_id(),
                "One",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *client_two.device_id(),
                "Two",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        let (binary, record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        hub.issue_client_mesh_key(phone.device_id(), client_one.device_id(), "One")
            .unwrap()
            .expect("the host has a mesh");
        hub.issue_client_mesh_key(phone.device_id(), client_two.device_id(), "Two")
            .unwrap()
            .expect("the host has a mesh");
        // Each client's key made its own mesh user, recorded for the revoke.
        assert!(crate::mesh_clients::MeshClients::open(&dir)
            .username(client_one.device_id())
            .is_some_and(|name| name.starts_with("phone-")));
        assert!(crate::mesh_clients::MeshClients::open(&dir)
            .username(client_two.device_id())
            .is_some_and(|name| name.starts_with("phone-")));
        // Revoke client one: only its node is expired. The first user listed is
        // client one's (issued first), so its node is 101; client two's is 102.
        hub.revoke_client(*client_one.device_id()).unwrap();
        let args = std::fs::read_to_string(&record).unwrap();
        assert!(
            args.contains("expire\n-i\n101"),
            "client one's node must be expired, got:\n{args}"
        );
        assert!(
            !args.contains("expire\n-i\n102"),
            "client two's node must not be expired, got:\n{args}"
        );
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn revoking_a_phone_removes_the_nodes_of_everything_it_passed_on() {
        // Issue #39 step 3: revoking a phone removes the mesh nodes of everything
        // it passed on - each one's own node, never another.
        let dir = testutil::temp_dir("mesh-revoke-phone");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client_one = Identity::generate();
        let client_two = Identity::generate();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *client_one.device_id(),
                "One",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *client_two.device_id(),
                "Two",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        let (binary, record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        hub.issue_client_mesh_key(phone.device_id(), client_one.device_id(), "One")
            .unwrap()
            .expect("the host has a mesh");
        hub.issue_client_mesh_key(phone.device_id(), client_two.device_id(), "Two")
            .unwrap()
            .expect("the host has a mesh");
        hub.revoke_phone(*phone.device_id()).unwrap();
        let args = std::fs::read_to_string(&record).unwrap();
        assert!(
            args.contains("expire\n-i\n101"),
            "the first passed-on client's node must be expired, got:\n{args}"
        );
        assert!(
            args.contains("expire\n-i\n102"),
            "the second passed-on client's node must be expired, got:\n{args}"
        );
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreachable_mesh_notes_the_removal_and_the_tick_catches_it_up() {
        use std::os::unix::fs::PermissionsExt;
        // Issue #39 step 3: when the mesh cannot be reached at revoke time the
        // removal is noted, and the tick catches it up once the mesh is back -
        // it is never lost.
        let dir = testutil::temp_dir("mesh-revoke-unreachable");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client = Identity::generate();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *client.device_id(),
                "Client",
                view_and_control(),
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        let owner = dir.join("owner");
        std::fs::create_dir_all(&owner).unwrap();
        std::fs::write(
            owner.join("config.yaml"),
            "server_url: \"https://owner.example:443\"\n",
        )
        .unwrap();
        std::fs::write(
            owner.join("mesh.json"),
            serde_json::to_vec(&serde_json::json!({
                "enabled": true,
                "server_url": "https://owner.example:443",
                "listen_addr": "0.0.0.0:8080",
                "headscale_version": rhydesk_mesh::HEADSCALE_VERSION,
            }))
            .unwrap(),
        )
        .unwrap();
        crate::mesh::save(
            &dir,
            &crate::mesh::MeshMember {
                version: crate::mesh::MESH_MEMBER_VERSION,
                login_server: "https://owner.example".to_string(),
                address: "100.64.0.5".to_string(),
                hostname: "host".to_string(),
            },
        )
        .unwrap();
        let binary = dir.join("fake-headscale");
        let record = dir.join("headscale-args.txt");
        let users = dir.join("mesh-users.txt");
        // The CLI fails the listing commands while a `fail` marker exists, so the
        // revoke cannot reach the mesh and notes the removal; once the marker is
        // gone the tick expires the noted node.
        let contents = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nif [ -f {} ]; then\n  case \"$*\" in\n    *\"users list\"*) exit 1 ;;\n    *\"nodes list\"*) exit 1 ;;\n  esac\nfi\ncase \"$*\" in\n  *\"users create\"*) u=$(printf '%s' \"$*\" | awk '{{print $NF}}'); echo \"$u\" >> {}; printf '{{\"id\": 1, \"name\": \"%s\"}}\\n' \"$u\" ;;\n  *preauthkeys*) printf '{{\"id\": 3, \"key\": \"nodekey-xyz\", \"reusable\": false}}\\n' ;;\n  *\"users list\"*) printf '[{{\"id\": 1, \"name\": \"%s\"}}]\\n' \"$(cat {})\" ;;\n  *\"nodes list\"*) printf '[{{\"id\": 101, \"name\": \"node\", \"addresses\": [\"100.64.0.1\"]}}]\\n' ;;\n  *\"nodes expire\"*) printf '{{\"ok\": true}}\\n' ;;\nesac\n",
            record.display(),
            dir.join("fail").display(),
            users.display(),
            users.display()
        );
        std::fs::write(&binary, contents.as_bytes()).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        rhydesk_mesh::MeshOwnerPointer::save(
            &dir,
            &rhydesk_mesh::MeshOwnerPointer {
                binary: binary.clone(),
                data_dir: owner,
            },
        )
        .unwrap();
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        hub.issue_client_mesh_key(phone.device_id(), client.device_id(), "Client")
            .unwrap()
            .expect("the host has a mesh");
        let username = crate::mesh_clients::MeshClients::open(&dir)
            .username(client.device_id())
            .expect("the client's mesh user is recorded")
            .to_string();
        // The mesh goes down: revoking notes the removal instead of losing it.
        std::fs::write(dir.join("fail"), "").unwrap();
        hub.revoke_client(*client.device_id()).unwrap();
        assert_eq!(
            crate::mesh_clients::MeshClients::open(&dir).pending(),
            [username.as_str()],
            "the removal must be noted while the mesh is down"
        );
        // The mesh comes back: the tick expires the noted node and clears the note.
        std::fs::remove_file(dir.join("fail")).unwrap();
        hub.watch_access();
        assert!(
            crate::mesh_clients::MeshClients::open(&dir)
                .pending()
                .is_empty(),
            "the tick must clear the noted removal"
        );
        let args = std::fs::read_to_string(&record).unwrap();
        assert!(
            args.contains("expire\n-i\n101"),
            "the tick must expire the noted node, got:\n{args}"
        );
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_grant_that_is_not_standing_gets_no_mesh_key() {
        // qr3c: a session grant (not standing) is not a phone pairing, so no
        // key is created and the headscale CLI never runs.
        let dir = testutil::temp_dir("mesh-key-not-standing");
        let host = Identity::generate();
        let client = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *client.device_id(),
                "Client",
                view_and_control(),
                None,
            )
            .unwrap();
        let (binary, record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        let error = hub
            .issue_client_mesh_key(client.device_id(), client.device_id(), "Client")
            .expect_err("a non-standing grant is not a phone pairing");
        assert!(
            error.to_string().contains("not allowed"),
            "the refusal must say not allowed, got {error}"
        );
        assert!(!record.exists(), "the headscale CLI must never run");
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_eleventh_mesh_key_in_an_hour_gets_none() {
        // qr3c: a phone draws at most ten keys in an hour; the eleventh in
        // the same hour is refused with "not allowed" and no key is created.
        // The injected clock keeps the hour deterministic (AGENTS.md).
        let dir = testutil::temp_dir("mesh-key-rate");
        let host = Identity::generate();
        let phone = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        let (binary, _record) = mesh_invite_setup(&dir, 0);
        let hub = DaemonHub::new_with_clock(
            host,
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(FixedClock::new(1_700_000_000)),
        )
        .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        for _ in 0..10 {
            hub.issue_client_mesh_key(phone.device_id(), phone.device_id(), "Phone")
                .expect("keys one to ten");
        }
        let error = hub
            .issue_client_mesh_key(phone.device_id(), phone.device_id(), "Phone")
            .expect_err("the eleventh in an hour is refused");
        assert!(
            error.to_string().contains("not allowed"),
            "the refusal must say not allowed, got {error}"
        );
        testutil::cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn frames_go_on_while_a_slow_headscale_runs() {
        // qr3c: the headscale command runs on its own thread, so the pump
        // keeps streaming frames while a two-second command works; the reply
        // lands once it is ready.
        use crate::protocol::{MeshReply, MeshRequest, KIND_MESH_REPLY, KIND_MESH_REQUEST};

        let dir = testutil::temp_dir("mesh-key-slow");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_public: [u8; 32] = *host_keys.public();
        let phone = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        let (binary, _record) = mesh_invite_setup(&dir, 2);
        let queue = Arc::new(FrameQueue::new());
        let queue_for_hub = Arc::clone(&queue);
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let hub = DaemonHub::new_with_clock(host, host_keys, dir.clone(), Arc::new(SystemClock))
            .with_mesh_pin(rhydesk_mesh::sha256_of(&binary).unwrap());
        let listener = DaemonHub::bind(0).unwrap();
        let mut addr = listener.local_addr().unwrap();
        addr.set_ip(IpAddr::from(std::net::Ipv4Addr::LOCALHOST));
        let thread_hub = hub.clone();
        std::thread::spawn(move || {
            let _ = thread_hub.run(
                listener,
                ui,
                queue_for_hub as Arc<dyn FrameSource>,
                Arc::new(NoopInputSink),
            );
        });

        let stream = Link::tcp(TcpStream::connect(addr).expect("the phone must reach the daemon"));
        let (mut session, _consent) =
            establish_on(stream, &phone, host_key, &host_public, &["view", "control"])
                .expect("the session must establish");
        queue.push(Frame::new(0, 0, 640, 480, vec![0x5A; 40_000]));
        let mut message = vec![KIND_MESH_REQUEST];
        message.extend_from_slice(
            &serde_json::to_vec(&MeshRequest {
                // The key is for the computer the phone passes the host on
                // to, which the host has never seen; the phone is who asks.
                client: Identity::generate().device_id().to_string(),
                name: "Phone".to_string(),
            })
            .unwrap(),
        );
        session.send(&message).unwrap();

        // The frame arrives while the two-second command still runs: the pump
        // was never blocked by it.
        let mut assembler = FrameAssembler::new();
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        let frame = loop {
            if session.recv(&mut buffer).is_ok() {
                match buffer.first().copied() {
                    Some(KIND_FRAME) => {
                        if let Some(frame) = assembler.feed(&buffer).unwrap() {
                            break frame;
                        }
                    }
                    Some(KIND_MESH_REPLY) => panic!("the reply must not precede the frame"),
                    Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => {}
                    other => panic!("unexpected message kind {other:?}"),
                }
            }
            assert!(
                Instant::now() < deadline,
                "no frame arrived while the command runs"
            );
        };
        assert_eq!(frame.seq, 0, "the frame must arrive during the command");

        // Then the reply lands once the headscale is done.
        let reply: MeshReply;
        loop {
            if session.recv(&mut buffer).is_ok() {
                match buffer.first().copied() {
                    Some(KIND_MESH_REPLY) => {
                        reply = serde_json::from_slice(&buffer[1..]).unwrap();
                        break;
                    }
                    Some(KIND_FRAME) => {
                        let _ = assembler.feed(&buffer);
                    }
                    Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => {}
                    other => panic!("unexpected message kind {other:?}"),
                }
            }
            assert!(
                Instant::now() < deadline + Duration::from_secs(30),
                "no mesh reply arrived"
            );
        }
        assert!(
            reply.error.is_none(),
            "the paired phone gets a key, got {reply:?}"
        );
        assert_eq!(reply.auth_key.as_deref(), Some("nodekey-xyz"));
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A notifier that records what the hub announces, so a test waits on a
    /// signal rather than sleeping (task rd44).
    struct RecordingNotifier {
        tx: mpsc::Sender<Announcement>,
        /// Whether its notification reaches the screen.
        shown: bool,
    }

    /// What a session announced to the host (task rd44).
    #[derive(Debug, PartialEq)]
    enum Announcement {
        Started(String, SessionMode),
        Ended(String),
    }

    impl HostNotifier for RecordingNotifier {
        fn session_started(&self, name: &str, mode: SessionMode) -> bool {
            let _ = self.tx.send(Announcement::Started(name.to_string(), mode));
            self.shown
        }

        fn session_ended(&self, name: &str) {
            let _ = self.tx.send(Announcement::Ended(name.to_string()));
        }
    }

    /// rhY, 24 December 2026: the notification is enough, the dialog in the
    /// middle of the desktop is not needed. But one of the two always shows.
    #[test]
    fn the_strip_shows_only_when_the_notification_cannot() {
        for shown in [true, false] {
            let dir = testutil::temp_dir("one-sign");
            let host_keys = StaticKeys::generate();
            let host = Identity::generate();
            let host_key = host.public_key();
            let controller = Identity::generate();
            GrantStore::open(&dir)
                .unwrap()
                .issue(
                    *host.device_id(),
                    *controller.device_id(),
                    "Road laptop",
                    view_and_control(),
                    None,
                )
                .unwrap();
            let (tx, rx) = mpsc::channel();
            let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
                view_and_control(),
            )));
            let (hub, addr) = spawn_hub(
                &dir,
                host,
                &host_keys,
                Arc::clone(&ui) as Arc<dyn HostUi>,
                Arc::new(NullFrameSource),
                Arc::new(NoopInputSink),
            );
            hub.set_notifier(Arc::new(RecordingNotifier { tx, shown }));
            let (mut session, consent) = establish(
                &addr,
                &controller,
                host_key,
                host_keys.public(),
                &["view", "control"],
            )
            .unwrap();
            assert!(consent.is_approved());
            let wait = Duration::from_secs(5);
            assert!(matches!(
                rx.recv_timeout(wait),
                Ok(Announcement::Started(..))
            ));
            let _ = session.close();
            assert!(matches!(rx.recv_timeout(wait), Ok(Announcement::Ended(_))));
            assert_eq!(ui.strip.lock().unwrap().len(), usize::from(!shown));
            assert_eq!(ui.hidden.load(Ordering::Relaxed), 1);
            hub.stop();
            testutil::cleanup(&dir);
        }
    }

    #[test]
    fn every_session_path_announces_on_the_host_and_the_end_says_disconnected() {
        // task rd44 step 5: every session start path - consent, existing grant,
        // unattended - announces itself on the host with the right name and
        // mode, and every end says disconnected, whatever ended it.
        let dir = testutil::temp_dir("announce-paths");
        let host_keys = StaticKeys::generate();
        let (tx, rx) = mpsc::channel();
        let notifier = Arc::new(RecordingNotifier { tx, shown: true }) as Arc<dyn HostNotifier>;
        let sink: Arc<dyn InputSink> = Arc::new(NoopInputSink);

        // Path 1 - consent: a first-contact controller the host approves at
        // the prompt. The announcement carries the grant's name and the
        // controlling mode.
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            sink.clone(),
        );
        hub.set_notifier(notifier.clone());
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Started(name, SessionMode::Controlling)) if name == "Road laptop"
            ),
            "the consent path must announce a controlling session"
        );
        let _ = session.close();
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Ended(name)) if name == "Road laptop"
            ),
            "the end of the consent session must say disconnected"
        );
        hub.stop();

        // Path 2 - existing grant: a controller the host already approved,
        // this time view only. The prompt still decides, and the announcement
        // carries the view-only mode.
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Handheld",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            sink.clone(),
        );
        hub.set_notifier(notifier.clone());
        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Started(name, SessionMode::Viewing)) if name == "Handheld"
            ),
            "the existing-grant path must announce a view-only session"
        );
        let _ = session.close();
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Ended(name)) if name == "Handheld"
            ),
            "the end of the grant session must say disconnected"
        );
        hub.stop();

        // Path 3 - unattended: a grant with an unattended window connects
        // without the prompt (the UI here would deny). The announcement still
        // happens, carrying the controlling mode.
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Workshop PC",
                view_and_control(),
                None,
            )
            .unwrap();
        let now = SystemClock.now_unix_secs();
        store
            .set_unattended(controller.device_id(), Some(now + 3_600), now)
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("nobody is here")));
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);
        hub.set_notifier(notifier.clone());
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(
            consent.is_approved(),
            "unattended must not ask the host: {consent:?}"
        );
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Started(name, SessionMode::Controlling)) if name == "Workshop PC"
            ),
            "the unattended path must announce a controlling session"
        );
        let _ = session.close();
        assert!(
            matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Announcement::Ended(name)) if name == "Workshop PC"
            ),
            "the end of the unattended session must say disconnected"
        );
        hub.stop();

        testutil::cleanup(&dir);
    }

    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn the_real_notification_bus_carries_the_announcement_and_the_stop_action() {
        // task rd44 step 5: the loopback integration test - a private
        // dbus-daemon and a fake notification service on it, the real zbus
        // backend, and a real session: the connected notification arrives over
        // the bus with the right name and mode, "Stop sharing" ends the
        // session through the hub's stop path, and the end replaces the
        // notification with the disconnect.
        use crate::notify::dbus_testkit::{Call, FakeBus};

        let Some(fake) = FakeBus::start() else {
            eprintln!("skipping: no dbus-daemon to run a private bus on");
            return;
        };

        let dir = testutil::temp_dir("dbus-announce");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(NoopInputSink),
        );

        // The notifier on the private bus, the setting on, and the stop
        // callback ending the live session exactly like the strip's Stop
        // sharing (task rd44 step 2: the action ends the session through the
        // same path).
        let notifier = crate::notify::DesktopNotifier::on_bus(
            &fake.address,
            Arc::new(|| true),
            {
                let hub = hub.clone();
                Arc::new(move || hub.stop_active())
            },
            Duration::from_secs(300),
        );
        hub.set_notifier(notifier);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The connected notification arrives over the real bus.
        assert!(
            matches!(
                fake.calls.recv_timeout(Duration::from_secs(10)),
                Ok(Call::Notify {
                    replace_id: 0,
                    summary,
                    body,
                    actions,
                }) if summary == "Road laptop is connected"
                    && body == "Controlling"
                    && actions == [
                        "stop_sharing".to_string(),
                        "Stop sharing".to_string()
                    ]
            ),
            "the connected notification must arrive over the real bus"
        );

        // "Stop sharing" on the notification ends the session.
        fake.press(1, "stop_sharing");

        // The end replaces the connected notification with the disconnect.
        assert!(
            matches!(
                fake.calls.recv_timeout(Duration::from_secs(10)),
                Ok(Call::Notify {
                    replace_id: 1,
                    summary,
                    body,
                    ..
                }) if summary == "Road laptop disconnected" && body.is_empty()
            ),
            "the end must replace the connected notification with the disconnect"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_hello_carrying_address_claims_is_refused_before_the_handshake() {
        // design 04: address hints count only inside a verified session. A
        // hello cannot smuggle address claims: unknown fields make it
        // malformed, and the daemon closes without an ack.
        let dir = testutil::temp_dir("hello-claims");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (tx, _rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (_hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let claiming = br#"{"v":1,"public_key":"0000000000000000000000000000000000000000000000000000000000000000","endpoints":["10.0.0.5:21001"]}"#;
        crate::protocol::write_bounded(&mut stream, claiming, HELLO_MAX_BYTES).unwrap();
        assert!(
            readack(&mut stream).is_err(),
            "a hello with address claims must not be acked"
        );
    }

    #[test]
    fn a_mesh_peer_without_a_grant_is_refused_at_hello() {
        // design 05: the managed mesh is transport only. A device that joined
        // the owner PC's Headscale but holds no rhYdesk grant is refused at
        // hello, before the handshake: a WireGuard path authorizes nothing.
        let dir = testutil::temp_dir("mesh-no-grant");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (tx, _rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (_hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let controller = Identity::generate();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(got, 0, "a mesh peer without a grant gets no byte back");
    }

    #[test]
    fn the_host_offers_endpoint_hints_after_the_verified_handshake() {
        // design 04: the controller re-learns the host's addresses only after
        // an authenticated session; the hints are concrete routes at the
        // daemon's port, never wildcards.
        let dir = testutil::temp_dir("endpoint-hints");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (_hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        writehello(
            &mut stream,
            &Hello {
                v: HELLO_VERSION,
                public_key: hex_encode(controller.public_key().as_bytes()),
                ticket: false,
                name: None,
                mesh_only: false,
                mux: false,
                probe: false,
            },
        )
        .unwrap();
        assert!(readack(&mut stream).unwrap().is_ok());
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            stream,
        )
        .unwrap();

        // As in establish(): the request goes out right after the handshake.
        // The daemon's hints (if any) were queued before it reads the request,
        // so the first recv below sees the hints, then the consent.
        let request = SessionRequest::new(&["view".to_string(), "control".to_string()]);
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session.send(&message).unwrap();

        // The host offers its hints right after the handshake when it has a
        // usable interface, then the address it saw us at, so the test skips
        // both before the consent result.
        let mut buffer = Vec::new();
        session.recv(&mut buffer).unwrap();
        if buffer.first().copied() == Some(KIND_ENDPOINTS) {
            let list: EndpointList = serde_json::from_slice(&buffer[1..]).unwrap();
            assert!(!list.endpoints.is_empty());
            assert!(list.endpoints.len() <= MAX_ENDPOINTS);
            for endpoint in &list.endpoints {
                let parsed: SocketAddr = endpoint.parse().unwrap();
                assert!(!parsed.ip().is_unspecified());
                assert_eq!(parsed.port(), addr.port());
            }
            session.recv(&mut buffer).unwrap();
        }
        if buffer.first().copied() == Some(KIND_OBSERVED) {
            session.recv(&mut buffer).unwrap();
        }
        assert_eq!(
            buffer.first().copied(),
            Some(KIND_CONSENT),
            "the consent result follows the hints"
        );
    }

    #[test]
    fn view_only_drops_input() {
        let dir = testutil::temp_dir("view-only");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());
        assert_eq!(consent.granted, vec!["view".to_string()]);

        // Input under view only is dropped, never applied.
        send_input(
            &mut session,
            &InputEvent::Button {
                button: MouseButton::Left,
                down: true,
            },
        );
        assert!(
            rx.recv_timeout(Duration::from_secs(1)).is_err(),
            "a view-only session must drop input"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn an_unattended_grant_connects_without_asking_the_host() {
        // design 06: unattended control skips the prompt for a controller the
        // host approved locally with an expiry. The UI here would deny, so an
        // approved session proves the prompt was never consulted.
        let dir = testutil::temp_dir("unattended-skip");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let now = SystemClock.now_unix_secs();
        store
            .set_unattended(&controller_id, Some(now + 3_600), now)
            .unwrap();

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("nobody is here")));
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(
            consent.is_approved(),
            "unattended must not ask: {consent:?}"
        );
        assert_eq!(
            consent.granted,
            vec!["view".to_string(), "control".to_string()]
        );
        let event = InputEvent::PointerMove { x: 1, y: 2 };
        send_input(&mut session, &event);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), event);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn an_expired_unattended_window_asks_the_host_again() {
        let dir = testutil::temp_dir("unattended-expired");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        store
            .set_unattended(&controller_id, Some(2_000), 1_000)
            .unwrap();
        // The hub's clock is past the window: the prompt (here: deny) decides.
        let clock = Arc::new(FixedClock::new(2_000));
        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("not approved")));
        let (hub, addr) = spawn_hub_with_clock(
            &dir,
            host,
            &host_keys,
            clock,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        let (_session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(!consent.is_approved());
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn unattended_approved_during_a_remote_session_is_withdrawn() {
        // design 06: never accept an approval made with input that may come
        // from a remote session. An unattended window written while a
        // controller is connected is withdrawn by the hub.
        let dir = testutil::temp_dir("unattended-during-session");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The controller types `rhydesk unattended ... --yes` on the host.
        let now = SystemClock.now_unix_secs();
        GrantStore::open(&dir)
            .unwrap()
            .set_unattended(&controller_id, Some(now + 86_400), now)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let window = Access::open(&dir)
                .unwrap()
                .get(&controller_id)
                .and_then(|grant| grant.unattended_until());
            if window.is_none() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the approval made during the session was not withdrawn"
            );
            std::thread::yield_now();
        }
        assert!(!hub.is_unattended(&controller_id));

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_standing_grant_is_served_without_the_prompt_with_its_own_scope() {
        // Issue #39: a QR-paired device is served without the consent prompt,
        // with the grant's own scope — view only here, not the unattended set.
        let dir = testutil::temp_dir("standing");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        // A UI that would deny if asked: the standing grant must skip it.
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved(), "{consent:?}");
        assert_eq!(consent.granted, vec!["view".to_string()]);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Connect a controller whose hello carries a pairing ticket (issue #39):
    /// the same flow as [`establish`], with the ticket in the hello.
    fn establish_with_ticket(
        addr: &SocketAddr,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
        ticket_hex: &str,
    ) -> Result<(Session<Link>, ConsentResult), String> {
        let stream = Link::tcp(TcpStream::connect(addr).map_err(|error| error.to_string())?);
        establish_with_ticket_on(stream, controller, host_key, host_static, scope, ticket_hex)
    }

    /// Connect over the QUIC way with a phone ticket (task dp1 step 5): the
    /// same hello, ack, handshake and ticket message as the TCP way, with the
    /// exporter value in the prologue as the QUIC link requires (design §2).
    fn establish_with_ticket_quic(
        addr: &SocketAddr,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
        ticket_hex: &str,
        controller_keys: &StaticKeys,
    ) -> Result<(Session<Link>, ConsentResult), String> {
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|error| error.to_string())?;
        let source = socket.local_addr().map_err(|error| error.to_string())?;
        let key = rhydesk_quic::KnockKey::from_statics(controller_keys.secret(), host_static);
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&0u32.to_be_bytes());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let knock_socket = socket.try_clone().map_err(|error| error.to_string())?;
        let knock = rhydesk_quic::knock::build_knock(&key, source, stamp, nonce);
        let knock_addr = *addr;
        std::thread::spawn(move || {
            for _ in 0..50 {
                if knock_socket.send_to(&knock, knock_addr).is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let stream = Link::quic(
            rhydesk_quic::dial_on_socket(*addr, socket).map_err(|error| error.to_string())?,
        );
        establish_with_ticket_on(stream, controller, host_key, host_static, scope, ticket_hex)
    }

    fn establish_with_ticket_on(
        mut stream: Link,
        controller: &Identity,
        host_key: VerifyingKey,
        host_static: &[u8; 32],
        scope: &[&str],
        ticket_hex: &str,
    ) -> Result<(Session<Link>, ConsentResult), String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| error.to_string())?;
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: true,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello)?;
        let ack = readack(&mut stream)?;
        if !ack.is_ok() {
            return Err(ack.reason.unwrap_or_else(|| "refused".to_string()));
        }
        let mut session = connect(
            controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .map_err(|error| error.to_string())?;
        let ticket = TicketMessage {
            ticket: ticket_hex.to_string(),
            name: "Road\u{202e} laptop\n".to_string(),
        };
        let mut message = vec![KIND_TICKET];
        message.extend_from_slice(&serde_json::to_vec(&ticket).map_err(|e| e.to_string())?);
        session.send(&message).map_err(|error| error.to_string())?;
        let request = SessionRequest::new(
            &scope
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        );
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).map_err(|e| e.to_string())?);
        session.send(&message).map_err(|error| error.to_string())?;
        let consent = recv_consent(&mut session)?;
        Ok((session, consent))
    }

    #[test]
    fn a_phone_ticket_issues_a_standing_grant_for_the_presenting_device() {
        // Issue #39: the phone hands a ticket; the host verifies the phone's
        // standing grant (from a QR, no chains), issues a standing grant for
        // the presenting device, and records the ticket so it opens once.
        let dir = testutil::temp_dir("ticket-accept");
        let host = Identity::generate();
        let phone = Identity::generate();
        let presenter = Identity::generate();
        let presenter_id = *presenter.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
                None,
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 9;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let grant = hub
            .accept_ticket(ticket.signed_bytes(), &presenter_id, "Road laptop")
            .expect("ticket accepted");
        assert!(grant.is_standing());
        assert_eq!(grant.subject(), presenter_id);
        assert_eq!(grant.via(), Some(*phone.device_id()));
        assert_eq!(
            grant.scope(),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
        );

        // The same ticket again is a replay.
        let replay = hub.accept_ticket(ticket.signed_bytes(), &presenter_id, "Road laptop");
        assert!(matches!(replay, Err(TicketError::Replay)));

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_ticket_in_the_hello_serves_the_device_without_the_prompt() {
        // Issue #39 end to end: a device the phone passed a ticket to is
        // served without the consent prompt, with the ticket's scope.
        let dir = testutil::temp_dir("ticket-hello");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let phone = Identity::generate();
        let visitor = Identity::generate();
        let visitor_id = *visitor.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 11;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            Some(visitor_id),
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        // A UI that would deny if asked: the ticket must skip it.
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        let (mut session, consent) = establish_with_ticket(
            &addr,
            &visitor,
            host_key,
            host_keys.public(),
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(consent.is_approved(), "{consent:?}");
        assert_eq!(consent.granted, vec!["view".to_string()]);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39 broken line, part one: the same device presents the same
    /// ticket again because its first connection died after the host spent it.
    /// Two connections at the same instant; the second gets in on the grant
    /// its own first use issued, not on the spent ticket.
    #[test]
    fn the_same_device_gets_in_on_the_grant_its_own_use_issued() {
        let dir = testutil::temp_dir("ticket-broken-line");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let device = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 61;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        // Both connections hello at the same instant, before either holds a
        // grant: neither is refused as Busy, both are acked.
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(device.public_key().as_bytes()),
            ticket: true,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        let mut stream_a = Link::tcp(TcpStream::connect(addr).unwrap());
        stream_a
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        writehello(&mut stream_a, &hello).unwrap();
        let mut stream_b = Link::tcp(TcpStream::connect(addr).unwrap());
        stream_b
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        writehello(&mut stream_b, &hello).unwrap();
        assert!(readack(&mut stream_a).unwrap().is_ok());
        assert!(readack(&mut stream_b).unwrap().is_ok());

        // The first connection spends the ticket and gets its grant; then the
        // line dies.
        let mut session_a = connect(
            &device,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(&host_static),
            stream_a,
        )
        .unwrap();
        let mut message = vec![KIND_TICKET];
        message.extend_from_slice(
            &serde_json::to_vec(&TicketMessage {
                ticket: ticket_hex.clone(),
                name: "Road laptop".to_string(),
            })
            .unwrap(),
        );
        session_a.send(&message).unwrap();
        let mut request = vec![KIND_REQUEST];
        request.extend_from_slice(
            &serde_json::to_vec(&SessionRequest::new(&["view".to_string()])).unwrap(),
        );
        session_a.send(&request).unwrap();
        let consent_a = recv_consent(&mut session_a).unwrap();
        assert!(consent_a.is_approved(), "{consent_a:?}");
        drop(session_a);

        // The second connection presents the same spent ticket: the host
        // refuses it as a replay, and the device gets in on the grant its own
        // first use issued.
        let mut session_b = connect(
            &device,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(&host_static),
            stream_b,
        )
        .unwrap();
        let mut message = vec![KIND_TICKET];
        message.extend_from_slice(
            &serde_json::to_vec(&TicketMessage {
                ticket: ticket_hex,
                name: "Road laptop".to_string(),
            })
            .unwrap(),
        );
        session_b.send(&message).unwrap();
        let mut request = vec![KIND_REQUEST];
        request.extend_from_slice(
            &serde_json::to_vec(&SessionRequest::new(&["view".to_string()])).unwrap(),
        );
        session_b.send(&request).unwrap();
        let consent_b = recv_consent(&mut session_b).unwrap();
        assert!(consent_b.is_approved(), "{consent_b:?}");
        assert_eq!(consent_b.granted, vec!["view".to_string()]);

        let _ = session_b.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39 broken line, part two: another device with the same ticket
    /// holds no grant of its own and stays out.
    #[test]
    fn another_device_with_the_same_ticket_is_still_refused() {
        let dir = testutil::temp_dir("ticket-stranger");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let first = Identity::generate();
        let stranger = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 62;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        // The first device spends the ticket and closes.
        let (mut session, consent) = establish_with_ticket(
            &addr,
            &first,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(consent.is_approved(), "{consent:?}");
        let _ = session.close();

        // The stranger presents the same spent ticket: refused as a replay,
        // in plain words.
        let (_, consent) = establish_with_ticket(
            &addr,
            &stranger,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(!consent.is_approved());
        assert!(
            consent
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("already used")),
            "{consent:?}"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39 step 5: a revoked device stays out even with a valid phone
    /// ticket - the phone's grant carries it, the revocation does not yield.
    #[test]
    fn a_revoked_device_stays_out_with_a_valid_phone_ticket() {
        let dir = testutil::temp_dir("ticket-revoked-device");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let device = Identity::generate();

        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *device.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store.revoke(device.device_id()).unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 63;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let (_, consent) = establish_with_ticket(
            &addr,
            &device,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(!consent.is_approved());
        assert!(
            consent
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("revoked")),
            "{consent:?}"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task dp1 step 7: a revoked device stays out over the QUIC way too - the
    /// ticket is valid, the device is not, and the host refuses as on TCP.
    #[test]
    fn a_revoked_device_stays_out_over_quic() {
        let dir = testutil::temp_dir("ticket-revoked-device-quic");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let device = Identity::generate();
        let device_keys = StaticKeys::generate();

        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *device.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store.revoke(device.device_id()).unwrap();

        // Paired: the host holds the device's static key, so its knock filter
        // has the pair's key and the device's knock passes (design §3).
        Computers::open(&dir)
            .unwrap()
            .add(PeerRecord::new(
                *device.device_id(),
                *device.public_key().as_bytes(),
                *device_keys.public(),
                "Road laptop",
                "Road laptop",
                Platform::Linux,
            ))
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 63;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let (_, consent) = establish_with_ticket_quic(
            &addr,
            &device,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
            &device_keys,
        )
        .unwrap();
        assert!(!consent.is_approved());
        assert!(
            consent
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("revoked")),
            "{consent:?}"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    // Task tr3 step 3: the pre-approval surface, fuzzed. Everything below the
    // consent prompt is parsed from bytes a stranger controls: the plaintext
    // hello, the Noise handshake, the ticket message and the session request.
    // Each test feeds one parser a broken input and proves the daemon refuses
    // it without opening a session and without raising the consent prompt.

    /// A UI that counts how many times the consent prompt was raised, so a fuzz
    /// test can prove a refused or replayed session asked nothing.
    struct CountingUi {
        inner: FixedHostUi,
        asked: AtomicUsize,
    }

    impl CountingUi {
        fn new(decision: ConsentDecision) -> Self {
            Self {
                inner: FixedHostUi::new(decision),
                asked: AtomicUsize::new(0),
            }
        }
    }

    impl HostUi for CountingUi {
        fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.inner.ask_consent(request)
        }

        fn show_strip(&self, name: &str, scope: &[String]) {
            self.inner.show_strip(name, scope)
        }

        fn hide_strip(&self) {
            self.inner.hide_strip()
        }
    }

    /// Write one length-prefixed plaintext frame (the hello/ack framing): a
    /// four-byte big-endian length, then the body.
    fn raw_write_frame(stream: &mut TcpStream, body: &[u8]) {
        use std::io::Write;
        let mut record = Vec::with_capacity(4 + body.len());
        record.extend_from_slice(&(body.len() as u32).to_be_bytes());
        record.extend_from_slice(body);
        stream.write_all(&record).unwrap();
        stream.flush().unwrap();
    }

    /// Read one length-prefixed plaintext frame; `None` once the peer is gone.
    fn raw_read_frame(stream: &mut TcpStream) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut len_buf = [0u8; 4];
        match stream.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(_) => return None,
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len];
        match stream.read_exact(&mut body) {
            Ok(()) => Some(body),
            Err(_) => None,
        }
    }

    /// A hello carrying the controller's key, with the ticket flag and version
    /// the test decides.
    fn fuzz_hello(controller: &Identity, ticket: bool, version: u8) -> Hello {
        Hello {
            v: version,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        }
    }

    /// A stranger with no grant, so the daemon reaches the parsers it must
    /// survive without a prompt. Returns the hub, its address and the UI.
    fn fuzz_hub(
        dir: &std::path::Path,
        host: Identity,
        host_keys: &StaticKeys,
    ) -> (DaemonHub, SocketAddr, Arc<CountingUi>) {
        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            dir,
            host,
            host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        (hub, addr, ui)
    }

    /// A truncated hello body: the declared length arrives, then the stream
    /// ends before the body. The bounded deadline read hits end-of-file and the
    /// connection closes with no session and no prompt.
    #[test]
    fn a_cut_off_hello_ends_the_connection_without_a_prompt() {
        let dir = testutil::temp_dir("fuzz-cut-hello");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Declare a 200-byte hello, send only 40, then close the write side.
        let body = [b'x'; 200];
        let mut frame = Vec::with_capacity(4 + 40);
        frame.extend_from_slice(&200u32.to_be_bytes());
        frame.extend_from_slice(&body[..40]);
        stream.write_all(&frame).unwrap();
        stream.flush().unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();

        // The daemon reads the length, waits for the body, hits end-of-file and
        // gives up: nothing is parsed, no session opens, no prompt is raised.
        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a cut-off hello asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a cut-off hello opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// An oversized hello length: the declared length is above the 512-byte cap,
    /// so the daemon rejects it before reading any body - no four-gigabyte
    /// allocation, no stall.
    #[test]
    fn an_oversized_hello_length_is_rejected_before_any_allocation() {
        let dir = testutil::temp_dir("fuzz-big-hello");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Declare 0xFFFFFFFF (four gigabytes) and send nothing else.
        stream.write_all(&0xFFFF_FFFFu32.to_be_bytes()).unwrap();
        stream.flush().unwrap();

        let started = Instant::now();
        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the oversized length is rejected at once, not read as gigabytes"
        );
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "an oversized hello asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "an oversized hello opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A hello that is not JSON at all: the parse fails and the connection
    /// closes before the handshake, with no prompt.
    #[test]
    fn a_malformed_hello_json_is_rejected_without_a_prompt() {
        let dir = testutil::temp_dir("fuzz-bad-hello-json");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        raw_write_frame(&mut stream, b"this is not json at all");

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a malformed hello asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a malformed hello opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A hello with the wrong version: refused silently (a stranger gets no byte
    /// back), no session, no prompt.
    #[test]
    fn a_wrong_hello_version_is_refused_silently() {
        let dir = testutil::temp_dir("fuzz-bad-version");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        raw_write_frame(
            &mut stream,
            &serde_json::to_vec(&fuzz_hello(&controller, false, HELLO_VERSION + 1)).unwrap(),
        );

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a wrong version asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a wrong version opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A hello whose public key is thirty-two bytes that are not a curve point:
    /// the key check refuses it before the handshake, no prompt.
    #[test]
    fn a_malformed_hello_public_key_is_refused_without_a_prompt() {
        let dir = testutil::temp_dir("fuzz-bad-key");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            // Thirty-two bytes that are not a valid Ed25519 point.
            public_key: hex_encode(&[0xABu8; 32]),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        raw_write_frame(&mut stream, &serde_json::to_vec(&hello).unwrap());

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a malformed key asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a malformed key opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A ticket claimant whose Noise handshake is garbage: the hello is accepted
    /// and acked, then the handshake records are nonsense and the session dies
    /// at the handshake, before any ticket or request is read. No prompt.
    #[test]
    fn a_garbage_handshake_from_a_ticket_claimant_fails_the_session() {
        let dir = testutil::temp_dir("fuzz-garbage-handshake");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        raw_write_frame(
            &mut stream,
            &serde_json::to_vec(&fuzz_hello(&controller, true, HELLO_VERSION)).unwrap(),
        );
        // The ack arrives, then garbage stands in for the Noise flight.
        let ack = raw_read_frame(&mut stream);
        assert!(ack.is_some(), "the ticket hello is acked");
        // A fifty-byte record of noise where the handshake flight belongs.
        raw_write_frame(&mut stream, &[0xA5u8; 50]);

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a garbage handshake asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a garbage handshake opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// An oversized Noise frame: the length prefix is above the 65535-byte cap,
    /// so the transport rejects it before reading the body. The session dies at
    /// the handshake, no prompt.
    #[test]
    fn an_oversized_noise_frame_is_rejected() {
        let dir = testutil::temp_dir("fuzz-big-noise-frame");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        // A plain grant, so the hello is acked and the handshake begins.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        raw_write_frame(
            &mut stream,
            &serde_json::to_vec(&fuzz_hello(&controller, false, HELLO_VERSION)).unwrap(),
        );
        let ack = raw_read_frame(&mut stream);
        assert!(ack.is_some(), "the hello is acked");
        // A frame declaring seventy thousand bytes, above the 65535 cap.
        let mut frame = Vec::with_capacity(4 + 100);
        frame.extend_from_slice(&70_000u32.to_be_bytes());
        frame.extend_from_slice(&[0x00u8; 100]);
        stream.write_all(&frame).unwrap();
        stream.flush().unwrap();

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "an oversized frame asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "an oversized frame opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A Noise frame truncated mid-body: the declared length arrives, then the
    /// stream ends. The transport hits end-of-file and the session dies. No
    /// prompt.
    #[test]
    fn a_truncated_noise_frame_is_rejected() {
        let dir = testutil::temp_dir("fuzz-truncated-noise");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        // A plain grant, so the hello is acked and the handshake begins.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        let (hub, addr, ui) = fuzz_hub(&dir, host.clone(), &host_keys);

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        raw_write_frame(
            &mut stream,
            &serde_json::to_vec(&fuzz_hello(&controller, false, HELLO_VERSION)).unwrap(),
        );
        let ack = raw_read_frame(&mut stream);
        assert!(ack.is_some(), "the hello is acked");
        // Declare a sixty-byte frame, send only twenty, then close.
        let mut frame = Vec::with_capacity(4 + 20);
        frame.extend_from_slice(&60u32.to_be_bytes());
        frame.extend_from_slice(&[0xA5u8; 20]);
        stream.write_all(&frame).unwrap();
        stream.flush().unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();

        let mut sink = [0u8; 16];
        let _ = stream.read(&mut sink);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a truncated frame asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a truncated frame opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// The whole controller flight, replayed byte for byte on a fresh
    /// connection: the hello is accepted again, the replayed Noise records fail
    /// their AEAD tags against the fresh handshake keys, and the connection ends.
    /// No second session, no second prompt.
    #[test]
    fn a_replayed_session_never_opens_a_second_session() {
        let dir = testutil::temp_dir("fuzz-replay");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let device = Identity::generate();

        // A plain (non-standing) grant, so the first session goes through the
        // consent prompt and the counter reads one.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *device.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        // A recording proxy between the controller and the hub: every byte the
        // controller sends is captured verbatim, and the hub's replies flow back.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = Arc::clone(&recorded);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut client) = stream else { continue };
                let Ok(mut uplink) = TcpStream::connect(addr) else {
                    continue;
                };
                let mut up = uplink.try_clone().unwrap();
                let mut client2 = client.try_clone().unwrap();
                let rec2 = Arc::clone(&rec);
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut buf = [0u8; 4096];
                    loop {
                        match client.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                rec2.lock().unwrap().extend_from_slice(&buf[..n]);
                                let _ = up.write_all(&buf[..n]);
                            }
                        }
                    }
                    let _ = up.shutdown(std::net::Shutdown::Write);
                });
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut buf = [0u8; 4096];
                    loop {
                        match uplink.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let _ = client2.write_all(&buf[..n]);
                            }
                        }
                    }
                    let _ = client2.shutdown(std::net::Shutdown::Write);
                });
            }
        });

        let (_session, _consent) =
            establish(&proxy_addr, &device, host_key, &host_static, &["view"]).unwrap();
        let asked_after_first = ui.asked.load(Ordering::SeqCst);
        assert_eq!(asked_after_first, 1, "the first session asked once");

        let replay = recorded.lock().unwrap().clone();
        assert!(!replay.is_empty(), "the controller flight was recorded");

        // The same bytes, verbatim, on a fresh connection. Read until the daemon
        // ends the connection: the replayed records fail their AEAD tags against
        // the fresh handshake keys.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(&replay).unwrap();
        stream.flush().unwrap();
        let mut sink = [0u8; 4096];
        loop {
            use std::io::Read;
            match stream.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(_) => continue,
            }
        }
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            asked_after_first,
            "the replay raises no second prompt"
        );
        assert!(hub.active_device().is_none(), "the replay opens no session");

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A ticket message over the 2048-byte cap: the daemon refuses it as a
    /// protocol error, no session, no prompt.
    #[test]
    fn an_oversized_ticket_message_is_rejected() {
        let dir = testutil::temp_dir("fuzz-big-ticket");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = fuzz_hello(&controller, true, HELLO_VERSION);
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack_bytes = crate::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let ack: HelloAck = serde_json::from_slice(&ack_bytes).unwrap();
        assert!(ack.is_ok(), "the ticket hello is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(&host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .unwrap();
        // A ticket message whose hex is three thousand bytes, over the cap.
        let ticket = TicketMessage {
            ticket: "a".repeat(3000),
            name: "Road laptop".to_string(),
        };
        let mut message = vec![KIND_TICKET];
        message.extend_from_slice(&serde_json::to_vec(&ticket).unwrap());
        session.send(&message).unwrap();

        // The daemon rejects the oversized ticket and closes.
        let mut buffer = Vec::new();
        let _ = session.recv(&mut buffer);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "an oversized ticket asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "an oversized ticket opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A ticket message whose JSON is truncated mid-object: the parse fails and
    /// the session dies as a protocol error, no prompt.
    #[test]
    fn a_truncated_ticket_json_is_rejected() {
        let dir = testutil::temp_dir("fuzz-bad-ticket-json");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = fuzz_hello(&controller, true, HELLO_VERSION);
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack_bytes = crate::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let ack: HelloAck = serde_json::from_slice(&ack_bytes).unwrap();
        assert!(ack.is_ok(), "the ticket hello is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(&host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .unwrap();
        // A ticket frame whose body is truncated JSON: {"ticket":"... (no close).
        let mut message = vec![KIND_TICKET];
        message.extend_from_slice(br#"{"ticket":"deadbeef"#);
        session.send(&message).unwrap();

        let mut buffer = Vec::new();
        let _ = session.recv(&mut buffer);
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "a truncated ticket asks nothing"
        );
        assert!(
            hub.active_device().is_none(),
            "a truncated ticket opens no session"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// One ticket, two devices: the first is admitted on the standing grant the
    /// ticket issues, the second presents the same spent ticket and is refused.
    /// Neither prompt is raised.
    #[test]
    fn a_ticket_replayed_across_devices_admits_the_first_and_refuses_the_second() {
        let dir = testutil::temp_dir("fuzz-ticket-replay");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let first = Identity::generate();
        let second = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 77;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            Some(*first.device_id()),
            SystemClock.now_unix_secs(),
            None,
        );
        let ticket_hex = hex_encode(ticket.signed_bytes());

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let (_session, consent) = establish_with_ticket(
            &addr,
            &first,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(
            consent.is_approved(),
            "the first device is admitted on the ticket"
        );

        // End the first session so the second is not refused as "somebody is
        // already connected" before it reaches the ticket.
        hub.stop_active();
        for _ in 0..2000 {
            if hub.active_device().is_none() {
                break;
            }
            std::thread::yield_now();
        }

        let (_session2, consent2) = establish_with_ticket(
            &addr,
            &second,
            host_key,
            &host_static,
            &["view"],
            &ticket_hex,
        )
        .unwrap();
        assert!(
            !consent2.is_approved(),
            "the second device is refused on the spent ticket"
        );
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "neither device is prompted"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A session request whose JSON is malformed: the daemon denies in plain
    /// words that it cannot read the request, without a prompt.
    #[test]
    fn a_malformed_request_is_denied_in_plain_words() {
        let dir = testutil::temp_dir("fuzz-bad-request");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();

        // A standing grant so the controller reaches the request parser.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = fuzz_hello(&controller, false, HELLO_VERSION);
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack_bytes = crate::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let ack: HelloAck = serde_json::from_slice(&ack_bytes).unwrap();
        assert!(ack.is_ok(), "the hello is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(&host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .unwrap();
        // A request frame whose body is not a SessionRequest.
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(br#"{"scope": [oops]}"#);
        session.send(&message).unwrap();

        let consent = recv_consent(&mut session).unwrap();
        assert!(!consent.is_approved(), "the malformed request is denied");
        assert_eq!(
            ui.asked.load(Ordering::SeqCst),
            0,
            "the malformed request raises no prompt"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A request with a sixty-thousand-character name, inside the frame cap: the
    /// daemon handles it (trims and keeps it) and the session proceeds to consent.
    #[test]
    fn a_huge_request_name_within_the_frame_cap_is_handled() {
        let dir = testutil::temp_dir("fuzz-huge-name");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = fuzz_hello(&controller, false, HELLO_VERSION);
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack_bytes = crate::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let ack: HelloAck = serde_json::from_slice(&ack_bytes).unwrap();
        assert!(ack.is_ok(), "the hello is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(&host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .unwrap();
        let mut request = SessionRequest::new(&["view".to_string()]);
        request.name = Some("n".repeat(60_000));
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session.send(&message).unwrap();

        let consent = recv_consent(&mut session).unwrap();
        assert!(
            consent.is_approved(),
            "the huge name is handled and the session proceeds"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A garbage KIND_OBSERVED frame is skipped, then the request is read: the
    /// session proceeds to consent. The observed parser returns nothing on
    /// garbage and the loop simply moves on.
    #[test]
    fn a_garbage_observed_frame_is_skipped_and_the_request_is_read() {
        let dir = testutil::temp_dir("fuzz-garbage-observed");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(CountingUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui.clone(),
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = fuzz_hello(&controller, false, HELLO_VERSION);
        crate::protocol::write_bounded(
            &mut stream,
            &serde_json::to_vec(&hello).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let ack_bytes = crate::protocol::read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let ack: HelloAck = serde_json::from_slice(&ack_bytes).unwrap();
        assert!(ack.is_ok(), "the hello is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key)
                .with_remote_static_key(&host_static)
                .with_prologue_extra(stream.prologue_extra()),
            stream,
        )
        .unwrap();
        // A garbage observed frame, then a real request.
        let mut observed = vec![KIND_OBSERVED];
        observed.extend_from_slice(&[0x77u8; 40]);
        session.send(&observed).unwrap();
        let request = SessionRequest::new(&["view".to_string()]);
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session.send(&message).unwrap();

        let consent = recv_consent(&mut session).unwrap();
        assert!(
            consent.is_approved(),
            "the garbage observed frame is skipped"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39 step 6: the whole chain on loopback with real code. The
    /// phone pairs with the host by its QR and sends bundles carrying
    /// tickets - to client A, a known device the ticket binds, and to client
    /// B over a transfer QR, bound to nobody. Both import, connect on the
    /// ticket and view and type with no prompt on the host. Revoking the
    /// phone ends the live session; both sessions are over and neither comes
    /// back on a fresh ticket. The incoming switch then decides: off refuses
    /// everyone, on serves.
    #[test]
    fn the_whole_chain_runs_on_loopback_from_the_qr_to_the_revoke() {
        let dir = testutil::temp_dir("wallet-chain");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let client_a = Identity::generate();
        let client_b = Identity::generate();

        // The phone paired with the host by scanning its QR: a standing grant.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();

        // The phone's wallet holds the host, paired: the scan claimed it.
        let wallet_dir = testutil::temp_dir("wallet-chain-phone");
        let mut wallet = Wallet::open(&wallet_dir).unwrap();
        let book = InvitationBook::new();
        let invite_clock = FakeClock::new(0);
        let spec = IssueSpec {
            mode: Mode::Quick,
            display_name: "Studio PC".to_string(),
            hints: vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
            mesh_invite: None,
        };
        let invitation = book
            .issue(&host, &host_static, &invite_clock, &spec)
            .unwrap();
        wallet.add_from_invitation(&invitation).unwrap();
        wallet.mark_paired(host.device_id()).unwrap();

        // One bundle each: client A's ticket binds its device ID, client B's
        // transfer-QR ticket binds nobody.
        let mut ticket_id_a = [0u8; 16];
        ticket_id_a[0] = 71;
        let ticket_a = Ticket::issue(
            TicketId::from_bytes(ticket_id_a),
            &phone,
            *host.device_id(),
            view_and_control(),
            Some(*client_a.device_id()),
            SystemClock.now_unix_secs(),
            None,
        );
        let bundle_a = wallet
            .bundle(
                Selection::One(*host.device_id()),
                vec![Some(ticket_a.signed_bytes().to_vec())],
                &phone,
                &SystemClock,
            )
            .unwrap();

        let mut ticket_id_b = [0u8; 16];
        ticket_id_b[0] = 72;
        let ticket_b = Ticket::issue(
            TicketId::from_bytes(ticket_id_b),
            &phone,
            *host.device_id(),
            view_and_control(),
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let bundle_b = wallet
            .bundle(
                Selection::One(*host.device_id()),
                vec![Some(ticket_b.signed_bytes().to_vec())],
                &phone,
                &SystemClock,
            )
            .unwrap();

        // Both clients import the bundle: the host is listed as ready.
        let dir_a = testutil::temp_dir("wallet-chain-client-a");
        let mut computers_a = Computers::open(&dir_a).unwrap();
        let summary_a = import(bundle_a.signed_bytes(), &mut computers_a, &SystemClock).unwrap();
        assert_eq!(summary_a.ready(), 1);

        let dir_b = testutil::temp_dir("wallet-chain-client-b");
        let mut computers_b = Computers::open(&dir_b).unwrap();
        let qr = bundle_b.qr_text().expect("the bundle fits a QR");
        let summary_b = import_qr_text(&qr, &mut computers_b, &SystemClock).unwrap();
        assert_eq!(summary_b.ready(), 1);

        // The hub serves both on their tickets with no prompt: a UI that
        // would deny if asked. The notifier records every session that starts
        // and ends, so the test waits on a signal, never sleeps.
        let (tx, rx) = mpsc::channel();
        let (ann_tx, ann_rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        hub.set_notifier(Arc::new(RecordingNotifier {
            tx: ann_tx,
            shown: true,
        }));

        // Client A, the known device: connects on its ticket, views and types
        // with no prompt, then ends its own session.
        let (mut session_a, consent_a) = establish_with_ticket(
            &addr,
            &client_a,
            host_key,
            &host_static,
            &["view", "control"],
            &hex_encode(ticket_a.signed_bytes()),
        )
        .unwrap();
        assert!(consent_a.is_approved(), "{consent_a:?}");
        assert_eq!(
            consent_a.granted,
            vec!["view".to_string(), "control".to_string()]
        );
        send_input(&mut session_a, &InputEvent::PointerMove { x: 5, y: 6 });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            InputEvent::PointerMove { x: 5, y: 6 }
        );
        assert!(matches!(
            ann_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Announcement::Started(_, SessionMode::Controlling)
        ));
        let _ = session_a.close();
        assert_eq!(
            ann_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Announcement::Ended("Road laptop".to_string())
        );

        // Client B, the transfer QR: its session is the live one; it views
        // and types too.
        let (mut session_b, consent_b) = establish_with_ticket(
            &addr,
            &client_b,
            host_key,
            &host_static,
            &["view", "control"],
            &hex_encode(ticket_b.signed_bytes()),
        )
        .unwrap();
        assert!(consent_b.is_approved(), "{consent_b:?}");
        assert_eq!(
            consent_b.granted,
            vec!["view".to_string(), "control".to_string()]
        );
        send_input(&mut session_b, &InputEvent::PointerMove { x: 9, y: 9 });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            InputEvent::PointerMove { x: 9, y: 9 }
        );
        assert!(matches!(
            ann_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Announcement::Started(_, SessionMode::Controlling)
        ));

        // Revoking the phone ends the live session: both sessions are over.
        hub.revoke_phone(*phone.device_id()).unwrap();
        let mut buffer = Vec::new();
        assert!(matches!(
            session_b.recv(&mut buffer),
            Err(TransportError::Closed)
        ));
        assert_eq!(
            ann_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Announcement::Ended("Road laptop".to_string())
        );

        // Neither comes back on a fresh ticket: the revoked phone holds no
        // standing grant to carry it.
        let mut ticket_id_c = [0u8; 16];
        ticket_id_c[0] = 73;
        let ticket_c = Ticket::issue(
            TicketId::from_bytes(ticket_id_c),
            &phone,
            *host.device_id(),
            view_and_control(),
            Some(*client_a.device_id()),
            SystemClock.now_unix_secs(),
            None,
        );
        let (_, consent_c) = establish_with_ticket(
            &addr,
            &client_a,
            host_key,
            &host_static,
            &["view", "control"],
            &hex_encode(ticket_c.signed_bytes()),
        )
        .unwrap();
        assert!(!consent_c.is_approved());
        assert!(
            consent_c
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("standing grant")),
            "{consent_c:?}"
        );

        let mut ticket_id_d = [0u8; 16];
        ticket_id_d[0] = 74;
        let ticket_d = Ticket::issue(
            TicketId::from_bytes(ticket_id_d),
            &phone,
            *host.device_id(),
            view_and_control(),
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let (_, consent_d) = establish_with_ticket(
            &addr,
            &client_b,
            host_key,
            &host_static,
            &["view", "control"],
            &hex_encode(ticket_d.signed_bytes()),
        )
        .unwrap();
        assert!(!consent_d.is_approved());
        assert!(
            consent_d
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("standing grant")),
            "{consent_d:?}"
        );

        // The phone pairs again, and the revoked clients come back by the
        // host's own QR; the incoming switch then decides who gets in.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *client_a.device_id(),
                "Road laptop",
                view_and_control(),
                None,
                None,
            )
            .unwrap();
        std::fs::write(
            dir.join("machine.json"),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        use std::io::Read;
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(client_a.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "the granted device gets no byte back while incoming is off"
        );

        // On: the standing grant serves at once, no re-pairing needed.
        std::fs::write(
            dir.join("machine.json"),
            br#"{"version":1,"display_name":"x","incoming_enabled":true,"theme":"system"}"#,
        )
        .unwrap();
        let (mut session_e, consent_e) = establish(
            &addr,
            &client_a,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent_e.is_approved(), "{consent_e:?}");

        let _ = session_e.close();
        hub.stop();
        testutil::cleanup(&dir);
        testutil::cleanup(&wallet_dir);
        testutil::cleanup(&dir_a);
        testutil::cleanup(&dir_b);
    }

    /// The real controller flow against the real daemon: a ticket in
    /// [`ClientOptions`], the controller's own name, and a plain dial. The
    /// client's hello says it brings a ticket; the signed ticket is the first
    /// message inside the encrypted session (issue #39 step 2).
    fn establish_with_core_client(
        addr: &SocketAddr,
        controller: &Identity,
        host_device: DeviceId,
        host_public: [u8; 32],
        host_static: [u8; 32],
        ticket: Option<Vec<u8>>,
        self_name: &str,
    ) -> Result<Established, String> {
        let client_dir = testutil::temp_dir("core-client-list");
        let mut computers = Computers::open(&client_dir).unwrap();
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();
        computers
            .add_route(&host_device, &addr.to_string())
            .unwrap();
        let established = establish_with_dial(
            &mut computers,
            controller,
            &StaticKeys::generate(),
            ClientOptions {
                name: "Road".to_string(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket,
                self_name: self_name.to_string(),
                mesh_join: None,
                meeting: Vec::new(),
            },
            &mut |_| {},
            std::sync::Arc::new(|addr: SocketAddr| Ok(Link::tcp(TcpStream::connect(addr)?))),
        )
        .map_err(|error| error.to_string());
        testutil::cleanup(&client_dir);
        established
    }

    #[test]
    fn the_real_client_presents_a_ticket_for_this_device() {
        // Issue #39 step 2: the real client with a ticket (no client field:
        // the grant is for the presenting device) is served without the
        // prompt. The ticket asks for every scope a QR can give; a view-only
        // phone narrows it to what it holds, so the client gets exactly view.
        let dir = testutil::temp_dir("core-client-ticket");
        let host = Identity::generate();
        let host_device = *host.device_id();
        let host_public = *host.public_key().as_bytes();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_device,
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 51;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            host_device,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
            None,
            SystemClock.now_unix_secs(),
            None,
        );

        let (tx, _rx) = mpsc::channel();
        // A UI that would deny if asked: the ticket must skip it.
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut established = establish_with_core_client(
            &addr,
            &controller,
            host_device,
            host_public,
            host_static,
            Some(ticket.signed_bytes().to_vec()),
            "Road laptop",
        )
        .unwrap();
        assert_eq!(established.granted, vec!["view".to_string()]);
        assert!(!established.control);
        assert!(!established.clipboard);

        let _ = established.session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39: a view-only phone passes its grant on. The ticket asks for
    /// every scope a QR can give; the client gets the intersection - view -
    /// and an input event is refused, never applied.
    #[test]
    fn a_view_only_phone_passes_on_what_it_has() {
        let dir = testutil::temp_dir("view-only-pass");
        let host = Identity::generate();
        let host_device = *host.device_id();
        let host_public = *host.public_key().as_bytes();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_device,
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 53;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            host_device,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
            None,
            SystemClock.now_unix_secs(),
            None,
        );

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        // A UI that would deny if asked: the standing grant must skip it.
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            sink,
        );

        let mut established = establish_with_core_client(
            &addr,
            &controller,
            host_device,
            host_public,
            host_static,
            Some(ticket.signed_bytes().to_vec()),
            "Road laptop",
        )
        .unwrap();
        assert_eq!(established.granted, vec!["view".to_string()]);
        assert!(!established.control);
        assert!(!established.clipboard);

        // Input under view only is refused: the host drops it, never applies.
        send_input(
            &mut established.session,
            &InputEvent::Button {
                button: MouseButton::Left,
                down: true,
            },
        );
        assert!(
            rx.recv_timeout(Duration::from_secs(1)).is_err(),
            "a view-only session must drop input"
        );

        let _ = established.session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39: a phone holding view, control and clipboard passes all three
    /// on; the client gets exactly these three and input is applied.
    #[test]
    fn a_phone_with_every_scope_passes_them_all_on() {
        let dir = testutil::temp_dir("all-scope-pass");
        let host = Identity::generate();
        let host_device = *host.device_id();
        let host_public = *host.public_key().as_bytes();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_device,
                *phone.device_id(),
                "Phone",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 54;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            host_device,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
            None,
            SystemClock.now_unix_secs(),
            None,
        );

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            sink,
        );

        let mut established = establish_with_core_client(
            &addr,
            &controller,
            host_device,
            host_public,
            host_static,
            Some(ticket.signed_bytes().to_vec()),
            "Road laptop",
        )
        .unwrap();
        assert_eq!(
            established.granted,
            vec![
                "view".to_string(),
                "control".to_string(),
                "clipboard".to_string()
            ]
        );
        assert!(established.control);
        assert!(established.clipboard);

        // Input under control is applied.
        let event = InputEvent::PointerMove { x: 5, y: 6 };
        send_input(&mut established.session, &event);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), event);

        let _ = established.session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #39 step 4: the grant a QR claim writes carries clipboard, so a
    /// session pastes right after pairing. Text copied on the host desktop
    /// reaches the controller over that same session, on a private Xvfb.
    #[cfg(unix)]
    #[test]
    fn a_qr_claim_session_pastes_the_hosts_copy() {
        use rhydesk_core::protocol::{
            clipboard_message, clipboard_payload, message_kind, KIND_CLIPBOARD,
        };
        use rhydesk_session::{
            xvfb::{x_access, Xvfb},
            ClipboardGrant, SessionClipboard,
        };

        let _access = x_access();
        let Some(host_xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };

        let dir = testutil::temp_dir("qr-claim-clipboard");
        let host = Identity::generate();
        let host_device = *host.device_id();
        let host_public = *host.public_key().as_bytes();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let controller = Identity::generate();

        // What a QR claim writes (rhydesk-cli's claim_scope): view, control and
        // clipboard, all three, because the invitation carries them.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_device,
                *phone.device_id(),
                "Phone",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 55;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            host_device,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]),
            None,
            SystemClock.now_unix_secs(),
            None,
        );

        let (tx, rx) = mpsc::channel();
        let (sink_tx, _sink_rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx: sink_tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        // The host's clipboard worker owns a private display, as an end-to-end
        // test does (issue #20).
        let hub = DaemonHub::new_with_clock(
            host.clone(),
            StaticKeys::from_secret_bytes(*host_keys.secret()),
            dir.clone(),
            Arc::new(SystemClock),
        )
        .with_display(Some(host_xvfb.display.clone()));
        let listener = DaemonHub::bind(0).unwrap();
        let mut addr = listener.local_addr().unwrap();
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        let thread_hub = hub.clone();
        std::thread::spawn(move || {
            let _ = thread_hub.run(listener, ui, Arc::new(NullFrameSource), sink);
        });

        let established = establish_with_core_client(
            &addr,
            &controller,
            host_device,
            host_public,
            host_static,
            Some(ticket.signed_bytes().to_vec()),
            "Road laptop",
        )
        .unwrap();
        assert!(
            established.granted.contains(&"clipboard".to_string()),
            "a QR claim must grant clipboard: {:?}",
            established.granted
        );
        assert!(established.clipboard, "the session must report clipboard");

        // The controller's side of the session: one thread reads what the host
        // sends until a clipboard message arrives, then hands the session back.
        let Established { session, .. } = established;
        let reader = std::thread::spawn(move || {
            let mut session = session;
            let mut buffer = Vec::new();
            let give_up = Instant::now() + Duration::from_secs(20);
            loop {
                if session.recv(&mut buffer).is_err() {
                    // A quiet moment ends a read, not the session: the app
                    // goes on listening too.
                    if Instant::now() >= give_up {
                        return session;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                if matches!(message_kind(&buffer), Ok(KIND_CLIPBOARD)) {
                    if let Ok(payload) = clipboard_payload(&buffer) {
                        let _ = tx.send(payload.text.to_string());
                        return session;
                    }
                }
            }
        });

        // Copy on the host desktop and wait for the text to arrive. The worker
        // seeds what the session found on its first pass, so every attempt
        // copies different text - a repeat of the seed is never a change - and
        // the deadline bounds the whole wait.
        let mut host_clip =
            SessionClipboard::new(Some(&host_xvfb.display), ClipboardGrant::Granted);
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut attempt = 0;
        let received = loop {
            attempt += 1;
            let text = format!("copied after pairing #{attempt} ✓");
            host_clip.set_text(&text).expect("the host copies");
            // Keep the host's clipboard serving its selection request while the
            // session's worker reads it (issue #20's end-to-end test does the
            // same on both sides).
            // A program that holds a selection answers whenever it is asked:
            // answering only once per round missed the worker's request for as
            // long as both kept the same rhythm.
            let round = Instant::now() + Duration::from_millis(300);
            let answer = loop {
                let _ = host_clip.get_text();
                match rx.recv_timeout(Duration::from_millis(5)) {
                    Err(_) if Instant::now() < round => {}
                    answer => break answer,
                }
            };
            match answer {
                Ok(received) => break received,
                Err(_) => assert!(
                    Instant::now() < deadline,
                    "the host's copy did not reach the controller"
                ),
            }
        };
        assert!(
            received.starts_with("copied after pairing #"),
            "the controller pasted other text: {received:?}"
        );

        let mut session = reader.join().expect("the reader thread ends");

        // The other way (issue #39 step 4: both directions): text the
        // controller copied arrives on the host's desktop, where the session's
        // worker puts it on the clipboard.
        let reply = "copied on the controller";
        session
            .send(&clipboard_message(reply).expect("the text fits"))
            .expect("the controller copies");
        let deadline = Instant::now() + Duration::from_secs(20);
        let pasted = loop {
            let text = host_clip
                .get_text()
                .expect("the host clipboard answers")
                .unwrap_or_default();
            if text == reply {
                break text;
            }
            assert!(
                Instant::now() < deadline,
                "the controller's copy did not reach the host: {text:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(pasted, reply, "the host pasted other text");

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_real_client_presents_a_transfer_ticket() {
        // Issue #39: a ticket the phone made for another device transfers its
        // grant to that device. The real client presents it as the target and
        // is served without the prompt; the phone's own grant stays.
        let dir = testutil::temp_dir("core-client-transfer");
        let host = Identity::generate();
        let host_device = *host.device_id();
        let host_public = *host.public_key().as_bytes();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let phone = Identity::generate();
        let target = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_device,
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 52;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            host_device,
            ScopeFlags::VIEW,
            Some(*target.device_id()),
            SystemClock.now_unix_secs(),
            None,
        );

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("the host asked")));
        let (hub, addr) = spawn_hub(
            &dir,
            host.clone(),
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        let mut established = establish_with_core_client(
            &addr,
            &target,
            host_device,
            host_public,
            host_static,
            Some(ticket.signed_bytes().to_vec()),
            "Transferred laptop",
        )
        .unwrap();
        assert!(established.granted.contains(&"view".to_string()));

        // The grant went to the target, passed on by the phone; the phone's
        // own grant is untouched.
        let access = Access::open(&dir).unwrap();
        let grant = access.get(target.device_id()).unwrap();
        assert!(grant.is_standing());
        assert_eq!(grant.via(), Some(*phone.device_id()));
        assert!(!access.get(phone.device_id()).unwrap().is_revoked());

        let _ = established.session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_ticket_for_another_host_is_refused() {
        // Issue #39: a ticket naming a different host does not open this one.
        let dir = testutil::temp_dir("ticket-wrong-host");
        let host = Identity::generate();
        let other_host = Identity::generate();
        let phone = Identity::generate();
        let presenter = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 13;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *other_host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let error = hub
            .accept_ticket(ticket.signed_bytes(), presenter.device_id(), "Road laptop")
            .expect_err("a ticket for another host is refused");
        assert!(matches!(error, TicketError::WrongHost));

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_phone_revokes_the_phone_and_every_grant_it_passed_on() {
        // Issue #39 step 5: revoking a phone revokes the phone, every grant
        // with via = it, and raises its ticket epoch so its unused tickets are
        // stale. Grants of other phones stay.
        let dir = testutil::temp_dir("revoke-phone");
        let host = Identity::generate();
        let phone = Identity::generate();
        let passed = Identity::generate();
        let other_phone = Identity::generate();

        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *passed.device_id(),
                "Passed laptop",
                ScopeFlags::VIEW,
                None,
                Some(*phone.device_id()),
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *other_phone.device_id(),
                "Other phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        hub.revoke_phone(*phone.device_id()).unwrap();

        let access = Access::open(&dir).unwrap();
        assert!(access.get(phone.device_id()).unwrap().is_revoked());
        assert!(access.get(passed.device_id()).unwrap().is_revoked());
        assert!(!access.get(other_phone.device_id()).unwrap().is_revoked());

        // The phone's own grant is revoked, so its ticket is refused; the
        // epoch also moved past it, so even a fresh ticket is stale. The
        // presenter is a stranger with no grant, so the refusal is the phone's
        // (NoStandingGrant), not the presenter's (ClientRevoked).
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 21;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs() - 10,
            None,
        );
        let stranger = Identity::generate();
        let error = hub
            .accept_ticket(ticket.signed_bytes(), stranger.device_id(), "Passed laptop")
            .expect_err("a revoked phone's ticket is refused");
        assert!(matches!(error, TicketError::NoStandingGrant));
        let epoch = TicketEpoch::open(&dir).unwrap();
        assert!(epoch.cutoff(phone.device_id()) > 0, "the epoch was raised");

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_all_raises_the_ticket_epoch_of_every_phone() {
        // Issue #39 step 4: "Revoke all" raises the ticket epoch of every
        // phone, so the tickets they issued before stay void when a phone is
        // paired again. Grants of every kind are revoked.
        let dir = testutil::temp_dir("revoke-all-epoch");
        let host = Identity::generate();
        let phone_a = Identity::generate();
        let phone_b = Identity::generate();
        let laptop = Identity::generate();

        let store = GrantStore::open(&dir).unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone_a.device_id(),
                "Phone A",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *phone_b.device_id(),
                "Phone B",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        store
            .issue_standing(
                *host.device_id(),
                *laptop.device_id(),
                "Laptop",
                ScopeFlags::VIEW,
                None,
                Some(*phone_a.device_id()),
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        hub.revoke_all().unwrap();

        let access = Access::open(&dir).unwrap();
        assert!(access.get(phone_a.device_id()).unwrap().is_revoked());
        assert!(access.get(phone_b.device_id()).unwrap().is_revoked());
        assert!(access.get(laptop.device_id()).unwrap().is_revoked());

        // Both phones' epochs rose past now.
        let epoch = TicketEpoch::open(&dir).unwrap();
        assert!(
            epoch.cutoff(phone_a.device_id()) > 0,
            "phone A's epoch rose"
        );
        assert!(
            epoch.cutoff(phone_b.device_id()) > 0,
            "phone B's epoch rose"
        );

        // Phone A is paired again with a fresh QR grant; a ticket it issued
        // before the revoke-all is still stale.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone_a.device_id(),
                "Phone A",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 61;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone_a,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs() - 10,
            None,
        );
        let error = hub
            .accept_ticket(ticket.signed_bytes(), phone_a.device_id(), "Phone A")
            .expect_err("a ticket before the revoke-all is stale");
        assert!(matches!(error, TicketError::Stale));

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A host with one phone that was paired by QR, and a ticket maker.
    fn ticket_host(name: &str) -> (std::path::PathBuf, DaemonHub, Identity, Identity) {
        let dir = testutil::temp_dir(name);
        let host = Identity::generate();
        let phone = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        (dir, hub, host, phone)
    }

    #[test]
    fn one_ticket_lets_in_one_of_twenty_devices_at_the_same_moment() {
        let (dir, hub, host, phone) = ticket_host("ticket-crowd");
        let ticket = Ticket::issue(
            TicketId::from_bytes([31; 16]),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs(),
            None,
        );
        let start = Arc::new(std::sync::Barrier::new(20));
        let tries: Vec<_> = (0..20)
            .map(|_| {
                let (hub, start) = (hub.clone(), Arc::clone(&start));
                let raw = ticket.signed_bytes().to_vec();
                std::thread::spawn(move || {
                    let device = *Identity::generate().device_id();
                    start.wait();
                    hub.accept_ticket(&raw, &device, "Laptop").is_ok()
                })
            })
            .collect();
        let let_in = tries.into_iter();
        assert_eq!(
            let_in.map(|t| t.join().unwrap()).filter(|ok| *ok).count(),
            1
        );
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_ticket_for_one_device_is_not_spent_by_another_nor_dated_ahead() {
        let (dir, hub, host, phone) = ticket_host("ticket-bound");
        let (meant, other) = (Identity::generate(), Identity::generate());
        let now = SystemClock.now_unix_secs();
        let ticket = |id: u8, issued| {
            Ticket::issue(
                TicketId::from_bytes([id; 16]),
                &phone,
                *host.device_id(),
                ScopeFlags::VIEW,
                Some(*meant.device_id()),
                issued,
                None,
            )
        };
        let bound = ticket(41, now);
        assert!(matches!(
            hub.accept_ticket(bound.signed_bytes(), other.device_id(), "Other"),
            Err(TicketError::WrongClient)
        ));
        let grant = hub
            .accept_ticket(bound.signed_bytes(), meant.device_id(), "\u{202e}\u{7}")
            .expect("the device it was made for still gets in");
        assert!(grant.subject_name().starts_with("Device "));
        let ahead = ticket(42, now + 3600);
        assert!(matches!(
            hub.accept_ticket(ahead.signed_bytes(), meant.device_id(), "Meant"),
            Err(TicketError::Expired)
        ));
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_revoked_client_cannot_come_back_with_an_old_ticket() {
        // Issue #39 step 5: a revoked client's old ticket is a replay; a new
        // ticket issued before the epoch is stale.
        let dir = testutil::temp_dir("revoke-client-ticket");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 23;
        let issued = SystemClock.now_unix_secs();
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            Some(*client.device_id()),
            issued,
            None,
        );
        hub.accept_ticket(ticket.signed_bytes(), client.device_id(), "Client")
            .expect("first ticket accepted");

        // Revoke the client; the same ticket is a replay.
        hub.revoke_client(*client.device_id()).unwrap();
        let replay = hub
            .accept_ticket(ticket.signed_bytes(), client.device_id(), "Client")
            .expect_err("the old ticket is a replay");
        assert!(matches!(replay, TicketError::Replay));

        // Nor does a brand-new ticket of a phone that may still pass on:
        // revoked means revoked, until the computer's own QR code is scanned.
        let mut new_id = [0u8; 16];
        new_id[0] = 24;
        let newer = Ticket::issue(
            TicketId::from_bytes(new_id),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            Some(*client.device_id()),
            issued + 1,
            None,
        );
        let refused = hub
            .accept_ticket(newer.signed_bytes(), client.device_id(), "Client")
            .expect_err("a ticket does not undo a revocation");
        assert!(matches!(refused, TicketError::ClientRevoked));

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn new_qr_raises_the_epoch_and_keeps_existing_grants() {
        // Issue #39 step 5: "new QR code ends open invitations and unused
        // tickets, not existing grants."
        let dir = testutil::temp_dir("new-qr");
        let host = Identity::generate();
        let phone = Identity::generate();
        let client = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *phone.device_id(),
                "Phone",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                *client.device_id(),
                "Client",
                ScopeFlags::VIEW,
                None,
                Some(*phone.device_id()),
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        hub.new_qr(*phone.device_id()).unwrap();

        // The existing grants are still live.
        let access = Access::open(&dir).unwrap();
        assert!(!access.get(phone.device_id()).unwrap().is_revoked());
        assert!(!access.get(client.device_id()).unwrap().is_revoked());

        // A ticket the phone issued before the new QR is stale.
        let mut ticket_id_bytes = [0u8; 16];
        ticket_id_bytes[0] = 25;
        let ticket = Ticket::issue(
            TicketId::from_bytes(ticket_id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::VIEW,
            None,
            SystemClock.now_unix_secs() - 10,
            None,
        );
        let error = hub
            .accept_ticket(ticket.signed_bytes(), client.device_id(), "Client")
            .expect_err("a ticket before the new QR is stale");
        assert!(matches!(error, TicketError::Stale));

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn incoming_off_refuses_every_connection_until_the_switch_is_on() {
        // Issue #39 step 3: online mode decides. With incoming connections off
        // nobody gets in, standing or not; the client reads the message, and it
        // works again the moment the switch is on, without pairing again.
        let dir = testutil::temp_dir("incoming-off");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                None,
            )
            .unwrap();
        std::fs::write(
            dir.join("machine.json"),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();

        let (tx, _rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );

        use std::io::Read;
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "the granted device gets no byte back while incoming is off"
        );

        // The switch on: the same standing grant serves at once, no re-pairing.
        std::fs::write(
            dir.join("machine.json"),
            br#"{"version":1,"display_name":"x","incoming_enabled":true,"theme":"system"}"#,
        )
        .unwrap();
        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn control_scope_applies_input() {
        let dir = testutil::temp_dir("control");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // Input under control is applied.
        let event = InputEvent::PointerMove { x: 5, y: 6 };
        send_input(&mut session, &event);
        let applied = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(applied, event);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoked_access_closes_the_live_session() {
        let dir = testutil::temp_dir("revoke-mid");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // Revoking while the session is live closes it at once.
        hub.revoke_now(controller_id);
        let mut buffer = Vec::new();
        let result = session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "revoking must close the live session, got {result:?}"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task dp1 step 7: revoking acts at once on the QUIC way too - the same
    /// close, on the link the session actually runs on.
    #[test]
    fn revoking_closes_the_live_session_over_quic() {
        let dir = testutil::temp_dir("revoke-mid-quic");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        let controller_keys = StaticKeys::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        // Paired: the host holds the controller's static key, so its knock
        // filter has the pair's key and the controller's knock passes.
        Computers::open(&dir)
            .unwrap()
            .add(PeerRecord::new(
                controller_id,
                *controller.public_key().as_bytes(),
                *controller_keys.public(),
                "Road laptop",
                "Road laptop",
                Platform::Linux,
            ))
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish_quic(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
            &controller_keys,
        )
        .unwrap();
        assert!(consent.is_approved());

        hub.revoke_now(controller_id);
        let mut buffer = Vec::new();
        let result = session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "revoking must close the live QUIC session, got {result:?}"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task dp1 step 7: Stop acts at once on the QUIC way too - the hub cut
    /// the live session, and the controller sees the close at once.
    #[test]
    fn stopping_closes_the_live_session_over_quic() {
        let dir = testutil::temp_dir("stop-mid-quic");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_keys = StaticKeys::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        // Paired: the host holds the controller's static key, so its knock
        // filter has the pair's key and the controller's knock passes.
        Computers::open(&dir)
            .unwrap()
            .add(PeerRecord::new(
                *controller.device_id(),
                *controller.public_key().as_bytes(),
                *controller_keys.public(),
                "Road laptop",
                "Road laptop",
                Platform::Linux,
            ))
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish_quic(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
            &controller_keys,
        )
        .unwrap();
        assert!(consent.is_approved());

        let started = Instant::now();
        hub.stop_active();
        let mut buffer = Vec::new();
        let result = session.recv(&mut buffer);
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "stopping must close the live QUIC session, got {result:?}"
        );
        assert!(
            elapsed < Duration::from_millis(300),
            "stopping took {elapsed:?}; the task bounds it at 300 ms"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn denied_consent_closes_the_session() {
        let dir = testutil::temp_dir("denied");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::denied("not approved")));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(!consent.is_approved());
        assert_eq!(consent.reason.as_deref(), Some("not approved"));

        // The denied session is closed.
        let mut buffer = Vec::new();
        assert!(matches!(
            session.recv(&mut buffer),
            Err(TransportError::Closed)
        ));

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A source that reports the keyframe requests the pump passes on
    /// (issue #17), through a channel so the test waits on a signal.
    struct KeyframeSource {
        tx: mpsc::Sender<()>,
    }

    impl FrameSource for KeyframeSource {
        fn try_frame(&self) -> Option<Frame> {
            None
        }

        fn request_keyframe(&self) {
            let _ = self.tx.send(());
        }
    }

    /// Issue #17: a viewer whose decoder lost a reference asks the host for a
    /// keyframe, and the pump passes that on to the source without ending the
    /// session.
    #[test]
    fn a_viewer_keyframe_request_reaches_the_source() {
        let dir = testutil::temp_dir("keyframe-request");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let (keyframe_tx, keyframe_rx) = mpsc::channel();
        let source = Arc::new(KeyframeSource { tx: keyframe_tx });
        let (input_tx, input_rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx: input_tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::clone(&source) as Arc<dyn FrameSource>,
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        session.send(&[KIND_KEYFRAME]).unwrap();
        assert!(
            keyframe_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the source was never asked for a keyframe"
        );

        // The session stays live: the request is not the end of it.
        let mut input = vec![KIND_INPUT];
        input.extend_from_slice(
            &serde_json::to_vec(&InputEvent::Text { text: "x".into() }).unwrap(),
        );
        session.send(&input).unwrap();
        assert!(
            input_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the session ended after a keyframe request"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_second_controller_is_refused_while_one_session_is_live() {
        let dir = testutil::temp_dir("one-controller");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());

        // A second controller is refused at hello while the first is live.
        let second = Identity::generate();
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(second.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "a second controller without a grant gets no byte back"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 1: a probe from one of the owner's devices (a live grant)
    /// is answered what a real connection is - the ack and the handshake - then
    /// closed. It records nothing, warns nobody, takes no slot and asks no
    /// consent.
    #[test]
    fn a_probe_from_a_granted_device_is_answered_and_records_nothing() {
        let dir = testutil::temp_dir("probe-silent");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: true,
        };
        writehello(&mut stream, &hello).unwrap();
        let ack = readack(&mut stream).unwrap();
        assert!(ack.is_ok(), "a probe from a granted device is acked");
        let mut session = connect(
            &controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            stream,
        )
        .unwrap();
        // The daemon closes right after the handshake: no consent follows.
        let mut buffer = Vec::new();
        assert!(
            session.recv(&mut buffer).is_err(),
            "the probe connection is closed after the handshake"
        );
        assert!(hub.attempts().is_empty(), "a probe records nothing");
        assert!(
            ui.warnings.lock().unwrap().is_empty(),
            "a probe warns nobody"
        );
        assert!(hub.active_device().is_none(), "a probe takes no slot");
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 1 the other way: the same granted device without the
    /// probe flag gets a real session - the one-controller slot is taken, and
    /// the consent the host decides lands.
    #[test]
    fn a_granted_device_without_the_probe_flag_gets_a_real_session() {
        let dir = testutil::temp_dir("probe-off-real");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved(), "the real session is consented");
        assert_eq!(
            hub.active_device(),
            Some(*controller.device_id()),
            "the real session takes the slot"
        );
        assert!(
            hub.attempts().is_empty(),
            "an approved session records no attempt"
        );
        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 1: a stranger who sets the probe flag has no live grant,
    /// so it is treated as a real attempt - refused, recorded with the probe
    /// mark, and the red warning rises.
    #[test]
    fn a_probe_from_a_stranger_is_a_real_attempt() {
        let dir = testutil::temp_dir("probe-stranger");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let stranger = Identity::generate();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(stranger.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: true,
        };
        writehello(&mut stream, &hello).unwrap();
        // Task rz2 step 5: a stranger gets no byte back — the connection
        // closes in silence while the owner still sees the attempt.
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "a stranger is refused even with the probe flag, in silence"
        );

        let attempts = hub.attempts();
        assert_eq!(attempts.len(), 1, "the stranger's probe is recorded");
        assert!(
            attempts[0].probe,
            "the recorded attempt carries the probe mark"
        );
        assert_eq!(
            ui.warnings.lock().unwrap().len(),
            1,
            "the stranger raises the red warning"
        );
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task rz2 step 5: a stranger without a paired key or a valid code gets
    /// no byte back on the daemon port — the connection closes in silence,
    /// while the owner still sees the attempt and its red warning.
    #[test]
    fn a_stranger_without_a_grant_gets_no_byte_back_on_the_daemon_port() {
        let dir = testutil::temp_dir("stranger-silent");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let stranger = Identity::generate();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        use std::io::Read;
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(stranger.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(got, 0, "the stranger gets no byte back");

        let attempts = hub.attempts();
        assert_eq!(attempts.len(), 1, "the stranger's attempt is recorded");
        assert_eq!(
            ui.warnings.lock().unwrap().len(),
            1,
            "the owner still sees the red warning"
        );
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 2: one of the owner's devices really trying to connect
    /// while another is connected. The handshake proved its key, so the host
    /// shows the calm line, not the red warning. "Let it in" ends the running
    /// session and serves the newcomer.
    #[test]
    fn an_owner_device_connecting_too_gets_the_calm_line_not_the_red_warning() {
        let dir = testutil::temp_dir("replace-let-in");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let first = Identity::generate();
        let second = Identity::generate();
        for device in [&first, &second] {
            GrantStore::open(&dir)
                .unwrap()
                .issue(
                    *host.device_id(),
                    *device.device_id(),
                    "Office PC",
                    view_and_control(),
                    None,
                )
                .unwrap();
        }

        let mut ui = FixedHostUi::new(ConsentDecision::approved(view_and_control()));
        ui.replace = ReplaceDecision::LetItIn;
        let ui = Arc::new(ui);
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &first,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        assert_eq!(hub.active_device(), Some(*first.device_id()));

        // The second owner device connects while the first is live.
        let (mut second_session, second_consent) = establish(
            &addr,
            &second,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(
            second_consent.is_approved(),
            "Let it in serves the newcomer"
        );
        assert_eq!(
            ui.replaces.lock().unwrap().len(),
            1,
            "the calm line was raised once"
        );
        assert!(
            ui.warnings.lock().unwrap().is_empty(),
            "the calm line replaces the red warning"
        );
        assert_eq!(
            hub.active_device(),
            Some(*second.device_id()),
            "the newcomer took the slot"
        );
        let _ = session.close();
        let _ = second_session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 2: "Dismiss" keeps the running session and turns the
    /// newcomer away. The attempt is recorded, the red warning is not raised -
    /// the owner answered the calm line.
    #[test]
    fn dismissing_the_calm_line_keeps_the_running_session() {
        let dir = testutil::temp_dir("replace-dismiss");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let first = Identity::generate();
        let second = Identity::generate();
        for device in [&first, &second] {
            GrantStore::open(&dir)
                .unwrap()
                .issue(
                    *host.device_id(),
                    *device.device_id(),
                    "Office PC",
                    view_and_control(),
                    None,
                )
                .unwrap();
        }

        let mut ui = FixedHostUi::new(ConsentDecision::approved(view_and_control()));
        ui.replace = ReplaceDecision::Dismiss;
        let ui = Arc::new(ui);
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &first,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The second owner device connects; the host dismisses the calm line.
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(second.public_key().as_bytes()),
            ticket: false,
            name: Some("Office PC".to_string()),
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let ack = readack(&mut stream).unwrap();
        assert!(ack.is_ok(), "the owner's device is acked, then turned away");
        let mut second_session = connect(
            &second,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key).with_remote_static_key(host_keys.public()),
            stream,
        )
        .unwrap();
        let second_consent = recv_consent(&mut second_session).unwrap();
        assert!(
            !second_consent.is_approved(),
            "Dismiss turns the newcomer away"
        );
        assert_eq!(
            ui.replaces.lock().unwrap().len(),
            1,
            "the calm line was raised once"
        );
        assert!(
            ui.warnings.lock().unwrap().is_empty(),
            "the owner answered, so no red warning"
        );
        assert_eq!(
            hub.active_device(),
            Some(*first.device_id()),
            "the running session was kept"
        );
        let attempts = hub.attempts();
        assert_eq!(attempts.len(), 1, "the dismissed attempt is recorded");
        assert_eq!(attempts[0].reason, AttemptReason::Busy);
        let _ = session.close();
        let _ = second_session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 2: without the proof - a stranger with no live grant -
    /// the calm line does not appear and the red warning stays.
    #[test]
    fn a_stranger_with_no_grant_gets_the_red_warning_while_one_session_is_live() {
        let dir = testutil::temp_dir("replace-stranger-red");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let first = Identity::generate();
        let stranger = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *first.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui.clone() as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &first,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(stranger.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        // Task rz2 step 5: the busy answer is for a device with a live grant;
        // a stranger without one gets silence — the connection closes.
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "a stranger gets no byte back while one session is live"
        );
        assert_eq!(
            ui.replaces.lock().unwrap().len(),
            0,
            "a stranger gets no calm line"
        );
        assert_eq!(
            ui.warnings.lock().unwrap().len(),
            1,
            "the stranger stays red"
        );
        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 1: twenty controllers connect at once while one session
    /// is live - exactly one is in, the other nineteen read "Somebody is
    /// already connected", and the running session loses no frame and no key
    /// press. The nineteen refusals land in the attempt log, counted.
    #[test]
    fn twenty_simultaneous_connections_admit_exactly_one_and_refuse_the_rest() {
        let dir = testutil::temp_dir("storm");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();

        // One controller gets in with a grant; nineteen strangers hold none, so
        // each is refused the busy one while the controller is connected.
        let controller = Identity::generate();
        let controllers: Vec<Identity> = (0..19).map(|_| Identity::generate()).collect();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let (input_tx, input_rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx: input_tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let queue = Arc::new(FrameQueue::new());
        let host_static = *host_keys.public();
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::clone(&queue) as Arc<dyn FrameSource>,
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            &host_static,
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // Nineteen connections at once, each refused in silence (task rz2
        // step 5): the connection closes with no byte back.
        let handles: Vec<_> = controllers
            .into_iter()
            .map(|identity| {
                std::thread::spawn(move || {
                    establish(&addr, &identity, host_key, &host_static, &["view"])
                })
            })
            .collect();
        for handle in handles {
            match handle.join().unwrap() {
                Err(_) => {}
                Ok(_) => panic!("exactly one controller is admitted"),
            }
        }

        // The running session loses no frame and no key press: a frame pushed
        // during the storm streams, and input is applied.
        let pushed = Frame::with_codec(CODEC_VP9, 1, 100, 64, 64, vec![0xAB; 16]);
        queue.push(pushed.clone());
        let mut assembler = FrameAssembler::new();
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut received = None;
        while received.is_none() {
            assert!(
                Instant::now() < deadline,
                "the frame did not arrive within the deadline"
            );
            // The refused visitors' red warnings ride the same session
            // (issue #40 step 4); only frames are fed to the assembler.
            if session.recv(&mut buffer).is_ok() && buffer.first() == Some(&KIND_FRAME) {
                received = assembler.feed(&buffer).unwrap();
            }
        }
        assert_eq!(received, Some(pushed));

        send_input(&mut session, &InputEvent::PointerMove { x: 5, y: 6 });
        assert!(
            input_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the running session keeps applying input"
        );

        // The nineteen refusals all arrive from this computer's loopback on one
        // day, so task rz2b step 2 keeps one record line for them (the warning
        // gate folds the rest); every refusal is a busy attempt.
        let attempts = hub.attempts();
        assert_eq!(attempts.len(), 1, "one line per address per day");
        assert!(
            attempts
                .iter()
                .all(|entry| entry.reason == AttemptReason::Busy),
            "every refusal is a busy attempt"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// A controller dials all of the host's addresses at once: the slower ones
    /// arrive while the first is served. That is the owner's own laptop, not
    /// somebody else; a stranger at the same moment still raises the warning.
    #[test]
    fn a_second_route_of_the_connected_device_raises_no_warning() {
        let dir = testutil::temp_dir("second-route");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let seen = Arc::clone(&ui);
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );
        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());

        // The second route is refused, or answered with a denial: silently.
        let second = establish(&addr, &controller, host_key, host_keys.public(), &["view"]);
        assert!(second.map_or(true, |(_, consent)| !consent.is_approved()));
        assert!(hub.attempts().is_empty());
        assert!(seen.warnings.lock().unwrap().is_empty());
        assert_eq!(hub.active_device(), Some(*controller.device_id()));

        let stranger = Identity::generate();
        assert!(establish(&addr, &stranger, host_key, host_keys.public(), &["view"]).is_err());
        assert_eq!(seen.warnings.lock().unwrap().len(), 1);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 1: the same device reconnecting after a broken line
    /// replaces its own dead session within five seconds, with no warning and
    /// no busy refusal - the replacement is silent.
    #[test]
    fn the_same_device_replaces_its_own_dead_session_within_five_seconds_no_warning() {
        let dir = testutil::temp_dir("replace");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        let (session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());
        // The line breaks: the peer's stream closes.
        drop(session);

        // The device reconnects at once - well within five seconds on the
        // hub's clock - and takes its own dead session's place. The loop ends
        // as soon as the replacement lands; the deadline only bounds a bug.
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut session, consent) = loop {
            match establish(&addr, &controller, host_key, host_keys.public(), &["view"]) {
                Ok(pair) => break pair,
                Err(_) => {
                    assert!(
                        Instant::now() < deadline,
                        "the same device did not replace its dead session within five seconds"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        assert!(consent.is_approved());

        // No warning, no busy refusal: a same-device replacement records no
        // attempt at all.
        assert!(
            hub.attempts().is_empty(),
            "a same-device replacement is silent, not an attempt"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: a refused second visitor raises the host's red
    /// warning - who tried, from where, from what place, and why - on the host's
    /// screen, while the running session keeps running.
    #[test]
    fn a_refused_visitor_raises_the_hosts_red_warning_with_its_place_and_reason() {
        let dir = testutil::temp_dir("warning-host");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let stranger = Identity::generate();

        // The controller holds a grant and is the connected session; the
        // stranger holds none, so it is refused the busy one and the warning
        // knows no device.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            Arc::clone(&ui) as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The stranger is refused before the handshake: silence, no byte back.
        use std::io::Read;
        let mut stranger_stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stranger_stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let stranger_hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(stranger.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stranger_stream, &stranger_hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stranger_stream.read(&mut buf).unwrap();
        assert_eq!(got, 0, "the stranger gets no byte back");

        let warnings = ui.warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1, "one warning per refused visitor");
        let warning = &warnings[0];
        assert_eq!(warning.reason, "somebody is already connected");
        // qr4b step 2: the hello runs before the handshake, so even a granted
        // device's key is a claim: the warning shows no known name and carries
        // no device ID.
        assert!(!warning.known, "a hello claim is not proof");
        assert_eq!(
            warning.who, "Unknown device",
            "the stranger claimed no name"
        );
        assert_eq!(
            warning.place, "on your own network",
            "a loopback peer is on the user's own network"
        );
        assert!(
            warning.address.starts_with("127.0.0.1:"),
            "the warning shows the address as the host sees it"
        );
        assert_eq!(
            warning.device, None,
            "an unproven device ID rides no warning"
        );
        assert_eq!(warning.more, 0, "nothing was folded into the first warning");

        // The running session is untouched by the warning.
        assert_eq!(hub.active_device(), Some(*controller.device_id()));

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// qr4b step 2: a hello whose key belongs to a granted device, sent by a
    /// stranger holding no private key, is a claim. The warning names it as
    /// unverified - "says it is Dad's phone (not verified)" - and carries no
    /// device ID, because the handshake never proved the key.
    #[test]
    fn a_hello_claiming_a_known_device_is_an_unverified_claim() {
        let dir = testutil::temp_dir("warning-claim");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let claimant = Identity::generate();

        // The claimant is a stranger holding a copied public key and no grant of
        // its own; the controller holds one and is the connected session.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            Arc::clone(&ui) as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The claimant sends the granted device's public key and its name, then
        // vanishes: no handshake, no proof.
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(claimant.public_key().as_bytes()),
            ticket: false,
            name: Some("Dad's phone".to_string()),
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(
            got, 0,
            "a stranger claiming a known device gets no byte back"
        );

        let warnings = ui.warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1, "one warning per refused visitor");
        let warning = &warnings[0];
        assert!(!warning.known, "a hello claim is not proof");
        assert_eq!(
            warning.who, "says it is Dad's phone (not verified)",
            "the claim is named as a claim"
        );
        assert_eq!(
            warning.device, None,
            "an unproven device ID rides no warning"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// 24 December 2026: automatic tests on the host itself dialled its rhYdesk
    /// 302 times in four hours, and the owner saw the red warning each time.
    #[test]
    fn the_computer_never_warns_about_itself_but_keeps_the_record() {
        let dir = testutil::temp_dir("warn-self");
        let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir.clone());
        let warned = |peer: &str| {
            let ui = FixedHostUi::new(ConsentDecision::denied("nobody asked"));
            let attempt = Attempt {
                time: hub.now(),
                peer: peer.to_string(),
                device: None,
                name: None,
                claimed: None,
                reason: AttemptReason::Busy,
                probe: false,
            };
            let gate = hub.record_attempt(&attempt);
            hub.raise_warning(&attempt, gate, &ui);
            let warned = !ui.warnings.lock().unwrap().is_empty();
            warned
        };
        assert!(!warned("127.0.0.1:50646"), "this computer is nobody else");
        assert!(warned("127.0.0.1:0"), "a mesh visitor");
        // Task rz2b step 2: a stranger from the internet is quiet - kept in the
        // record, nothing on the owner's screen.
        assert!(
            !warned("203.0.113.9:51234"),
            "an internet stranger is quiet"
        );
        assert_eq!(hub.attempts().len(), 3, "all three stay in the record");
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_program_on_this_computer_is_not_somebody_else() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert!(is_this_computer(at("127.0.0.1:50646")));
        assert!(is_this_computer(at("[::1]:50646")));
        assert!(is_this_computer(SocketAddr::from((lan_ipv4(), 50646))));
        assert!(!is_this_computer(at("127.0.0.1:0")), "a mesh visitor");
        assert!(!is_this_computer(at("203.0.113.9:51234")));
    }

    /// The machine's outbound IPv4, as the kernel would route it: a UDP
    /// connect sets the destination without sending a packet, so local_addr
    /// names the interface a real peer would arrive on. A network namespace
    /// (the port proof, task qr4d step 3) has no default route, so the
    /// 10.255.255.255 trick fails there; the namespace's own LAN address
    /// stands in.
    fn lan_ipv4() -> std::net::Ipv4Addr {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if socket.connect("10.255.255.255:1").is_err() {
            let _ = socket.connect("10.0.0.1:1");
        }
        match socket.local_addr().unwrap().ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => unreachable!("the outbound route is IPv4"),
        }
    }

    /// Issue #40 step 4: an address the owner blocked from the red warning is
    /// refused at hello, before the handshake, for its twenty-four hours. The
    /// IP is the key, so the port the warning printed never matters. qr4b step
    /// 1: the address is a real one, not the loopback sentinel - a loopback
    /// address is never blocked, because that would lock out rhY's own devices.
    #[test]
    fn a_blocked_address_is_refused_at_hello_before_the_handshake() {
        let dir = testutil::temp_dir("blocked-hello");
        let host = Identity::generate();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            Arc::clone(&ui) as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        // The warning's "Block this address" on the machine's own LAN address:
        // the port the warning printed is dropped.
        let lan = lan_ipv4();
        hub.block_ip(&lan.to_string());
        let lan_addr = SocketAddr::from((lan, addr.port()));

        use std::io::Read;
        let mut stream = Link::tcp(TcpStream::connect(lan_addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(got, 0, "a blocked address gets no byte back");

        let attempts = hub.attempts();
        assert_eq!(attempts.len(), 1, "the block is one attempt");
        assert_eq!(attempts[0].reason, AttemptReason::Blocked);
        assert!(
            attempts[0].peer.starts_with(&lan.to_string()),
            "the attempt names the peer the host sees, port and all"
        );

        let warnings = ui.warnings.lock().unwrap().clone();
        assert!(
            warnings.is_empty(),
            "qr4b step 3: a blocked address is recorded but raises no warning - \
             the owner already answered it"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// qr4b step 1: a mesh visitor arrives as 127.0.0.1 with port 0, so its
    /// block is by device ID, checked after the handshake proved the key: the
    /// blocked visitor is refused while another mesh visitor still gets in, and
    /// block_ip on the sentinel changes nothing.
    #[test]
    fn a_mesh_visitor_whose_device_is_blocked_is_refused_while_another_gets_in() {
        let dir = testutil::temp_dir("mesh-device-block");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let blocked_visitor = Identity::generate();
        let free_visitor = Identity::generate();

        // Both hold grants, so the refusal is the device block, never a grant
        // reason.
        for identity in [&blocked_visitor, &free_visitor] {
            GrantStore::open(&dir)
                .unwrap()
                .issue(
                    *host.device_id(),
                    *identity.device_id(),
                    "Phone",
                    view_and_control(),
                    None,
                )
                .unwrap();
        }

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            Arc::clone(&ui) as Arc<dyn HostUi>,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        // The owner pressed "Block this device" on the blocked visitor's
        // warning. Blocking the mesh sentinel by address changes nothing: the
        // list holds the device, not the address.
        hub.block_device(&blocked_visitor.device_id().to_string())
            .unwrap();
        hub.block_ip("127.0.0.1:0");
        let bytes = std::fs::read(dir.join("blocks.json")).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            file["entries"].as_array().unwrap().is_empty(),
            "the sentinel is never blocked by address"
        );
        assert_eq!(
            file["devices"].as_array().unwrap().len(),
            1,
            "the block is by device ID"
        );

        // Both visitors arrive over the mesh: the hub hands handle_connection
        // the loopback sentinel, as the real tsnet socketpair does.
        let mesh_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        for (visitor, blocked) in [(&blocked_visitor, true), (&free_visitor, false)] {
            let stream = Link::tcp(TcpStream::connect(listener.local_addr().unwrap()).unwrap());
            let (server, _) = listener.accept().unwrap();
            let thread_hub = hub.clone();
            let thread_ui = Arc::clone(&ui);
            std::thread::spawn(move || {
                let _ = crate::session::handle_connection(
                    Link::tcp(server),
                    mesh_addr,
                    addr.port(),
                    thread_hub,
                    thread_ui,
                    Arc::new(NullFrameSource),
                    Arc::new(RecordingSink::new()),
                );
            });
            let (_, consent) =
                establish_on(stream, visitor, host_key, host_keys.public(), &["view"]).unwrap();
            if blocked {
                assert!(
                    !consent.is_approved(),
                    "the blocked mesh visitor is refused after the handshake"
                );
                assert_eq!(
                    consent.reason.as_deref(),
                    Some("This device is blocked"),
                    "the refusal names the device block"
                );
            } else {
                assert!(
                    consent.is_approved(),
                    "the other mesh visitor still gets in"
                );
            }
        }

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: the person already connected receives the warning as a
    /// [`KIND_WARNING`] message inside their own session, so they see the
    /// attempt too. An older viewer ignores the unknown kind.
    #[test]
    fn the_connected_controller_receives_the_warning_in_its_own_session() {
        let dir = testutil::temp_dir("warning-session");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let stranger = Identity::generate();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                *controller.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        assert!(establish(&addr, &stranger, host_key, host_keys.public(), &["view"]).is_err());

        // The warning arrives inside the running session. The pump drains the
        // warning channel on its own pass, so the test reads until the record
        // comes, bounded by a deadline.
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut warning = None;
        while warning.is_none() {
            assert!(
                Instant::now() < deadline,
                "the warning did not reach the connected controller"
            );
            if session.recv(&mut buffer).is_ok() && buffer.first() == Some(&KIND_WARNING) {
                warning = Some(serde_json::from_slice::<Warning>(&buffer[1..]).unwrap());
            }
        }
        let warning = warning.unwrap();
        assert_eq!(warning.reason, "somebody is already connected");
        // qr4b step 2: the stranger's hello is a claim; it claimed no name, so
        // the warning shows no known name.
        assert_eq!(warning.who, "Unknown device");
        assert_eq!(warning.place, "on your own network");

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoking_during_the_consent_prompt_denies_the_session() {
        let dir = testutil::temp_dir("revoke-during-prompt");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        // The host answers Allow control, but the revoke lands while the
        // prompt is open: the re-check after the prompt refuses the session.
        let ui = Arc::new(RevokingUi {
            dir: dir.clone(),
            device: controller_id,
            decision: ConsentDecision::approved(view_and_control()),
        });
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(!consent.is_approved());
        assert_eq!(consent.reason.as_deref(), Some("access revoked"));

        // The session is closed.
        let mut buffer = Vec::new();
        assert!(matches!(
            session.recv(&mut buffer),
            Err(TransportError::Closed)
        ));

        // The revocation stands: consent did not resurrect the grant.
        let access = Access::open(&dir).unwrap();
        assert!(access.get(&controller_id).unwrap().is_revoked());
        assert!(matches!(
            access.authorize(&controller_id),
            Err(AccessError::Revoked(_))
        ));

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_grant_expiring_mid_session_closes_the_session_within_one_second() {
        let dir = testutil::temp_dir("expiry-mid-session");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                Some(1005),
            )
            .unwrap();

        let clock = Arc::new(FixedClock::new(1000));
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub_with_clock(
            &dir,
            host,
            &host_keys,
            clock.clone(),
            ui,
            Arc::new(NullFrameSource),
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The clock passes the expiry mid-session. The file never changes, so
        // only the timer re-check can notice: the hub's tick re-authorizes on
        // the clock and closes the session (task rd21).
        clock.set(1005);
        let started = Instant::now();
        let mut buffer = Vec::new();
        let result = session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "an expiring grant must close the live session, got {result:?}"
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "the session closed after {elapsed:?}; expiry must close it within 1 s"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn frames_stream_as_bounded_chunks_and_reassemble_on_the_controller() {
        let dir = testutil::temp_dir("chunked-frames");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        // One frame larger than a single transport message: the pump cuts it
        // into bounded chunks and the controller reassembles them exactly
        // (task rd22).
        let big = Frame::with_codec(
            CODEC_VP9,
            4,
            100,
            1920,
            1080,
            vec![0x5A; MAX_CHUNK_BODY + 500],
        );
        let queue = FrameQueue::new();
        queue.push(big.clone());

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(queue),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());

        let mut assembler = FrameAssembler::new();
        let mut done = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.is_none() {
            assert!(
                Instant::now() < deadline,
                "the chunks did not all arrive within the deadline"
            );
            let mut buffer = Vec::new();
            match session.recv(&mut buffer) {
                Ok(()) => done = assembler.feed(&buffer).unwrap().or(done),
                Err(_) => break,
            }
        }
        assert_eq!(done, Some(big));
        assert_eq!(assembler.dropped(), 0);

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn stopping_a_session_ends_the_stream_within_300ms_while_frames_stream() {
        let dir = testutil::temp_dir("stop-under-load");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        // Enough queued frames that the pump is still streaming when the stop
        // lands: the cut must not wait for the queue to drain (task rd22).
        let queue = FrameQueue::new();
        for seq in 0..8u32 {
            queue.push(Frame::new(
                seq,
                u64::from(seq) * 33,
                640,
                480,
                vec![0x5A; 200_000],
            ));
        }

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(queue),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // Read the first complete frame, then stop sharing.
        let mut assembler = FrameAssembler::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut first = false;
        while !first {
            assert!(
                Instant::now() < deadline,
                "the first frame never arrived within the deadline"
            );
            let mut buffer = Vec::new();
            match session.recv(&mut buffer) {
                Ok(()) => first = assembler.feed(&buffer).unwrap().is_some(),
                Err(_) => break,
            }
        }
        assert!(first, "the first frame never arrived");

        let started = Instant::now();
        hub.stop_active();
        // Drain until the stream ends: the hub cut it, so this cannot wait for
        // the remaining frames.
        let mut closed = false;
        while !closed {
            let mut buffer = Vec::new();
            match session.recv(&mut buffer) {
                Ok(()) => {}
                Err(_) => closed = true,
            }
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(300),
            "stop sharing took {elapsed:?}; the task bounds it at 300 ms"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_frame_queued_during_idle_viewing_is_sent_without_waiting_for_the_receive_timeout() {
        // task rd33, issue #6: an idle viewing session must not pace newly
        // captured frames with the old 500 ms receive budget. The pump wakes
        // on the frame producer's signal, so a frame queued with no controller
        // input in flight reaches the controller at once.
        let dir = testutil::temp_dir("idle-frame-wake");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        // The clock never advances: only the pump's wake can move this session.
        let clock = Arc::new(FixedClock::new(1000));
        let queue = Arc::new(FrameQueue::new());
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let (hub, addr) = spawn_hub_with_clock(
            &dir,
            host,
            &host_keys,
            clock,
            ui,
            queue.clone(),
            Arc::new(RecordingSink::new()),
        );

        let (mut session, consent) =
            establish(&addr, &controller, host_key, host_keys.public(), &["view"]).unwrap();
        assert!(consent.is_approved());

        // The session is idle: nothing queued, no controller input in flight.
        // A frame queued now must reach the controller well inside the old
        // 500 ms receive budget (task rd33).
        let frame = Frame::new(0, 0, 640, 480, vec![0x5A; 200_000]);
        let started = Instant::now();
        queue.push(frame.clone());

        let mut assembler = FrameAssembler::new();
        let mut done = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.is_none() {
            assert!(
                Instant::now() < deadline,
                "the idle frame never arrived within the deadline"
            );
            let mut buffer = Vec::new();
            match session.recv(&mut buffer) {
                Ok(()) => done = assembler.feed(&buffer).unwrap().or(done),
                Err(_) => break,
            }
        }
        let elapsed = started.elapsed();
        assert_eq!(done, Some(frame));
        assert!(
            elapsed < Duration::from_millis(250),
            "an idle frame took {elapsed:?} to arrive; the pump must wake on \
             the frame producer, never wait out the old 500 ms receive budget"
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn continuous_capture_with_slow_writes_cannot_starve_input() {
        // task rd33, issue #6: a producer that keeps the frame queue busy,
        // with slow writes backpressuring the pump, must not delay controller
        // input. The pump budgets one frame per turn and serves the wake
        // channel in order, so input lands while capture runs; the old pump
        // drained the queue before every read and starved input indefinitely
        // while the producer kept the queue nonempty.
        let dir = testutil::temp_dir("capture-starve");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let clock = Arc::new(FixedClock::new(1000));
        let queue = Arc::new(FrameQueue::new());
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) =
            spawn_hub_with_clock(&dir, host, &host_keys, clock, ui, queue.clone(), sink);

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // A capture thread keeps the queue busy for the whole measurement
        // (task rd33): small frames paced just fast enough that the queue
        // stays nonempty while the controller reads slowly below.
        let stop = Arc::new(AtomicBool::new(false));
        let producer = {
            let queue = queue.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut seq = 0u32;
                while !stop.load(Ordering::Relaxed) {
                    queue.push(Frame::new(
                        seq,
                        u64::from(seq) * 5,
                        320,
                        240,
                        vec![0x5A; 2048],
                    ));
                    seq = seq.wrapping_add(1);
                    std::thread::sleep(Duration::from_micros(500));
                }
            })
        };

        // Let the load build: the controller reads slowly (simulated slow
        // writes, issue #6) while the producer keeps the queue busy. The load
        // outlasts the old 500 ms receive budget, so the old pump is committed
        // to draining the queue by the time the input below lands.
        let mut assembler = FrameAssembler::new();
        let mut buffer = Vec::new();
        let load_deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < load_deadline {
            match session.recv(&mut buffer) {
                Ok(()) => {
                    let _ = assembler.feed(&buffer);
                }
                Err(_) => break,
            }
            // Pace the reads: slow writes backpressure the pump (issue #6).
            std::thread::sleep(Duration::from_millis(1));
        }

        // Input under continuous capture must land within a bounded time
        // (task rd33); the old pump could starve it indefinitely here.
        let event = InputEvent::PointerMove { x: 5, y: 6 };
        let started = Instant::now();
        send_input(&mut session, &event);
        let mut applied = None;
        while applied.is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "input under continuous capture took over 2 s; the old pump \
                 could starve it indefinitely while the queue stayed busy"
            );
            match session.recv(&mut buffer) {
                Ok(()) => {
                    let _ = assembler.feed(&buffer);
                }
                Err(_) => break,
            }
            if let Ok(applied_event) = rx.try_recv() {
                applied = Some(applied_event);
            }
        }
        let elapsed = started.elapsed();
        assert_eq!(applied, Some(event));
        assert!(
            elapsed < Duration::from_millis(1500),
            "input under continuous capture took {elapsed:?}"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = producer.join();
        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #34: a viewer that stops reading must not build a backlog. The
    /// queue drops by age, the pacing lowers the bitrate and stretches the
    /// cadence before the overload, and the viewer gets frames again - and the
    /// configured bitrate back - within a second of the link returning.
    #[cfg(unix)]
    #[test]
    fn a_stalled_reader_keeps_the_unsent_video_age_within_its_budget() {
        use crate::desktop::{DesktopFrameSource, VIDEO_BITRATE_KBPS, VIDEO_INTERVAL};
        use rhydesk_session::xvfb::{x_access, Xvfb};
        use rhydesk_session::VideoCodec;

        let _access = x_access();
        let Some(xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let dir = testutil::temp_dir("stalled-reader");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();

        let source = Arc::new(DesktopFrameSource::new());
        let capture = source
            .start(
                Some(&xvfb.display),
                VideoCodec::Vp8,
                VIDEO_INTERVAL,
                VIDEO_BITRATE_KBPS,
            )
            .expect("the desktop source starts");

        // Frames big enough to fill the socket buffers, so a stopped reader
        // really does backpressure the pump and the queue ages. 256 KiB every
        // 20 ms (12.8 MB/s) outruns the link during the stall. The producer
        // pushes one last frame when stopped, so the reader always sees a frame
        // after the stall and the source drains to a clean backlog.
        let producer_stop = Arc::new(AtomicBool::new(false));
        let producer = {
            let source = Arc::clone(&source);
            let stop = producer_stop.clone();
            std::thread::spawn(move || {
                let mut seq = 1000u32;
                loop {
                    source.push(Frame::new(
                        seq,
                        u64::from(seq) * 20,
                        640,
                        480,
                        vec![0x5A; 262144],
                    ));
                    seq = seq.wrapping_add(1);
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
        };

        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::clone(&source) as Arc<dyn FrameSource>,
            sink,
        );

        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());

        // The viewer stops reading for half a second.
        std::thread::sleep(Duration::from_millis(500));
        let stalled = source.stats();
        assert!(stalled.dropped > 0, "the stalled viewer dropped nothing");
        assert!(
            stalled.age_p95_ms <= VIDEO_AGE_BUDGET.as_millis() as u64 * 3,
            "the unsent age p95 was {} ms with the reader stopped",
            stalled.age_p95_ms
        );
        assert!(
            stalled.bitrate_kbps < VIDEO_BITRATE_KBPS,
            "the pacing did not lower the bitrate: {}",
            stalled.bitrate_kbps
        );

        // The reader returns. Stop the producer so no new frames keep the
        // backlog high: the source drains, the age budget stops dropping, and
        // the paced bitrate climbs back. The producer's last frame still reaches
        // the reader, so frames arrive again.
        producer_stop.store(true, Ordering::Relaxed);
        let mut assembler = FrameAssembler::new();
        let mut buffer = Vec::new();
        let resumed = Instant::now();
        let mut frames = 0usize;
        while source.stats().bitrate_kbps < VIDEO_BITRATE_KBPS {
            assert!(
                resumed.elapsed() < Duration::from_secs(5),
                "the bitrate did not recover to {VIDEO_BITRATE_KBPS} kbps"
            );
            if session.recv(&mut buffer).is_ok() && assembler.feed(&buffer).ok().flatten().is_some()
            {
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let recovery = resumed.elapsed();
        assert!(frames > 0, "no frame arrived after the reader resumed");
        assert!(
            recovery < Duration::from_secs(2),
            "recovery took {recovery:?}, over the two second bound"
        );

        // Input still lands once the stream is running again: the producer has
        // stopped so the backlog drains, and the event reaches the host behind
        // whatever video is still in flight.
        let event = InputEvent::PointerMove { x: 3, y: 4 };
        send_input(&mut session, &event);
        let applied_deadline = Instant::now() + Duration::from_secs(5);
        let mut applied = None;
        while applied.is_none() {
            assert!(
                Instant::now() < applied_deadline,
                "input did not arrive after the stall"
            );
            if session.recv(&mut buffer).is_ok() {
                let _ = assembler.feed(&buffer);
            }
            if let Ok(applied_event) = rx.try_recv() {
                applied = Some(applied_event);
            }
        }
        assert_eq!(applied, Some(event));

        let _ = session.close();
        let _ = producer.join();
        source.stop();
        capture.join().expect("the capture thread ends");
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn consent_cannot_extend_or_resurrect_a_grant() {
        let dir = testutil::temp_dir("consent-no-write");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        // A grant with an expiry and a narrow scope.
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                Some(9000),
            )
            .unwrap();
        let access_path = dir.join("access.json");
        let before = std::fs::read_to_string(&access_path).unwrap();

        let clock = Arc::new(FixedClock::new(8000));
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub_with_clock(
            &dir,
            host,
            &host_keys,
            clock.clone(),
            ui,
            Arc::new(NullFrameSource),
            sink,
        );

        // The host answers Allow control - wider than the grant. The session
        // runs with the intersection (view only) and consent writes nothing.
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        assert_eq!(consent.granted, vec!["view".to_string()]);

        let _ = session.close();
        // The daemon side ends the session; the active slot frees for the
        // reconnection below.
        for _ in 0..100 {
            if hub.active_device().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(hub.active_device().is_none());

        // access.json is byte-identical: consent wrote no grant, so the
        // expiry was not cleared and the scope was not replaced.
        let after = std::fs::read_to_string(&access_path).unwrap();
        assert_eq!(before, after);
        let access = Access::open(&dir).unwrap();
        let grant = access.get(&controller_id).unwrap();
        assert_eq!(grant.expiry(), Some(9000));
        assert_eq!(grant.scope(), ScopeFlags::VIEW);

        // Resurrect: a revoked device is refused before consent even runs,
        // and the revocation stands.
        GrantStore::open(&dir)
            .unwrap()
            .revoke(&controller_id)
            .unwrap();
        use std::io::Read;
        let mut stream = Link::tcp(TcpStream::connect(addr).unwrap());
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut stream, &hello).unwrap();
        let mut buf = [0u8; 64];
        let got = stream.read(&mut buf).unwrap();
        assert_eq!(got, 0, "a revoked device gets no byte back");
        let access = Access::open(&dir).unwrap();
        assert!(access.get(&controller_id).unwrap().is_revoked());

        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_session_from_a_client_whose_pinned_host_key_does_not_match_is_refused() {
        let dir = testutil::temp_dir("wrong-static-key");
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let sink = Arc::new(RecordingSink::new());
        let (hub, addr) = spawn_hub(&dir, host, &host_keys, ui, Arc::new(NullFrameSource), sink);

        // The client pins a static key the daemon does not hold (task rd20):
        // the XK handshake fails and no session is ever established, even
        // though the hello and the grant are both valid.
        let impostor = StaticKeys::generate();
        let refused = establish(&addr, &controller, host_key, impostor.public(), &["view"]);
        assert!(
            refused.is_err(),
            "a client pinning a different host static key must be refused"
        );

        hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #9: a panic while a hub state lock is held must not cascade into
    /// a dead daemon. Every hub lock is taken through `lock_state`, which
    /// recovers the inner state, logs one diagnostic naming the lock, and
    /// clears the poison so every later acquirer gets a clean lock.
    ///
    /// The test harness captures `eprintln!` through an io-level sink, so the
    /// diagnostic is only observable on a real fd 2: the scenario runs in a
    /// `--nocapture` subprocess of this test binary, and this process checks
    /// the child passed and that each lock's diagnostic appeared on its
    /// stderr exactly once - the second acquirer of every lock stayed silent.
    #[test]
    fn a_panicking_holder_poisons_a_hub_state_lock_which_the_next_acquirer_recovers_and_logs() {
        const TEST_NAME: &str = "hub::tests::a_panicking_holder_poisons_a_hub_state_lock_which_the_next_acquirer_recovers_and_logs";
        if std::env::var_os("RHYDESK_POISON_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env("RHYDESK_POISON_CHILD", "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(
                output.status.success(),
                "the poisoned-lock child must pass: {stderr}"
            );
            for diagnostic in [
                "test state lock was poisoned",
                "active session state lock was poisoned",
                "close request state lock was poisoned",
                "grant watch state lock was poisoned",
            ] {
                assert_eq!(
                    stderr.matches(diagnostic).count(),
                    1,
                    "expected exactly one [{diagnostic}] on the child's stderr: {stderr}"
                );
            }
            return;
        }

        // The child: the harness capture is off (--nocapture), so the
        // diagnostics `lock_state` prints land on the child's real stderr.
        // Poison a standalone lock the way a panicking connection thread
        // would: write the state, then panic while still holding the lock.
        let standalone = Arc::new(Mutex::new(None::<u32>));
        let target = Arc::clone(&standalone);
        let panicking = std::thread::spawn(move || {
            let mut guard = target.lock().unwrap();
            *guard = Some(42);
            panic!("poison on purpose");
        });
        assert!(panicking.join().is_err());
        assert!(
            standalone.lock().is_err(),
            "a panic while holding the lock must poison it"
        );

        // The first acquirer recovers the written state and logs the poison;
        // the second gets a clean lock and stays silent.
        assert_eq!(*lock_state(&standalone, "test"), Some(42));
        assert_eq!(*lock_state(&standalone, "test"), Some(42));

        // The same recovery covers the hub's own three state locks: poison all
        // three, then exercise the hub paths that take them.
        let dir = testutil::temp_dir("poisoned-hub-locks");
        let hub = DaemonHub::new_with_clock(
            Identity::generate(),
            StaticKeys::generate(),
            dir.clone(),
            Arc::new(SystemClock),
        );
        let active = Arc::clone(&hub.active);
        let panicking = std::thread::spawn(move || {
            let _guard = active.lock().unwrap();
            panic!("poison on purpose");
        });
        assert!(panicking.join().is_err());
        let close_request = Arc::clone(&hub.close_request);
        let panicking = std::thread::spawn(move || {
            let _guard = close_request.lock().unwrap();
            panic!("poison on purpose");
        });
        assert!(panicking.join().is_err());
        let watch = Arc::clone(&hub.watch);
        let panicking = std::thread::spawn(move || {
            let _guard = watch.lock().unwrap();
            panic!("poison on purpose");
        });
        assert!(panicking.join().is_err());

        let device = *Identity::generate().device_id();
        // Every hub path recovers its lock and keeps working: the active slot
        // reads as empty, a close request lands, and the grant check against
        // the empty directory answers NoGrant rather than panicking.
        assert_eq!(hub.active_device(), None);
        hub.stop_active();
        hub.revoke_now(device);
        assert!(matches!(
            hub.current_grant(&device),
            Err(AccessError::NoGrant(_))
        ));

        testutil::cleanup(&dir);
    }

    /// A sink that reports what it applied and every release through channels,
    /// so a test waits on a signal instead of sleeping (issue #37).
    struct ReleaseSink {
        applied: mpsc::Sender<InputEvent>,
        releases: mpsc::Sender<()>,
    }

    impl InputSink for ReleaseSink {
        fn apply(&self, event: &InputEvent) {
            let _ = self.applied.send(event.clone());
        }

        fn release_all(&self) {
            let _ = self.releases.send(());
        }
    }

    /// A live controlling session with a release-reporting sink: the hub, its
    /// address, the connected controller and the two channels (issue #37).
    struct ReleaseSetup {
        hub: DaemonHub,
        addr: SocketAddr,
        session: Session<Link>,
        applied: mpsc::Receiver<InputEvent>,
        released: mpsc::Receiver<()>,
        host_device: DeviceId,
        host_key: VerifyingKey,
        host_static: [u8; 32],
        controller: DeviceId,
    }

    /// A host with one controller holding View and Control, connected and
    /// approved (issue #37).
    fn live_control(dir: &Path) -> ReleaseSetup {
        let host = Identity::generate();
        let host_key = host.public_key();
        let host_device = *host.device_id();
        let host_keys = StaticKeys::generate();
        let host_static = *host_keys.public();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        GrantStore::open(dir)
            .unwrap()
            .issue(
                *host.device_id(),
                controller_id,
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let (applied_tx, applied_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let sink = Arc::new(ReleaseSink {
            applied: applied_tx,
            releases: release_tx,
        });
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::clone(&sink) as Arc<dyn InputSink>,
        );
        let (session, consent) = establish(
            &addr,
            &controller,
            host_key,
            &host_static,
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        ReleaseSetup {
            hub,
            addr,
            session,
            applied: applied_rx,
            released: release_rx,
            host_device,
            host_key,
            host_static,
            controller: controller_id,
        }
    }

    /// Issue #37: a key held when the viewer disconnects is released by the
    /// host's own session teardown, not left down.
    #[test]
    fn the_host_releases_held_input_when_the_viewer_disconnects() {
        let dir = testutil::temp_dir("release-disconnect");
        let mut setup = live_control(&dir);

        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe3,
                down: true,
            },
        );
        assert!(
            setup.applied.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the held key must reach the host first"
        );

        setup.hub.stop_active();
        assert!(
            setup.released.recv_timeout(Duration::from_secs(5)).is_ok(),
            "a disconnect must release what the host holds"
        );

        let _ = setup.session.close();
        setup.hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #37: a key held when the connection is lost is released by the
    /// host, which sees the end of the stream.
    #[test]
    fn the_host_releases_held_input_when_the_connection_is_lost() {
        let dir = testutil::temp_dir("release-lost");
        let mut setup = live_control(&dir);

        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe3,
                down: true,
            },
        );
        assert!(
            setup.applied.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the held key must reach the host first"
        );

        drop(setup.session);
        assert!(
            setup.released.recv_timeout(Duration::from_secs(5)).is_ok(),
            "a lost connection must release what the host holds"
        );

        setup.hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #37: a key held when a second controller takes the session over is
    /// released at the handover, so the new controller never finds a key down.
    #[test]
    fn the_host_releases_held_input_when_a_second_controller_takes_over() {
        let dir = testutil::temp_dir("release-takeover");
        let mut setup = live_control(&dir);

        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe3,
                down: true,
            },
        );
        assert!(
            setup.applied.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the held key must reach the host first"
        );

        let _ = setup.session.close();
        assert!(
            setup.released.recv_timeout(Duration::from_secs(5)).is_ok(),
            "a handover must release what the outgoing session holds"
        );

        let second = Identity::generate();
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                setup.host_device,
                *second.device_id(),
                "Annex",
                view_and_control(),
                None,
            )
            .unwrap();
        let (mut takeover, consent) = establish(
            &setup.addr,
            &second,
            setup.host_key,
            &setup.host_static,
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        let _ = takeover.close();

        setup.hub.stop();
        testutil::cleanup(&dir);
    }

    /// Issue #37: the daemon stopping (the sysvinit path) ends the live session
    /// and releases what the host holds before it goes.
    #[test]
    fn the_host_releases_held_input_when_the_daemon_stops() {
        let dir = testutil::temp_dir("release-stop");
        let mut setup = live_control(&dir);

        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe3,
                down: true,
            },
        );
        assert!(
            setup.applied.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the held key must reach the host first"
        );

        setup.hub.stop();
        assert!(
            setup.released.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the daemon stopping must release what the host holds"
        );

        let _ = setup.session.close();
        testutil::cleanup(&dir);
    }

    /// Issue #37: Control taken away while the session runs releases what the
    /// host holds at once, so a key sent before the switch is not left down on
    /// a view-only session.
    #[test]
    fn the_host_releases_held_input_when_control_is_taken_away_mid_session() {
        let dir = testutil::temp_dir("release-view-only");
        let mut setup = live_control(&dir);

        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe3,
                down: true,
            },
        );
        assert!(
            setup.applied.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the held key must reach the host first"
        );

        GrantStore::open(&dir)
            .unwrap()
            .issue(
                setup.host_device,
                setup.controller,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();

        // The hub reloads the list on its own tick, so wait for the narrowed
        // grant to be the one the pump reads (never sleep: the wait is on hub
        // state).
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let scope = setup
                .hub
                .current_grant(&setup.controller)
                .map(|grant| grant.scope())
                .unwrap_or_default();
            if !scope.has(ScopeFlag::Control) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the hub must reload the narrowed grant"
            );
            std::thread::yield_now();
        }

        // The next record wakes the pump, which re-evaluates the grant and lets
        // go of what the session holds.
        send_input(
            &mut setup.session,
            &InputEvent::Key {
                keysym: 0xffe9,
                down: true,
            },
        );
        assert!(
            setup.released.recv_timeout(Duration::from_secs(5)).is_ok(),
            "taking Control away must release what the host holds"
        );

        let _ = setup.session.close();
        setup.hub.stop();
        testutil::cleanup(&dir);
    }

    // ---- task rk3m step 6: the loopback-Headscale mesh gate ----
    //
    // Two hosts and a viewer over the owner's real Headscale on the loopback
    // interface: join, a session over the mesh, a second host refused at hello
    // (the mesh authorizes nothing), the owner dies and the live session
    // survives on its direct path, the owner comes back and a new session
    // establishes, and a revoke closes it. The test re-execs itself once: the
    // Go runtime inside libtailscale snapshots the process environment at
    // startup, so the owner CA must be in SSL_CERT_FILE before the process
    // starts (the same re-exec the rhydesk-tsnet gate uses).

    /// Marks the re-exec'd run: the work directory travels through it.
    #[cfg(feature = "integration")]
    const MESH_WORK_ENV: &str = "RHYDESK_DAEMON_MESH_TEST_WORK";
    /// The loopback control plane ports, away from the owner PC's real ones.
    #[cfg(feature = "integration")]
    const MESH_CONTROL_PORT: u16 = 18453;
    #[cfg(feature = "integration")]
    const MESH_GRPC_PORT: u16 = 18454;
    /// The desk port the ACL admits and both hosts listen on.
    #[cfg(feature = "integration")]
    const MESH_DESK_PORT: u16 = 21001;

    #[cfg(feature = "integration")]
    #[test]
    fn two_hosts_and_a_viewer_over_the_owner_loopback_headscale() {
        if let Some(work) = std::env::var_os(MESH_WORK_ENV) {
            run_mesh_gate(PathBuf::from(work));
            return;
        }
        let work = mesh_work_dir();
        mesh_generate_tls(&work);
        mesh_reexec_with_ca(&work);
    }

    /// The re-exec'd run: the whole gate, in the work directory the first run
    /// prepared (TLS material included).
    #[cfg(feature = "integration")]
    fn run_mesh_gate(work: PathBuf) {
        // Serialize against the dead-server retry test (task rk3o step 2) so the
        // loopback-Headscale nodes and the retry nodes do not overlap in the
        // process-global open-handle counter.
        let _serial = crate::mesh::TSNET_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut guard = MeshGuard {
            child: None,
            work: work.clone(),
        };

        // The owner setup: rhydesk-mesh's loopback configuration on the test
        // ports, with a test-only ACL for the three test members.
        let owner_dir = work.join("owner");
        std::fs::create_dir_all(&owner_dir).unwrap();
        let mut config = rhydesk_mesh::config::OwnerConfig::new(
            format!("https://127.0.0.1:{MESH_CONTROL_PORT}"),
            owner_dir.clone(),
        );
        config.listen_addr = format!("127.0.0.1:{MESH_CONTROL_PORT}");
        config.grpc_listen_addr = format!("127.0.0.1:{MESH_GRPC_PORT}");
        std::fs::write(
            owner_dir.join("config.yaml"),
            rhydesk_mesh::config::render_headscale_config(&config),
        )
        .unwrap();
        std::fs::write(owner_dir.join("policy.hujson"), mesh_policy()).unwrap();
        let tls = work.join("tls");
        std::fs::copy(tls.join("cert.pem"), owner_dir.join("cert.pem")).unwrap();
        std::fs::copy(tls.join("key.pem"), owner_dir.join("key.pem")).unwrap();

        let headscale = mesh_headscale_binary();
        let config_path = owner_dir.join("config.yaml");
        guard.child = Some(
            rhydesk_mesh::spawn_pinned(&headscale, &config_path)
                .expect("the pinned headscale must start"),
        );
        mesh_wait_ready(&headscale, &config_path);

        // One mesh user and one single-use preauth key per member, through the
        // headscale CLI - the flow the owner PC's invite uses. The keys go
        // straight into the embedded client and never reach a log.
        let key_a = mesh_preauth_key(&headscale, &config_path, "mesh-a");
        let key_b = mesh_preauth_key(&headscale, &config_path, "mesh-b");
        let key_viewer = mesh_preauth_key(&headscale, &config_path, "mesh-viewer");

        let control_url = format!("https://127.0.0.1:{MESH_CONTROL_PORT}");

        // Host A: joins with the invite, listens on the desk port, and its hub
        // answers mesh sessions with the same consent as the LAN ones.
        let dir_a = work.join("host-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let host_a = rhydesk_identity::Identity::generate();
        let host_a_key = host_a.public_key();
        let host_a_keys = rhydesk_transport::StaticKeys::generate();
        let viewer = rhydesk_identity::Identity::generate();
        rhydesk_directory::GrantStore::open(&dir_a)
            .unwrap()
            .issue(
                *host_a.device_id(),
                *viewer.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let queue_a = Arc::new(crate::source::FrameQueue::new());
        let ui_a = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub_a, _lan_a) = spawn_hub(
            &dir_a,
            host_a,
            &host_a_keys,
            ui_a,
            Arc::clone(&queue_a) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        // Join brings the node up and its listener with it (task rk3n step 3):
        // one node per state directory, no second one on the same state.
        let run_a = crate::mesh::join(&dir_a, &control_url, &key_a, "mesh-a", MESH_DESK_PORT)
            .expect("host A must join the owner's mesh");
        hub_a.set_mesh_listener(run_a.sessions);
        let address_a = run_a.member.address;

        // Host B: the second machine, joined the same way. Its hub is up so a
        // dial to it would be answered; here it is the peer that dials A.
        let dir_b = work.join("host-b");
        std::fs::create_dir_all(&dir_b).unwrap();
        let host_b = rhydesk_identity::Identity::generate();
        let host_b_keys = rhydesk_transport::StaticKeys::generate();
        let ui_b = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (_hub_b, _lan_b) = spawn_hub(
            &dir_b,
            host_b,
            &host_b_keys,
            ui_b,
            Arc::new(crate::source::NullFrameSource),
            Arc::new(crate::source::NoopInputSink),
        );
        let run_b = crate::mesh::join(&dir_b, &control_url, &key_b, "mesh-b", MESH_DESK_PORT)
            .expect("host B must join the owner's mesh");
        let member_b = run_b.member.clone();

        // The viewer: a third machine on the mesh, dialing host A's tailnet
        // address and running the same handshake the LAN path runs.
        let node_viewer = rhydesk_tsnet::start(
            &work.join("viewer-state"),
            "mesh-viewer",
            &control_url,
            &key_viewer,
        )
        .expect("the viewer must join the owner's mesh");
        queue_a.push(crate::protocol::Frame::new(
            0,
            0,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        // Host B reaches A over the mesh first, while no session is active,
        // and is refused at hello by the grant check: the mesh is transport
        // only, a tailnet peer holds no authority.
        let node_b = crate::mesh::node_for(&dir_b, &member_b)
            .expect("host B's node must come up for the dial");
        let mut probe = node_b
            .dial_tcp(&format!("{address_a}:{MESH_DESK_PORT}"))
            .expect("host B must dial host A over the mesh");
        probe
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let stranger = rhydesk_identity::Identity::generate();
        let hello = crate::protocol::Hello {
            v: crate::protocol::HELLO_VERSION,
            public_key: crate::protocol::hex_encode(stranger.public_key().as_bytes()),
            ticket: false,
            name: None,
            mesh_only: false,
            mux: false,
            probe: false,
        };
        writehello(&mut probe, &hello).unwrap();
        use std::io::Read;
        let mut buf = [0u8; 64];
        let got = probe.read(&mut buf).unwrap();
        assert_eq!(got, 0, "a tailnet peer without a grant gets no byte back");

        let stream = node_viewer
            .dial_tcp(&format!("{address_a}:{MESH_DESK_PORT}"))
            .expect("the viewer must dial host A over the mesh");
        let (mut session, consent) = establish_on(
            stream,
            &viewer,
            host_a_key,
            host_a_keys.public(),
            &["view", "control"],
        )
        .expect("the session over the mesh must establish");
        assert!(consent.is_approved());

        // The first frame arrives over the mesh.
        let first = receive_frame(&mut session, 30);
        assert_eq!(first.seq, 0, "the first frame must arrive over the mesh");

        // The owner dies: the live session survives on its direct path, and a
        // second frame still arrives. Nothing outside the machine is needed -
        // both nodes are on this machine, so the path is direct, not relayed.
        let mut owner = guard.child.take().unwrap();
        owner.kill().unwrap();
        owner.wait().unwrap();
        queue_a.push(crate::protocol::Frame::new(
            1,
            33,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        let second = receive_frame(&mut session, 30);
        assert_eq!(
            second.seq, 1,
            "the live session must survive the owner's death"
        );

        // The owner comes back on the same data directory (its database and
        // noise key persist): a new session establishes again. The nodes
        // re-register on their own; the dial is retried until the netmaps land.
        guard.child = Some(
            rhydesk_mesh::spawn_pinned(&headscale, &config_path)
                .expect("the pinned headscale must restart"),
        );
        mesh_wait_ready(&headscale, &config_path);
        let _ = session.close();
        let mut reestablished = None;
        let deadline = Instant::now() + Duration::from_secs(60);
        while reestablished.is_none() {
            assert!(
                Instant::now() < deadline,
                "a new session must establish after the owner restarts"
            );
            match node_viewer.dial_tcp(&format!("{address_a}:{MESH_DESK_PORT}")) {
                Ok(stream) => {
                    match establish_on(
                        stream,
                        &viewer,
                        host_a_key,
                        host_a_keys.public(),
                        &["view", "control"],
                    ) {
                        Ok((session_again, consent_again)) => {
                            assert!(consent_again.is_approved());
                            reestablished = Some(session_again);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(500)),
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
        let mut session = reestablished.unwrap();

        // A revoke closes the re-established session at once.
        hub_a.revoke_now(*viewer.device_id());
        let mut buffer = Vec::new();
        let result = session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "revoking must close the re-established session, got {result:?}"
        );

        hub_a.stop();
        drop(guard);
        testutil::cleanup(&dir_a);
        testutil::cleanup(&dir_b);
    }

    /// Issue #39 step 4: a phone paired by QR passes its access on, the client
    /// joins the owner's mesh with the ticket's key and reaches the host over
    /// the mesh, and revoking the client closes its session and expires the mesh
    /// node its own key created. Runs inside a fresh network namespace (issue
    /// #39 step 4) so the owner, the host and the client are on this machine's
    /// loopback alone and the test decides its own routes.
    #[cfg(feature = "integration")]
    #[test]
    fn a_passed_on_client_reaches_the_host_over_the_mesh_and_a_revoke_cuts_it_off() {
        if let Some(work) = std::env::var_os(MESH_WORK_ENV) {
            run_passed_on_client_gate(PathBuf::from(work));
            return;
        }
        let work = mesh_work_dir();
        mesh_generate_tls(&work);
        mesh_reexec_in_netns(&work);
    }

    /// The re-exec'd run: the whole pass-on gate in the work directory the
    /// first run prepared (TLS material included).
    #[cfg(feature = "integration")]
    fn run_passed_on_client_gate(work: PathBuf) {
        // Serialize against the other mesh gates so their nodes do not overlap
        // in the process-global open-handle counter (task rk3o step 2).
        let _serial = crate::mesh::TSNET_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A subtree of its own, so the guard removes this and not the shared
        // work directory (and its TLS material) the other over_the_mesh gate
        // also reads from when both run in the same re-exec'd child.
        let root = work.join("pass-on");
        std::fs::create_dir_all(&root).unwrap();
        let mut guard = MeshGuard {
            child: None,
            work: root.clone(),
        };

        // The owner setup: rhydesk-mesh's loopback configuration on the test
        // ports, with a test-only ACL for the host and the phones it passes on.
        let owner_dir = root.join("owner");
        std::fs::create_dir_all(&owner_dir).unwrap();
        let mut config = rhydesk_mesh::config::OwnerConfig::new(
            format!("https://127.0.0.1:{MESH_CONTROL_PORT}"),
            owner_dir.clone(),
        );
        config.listen_addr = format!("127.0.0.1:{MESH_CONTROL_PORT}");
        config.grpc_listen_addr = format!("127.0.0.1:{MESH_GRPC_PORT}");
        std::fs::write(
            owner_dir.join("config.yaml"),
            rhydesk_mesh::config::render_headscale_config(&config),
        )
        .unwrap();
        std::fs::write(owner_dir.join("policy.hujson"), mesh_policy_phone()).unwrap();
        // The mesh is on: the owner pointer the hub reads to draw a client key.
        std::fs::write(
            rhydesk_mesh::config::settings_path(&owner_dir),
            serde_json::to_vec(&rhydesk_mesh::config::MeshSettings {
                enabled: true,
                server_url: format!("https://127.0.0.1:{MESH_CONTROL_PORT}"),
                listen_addr: format!("127.0.0.1:{MESH_CONTROL_PORT}"),
                headscale_version: rhydesk_mesh::HEADSCALE_VERSION.to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        let tls = work.join("tls");
        std::fs::copy(tls.join("cert.pem"), owner_dir.join("cert.pem")).unwrap();
        std::fs::copy(tls.join("key.pem"), owner_dir.join("key.pem")).unwrap();

        let headscale = mesh_headscale_binary();
        let config_path = owner_dir.join("config.yaml");
        guard.child = Some(
            rhydesk_mesh::spawn_pinned(&headscale, &config_path)
                .expect("the pinned headscale must start"),
        );
        mesh_wait_ready(&headscale, &config_path);

        let key_a = mesh_preauth_key(&headscale, &config_path, "mesh-a");
        let control_url = format!("https://127.0.0.1:{MESH_CONTROL_PORT}");

        // Host A: joined on the mesh, listening on the desk port, its hub
        // answering. The phone holds a standing grant of its own - QR-paired -
        // and the owner pointer lets the hub draw a key for the client.
        let dir_a = root.join("host-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let host_a = rhydesk_identity::Identity::generate();
        let host_a_id = *host_a.device_id();
        let host_a_key = host_a.public_key();
        let host_a_keys = rhydesk_transport::StaticKeys::generate();
        let phone = rhydesk_identity::Identity::generate();
        let client = rhydesk_identity::Identity::generate();
        let phone_id = *phone.device_id();
        let client_id = *client.device_id();
        rhydesk_directory::GrantStore::open(&dir_a)
            .unwrap()
            .issue_standing(host_a_id, phone_id, "Phone", view_and_control(), None, None)
            .unwrap();
        rhydesk_mesh::MeshOwnerPointer::save(
            &dir_a,
            &rhydesk_mesh::MeshOwnerPointer {
                binary: headscale.clone(),
                data_dir: owner_dir.clone(),
            },
        )
        .unwrap();
        let queue_a = Arc::new(crate::source::FrameQueue::new());
        let ui_a = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub_a, _lan_a) = spawn_hub(
            &dir_a,
            host_a,
            &host_a_keys,
            ui_a,
            Arc::clone(&queue_a) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        // The hub pins the binary it draws keys with: the fetched release.
        let hub_a = hub_a.with_mesh_pin(rhydesk_mesh::sha256_of(&headscale).unwrap());
        let run_a = crate::mesh::join(&dir_a, &control_url, &key_a, "mesh-a", MESH_DESK_PORT)
            .expect("host A must join the owner's mesh");
        hub_a.set_mesh_listener(run_a.sessions);
        let address_a = run_a.member.address.clone();

        // The phone draws a single-use key for the client and signs a ticket
        // carrying the mesh block, exactly as the app's wallet does.
        let mesh = hub_a
            .issue_client_mesh_key(&phone_id, &client_id, "Road laptop")
            .expect("a QR-paired phone must draw a mesh key for its client")
            .expect("the host has a mesh, so the ticket carries the block");
        let client_user = crate::mesh_clients::MeshClients::open(&dir_a)
            .username(&client_id)
            .map(str::to_string)
            .expect("the drawn key is recorded against the client");
        assert!(
            client_user.starts_with(rhydesk_mesh::PHONE_USER_PREFIX),
            "the client's mesh user must carry the phone tag, got {client_user}"
        );
        let issued_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let ticket = rhydesk_directory::Ticket::issue(
            rhydesk_directory::TicketId::from_bytes([4u8; rhydesk_directory::TICKET_ID_LEN]),
            &phone,
            host_a_id,
            view_and_control(),
            Some(client_id),
            issued_secs,
            Some(mesh),
        );

        // The client: a Computer record whose only remembered route is dead, so
        // the race fails and the ticket's mesh block is what carries it in.
        let dir_c = root.join("client");
        std::fs::create_dir_all(&dir_c).unwrap();
        let mut computers = rhydesk_directory::Computers::open(&dir_c).unwrap();
        computers
            .add(rhydesk_directory::PeerRecord::new(
                host_a_id,
                *host_a_key.as_bytes(),
                *host_a_keys.public(),
                "Road",
                "Road",
                rhydesk_directory::Platform::Linux,
            ))
            .unwrap();
        computers.add_route(&host_a_id, "127.0.0.1:1").unwrap();

        // The join the ticket asks for: the client's own tsnet node started
        // with the ticket's key, dialling the host's tailnet address.
        let client_state = root.join("client-state");
        let joined: Arc<std::sync::Mutex<Option<Arc<rhydesk_tsnet::Node>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let joined_c = Arc::clone(&joined);
        let mesh_join: rhydesk_core::client::MeshJoinCallback =
            Arc::new(move |login_server: &str, auth_key: &str, _alias: &str| {
                let node = Arc::new(
                    rhydesk_tsnet::start(&client_state, "mesh-client", login_server, auth_key)
                        .map_err(|e| rhydesk_core::CoreError::Protocol(e.to_string()))?,
                );
                *joined_c.lock().unwrap() = Some(Arc::clone(&node));
                let node_c = Arc::clone(&node);
                let dial_fn: Arc<dyn Fn(SocketAddr) -> std::io::Result<TcpStream> + Send + Sync> =
                    Arc::new(move |addr: SocketAddr| {
                        node_c
                            .dial_tcp(&addr.to_string())
                            .map_err(|e| std::io::Error::other(e.to_string()))
                    });
                Ok(dial_fn)
            });

        let mut established = rhydesk_core::client::establish(
            &mut computers,
            &client,
            &rhydesk_transport::StaticKeys::generate(),
            rhydesk_core::client::ClientOptions {
                name: "Road".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: Some(ticket.signed_bytes().to_vec()),
                self_name: "Road laptop".into(),
                mesh_join: Some(mesh_join),
                meeting: Vec::new(),
            },
            &mut |_| {},
        )
        .expect("the client must reach the host over the mesh with the ticket's key");

        // The session ran over the host's tailnet address, not the dead LAN
        // route, and the first frame arrives over the mesh.
        assert_eq!(
            established.route,
            SocketAddr::from((
                address_a
                    .parse::<std::net::Ipv4Addr>()
                    .unwrap_or(std::net::Ipv4Addr::LOCALHOST),
                rhydesk_core::DEFAULT_PORT
            )),
            "the session must run over the host's mesh address"
        );
        queue_a.push(crate::protocol::Frame::new(
            0,
            0,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        let first = receive_frame(&mut established.session, 30);
        assert_eq!(first.seq, 0, "the first frame must arrive over the mesh");

        // The revoke: the client's session ends at once, and the mesh node its
        // own key created is expired - the daemon forgot the mapping, which it
        // only does after the node was removed. The phone keeps its grant.
        hub_a
            .revoke_client(client_id)
            .expect("revoking the client must work");
        let mut buffer = Vec::new();
        let result = established.session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "revoking must close the client's session, got {result:?}"
        );
        assert!(
            crate::mesh_clients::MeshClients::open(&dir_a)
                .username(&client_id)
                .is_none(),
            "the revoked client's mesh node must be expired and forgotten"
        );
        assert!(
            hub_a.is_qr_paired_phone(&phone_id),
            "revoking the client must not touch the phone's own grant"
        );

        hub_a.stop();
        drop(guard);
        testutil::cleanup(&dir_a);
        testutil::cleanup(&dir_c);
    }

    /// Issue #39 step 5: the whole chain with real parts only. The phone scans
    /// the host's QR with a real wallet, asks the real hub for its client's mesh
    /// key over its own session (mesh-only, so a running session keeps its
    /// slot), signs the ticket the wallet bundles, and the client imports that
    /// bundle and reaches the host over the mesh. The revoke cuts the client's
    /// session and expires the mesh node its own key created; the phone keeps
    /// its grant. Runs in a fresh network namespace so only the loopback mesh
    /// exists and the client's remembered route is dead.
    #[cfg(feature = "integration")]
    #[test]
    fn the_whole_chain_from_a_scanned_qr_to_the_mesh_and_a_revoke_over_the_mesh() {
        if let Some(work) = std::env::var_os(MESH_WORK_ENV) {
            run_whole_chain_gate(PathBuf::from(work));
            return;
        }
        let work = mesh_work_dir();
        mesh_generate_tls(&work);
        mesh_reexec_in_netns(&work);
    }

    /// The re-exec'd run: the whole chain in the work directory the first run
    /// prepared (TLS material included).
    #[cfg(feature = "integration")]
    fn run_whole_chain_gate(work: PathBuf) {
        // Serialize against the other mesh gates so their nodes do not overlap
        // in the process-global open-handle counter (task rk3o step 2).
        let _serial = crate::mesh::TSNET_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A subtree of its own, so the guard removes this and not the shared
        // work directory the other over_the_mesh gate (and its TLS material)
        // lives in; its own headscale ports keep the two control planes apart.
        let root = work.join("whole-chain");
        std::fs::create_dir_all(&root).unwrap();
        let mut guard = MeshGuard {
            child: None,
            work: root.clone(),
        };
        let control_port = MESH_CONTROL_PORT + 20;
        let grpc_port = MESH_GRPC_PORT + 20;
        let owner_dir = root.join("owner");
        std::fs::create_dir_all(&owner_dir).unwrap();
        let mut config = rhydesk_mesh::config::OwnerConfig::new(
            format!("https://127.0.0.1:{control_port}"),
            owner_dir.clone(),
        );
        config.listen_addr = format!("127.0.0.1:{control_port}");
        config.grpc_listen_addr = format!("127.0.0.1:{grpc_port}");
        std::fs::write(
            owner_dir.join("config.yaml"),
            rhydesk_mesh::config::render_headscale_config(&config),
        )
        .unwrap();
        std::fs::write(owner_dir.join("policy.hujson"), mesh_policy_phone()).unwrap();
        std::fs::write(
            rhydesk_mesh::config::settings_path(&owner_dir),
            serde_json::to_vec(&rhydesk_mesh::config::MeshSettings {
                enabled: true,
                server_url: format!("https://127.0.0.1:{control_port}"),
                listen_addr: format!("127.0.0.1:{control_port}"),
                headscale_version: rhydesk_mesh::HEADSCALE_VERSION.to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        let tls = work.join("tls");
        std::fs::copy(tls.join("cert.pem"), owner_dir.join("cert.pem")).unwrap();
        std::fs::copy(tls.join("key.pem"), owner_dir.join("key.pem")).unwrap();

        let headscale = mesh_headscale_binary();
        let config_path = owner_dir.join("config.yaml");
        guard.child = Some(
            rhydesk_mesh::spawn_pinned(&headscale, &config_path)
                .expect("the pinned headscale must start"),
        );
        mesh_wait_ready(&headscale, &config_path);
        let key_a = mesh_preauth_key(&headscale, &config_path, "mesh-a");
        let control_url = format!("https://127.0.0.1:{control_port}");

        // Host A: the real hub, joined on the owner's mesh, listening on the
        // desk port. The phone holds a standing grant of its own - QR-paired -
        // and the owner pointer lets the hub draw a key for the client.
        let dir_a = root.join("host-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let host_a = Identity::generate();
        let host_a_id = *host_a.device_id();
        let host_a_keys = StaticKeys::generate();
        let phone = Identity::generate();
        let client = Identity::generate();
        let phone_id = *phone.device_id();
        let client_id = *client.device_id();
        rhydesk_directory::GrantStore::open(&dir_a)
            .unwrap()
            .issue_standing(host_a_id, phone_id, "Phone", view_and_control(), None, None)
            .unwrap();
        rhydesk_mesh::MeshOwnerPointer::save(
            &dir_a,
            &rhydesk_mesh::MeshOwnerPointer {
                binary: headscale.clone(),
                data_dir: owner_dir.clone(),
            },
        )
        .unwrap();
        let queue_a = Arc::new(crate::source::FrameQueue::new());
        let ui_a = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub_a, addr_a) = spawn_hub(
            &dir_a,
            host_a.clone(),
            &host_a_keys,
            ui_a,
            Arc::clone(&queue_a) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        let hub_a = hub_a.with_mesh_pin(rhydesk_mesh::sha256_of(&headscale).unwrap());
        let run_a = crate::mesh::join(&dir_a, &control_url, &key_a, "mesh-a", MESH_DESK_PORT)
            .expect("host A must join the owner's mesh");
        hub_a.set_mesh_listener(run_a.sessions);

        // The phone scans the host's QR: a real invitation from the host's book,
        // added to a real wallet, marked paired. Its only remembered route is
        // dead, so the client that imports the bundle has nothing but the mesh.
        let phone_dir = root.join("phone");
        std::fs::create_dir_all(&phone_dir).unwrap();
        let book = InvitationBook::new();
        let invitation = book
            .issue(
                &host_a,
                host_a_keys.public(),
                &FakeClock::new(0),
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: "Office PC".to_string(),
                    hints: vec![EndpointHint::new(IpAddr::from([127, 0, 0, 1]), 1)],
                    expires_in_secs: 300,
                    permissions: Permissions::VIEW | Permissions::CONTROL,
                    mesh_invite: None,
                },
            )
            .expect("the host must issue its QR");
        let mut wallet = Wallet::open(&phone_dir).expect("the phone's wallet must open");
        wallet
            .add_from_invitation(&invitation)
            .expect("the wallet must take the scanned invitation");
        wallet
            .mark_paired(&host_a_id)
            .expect("the phone must be marked paired");
        let entry = wallet
            .list()
            .into_iter()
            .find(|entry| entry.device_id() == &host_a_id)
            .expect("the wallet must hold the scanned host");

        // The phone asks the real hub for its client's mesh key over its own
        // session, mesh-only: the wallet's entry carries the host's public key
        // and static key from the QR, so the handshake pins exactly that host.
        let phone_keys = StaticKeys::generate();
        let host_key = VerifyingKey::from_bytes(entry.public_key())
            .expect("the wallet's host key must be a verifying key");
        let dial = |addr: SocketAddr| Link::tcp(TcpStream::connect(addr));
        let (mut session, _peer) = rhydesk_core::client::handshake_candidate(
            addr_a,
            &phone,
            &phone_keys,
            &host_key,
            entry.static_key(),
            None,
            "Phone",
            true,
            &dial,
        )
        .expect("the phone must reach the host over its LAN route");
        let request = SessionRequest {
            mesh_key_for: Some(client_id.to_string()),
            ..SessionRequest::new(&["view".to_string(), "control".to_string()])
        };
        let mut message = vec![KIND_REQUEST];
        message.extend_from_slice(&serde_json::to_vec(&request).unwrap());
        session
            .send(&message)
            .expect("the phone must send its key request");
        let mut buffer = Vec::new();
        let reply = loop {
            session
                .recv(&mut buffer)
                .expect("the hub must answer the request");
            match buffer[0] {
                crate::protocol::KIND_MESH_REPLY => {
                    break serde_json::from_slice::<crate::protocol::MeshReply>(&buffer[1..])
                        .expect("the mesh reply must parse");
                }
                KIND_ENDPOINTS => {}
                other => panic!("unexpected message kind {other}"),
            }
        };
        let _ = session.close();
        assert!(
            reply.error.is_none(),
            "the hub must answer the phone's key request, got {:?}",
            reply.error
        );
        let mesh = rhydesk_directory::MeshTicket {
            login_server: reply.login_server.clone().expect("the host has a mesh"),
            auth_key: reply.auth_key.clone().expect("the hub drew a key"),
            host_addr: reply
                .host_addr
                .as_deref()
                .expect("the hub names the host's address")
                .parse()
                .expect("the host's address must be an IPv4 address"),
        };

        // The phone signs the ticket the wallet bundles: the client's device id,
        // the host, and the mesh block the hub just drew.
        let issued_secs = SystemClock.now_unix_secs();
        let ticket = rhydesk_directory::Ticket::issue(
            rhydesk_directory::TicketId::from_bytes([5u8; rhydesk_directory::TICKET_ID_LEN]),
            &phone,
            host_a_id,
            view_and_control(),
            Some(client_id),
            issued_secs,
            Some(mesh.clone()),
        );
        let bundle = wallet
            .bundle(
                Selection::One(host_a_id),
                vec![Some(ticket.signed_bytes().to_vec())],
                &phone,
                &SystemClock,
            )
            .expect("the wallet must bundle the ticket");

        // The client imports the bundle: the host enters its address book with
        // the ticket, and the only route it remembers is the dead one.
        let dir_c = root.join("client");
        std::fs::create_dir_all(&dir_c).unwrap();
        let mut computers = Computers::open(&dir_c).unwrap();
        let summary = import(bundle.signed_bytes(), &mut computers, &SystemClock)
            .expect("the client must import the bundle");
        assert_eq!(
            summary.ready(),
            1,
            "the imported entry must be ready to connect"
        );
        // The bundle carries the public card only, so the imported desktop has
        // no pinned static key yet (import.rs): the client pairs the host the
        // way the CLI's save_host does, completing the pending card with the
        // static key the handshake proves the host holds.
        computers
            .complete_pending_pairing(
                &host_a_id,
                *host_a.public_key().as_bytes(),
                *host_a_keys.public(),
            )
            .expect("the client must pin the host's static key");
        // The bundle carries no route of its own either: the one the client
        // remembers is dead, and the ticket's mesh block is what carries it in.
        computers
            .add_route(&host_a_id, "127.0.0.1:1")
            .expect("the client must remember the dead LAN route");

        // The join the ticket asks for: the client's own tsnet node started with
        // the key the hub drew, dialling the host's tailnet address.
        let client_state = root.join("client-state");
        let joined: Arc<std::sync::Mutex<Option<Arc<rhydesk_tsnet::Node>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let joined_c = Arc::clone(&joined);
        let mesh_join: rhydesk_core::client::MeshJoinCallback =
            Arc::new(move |login_server: &str, auth_key: &str, _alias: &str| {
                let node = Arc::new(
                    rhydesk_tsnet::start(&client_state, "chain-client", login_server, auth_key)
                        .map_err(|e| rhydesk_core::CoreError::Protocol(e.to_string()))?,
                );
                *joined_c.lock().unwrap() = Some(Arc::clone(&node));
                let node_c = Arc::clone(&node);
                let dial_fn: Arc<dyn Fn(SocketAddr) -> std::io::Result<TcpStream> + Send + Sync> =
                    Arc::new(move |addr: SocketAddr| {
                        node_c
                            .dial_tcp(&addr.to_string())
                            .map_err(|e| std::io::Error::other(e.to_string()))
                    });
                Ok(dial_fn)
            });

        let mut established = establish_with_dial(
            &mut computers,
            &client,
            &StaticKeys::generate(),
            ClientOptions {
                name: "Office PC".into(),
                host: None,
                port: None,
                rate_hz: None,
                width: None,
                height: None,
                i444: false,
                ticket: Some(ticket.signed_bytes().to_vec()),
                self_name: "Road laptop".into(),
                mesh_join: Some(mesh_join),
                meeting: Vec::new(),
            },
            &mut |_| {},
            Arc::new(|addr: SocketAddr| Link::tcp(TcpStream::connect(addr))),
        )
        .expect("the client must reach the host over the mesh with the ticket's key");

        // The session ran over the host's tailnet address, not the dead LAN
        // route, and the first frame arrives over the mesh.
        assert_eq!(
            established.route,
            SocketAddr::from((mesh.host_addr, rhydesk_core::DEFAULT_PORT)),
            "the session must run over the host's mesh address"
        );
        queue_a.push(crate::protocol::Frame::new(
            0,
            0,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        let first = receive_frame(&mut established.session, 30);
        assert_eq!(first.seq, 0, "the first frame must arrive over the mesh");

        // The revoke: the client's session ends at once and the mesh node its
        // own key created is expired. The phone keeps its grant.
        hub_a
            .revoke_client(client_id)
            .expect("revoking the client must work");
        let mut buffer = Vec::new();
        let result = established.session.recv(&mut buffer);
        assert!(
            matches!(result, Err(TransportError::Closed)),
            "revoking must close the client's session, got {result:?}"
        );
        assert!(
            crate::mesh_clients::MeshClients::open(&dir_a)
                .username(&client_id)
                .is_none(),
            "the revoked client's mesh node must be expired and forgotten"
        );
        assert!(
            hub_a.is_qr_paired_phone(&phone_id),
            "revoking the client must not touch the phone's own grant"
        );

        hub_a.stop();
        drop(guard);
        testutil::cleanup(&dir_a);
        testutil::cleanup(&dir_c);
        testutil::cleanup(&phone_dir);
    }

    /// The test-only ACL for the pass-on gate: the host and every phone user it
    /// passes on reach each other on the desk port, TCP, both directions.
    #[cfg(feature = "integration")]
    fn mesh_policy_phone() -> String {
        format!(
            concat!(
                "{{\n  \"acls\": [\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"*\"],\n      \"dst\": [\"mesh-a@:{port}\"]\n    }},\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"mesh-a@\"],\n      \"dst\": [\"*:{port}\"]\n    }}\n",
                "  ]\n}}\n"
            ),
            port = MESH_DESK_PORT
        )
    }

    /// Task rk3o step 6: with a dead control URL the host still serves a real
    /// LAN session quickly (measured against 2 s), and when a real loopback
    /// Headscale appears on that same URL the mesh listener comes up by itself -
    /// no restart, the supervisor's retry picks it up. Runs in the re-exec'd run
    /// so the owner CA is in SSL_CERT_FILE before the process starts.
    #[cfg(feature = "integration")]
    #[test]
    fn dead_control_url_then_headscale_appears() {
        let Some(work) = std::env::var_os(MESH_WORK_ENV) else {
            return; // the parent re-execs; the real run happens in the child
        };
        let work = PathBuf::from(work);
        // Serialize against the loopback-Headscale gate so the two runs do not
        // start Headscale at the same time and starve each other.
        let _serial = crate::mesh::TSNET_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tls = work.join("tls");
        let dead_port: u16 = MESH_CONTROL_PORT + 10;
        let dead_url = format!("https://127.0.0.1:{dead_port}");
        // The URL is dead: bind the port, drop the listener, nothing answers.
        {
            let probe = std::net::TcpListener::bind(format!("127.0.0.1:{dead_port}")).unwrap();
            drop(probe);
        }

        let dir = work.join("dead-host");
        std::fs::create_dir_all(&dir).unwrap();
        let host = rhydesk_identity::Identity::generate();
        let host_key = host.public_key();
        let host_keys = rhydesk_transport::StaticKeys::generate();
        let viewer = rhydesk_identity::Identity::generate();
        let peer = rhydesk_identity::Identity::generate();
        let grants = rhydesk_directory::GrantStore::open(&dir).unwrap();
        grants
            .issue(
                *host.device_id(),
                *viewer.device_id(),
                "Road laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        grants
            .issue(
                *host.device_id(),
                *peer.device_id(),
                "Peer laptop",
                view_and_control(),
                None,
            )
            .unwrap();
        let queue = Arc::new(crate::source::FrameQueue::new());
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, lan_addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::clone(&queue) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        // The supervisor starts on the dead URL with no invite: the mesh stays
        // off until an invite arrives (the control channel's join wakes it).
        let control = crate::mesh::spawn(
            hub.clone(),
            dir.clone(),
            MESH_DESK_PORT,
            "dead-host".to_string(),
            None,
        );

        // (a) A real client completes a LAN session while the mesh is down,
        // measured against 2 s: the boot and the LAN never wait for the mesh.
        let started = Instant::now();
        let (mut session, consent) = establish(
            &lan_addr,
            &viewer,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .expect("the LAN session must establish while the mesh is down");
        assert!(consent.is_approved());
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "the LAN session took {elapsed:?} with the mesh down, must be under 2 s"
        );
        let _ = session.close();

        // (b) A real loopback Headscale appears on the dead URL. The supervisor's
        // retry joins it and the mesh listener comes up by itself.
        let owner_dir = work.join("dead-owner");
        std::fs::create_dir_all(&owner_dir).unwrap();
        let mut config =
            rhydesk_mesh::config::OwnerConfig::new(dead_url.clone(), owner_dir.clone());
        config.listen_addr = format!("127.0.0.1:{dead_port}");
        config.grpc_listen_addr = format!("127.0.0.1:{}", dead_port + 1);
        std::fs::write(
            owner_dir.join("config.yaml"),
            rhydesk_mesh::config::render_headscale_config(&config),
        )
        .unwrap();
        std::fs::write(
            owner_dir.join("policy.hujson"),
            format!(
                concat!(
                    "{{\n  \"acls\": [\n",
                    "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                    "      \"src\": [\"mesh-dead@\"],\n      \"dst\": [\"mesh-peer@:{port}\"]\n    }},\n",
                    "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                    "      \"src\": [\"mesh-peer@\"],\n      \"dst\": [\"mesh-dead@:{port}\"]\n    }}\n",
                    "  ]\n}}\n"
                ),
                port = MESH_DESK_PORT
            ),
        )
        .unwrap();
        std::fs::copy(tls.join("cert.pem"), owner_dir.join("cert.pem")).unwrap();
        std::fs::copy(tls.join("key.pem"), owner_dir.join("key.pem")).unwrap();

        let headscale = mesh_headscale_binary();
        let config_path = owner_dir.join("config.yaml");
        let mut owner = rhydesk_mesh::spawn_pinned(&headscale, &config_path)
            .expect("the loopback Headscale must start on the dead URL");
        mesh_wait_ready(&headscale, &config_path);
        let key_dead = mesh_preauth_key(&headscale, &config_path, "mesh-dead");
        let key_peer = mesh_preauth_key(&headscale, &config_path, "mesh-peer");

        // Hand the invite to the supervisor; it retries and the mesh comes up.
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        control.join(&dead_url, &key_dead, Some(reply_tx));
        let outcome = reply_rx
            .recv_timeout(Duration::from_secs(90))
            .expect("the join must report an outcome once Headscale appears");
        let address = match outcome {
            crate::mesh::MeshOutcome::Joined(addr) => addr,
            other => panic!("the join must succeed once Headscale appears, got {other:?}"),
        };

        // A peer joins the same mesh and dials the dead host over it: the mesh
        // listener the supervisor brought up answers, and a frame arrives.
        let dir_peer = work.join("dead-peer");
        std::fs::create_dir_all(&dir_peer).unwrap();
        let run_peer =
            crate::mesh::join(&dir_peer, &dead_url, &key_peer, "mesh-peer", MESH_DESK_PORT)
                .expect("the peer must join the mesh");
        queue.push(crate::protocol::Frame::new(
            0,
            0,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        let mut stream = None;
        let deadline = Instant::now() + Duration::from_secs(60);
        while stream.is_none() {
            assert!(
                Instant::now() < deadline,
                "the peer must dial the dead host over the mesh"
            );
            match run_peer
                .node
                .dial_tcp(&format!("{address}:{MESH_DESK_PORT}"))
            {
                Ok(s) => stream = Some(s),
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
        let (mut mesh_session, mesh_consent) = establish_on(
            stream.unwrap(),
            &peer,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .expect("the session over the mesh must establish");
        assert!(mesh_consent.is_approved());
        let frame = receive_frame(&mut mesh_session, 30);
        assert_eq!(
            frame.seq, 0,
            "the frame must arrive over the mesh the supervisor brought up"
        );

        owner.kill().unwrap();
        owner.wait().unwrap();
        hub.stop();
        testutil::cleanup(&dir);
        testutil::cleanup(&dir_peer);
        testutil::cleanup(&owner_dir);
    }

    /// Task rk3o step 7: the app side joins and dials host B through its own
    /// running daemon's control channel (steps 4 and 5) and receives a frame,
    /// while that daemon also answers a visitor on its LAN listener. Runs in the
    /// re-exec'd run so the owner CA is in SSL_CERT_FILE before the process
    /// starts.
    #[cfg(feature = "integration")]
    #[test]
    fn app_joins_and_dials_host_b_through_its_daemon() {
        let Some(work) = std::env::var_os(MESH_WORK_ENV) else {
            return; // the parent re-execs; the real run happens in the child
        };
        let work = PathBuf::from(work);
        // Serialize against the other mesh gates so they do not run at once.
        let _serial = crate::mesh::TSNET_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tls = work.join("tls");
        let headscale_port: u16 = MESH_CONTROL_PORT + 30;
        let control_port: u16 = MESH_CONTROL_PORT + 20;
        let control_url = format!("https://127.0.0.1:{headscale_port}");

        // Host A: the machine whose daemon the app runs on. It grants the LAN
        // visitor so the daemon can answer it.
        let dir_a = work.join("rk3o-host-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let host_a = rhydesk_identity::Identity::generate();
        let host_a_key = host_a.public_key();
        let host_a_keys = rhydesk_transport::StaticKeys::generate();
        let visitor = rhydesk_identity::Identity::generate();
        rhydesk_directory::GrantStore::open(&dir_a)
            .unwrap()
            .issue(
                *host_a.device_id(),
                *visitor.device_id(),
                "Visitor",
                view_and_control(),
                None,
            )
            .unwrap();
        let queue_a = Arc::new(crate::source::FrameQueue::new());
        let ui_a = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        // The identity the hub owns; a copy drives the dial and the host B grant.
        let host_a_dial = host_a.clone();
        let (hub_a, lan_a) = spawn_hub(
            &dir_a,
            host_a,
            &host_a_keys,
            ui_a,
            Arc::clone(&queue_a) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        // Host A's daemon: the mesh supervisor and the control channel the app
        // speaks to.
        let mesh_a = crate::mesh::spawn(
            hub_a.clone(),
            dir_a.clone(),
            MESH_DESK_PORT,
            "mesh-a".to_string(),
            None,
        );
        let control_a = crate::control::spawn(control_port, hub_a.clone(), mesh_a)
            .expect("the control channel must start");

        // The owner's loopback Headscale on a port away from the other gates.
        let owner_dir = work.join("rk3o-owner");
        std::fs::create_dir_all(&owner_dir).unwrap();
        let mut config =
            rhydesk_mesh::config::OwnerConfig::new(control_url.clone(), owner_dir.clone());
        config.listen_addr = format!("127.0.0.1:{headscale_port}");
        config.grpc_listen_addr = format!("127.0.0.1:{}", headscale_port + 1);
        std::fs::write(
            owner_dir.join("config.yaml"),
            rhydesk_mesh::config::render_headscale_config(&config),
        )
        .unwrap();
        std::fs::write(
            owner_dir.join("policy.hujson"),
            format!(
                concat!(
                    "{{\n  \"acls\": [\n",
                    "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                    "      \"src\": [\"mesh-a@\"],\n      \"dst\": [\"mesh-b@:{port}\"]\n    }},\n",
                    "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                    "      \"src\": [\"mesh-b@\"],\n      \"dst\": [\"mesh-a@:{port}\"]\n    }}\n",
                    "  ]\n}}\n"
                ),
                port = MESH_DESK_PORT
            ),
        )
        .unwrap();
        std::fs::copy(tls.join("cert.pem"), owner_dir.join("cert.pem")).unwrap();
        std::fs::copy(tls.join("key.pem"), owner_dir.join("key.pem")).unwrap();
        let headscale = mesh_headscale_binary();
        let config_path = owner_dir.join("config.yaml");
        let mut owner = rhydesk_mesh::spawn_pinned(&headscale, &config_path)
            .expect("the loopback Headscale must start");
        mesh_wait_ready(&headscale, &config_path);
        let key_a = mesh_preauth_key(&headscale, &config_path, "mesh-a");
        let key_b = mesh_preauth_key(&headscale, &config_path, "mesh-b");

        // A visitor connects to host A's LAN listener while the mesh work runs:
        // the daemon answers it on the same hub that serves the mesh dial.
        let visitor_handle = std::thread::spawn(move || {
            let (visitor_session, visitor_consent) = establish(
                &lan_a,
                &visitor,
                host_a_key,
                host_a_keys.public(),
                &["view", "control"],
            )
            .expect("the daemon must answer a LAN visitor while the mesh dial runs");
            assert!(visitor_consent.is_approved());
            visitor_session
        });

        // The app joins host A through the daemon's control channel (step 5: the
        // asker hears the result in one line).
        let mut app = Link::tcp(
            TcpStream::connect(control_a.addr).expect("the app must reach the control channel"),
        );
        write_control_hello(&mut app, &control_a.token, crate::control::Role::Command);
        control_send(
            &mut app,
            &crate::control::UiCommand::MeshJoin {
                server: control_url.clone(),
                key: key_a,
            },
        );
        let join_reply = control_read_reply(&mut app);
        assert!(
            join_reply.ok,
            "the join through the daemon must succeed, got {join_reply:?}"
        );
        assert!(
            crate::mesh::load(&dir_a).is_some(),
            "host A's record must be saved once it joined"
        );

        // Host B joins and answers mesh sessions; it grants host A so host A's
        // controller is accepted at hello over the mesh.
        let dir_b = work.join("rk3o-host-b");
        std::fs::create_dir_all(&dir_b).unwrap();
        let host_b = rhydesk_identity::Identity::generate();
        let host_b_key = host_b.public_key();
        let host_b_keys = rhydesk_transport::StaticKeys::generate();
        rhydesk_directory::GrantStore::open(&dir_b)
            .unwrap()
            .issue(
                *host_b.device_id(),
                *host_a_dial.device_id(),
                "Host A",
                view_and_control(),
                None,
            )
            .unwrap();
        let queue_b = Arc::new(crate::source::FrameQueue::new());
        let ui_b = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub_b, _lan_b) = spawn_hub(
            &dir_b,
            host_b,
            &host_b_keys,
            ui_b,
            Arc::clone(&queue_b) as Arc<dyn crate::source::FrameSource>,
            Arc::new(crate::source::NoopInputSink),
        );
        let run_b = crate::mesh::join(&dir_b, &control_url, &key_b, "mesh-b", MESH_DESK_PORT)
            .expect("host B must join the owner's mesh");
        hub_b.set_mesh_listener(run_b.sessions);
        let address_b = run_b.member.address;

        // The app dials host B through its own daemon (step 4): one reply line,
        // then the connection is relayed to host B and the app uses that stream.
        let mut dialer = Link::tcp(
            TcpStream::connect(control_a.addr).expect("the app must reach the control channel"),
        );
        write_control_hello(&mut dialer, &control_a.token, crate::control::Role::Command);
        control_send(
            &mut dialer,
            &crate::control::UiCommand::MeshDial {
                addr: format!("{address_b}:{MESH_DESK_PORT}"),
            },
        );
        let dial_reply = control_read_reply(&mut dialer);
        assert!(
            dial_reply.ok,
            "the dial through the daemon must succeed, got {dial_reply:?}"
        );
        queue_b.push(crate::protocol::Frame::new(
            0,
            0,
            640,
            480,
            vec![0x5A; 40_000],
        ));
        let (mut session, consent) = establish_on(
            dialer,
            &host_a_dial,
            host_b_key,
            host_b_keys.public(),
            &["view", "control"],
        )
        .expect("the session over the mesh through the daemon must establish");
        assert!(consent.is_approved());
        let frame = receive_frame(&mut session, 30);
        assert_eq!(
            frame.seq, 0,
            "the frame must arrive over the mesh through the daemon"
        );

        // The visitor the daemon answered while the mesh work ran.
        let mut visitor_session = visitor_handle
            .join()
            .expect("the visitor session must not panic");
        let _ = visitor_session.close();

        owner.kill().unwrap();
        owner.wait().unwrap();
        hub_a.stop();
        hub_b.stop();
        testutil::cleanup(&dir_a);
        testutil::cleanup(&dir_b);
        testutil::cleanup(&owner_dir);
    }

    /// Open a control connection with the hello line (token and role).
    #[cfg(feature = "integration")]
    fn write_control_hello(stream: &mut TcpStream, token: &str, role: crate::control::Role) {
        use std::io::Write;
        let hello = crate::control::Hello {
            token: token.to_string(),
            role,
        };
        let mut line = serde_json::to_string(&hello).unwrap();
        line.push('\n');
        stream.write_all(line.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    /// Send one command line over a control connection.
    #[cfg(feature = "integration")]
    fn control_send(stream: &mut TcpStream, command: &crate::control::UiCommand) {
        use std::io::Write;
        let mut line = serde_json::to_string(command).unwrap();
        line.push('\n');
        stream.write_all(line.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    /// Read one reply line over a control connection, byte by byte so nothing
    /// past the line is buffered away before the relayed session begins.
    #[cfg(feature = "integration")]
    fn control_read_reply(stream: &mut TcpStream) -> crate::control::MeshReply {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        stream.set_read_timeout(Some(Duration::from_secs(90))).ok();
        loop {
            match stream.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    buf.push(byte[0]);
                }
                Err(_) => break,
            }
        }
        serde_json::from_slice(&buf).unwrap_or_else(|_| crate::control::MeshReply::err("no reply"))
    }

    /// Receive one complete frame, waiting up to `seconds` for it.
    #[cfg(feature = "integration")]
    fn receive_frame(session: &mut Session<TcpStream>, seconds: u64) -> Frame {
        let mut assembler = FrameAssembler::new();
        let mut buffer = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline {
            if session.recv(&mut buffer).is_ok() {
                if let Some(frame) = assembler.feed(&buffer).unwrap() {
                    return frame;
                }
            }
        }
        panic!("no frame arrived within {seconds}s");
    }

    /// The test-only ACL: the viewer and host B may reach host A on the desk
    /// port, TCP only, both directions.
    #[cfg(feature = "integration")]
    fn mesh_policy() -> String {
        format!(
            concat!(
                "{{\n  \"acls\": [\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"mesh-viewer@\"],\n      \"dst\": [\"mesh-a@:{port}\"]\n    }},\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"mesh-a@\"],\n      \"dst\": [\"mesh-viewer@:{port}\"]\n    }},\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"mesh-b@\"],\n      \"dst\": [\"mesh-a@:{port}\"]\n    }},\n",
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
                "      \"src\": [\"mesh-a@\"],\n      \"dst\": [\"mesh-b@:{port}\"]\n    }}\n",
                "  ]\n}}\n"
            ),
            port = MESH_DESK_PORT
        )
    }

    /// The work directory for one run: under target/ (the repo's build area,
    /// never /tmp which is RAM on this machine), unique per run and
    /// canonicalised so headscale's unix socket path fits the kernel's limit.
    #[cfg(feature = "integration")]
    fn mesh_work_dir() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/rk3m")
            .join(format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// The throwaway TLS material: a CA and a server certificate covering
    /// 127.0.0.1 and localhost, generated with openssl like the VM gate does.
    #[cfg(feature = "integration")]
    fn mesh_generate_tls(work: &Path) {
        let tls = work.join("tls");
        std::fs::create_dir_all(&tls).unwrap();
        let path = |name: &str| tls.join(name).to_string_lossy().into_owned();
        let run = |args: &[&str]| {
            let status = std::process::Command::new("openssl").args(args).status();
            assert!(
                status.map(|s| s.success()).unwrap_or(false),
                "openssl {args:?} failed - the test needs openssl on PATH"
            );
        };
        run(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "2",
            "-keyout",
            &path("ca.key"),
            "-out",
            &path("ca.pem"),
            "-subj",
            "/CN=rhydesk-mesh-ca",
        ]);
        run(&[
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &path("key.pem"),
            "-out",
            &path("server.csr"),
            "-subj",
            "/CN=127.0.0.1",
        ]);
        std::fs::write(
            tls.join("san.ext"),
            "subjectAltName=IP:127.0.0.1,DNS:localhost\n",
        )
        .unwrap();
        run(&[
            "x509",
            "-req",
            "-in",
            &path("server.csr"),
            "-CA",
            &path("ca.pem"),
            "-CAkey",
            &path("ca.key"),
            "-CAcreateserial",
            "-out",
            &path("cert.pem"),
            "-days",
            "2",
            "-extfile",
            &path("san.ext"),
        ]);
    }

    /// The first run hands the re-exec'd process the work directory and the CA
    /// in SSL_CERT_FILE at startup, then reports the child's status as ours.
    #[cfg(feature = "integration")]
    fn mesh_reexec_with_ca(work: &Path) -> ! {
        let ca = work.join("tls").join("ca.pem");
        let exe = std::env::current_exe().expect("the test binary must know its own path");
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let status = std::process::Command::new(exe)
            .args(&args)
            .env("SSL_CERT_FILE", &ca)
            .env(MESH_WORK_ENV, work)
            .status()
            .expect("the re-exec'd test run must start");
        std::fs::remove_dir_all(work).ok();
        std::process::exit(status.code().unwrap_or(1));
    }

    /// The first run hands the re-exec'd process the work directory and the CA
    /// in SSL_CERT_FILE, inside a fresh network namespace (issue #39 step 4):
    /// the owner, the hosts and the client all sit on this machine's loopback
    /// and nothing else, so the test decides its own routes. Loopback comes up
    /// inside the namespace, and a private veth pair with a default route gives
    /// the namespace a routing table of its own - without one, the embedded
    /// Tailscale client hangs in StartLoginInteractive instead of reaching the
    /// loopback control plane. The veth stays inside the namespace (its peer is
    /// on the same veth), so the client still cannot reach the host's LAN
    /// address: only the loopback mesh and a dead default route exist.
    #[cfg(feature = "integration")]
    fn mesh_reexec_in_netns(work: &Path) -> ! {
        let ca = work.join("tls").join("ca.pem");
        let exe = std::env::current_exe().expect("the test binary must know its own path");
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let status = std::process::Command::new("unshare")
            .args([
                "-Urn",
                "sh",
                "-c",
                "ip link set lo up 2>/dev/null; \
                 ip link add veth0 type veth peer name veth1 2>/dev/null; \
                 ip addr add 10.9.0.1/24 dev veth0 2>/dev/null; \
                 ip addr add 10.9.0.2/24 dev veth1 2>/dev/null; \
                 ip link set veth0 up 2>/dev/null; \
                 ip link set veth1 up 2>/dev/null; \
                 ip route add default via 10.9.0.2 2>/dev/null; \
                 exec \"$0\" \"$@\"",
                exe.to_str().expect("the test binary path must be UTF-8"),
            ])
            .args(&args)
            .env("SSL_CERT_FILE", &ca)
            .env(MESH_WORK_ENV, work)
            .status()
            .expect("the re-exec'd test run must start inside a network namespace");
        std::fs::remove_dir_all(work).ok();
        std::process::exit(status.code().unwrap_or(1));
    }

    /// The pinned Headscale binary, fetched (sha256-verified by the script) if
    /// this checkout does not have it yet.
    #[cfg(feature = "integration")]
    fn mesh_headscale_binary() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/headscale");
        let asset = format!(
            "headscale_{}_linux_amd64",
            rhydesk_mesh::HEADSCALE_VERSION.trim_start_matches('v')
        );
        let binary = dir.join(&asset);
        if binary.is_file() {
            return binary;
        }
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/fetch-headscale.sh");
        let status = std::process::Command::new("bash")
            .arg(&script)
            .arg(&dir)
            .status()
            .expect("scripts/fetch-headscale.sh must be runnable");
        assert!(status.success(), "fetch-headscale.sh failed");
        assert!(
            binary.is_file(),
            "the pinned headscale binary must exist after the fetch"
        );
        binary
    }

    /// Wait until the owner's Headscale answers the CLI (its unix socket up).
    #[cfg(feature = "integration")]
    fn mesh_wait_ready(binary: &Path, config: &Path) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if mesh_probe_cli(binary, config).is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        panic!("the owner's loopback Headscale never became ready");
    }

    /// The CLI as a readiness probe: `None` until the owner's socket answers.
    #[cfg(feature = "integration")]
    fn mesh_probe_cli(binary: &Path, config: &Path) -> Option<()> {
        let output = std::process::Command::new(binary)
            .arg("-c")
            .arg(config)
            .arg("-o")
            .arg("json")
            .arg("users")
            .arg("list")
            .output()
            .ok()?;
        output.status.success().then_some(())
    }

    /// One mesh user and one single-use preauth key, like the owner PC's invite.
    #[cfg(feature = "integration")]
    fn mesh_preauth_key(binary: &Path, config: &Path, name: &str) -> String {
        let created = mesh_headscale_cli(binary, config, &["users", "create", name]);
        let user: serde_json::Value = serde_json::from_str(&created)
            .unwrap_or_else(|e| panic!("headscale users create ({e}): {created}"));
        let user_id = user
            .get("id")
            .and_then(|v| v.as_u64())
            .unwrap_or_else(|| panic!("the headscale CLI did not report the user's id: {created}"));
        let key = mesh_headscale_cli(
            binary,
            config,
            &[
                "preauthkeys",
                "create",
                "--user",
                &user_id.to_string(),
                "--expiration",
                "24h",
            ],
        );
        let key: serde_json::Value = serde_json::from_str(&key)
            .unwrap_or_else(|e| panic!("headscale preauthkeys create ({e}): {key}"));
        key.get("key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| panic!("the headscale CLI did not report the preauth key: {key}"))
    }

    /// Run the headscale CLI and require success.
    #[cfg(feature = "integration")]
    fn mesh_headscale_cli(binary: &Path, config: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new(binary)
            .arg("-c")
            .arg(config)
            .arg("-o")
            .arg("json")
            .args(args)
            .output()
            .expect("the headscale CLI must run");
        assert!(
            output.status.success(),
            "headscale {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Keeps the headscale child alive until the test ends.
    #[cfg(feature = "integration")]
    struct MeshGuard {
        child: Option<std::process::Child>,
        work: PathBuf,
    }

    #[cfg(feature = "integration")]
    impl Drop for MeshGuard {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.work);
        }
    }
    #[test]
    fn control_taken_away_on_a_silent_screen_drops_the_very_next_input() {
        // Nothing wakes the pump between the change and the input: it must not
        // judge the input by the rights it read before it went to sleep.
        let dir = testutil::temp_dir("narrowed-while-idle");
        let host = Identity::generate();
        let host_id = *host.device_id();
        let host_key = host.public_key();
        let host_keys = StaticKeys::generate();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();
        let issue = |scope| {
            GrantStore::open(&dir)
                .unwrap()
                .issue(host_id, controller_id, "Road laptop", scope, None)
                .unwrap();
        };
        issue(view_and_control());

        let (tx, rx) = mpsc::channel();
        let ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let (hub, addr) = spawn_hub(
            &dir,
            host,
            &host_keys,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(ChannelSink { tx }),
        );
        let (mut session, consent) = establish(
            &addr,
            &controller,
            host_key,
            host_keys.public(),
            &["view", "control"],
        )
        .unwrap();
        assert!(consent.is_approved());
        let event = InputEvent::PointerMove { x: 1, y: 2 };
        send_input(&mut session, &event);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), event);

        issue(ScopeFlags::from_flags([ScopeFlag::View]));
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub
            .current_grant(&controller_id)
            .unwrap()
            .scope()
            .has(ScopeFlag::Control)
        {
            assert!(Instant::now() < deadline, "the hub never saw the new grant");
            std::thread::sleep(Duration::from_millis(5));
        }

        send_input(&mut session, &event);
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_err(),
            "input was applied after control was taken away"
        );
        hub.stop();
        testutil::cleanup(&dir);
    }

    #[test]
    fn mesh_key_issued_to_standing_phone_without_via() {
        // qr3b step 7: a view-only phone paired directly by QR (standing, no via)
        // gets a mesh key.
        let dir = testutil::temp_dir("mesh-key-standing");
        let host = Identity::generate();
        let host_id = *host.device_id();
        let phone = Identity::generate();
        let phone_id = *phone.device_id();
        let client = Identity::generate();
        let _client_id = *client.device_id();

        // Issue a standing grant for the phone (QR pairing, no via).
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(host_id, phone_id, "Phone", view_and_control(), None, None)
            .unwrap();

        let host_keys = StaticKeys::generate();
        let _ui = Arc::new(FixedHostUi::new(ConsentDecision::approved(
            view_and_control(),
        )));
        let hub = DaemonHub::new(host, host_keys, dir.clone());

        // The phone asks for a mesh key for the client.
        let result = hub.issue_client_mesh_key(&phone_id, &phone_id, "Client");
        // It will fail because there's no mesh membership, but the grant check
        // passed (no "not allowed" error).
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("host has no mesh membership") || err.contains("no mesh owner pointer"),
            "expected mesh setup error, got: {err}"
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn mesh_key_denied_to_client_with_via() {
        // qr3b step 7: a client whose grant has `via` (passed on by a phone)
        // gets no key.
        let dir = testutil::temp_dir("mesh-key-via");
        let host = Identity::generate();
        let host_id = *host.device_id();
        let phone = Identity::generate();
        let phone_id = *phone.device_id();
        let client = Identity::generate();
        let client_id = *client.device_id();

        // Issue a standing grant for the phone.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(host_id, phone_id, "Phone", view_and_control(), None, None)
            .unwrap();
        // Issue a grant for the client with `via` the phone.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                host_id,
                client_id,
                "Client",
                view_and_control(),
                None,
                Some(phone_id),
            )
            .unwrap();

        let host_keys = StaticKeys::generate();
        let hub = DaemonHub::new(host, host_keys, dir.clone());

        // The client asks for a mesh key. Its grant has `via`, so it's denied.
        let result = hub.issue_client_mesh_key(&client_id, &client_id, "Client");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not allowed"),
            "expected 'not allowed', got: {err}"
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn mesh_key_denied_to_non_standing_grant() {
        // qr3b step 7: a device with a non-standing grant (consent prompt, not
        // QR pairing) gets no key.
        let dir = testutil::temp_dir("mesh-key-non-standing");
        let host = Identity::generate();
        let host_id = *host.device_id();
        let device = Identity::generate();
        let device_id = *device.device_id();
        let client = Identity::generate();
        let _client_id = *client.device_id();

        // Issue a non-standing grant (consent, not QR).
        GrantStore::open(&dir)
            .unwrap()
            .issue(host_id, device_id, "Device", view_and_control(), None)
            .unwrap();

        let host_keys = StaticKeys::generate();
        let hub = DaemonHub::new(host, host_keys, dir.clone());

        // The device asks for a mesh key. Its grant is not standing, so denied.
        let result = hub.issue_client_mesh_key(&device_id, &device_id, "Client");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not allowed"),
            "expected 'not allowed', got: {err}"
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn mesh_key_rate_limit_eleventh_in_hour_denied() {
        // qr3b step 7: at most 10 keys in an hour per phone. The 11th is denied.
        let dir = testutil::temp_dir("mesh-key-rate-limit");
        let host = Identity::generate();
        let host_id = *host.device_id();
        let phone = Identity::generate();
        let phone_id = *phone.device_id();
        let client = Identity::generate();
        let _client_id = *client.device_id();

        // Issue a standing grant for the phone.
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(host_id, phone_id, "Phone", view_and_control(), None, None)
            .unwrap();

        let host_keys = StaticKeys::generate();
        let hub = DaemonHub::new(host, host_keys, dir.clone());

        // Issue 10 keys (all will fail on mesh setup, but the rate limit counter
        // increments).
        for _ in 0..10 {
            let _ = hub.issue_client_mesh_key(&phone_id, &phone_id, "Client");
        }

        // The 11th is denied by the rate limit.
        let result = hub.issue_client_mesh_key(&phone_id, &phone_id, "Client");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("not allowed"),
            "expected 'not allowed', got: {err}"
        );
        testutil::cleanup(&dir);
    }

    /// Issue #5 step 4, the bigboy bug: pairing stored the host's name for the
    /// laptop, so the connected notification said "bigboy is connected". The
    /// laptop's next connection corrects the list and the grant, unless the
    /// owner renamed that computer by hand.
    #[test]
    fn a_connection_corrects_a_name_pairing_stored_wrong() {
        let dir = testutil::temp_dir("correct-names");
        let host = Identity::generate();
        let laptop = Identity::generate();
        let laptop_id = *laptop.device_id();

        // What pairing stored: the host's own name for the laptop, in both lists.
        Computers::open(&dir)
            .unwrap()
            .add(PeerRecord::new(
                laptop_id,
                *laptop.public_key().as_bytes(),
                [3u8; 32],
                "bigboy",
                "bigboy",
                Platform::Linux,
            ))
            .unwrap();
        GrantStore::open(&dir)
            .unwrap()
            .issue_standing(
                *host.device_id(),
                laptop_id,
                "bigboy",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
                None,
            )
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        assert_eq!(hub.known_name(&laptop_id).as_deref(), Some("bigboy"));

        // The laptop says what it is called; both lists take that word.
        assert_eq!(
            hub.correct_names(laptop_id, "Road laptop").as_deref(),
            Some("Road laptop")
        );
        assert_eq!(hub.known_name(&laptop_id).as_deref(), Some("Road laptop"));
        let mut computers = Computers::open(&dir).unwrap();
        let record = computers.get(&laptop_id).unwrap();
        assert_eq!(record.alias(), "Road laptop");
        assert_eq!(record.advertised_name(), "Road laptop");

        // The same name again changes nothing.
        assert_eq!(hub.correct_names(laptop_id, "Road laptop"), None);

        // A name the owner chose stands against the device's own.
        computers.rename(&laptop_id, "Workshop").unwrap();
        assert_eq!(hub.correct_names(laptop_id, "Road laptop"), None);
        assert_eq!(
            Computers::open(&dir)
                .unwrap()
                .get(&laptop_id)
                .unwrap()
                .alias(),
            "Workshop"
        );
        testutil::cleanup(&dir);
    }

    /// Issue #5 step 2: what a connected computer says about itself is kept in
    /// the list, cleaned because it came from the other side, and refreshed at
    /// the next connection.
    #[test]
    fn a_connection_remembers_what_the_computer_runs() {
        let dir = testutil::temp_dir("remember-system");
        let host = Identity::generate();
        let laptop = Identity::generate();
        let laptop_id = *laptop.device_id();
        Computers::open(&dir)
            .unwrap()
            .add(PeerRecord::new(
                laptop_id,
                *laptop.public_key().as_bytes(),
                [3u8; 32],
                "Road laptop",
                "road-annex.local",
                Platform::Linux,
            ))
            .unwrap();

        let hub = DaemonHub::new(host.clone(), StaticKeys::generate(), dir.to_path_buf());
        hub.remember_system(
            laptop_id,
            &System::new("LINUX", "../etc/os-release", vec!["Debian".into()]),
        );

        let stored = Computers::open(&dir).unwrap();
        let record = stored.get(&laptop_id).unwrap();
        assert_eq!(
            record.system(),
            Some(&System::new(
                "linux",
                "..etcos-release",
                vec!["debian".to_string()]
            ))
        );
        testutil::cleanup(&dir);
    }
}
