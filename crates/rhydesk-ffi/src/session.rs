//! The in-process remote-control session bridge (task rd26): the app's
//! session screen connects, views and sends input without spawning the Unix
//! CLI or the X11 viewer. The flow follows the single flow studied in
//! docs/research/tailremote.md: Connecting -> Waiting for host approval ->
//! Viewing, one clear Disconnect, plain-language errors.
//!
//! Nothing here reimplements the session: [`rhydesk_core::client::establish`]
//! resolves the peer, races its routes, runs Noise XK pinning the stored host
//! key and waits for the host's consent; frames are reassembled with the
//! core's bounded [`FrameAssembler`], decoded by the reviewed session decoder
//! and handed to the app as BMP bytes that `dart:ui` decodes with
//! `Image.memory`. Input is bounded before send and refused when the host
//! granted no control (design 06: remote-control authorization stays
//! separate from wallet delivery). One session runs at a time: a new connect
//! or a disconnect cancels the previous one, and its thread exits on its own.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flutter_rust_bridge::frb;
use rhydesk_core::client::{
    establish_with_dial, select_peer, ClientOptions, ConnectPhase, Established, MeshJoinCallback,
};
use rhydesk_core::protocol::{
    clipboard_messages, clipboard_payload, message_kind, ClipboardReassembler, FrameAssembler,
    InputEvent, MouseButton, Warning, CLIPBOARD_TOTAL_MAX_BYTES, CODEC_H264, CODEC_VP8, CODEC_VP9,
    INPUT_TEXT_MAX_BYTES, KIND_CLIPBOARD, KIND_FRAME, KIND_INPUT, KIND_KEYFRAME, KIND_WARNING,
    WARNING_MAX_BYTES,
};
use rhydesk_core::CoreError;
use rhydesk_daemon::attempts::sanitize_name;
use rhydesk_directory::{Computers, Ticket};
use rhydesk_identity::{Identity, Vault, VaultError};
#[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
use rhydesk_session::ClipboardSync;
use rhydesk_session::{i420_to_bgra_into, DecodedFrame, StreamCodec, VideoDecoder};
use rhydesk_transport::{StaticKeys, TransportError};
use zeroize::Zeroize;

use crate::api::FfiError;
use crate::flows::WarningInfo;

/// The short note the session bar shows when a copy is too large to sync (task
/// rk3b step 6): text over [`CLIPBOARD_TOTAL_MAX_BYTES`] rides several chunked
/// messages up to that total; beyond it the copy stays local and the bar says
/// so instead of the text vanishing silently.
const CLIPBOARD_TOO_LARGE_NOTE: &str = "clipboard text is too large to sync";

/// The session is not running (task rd26).
pub const SESSION_PHASE_IDLE: &str = "idle";
/// Dialling the peer's routes and running the authenticated handshake.
pub const SESSION_PHASE_CONNECTING: &str = "connecting";
/// The session is authenticated; the host's consent decision is awaited.
pub const SESSION_PHASE_WAITING_FOR_APPROVAL: &str = "waiting_for_approval";
/// The session is live: frames arrive and input is delivered when granted.
pub const SESSION_PHASE_VIEWING: &str = "viewing";
/// The session dropped and is re-establishing (task rd28): the app keeps
/// showing the session while the host is reached again.
pub const SESSION_PHASE_RECONNECTING: &str = "reconnecting";
/// The session failed; `error` says why, in plain language.
pub const SESSION_PHASE_FAILED: &str = "failed";

/// The reconnect window (task rk11 step 10): a lost session keeps trying for
/// two minutes - a short Wi-Fi outage ends nowhere - with the pause between
/// attempts growing from [`RECONNECT_DELAY`] to [`RECONNECT_MAX_PAUSE`]. A
/// refusal by the host stays final and ends the session at once.
const RECONNECT_WINDOW: Duration = Duration::from_secs(120);

/// The first pause between reconnect attempts (task rd28), doubled each
/// attempt and capped by [`RECONNECT_MAX_PAUSE`], slept in short slices so a
/// disconnect is noticed quickly.
const RECONNECT_DELAY: Duration = Duration::from_millis(500);

/// The longest pause between reconnect attempts (task rk11 step 10): the
/// growing pause stops here, so a long outage is retried steadily.
const RECONNECT_MAX_PAUSE: Duration = Duration::from_secs(5);

/// The input queue bound (task rd28): queued input beyond this evicts the
/// oldest, so a stalled session never grows the queue without bound.
const INPUT_QUEUE_CAPACITY: usize = 64;

/// The state of the one in-app remote-control session (task rd26).
#[derive(Clone, Debug)]
pub struct SessionState {
    /// One of the `SESSION_PHASE_*` words.
    pub phase: String,
    /// The peer's display name, once connected.
    pub alias: Option<String>,
    /// The peer's device ID, once connected.
    pub device_id: Option<String>,
    /// The route dialled, "ip:port", once connected.
    pub route: Option<String>,
    /// The scope names the host granted.
    pub granted: Vec<String>,
    /// Whether the grant includes control; input is refused without it.
    pub control: bool,
    /// Whether the grant includes clipboard text (issue #20): the session bar
    /// shows the clipboard switch from this.
    pub clipboard: bool,
    /// A short note for the session bar (task rk3b step 6): set when a local
    /// copy is too large to sync, so the text does not vanish silently.
    pub clipboard_note: Option<String>,
    /// The host's red warning for a refused attempt that reached this session
    /// (qr4b step 5): the session page shows it as a red banner with one
    /// Dismiss; [`session_dismiss_warning`] clears it.
    pub warning: Option<WarningInfo>,
    /// The last failure, when the flow failed.
    pub error: Option<String>,
    /// What the peer runs (issue #5): the same `os:distro:like,like` word the
    /// computers list carries, so the session bar draws the peer's logo. `None`
    /// from a peer before that field.
    pub system: Option<String>,
    /// The way the session runs (task dp1 step 6): `"Direct (UDP)"` or
    /// `"Direct (TCP)"`, once connected. `None` before the session settles.
    pub way: Option<String>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            phase: SESSION_PHASE_IDLE.to_string(),
            alias: None,
            device_id: None,
            route: None,
            granted: Vec::new(),
            control: false,
            clipboard: false,
            clipboard_note: None,
            warning: None,
            error: None,
            system: None,
            way: None,
        }
    }
}

/// One decoded frame, lent to the app in place (task rd26): `address` and
/// `len` name packed top-down BGRA (`width * 4` bytes a row, alpha 0xFF)
/// that stays valid until the next `session_frame` call or the end of the
/// session. The app wraps it as a byte view and hands it to
/// `decodeImageFromPixels`, whose first step copies it into the engine, so
/// an 8 MB frame crosses the bridge without being serialised.
#[derive(Clone, Debug)]
pub struct FrameImage {
    /// The frame's sequence number from the host.
    pub seq: u64,
    /// The frame width in pixels.
    pub width: u32,
    /// The frame height in pixels.
    pub height: u32,
    /// Where the pixels start.
    pub address: u64,
    /// How many bytes they span: `width * height * 4`.
    pub len: u64,
}

/// One frame waiting to be delivered to the app: its pixels sit in the
/// slot's spare buffer until the lend (issue #36), so the delivery names
/// only what the app needs to wrap them.
pub(crate) struct FrameDelivery {
    pub(crate) seq: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// The newest frame for the app: each stored frame is delivered once, and a
/// newer frame supersedes an undelivered one. The BGRA pixels are converted
/// into `spare` - the buffer a previous lend freed (issue #36) - so a steady
/// session keeps two frame buffers alive instead of allocating one per
/// delivered frame.
#[derive(Default)]
pub(crate) struct FrameSlot {
    pub(crate) latest: Option<FrameDelivery>,
    /// The pixels last lent to the app; kept alive until the next lend.
    pub(crate) lent: Vec<u8>,
    /// The converted pixels waiting for the next lend: the loan that ended
    /// there becomes the next conversion's buffer (issue #36).
    pub(crate) spare: Vec<u8>,
}

impl FrameSlot {
    /// Take the newest frame and lend its pixels: the previous loan ends here
    /// and its buffer becomes the next conversion's spare.
    pub(crate) fn lend(&mut self) -> Option<FrameImage> {
        let frame = self.latest.take()?;
        std::mem::swap(&mut self.lent, &mut self.spare);
        Some(FrameImage {
            seq: frame.seq,
            width: frame.width,
            height: frame.height,
            address: self.lent.as_ptr() as u64,
            len: self.lent.len() as u64,
        })
    }
}

/// The bounded input queue (task rd28): queued input events wait for the
/// session thread; when the queue is full the oldest event is evicted and
/// the newest kept, so a stalled session never grows the queue without bound.
pub(crate) struct InputQueue {
    events: VecDeque<InputEvent>,
}

impl InputQueue {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
        }
    }

    /// Queue one event, evicting the oldest when the queue is full.
    fn push(&mut self, event: InputEvent) {
        if self.events.len() == INPUT_QUEUE_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Take every queued event, oldest first.
    fn drain(&mut self) -> Vec<InputEvent> {
        let mut events = Vec::with_capacity(self.events.len());
        events.extend(self.events.drain(..));
        events
    }
}

/// The session's clipboard plumbing (task rk3b, issue #20). On desktop it owns
/// the [`ClipboardSync`] worker that polls the viewer's desktop clipboard, puts
/// the host's text on it and reports local copies to the pump. On Android there
/// is no worker - the phone's clipboard belongs to the app - so text the host
/// copied waits in [`ClipboardHandle::remote`] for the app to take, and the
/// phone's copies ride [`ClipboardHandle::local_tx`] to the pump. `enabled` is
/// the session-bar switch (task rk3b step 3); `granted` is the host's grant.
pub(crate) struct ClipboardHandle {
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
    worker: Option<ClipboardSync>,
    remote: Arc<Mutex<Option<String>>>,
    local_tx: Sender<String>,
    local_rx: Receiver<String>,
    enabled: Arc<AtomicBool>,
    granted: Arc<AtomicBool>,
}

impl ClipboardHandle {
    fn new() -> Self {
        let (local_tx, local_rx) = std::sync::mpsc::channel();
        Self {
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
            worker: None,
            remote: Arc::new(Mutex::new(None)),
            local_tx,
            local_rx,
            enabled: Arc::new(AtomicBool::new(true)),
            granted: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether text may move now: the host granted it and the switch is on.
    fn active(&self) -> bool {
        self.granted.load(Ordering::Relaxed) && self.enabled.load(Ordering::Relaxed)
    }

    /// Start or stop this computer's clipboard worker to match. It polls the
    /// viewer's own display and never blocks the session pump; dropping it
    /// frees the selection it owns.
    fn follow_switch(&mut self) {
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
        if !self.active() {
            self.worker = None;
        } else if self.worker.is_none() {
            self.worker = Some(ClipboardSync::start(None));
        }
    }
}

/// A spawned session: its state, the frame slot, the input queue, the
/// clipboard handle, the cancel flag and the thread handle.
struct SessionRun {
    state: Arc<Mutex<SessionState>>,
    frames: Arc<Mutex<FrameSlot>>,
    inputs: Arc<Mutex<InputQueue>>,
    clipboard: Arc<Mutex<ClipboardHandle>>,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

static SESSION_RUN: Mutex<Option<SessionRun>> = Mutex::new(None);

/// Serializes the session tests: they share the run slot above, and the API
/// connect test cancels it too.
#[cfg(test)]
pub(crate) static RUN_LOCK: Mutex<()> = Mutex::new(());

/// The idle wake budget for the frame loop (task rd26): the session stream
/// wakes this often so queued input is delivered while the host is quiet.
/// Input waits for this wake, so it is short: a click leaves within 4 ms
/// instead of riding the next frame's arrival (up to 33 ms, or 50 before).
/// A timeout part-way through a record keeps what arrived.
const IDLE_POLL: Duration = Duration::from_millis(4);

/// The least time between two keyframe requests (issue #17): a decoder that
/// stays broken asks once a second, never every frame.
const KEYFRAME_REQUEST_MIN: Duration = Duration::from_secs(1);

/// Load this device's identity and its Noise static secret from the vault.
fn load_identity(dir: &Path) -> Result<(Identity, [u8; 32]), FfiError> {
    match Vault::new(dir).load() {
        Ok(pair) => Ok(pair),
        Err(VaultError::Missing) => Err(FfiError::new("complete first run before connecting")),
        Err(error) => Err(FfiError::new(error)),
    }
}

/// Start the in-app session to `name` (task rd26): load the identity, record
/// the connecting state and run the flow on its own thread. A missing vault
/// fails here with a plain-language error; everything later surfaces through
/// [`session_status`]. One session runs at a time: the previous one is
/// cancelled first and its thread exits on its own.
pub(crate) fn start_session_in(dir: &Path, name: &str) -> Result<SessionState, FfiError> {
    cancel_session_run()?;
    let (identity, mut static_secret) = load_identity(dir)?;
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let computers = Computers::open(dir).map_err(FfiError::new)?;

    let state = Arc::new(Mutex::new(SessionState {
        phase: SESSION_PHASE_CONNECTING.to_string(),
        ..Default::default()
    }));
    let frames = Arc::new(Mutex::new(FrameSlot::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let inputs = Arc::new(Mutex::new(InputQueue::new()));
    let clipboard = Arc::new(Mutex::new(ClipboardHandle::new()));
    let (thread_state, thread_frames, thread_cancel, thread_inputs, thread_clipboard) = (
        Arc::clone(&state),
        Arc::clone(&frames),
        Arc::clone(&cancel),
        Arc::clone(&inputs),
        Arc::clone(&clipboard),
    );
    let prepared = SessionInputs {
        name: name.to_string(),
        // Issue #39: what this computer calls itself in a pairing ticket; the
        // host cleans it, so the display name rides as it is.
        self_name: crate::machine::load_config(dir)?
            .map(|config| config.display_name)
            .unwrap_or_default(),
        dir: dir.to_path_buf(),
        identity,
        keys,
        computers,
    };
    // The generation is taken here, not on the thread: consecutive starts
    // must bump it in order or the generation guard below inverts.
    let generation = crate::viewerlog::session_generation();
    let handle = std::thread::spawn(move || {
        crate::viewerlog::stats_reset();
        crate::viewerlog::SESSION_ACTIVE.store(true, Ordering::Relaxed);
        run_session(
            prepared,
            thread_state,
            thread_frames,
            thread_cancel,
            thread_inputs,
            thread_clipboard,
        );
        // A session cancelled and still winding down must not clear the
        // replacement session's flag (task rd54).
        if crate::viewerlog::generation_is_current(generation) {
            crate::viewerlog::SESSION_ACTIVE.store(false, Ordering::Relaxed);
        }
    });
    let initial = state.lock().unwrap().clone();
    *SESSION_RUN.lock().unwrap() = Some(SessionRun {
        state,
        frames,
        inputs,
        clipboard,
        cancel,
        handle: Some(handle),
    });
    Ok(initial)
}

/// The prepared inputs for the session thread.
struct SessionInputs {
    name: String,
    /// What this computer calls itself in a pairing ticket (issue #39).
    self_name: String,
    /// This device's private directory: the mesh join keeps its membership
    /// record here, so a joined mesh survives a restart (issue #39 step 2).
    dir: PathBuf,
    identity: Identity,
    keys: StaticKeys,
    computers: Computers,
}

/// The session thread: establish, then pump frames and input until the
/// session ends or the caller disconnects. A dropped session reconnects a
/// bounded number of times (task rd28): the host may restart or the route may
/// change, and the state walks through reconnecting while it tries.
fn run_session(
    inputs: SessionInputs,
    state: Arc<Mutex<SessionState>>,
    frames: Arc<Mutex<FrameSlot>>,
    cancel: Arc<AtomicBool>,
    inputs_queue: Arc<Mutex<InputQueue>>,
    clipboard: Arc<Mutex<ClipboardHandle>>,
) {
    let SessionInputs {
        name,
        self_name,
        dir,
        identity,
        keys,
        mut computers,
    } = inputs;
    // Issue #33: advertise this machine's display rate and size so the host
    // can pace its capture; best effort, absent when the display does not say.
    #[cfg(all(unix, not(target_os = "android")))]
    let display = rhydesk_session::display_info(None);
    #[cfg(not(all(unix, not(target_os = "android"))))]
    let display = None;
    // Issue #39: a computer that imported a wallet bundle carries the ticket
    // for its host; the connect presents it and the host admits the phone's
    // standing grant without asking. A record without a ticket carries none,
    // and the host asks as before.
    let peer = select_peer(&computers, &name).ok();
    let ticket = peer
        .as_ref()
        .and_then(|record| record.ticket().map(|bytes| bytes.to_vec()));
    // Issue #39 step 2: when every remembered address fails, the ticket's mesh
    // block joins the owner's mesh with its single-use key and dials the host's
    // tailnet address. The membership is the daemon's when its daemon runs, the
    // app's own otherwise; the record lives beside the vault, so a joined mesh
    // survives a restart. The key is spent here and never stored.
    let hostname = self_name.clone();
    // Issue #39 step 4: whether the join ran, so the stored ticket can lose its
    // spent mesh key as soon as the computer is on the mesh.
    let joined = Arc::new(AtomicBool::new(false));
    let joined_c = Arc::clone(&joined);
    let mesh_join: MeshJoinCallback =
        Arc::new(move |login_server: &str, auth_key: &str, _alias: &str| {
            let mesh: Arc<dyn crate::meshjoin::MeshClient> = if crate::meshjoin::daemon_running() {
                Arc::new(crate::meshjoin::DaemonMeshClient::new(&dir))
            } else {
                Arc::new(crate::meshjoin::TsnetMeshClient::new(&dir))
            };
            crate::meshjoin::ensure_mesh_joined(&dir, &mesh, login_server, auth_key, &hostname)
                .map_err(|error| CoreError::Protocol(error.message()))?;
            joined_c.store(true, Ordering::Relaxed);
            Ok(Arc::new(move |addr: std::net::SocketAddr| {
                mesh.dial_tcp(addr).map(rhydesk_transport::Link::tcp)
            })
                as Arc<
                    dyn Fn(std::net::SocketAddr) -> std::io::Result<rhydesk_transport::Link>
                        + Send
                        + Sync,
                >)
        });
    let options = ClientOptions {
        name,
        host: None,
        port: None,
        rate_hz: display.map(|(rate, _, _)| rate),
        width: display.map(|(_, width, _)| width),
        height: display.map(|(_, _, height)| height),
        // Issue #38: every viewer in this codebase decodes through libvpx,
        // whose VP9 decoder reads I444 streams on Linux, Windows and Android;
        // an older host ignores the flag and sends I420.
        i444: true,
        ticket,
        self_name,
        mesh_join: Some(mesh_join),
        meeting: Vec::new(),
    };
    let mut progress = |phase: ConnectPhase| {
        let mut current = state.lock().unwrap();
        // A disconnect reset the state to idle: stay out of its way.
        if current.phase == SESSION_PHASE_IDLE {
            return;
        }
        current.phase = match phase {
            ConnectPhase::Connecting => SESSION_PHASE_CONNECTING.to_string(),
            ConnectPhase::WaitingForApproval => SESSION_PHASE_WAITING_FOR_APPROVAL.to_string(),
        };
    };
    let dial = std::sync::Arc::new(crate::meshjoin::dial_saved);
    let mut established = match establish_with_dial(
        &mut computers,
        &identity,
        &keys,
        options.clone(),
        &mut progress,
        dial,
    ) {
        Ok(established) => established,
        Err(error) => {
            if !cancel.load(Ordering::Relaxed) {
                fail(&state, error);
            }
            return;
        }
    };
    if cancel.load(Ordering::Relaxed) {
        // Disconnected while connecting: drop the session quietly.
        let _ = established.session.close();
        return;
    }
    // Issue #39 step 4: the mesh key has been spent, so the ticket this client
    // keeps loses its mesh block as soon as it has joined.
    if joined.load(Ordering::Relaxed) {
        if let Some(record) = peer.as_ref() {
            let host_device = record.device_id();
            if let Some(raw) = record.ticket().map(|bytes| bytes.to_vec()) {
                if let Ok(ticket) = Ticket::parse(&raw) {
                    if ticket.mesh().is_some() {
                        let stripped = ticket.without_mesh(&identity);
                        let _ =
                            computers.set_ticket(&host_device, stripped.signed_bytes().to_vec());
                    }
                }
            }
        }
    }
    set_viewing(&state, &established, &clipboard);
    // A short read budget wakes the loop while the host is quiet so queued
    // input is delivered (task rd26).
    if established
        .session
        .set_read_timeout(Some(IDLE_POLL))
        .is_err()
    {
        fail(&state, "the session stream failed");
        return;
    }
    loop {
        match pump(
            &mut established,
            &frames,
            &cancel,
            &inputs_queue,
            &state,
            &clipboard,
        ) {
            PumpOutcome::Cancelled => {
                let _ = established.session.close();
                break;
            }
            PumpOutcome::Failed(error) => {
                let _ = established.session.close();
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if !loss_is_retryable(&error) {
                    fail(&state, "the host ended the session");
                    break;
                }
                match reconnect(
                    &mut computers,
                    &identity,
                    &keys,
                    &options,
                    &state,
                    &cancel,
                    &inputs_queue,
                    &clipboard,
                    &SystemReconnectClock,
                ) {
                    Reconnect::Resumed(next) => established = *next,
                    Reconnect::Ended(error) => {
                        if !cancel.load(Ordering::Relaxed) {
                            fail(&state, error);
                        }
                        break;
                    }
                }
            }
        }
    }
}

/// Whether a dropped session may come back (task rd28): the peer closed or
/// the stream failed — the host may have restarted or the route may have
/// changed. A transport rejection or any other verdict is final: reconnecting
/// cannot change it.
fn loss_is_retryable(error: &TransportError) -> bool {
    matches!(error, TransportError::Closed | TransportError::Io(_))
}

/// Whether an establish failure ends the session for good (task rd28): a dial
/// loss, a transport loss and the host closing before consenting are retried;
/// everything else — a denial, a changed identity, bad keys — is a verdict
/// that retrying cannot change.
fn establish_is_final(error: &CoreError) -> bool {
    match error {
        CoreError::Io(_) => false,
        CoreError::Transport(TransportError::Closed)
        | CoreError::Transport(TransportError::Io(_)) => false,
        CoreError::Protocol(reason) if reason == "host closed before consenting" => false,
        _ => true,
    }
}

/// What a reconnect attempt produced (task rd28).
enum Reconnect {
    /// The session is live again; queued input from the lost session is stale
    /// and was dropped.
    Resumed(Box<Established>),
    /// The session ends: the error says why, in plain language.
    Ended(CoreError),
}

/// The clock the reconnect loop reads and sleeps on (task rk11 step 10): the
/// session thread uses the real monotonic clock; a test injects one whose time
/// moves forward at once, so the two-minute window costs no real seconds.
pub(crate) trait ReconnectClock: Send + Sync {
    /// A monotonic instant, comparable across calls.
    fn now(&self) -> Instant;
    /// Wait for `delay`: the real clock sleeps; a test clock only advances its
    /// own time and returns at once.
    fn sleep(&self, delay: Duration);
}

/// The real monotonic clock of the session thread. Never crosses the bridge,
/// so the code generator skips it (flutter_rust_bridge cannot parse a unit
/// struct otherwise).
#[frb(opaque)]
struct SystemReconnectClock;

impl ReconnectClock for SystemReconnectClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, delay: Duration) {
        std::thread::sleep(delay);
    }
}

/// Re-establish a dropped session (task rd28, window by task rk11 step 10):
/// wait out the pause in slices so a disconnect is noticed quickly, then
/// establish again - the phase stays reconnecting while this tries, and the
/// progress callback is inert so the app keeps showing the reconnecting state.
/// The pause grows from [`RECONNECT_DELAY`] to [`RECONNECT_MAX_PAUSE`] and the
/// loop keeps trying for [`RECONNECT_WINDOW`], so a short outage ends nowhere.
/// A final refusal ends the session at once; a disconnect ends it at once; when
/// the window runs out the last error stands.
#[allow(clippy::too_many_arguments)]
fn reconnect(
    computers: &mut Computers,
    identity: &Identity,
    keys: &StaticKeys,
    options: &ClientOptions,
    state: &Arc<Mutex<SessionState>>,
    cancel: &AtomicBool,
    inputs_queue: &Arc<Mutex<InputQueue>>,
    clipboard: &Arc<Mutex<ClipboardHandle>>,
    clock: &dyn ReconnectClock,
) -> Reconnect {
    let mut last_error = None;
    let mut pause = RECONNECT_DELAY;
    let window_end = clock.now() + RECONNECT_WINDOW;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Reconnect::Ended(CoreError::Argument("disconnected".into()));
        }
        if clock.now() >= window_end {
            break;
        }
        set_reconnecting(state);
        if sleep_slices(pause, cancel, clock) {
            return Reconnect::Ended(CoreError::Argument("disconnected".into()));
        }
        pause = (pause * 2).min(RECONNECT_MAX_PAUSE);
        match establish_with_dial(
            computers,
            identity,
            keys,
            options.clone(),
            &mut |_| {},
            std::sync::Arc::new(crate::meshjoin::dial_saved),
        ) {
            Ok(mut established) => {
                if established
                    .session
                    .set_read_timeout(Some(IDLE_POLL))
                    .is_err()
                {
                    return Reconnect::Ended(CoreError::Io(std::io::Error::other(
                        "the session stream failed",
                    )));
                }
                inputs_queue.lock().unwrap().drain();
                set_viewing(state, &established, clipboard);
                return Reconnect::Resumed(Box::new(established));
            }
            Err(error) => {
                if cancel.load(Ordering::Relaxed) {
                    return Reconnect::Ended(CoreError::Argument("disconnected".into()));
                }
                let is_final = establish_is_final(&error);
                last_error = Some(error);
                if is_final {
                    break;
                }
            }
        }
    }
    Reconnect::Ended(
        last_error.unwrap_or_else(|| CoreError::Argument("the host ended the session".into())),
    )
}

/// Sleep for `delay` in short slices so the cancel flag is noticed quickly
/// (task rd28). Returns whether the caller disconnected during the wait.
fn sleep_slices(delay: Duration, cancel: &AtomicBool, clock: &dyn ReconnectClock) -> bool {
    let mut remaining = delay;
    while !remaining.is_zero() {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let nap = remaining.min(Duration::from_millis(50));
        clock.sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
    cancel.load(Ordering::Relaxed)
}

/// Record the viewing state (task rd26, refreshed by rd28): the grant is
/// taken fresh from the establishment, so a reconnect that re-consents with
/// different scopes updates what the app may do. Task rk3b: when the grant
/// carries clipboard, the session's clipboard worker starts (desktop) or the
/// switch is on (Android), and the session-bar switch defaults to the grant.
fn set_viewing(
    state: &Arc<Mutex<SessionState>>,
    established: &Established,
    clipboard: &Arc<Mutex<ClipboardHandle>>,
) {
    let mut current = state.lock().unwrap();
    if current.phase == SESSION_PHASE_IDLE {
        return;
    }
    current.phase = SESSION_PHASE_VIEWING.to_string();
    current.alias = Some(established.alias.clone());
    current.device_id = Some(established.device_id.to_string());
    current.route = Some(established.route.to_string());
    current.granted = established.granted.clone();
    current.control = established.control;
    current.clipboard = established.clipboard;
    // Issue #5: the peer's system, cleaned when it answered, so the session bar
    // draws its logo. A peer before that field leaves it none.
    current.system = established
        .host_system
        .as_ref()
        .map(crate::api::system_word);
    // Task dp1 step 6: the way the session runs, for the session details.
    current.way = Some(established.way.to_string());
    drop(current);
    let mut handle = clipboard.lock().unwrap();
    handle
        .granted
        .store(established.clipboard, Ordering::Relaxed);
    // The session bar's switch is the user's: a reconnect leaves it alone.
    handle.follow_switch();
}

/// Record the reconnecting state (task rd28): a dropped session keeps the
/// app on the session while it re-establishes.
fn set_reconnecting(state: &Arc<Mutex<SessionState>>) {
    let mut current = state.lock().unwrap();
    if current.phase == SESSION_PHASE_IDLE {
        return;
    }
    current.phase = SESSION_PHASE_RECONNECTING.to_string();
}

/// Why the pump loop stopped (task rd28): the caller disconnects, or the
/// session died and the transport says how.
enum PumpOutcome {
    /// The caller disconnected; the session ends quietly.
    Cancelled,
    /// The session died; the error is the transport's verdict.
    Failed(TransportError),
}

/// Deliver queued input and reassemble, decode and store frames until the
/// session ends or the caller disconnects.
fn pump(
    established: &mut Established,
    frames: &Arc<Mutex<FrameSlot>>,
    cancel: &Arc<AtomicBool>,
    inputs_queue: &Arc<Mutex<InputQueue>>,
    state: &Arc<Mutex<SessionState>>,
    clipboard: &Arc<Mutex<ClipboardHandle>>,
) -> PumpOutcome {
    let mut assembler = FrameAssembler::new();
    let mut decoder: Option<VideoDecoder> = None;
    let mut codec = 0u8;
    let mut buffer = Vec::new();
    let mut shown = ShownFrame::default();
    // Task rk3b step 6: a copy over the single-message bound arrives as several
    // chunks; the reassembler collects them into one text.
    let mut clipboard_reassembler = ClipboardReassembler::default();
    // The last input this pump sent: the first frame after it is the round
    // trip the viewer can measure (task rd54).
    let mut last_input_sent: Option<Instant> = None;
    // The last keyframe request (issue #17): a decoder that cannot use a frame
    // asks the host for one, at most once per KEYFRAME_REQUEST_MIN, so a stream
    // that stays undecodable asks instead of flooding the link.
    let mut last_keyframe_request: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return PumpOutcome::Cancelled;
        }
        let events: Vec<InputEvent> = inputs_queue.lock().unwrap().drain();
        for event in events {
            // design 06: input rides only a grant that includes control.
            if !established.control {
                continue;
            }
            if let Ok(json) = serde_json::to_vec(&event) {
                let mut message = vec![KIND_INPUT];
                message.extend_from_slice(&json);
                if let Err(error) = established.session.send(&message) {
                    return PumpOutcome::Failed(error);
                }
                last_input_sent = Some(Instant::now());
            }
        }
        // Task rk3b / issue #20: a local copy leaves for the host while the
        // session holds the clipboard. Desktop: the worker's reported change.
        // Android: the phone's copy the app sent. Text over the single-message
        // bound rides several chunked messages up to the 1 MB total (step 6); a
        // copy over the total stays local and the session bar is noted. The
        // take is non-blocking, so video and input are never held up by it.
        {
            let mut handle = clipboard.lock().unwrap();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "android"))))]
            if handle.active() {
                if let Some(worker) = handle.worker.as_mut() {
                    if let Some(text) = worker.take_local_change() {
                        state.lock().unwrap().clipboard_note = None;
                        for message in clipboard_messages(&text).unwrap_or_default() {
                            if let Err(error) = established.session.send(&message) {
                                return PumpOutcome::Failed(error);
                            }
                        }
                    }
                    if worker.take_too_large() {
                        note_too_large(state);
                    }
                }
            }
            if handle.active() {
                while let Ok(text) = handle.local_rx.try_recv() {
                    if text.len() > CLIPBOARD_TOTAL_MAX_BYTES {
                        note_too_large(state);
                        continue;
                    }
                    for message in clipboard_messages(&text).unwrap_or_default() {
                        if let Err(error) = established.session.send(&message) {
                            return PumpOutcome::Failed(error);
                        }
                    }
                }
            }
        }
        match established.session.recv(&mut buffer) {
            Ok(()) => {
                let kind = match message_kind(&buffer) {
                    Ok(kind) => kind,
                    Err(_) => continue,
                };
                if kind == KIND_CLIPBOARD {
                    // Issue #20 / task rk3b: the host copied text. Desktop: the
                    // worker puts it on the viewer's clipboard. Android: it waits
                    // in the slot for the app to take. A chunked send (step 6) is
                    // reassembled, and the complete text is delivered once.
                    if let Ok(payload) = clipboard_payload(&buffer) {
                        let complete = clipboard_reassembler.push(payload);
                        let active = clipboard.lock().unwrap().active();
                        if let Some(text) = complete.filter(|_| active) {
                            #[cfg(any(
                                target_os = "windows",
                                all(unix, not(target_os = "android"))
                            ))]
                            {
                                let mut handle = clipboard.lock().unwrap();
                                if let Some(worker) = handle.worker.as_mut() {
                                    worker.set_remote(text);
                                }
                            }
                            #[cfg(not(any(
                                target_os = "windows",
                                all(unix, not(target_os = "android"))
                            )))]
                            {
                                *clipboard.lock().unwrap().remote.lock().unwrap() = Some(text);
                            }
                        }
                    }
                    continue;
                }
                if kind == KIND_WARNING {
                    // qr4b step 5: the host's red warning for a refused attempt
                    // reached the running session. Bounded by
                    // WARNING_MAX_BYTES; bad JSON is ignored, never fatal.
                    if buffer.len() <= 1 + WARNING_MAX_BYTES {
                        if let Ok(warning) = serde_json::from_slice::<Warning>(&buffer[1..]) {
                            state.lock().unwrap().warning = Some(session_warning(&warning));
                        }
                    }
                    continue;
                }
                if kind != KIND_FRAME {
                    // Endpoint hints and other in-session messages are not frames.
                    continue;
                }
                let frame = match assembler.feed(&buffer) {
                    Ok(Some(frame)) => {
                        crate::viewerlog::stats_frame_received(frame.bytes.len());
                        if let Some(sent) = last_input_sent.take() {
                            crate::viewerlog::stats_rtt(sent.elapsed().as_millis() as u64);
                        }
                        frame
                    }
                    Ok(None) => continue,
                    // A malformed frame is skipped, never fatal.
                    Err(_) => {
                        crate::viewerlog::stats_frame_dropped();
                        continue;
                    }
                };
                if decoder.is_none() || codec != frame.codec {
                    codec = frame.codec;
                    shown = ShownFrame::default();
                    decoder = match frame.codec {
                        CODEC_VP8 => VideoDecoder::new(StreamCodec::Vp8).ok(),
                        CODEC_VP9 => VideoDecoder::new(StreamCodec::Vp9).ok(),
                        CODEC_H264 => VideoDecoder::new(StreamCodec::H264).ok(),
                        _ => None,
                    };
                }
                let Some(decoded) = decoder.as_mut() else {
                    continue;
                };
                // A frame whose reference keyframe was dropped cannot be
                // decoded: skip it and wait for the next keyframe, as the CLI
                // viewer does.
                let decode_started = Instant::now();
                match decoded.decode(&frame.bytes) {
                    Ok(mut screen) => {
                        crate::viewerlog::stats_frame_decoded(
                            decode_started.elapsed().as_micros() as u64
                        );
                        // The last decoded frame is owned here: a change moves
                        // its YUV into the shown slot, not a copy (issue #36).
                        if let Some(screen) = screen.pop() {
                            if shown.replace_if_changed(screen) {
                                store_frame(&shown, frame.seq, frames);
                            }
                        }
                    }
                    Err(_) => {
                        crate::viewerlog::stats_frame_dropped();
                        // Issue #17: this frame's reference is gone, so asking
                        // the host for a keyframe resyncs the stream now
                        // instead of at the next periodic one. Bounded: one
                        // request per KEYFRAME_REQUEST_MIN.
                        let due = match last_keyframe_request {
                            Some(then) => then.elapsed() >= KEYFRAME_REQUEST_MIN,
                            None => true,
                        };
                        if due {
                            last_keyframe_request = Some(Instant::now());
                            if let Err(error) = established.session.send(&[KIND_KEYFRAME]) {
                                return PumpOutcome::Failed(error);
                            }
                        }
                    }
                }
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return PumpOutcome::Failed(error),
        }
    }
}

/// The last picture handed to the app. A static screen decodes to the same
/// picture 30 times a second; only a change is converted and delivered, so an
/// idle session costs the viewer no colour conversion and no texture upload.
/// The shown picture owns the frame's YUV: a change moves it in (issue #36),
/// it is not copied, and the exact comparison still skips an unchanged frame.
#[frb(ignore)]
#[derive(Default)]
struct ShownFrame {
    size: (u32, u32),
    yuv: Vec<u8>,
}

impl ShownFrame {
    /// Remember `screen` and say whether it differs from the last one. The
    /// frame's YUV is moved into the slot, not cloned (issue #36).
    fn replace_if_changed(&mut self, screen: DecodedFrame) -> bool {
        let size = (screen.width, screen.height);
        if size == self.size && screen.yuv == self.yuv {
            return false;
        }
        self.size = size;
        self.yuv = screen.yuv;
        true
    }
}

/// Convert the shown frame's YUV into the slot's spare buffer and store it as
/// the newest frame (issue #36): the conversion reuses the buffer a previous
/// lend freed, so a steady session allocates no frame-sized memory.
fn store_frame(shown: &ShownFrame, seq: u32, frames: &Arc<Mutex<FrameSlot>>) {
    let (width, height) = shown.size;
    let mut slot = frames.lock().unwrap();
    i420_to_bgra_into(&shown.yuv, width, height, &mut slot.spare);
    slot.latest = Some(FrameDelivery {
        seq: u64::from(seq),
        width,
        height,
    });
}

/// Record a failure in the state, unless a disconnect already reset it.
fn fail(state: &Arc<Mutex<SessionState>>, error: impl std::fmt::Display) {
    let mut current = state.lock().unwrap();
    if current.phase == SESSION_PHASE_IDLE {
        return;
    }
    current.phase = SESSION_PHASE_FAILED.to_string();
    current.error = Some(error.to_string());
}

/// Note in the state that a local copy is too large to sync (task rk3b step
/// 6), so the session bar can say so instead of the text vanishing silently.
fn note_too_large(state: &Arc<Mutex<SessionState>>) {
    let mut current = state.lock().unwrap();
    if current.phase != SESSION_PHASE_IDLE {
        current.clipboard_note = Some(CLIPBOARD_TOO_LARGE_NOTE.to_string());
    }
}

/// The session state (task rd26): the app polls this for the
/// Connecting -> Waiting for host approval -> Viewing flow.
#[frb(sync)]
pub fn session_status() -> Result<SessionState, FfiError> {
    match SESSION_RUN.lock().unwrap().as_ref() {
        Some(run) => Ok(run.state.lock().unwrap().clone()),
        None => Ok(SessionState::default()),
    }
}

/// The host's warning as the session state carries it (qr4b step 5): the
/// names are cleaned again here, so a hostile host's words stay display-safe.
fn session_warning(warning: &Warning) -> WarningInfo {
    WarningInfo {
        time: warning.time,
        who: sanitize_name(&warning.who),
        address: warning.address.clone(),
        place: sanitize_name(&warning.place),
        reason: warning.reason.clone(),
        known: warning.known,
        mesh: warning.mesh,
        device: warning.device.clone(),
        more: warning.more,
    }
}

/// Clear the session's red warning (qr4b step 5): the banner's one Dismiss.
/// The warning is the session's own state, so dismissing needs no round trip.
#[frb(sync)]
pub fn session_dismiss_warning() -> Result<(), FfiError> {
    match SESSION_RUN.lock().unwrap().as_ref() {
        Some(run) => {
            run.state.lock().unwrap().warning = None;
            Ok(())
        }
        None => Ok(()),
    }
}

/// The newest decoded frame, once per frame (task rd26): `None` when no new
/// frame has arrived since the last call. The pixels are lent, not copied:
/// see [`FrameImage`].
#[frb(sync)]
pub fn session_frame() -> Result<Option<FrameImage>, FfiError> {
    let run = SESSION_RUN.lock().unwrap();
    let Some(run) = run.as_ref() else {
        return Ok(None);
    };
    let lent = run.frames.lock().unwrap().lend();
    Ok(lent)
}

/// Queue one input event for the session thread (task rd26, gated by
/// rd28). Input rides only a live session: while the session reconnects or
/// has ended it is refused, and a grant without control refuses it too
/// (design 06).
fn send_input(event: InputEvent) -> Result<(), FfiError> {
    let run = SESSION_RUN.lock().unwrap();
    let run = run
        .as_ref()
        .ok_or_else(|| FfiError::new("no session is running"))?;
    {
        let current = run.state.lock().unwrap();
        if current.phase != SESSION_PHASE_VIEWING {
            return Err(FfiError::new("the session is not live"));
        }
        if !current.control {
            return Err(FfiError::new("the host did not grant control"));
        }
    }
    run.inputs.lock().unwrap().push(event);
    Ok(())
}

/// Move the pointer (task rd26): coordinates in host pixels.
#[frb(sync)]
pub fn session_pointer_move(x: i32, y: i32) -> Result<(), FfiError> {
    let (x, y) = (bounded_coordinate(x, "x")?, bounded_coordinate(y, "y")?);
    send_input(InputEvent::PointerMove { x, y })
}

/// Press or release a mouse button (task rd26): "left", "right" or "middle".
#[frb(sync)]
pub fn session_button(button: &str, down: bool) -> Result<(), FfiError> {
    let button = match button.trim().to_lowercase().as_str() {
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => return Err(FfiError::new("unknown mouse button")),
    };
    send_input(InputEvent::Button { button, down })
}

/// Scroll the wheel (task rd26): positive scrolls down, one wheel click per
/// unit, matching the CLI viewer's wheel-down mapping and the daemon sink.
#[frb(sync)]
pub fn session_scroll(delta: i32) -> Result<(), FfiError> {
    send_input(InputEvent::Scroll { delta })
}

/// Press or release a key (task rd26): the keysym code from the app's
/// keyboard mapping.
#[frb(sync)]
pub fn session_key(keysym: i32, down: bool) -> Result<(), FfiError> {
    let keysym =
        u32::try_from(keysym).map_err(|_| FfiError::new("the key code is out of range"))?;
    send_input(InputEvent::Key { keysym, down })
}

/// Send text (task rd26): bounded before send, as the wire enforces.
#[frb(sync)]
pub fn session_text(text: &str) -> Result<(), FfiError> {
    if text.len() > INPUT_TEXT_MAX_BYTES {
        return Err(FfiError::new(format!(
            "text exceeds {INPUT_TEXT_MAX_BYTES} bytes"
        )));
    }
    send_input(InputEvent::Text {
        text: text.to_string(),
    })
}

/// The session-bar clipboard switch (task rk3b step 3): stops or starts this
/// viewer's clipboard worker during the session. On desktop the worker owns the
/// X11 selection (stopping frees it); on Android the switch gates what the app
/// does with the phone's clipboard. Refused when the session is not live.
#[frb(sync)]
pub fn session_clipboard_set(enabled: bool) -> Result<(), FfiError> {
    let run = SESSION_RUN.lock().unwrap();
    let run = run
        .as_ref()
        .ok_or_else(|| FfiError::new("no session is running"))?;
    {
        let mut current = run.state.lock().unwrap();
        if current.phase != SESSION_PHASE_VIEWING {
            return Err(FfiError::new("the session is not live"));
        }
        current.clipboard_note = None;
    }
    let mut handle = run.clipboard.lock().unwrap();
    handle.enabled.store(enabled, Ordering::Relaxed);
    handle.follow_switch();
    Ok(())
}

/// Android (task rk3b step 4): text the host copied, for the app to put on the
/// phone's clipboard while it is in front. Pops the newest; `None` when there
/// is none. On desktop the worker puts host text on the X11 clipboard itself,
/// so this is normally unused there.
#[frb(sync)]
pub fn session_clipboard_take_remote() -> Result<Option<String>, FfiError> {
    let run = SESSION_RUN.lock().unwrap();
    let Some(run) = run.as_ref() else {
        return Ok(None);
    };
    let taken = run.clipboard.lock().unwrap().remote.lock().unwrap().take();
    Ok(taken)
}

/// Android (task rk3b step 4): the phone copied text while the app is in front.
/// It rides the session to the host; text over the 1 MB total stays local and
/// the session bar is noted. Refused when the session is not live or the
/// clipboard switch is off.
#[frb(sync)]
pub fn session_clipboard_send_local(text: &str) -> Result<(), FfiError> {
    let run = SESSION_RUN.lock().unwrap();
    let run = run
        .as_ref()
        .ok_or_else(|| FfiError::new("no session is running"))?;
    {
        let current = run.state.lock().unwrap();
        if current.phase != SESSION_PHASE_VIEWING {
            return Err(FfiError::new("the session is not live"));
        }
    }
    if !run.clipboard.lock().unwrap().active() {
        return Err(FfiError::new("clipboard is off for this session"));
    }
    if text.len() > CLIPBOARD_TOTAL_MAX_BYTES {
        note_too_large(&run.state);
        return Ok(());
    }
    run.state.lock().unwrap().clipboard_note = None;
    let _ = run
        .clipboard
        .lock()
        .unwrap()
        .local_tx
        .send(text.to_string());
    Ok(())
}

/// One pointer coordinate, bounded to the wire's u16 (task rd26).
fn bounded_coordinate(value: i32, name: &str) -> Result<u16, FfiError> {
    u16::try_from(value)
        .map_err(|_| FfiError::new(format!("the {name} coordinate is out of range")))
}

/// End the session (task rd26): one clear Disconnect. The session thread
/// notices the flag and closes the session on its own; joining here could
/// block on a handshake, so the handle is detached and the run is dropped.
#[frb(sync)]
pub fn disconnect_session() -> Result<(), FfiError> {
    cancel_session_run()
}

/// Cancel the running session, if any: the thread exits on its own and the
/// run is dropped, so a later [`session_status`] reports idle.
fn cancel_session_run() -> Result<(), FfiError> {
    if let Some(mut run) = SESSION_RUN.lock().unwrap().take() {
        run.cancel.store(true, Ordering::Relaxed);
        run.handle.take();
        run.frames.lock().unwrap().latest = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_core::protocol::{
        hex_decode, read_bounded, write_bounded, ConsentResult, Frame, Hello, HelloAck,
        HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_OBSERVED, KIND_REQUEST, KIND_TICKET,
    };
    use rhydesk_daemon::control::{Hello as DaemonHello, MeshReply, UiCommand, CONTROL_TOKEN_FILE};
    use rhydesk_directory::{
        MeshTicket, PeerRecord, Platform, ScopeFlag, ScopeFlags, Ticket, TicketId, TICKET_ID_LEN,
    };
    use rhydesk_identity::{DeviceId, VerifyingKey};
    use rhydesk_session::Encoder;
    use rhydesk_transport::{accept, Session, SessionConfig};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::mpsc;
    use std::time::Instant;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// How long the tests wait for a session thread, bounded; never sleeps.
    const TEST_DEADLINE: Duration = Duration::from_secs(10);

    /// Hold the run lock across the session tests, tolerating a poison from
    /// an earlier failed test so one failure does not cascade into the next.
    fn run_lock() -> std::sync::MutexGuard<'static, ()> {
        RUN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-session-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Spin until `check` holds, bounded by [`TEST_DEADLINE`]; never sleeps.
    fn spin_until(label: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + TEST_DEADLINE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::yield_now();
        }
    }

    /// Spin until `check` yields a value, bounded by [`TEST_DEADLINE`]; never sleeps.
    fn spin_until_value<T>(label: &str, mut check: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + TEST_DEADLINE;
        loop {
            if let Some(value) = check() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_lent_frame_stays_valid_until_the_next_take() {
        let delivery = |seq: u64| FrameDelivery {
            seq,
            width: 2,
            height: 1,
        };
        let mut slot = FrameSlot::default();
        assert!(slot.lend().is_none(), "nothing to lend yet");
        // The pump stores a frame by converting into the spare, then lends.
        slot.spare = vec![10; 8];
        slot.latest = Some(delivery(1));
        let first = slot.lend().expect("the first frame");
        assert_eq!(
            (first.seq, first.width, first.height, first.len),
            (1, 2, 1, 8)
        );
        // The pump stores a newer frame into the freed loan: the loaned
        // pixels are untouched.
        slot.spare = vec![20; 8];
        slot.latest = Some(delivery(2));
        assert_eq!(slot.lent.as_ptr() as u64, first.address);
        assert_eq!(slot.lent, vec![10; 8]);
        // No new frame: nothing is lent and the old loan stays put.
        let second = slot.lend().expect("the second frame");
        assert_eq!(second.seq, 2);
        assert_eq!(slot.lent, vec![20; 8]);
        assert!(slot.lend().is_none());
        assert_eq!(slot.lent.as_ptr() as u64, second.address);
    }

    #[test]
    fn a_static_screen_is_delivered_once() {
        let frame = |level: u8| DecodedFrame {
            width: 4,
            height: 2,
            i444: false,
            yuv: vec![level; 4 * 2 + 2 + 2],
        };
        let mut shown = ShownFrame::default();
        assert!(shown.replace_if_changed(frame(16)), "the first frame shows");
        assert!(!shown.replace_if_changed(frame(16)), "a repeat is skipped");
        assert!(shown.replace_if_changed(frame(200)), "a change shows");
        let resized = DecodedFrame {
            width: 2,
            height: 4,
            i444: false,
            yuv: vec![200; 4 * 2 + 2 + 2],
        };
        assert!(shown.replace_if_changed(resized), "a new size shows");
    }

    /// Issue #36: a changed frame's YUV moves into the shown slot - the same
    /// allocation the frame arrived with - instead of being cloned, so the
    /// duplicate check costs one comparison, not a full-frame copy.
    #[test]
    fn a_changed_frame_keeps_its_yuv_without_copying_it() {
        let mut shown = ShownFrame::default();
        let first = DecodedFrame {
            width: 4,
            height: 2,
            i444: false,
            yuv: vec![16; 12],
        };
        let first_yuv = first.yuv.as_ptr() as u64;
        assert!(shown.replace_if_changed(first));
        assert_eq!(
            shown.yuv.as_ptr() as u64,
            first_yuv,
            "the frame's own YUV buffer is kept, not a copy"
        );
        let second = DecodedFrame {
            width: 4,
            height: 2,
            i444: false,
            yuv: vec![200; 12],
        };
        let second_yuv = second.yuv.as_ptr() as u64;
        assert!(shown.replace_if_changed(second));
        assert_eq!(
            shown.yuv.as_ptr() as u64,
            second_yuv,
            "the newer frame's YUV replaces it, still without a copy"
        );
    }

    /// Issue #36: delivered frames convert into the buffer a previous lend
    /// freed, not a fresh allocation - a steady session keeps two frame
    /// buffers alive. The third delivery reuses the first's pixels.
    #[test]
    fn delivered_frames_reuse_one_bgra_buffer() {
        let frames = Arc::new(Mutex::new(FrameSlot::default()));
        let mut shown = ShownFrame::default();
        // 4x2: Y plane 8 bytes at level, U and V planes 2 bytes at 128.
        let frame = |level: u8| DecodedFrame {
            width: 4,
            height: 2,
            i444: false,
            yuv: [vec![level; 8], vec![128; 4]].concat(),
        };
        let mut addresses = Vec::new();
        let mut pixels = Vec::new();
        for (seq, level) in [16u8, 200, 16].into_iter().enumerate() {
            assert!(shown.replace_if_changed(frame(level)));
            store_frame(&shown, seq as u32, &frames);
            let image = frames.lock().unwrap().lend().expect("the frame was stored");
            assert_eq!(image.len, 4 * 2 * 4);
            addresses.push(image.address);
            pixels.push(unsafe {
                std::slice::from_raw_parts(image.address as *const u8, image.len as usize).to_vec()
            });
        }
        assert_ne!(
            addresses[0], addresses[1],
            "the second delivery uses the other buffer"
        );
        assert_eq!(
            addresses[0], addresses[2],
            "the third delivery reuses the first frame's buffer"
        );
        assert_eq!(
            pixels[0], pixels[2],
            "the reused buffer holds the right pixels"
        );
        assert_eq!(pixels[0][3], 255, "alpha is set");
        assert!(
            pixels[1][0] > pixels[0][0],
            "the brighter frame is brighter"
        );
    }

    /// Issue #36's measurement: what one changed 1440p frame costs the viewer
    /// through compare, convert and lend. Prints the numbers for the issue's
    /// record (no wall-clock assertion: this machine is shared with the model
    /// server); the structural proof is the buffer-reuse test above.
    #[test]
    fn the_viewer_delivery_of_a_1440p_frame_is_measured() {
        let (width, height) = (2560u32, 1440u32);
        let frames = Arc::new(Mutex::new(FrameSlot::default()));
        let mut shown = ShownFrame::default();
        // 30 changed frames: the luma alternates, every one differs.
        let start = Instant::now();
        for seq in 0..30u32 {
            let level = if seq % 2 == 0 { 16 } else { 200 };
            let mut yuv = vec![level; (width * height) as usize];
            yuv.extend(std::iter::repeat_n(
                128u8,
                (width * height / 4) as usize * 2,
            ));
            assert!(shown.replace_if_changed(DecodedFrame {
                width,
                height,
                i444: false,
                yuv
            }));
            store_frame(&shown, seq, &frames);
            let image = frames.lock().unwrap().lend().expect("the frame was stored");
            assert_eq!(image.len, (width * height * 4) as u64);
        }
        let per_frame = start.elapsed() / 30;
        let yuv_bytes = (width * height * 3 / 2) as u64;
        let bgra_bytes = (width * height * 4) as u64;
        eprintln!(
            "1440p60 viewer delivery, 30 changed frames: {per_frame:?} per frame; \
             per frame {yuv_bytes} B compared twice + {bgra_bytes} B converted \
             ({} MiB of traffic), two buffers reused",
            (2 * yuv_bytes + bgra_bytes) / (1024 * 1024)
        );
        assert_eq!(
            frames.lock().unwrap().spare.len(),
            bgra_bytes as usize,
            "the freed loan is the next conversion's spare"
        );
    }

    /// One encoded VP8 keyframe as a single-chunk wire message.
    fn test_frame(seq: u32) -> Vec<u8> {
        let mut encoder = Encoder::vp8(64, 48, 500).unwrap();
        let packets = encoder.encode(0, &vec![128u8; 64 * 48 * 4]).unwrap();
        Frame::with_codec(CODEC_VP8, seq, 0, 64, 48, packets[0].data.clone()).encode()
    }

    /// The fake view host's parameters: the granted scopes, the frame it ends
    /// with, the input channel, whether it waits for the controller's input,
    /// extra messages sent after the consent, and a gap slept before the last
    /// frame so a test can observe the extras first (qr4b step 6).
    struct FakeViewHost {
        scopes: Vec<String>,
        frame: Vec<u8>,
        input_seen: mpsc::Sender<InputEvent>,
        expect_input: bool,
        after_consent: Vec<Vec<u8>>,
        gap: Duration,
    }

    /// A fake host on 127.0.0.1 mirroring the daemon's side: the bounded
    /// hello, the ack, Noise XK pinning the claimed identity key, the consent
    /// decision with `scopes`, and one encoded frame. With `expect_input` it
    /// then waits for the controller's input event; with or without it, the
    /// host holds the session until the controller ends it, bounded.
    fn fake_view_host(
        host_identity: Identity,
        host_keys: StaticKeys,
        setup: FakeViewHost,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let FakeViewHost {
            scopes,
            frame,
            input_seen,
            expect_input,
            after_consent,
            gap,
        } = setup;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            assert_eq!(hello.v, HELLO_VERSION);
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            let deadline = Instant::now() + TEST_DEADLINE;
            loop {
                match session.recv(&mut buffer) {
                    Ok(()) => break,
                    Err(TransportError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for the controller's request"
                        );
                    }
                    Err(other) => panic!("the host session failed: {other}"),
                }
            }
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            message
                .extend_from_slice(&serde_json::to_vec(&ConsentResult::approved(&scopes)).unwrap());
            session.send(&message).unwrap();
            for extra in &after_consent {
                session.send(extra).unwrap();
            }
            // The gap paces the last frame after the extras, so a test can
            // observe them before the frame slot moves on (qr4b step 6).
            if !gap.is_zero() {
                std::thread::sleep(gap);
            }
            session.send(&frame).unwrap();

            if expect_input {
                // Wait for the controller's input, bounded: the quiet-session
                // wake budget must deliver it while the host sends nothing.
                let deadline = Instant::now() + TEST_DEADLINE;
                let event = loop {
                    match session.recv(&mut buffer) {
                        Ok(()) => {
                            // The controller sends its observed address right
                            // after the request, so it can ride ahead of the
                            // input.
                            if message_kind(&buffer).unwrap() == KIND_OBSERVED {
                                continue;
                            }
                            assert_eq!(message_kind(&buffer).unwrap(), KIND_INPUT);
                            break InputEvent::decode(&buffer[1..]).unwrap();
                        }
                        Err(TransportError::Io(error))
                            if error.kind() == std::io::ErrorKind::WouldBlock =>
                        {
                            assert!(Instant::now() < deadline, "timed out waiting for input");
                        }
                        Err(other) => panic!("the host session failed: {other}"),
                    }
                };
                input_seen.send(event).unwrap();
            }

            // Hold the session until the controller ends it, bounded.
            let deadline = Instant::now() + TEST_DEADLINE;
            loop {
                match session.recv(&mut buffer) {
                    Ok(()) => {}
                    Err(TransportError::Closed) => break,
                    Err(TransportError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for the session to end"
                        );
                    }
                    Err(other) => panic!("the host session failed: {other}"),
                }
            }
        });
        (format!("127.0.0.1:{port}").parse().unwrap(), handle)
    }

    /// One fake-host connection (task rd28 tests): the bounded hello, the
    /// ack, Noise XK pinning the claimed identity key, and the controller's
    /// scope request. Every connection is counted on `connections`.
    fn fake_host_connection(
        listener: &TcpListener,
        host_identity: &Identity,
        host_keys: &StaticKeys,
        connections: &AtomicUsize,
    ) -> Session<TcpStream> {
        let (mut stream, _) = listener.accept().unwrap();
        connections.fetch_add(1, Ordering::Relaxed);
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
        let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
        assert_eq!(hello.v, HELLO_VERSION);
        let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
        let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
        write_bounded(
            &mut stream,
            &serde_json::to_vec(&HelloAck::ok()).unwrap(),
            HELLO_MAX_BYTES,
        )
        .unwrap();
        let mut session = accept(
            host_identity,
            host_keys,
            &SessionConfig::new(verifying_key),
            stream,
        )
        .unwrap();
        let mut buffer = Vec::new();
        let deadline = Instant::now() + TEST_DEADLINE;
        loop {
            match session.recv(&mut buffer) {
                Ok(()) => break,
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for the controller's request"
                    );
                }
                Err(other) => panic!("the host session failed: {other}"),
            }
        }
        assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
        // The controller sends its observed address right after the request
        // (task dp2 step 5). Consume it before the caller acts, so a host that
        // closes at once does not turn the observed send into a reset. The
        // read timeout is short, so the first quiet wake ends the drain.
        loop {
            match session.recv(&mut buffer) {
                Ok(()) => {
                    if message_kind(&buffer).unwrap() == KIND_OBSERVED {
                        continue;
                    }
                    break;
                }
                Err(TransportError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break
                }
                Err(_) => break,
            }
        }
        session
    }

    /// The fake host's parameters for the reconnect tests (task rd28).
    /// `first_gate` holds the host's first connection open until the test sends
    /// on it (task rk11 step 9b): on a slow machine the host would otherwise
    /// close the first session before the test has seen the viewing state and
    /// the first frame. `second_gate` holds the host's second connection until
    /// the test sends on it (qr4b step 8): the reconnecting state then lasts as
    /// long as the test needs to see it, instead of racing the reconnect window.
    struct FakeReconnectHost {
        identity: Identity,
        keys: StaticKeys,
        scopes: Vec<String>,
        first_frame: Vec<u8>,
        second_decision: ConsentResult,
        second_frame: Option<Vec<u8>>,
        input_seen: Option<mpsc::Sender<InputEvent>>,
        connections: Arc<AtomicUsize>,
        first_gate: mpsc::Receiver<()>,
        second_gate: mpsc::Receiver<()>,
    }

    /// A fake host that takes two connections on one listener (task rd28):
    /// the first approves, sends `first_frame` and closes — the loss a
    /// reconnect must survive. The second gets `second_decision`; when it is
    /// an approval with a `second_frame`, that frame rides and one input
    /// event is awaited (reported on `input_seen`). The session then holds
    /// until the controller ends it, bounded.
    fn fake_two_connection_host(
        setup: FakeReconnectHost,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let FakeReconnectHost {
            identity: host_identity,
            keys: host_keys,
            scopes,
            first_frame,
            second_decision,
            second_frame,
            input_seen,
            connections,
            first_gate,
            second_gate,
        } = setup;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for connection in 0..2 {
                if connection == 1 {
                    // qr4b step 8: hold the second connection until the test
                    // has seen the reconnecting state, so the test never races
                    // the short reconnect window.
                    second_gate
                        .recv()
                        .expect("the test releases the second connection");
                }
                let mut session =
                    fake_host_connection(&listener, &host_identity, &host_keys, &connections);
                let mut buffer = Vec::new();
                let mut message = vec![KIND_CONSENT];
                if connection == 0 {
                    message.extend_from_slice(
                        &serde_json::to_vec(&ConsentResult::approved(&scopes)).unwrap(),
                    );
                    session.send(&message).unwrap();
                    // Approve, send the frame, then close: the session loss.
                    session.send(&first_frame).unwrap();
                    // Task rk11 step 9b: hold the connection open until the
                    // test has seen the viewing state and the first frame -
                    // on a slow machine the close would otherwise race ahead
                    // of the test's first poll.
                    first_gate
                        .recv()
                        .expect("the test releases the first connection");
                    drop(session);
                    continue;
                }
                message.extend_from_slice(&serde_json::to_vec(&second_decision).unwrap());
                session.send(&message).unwrap();
                if second_decision.is_approved() {
                    if let Some(frame) = second_frame.as_ref() {
                        session.send(frame).unwrap();
                    }
                    if let Some(input_seen) = input_seen.as_ref() {
                        let deadline = Instant::now() + TEST_DEADLINE;
                        let event = loop {
                            match session.recv(&mut buffer) {
                                Ok(()) => {
                                    // The controller's observed address can ride
                                    // ahead of the input (task dp2 step 5).
                                    if message_kind(&buffer).unwrap() == KIND_OBSERVED {
                                        continue;
                                    }
                                    assert_eq!(message_kind(&buffer).unwrap(), KIND_INPUT);
                                    break InputEvent::decode(&buffer[1..]).unwrap();
                                }
                                Err(TransportError::Io(error))
                                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                                {
                                    assert!(
                                        Instant::now() < deadline,
                                        "timed out waiting for input"
                                    );
                                }
                                Err(other) => panic!("the host session failed: {other}"),
                            }
                        };
                        input_seen.send(event).unwrap();
                    }
                }
                // Hold until the controller ends the session, bounded.
                let deadline = Instant::now() + TEST_DEADLINE;
                loop {
                    match session.recv(&mut buffer) {
                        Ok(()) => {}
                        Err(TransportError::Closed) => break,
                        Err(TransportError::Io(error))
                            if error.kind() == std::io::ErrorKind::WouldBlock =>
                        {
                            assert!(
                                Instant::now() < deadline,
                                "timed out waiting for the session to end"
                            );
                        }
                        // The controller dropping the stream ends the hold too.
                        Err(TransportError::Io(_)) => break,
                        Err(other) => panic!("the host session failed: {other}"),
                    }
                }
            }
        });
        (format!("127.0.0.1:{port}").parse().unwrap(), handle)
    }

    /// Pair a record for the fake host in `dir`'s computer list.
    fn pair_host(
        dir: &Path,
        host_device: DeviceId,
        host_public: [u8; 32],
        host_static: [u8; 32],
        host_addr: std::net::SocketAddr,
    ) {
        let mut computers = Computers::open(dir).unwrap();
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
            .add_route(&host_device, &host_addr.to_string())
            .unwrap();
    }

    #[test]
    fn the_session_connects_views_a_frame_delivers_input_and_disconnects() {
        // task rd26: the whole in-app flow on a fake host — Connecting ->
        // Waiting for host approval -> Viewing, one decoded frame delivered
        // once as BGRA, one pointer move delivered while the host is quiet,
        // and one clear Disconnect.
        let _lock = run_lock();
        let dir = temp_dir("lifecycle");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (input_tx, input_rx) = mpsc::channel();
        let (host_addr, host) = fake_view_host(
            host_identity,
            host_keys,
            FakeViewHost {
                scopes: vec!["view".to_string(), "control".to_string()],
                frame: test_frame(7),
                input_seen: input_tx,
                expect_input: true,
                after_consent: vec![],
                gap: Duration::ZERO,
            },
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        let state = start_session_in(&dir, "Road").unwrap();
        assert_eq!(state.phase, SESSION_PHASE_CONNECTING);

        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let viewing = session_status().unwrap();
        assert_eq!(viewing.alias.as_deref(), Some("Road"));
        assert!(viewing.control);
        assert_eq!(
            viewing.route.as_deref(),
            Some(host_addr.to_string().as_str())
        );

        let image = spin_until_value("a frame", || session_frame().unwrap());
        assert_eq!(image.seq, 7);
        assert_eq!((image.width, image.height), (64, 48));
        assert_eq!(image.len, 64 * 48 * 4, "packed BGRA, no header");
        // Each stored frame is delivered once.
        assert!(session_frame().unwrap().is_none());

        // The quiet host must still receive the pointer move: the short read
        // budget wakes the loop while the host sends nothing.
        session_pointer_move(10, 20).unwrap();
        let event = spin_until_value("the pointer move", || input_rx.try_recv().ok());
        assert_eq!(event, InputEvent::PointerMove { x: 10, y: 20 });

        disconnect_session().unwrap();
        assert_eq!(session_status().unwrap().phase, SESSION_PHASE_IDLE);
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Issue #39 step 2 on the real app path: a computer whose only remembered
    /// address is dead, with a ticket that carries a mesh block, joins the
    /// owner's mesh through its running daemon with the ticket's key and runs
    /// the session over the host's tailnet address.
    #[test]
    fn a_dead_lan_session_joins_the_mesh_through_the_daemon() {
        use std::io::{BufRead, Write};

        let _lock = run_lock();
        let dir = temp_dir("mesh-session");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();
        std::fs::write(dir.join(CONTROL_TOKEN_FILE), "00").unwrap();
        crate::machine::set_data_dir_override(Some(dir.clone()));

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let client_identity = Identity::generate();
        let client_device = DeviceId::from_public_key(client_identity.public_key().as_bytes());

        // The fake daemon answers the join with the host's tailnet address, then
        // takes the dial and becomes the host on that very stream: the bounded
        // hello, the ack, Noise XK, the ticket, the request, the consent.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon_addr = listener.local_addr().unwrap();
        crate::meshjoin::set_daemon_control_override(Some(daemon_addr));
        let host = std::thread::spawn(move || {
            // The join: the daemon spends the ticket's key and answers its
            // address. `daemon_running()` first probes the control channel with
            // a connection it closes at once, so skip any connection that
            // arrives without a hello line.
            let (mut stream, hello_buf, buf) = loop {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut hello_buf = Vec::new();
                reader.read_until(b'\n', &mut hello_buf).unwrap();
                if hello_buf.is_empty() {
                    continue;
                }
                let mut buf = Vec::new();
                reader.read_until(b'\n', &mut buf).unwrap();
                break (stream, hello_buf, buf);
            };
            let _hello: DaemonHello = serde_json::from_slice(&hello_buf).unwrap();
            match serde_json::from_slice::<UiCommand>(&buf).unwrap() {
                UiCommand::MeshJoin { server, key } => {
                    assert_eq!(server, "https://owner.example:443");
                    assert_eq!(key, "nodekey-xyz");
                    let reply = MeshReply::ok(Some("100.64.0.7".to_string()));
                    let mut line = serde_json::to_string(&reply).unwrap();
                    line.push('\n');
                    stream.write_all(line.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
                other => panic!("unexpected command: {other:?}"),
            }
            // The dial: the daemon answers ok and the stream is the host.
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut hello_buf = Vec::new();
            reader.read_until(b'\n', &mut hello_buf).unwrap();
            let _hello: DaemonHello = serde_json::from_slice(&hello_buf).unwrap();
            let mut buf = Vec::new();
            reader.read_until(b'\n', &mut buf).unwrap();
            match serde_json::from_slice::<UiCommand>(&buf).unwrap() {
                UiCommand::MeshDial { addr } => assert_eq!(addr, "100.64.0.7:21001"),
                other => panic!("unexpected command: {other:?}"),
            }
            let reply = MeshReply::ok(None);
            let mut line = serde_json::to_string(&reply).unwrap();
            line.push('\n');
            stream.write_all(line.as_bytes()).unwrap();
            stream.flush().unwrap();
            // The host session on this stream.
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            assert_eq!(hello.v, HELLO_VERSION);
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_TICKET);
            session.recv(&mut buffer).unwrap();
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            let decision = serde_json::to_vec(&ConsentResult::approved(&[
                "view".to_string(),
                "control".to_string(),
            ]))
            .unwrap();
            message.extend_from_slice(&decision);
            session.send(&message).unwrap();
        });

        // The peer's only remembered route is dead; the ticket carries the mesh
        // block, so the join callback gets the login server and the key.
        let mut computers = Computers::open(&dir).unwrap();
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
        computers.add_route(&host_device, "127.0.0.1:1").unwrap();
        let ticket = Ticket::issue(
            TicketId::from_bytes([9u8; TICKET_ID_LEN]),
            &client_identity,
            host_device,
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            Some(client_device),
            1_000_000,
            Some(MeshTicket {
                login_server: "https://owner.example:443".into(),
                auth_key: "nodekey-xyz".into(),
                host_addr: "100.64.0.7".parse().unwrap(),
            }),
        );
        computers
            .set_ticket(&host_device, ticket.signed_bytes().to_vec())
            .unwrap();

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session joins the mesh and reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let viewing = session_status().unwrap();
        assert_eq!(viewing.route.as_deref(), Some("100.64.0.7:21001"));

        // Issue #39 step 4: the key has been spent, so the ticket the client
        // keeps no longer carries it.
        let stored = Computers::open(&dir)
            .unwrap()
            .get(&host_device)
            .unwrap()
            .ticket()
            .unwrap()
            .to_vec();
        let parsed = Ticket::parse(&stored).expect("the stored ticket parses");
        assert!(parsed.mesh().is_none());
        assert!(!stored
            .windows(b"nodekey-xyz".len())
            .any(|window| window == b"nodekey-xyz"));

        disconnect_session().unwrap();
        host.join().unwrap();
        crate::meshjoin::set_daemon_control_override(None);
        crate::machine::set_data_dir_override(None);
        cleanup(&dir);
    }

    /// qr4b step 5: the host's red warning reaches the running session as its
    /// state, names cleaned again, and the one Dismiss clears it.
    #[test]
    fn the_host_warning_reaches_the_session_state_with_cleaned_names() {
        let _lock = run_lock();
        let dir = temp_dir("session-warning");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (input_tx, _input_rx) = mpsc::channel();
        let mut message = vec![KIND_WARNING];
        let warning = Warning {
            time: 1_700_000_000,
            who: "Dad's\u{202E} phone".to_string(),
            address: "203.0.113.9:51234".to_string(),
            place: "Dublin\u{2066}".to_string(),
            reason: "somebody is already connected".to_string(),
            known: false,
            mesh: false,
            device: None,
            more: 2,
        };
        message.extend_from_slice(&serde_json::to_vec(&warning).unwrap());
        let (host_addr, host) = fake_view_host(
            host_identity,
            host_keys,
            FakeViewHost {
                scopes: vec!["view".to_string()],
                frame: test_frame(7),
                input_seen: input_tx,
                expect_input: false,
                after_consent: vec![message],
                gap: Duration::ZERO,
            },
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        // The warning rides after the consent, so the pump needs one more pass.
        spin_until("the warning reaches the state", || {
            session_status().unwrap().warning.is_some()
        });
        let viewing = session_status().unwrap();
        let reached = viewing
            .warning
            .expect("the warning reached the session state");
        assert_eq!(reached.who, "Dad's phone", "the name is cleaned");
        assert_eq!(reached.place, "Dublin", "the place is cleaned");
        assert_eq!(reached.reason, "somebody is already connected");
        assert_eq!(reached.more, 2);

        session_dismiss_warning().unwrap();
        assert!(
            session_status().unwrap().warning.is_none(),
            "Dismiss clears it"
        );

        disconnect_session().unwrap();
        host.join().unwrap();
        cleanup(&dir);
    }

    /// qr4b step 5: a malformed or over-bound warning is ignored, never fatal;
    /// the session keeps running and carries no warning.
    #[test]
    fn a_bad_or_over_bound_warning_is_ignored() {
        let _lock = run_lock();
        let dir = temp_dir("session-warning-bad");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (input_tx, _input_rx) = mpsc::channel();
        let mut bad = vec![KIND_WARNING];
        bad.extend_from_slice(b"not json at all");
        let mut over = vec![KIND_WARNING];
        over.extend_from_slice(&vec![b'x'; WARNING_MAX_BYTES + 1]);
        let (host_addr, host) = fake_view_host(
            host_identity,
            host_keys,
            FakeViewHost {
                scopes: vec!["view".to_string()],
                frame: test_frame(7),
                input_seen: input_tx,
                expect_input: false,
                after_consent: vec![bad, over],
                gap: Duration::ZERO,
            },
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        assert!(
            session_status().unwrap().warning.is_none(),
            "bad and over-bound warnings are ignored"
        );

        disconnect_session().unwrap();
        host.join().unwrap();
        cleanup(&dir);
    }

    /// qr4b step 6: an older viewer ignores a message kind it does not know.
    /// The host sends kind 0x7F with 100 bytes between two frames; the session
    /// goes on and both frames arrive, in order.
    #[test]
    fn an_unknown_kind_between_frames_is_ignored_and_both_frames_arrive() {
        let _lock = run_lock();
        let dir = temp_dir("session-unknown-kind");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (input_tx, _input_rx) = mpsc::channel();

        // A frame brighter than the first, so the second differs and is
        // delivered: the slot keeps only the newest picture.
        let brighter = |seq: u32| {
            let mut encoder = Encoder::vp8(64, 48, 500).unwrap();
            let packets = encoder.encode(0, &vec![200u8; 64 * 48 * 4]).unwrap();
            Frame::with_codec(CODEC_VP8, seq, 0, 64, 48, packets[0].data.clone()).encode()
        };
        let mut unknown = vec![0x7Fu8];
        unknown.extend_from_slice(&[b'q'; 100]);

        let (host_addr, host) = fake_view_host(
            host_identity,
            host_keys,
            FakeViewHost {
                scopes: vec!["view".to_string()],
                frame: brighter(8),
                input_seen: input_tx,
                expect_input: false,
                after_consent: vec![test_frame(7), unknown],
                gap: Duration::from_millis(300),
            },
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let first = spin_until_value("the first frame", || session_frame().unwrap());
        assert_eq!(first.seq, 7, "the frame before the unknown kind arrives");
        let second = spin_until_value("the second frame", || session_frame().unwrap());
        assert_eq!(second.seq, 8, "the frame after the unknown kind arrives");

        disconnect_session().unwrap();
        host.join().unwrap();
        cleanup(&dir);
    }

    #[test]
    fn input_is_refused_when_the_host_granted_no_control() {
        // design 06 / task rd26: remote-control authorization stays separate
        // from wallet delivery — a view-only grant refuses input, while frames
        // still arrive.
        let _lock = run_lock();
        let dir = temp_dir("view-only");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (input_tx, _input_rx) = mpsc::channel();
        let (host_addr, host) = fake_view_host(
            host_identity,
            host_keys,
            FakeViewHost {
                scopes: vec!["view".to_string()],
                frame: test_frame(1),
                input_seen: input_tx,
                expect_input: false,
                after_consent: vec![],
                gap: Duration::ZERO,
            },
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let viewing = session_status().unwrap();
        assert!(!viewing.control);
        let error = session_pointer_move(1, 2).unwrap_err();
        assert_eq!(error.message, "the host did not grant control");

        // A frame still arrives on a view-only session.
        let image = spin_until_value("a frame", || session_frame().unwrap());
        assert_eq!(image.seq, 1);

        disconnect_session().unwrap();
        assert_eq!(session_status().unwrap().phase, SESSION_PHASE_IDLE);
        host.join().unwrap();
        cleanup(&dir);
    }

    #[test]
    fn a_session_without_a_first_run_fails_with_a_plain_error() {
        // task rd26: plain-language errors — connecting before first run
        // says so, in words, and spawns nothing.
        let _lock = run_lock();
        let dir = temp_dir("no-first-run");
        std::fs::create_dir_all(&dir).unwrap();

        let error = start_session_in(&dir, "Road").unwrap_err();
        assert_eq!(error.message, "complete first run before connecting");
        assert!(session_status().unwrap().phase == SESSION_PHASE_IDLE);
        cleanup(&dir);
    }

    #[test]
    fn the_input_queue_stays_bounded_and_keeps_the_newest() {
        // task rd28: a stalled session never grows the queue without bound —
        // beyond the bound the oldest events are evicted and the newest kept.
        let mut queue = InputQueue::new();
        for x in 0..(INPUT_QUEUE_CAPACITY as u16 + 36) {
            queue.push(InputEvent::PointerMove { x, y: 0 });
        }
        let events = queue.drain();
        assert_eq!(events.len(), INPUT_QUEUE_CAPACITY);
        assert_eq!(
            events.first(),
            Some(&InputEvent::PointerMove { x: 36, y: 0 })
        );
        assert_eq!(
            events.last(),
            Some(&InputEvent::PointerMove {
                x: INPUT_QUEUE_CAPACITY as u16 + 35,
                y: 0
            })
        );
    }

    #[test]
    fn the_session_reconnects_when_the_host_closes_and_reopens() {
        // task rd28: a dropped session reconnects — the host closes the first
        // session, the state walks through reconnecting (input refused while
        // it is not live), the second connection re-consents and delivers a
        // fresh frame, and input flows again.
        let _lock = run_lock();
        let dir = temp_dir("reconnect");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let connections = Arc::new(AtomicUsize::new(0));
        let (input_tx, input_rx) = mpsc::channel();
        let (first_gate_tx, first_gate_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let (host_addr, host) = fake_two_connection_host(FakeReconnectHost {
            identity: host_identity,
            keys: host_keys,
            scopes: vec!["view".to_string(), "control".to_string()],
            first_frame: test_frame(11),
            second_decision: ConsentResult::approved(&["view".to_string(), "control".to_string()]),
            second_frame: Some(test_frame(22)),
            input_seen: Some(input_tx),
            connections: Arc::clone(&connections),
            first_gate: first_gate_rx,
            second_gate: gate_rx,
        });
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let image = spin_until_value("the first frame", || session_frame().unwrap());
        assert_eq!(image.seq, 11);

        // Task rk11 step 9b: the test has seen the viewing state and the first
        // frame, so the host may now close the first connection.
        first_gate_tx.send(()).unwrap();

        // The host closed the session: the state walks through reconnecting.
        spin_until("the session reconnects", || {
            session_status().unwrap().phase == SESSION_PHASE_RECONNECTING
        });
        // Input is refused while the session is not live.
        let refused = spin_until_value("input refused while reconnecting", || {
            if session_status().unwrap().phase != SESSION_PHASE_RECONNECTING {
                return None;
            }
            Some(matches!(
                session_pointer_move(1, 2),
                Err(error) if error.message == "the session is not live"
            ))
        });
        assert!(refused);

        // qr4b step 8: the host held the second connection; release it now so
        // the reconnecting state was seen before the reconnect completed.
        gate_tx.send(()).unwrap();

        // The second connection re-consents and delivers a fresh frame.
        spin_until("the session is viewing again", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let viewing = session_status().unwrap();
        assert!(viewing.control);
        let image = spin_until_value("the second frame", || session_frame().unwrap());
        assert_eq!(image.seq, 22);

        // Input flows again after the reconnect.
        session_pointer_move(30, 40).unwrap();
        let event = spin_until_value("the pointer move after reconnect", || {
            input_rx.try_recv().ok()
        });
        assert_eq!(event, InputEvent::PointerMove { x: 30, y: 40 });

        disconnect_session().unwrap();
        assert_eq!(session_status().unwrap().phase, SESSION_PHASE_IDLE);
        assert_eq!(connections.load(Ordering::Relaxed), 2);
        host.join().unwrap();
        cleanup(&dir);
    }

    #[test]
    fn a_revoked_host_ends_the_session_without_retrying() {
        // task rd28: a refusal on the reconnect is a verdict — the session
        // ends with the host's reason, no further attempts are spent, and
        // input on the ended session is refused.
        let _lock = run_lock();
        let dir = temp_dir("revoked");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let connections = Arc::new(AtomicUsize::new(0));
        let (input_tx, _input_rx) = mpsc::channel();
        let (first_gate_tx, first_gate_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let (host_addr, host) = fake_two_connection_host(FakeReconnectHost {
            identity: host_identity,
            keys: host_keys,
            scopes: vec!["view".to_string(), "control".to_string()],
            first_frame: test_frame(1),
            second_decision: ConsentResult::denied("access revoked"),
            second_frame: None,
            input_seen: Some(input_tx),
            connections: Arc::clone(&connections),
            first_gate: first_gate_rx,
            second_gate: gate_rx,
        });
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        start_session_in(&dir, "Road").unwrap();
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        spin_until_value("the frame", || session_frame().unwrap());

        // Task rk11 step 9b: the viewing state and the frame were seen, so the
        // host may close the first connection now.
        first_gate_tx.send(()).unwrap();

        // qr4b step 8: release the host's second connection so the refusal
        // arrives; the host held it until now.
        gate_tx.send(()).unwrap();

        // The reconnect is refused: the session ends with the host's reason.
        spin_until("the session fails", || {
            session_status().unwrap().phase == SESSION_PHASE_FAILED
        });
        let failed = session_status().unwrap();
        assert_eq!(
            failed.error.as_deref(),
            Some("protocol error: host denied: access revoked")
        );

        // Input on the ended session is refused, in plain language.
        let error = session_pointer_move(1, 2).unwrap_err();
        assert_eq!(error.message, "the session is not live");

        // Exactly two host connections: the refusal spent no further attempts.
        assert_eq!(connections.load(Ordering::Relaxed), 2);

        disconnect_session().unwrap();
        assert_eq!(session_status().unwrap().phase, SESSION_PHASE_IDLE);
        host.join().unwrap();
        cleanup(&dir);
    }

    /// A clock whose time the test moves forward itself (task rk11 step 10):
    /// `sleep` records the pause and advances the fake now at once, so the
    /// two-minute window costs no real seconds.
    struct FakeReconnectClock {
        base: Instant,
        now_ms: AtomicU64,
        slept_ms: AtomicU64,
    }

    impl FakeReconnectClock {
        fn new() -> Self {
            Self {
                base: Instant::now(),
                now_ms: AtomicU64::new(0),
                slept_ms: AtomicU64::new(0),
            }
        }

        /// The milliseconds the reconnect loop has slept so far.
        fn elapsed_ms(&self) -> u64 {
            self.slept_ms.load(Ordering::Relaxed)
        }
    }

    impl ReconnectClock for FakeReconnectClock {
        fn now(&self) -> Instant {
            self.base + std::time::Duration::from_millis(self.now_ms.load(Ordering::Relaxed))
        }
        fn sleep(&self, delay: Duration) {
            let ms = delay.as_millis() as u64;
            self.now_ms.fetch_add(ms, Ordering::Relaxed);
            self.slept_ms.fetch_add(ms, Ordering::Relaxed);
        }
    }

    /// What one fake-host connection does (task rk11 step 10): `Full(frame)`
    /// approves and sends the frame, then closes - the session loss a reconnect
    /// survives; `Silent` completes the handshake and closes before consenting -
    /// the retryable establish loss.
    #[derive(Clone)]
    enum HostMove {
        Full(Vec<u8>),
        Silent,
    }

    /// A fake host that takes `plan` connections in order on one listener:
    /// each entry runs [`fake_host_connection`] and then does its move. The
    /// connections counter is returned so the test can count the attempts.
    fn fake_outage_host(
        identity: &Identity,
        keys: &StaticKeys,
        scopes: Vec<String>,
        plan: Vec<HostMove>,
    ) -> (
        std::net::SocketAddr,
        Arc<AtomicUsize>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let thread_identity = identity.clone();
        let thread_keys = StaticKeys::from_secret_bytes(*keys.secret());
        let handle = std::thread::spawn(move || {
            for move_ in plan {
                let mut session =
                    fake_host_connection(&listener, &thread_identity, &thread_keys, &counter);
                match move_ {
                    HostMove::Full(frame) => {
                        let mut message = vec![KIND_CONSENT];
                        message.extend_from_slice(
                            &serde_json::to_vec(&ConsentResult::approved(&scopes)).unwrap(),
                        );
                        session.send(&message).unwrap();
                        session.send(&frame).unwrap();
                        drop(session);
                    }
                    HostMove::Silent => drop(session),
                }
            }
        });
        (
            format!("127.0.0.1:{port}").parse().unwrap(),
            connections,
            handle,
        )
    }

    /// What [`reconnect_setup`] hands the test (task rk11 step 10).
    struct ReconnectSetup {
        state: Arc<Mutex<SessionState>>,
        cancel: AtomicBool,
        inputs: Arc<Mutex<InputQueue>>,
        clipboard: Arc<Mutex<ClipboardHandle>>,
        computers: Computers,
        identity: Identity,
        keys: StaticKeys,
        options: ClientOptions,
    }

    /// The pieces [`reconnect`] needs, wired to `dir`'s vault and a paired
    /// record for `host_addr` (task rk11 step 10 tests).
    fn reconnect_setup(
        dir: &Path,
        host_addr: std::net::SocketAddr,
        host_identity: &Identity,
        host_keys: &StaticKeys,
    ) -> ReconnectSetup {
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        pair_host(dir, host_device, host_public, host_static, host_addr);
        let (identity, mut secret) = load_identity(dir).unwrap();
        let keys = StaticKeys::from_secret_bytes(secret);
        secret.zeroize();
        let computers = Computers::open(dir).unwrap();
        let state = Arc::new(Mutex::new(SessionState {
            phase: SESSION_PHASE_VIEWING.to_string(),
            alias: None,
            device_id: None,
            route: None,
            granted: Vec::new(),
            control: false,
            clipboard: false,
            clipboard_note: None,
            warning: None,
            error: None,
            system: None,
            way: None,
        }));
        let cancel = AtomicBool::new(false);
        let inputs = Arc::new(Mutex::new(InputQueue::new()));
        let clipboard = Arc::new(Mutex::new(ClipboardHandle::new()));
        let options = ClientOptions {
            name: "Road".to_string(),
            host: None,
            port: None,
            rate_hz: None,
            width: None,
            height: None,
            i444: true,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        };
        ReconnectSetup {
            state,
            cancel,
            inputs,
            clipboard,
            computers,
            identity,
            keys,
            options,
        }
    }

    /// Task rk11 step 10: a short outage inside the two-minute window ends
    /// nowhere - the pause grows (500 ms, 1 s, 2 s, 4 s) and the fourth attempt
    /// resumes the session. The old 3 x 500 ms budget would have ended it at
    /// the third failure.
    #[test]
    fn a_short_outage_inside_the_window_does_not_end_the_session() {
        let _lock = run_lock();
        let dir = temp_dir("outage-short");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (host_addr, connections, host) = fake_outage_host(
            &host_identity,
            &host_keys,
            vec!["view".to_string(), "control".to_string()],
            vec![
                HostMove::Silent,
                HostMove::Silent,
                HostMove::Silent,
                HostMove::Full(test_frame(33)),
            ],
        );
        let ReconnectSetup {
            state,
            cancel,
            inputs,
            clipboard,
            mut computers,
            identity,
            keys,
            options,
        } = reconnect_setup(&dir, host_addr, &host_identity, &host_keys);
        let clock = FakeReconnectClock::new();
        let outcome = reconnect(
            &mut computers,
            &identity,
            &keys,
            &options,
            &state,
            &cancel,
            &inputs,
            &clipboard,
            &clock,
        );
        match outcome {
            Reconnect::Resumed(_) => {}
            Reconnect::Ended(error) => panic!("the outage did not resume: {error}"),
        }
        assert_eq!(
            clock.elapsed_ms(),
            7_500,
            "the pauses grew 500 ms, 1 s, 2 s, 4 s"
        );
        assert_eq!(connections.load(Ordering::Relaxed), 4);
        assert_eq!(state.lock().unwrap().phase, SESSION_PHASE_VIEWING);
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Task rk11 step 10: when the host never comes back the session keeps
    /// trying for the whole two-minute window with the pause capped at 5 s, and
    /// then ends with the last error. The fake clock makes the window cost no
    /// real time: 27 attempts, 122.5 s of pauses (500 ms doubling to the 5 s
    /// cap). A fixed 500 ms retry would have spent 240 attempts instead.
    #[test]
    fn the_window_exhausts_with_pauses_capped_at_five_seconds() {
        let _lock = run_lock();
        let dir = temp_dir("outage-window");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let (host_addr, connections, host) = fake_outage_host(
            &host_identity,
            &host_keys,
            vec!["view".to_string(), "control".to_string()],
            vec![HostMove::Silent; 27],
        );
        let ReconnectSetup {
            state,
            cancel,
            inputs,
            clipboard,
            mut computers,
            identity,
            keys,
            options,
        } = reconnect_setup(&dir, host_addr, &host_identity, &host_keys);
        let clock = FakeReconnectClock::new();
        let outcome = reconnect(
            &mut computers,
            &identity,
            &keys,
            &options,
            &state,
            &cancel,
            &inputs,
            &clipboard,
            &clock,
        );
        match outcome {
            Reconnect::Ended(error) => assert_eq!(
                error.to_string(),
                "protocol error: host closed before consenting",
                "the window ran out and the last error stands"
            ),
            Reconnect::Resumed(_) => panic!("the host never came back"),
        }
        assert_eq!(clock.elapsed_ms(), 122_500, "the pauses filled the window");
        assert_eq!(connections.load(Ordering::Relaxed), 27);
        host.join().unwrap();
        cleanup(&dir);
    }

    /// Task rk11 step 10: the person can cancel at once - a disconnect ends the
    /// reconnect immediately, with no pause slept and no attempt spent.
    #[test]
    fn a_cancel_ends_the_reconnect_at_once() {
        let _lock = run_lock();
        let dir = temp_dir("outage-cancel");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();
        let host_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let ReconnectSetup {
            state,
            cancel,
            inputs,
            clipboard,
            mut computers,
            identity,
            keys,
            options,
        } = reconnect_setup(&dir, host_addr, &host_identity, &host_keys);
        cancel.store(true, Ordering::Relaxed);
        let clock = FakeReconnectClock::new();
        let outcome = reconnect(
            &mut computers,
            &identity,
            &keys,
            &options,
            &state,
            &cancel,
            &inputs,
            &clipboard,
            &clock,
        );
        match outcome {
            Reconnect::Ended(error) => assert_eq!(
                error.to_string(),
                "invalid input: disconnected",
                "the cancel ends the session in plain words"
            ),
            Reconnect::Resumed(_) => panic!("the cancel ended the reconnect"),
        }
        assert_eq!(clock.elapsed_ms(), 0, "no pause was slept after the cancel");
        cleanup(&dir);
    }

    /// A fake host that also runs the clipboard both ways (task rk3b step 5):
    /// it grants `scopes`, sends one frame, pushes `host_text` to the app as
    /// chunked [`KIND_CLIPBOARD`] messages, and reassembles the app's local copy
    /// from the chunks it receives, reporting each complete text on `text_seen`.
    #[cfg(unix)]
    fn fake_clipboard_host(
        host_identity: Identity,
        host_keys: StaticKeys,
        scopes: Vec<String>,
        frame: Vec<u8>,
        host_text: String,
        text_seen: mpsc::Sender<String>,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let hello_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).unwrap();
            let hello: Hello = serde_json::from_slice(&hello_bytes).unwrap();
            assert_eq!(hello.v, HELLO_VERSION);
            let key_bytes: [u8; 32] = hex_decode(&hello.public_key).unwrap().try_into().unwrap();
            let verifying_key = VerifyingKey::from_bytes(&key_bytes).unwrap();
            write_bounded(
                &mut stream,
                &serde_json::to_vec(&HelloAck::ok()).unwrap(),
                HELLO_MAX_BYTES,
            )
            .unwrap();
            let mut session = accept(
                &host_identity,
                &host_keys,
                &SessionConfig::new(verifying_key),
                stream,
            )
            .unwrap();
            let mut buffer = Vec::new();
            let deadline = Instant::now() + TEST_DEADLINE;
            loop {
                match session.recv(&mut buffer) {
                    Ok(()) => break,
                    Err(TransportError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for the controller's request"
                        );
                    }
                    Err(other) => panic!("the host session failed: {other}"),
                }
            }
            assert_eq!(message_kind(&buffer).unwrap(), KIND_REQUEST);
            let mut message = vec![KIND_CONSENT];
            message
                .extend_from_slice(&serde_json::to_vec(&ConsentResult::approved(&scopes)).unwrap());
            session.send(&message).unwrap();
            session.send(&frame).unwrap();
            // Host -> app: the text a program on the host's desktop copied.
            for chunk in clipboard_messages(&host_text).unwrap() {
                session.send(&chunk).unwrap();
            }
            // App -> host: reassemble the app's local copy from its chunks.
            let mut reassembler = ClipboardReassembler::default();
            let deadline = Instant::now() + TEST_DEADLINE;
            loop {
                match session.recv(&mut buffer) {
                    Ok(()) => {
                        if message_kind(&buffer).unwrap() == KIND_CLIPBOARD {
                            let payload = clipboard_payload(&buffer).unwrap();
                            if let Some(text) = reassembler.push(payload) {
                                let _ = text_seen.send(text);
                            }
                        }
                    }
                    Err(TransportError::Closed) => break,
                    Err(TransportError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for the session to end"
                        );
                    }
                    Err(other) => panic!("the host session failed: {other}"),
                }
            }
        });
        (format!("127.0.0.1:{port}").parse().unwrap(), handle)
    }

    #[test]
    #[cfg(unix)]
    fn clipboard_text_pastes_both_ways_through_the_app_session() {
        // task rk3b step 5 / issue #20: text the phone copied rides the session
        // to the host in chunks, and text the host copied lands on the viewer's
        // clipboard, through the real in-app session on two private Xvfbs.
        use rhydesk_session::{
            xvfb::{x_access, Xvfb},
            ClipboardGrant, SessionClipboard,
        };
        let _access = x_access();
        let Some(app_xvfb) = Xvfb::start_unlocked() else {
            eprintln!("skipping: Xvfb not available");
            return;
        };
        let _lock = run_lock();
        // The app's clipboard worker polls `$DISPLAY`; point it at the app Xvfb.
        std::env::set_var("DISPLAY", &app_xvfb.display);
        let dir = temp_dir("clipboard-e2e");
        crate::api::complete_first_run_in(dir.to_path_buf(), "Phone").unwrap();

        let host_identity = Identity::generate();
        let host_keys = StaticKeys::generate();
        let host_public = *host_identity.public_key().as_bytes();
        let host_static = *host_keys.public();
        let host_device = DeviceId::from_public_key(&host_public);
        let (text_tx, text_rx) = mpsc::channel();
        let (host_addr, host) = fake_clipboard_host(
            host_identity,
            host_keys,
            vec![
                "view".to_string(),
                "control".to_string(),
                "clipboard".to_string(),
            ],
            test_frame(1),
            "from host".to_string(),
            text_tx,
        );
        pair_host(&dir, host_device, host_public, host_static, host_addr);

        let state = start_session_in(&dir, "Road").unwrap();
        assert_eq!(state.phase, SESSION_PHASE_CONNECTING);
        spin_until("the session reaches viewing", || {
            session_status().unwrap().phase == SESSION_PHASE_VIEWING
        });
        let viewing = session_status().unwrap();
        assert!(viewing.clipboard, "the host did not grant clipboard");
        session_clipboard_set(true).unwrap();

        // App -> host: the text the phone copied rides the session in chunks.
        session_clipboard_send_local("café ✓ 日本語\nsecond line 🎉").unwrap();
        let received = spin_until_value("the app's text on the host", || text_rx.try_recv().ok());
        assert_eq!(received, "café ✓ 日本語\nsecond line 🎉");

        // Host -> app: the text the host copied lands on the viewer's clipboard.
        let mut viewer_clip =
            SessionClipboard::new(Some(&app_xvfb.display), ClipboardGrant::Granted);
        let pasted = spin_until_value("the host's text on the viewer clipboard", || {
            viewer_clip.get_text().ok().flatten()
        });
        assert_eq!(pasted, "from host");

        disconnect_session().unwrap();
        assert_eq!(session_status().unwrap().phase, SESSION_PHASE_IDLE);
        host.join().unwrap();
        cleanup(&dir);
    }
}
