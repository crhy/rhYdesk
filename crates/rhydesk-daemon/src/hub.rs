//! The listening hub (task rd12): one TCP port, one controller at a time,
//! and the watches that make revoke and new invitations take effect at once.
//!
//! [`DaemonHub::run`] accepts connections on a non-blocking listener and runs
//! each through [`crate::session::handle_connection`] on its own thread. Every
//! tick it re-checks `access.json`: when the inbound list changes (a revoke,
//! an expiry, or a re-issue), the live session is re-authorized and closed if
//! the grant no longer passes - so revoking takes effect at once. The same
//! tick services [`DaemonHub::revoke_now`] (the direct signal) and
//! [`DaemonHub::stop`] (the sysvinit stop path).

use std::io;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use rhydesk_directory::Access;
use rhydesk_identity::{DeviceId, Identity};

use crate::session;
use crate::source::{FrameSource, InputSink};
use crate::ui::HostUi;
use crate::DaemonError;

/// How long the accept loop sleeps between polls, in milliseconds.
const ACCEPT_POLL_MS: u64 = 100;

/// Default TCP port the daemon listens on. `share` uses 21000 for pairing;
/// the daemon is its own listener, so it takes the next one.
pub const DEFAULT_PORT: u16 = 21001;

/// File name of the inbound list inside the directory folder.
const ACCESS_FILE: &str = "access.json";

/// The one active controller session.
#[derive(Clone)]
pub struct ActiveSession {
    pub device: DeviceId,
    pub name: String,
    pub stop: mpsc::Sender<()>,
}

/// The listening hub. Clone it to hand to connection threads.
#[derive(Clone)]
pub struct DaemonHub {
    identity: Arc<Identity>,
    data_dir: PathBuf,
    active: Arc<Mutex<Option<ActiveSession>>>,
    stop: Arc<AtomicBool>,
    close_request: Arc<Mutex<Option<DeviceId>>>,
    last_watch: Arc<Mutex<Option<SystemTime>>>,
}

impl DaemonHub {
    /// A hub over `identity`, reading its inbound list from `data_dir`.
    pub fn new(identity: Identity, data_dir: PathBuf) -> Self {
        Self {
            identity: Arc::new(identity),
            data_dir,
            active: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            close_request: Arc::new(Mutex::new(None)),
            last_watch: Arc::new(Mutex::new(None)),
        }
    }

    /// Bind the listening port; `0` asks the OS for an ephemeral port. The
    /// listener is non-blocking: [`DaemonHub::run`] polls it.
    pub fn bind(port: u16) -> Result<TcpListener, DaemonError> {
        let listener = TcpListener::bind(("0.0.0.0", port))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    }

    /// Accept connections until [`DaemonHub::stop`] is signalled.
    pub fn run(
        &self,
        listener: TcpListener,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> Result<(), DaemonError> {
        println!("rhydeskd listening on {}", listener.local_addr()?);
        while !self.stop.load(Ordering::Relaxed) {
            self.watch_access();
            self.service_close_request();
            match listener.accept() {
                Ok((stream, peer_addr)) => {
                    stream.set_nonblocking(false)?;
                    let hub = self.clone();
                    let ui = Arc::clone(&ui);
                    let source = Arc::clone(&source);
                    let sink = Arc::clone(&sink);
                    thread::spawn(move || {
                        if let Err(error) =
                            session::handle_connection(stream, peer_addr, hub, ui, source, sink)
                        {
                            println!("session from {peer_addr} failed: {error}");
                        }
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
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
    }

    /// Close the active session now: the strip's "Stop sharing" shortcut.
    pub fn stop_active(&self) {
        let active = self.active.lock().unwrap();
        if let Some(active) = active.as_ref() {
            let _ = active.stop.send(());
        }
    }

    /// Mark `device` for closing: the next tick closes its session. The CLI
    /// revoke path lands here through the `access.json` watch instead.
    pub fn revoke_now(&self, device: DeviceId) {
        *self.close_request.lock().unwrap() = Some(device);
    }

    /// The active controller, if any (one controller at a time).
    pub fn active_device(&self) -> Option<DeviceId> {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .map(|active| active.device)
    }

    /// The daemon's identity.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The directory folder holding `access.json` and the vault.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// Become the one active controller; fails when a session is active.
    pub fn register(
        &self,
        device: DeviceId,
        name: String,
        stop: mpsc::Sender<()>,
    ) -> Result<(), DaemonError> {
        let mut active = self.active.lock().unwrap();
        if active.is_some() {
            return Err(DaemonError::Argument(
                "another controller is connected".into(),
            ));
        }
        *active = Some(ActiveSession { device, name, stop });
        Ok(())
    }

    /// Drop the active slot once `device`'s session ends.
    pub fn unregister(&self, device: &DeviceId) {
        let mut active = self.active.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|active| active.device == *device)
        {
            *active = None;
        }
    }

    /// Close the active session when it belongs to `device`.
    fn close_active_if(&self, device: &DeviceId) {
        let active = self.active.lock().unwrap();
        if let Some(active) = active.as_ref() {
            if active.device == *device {
                let _ = active.stop.send(());
            }
        }
    }

    /// Service a direct close request from [`DaemonHub::revoke_now`].
    fn service_close_request(&self) {
        if let Some(device) = self.close_request.lock().unwrap().take() {
            self.close_active_if(&device);
        }
    }

    /// Re-check the inbound list whenever `access.json` changes: a revoke or
    /// an expiry closes the live session at once; a re-issue keeps it.
    fn watch_access(&self) {
        let path = self.data_dir.join(ACCESS_FILE);
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        if mtime == *self.last_watch.lock().unwrap() {
            return;
        }
        *self.last_watch.lock().unwrap() = mtime;

        let active = self.active.lock().unwrap().clone();
        let Some(active) = active else {
            return;
        };
        match Access::open(&self.data_dir) {
            Ok(access) => {
                if access.authorize(&active.device).is_err() {
                    println!("access changed for {}; closing session", active.device);
                    let _ = active.stop.send(());
                }
            }
            Err(error) => println!("watch: cannot read the access list: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpStream};
    use std::path::Path;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::Duration;

    use rhydesk_directory::{Access, ScopeFlag, ScopeFlags};
    use rhydesk_identity::{Identity, VerifyingKey};
    use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys, TransportError};

    use crate::consent::ConsentDecision;
    use crate::protocol::{
        hex_encode, ConsentResult, Hello, HelloAck, InputEvent, MouseButton, SessionRequest,
        HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_INPUT, KIND_REQUEST,
    };
    use crate::source::{FrameSource, InputSink, NullFrameSource, RecordingSink};
    use crate::testutil;
    use crate::ui::{FixedHostUi, HostUi};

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

    /// Start a hub on an ephemeral port; returns the hub and its address.
    fn spawn_hub(
        dir: &Path,
        identity: Identity,
        ui: Arc<dyn HostUi>,
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn InputSink>,
    ) -> (DaemonHub, SocketAddr) {
        let hub = DaemonHub::new(identity, dir.to_path_buf());
        let listener = DaemonHub::bind(0).unwrap();
        let addr = listener.local_addr().unwrap();
        let thread_hub = hub.clone();
        std::thread::spawn(move || {
            let _ = thread_hub.run(listener, ui, source, sink);
        });
        (hub, addr)
    }

    /// Connect a controller: hello, ack, handshake, request, and the consent
    /// result the host decided.
    fn establish(
        addr: &SocketAddr,
        controller: &Identity,
        host_key: VerifyingKey,
        scope: &[&str],
    ) -> Result<(Session<TcpStream>, ConsentResult), String> {
        let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(|error| error.to_string())?;

        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(controller.public_key().as_bytes()),
        };
        writehello(&mut stream, &hello)?;
        let ack = readack(&mut stream)?;
        if !ack.is_ok() {
            return Err(ack.reason.unwrap_or_else(|| "refused".to_string()));
        }

        let mut session = connect(
            controller,
            &StaticKeys::generate(),
            &SessionConfig::new(host_key),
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

    fn writehello(stream: &mut TcpStream, hello: &Hello) -> Result<(), String> {
        crate::protocol::write_bounded(
            stream,
            &serde_json::to_vec(hello).map_err(|e| e.to_string())?,
            HELLO_MAX_BYTES,
        )
        .map_err(|error| error.to_string())
    }

    fn readack(stream: &mut TcpStream) -> Result<HelloAck, String> {
        let bytes = crate::protocol::read_bounded(stream, HELLO_MAX_BYTES)
            .map_err(|error| error.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    fn recv_consent(session: &mut Session<TcpStream>) -> Result<ConsentResult, String> {
        let mut buffer = Vec::new();
        session
            .recv(&mut buffer)
            .map_err(|error| error.to_string())?;
        if buffer.first().copied() != Some(KIND_CONSENT) {
            return Err("expected a consent result".to_string());
        }
        serde_json::from_slice(&buffer[1..]).map_err(|e| e.to_string())
    }

    fn send_input(session: &mut Session<TcpStream>, event: &InputEvent) {
        let mut message = vec![KIND_INPUT];
        message.extend_from_slice(&serde_json::to_vec(event).unwrap());
        session.send(&message).unwrap();
    }

    fn view_and_control() -> ScopeFlags {
        ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
    }

    #[test]
    fn view_only_drops_input() {
        let dir = testutil::temp_dir("view-only");
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        let mut access = Access::open(&dir).unwrap();
        access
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
        let (hub, addr) = spawn_hub(&dir, host, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(&addr, &controller, host_key, &["view"]).unwrap();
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
    fn control_scope_applies_input() {
        let dir = testutil::temp_dir("control");
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        let mut access = Access::open(&dir).unwrap();
        access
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
        let (hub, addr) = spawn_hub(&dir, host, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) =
            establish(&addr, &controller, host_key, &["view", "control"]).unwrap();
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
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        let mut access = Access::open(&dir).unwrap();
        access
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
        let (hub, addr) = spawn_hub(&dir, host, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) =
            establish(&addr, &controller, host_key, &["view", "control"]).unwrap();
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

    #[test]
    fn denied_consent_closes_the_session() {
        let dir = testutil::temp_dir("denied");
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        let mut access = Access::open(&dir).unwrap();
        access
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
        let (hub, addr) = spawn_hub(&dir, host, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(&addr, &controller, host_key, &["view"]).unwrap();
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

    #[test]
    fn a_second_controller_is_refused_while_one_session_is_live() {
        let dir = testutil::temp_dir("one-controller");
        let host = Identity::generate();
        let host_key = host.public_key();
        let controller = Identity::generate();
        let controller_id = *controller.device_id();

        let mut access = Access::open(&dir).unwrap();
        access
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
        let (hub, addr) = spawn_hub(&dir, host, ui, Arc::new(NullFrameSource), sink);

        let (mut session, consent) = establish(&addr, &controller, host_key, &["view"]).unwrap();
        assert!(consent.is_approved());

        // A second controller is refused at hello while the first is live.
        let second = Identity::generate();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let hello = Hello {
            v: HELLO_VERSION,
            public_key: hex_encode(second.public_key().as_bytes()),
        };
        writehello(&mut stream, &hello).unwrap();
        let ack = readack(&mut stream).unwrap();
        assert!(!ack.is_ok());
        assert_eq!(
            ack.reason.as_deref(),
            Some("another controller is connected")
        );

        let _ = session.close();
        hub.stop();
        testutil::cleanup(&dir);
    }
}
