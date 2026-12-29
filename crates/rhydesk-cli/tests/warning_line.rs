//! Issue #40 (qr4b step 5): the viewer prints one line for the host's red
//! warning. A real daemon hub on a private host Xvfb, the shipped window
//! viewer on a private viewer Xvfb, one loopback session between them; a
//! stranger's refused attempt raises the warning inside the running session
//! and the viewer prints exactly one line for it.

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
use rhydesk_session::PUMP_INTERVAL;
use rhydesk_transport::{Session, StaticKeys};

fn scope() -> ScopeFlags {
    ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
}

struct SendViewerWindow(Window);

// SAFETY: the window is only ever used by the one thread it is moved into, so
// the raw X11 pointers never cross threads.
unsafe impl Send for SendViewerWindow {}

fn pump_viewer(mut window: SendViewerWindow, mut established: Established) -> u64 {
    let session: &mut Session<rhydesk_transport::Link> = &mut established.session;
    let fd = established.viewer_stream.as_tcp().unwrap().as_raw_fd();
    window
        .0
        .pump(session, fd, true, None, true, None)
        .expect("the viewer pumps")
}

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

/// The refused stranger's warning prints as one line in the viewer's stdout.
#[test]
fn the_refused_stranger_prints_exactly_one_warning_line() {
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
        "rhydesk-warning-{}-{}",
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
    let stranger = Identity::generate();

    // Only the controller holds a grant and is the connected session; the
    // stranger holds none, so its refused attempt raises the red warning.
    let grants = GrantStore::open(&host_dir).expect("the grant store opens");
    grants
        .issue(
            host_device,
            *controller.device_id(),
            "Warning harness",
            scope(),
            None,
        )
        .expect("the grant is issued");

    let listener = DaemonHub::bind(0).expect("the hub binds");
    let addr: SocketAddr = listener.local_addr().expect("the address is known");

    let mut computers = Computers::open(&client_dir).expect("the computer list opens");
    computers
        .add(PeerRecord::new(
            *controller.device_id(),
            host_key,
            host_static,
            "harness",
            "harness",
            Platform::Linux,
        ))
        .expect("the host record is saved");
    let route = SocketAddr::from(([127, 0, 0, 1], addr.port()));
    computers
        .add_route(controller.device_id(), &route.to_string())
        .expect("the route is remembered");

    let hub = DaemonHub::new(host, static_keys, host_dir.clone())
        .with_warnings_about_itself()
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

    // Capture the viewer's stdout through a pipe: the viewer thread dups it
    // onto fd 1 for its whole pump and hands the bytes back, so the test
    // harness's own capture pipe is never clobbered under it.
    let mut fds = [0 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "the pipe opens");
    let (read_fd, write_fd) = (fds[0], fds[1]);

    let window =
        SendViewerWindow(Window::open(Some(&viewer_xvfb.display)).expect("the viewer opens"));
    let viewer_thread = std::thread::spawn(move || {
        let saved = unsafe { libc::dup(1) };
        assert!(saved >= 0, "fd 1 is saved");
        assert!(
            unsafe { libc::dup2(write_fd, 1) } >= 0,
            "stdout is redirected"
        );
        pump_viewer(window, established);
        unsafe {
            libc::dup2(saved, 1);
            libc::close(saved);
            libc::close(write_fd);
        }
    });
    std::thread::sleep(PUMP_INTERVAL * 2);

    // The stranger is refused: somebody is already connected. The hub raises
    // the warning inside the running session.
    assert!(
        establish_with_dial(
            &mut computers,
            &stranger,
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
        .is_err(),
        "the stranger was not refused"
    );

    // End the session the way the hub does; the warning has had two pump
    // intervals to reach the viewer and print.
    std::thread::sleep(PUMP_INTERVAL * 4);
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

    // Read what the viewer printed: the pipe ends when the thread closes it.
    let mut captured = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = unsafe { libc::read(read_fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        captured.extend_from_slice(&buffer[..read as usize]);
    }
    unsafe { libc::close(read_fd) };

    let text = String::from_utf8_lossy(&captured);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("tried from"))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "exactly one warning line is expected, got {lines:?} in:\n{text}"
    );
    let line = lines[0];
    assert!(
        line.contains("Unknown device tried from 127.0.0.1"),
        "the line names the stranger and its address: {line}"
    );
    assert!(
        line.contains("somebody is already connected"),
        "the line carries the refusal reason: {line}"
    );

    let _ = std::fs::remove_dir_all(&host_dir);
    let _ = std::fs::remove_dir_all(&client_dir);
}
