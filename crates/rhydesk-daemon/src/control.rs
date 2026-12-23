//! The control channel between the daemon and the desktop app (task rd15).
//!
//! The daemon listens on a loopback TCP port ([`DEFAULT_UI_PORT`]) and speaks
//! one newline-delimited JSON message per line, in both directions. The app
//! receives the consent request and the host strip as [`UiEvent`]s and answers
//! them with [`UiCommand`]s: `answer` resolves the open consent prompt, and
//! `stop_sharing` closes the active session (the strip's "Stop sharing"
//! button). [`AppHostUi`] is the [`crate::ui::HostUi`] the hub drives: while an
//! app is connected it asks and shows through the channel; when none is, it
//! falls back to the UI the daemon would have used (GTK4 with the feature,
//! stdio otherwise) — the stopgap stays for machines without the app.
//!
//! Loopback only, one app at a time (the newest connection wins), every line
//! bounded by [`MAX_LINE_BYTES`]. The consent wait uses the same
//! [`crate::consent::CONSENT_TIMEOUT_SECS`] window: no answer denies.

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::hub::DaemonHub;
use crate::lock::lock_state;
use crate::ui::HostUi;

/// The loopback TCP port the control channel listens on by default: the share
/// port is 21000 and the session port 21001, so the app channel takes the
/// next one.
pub const DEFAULT_UI_PORT: u16 = 21002;

/// The largest control line the daemon reads, in bytes. Untrusted input is
/// bounded before it is parsed (AGENTS.md).
pub const MAX_LINE_BYTES: usize = 16 * 1024;

/// One daemon-to-app message, tagged by `kind`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiEvent {
    /// Ask the host for consent on one session; `id` echoes back in the answer.
    Consent {
        /// The request id the answer must carry.
        id: u64,
        /// The device's name from the local inbound list.
        name: String,
        /// The short fingerprint of the device.
        fingerprint: String,
        /// The scope names the controller requested.
        requested: Vec<String>,
        /// The seconds the host may take before the prompt denies.
        timeout_secs: u64,
    },
    /// Show the host strip: "Being viewed by <name> - Stop sharing".
    Strip {
        /// The controller's name.
        name: String,
        /// The granted scope names.
        scope: Vec<String>,
    },
    /// Hide the host strip: the session ended.
    StripHide,
}

/// One app-to-daemon command, tagged by `kind`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiCommand {
    /// Answer the open consent prompt: "control", "view" or anything else denies.
    Answer {
        /// The id of the consent event being answered.
        id: u64,
        /// The host's answer word.
        answer: String,
    },
    /// Close the active session now (the strip's "Stop sharing").
    StopSharing,
    /// Join the owner's mesh with this invite, without restarting the daemon
    /// (task rk3n step 4): the running supervisor spends the key and listens.
    MeshJoin {
        /// The owner's login server.
        server: String,
        /// The single-use invite key, spent here and never stored.
        key: String,
    },
    /// Leave the mesh (task rk3n step 4): the listener closes and the record
    /// is dropped, so a fresh invite enrols this machine from scratch.
    MeshLeave,
}

/// The connected desktop app: the write half of its loopback connection.
#[derive(Clone)]
pub struct AppClient {
    pub write: Arc<Mutex<TcpStream>>,
}

/// The consent request currently waiting for an answer.
pub struct PendingConsent {
    id: u64,
    answer: mpsc::Sender<Option<ConsentAnswer>>,
}

/// The shared state of the control channel: the connected app and the one
/// pending consent wait. Clone it to hand to the serve thread and the UI.
#[derive(Clone, Default)]
pub struct UiChannel {
    pub client: Arc<Mutex<Option<AppClient>>>,
    pub pending: Arc<Mutex<Option<PendingConsent>>>,
    next_id: Arc<AtomicU64>,
}

/// The bound control channel: its address and the state the UI and the serve
/// thread share.
pub struct ControlServer {
    /// The loopback address the channel listens on.
    pub addr: SocketAddr,
    /// The shared channel state.
    pub channel: UiChannel,
}

/// Bind the loopback control port and serve it on its own thread: one app at
/// a time (the newest connection wins), bounded lines, and `stop_sharing`
/// closing the active session through the hub.
pub fn spawn(
    port: u16,
    hub: DaemonHub,
    mesh: crate::mesh::MeshControl,
) -> Result<ControlServer, crate::DaemonError> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    let channel = UiChannel::default();
    let thread_hub = hub.clone();
    let thread_channel = channel.clone();
    let thread_mesh = mesh;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let hub = thread_hub.clone();
            let channel = thread_channel.clone();
            let mesh = thread_mesh.clone();
            std::thread::spawn(move || serve_connection(stream, hub, channel, mesh));
        }
    });
    Ok(ControlServer { addr, channel })
}

/// The app-driven host UI (task rd15): asks and shows through the connected
/// app, falls back to the given UI when no app is connected.
pub struct AppHostUi {
    channel: UiChannel,
    fallback: Arc<dyn HostUi>,
    timeout: Duration,
}

impl AppHostUi {
    /// The production UI: the consent window is [`CONSENT_TIMEOUT_SECS`].
    pub fn new(channel: UiChannel, fallback: Arc<dyn HostUi>) -> Self {
        Self {
            channel,
            fallback,
            timeout: Duration::from_secs(CONSENT_TIMEOUT_SECS),
        }
    }

    /// A UI with a bounded consent wait (tests never sleep on the 60 s window).
    pub fn with_timeout(channel: UiChannel, fallback: Arc<dyn HostUi>, timeout: Duration) -> Self {
        Self {
            channel,
            fallback,
            timeout,
        }
    }
}

impl HostUi for AppHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let client = lock_state(&self.channel.client, "control channel client").clone();
        let Some(client) = client else {
            return self.fallback.ask_consent(request);
        };

        let id = self.channel.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        *lock_state(&self.channel.pending, "pending consent") =
            Some(PendingConsent { id, answer: tx });
        let event = UiEvent::Consent {
            id,
            name: request.name.clone(),
            fingerprint: request.fingerprint.clone(),
            requested: request.requested.clone(),
            timeout_secs: self.timeout.as_secs(),
        };
        if write_event(&client, &event).is_err() {
            // The app died mid-request: drop it and let the fallback ask.
            lock_state(&self.channel.client, "control channel client").take();
            return self.fallback.ask_consent(request);
        }

        // The same rule as every other UI: no answer within the window denies.
        let answer = rx.recv_timeout(self.timeout).ok().flatten();
        lock_state(&self.channel.pending, "pending consent").take();
        resolve_consent(answer)
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        let event = UiEvent::Strip {
            name: name.to_string(),
            scope: scope.to_vec(),
        };
        if !send_to_app(&self.channel, &event) {
            self.fallback.show_strip(name, scope);
        }
    }

    fn hide_strip(&self) {
        if !send_to_app(&self.channel, &UiEvent::StripHide) {
            self.fallback.hide_strip();
        }
    }
}

/// Write one event to the connected app; false when none is connected or the
/// write failed.
fn send_to_app(channel: &UiChannel, event: &UiEvent) -> bool {
    let client = match lock_state(&channel.client, "control channel client").clone() {
        Some(client) => client,
        None => return false,
    };
    write_event(&client, event).is_ok()
}

/// Write one bounded, newline-terminated JSON event.
fn write_event(client: &AppClient, event: &UiEvent) -> Result<(), crate::DaemonError> {
    let mut guard = lock_state(&client.write, "app event writer");
    let mut line = serde_json::to_string(event)?;
    line.push('\n');
    guard.write_all(line.as_bytes())?;
    guard.flush()?;
    Ok(())
}

/// Serve one app connection until it ends: the newest connection wins the
/// slot, answers route to the pending consent wait, and `stop_sharing`
/// closes the active session.
fn serve_connection(
    stream: TcpStream,
    hub: DaemonHub,
    channel: UiChannel,
    mesh: crate::mesh::MeshControl,
) {
    stream.set_nonblocking(false).ok();
    let Ok(write) = stream.try_clone() else {
        return;
    };
    let write = Arc::new(Mutex::new(write));
    *lock_state(&channel.client, "control channel client") = Some(AppClient {
        write: Arc::clone(&write),
    });

    let mut reader = BufReader::new(stream);
    while let Some(line) = read_bounded_line(&mut reader) {
        match serde_json::from_str::<UiCommand>(line.trim()) {
            Ok(UiCommand::Answer { id, answer }) => {
                let mut pending = lock_state(&channel.pending, "pending consent");
                if let Some(waiting) = pending.as_mut() {
                    if waiting.id == id {
                        let _ = waiting.answer.send(Some(answer_to_consent(&answer)));
                    }
                }
            }
            Ok(UiCommand::StopSharing) => hub.stop_active(),
            Ok(UiCommand::MeshJoin { server, key }) => mesh.join(&server, &key),
            Ok(UiCommand::MeshLeave) => mesh.leave(),
            // A malformed line is ignored: the connection stays usable.
            Err(_) => {}
        }
    }

    // The app disconnected: drop the slot when it is still this connection.
    let mut slot = lock_state(&channel.client, "control channel client");
    if let Some(current) = slot.as_ref() {
        if Arc::ptr_eq(&current.write, &write) {
            *slot = None;
        }
    }
}

/// Map the app's answer word: "control" allows, "view" is view only, anything
/// else denies.
fn answer_to_consent(answer: &str) -> ConsentAnswer {
    match answer.trim().to_lowercase().as_str() {
        "control" => ConsentAnswer::AllowControl,
        "view" => ConsentAnswer::ViewOnly,
        _ => ConsentAnswer::Denied {
            reason: "denied by host".to_string(),
        },
    }
}

/// Read one newline-terminated line, bounded by [`MAX_LINE_BYTES`]; `None` at
/// end of input or an overlong line (which drops the connection). Bytes are
/// consumed one at a time from the buffered reader, so a read that delivered
/// several lines at once does not drop the ones after the first newline.
fn read_bounded_line(reader: &mut BufReader<TcpStream>) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consent::ConsentDecision;
    use crate::lock::poison;
    use crate::testutil;
    use crate::ui::HostUi;
    use rhydesk_directory::{ScopeFlag, ScopeFlags};
    use rhydesk_identity::Identity;
    use rhydesk_transport::StaticKeys;
    use std::io::BufRead;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    /// A fallback UI that records every call and answers with a fixed decision.
    struct RecordingFallback {
        asked: AtomicUsize,
        decision: ConsentDecision,
    }

    impl RecordingFallback {
        fn new(decision: ConsentDecision) -> Self {
            Self {
                asked: AtomicUsize::new(0),
                decision,
            }
        }
    }

    impl HostUi for RecordingFallback {
        fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
            self.asked.fetch_add(1, Ordering::Relaxed);
            self.decision.clone()
        }

        fn show_strip(&self, _name: &str, _scope: &[String]) {
            self.asked.fetch_add(1, Ordering::Relaxed);
        }

        fn hide_strip(&self) {
            self.asked.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn hub_in(dir: &std::path::Path) -> DaemonHub {
        let identity = Identity::generate();
        let keys = StaticKeys::generate();
        DaemonHub::new(identity, keys, dir.to_path_buf())
    }

    fn consent_request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
    }

    /// Connect as the app and read the next event line.
    fn app_connection(server: &ControlServer) -> (TcpStream, BufReader<TcpStream>) {
        let app = TcpStream::connect(server.addr).unwrap();
        // The serve thread takes the slot on its own thread. Wait for it so the
        // next ask goes through the channel instead of the fallback; a bounded
        // spin on a real condition, never a sleep.
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.channel.client.lock().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the app never registered on the channel"
            );
            std::thread::yield_now();
        }
        let reader = BufReader::new(app.try_clone().unwrap());
        (app, reader)
    }

    fn read_event(reader: &mut BufReader<TcpStream>) -> UiEvent {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => panic!("the control channel closed unexpectedly"),
            Ok(_) => {}
            Err(error) => panic!("control read failed: {error}"),
        }
        serde_json::from_str(line.trim()).unwrap()
    }

    fn send(app: &mut TcpStream, command: &UiCommand) {
        let mut line = serde_json::to_string(command).unwrap();
        line.push('\n');
        app.write_all(line.as_bytes()).unwrap();
        app.flush().unwrap();
    }

    #[test]
    fn the_app_answers_the_consent_prompt() {
        let dir = testutil::temp_dir("control-answer");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        );

        // The app connects; the hub asks on a worker that parks on the wait.
        let (mut app, mut reader) = app_connection(&server);
        let worker = std::thread::spawn(move || ui.ask_consent(&consent_request()));

        let event = read_event(&mut reader);
        assert_eq!(
            event,
            UiEvent::Consent {
                id: 1,
                name: "Road laptop".to_string(),
                fingerprint: "aaaa".to_string(),
                requested: vec!["view".to_string(), "control".to_string()],
                timeout_secs: 5,
            },
            "the prompt carries the request and the bounded window"
        );
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "control".to_string(),
            },
        );

        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(decision.scope.has(ScopeFlag::Control));
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app must not fall back to the stopgap UI"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn the_app_can_deny_and_choose_view_only() {
        let dir = testutil::temp_dir("control-deny");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = Arc::new(AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        ));

        // One connection answers two consecutive prompts: deny, then view only.
        let (mut app, mut reader) = app_connection(&server);
        let worker = std::thread::spawn({
            let ui = Arc::clone(&ui);
            move || ui.ask_consent(&consent_request())
        });
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 1, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "deny".to_string(),
            },
        );
        assert!(worker.join().unwrap().is_denied());

        let worker = std::thread::spawn({
            let ui = Arc::clone(&ui);
            move || ui.ask_consent(&consent_request())
        });
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 2, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 2,
                answer: "view".to_string(),
            },
        );
        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(!decision.scope.has(ScopeFlag::Control));

        testutil::cleanup(&dir);
    }

    #[test]
    fn no_answer_within_the_window_denies() {
        // The bounded wait is the timeout rule: an app that stays silent must
        // deny, and the fallback must not have been asked (task rd12 rule).
        let dir = testutil::temp_dir("control-timeout");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_millis(50),
        );

        // Connect through the barrier so the slot is taken, then stay silent.
        let (_app, _reader) = app_connection(&server);
        let decision = ui.ask_consent(&consent_request());
        assert!(decision.is_denied());
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app that stays silent must deny, not fall back"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn without_an_app_the_fallback_ui_takes_over() {
        let dir = testutil::temp_dir("control-fallback");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::approved(
            ScopeFlags::VIEW,
        )));
        let ui = AppHostUi::new(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
        );

        let decision = ui.ask_consent(&consent_request());
        assert!(!decision.is_denied());
        ui.show_strip("Road laptop", &["view".to_string()]);
        ui.hide_strip();
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            3,
            "every request falls back while no app is connected"
        );

        testutil::cleanup(&dir);
    }

    #[test]
    fn the_strip_goes_to_the_app_and_stop_sharing_closes_the_session() {
        let dir = testutil::temp_dir("control-strip");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::new(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
        );

        // Register a live session so stop_sharing has something to close.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = TcpStream::connect(addr).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (stop_tx, stop_rx) = mpsc::channel();
        let identity = Identity::generate();
        hub.register(
            *identity.device_id(),
            "Road laptop".to_string(),
            stop_tx,
            stream.try_clone().unwrap(),
        )
        .unwrap();

        let (mut app, mut reader) = app_connection(&server);
        ui.show_strip("Road laptop", &["view".to_string(), "control".to_string()]);
        assert_eq!(
            read_event(&mut reader),
            UiEvent::Strip {
                name: "Road laptop".to_string(),
                scope: vec!["view".to_string(), "control".to_string()],
            }
        );
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "the strip must reach the app, not the fallback"
        );

        // The app presses Stop sharing: the active session is signalled at once.
        send(&mut app, &UiCommand::StopSharing);
        assert!(
            stop_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "stop_sharing must signal the session"
        );
        drop(peer);

        testutil::cleanup(&dir);
    }

    #[test]
    fn an_overlong_line_drops_the_connection() {
        // Untrusted input is bounded before parsing (AGENTS.md): a line past
        // the cap drops the connection instead of filling memory.
        let dir = testutil::temp_dir("control-oversized");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();

        let mut app = TcpStream::connect(server.addr).unwrap();
        let payload = vec![b'x'; MAX_LINE_BYTES + 1024];
        app.write_all(&payload).unwrap();
        app.write_all(b"\n").unwrap();
        let mut sink = [0u8; 16];
        let read = app.read(&mut sink);
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the overlong line must drop the connection, got {read:?}"
        );

        testutil::cleanup(&dir);
    }

    /// Issue #9: a panicking holder poisons the channel's state locks; the
    /// next ask recovers the slot, the pending wait and the writer, and the
    /// consent still routes through the connected app instead of the fallback.
    #[test]
    fn the_control_channel_recovers_poisoned_slot_pending_and_writer_locks() {
        let dir = testutil::temp_dir("control-poison");
        let hub = hub_in(&dir);
        let server = spawn(0, hub.clone(), crate::mesh::MeshControl::inert()).unwrap();
        let fallback = Arc::new(RecordingFallback::new(ConsentDecision::denied("fallback")));
        let ui = AppHostUi::with_timeout(
            server.channel.clone(),
            Arc::clone(&fallback) as Arc<dyn HostUi>,
            Duration::from_secs(5),
        );

        let (mut app, mut reader) = app_connection(&server);
        // Poison the slot, the pending wait and the writer the way a
        // panicking holder leaves them: the app stays registered, so the
        // recovery must use the connected app, not the fallback.
        let write = Arc::clone(
            &server
                .channel
                .client
                .lock()
                .unwrap()
                .as_ref()
                .expect("the app is connected")
                .write,
        );
        poison(&server.channel.client);
        poison(&server.channel.pending);
        poison(&write);

        let worker = std::thread::spawn(move || ui.ask_consent(&consent_request()));
        let event = read_event(&mut reader);
        assert!(matches!(event, UiEvent::Consent { id: 1, .. }));
        send(
            &mut app,
            &UiCommand::Answer {
                id: 1,
                answer: "view".to_string(),
            },
        );

        let decision = worker.join().unwrap();
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert_eq!(
            fallback.asked.load(Ordering::Relaxed),
            0,
            "a connected app must not fall back to the stopgap UI"
        );

        testutil::cleanup(&dir);
    }

    /// Task rk3n step 4: a join or a leave sent over the control channel reaches
    /// the running mesh supervisor, so the daemon takes effect without a restart.
    #[test]
    fn a_mesh_join_and_leave_over_the_control_channel_reach_the_supervisor() {
        let dir = testutil::temp_dir("control-mesh");
        let hub = hub_in(&dir);
        let mesh = crate::mesh::MeshControl::inert();
        let server = spawn(0, hub.clone(), mesh.clone()).unwrap();
        let (mut app, _reader) = app_connection(&server);

        send(
            &mut app,
            &UiCommand::MeshJoin {
                server: "https://mesh.example".to_string(),
                key: "invite-key".to_string(),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while mesh.pending().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            mesh.pending(),
            Some(("https://mesh.example".to_string(), "invite-key".to_string())),
            "the join command must reach the mesh supervisor"
        );

        send(&mut app, &UiCommand::MeshLeave);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mesh.left() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            mesh.left(),
            "the leave command must reach the mesh supervisor"
        );

        testutil::cleanup(&dir);
    }
}
