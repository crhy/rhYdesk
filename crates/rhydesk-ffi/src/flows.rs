//! The live flows the desktop app drives (task rd15): the share window, the
//! pairing ("Add computer") flow and the daemon-driven consent prompt and
//! host strip.
//!
//! Nothing here reimplements pairing. The app spawns the same `rhydesk`
//! binary the CLI and the two-VM gate use, with its stdio piped, and reads the
//! flow's lines back: the QR text and twelve words of the share window, the
//! verification phrase of the pairing, and the daemon's consent and strip
//! events over the loopback control channel. Killing the share process cancels
//! every outstanding invitation at once, because the invitation book lives in
//! that process (design 08, "Instant revoke and new QR").

use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flutter_rust_bridge::frb;

use crate::api::FfiError;
use crate::machine;
use crate::spawn;

/// The largest line the app reads from a spawned program or the control
/// channel. Untrusted input is bounded before it is parsed (AGENTS.md).
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// How long the tests wait for a spawned program or reader thread, bounded.
#[cfg(test)]
const TEST_DEADLINE: Duration = Duration::from_secs(5);

/// The share window is starting: the program is spawned, the QR is not yet.
pub const PHASE_STARTING: &str = "starting";
/// The share window is open and waiting for a claimant.
pub const PHASE_WAITING: &str = "waiting";
/// A claimant arrived; the handshake is running.
pub const PHASE_CLAIM: &str = "claim";
/// The host must answer the pairing prompt.
pub const PHASE_CONSENT: &str = "consent";
/// The pairing was approved.
pub const PHASE_APPROVED: &str = "approved";
/// The share window closed (expired, or stopped by the host).
pub const PHASE_CLOSED: &str = "closed";
/// The flow failed; `error` says why.
pub const PHASE_FAILED: &str = "failed";

/// The pairing ("Add computer") flow is starting.
pub const PAIR_PHASE_STARTING: &str = "starting";
/// The handshake ran; both sides show the same verification phrase.
pub const PAIR_PHASE_PHRASE: &str = "phrase";
/// The host approved and this machine saved it.
pub const PAIR_PHASE_PAIRED: &str = "paired";

/// One claim waiting for the host's answer (design 03 and 06).
#[derive(Clone, Debug)]
pub struct ClaimInfo {
    /// The claiming computer's name.
    pub name: String,
    /// The verification phrase both endpoints show.
    pub phrase: String,
}

/// The state of the share window (design 03).
#[derive(Clone, Debug, Default)]
pub struct ShareState {
    /// One of the `PHASE_*` words.
    pub phase: String,
    /// The QR text to render (an invitation, or a protected envelope).
    pub qr_text: Option<String>,
    /// The twelve words, only for a protected invitation.
    pub words: Option<String>,
    /// This machine's device ID.
    pub host_device_id: Option<String>,
    /// The host display name the peer sees.
    pub host_name: Option<String>,
    /// The phone's tagged mesh user name, when this share carries a mesh invite
    /// (task rd58c). Public information of the owner's mesh: safe to log.
    pub mesh_username: Option<String>,
    /// The pending phone invite's preauth key id, which the host UI's Cancel
    /// expires (task rd58c). The key itself never appears here - only its id.
    pub mesh_key_id: Option<u64>,
    /// Seconds the share window stays open.
    pub timeout_secs: Option<u64>,
    /// Whether incoming connections are off (issue #39): the share window says
    /// so before the QR is shown, because a scanned QR gets in only when the
    /// switch is on.
    pub incoming_off: bool,
    /// The claim waiting for the host's answer, when the prompt is open.
    pub claim: Option<ClaimInfo>,
    /// The last failure, when the flow failed.
    pub error: Option<String>,
}

/// The state of the pairing flow (design 02).
#[derive(Clone, Debug, Default)]
pub struct PairState {
    /// One of the `PAIR_PHASE_*` words, or [`PHASE_FAILED`].
    pub phase: String,
    /// The verification phrase both endpoints show.
    pub phrase: Option<String>,
    /// The alias this machine saved for the host.
    pub alias: Option<String>,
    /// The host's device ID.
    pub device_id: Option<String>,
    /// The granted scope names.
    pub scope: Vec<String>,
    /// The last failure, when the flow failed.
    pub error: Option<String>,
}

/// One consent request from the daemon (design 06, "Host authority").
#[derive(Clone, Debug)]
pub struct ConsentPrompt {
    /// The request id the answer must carry.
    pub id: u64,
    /// The device's name from the local inbound list.
    pub name: String,
    /// The short fingerprint of the device.
    pub fingerprint: String,
    /// The scope names the controller requested.
    pub requested: Vec<String>,
    /// The seconds the host may take before the prompt denies.
    pub timeout_secs: u64,
}

/// One "wants to connect too" line from the daemon (task qr4c step 2): one of
/// the owner's own devices is trying to connect while another session runs.
#[derive(Clone, Debug)]
pub struct ReplacePrompt {
    /// The request id the answer must carry.
    pub id: u64,
    /// The device's name from the local inbound list.
    pub name: String,
    /// The short fingerprint of the device.
    pub fingerprint: String,
    /// The seconds the host may take before the line dismisses.
    pub timeout_secs: u64,
}

/// The host strip: who is viewing this computer now (design 06).
#[derive(Clone, Debug)]
pub struct StripInfo {
    /// The controller's name.
    pub name: String,
    /// The granted scope names.
    pub scope: Vec<String>,
}

/// The host's red warning (issue #40): somebody else tried to connect while a
/// session runs, so their attempt was refused.
#[derive(Clone, Debug)]
pub struct WarningInfo {
    /// When the attempt happened, unix seconds.
    pub time: u64,
    /// Who tried: the known name for a post-handshake refusal, "says it is ...
    /// (not verified)" for a hello's unproven claim, or "Unknown device".
    pub who: String,
    /// The peer's address as the host sees it.
    pub address: String,
    /// The offline place estimate, empty when no database is present.
    pub place: String,
    /// Why the attempt was refused, in plain words.
    pub reason: String,
    /// Whether rhYdesk knows this device: a known one offers "Revoke this
    /// device", an unknown one "Block this address".
    pub known: bool,
    /// Whether the visitor came over the mesh: its block names the device,
    /// not the sentinel address every mesh device shares (qr4b step 1).
    pub mesh: bool,
    /// The device ID as hex, for the revoke action; `None` for a stranger.
    pub device: Option<String>,
    /// How many further attempts from this address were folded into this one.
    pub more: u32,
}

/// What the app has from the daemon right now.
#[derive(Clone, Debug, Default)]
pub struct UiState {
    /// Whether the control channel is connected.
    pub connected: bool,
    /// The consent prompt waiting for an answer, if any.
    pub consent: Option<ConsentPrompt>,
    /// The calm "wants to connect too" line, if one of the owner's devices is
    /// asking while another session runs (task qr4c step 2).
    pub replace: Option<ReplacePrompt>,
    /// The host strip, when a session is running.
    pub strip: Option<StripInfo>,
    /// The host's red warning, until the owner dismisses it or acts (issue #40).
    pub warning: Option<WarningInfo>,
}

/// Read one newline-terminated line, bounded by [`MAX_LINE_BYTES`]; `None` at
/// end of input or an overlong line. Untrusted input is bounded first.
fn read_bounded_line<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut line: Vec<u8> = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                if byte[0] == b'\n' {
                    return String::from_utf8(line).ok();
                }
                if line.len() >= MAX_LINE_BYTES {
                    return None;
                }
                line.push(byte[0]);
            }
            Err(_) => return None,
        }
    }
}

/// True once the host's window for a consent prompt has passed: the daemon
/// denies a request that is not answered within it (design 06).
fn consent_expired(received: Instant, timeout_secs: u64) -> bool {
    received.elapsed() >= Duration::from_secs(timeout_secs)
}

/// Parse `Allow <name> (phrase <p>)? [y/N/view]` into the name and phrase.
fn parse_allow(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("Allow ")?.trim_end();
    let rest = rest.strip_suffix("? [y/N/view]")?;
    split_trailing_parens(rest, " (phrase ")
}

/// Parse `paired with <alias> (<device-id>)` into the alias and device ID.
fn parse_paired(line: &str) -> Option<(String, String)> {
    split_trailing_parens(line.strip_prefix("paired with ")?, " (")
}

/// Parse `approved <name> (<device-id>)` into the name and device ID.
fn parse_approved(line: &str) -> Option<(String, String)> {
    split_trailing_parens(line.strip_prefix("approved ")?, " (")
}

/// Split `<head> (<tail>)` on the last separator and drop the closing paren.
fn split_trailing_parens(rest: &str, separator: &str) -> Option<(String, String)> {
    let (name, tail) = rest.rsplit_once(separator)?;
    let tail = tail.strip_suffix(')')?;
    if name.is_empty() || tail.is_empty() {
        return None;
    }
    Some((name.to_string(), tail.to_string()))
}

/// Parse `waiting for a claimant (timeout <n>s)` into the window length.
fn parse_window(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("waiting for a claimant (timeout ")?;
    rest.strip_suffix(')')?.strip_suffix('s')?.parse().ok()
}

/// Apply one line of `rhydesk share`'s stdout to the share state.
fn apply_share_line(state: &mut ShareState, line: &str) {
    let line = line.trim_end();
    if let Some(rest) = line.strip_prefix("host: ") {
        state.host_device_id = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("name: ") {
        state.host_name = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("qr: ") {
        state.qr_text = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("words: ") {
        state.words = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("mesh-invite: ") {
        state.mesh_username = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("mesh-key-id: ") {
        state.mesh_key_id = rest.trim().parse().ok();
    } else if line.starts_with("incoming off: ") {
        // Issue #39: the CLI says so before the QR; the window shows it too.
        state.incoming_off = true;
    } else if let Some(secs) = parse_window(line) {
        state.timeout_secs = Some(secs);
        if state.phase == PHASE_STARTING {
            state.phase = PHASE_WAITING.to_string();
        }
    } else if line.starts_with("claim from ") {
        state.phase = PHASE_CLAIM.to_string();
        state.claim = None;
    } else if let Some((name, phrase)) = parse_allow(line) {
        state.claim = Some(ClaimInfo { name, phrase });
        state.phase = PHASE_CONSENT.to_string();
    } else if let Some((name, _id)) = parse_approved(line) {
        state.claim = Some(ClaimInfo {
            name,
            phrase: String::new(),
        });
        state.phase = PHASE_APPROVED.to_string();
        state.error = None;
    } else if let Some(rest) = line
        .strip_prefix("denied: ")
        .or_else(|| line.strip_prefix("claim refused: "))
    {
        state.claim = None;
        state.phase = PHASE_WAITING.to_string();
        state.error = Some(rest.to_string());
    } else if let Some(rest) = line.strip_prefix("claim failed: ") {
        state.claim = None;
        state.phase = PHASE_FAILED.to_string();
        state.error = Some(rest.to_string());
    } else if line == "share window closed" {
        state.claim = None;
        state.phase = PHASE_CLOSED.to_string();
    }
}

/// Apply one line of `rhydesk add`'s stdout to the pairing state.
fn apply_pair_line(state: &mut PairState, line: &str) {
    let line = line.trim_end();
    if let Some(rest) = line.strip_prefix("verification phrase: ") {
        state.phrase = Some(rest.to_string());
        if state.phase == PAIR_PHASE_STARTING {
            state.phase = PAIR_PHASE_PHRASE.to_string();
        }
    } else if let Some((alias, id)) = parse_paired(line) {
        state.alias = Some(alias);
        state.device_id = Some(id);
        state.phase = PAIR_PHASE_PAIRED.to_string();
        state.error = None;
    } else if let Some(rest) = line.strip_prefix("scope: ") {
        state.scope = rest
            .split(',')
            .map(str::trim)
            .filter(|word| !word.is_empty())
            .map(str::to_string)
            .collect();
    }
}

/// A spawned share window: the process, its stdin and the state its lines fill.
struct ShareRun {
    child: Child,
    stdin: ChildStdin,
    state: Arc<Mutex<ShareState>>,
    stderr: Arc<Mutex<String>>,
}

/// A spawned pairing run.
struct PairRun {
    child: Child,
    state: Arc<Mutex<PairState>>,
    stderr: Arc<Mutex<String>>,
}

static SHARE_RUN: Mutex<Option<ShareRun>> = Mutex::new(None);
static PAIR_RUN: Mutex<Option<PairRun>> = Mutex::new(None);

/// Drain a stream into a shared buffer, keeping the last line (`error: <msg>`).
fn drain_stderr(stream: ChildStderr, sink: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stream);
        let mut last = String::new();
        while let Some(line) = read_bounded_line(&mut reader) {
            last = line;
        }
        *sink.lock().unwrap() = last;
    });
}

/// Read a program's stdout into its state until the program ends.
fn spawn_reader<T: Send + 'static>(
    stream: ChildStdout,
    state: Arc<Mutex<T>>,
    apply: fn(&mut T, &str),
) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stream);
        while let Some(line) = read_bounded_line(&mut reader) {
            apply(&mut state.lock().unwrap(), &line);
        }
    });
}

/// "Share this computer": spawn `rhydesk share`, the real host flow (design
/// 03). `protected` seals the invitation into an envelope and shows the twelve
/// words separately. `mesh_invite` is the owner's explicit "Let a phone join my
/// mesh" consent (task rd58c): it asks the CLI to carry the owner's Headscale
/// login server and a single-use preauth key in the QR, and only the mesh owner
/// can honour it - the CLI reports why when this machine is not the owner.
/// `clipboard` switches copy-and-paste off in the new QR's grant (issue #39).
#[frb(sync)]
pub fn start_sharing(
    protected: bool,
    mesh_invite: bool,
    clipboard: bool,
) -> Result<ShareState, FfiError> {
    stop_sharing()?;
    // Task rq1 step 6, task rn2: incoming connections start disabled and stay
    // so until the user shows a code or switches them on. Showing a code is
    // one of those two ways: whoever shows the code wants to be reached, so
    // issuing the window opens the way by itself - only for the holder of
    // this code and only while it is valid. The one exception is a hand: a
    // user who switched incoming off by hand is asked once in friendly words
    // instead of being overridden, so the window stays off and the CLI says
    // so before the QR. The switch remains the other way.
    if let Ok(Some(mut config)) = machine::load_config(&machine::data_dir()?) {
        if !config.incoming_enabled && !config.incoming_off_by_user {
            config.incoming_enabled = true;
            machine::save_config(&machine::data_dir()?, &config)?;
        }
    }
    let program = spawn::resolve_binary("rhydesk")?;
    let name = machine::data_dir()
        .ok()
        .and_then(|dir| machine::load_config(&dir).ok().flatten())
        .map(|config| config.display_name)
        .unwrap_or_else(|| "this computer".to_string());
    let mut args = vec!["share".to_string(), "--name".to_string(), name];
    if protected {
        args.push("--words".to_string());
    }
    if mesh_invite {
        args.push("--mesh-invite".to_string());
    }
    if !clipboard {
        args.push("--no-clipboard".to_string());
    }
    let run = spawn::spawn_piped(program, args)?;
    let state = Arc::new(Mutex::new(ShareState {
        phase: PHASE_STARTING.to_string(),
        ..Default::default()
    }));
    let stderr = Arc::new(Mutex::new(String::new()));
    spawn_reader(run.stdout, Arc::clone(&state), apply_share_line);
    drain_stderr(run.stderr, Arc::clone(&stderr));
    let snapshot = state.lock().unwrap().clone();
    *SHARE_RUN.lock().unwrap() = Some(ShareRun {
        child: run.child,
        stdin: run.stdin,
        state,
        stderr,
    });
    Ok(snapshot)
}

/// The share window's current state (the app polls this).
#[frb(sync)]
pub fn share_status() -> Result<ShareState, FfiError> {
    let mut guard = SHARE_RUN.lock().unwrap();
    let Some(run) = guard.as_mut() else {
        return Ok(ShareState::default());
    };
    // The program ended: surface its stderr and close the window.
    if let Ok(Some(_)) = run.child.try_wait() {
        let stderr = run.stderr.lock().unwrap().clone();
        let mut state = run.state.lock().unwrap();
        if state.phase != PHASE_CLOSED && state.phase != PHASE_APPROVED {
            state.phase = PHASE_FAILED.to_string();
            state.error = Some(if stderr.is_empty() {
                "the share window ended".to_string()
            } else {
                stderr
            });
        }
        return Ok(state.clone());
    }
    let current = run.state.lock().unwrap().clone();
    Ok(current)
}

/// Forget a pending phone invite (task rd58c): the host UI's Cancel expired
/// its single-use preauth key, so the share state must not keep carrying the
/// invite - the app polls `share_status` every second and a cancelled invite
/// would otherwise come back as a dead pending row. Called by the bridge's
/// cancel once the key is expired; a no-op when no share window is open.
pub fn clear_mesh_invite() {
    if let Some(run) = SHARE_RUN.lock().unwrap().as_ref() {
        let mut state = run.state.lock().unwrap();
        state.mesh_username = None;
        state.mesh_key_id = None;
    }
}

/// Answer the open pairing prompt: "control", "view" or anything else denies.
#[frb(sync)]
pub fn answer_sharing(answer: &str) -> Result<(), FfiError> {
    let mut guard = SHARE_RUN.lock().unwrap();
    let Some(run) = guard.as_mut() else {
        return Err(FfiError::new("no share window is open"));
    };
    run.stdin
        .write_all(format!("{answer}\n").as_bytes())
        .and_then(|()| run.stdin.flush())
        .map_err(FfiError::new)?;
    Ok(())
}

/// Close the share window now. Killing the program cancels every outstanding
/// invitation at once, because the invitation book lives in that process
/// (design 08, "Instant revoke and new QR").
#[frb(sync)]
pub fn stop_sharing() -> Result<(), FfiError> {
    if let Some(mut run) = SHARE_RUN.lock().unwrap().take() {
        let _ = run.child.kill();
        let _ = run.child.wait();
    }
    Ok(())
}

/// "Add computer": spawn `rhydesk add`, the real pairing flow (design 02).
#[frb(sync)]
pub fn start_pairing(invitation: &str, words: Option<String>) -> Result<PairState, FfiError> {
    cancel_pairing()?;
    let program = spawn::resolve_binary("rhydesk")?;
    // Never put a one-use invitation or protected words in the process list.
    if invitation.len() > rhydesk_invite::MAX_ENVELOPE_QR_TEXT
        || words.as_ref().is_some_and(|w| w.len() > 512)
    {
        return Err(FfiError::new("Invitation too long"));
    }
    let mut run = spawn::spawn_piped(program, vec!["add".into(), "--stdin".into()])?;
    let payload = zeroize::Zeroizing::new(
        serde_json::to_vec(&(invitation, words.as_deref())).map_err(FfiError::new)?,
    );
    let result = run.stdin.write_all(&payload);
    drop(run.stdin);
    if let Err(error) = result {
        let _ = run.child.kill();
        let _ = run.child.wait();
        return Err(FfiError::new(error));
    }
    let state = Arc::new(Mutex::new(PairState {
        phase: PAIR_PHASE_STARTING.to_string(),
        ..Default::default()
    }));
    let stderr = Arc::new(Mutex::new(String::new()));
    spawn_reader(run.stdout, Arc::clone(&state), apply_pair_line);
    drain_stderr(run.stderr, Arc::clone(&stderr));
    let snapshot = state.lock().unwrap().clone();
    *PAIR_RUN.lock().unwrap() = Some(PairRun {
        child: run.child,
        state,
        stderr,
    });
    Ok(snapshot)
}

/// The pairing flow's current state (the app polls this).
#[frb(sync)]
pub fn pair_status() -> Result<PairState, FfiError> {
    let mut guard = PAIR_RUN.lock().unwrap();
    let Some(run) = guard.as_mut() else {
        return Ok(PairState::default());
    };
    if let Ok(Some(_)) = run.child.try_wait() {
        let stderr = run.stderr.lock().unwrap().clone();
        let mut state = run.state.lock().unwrap();
        if state.phase != PAIR_PHASE_PAIRED {
            state.phase = PHASE_FAILED.to_string();
            state.error = Some(if stderr.is_empty() {
                "pairing ended without a result".to_string()
            } else {
                stderr
            });
        }
        return Ok(state.clone());
    }
    let current = run.state.lock().unwrap().clone();
    Ok(current)
}

/// Cancel the pairing flow and forget its result.
#[frb(sync)]
pub fn cancel_pairing() -> Result<(), FfiError> {
    if let Some(mut run) = PAIR_RUN.lock().unwrap().take() {
        let _ = run.child.kill();
        let _ = run.child.wait();
    }
    Ok(())
}

/// The connected desktop app on the daemon's control channel.
struct UiConnection {
    write: TcpStream,
    state: Arc<Mutex<UiState>>,
    /// When the open consent prompt arrived, to mirror the daemon's timeout.
    consent_at: Arc<Mutex<Option<Instant>>>,
}

static UI_CONNECTION: Mutex<Option<UiConnection>> = Mutex::new(None);

/// Connect to the daemon's control channel and read its events until it ends.
/// How long one attempt to reach the daemon's control port may take. It runs
/// on the app's UI thread (the poll is synchronous): a plain connect to a
/// closed loopback port fails at once on Linux but takes about two seconds on
/// Windows, which froze the window between polls (the Done button "did not
/// work"). A loopback connect that is not answered in this time is not there.
const UI_CONNECT_TIMEOUT: Duration = Duration::from_millis(100);

/// The daemon is not retried more often than this while it is not running.
const UI_RECONNECT_INTERVAL: Duration = Duration::from_secs(1);

/// When the last attempt to reach the daemon failed.
static UI_LAST_FAILED: Mutex<Option<Instant>> = Mutex::new(None);

fn connect_ui(addr: SocketAddr) -> Result<UiConnection, FfiError> {
    let mut stream =
        TcpStream::connect_timeout(&addr, UI_CONNECT_TIMEOUT).map_err(FfiError::new)?;
    // The hello proves the app is the owner's own program on this machine
    // (task rk3o step 1): the token the daemon wrote to its data directory,
    // app role. A missing token file means no daemon is running, and the empty
    // hello is simply rejected by it.
    send_control_hello(&mut stream);
    let state = Arc::new(Mutex::new(UiState {
        connected: true,
        ..Default::default()
    }));
    let consent_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let mirror = stream.try_clone().map_err(FfiError::new)?;
    let reader_state = Arc::clone(&state);
    let reader_consent_at = Arc::clone(&consent_at);
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(mirror);
        while let Some(line) = read_bounded_line(&mut reader) {
            apply_ui_line(&reader_state, &reader_consent_at, &line);
        }
        reader_state.lock().unwrap().connected = false;
    });
    Ok(UiConnection {
        write: stream,
        state,
        consent_at,
    })
}

/// Send the control-channel hello (task rk3o step 1): the machine's token and
/// the app role. The token comes from the daemon's data directory; a missing
/// file sends an empty token, which a running daemon rejects (so no daemon, no
/// connection).
fn send_control_hello(stream: &mut TcpStream) {
    let token = machine::data_dir()
        .ok()
        .and_then(|dir| {
            std::fs::read_to_string(dir.join(rhydesk_daemon::control::CONTROL_TOKEN_FILE)).ok()
        })
        .unwrap_or_default();
    let hello = rhydesk_daemon::control::Hello {
        token,
        role: rhydesk_daemon::control::Role::App,
    };
    let mut line = serde_json::to_string(&hello).unwrap_or_default();
    line.push('\n');
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

/// Apply one control-channel JSON line to the UI state. A strip event means a
/// session started, so the open consent prompt is resolved and must go; the
/// two locks are never held at once (the reader thread and the app calls use
/// the same order).
fn apply_ui_line(
    state: &Arc<Mutex<UiState>>,
    consent_at: &Arc<Mutex<Option<Instant>>>,
    line: &str,
) {
    let Ok(event) = serde_json::from_str::<rhydesk_daemon::control::UiEvent>(line.trim()) else {
        return;
    };
    match event {
        rhydesk_daemon::control::UiEvent::Consent {
            id,
            name,
            fingerprint,
            requested,
            timeout_secs,
        } => {
            *consent_at.lock().unwrap() = Some(Instant::now());
            state.lock().unwrap().consent = Some(ConsentPrompt {
                id,
                name,
                fingerprint,
                requested,
                timeout_secs,
            });
        }
        rhydesk_daemon::control::UiEvent::Replace {
            id,
            name,
            fingerprint,
            timeout_secs,
        } => {
            state.lock().unwrap().replace = Some(ReplacePrompt {
                id,
                name,
                fingerprint,
                timeout_secs,
            });
        }
        rhydesk_daemon::control::UiEvent::Strip { name, scope } => {
            *consent_at.lock().unwrap() = None;
            let mut guard = state.lock().unwrap();
            guard.consent = None;
            guard.strip = Some(StripInfo { name, scope });
        }
        rhydesk_daemon::control::UiEvent::StripHide => {
            state.lock().unwrap().strip = None;
        }
        rhydesk_daemon::control::UiEvent::Warning { warning } => {
            let mut guard = state.lock().unwrap();
            guard.warning = Some(WarningInfo {
                time: warning.time,
                who: warning.who,
                address: warning.address,
                place: warning.place,
                reason: warning.reason,
                known: warning.known,
                mesh: warning.mesh,
                device: warning.device,
                more: warning.more,
            });
        }
    }
}

/// What the daemon is asking and showing right now. The app polls this.
#[frb(sync)]
pub fn daemon_ui_state() -> Result<UiState, FfiError> {
    let mut guard = UI_CONNECTION.lock().unwrap();
    let stale = match guard.as_ref() {
        Some(connection) => !connection.state.lock().unwrap().connected,
        None => true,
    };
    if stale {
        *guard = None;
        let mut last_failed = UI_LAST_FAILED.lock().unwrap();
        if last_failed.is_some_and(|at| at.elapsed() < UI_RECONNECT_INTERVAL) {
            return Ok(UiState::default());
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], rhydesk_daemon::control::DEFAULT_UI_PORT));
        match connect_ui(addr) {
            Ok(connection) => {
                *last_failed = None;
                *guard = Some(connection);
            }
            // The daemon is not running yet: not connected, not an error.
            Err(_) => {
                *last_failed = Some(Instant::now());
                return Ok(UiState::default());
            }
        }
    }
    // The daemon denies a prompt that is not answered within its window;
    // mirror that rule so the app never keeps showing a denied prompt.
    if let Some(connection) = guard.as_ref() {
        let expired = match (
            connection.consent_at.lock().unwrap().as_ref(),
            connection.state.lock().unwrap().consent.as_ref(),
        ) {
            (Some(at), Some(consent)) => consent_expired(*at, consent.timeout_secs),
            _ => false,
        };
        if expired {
            connection.consent_at.lock().unwrap().take();
            connection.state.lock().unwrap().consent = None;
        }
    }
    let current = guard.as_ref().unwrap().state.lock().unwrap().clone();
    Ok(current)
}

/// Answer the open consent prompt: "control", "view" or anything else denies.
#[frb(sync)]
pub fn daemon_ui_answer(id: u64, answer: &str) -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::Answer {
        id,
        answer: answer.to_string(),
    })?;
    // The answer consumes the prompt: the daemon takes it out of its pending
    // slot, and a denial brings no strip event, so the app must forget it here.
    let guard = UI_CONNECTION.lock().unwrap();
    if let Some(connection) = guard.as_ref() {
        connection.consent_at.lock().unwrap().take();
        connection.state.lock().unwrap().consent = None;
    }
    Ok(())
}

/// Answer the open "wants to connect too" line (task qr4c step 2): "let_in"
/// ends the running session and serves the newcomer, anything else keeps the
/// running session. The answer consumes the line, like the consent prompt.
#[frb(sync)]
pub fn daemon_ui_answer_replace(id: u64, answer: &str) -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::ReplaceAnswer {
        id,
        answer: answer.to_string(),
    })?;
    let guard = UI_CONNECTION.lock().unwrap();
    if let Some(connection) = guard.as_ref() {
        connection.state.lock().unwrap().replace = None;
    }
    Ok(())
}

/// Press the host strip's "Stop sharing": close the active session now.
#[frb(sync)]
pub fn daemon_ui_stop_sharing() -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::StopSharing)
}

/// Press the red warning's "Revoke this device" (issue #40 step 4): the named
/// device loses its grant now, and the warning goes with the answer.
#[frb(sync)]
pub fn daemon_ui_revoke_device(device: &str) -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::RevokeDevice {
        device: device.to_string(),
    })?;
    dismiss_warning();
    Ok(())
}

/// Press the red warning's "Block this address" (issue #40 step 4): the address
/// is blocked for twenty-four hours, and the warning goes with the answer.
#[frb(sync)]
pub fn daemon_ui_block_address(address: &str) -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::BlockAddress {
        address: address.to_string(),
    })?;
    dismiss_warning();
    Ok(())
}

/// Press the red warning's "Block this device" for a mesh visitor (qr4b step
/// 1): the device is blocked for twenty-four hours, and the warning goes with
/// the answer. Its address is the loopback sentinel every mesh device shares,
/// so blocking it by address would lock out the whole mesh.
#[frb(sync)]
pub fn daemon_ui_block_device(device: &str) -> Result<(), FfiError> {
    send_ui_command(&rhydesk_daemon::control::UiCommand::BlockDevice {
        device: device.to_string(),
    })?;
    dismiss_warning();
    Ok(())
}

/// Dismiss the red warning without acting on it. The warning is the app's own
/// state - the daemon raises it once and keeps no copy - so dismissing is local.
#[frb(sync)]
pub fn daemon_ui_dismiss_warning() -> Result<(), FfiError> {
    dismiss_warning();
    Ok(())
}

/// Forget the raised warning in the app's state.
fn dismiss_warning() {
    let guard = UI_CONNECTION.lock().unwrap();
    if let Some(connection) = guard.as_ref() {
        connection.state.lock().unwrap().warning = None;
    }
}

/// Write one command to the connected app's control channel.
fn send_ui_command(command: &rhydesk_daemon::control::UiCommand) -> Result<(), FfiError> {
    let mut guard = UI_CONNECTION.lock().unwrap();
    let Some(connection) = guard.as_mut() else {
        return Err(FfiError::new("the daemon control channel is not connected"));
    };
    let mut line = serde_json::to_string(command).map_err(FfiError::new)?;
    line.push('\n');
    connection
        .write
        .write_all(line.as_bytes())
        .and_then(|()| connection.write.flush())
        .map_err(FfiError::new)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // The helpers below exist for the Unix-only tests further down (they drive
    // fake binaries through /bin/sh); on other platforms they would be dead
    // code, so they are compiled only where they are used.
    #[cfg(unix)]
    use std::path::Path;
    #[cfg(unix)]
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The Windows freeze behind "Done does not close the QR window": the UI
    /// poll connects to the daemon's control port on the UI thread, and a
    /// plain connect to a closed loopback port takes ~2 s on Windows. The
    /// bounded connect gives up in well under a second on every platform.
    #[test]
    fn reaching_an_absent_daemon_never_stalls_the_ui_poll() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let started = Instant::now();
        assert!(connect_ui(closed).is_err());
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "connect to a closed port took {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    #[cfg(unix)]
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-flows-{}-{}-{}",
            name,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes the fake binary through a short-lived `/bin/sh` subprocess
    /// (task rd40b): a parallel test's fork inherits every open fd (CLOEXEC
    /// only applies at execve), and execve of a file a process still holds
    /// open for writing fails with ETXTBSY. The write, sync, chmod and
    /// rename all happen in the subprocess, so the test process never holds
    /// a write fd on the fake binary and no inherited writer can block its
    /// exec.
    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let path = dir.join(name);
        let staging = dir.join(format!("{name}.staging"));
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        drop(stdin);
        assert!(
            child.wait().unwrap().success(),
            "writing the fake binary {} failed",
            path.display()
        );
    }

    /// Spin until `check` holds, bounded by [`TEST_DEADLINE`]; never sleeps.
    fn spin_until(label: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + TEST_DEADLINE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_share_lines_fill_the_window_state() {
        // The exact lines `rhydesk share` prints, in order.
        let mut state = ShareState {
            phase: PHASE_STARTING.to_string(),
            ..Default::default()
        };
        apply_share_line(&mut state, "listening on 0.0.0.0:21000");
        apply_share_line(&mut state, "host: abc123");
        apply_share_line(&mut state, "name: Studio");
        apply_share_line(&mut state, "qr: rhYdesk:payload");
        apply_share_line(
            &mut state,
            "words: abandon abandon about crafty cash dog eagle easy fancy fall fetch field find",
        );
        apply_share_line(&mut state, "waiting for a claimant (timeout 300s)");
        assert_eq!(state.phase, PHASE_WAITING);
        assert_eq!(state.timeout_secs, Some(300));
        assert_eq!(state.qr_text.as_deref(), Some("rhYdesk:payload"));
        assert_eq!(state.host_device_id.as_deref(), Some("abc123"));
        assert_eq!(state.host_name.as_deref(), Some("Studio"));
        assert_eq!(
            state.words.as_deref(),
            Some("abandon abandon about crafty cash dog eagle easy fancy fall fetch field find")
        );
    }

    #[test]
    fn the_incoming_off_line_is_said_before_the_qr() {
        // Issue #39: with incoming connections off the CLI says so before the
        // QR is shown; the share window carries the word so it can show the
        // same warning next to the QR.
        let mut state = ShareState {
            phase: PHASE_STARTING.to_string(),
            ..Default::default()
        };
        assert!(!state.incoming_off);
        apply_share_line(
            &mut state,
            "incoming off: this computer is not accepting connections right now; a scanned QR gets in only when incoming connections are on",
        );
        assert!(state.incoming_off);
        apply_share_line(&mut state, "qr: rhYdesk:payload");
        assert_eq!(state.qr_text.as_deref(), Some("rhYdesk:payload"));
    }

    #[test]
    fn the_mesh_invite_lines_carry_the_phone_user_and_the_key_id_only() {
        // The CLI prints the phone's tagged mesh user and the preauth key's id;
        // the key itself never rides stdout, so the share state can hold both
        // safely and the host UI's Cancel can expire the key by its id (rd58c).
        let mut state = ShareState {
            phase: PHASE_STARTING.to_string(),
            ..Default::default()
        };
        apply_share_line(&mut state, "mesh-invite: phone-abc123");
        apply_share_line(&mut state, "mesh-key-id: 3");
        assert_eq!(state.mesh_username.as_deref(), Some("phone-abc123"));
        assert_eq!(state.mesh_key_id, Some(3));
        // A share without the consent carries neither field.
        let plain = ShareState {
            phase: PHASE_STARTING.to_string(),
            ..Default::default()
        };
        assert!(plain.mesh_username.is_none());
        assert!(plain.mesh_key_id.is_none());
    }

    #[test]
    fn the_allow_line_opens_the_consent_prompt() {
        let mut state = ShareState {
            phase: PHASE_CLAIM.to_string(),
            ..Default::default()
        };
        apply_share_line(&mut state, "Allow Studio PC (phrase 1234)? [y/N/view] ");
        assert_eq!(state.phase, PHASE_CONSENT);
        let claim = state.claim.expect("the prompt carries the claim");
        assert_eq!(claim.name, "Studio PC");
        assert_eq!(claim.phrase, "1234");
    }

    #[test]
    fn approval_and_denial_close_the_prompt() {
        let mut state = ShareState {
            phase: PHASE_CONSENT.to_string(),
            claim: Some(ClaimInfo {
                name: "Studio".to_string(),
                phrase: "1234".to_string(),
            }),
            ..Default::default()
        };
        apply_share_line(&mut state, "approved Studio (abc123)");
        assert_eq!(state.phase, PHASE_APPROVED);
        assert_eq!(state.claim.as_ref().unwrap().name, "Studio");

        apply_share_line(&mut state, "denied: not approved");
        assert_eq!(state.phase, PHASE_WAITING);
        assert!(state.claim.is_none());
        assert_eq!(state.error.as_deref(), Some("not approved"));

        apply_share_line(&mut state, "claim refused: invitation expired");
        assert_eq!(state.phase, PHASE_WAITING);
        assert_eq!(state.error.as_deref(), Some("invitation expired"));

        apply_share_line(&mut state, "claim failed: transport broke");
        assert_eq!(state.phase, PHASE_FAILED);
        assert_eq!(state.error.as_deref(), Some("transport broke"));
    }

    #[test]
    fn the_window_close_line_ends_the_share() {
        let mut state = ShareState {
            phase: PHASE_WAITING.to_string(),
            ..Default::default()
        };
        apply_share_line(&mut state, "share window closed");
        assert_eq!(state.phase, PHASE_CLOSED);
        assert!(state.claim.is_none());
    }

    #[test]
    fn the_pairing_lines_fill_the_pair_state() {
        let mut state = PairState {
            phase: PAIR_PHASE_STARTING.to_string(),
            ..Default::default()
        };
        apply_pair_line(&mut state, "verification phrase: 5678");
        assert_eq!(state.phase, PAIR_PHASE_PHRASE);
        assert_eq!(state.phrase.as_deref(), Some("5678"));
        apply_pair_line(&mut state, "paired with Studio (abc123)");
        assert_eq!(state.phase, PAIR_PHASE_PAIRED);
        assert_eq!(state.alias.as_deref(), Some("Studio"));
        assert_eq!(state.device_id.as_deref(), Some("abc123"));
        apply_pair_line(&mut state, "scope: View, Control");
        assert_eq!(state.scope, vec!["View".to_string(), "Control".to_string()]);
    }

    #[test]
    fn an_unrecognised_line_is_ignored_not_fatal() {
        let mut state = ShareState {
            phase: PHASE_WAITING.to_string(),
            ..Default::default()
        };
        apply_share_line(&mut state, "something the CLI did not print");
        assert_eq!(state.phase, PHASE_WAITING);
    }

    // Both tests below drive a fake CLI through /bin/sh, so they run on Unix
    // only; the line parsing they cover is tested without a process above.
    #[cfg(unix)]
    #[test]
    fn start_sharing_spawns_the_cli_with_the_words_flag() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);

        let recorded: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&recorded);
        spawn::set_piped_override(Some(Box::new(
            move |_program: PathBuf, args: Vec<String>| {
                recorder.lock().unwrap().push(args);
                // A real child with piped stdio so the readers have something to read.
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("echo 'listening on 0.0.0.0:21000'; echo 'qr: rhYdesk:x'; sleep 30")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                Ok(spawn::PipedChild {
                    stdin: child.stdin.take().unwrap(),
                    stdout: child.stdout.take().unwrap(),
                    stderr: child.stderr.take().unwrap(),
                    child,
                })
            },
        )));

        start_sharing(true, false, true).unwrap();
        let args = recorded.lock().unwrap().clone();
        assert_eq!(args.len(), 1);
        assert_eq!(args[0][0], "share");
        assert_eq!(args[0][1], "--name");
        assert!(args[0].contains(&"--words".to_string()));
        assert!(
            !args[0].contains(&"--mesh-invite".to_string()),
            "no mesh invite without the owner's consent: {:?}",
            args[0]
        );
        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    // Task rq1 step 6: incoming connections start disabled and stay so until
    // the user shows a code or switches them on. Showing a code is one of those
    // two ways - a QR nobody can dial through is useless - so issuing the share
    // window turns incoming on; the first-run text and the behaviour agree.
    #[cfg(unix)]
    #[test]
    fn start_sharing_turns_incoming_on_so_the_text_and_behaviour_agree() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-incoming-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);

        let dir = temp_dir("share-incoming-data");
        machine::set_data_dir_override(Some(dir.clone()));
        let config = machine::MachineConfig::first_run("Road laptop");
        assert!(
            !config.incoming_enabled,
            "first run starts with incoming disabled"
        );
        machine::save_config(&dir, &config).unwrap();

        spawn::set_piped_override(Some(Box::new(
            move |_program: PathBuf, _args: Vec<String>| {
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("echo 'listening on 0.0.0.0:21000'; echo 'qr: rhYdesk:x'; sleep 30")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                Ok(spawn::PipedChild {
                    stdin: child.stdin.take().unwrap(),
                    stdout: child.stdout.take().unwrap(),
                    stderr: child.stderr.take().unwrap(),
                    child,
                })
            },
        )));

        start_sharing(true, false, true).unwrap();
        let loaded = machine::load_config(&dir).unwrap().unwrap();
        assert!(
            loaded.incoming_enabled,
            "showing a code turns incoming on, so the text and behaviour agree"
        );

        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        machine::set_data_dir_override(None);
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Task rn2 item 2: the one exception to "showing a code opens the way by
    // itself" is a hand. A user who switched incoming off by hand is not
    // overridden: the window stays off and the CLI says so before the QR, and
    // the app asks once in friendly words instead.
    #[cfg(unix)]
    #[test]
    fn start_sharing_leaves_incoming_off_when_the_user_switched_it_off_by_hand() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-hand-off-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);

        let dir = temp_dir("share-hand-off-data");
        machine::set_data_dir_override(Some(dir.clone()));
        let mut config = machine::MachineConfig::first_run("Road laptop");
        config.incoming_off_by_user = true;
        machine::save_config(&dir, &config).unwrap();

        spawn::set_piped_override(Some(Box::new(
            move |_program: PathBuf, _args: Vec<String>| {
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("echo 'incoming off: not accepting right now'; echo 'qr: rhYdesk:x'; sleep 30")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                Ok(spawn::PipedChild {
                    stdin: child.stdin.take().unwrap(),
                    stdout: child.stdout.take().unwrap(),
                    stderr: child.stderr.take().unwrap(),
                    child,
                })
            },
        )));

        start_sharing(true, false, true).unwrap();
        let loaded = machine::load_config(&dir).unwrap().unwrap();
        assert!(
            !loaded.incoming_enabled,
            "a hand switch off is not overridden by showing a code"
        );
        assert!(
            loaded.incoming_off_by_user,
            "the hand flag survives the share window"
        );

        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        machine::set_data_dir_override(None);
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The owner's "Let a phone join my mesh" consent (task rd58c) is the only
    // thing that puts --mesh-invite on the CLI, which is what makes the share QR
    // carry the login server and the single-use preauth key. Driven through the
    // fake CLI on Unix, like the words-flag test above.
    #[cfg(unix)]
    #[test]
    fn start_sharing_passes_the_mesh_invite_flag_only_with_the_consent() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-mesh-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);

        let recorded: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&recorded);
        spawn::set_piped_override(Some(Box::new(
            move |_program: PathBuf, args: Vec<String>| {
                recorder.lock().unwrap().push(args);
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("echo 'listening on 0.0.0.0:21000'; echo 'qr: rhYdesk:x'; sleep 30")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                Ok(spawn::PipedChild {
                    stdin: child.stdin.take().unwrap(),
                    stdout: child.stdout.take().unwrap(),
                    stderr: child.stderr.take().unwrap(),
                    child,
                })
            },
        )));

        start_sharing(false, true, true).unwrap();
        let args = recorded.lock().unwrap().clone();
        assert_eq!(args.len(), 1);
        assert!(
            args[0].contains(&"--mesh-invite".to_string()),
            "the owner's consent must reach the CLI: {:?}",
            args[0]
        );
        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    // Issue #39 step 4: the share window's clipboard switch decides whether the
    // new QR grants clipboard text. Off puts --no-clipboard on the CLI, which
    // is what drops clipboard from the invitation's permissions; on leaves it
    // out, so clipboard is in the QR by default.
    #[cfg(unix)]
    #[test]
    fn start_sharing_passes_no_clipboard_only_when_the_switch_is_off() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-clipboard-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);

        let recorded: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&recorded);
        spawn::set_piped_override(Some(Box::new(
            move |_program: PathBuf, args: Vec<String>| {
                recorder.lock().unwrap().push(args);
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg("echo 'listening on 0.0.0.0:21000'; echo 'qr: rhYdesk:x'; sleep 30")
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                Ok(spawn::PipedChild {
                    stdin: child.stdin.take().unwrap(),
                    stdout: child.stdout.take().unwrap(),
                    stderr: child.stderr.take().unwrap(),
                    child,
                })
            },
        )));

        start_sharing(false, false, false).unwrap();
        let args = recorded.lock().unwrap().clone();
        assert_eq!(args.len(), 1);
        assert!(
            args[0].contains(&"--no-clipboard".to_string()),
            "the switch off must reach the CLI: {:?}",
            args[0]
        );
        stop_sharing().unwrap();

        start_sharing(false, false, true).unwrap();
        let args = recorded.lock().unwrap().clone();
        assert_eq!(args.len(), 2);
        assert!(
            !args[1].contains(&"--no-clipboard".to_string()),
            "clipboard is in the QR by default: {:?}",
            args[1]
        );
        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_share_status_reads_the_programs_lines() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-lines-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);
        spawn::set_piped_override(Some(Box::new(|_program: PathBuf, _args: Vec<String>| {
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(
                    "echo 'listening on 0.0.0.0:21000'; \
                     echo 'qr: rhYdesk:payload'; \
                     echo 'waiting for a claimant (timeout 300s)'; \
                     sleep 30",
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            Ok(spawn::PipedChild {
                stdin: child.stdin.take().unwrap(),
                stdout: child.stdout.take().unwrap(),
                stderr: child.stderr.take().unwrap(),
                child,
            })
        })));

        start_sharing(false, false, true).unwrap();
        spin_until("the share lines", || {
            let current = share_status().unwrap();
            current.phase == PHASE_WAITING && current.qr_text.is_some()
        });
        let state = share_status().unwrap();
        assert_eq!(state.phase, PHASE_WAITING);
        assert_eq!(state.qr_text.as_deref(), Some("rhYdesk:payload"));
        assert_eq!(state.timeout_secs, Some(300));

        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    // Cancelling the pending phone invite (task rd58c) clears it from the
    // share state: the app polls share_status every second, and a cancelled
    // invite must not come back as a dead pending row. Driven through the
    // fake CLI on Unix, like the lines test above.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_phone_invite_leaves_the_share_state() {
        let _lock = spawn::ENV_LOCK.lock().unwrap();
        let bin = temp_dir("share-cancel-bin");
        write_script(&bin, "rhydesk", "exit 0");
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);
        spawn::set_piped_override(Some(Box::new(|_program: PathBuf, _args: Vec<String>| {
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(
                    "echo 'mesh-invite: phone-abc123'; \
                     echo 'mesh-key-id: 3'; \
                     sleep 30",
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            Ok(spawn::PipedChild {
                stdin: child.stdin.take().unwrap(),
                stdout: child.stdout.take().unwrap(),
                stderr: child.stderr.take().unwrap(),
                child,
            })
        })));

        start_sharing(false, true, true).unwrap();
        spin_until("the phone invite lines", || {
            let current = share_status().unwrap();
            current.mesh_username.is_some() && current.mesh_key_id.is_some()
        });
        clear_mesh_invite();
        let state = share_status().unwrap();
        assert_eq!(state.mesh_username, None, "a cancelled invite is gone");
        assert_eq!(state.mesh_key_id, None, "a cancelled invite is gone");

        spawn::set_piped_override(None);
        stop_sharing().unwrap();
        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn the_control_channel_events_reach_the_ui_state() {
        // A fake daemon control channel: the app connects and reads its events.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            // The real daemon reads the hello. Closing a socket with unread
            // bytes resets it on Windows, and the events are lost with it.
            read_bounded_line(&mut std::io::BufReader::new(stream)).expect("the hello");
            let consent = serde_json::json!({
                "kind": "consent",
                "id": 7,
                "name": "Road laptop",
                "fingerprint": "aaaa",
                "requested": ["view", "control"],
                "timeout_secs": 30,
            });
            writeln!(writer, "{}", consent).unwrap();
            writer.flush().unwrap();
            // Drop the stream: the buffered line still arrives before EOF, so
            // the test never sleeps on a timer.
            drop(writer);
        });

        let connection = connect_ui(addr).unwrap();
        spin_until("the consent event", || {
            connection.state.lock().unwrap().consent.is_some()
        });
        let state = connection.state.lock().unwrap().clone();
        let consent = state.consent.expect("the consent event arrived");
        assert_eq!(consent.id, 7);
        assert_eq!(consent.name, "Road laptop");
        assert_eq!(consent.fingerprint, "aaaa");
        assert_eq!(
            consent.requested,
            vec!["view".to_string(), "control".to_string()]
        );
        assert_eq!(consent.timeout_secs, 30);
        let _ = server.join();
    }

    #[test]
    fn a_strip_event_resolves_the_open_consent() {
        // The daemon only sends a strip once a session started, so the prompt
        // that led to it is resolved: a denial or timeout would bring none.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            // The real daemon reads the hello. Closing a socket with unread
            // bytes resets it on Windows, and the events are lost with it.
            read_bounded_line(&mut std::io::BufReader::new(stream)).expect("the hello");
            let consent = serde_json::json!({
                "kind": "consent",
                "id": 7,
                "name": "Road laptop",
                "fingerprint": "aaaa",
                "requested": ["view"],
                "timeout_secs": 30,
            });
            let strip = serde_json::json!({
                "kind": "strip",
                "name": "Road laptop",
                "scope": ["view"],
            });
            writeln!(writer, "{}", consent).unwrap();
            writeln!(writer, "{}", strip).unwrap();
            writer.flush().unwrap();
            drop(writer);
        });

        let connection = connect_ui(addr).unwrap();
        spin_until("the strip event", || {
            connection.state.lock().unwrap().strip.is_some()
        });
        let state = connection.state.lock().unwrap().clone();
        assert!(state.consent.is_none(), "the strip resolves the consent");
        let strip = state.strip.expect("the strip event arrived");
        assert_eq!(strip.name, "Road laptop");
        assert_eq!(strip.scope, vec!["view".to_string()]);
        let _ = server.join();
    }

    #[test]
    fn a_consent_the_daemon_has_denied_by_timeout_is_dropped() {
        // Design 06: timeout after the window denies. The window is measured
        // from the moment the prompt arrived.
        let fresh = Instant::now();
        assert!(!consent_expired(fresh, 30));
        let old = Instant::now() - Duration::from_secs(31);
        assert!(consent_expired(old, 30));
        let exact = Instant::now() - Duration::from_secs(30);
        assert!(consent_expired(exact, 30));
    }

    #[test]
    fn a_strip_hide_clears_the_strip_and_bad_lines_are_ignored() {
        let state = Arc::new(Mutex::new(UiState::default()));
        let consent_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        apply_ui_line(&state, &consent_at, "not json at all");
        assert!(state.lock().unwrap().consent.is_none());
        apply_ui_line(
            &state,
            &consent_at,
            r#"{"kind":"strip","name":"Road","scope":["view"]}"#,
        );
        assert_eq!(state.lock().unwrap().strip.as_ref().unwrap().name, "Road");
        apply_ui_line(&state, &consent_at, r#"{"kind":"strip_hide"}"#);
        assert!(state.lock().unwrap().strip.is_none());
    }
}
