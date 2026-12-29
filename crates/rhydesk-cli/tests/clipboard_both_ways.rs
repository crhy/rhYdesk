//! End-to-end clipboard (issue #20): a real daemon hub on a private host Xvfb,
//! the shipped window viewer on a private viewer Xvfb and one loopback session
//! between them. Text copied on one computer pastes on the other in both
//! directions, accents, a non-Latin script, several lines and an emoji arrive
//! unchanged. Nothing here touches a real computer: both displays are private
//! Xvfb servers and the link is 127.0.0.1.

#![cfg(unix)]

use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_cli::viewer::Window;
use rhydesk_core::client::{establish_with_dial, ClientOptions, Established};
use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::source::{NoopInputSink, NullFrameSource};
use rhydesk_daemon::ui::HostUi;
use rhydesk_directory::{Computers, GrantStore, PeerRecord, Platform, ScopeFlag, ScopeFlags};
use rhydesk_identity::Identity;
use rhydesk_session::xvfb::{x_access, Xvfb};
use rhydesk_session::{ClipboardGrant, SessionClipboard, PUMP_INTERVAL};
use rhydesk_transport::{Session, StaticKeys};

/// The scope the harness grants and requests: view, control and clipboard.
fn scope() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard])
}

/// How long a direction may take before the test calls it a failure: the
/// clipboard worker polls every 200 ms, so this is many polls.
const LIMIT: Duration = Duration::from_secs(20);

/// A viewer window moved to its own thread: Xlib is single-threaded per
/// connection, and only that thread ever touches the window.
struct SendViewerWindow(Window);

// SAFETY: the window is only ever used by the one thread it is moved into, so
// the raw X11 pointers never cross threads.
unsafe impl Send for SendViewerWindow {}

/// The viewer's side of the run: pump the window until the session ends.
fn pump_viewer(mut window: SendViewerWindow, mut established: Established) -> u64 {
    let session: &mut Session<rhydesk_transport::Link> = &mut established.session;
    let fd = established.viewer_stream.as_tcp().unwrap().as_raw_fd();
    window
        .0
        .pump(session, fd, true, None, true, None)
        .expect("the viewer pumps")
}

/// The host's answer to the consent prompt: always the requested scope.
struct FixedDecisionUi {
    decision: ConsentDecision,
}

impl HostUi for FixedDecisionUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        self.decision.clone()
    }

    fn show_strip(&self, _name: &str, _scope: &[String]) {}

    fn hide_strip(&self) {}
}

/// Poll `probe` until it answers, failing past [`LIMIT`].
fn wait_for<T>(label: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            started.elapsed() < LIMIT,
            "timed out waiting for {label} after {LIMIT:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Copy text on one computer and check it lands on the other's clipboard,
/// keeping the copying side serving its selection so the worker can read it.
#[test]
fn clipboard_text_pastes_on_the_other_computer_in_both_directions() {
    let _access = x_access();
    let Some(host_xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };
    let Some(viewer_xvfb) = Xvfb::start_unlocked() else {
        eprintln!("skipping: Xvfb not available");
        return;
    };

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let tag = format!(
        "rhydesk-clipboard-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let host_dir = std::env::temp_dir().join(format!("{tag}-host"));
    let client_dir = std::env::temp_dir().join(format!("{tag}-client"));
    std::fs::create_dir_all(&host_dir).expect("the host dir is created");
    std::fs::create_dir_all(&client_dir).expect("the client dir is created");

    let host = Identity::generate();
    let host_key = *host.public_key().as_bytes();
    let host_device = *host.device_id();
    let static_keys = StaticKeys::generate();
    let host_static = *static_keys.public();
    let controller = Identity::generate();
    let controller_device = *controller.device_id();

    GrantStore::open(&host_dir)
        .expect("the grant store opens")
        .issue(
            host_device,
            controller_device,
            "Clipboard harness",
            scope(),
            None,
        )
        .expect("the grant is issued");

    let listener = DaemonHub::bind(0).expect("the hub binds");
    let addr: SocketAddr = listener.local_addr().expect("the address is known");

    let mut computers = Computers::open(&client_dir).expect("the computer list opens");
    computers
        .add(PeerRecord::new(
            controller_device,
            host_key,
            host_static,
            "harness",
            "harness",
            Platform::Linux,
        ))
        .expect("the host record is saved");
    // The hub binds 0.0.0.0, which is not a route a peer can answer on; the
    // loopback address is.
    let route = SocketAddr::from(([127, 0, 0, 1], addr.port()));
    computers
        .add_route(&controller_device, &route.to_string())
        .expect("the route is remembered");

    let hub = DaemonHub::new(host, static_keys, host_dir.clone())
        .with_display(Some(host_xvfb.display.clone()));
    let hub_for_thread = hub.clone();
    let ui = Arc::new(FixedDecisionUi {
        decision: ConsentDecision::approved(scope()),
    });
    let hub_thread = std::thread::spawn(move || {
        let _ = hub_for_thread.run(
            listener,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(NoopInputSink),
        );
    });

    let established = establish_with_dial(
        &mut computers,
        &controller,
        &StaticKeys::generate(),
        ClientOptions {
            name: "harness".to_string(),
            host: None,
            port: Some(addr.port()),
            rate_hz: None,
            width: None,
            height: None,
            i444: true,
            ticket: None,
            self_name: String::new(),
            mesh_join: None,
            meeting: Vec::new(),
        },
        &mut |_| {},
        std::sync::Arc::new(|addr: std::net::SocketAddr| {
            Ok(rhydesk_transport::Link::tcp(std::net::TcpStream::connect(
                addr,
            )?))
        }),
    )
    .expect("the session establishes");
    assert!(
        established.granted.contains(&"clipboard".to_string()),
        "the host did not grant clipboard: {:?}",
        established.granted
    );
    assert!(
        established.clipboard,
        "the session does not report clipboard"
    );

    let window =
        SendViewerWindow(Window::open(Some(&viewer_xvfb.display)).expect("the viewer opens"));
    let viewer_thread = std::thread::spawn(move || pump_viewer(window, established));
    // The worker seeds "what the session found" on its first pass; copying
    // before that seeds it with the new text and nothing is reported.
    std::thread::sleep(PUMP_INTERVAL * 2);

    // Controller -> host: the text a program on the viewer's desktop copied.
    let text = "café ✓ 日本語\nsecond line 🎉";
    let mut controller_clip =
        SessionClipboard::new(Some(&viewer_xvfb.display), ClipboardGrant::Granted);
    controller_clip
        .set_text(text)
        .expect("the controller copies");
    let mut host_clip = SessionClipboard::new(Some(&host_xvfb.display), ClipboardGrant::Granted);
    let pasted = wait_for("the controller's text on the host clipboard", || {
        // Keep the controller's clipboard serving its selection request.
        let _ = controller_clip.get_text();
        host_clip.get_text().ok().flatten()
    });
    assert_eq!(pasted, text, "the host clipboard holds other text");

    // Host -> controller: the text a program on the host's desktop copied.
    host_clip
        .set_text("copied on the host")
        .expect("the host copies");
    let mut viewer_clip =
        SessionClipboard::new(Some(&viewer_xvfb.display), ClipboardGrant::Granted);
    let received = wait_for("the host's text on the viewer clipboard", || {
        let _ = host_clip.get_text();
        viewer_clip.get_text().ok().flatten()
    });
    assert_eq!(
        received, "copied on the host",
        "the viewer clipboard holds other text"
    );

    // End the session the way the hub does, then join every thread.
    hub.stop_active();
    viewer_thread.join().expect("the viewer thread ends");
    let hub_deadline = Instant::now() + Duration::from_secs(5);
    while hub.active_device().is_some() {
        assert!(
            Instant::now() < hub_deadline,
            "the active session did not end within 5 s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    hub.stop();
    hub_thread.join().expect("the hub thread ends");
    let _ = std::fs::remove_dir_all(&host_dir);
    let _ = std::fs::remove_dir_all(&client_dir);
}
