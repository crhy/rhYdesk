//! Issue #9 end to end: a panicking holder poisons the daemon's state locks,
//! and the next acquirer recovers and carries on. The hub's own proof lives in
//! the hub tests; this file proves the control channel, the frame queue and
//! the zenity strip recover the same way through their production paths.

use std::io::{BufRead, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::{ConsentDecision, ConsentRequest};
use rhydesk_daemon::control::{spawn, AppHostUi, UiCommand};
use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::mesh::MeshControl;
use rhydesk_daemon::protocol::Frame;
use rhydesk_daemon::source::{FrameQueue, FrameSource};
use rhydesk_daemon::ui::HostUi;
// The zenity strip test below is the only user of this import, and it is
// Unix-only (the strip is a desktop-Unix UI), so the import is gated with it:
// on Windows it would be an unused import under -D warnings (issue #4's
// Windows CI, run 51247384761).
#[cfg(unix)]
use rhydesk_daemon::zenity_ui::ZenityHostUi;
use rhydesk_directory::ScopeFlag;
use rhydesk_identity::Identity;
use rhydesk_transport::StaticKeys;

/// A fallback UI that records every call and answers with a fixed decision.
struct RecordingFallback {
    asked: AtomicUsize,
    decision: ConsentDecision,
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

/// Poison a lock the way a panicking holder does: take the guard, panic while
/// still holding it. The panic stays inside the scoped thread; the poison
/// remains.
fn poison<T: Send>(lock: &Mutex<T>) {
    let _ = std::panic::catch_unwind(|| {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _guard = lock.lock().unwrap();
                panic!("poison on purpose");
            });
        });
    });
}

/// A fresh directory per test, under the system temp dir.
fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rhydesk-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #9 end to end: a panicking holder poisons the control channel's
/// state locks; the next ask recovers the slot, the pending wait and the
/// writer, and the consent still routes through the connected app.
#[test]
fn a_panicking_holder_poisons_the_control_channel_locks_and_the_next_ask_recovers() {
    let dir = temp_dir("lock-poison-control");
    let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir.clone());
    let server = spawn(0, hub, MeshControl::inert()).unwrap();
    let fallback = Arc::new(RecordingFallback {
        asked: AtomicUsize::new(0),
        decision: ConsentDecision::denied("fallback"),
    });
    let ui = AppHostUi::with_timeout(
        server.channel.clone(),
        Arc::clone(&fallback) as Arc<dyn HostUi>,
        Duration::from_secs(5),
    );

    // Connect as the app, open with the hello (task rk3o step 1), and wait for
    // the serve thread to take the slot.
    let mut app = TcpStream::connect(server.addr).unwrap();
    let hello = rhydesk_daemon::control::Hello {
        token: server.token.clone(),
        role: rhydesk_daemon::control::Role::App,
    };
    let mut hello_line = serde_json::to_string(&hello).unwrap();
    hello_line.push('\n');
    app.write_all(hello_line.as_bytes()).unwrap();
    app.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.channel.client.lock().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the app never registered on the channel"
        );
        std::thread::yield_now();
    }
    let mut reader = std::io::BufReader::new(app.try_clone().unwrap());

    // Poison the slot, the pending wait and the writer the way a panicking
    // holder leaves them: the app stays registered, so the recovery must use
    // the connected app, not the fallback.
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

    let worker = std::thread::spawn(move || {
        ui.ask_consent(&ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        })
    });

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(
        line.contains("\"kind\":\"consent\"") && line.contains("\"id\":1"),
        "the consent event must reach the app through the recovered locks: {line}"
    );

    let mut answer = serde_json::to_string(&UiCommand::Answer {
        id: 1,
        answer: "view".to_string(),
    })
    .unwrap();
    answer.push('\n');
    app.write_all(answer.as_bytes()).unwrap();
    app.flush().unwrap();

    let decision = worker.join().unwrap();
    assert!(!decision.is_denied());
    assert!(decision.scope.has(ScopeFlag::View));
    assert_eq!(
        fallback.asked.load(Ordering::Relaxed),
        0,
        "a connected app must not fall back to the stopgap UI"
    );

    cleanup(&dir);
}

/// Issue #9 end to end: a panicking holder poisons the frame queue's locks;
/// the next push recovers them and the frames still stream in order.
#[test]
fn a_panicking_holder_poisons_the_frame_queue_locks_and_the_next_pusher_recovers() {
    let queue = FrameQueue::new();
    poison(&queue.frames);
    poison(&queue.wake);
    queue.push(Frame::new(0, 0, 1, 1, vec![1]));
    queue.push(Frame::new(1, 33, 1, 1, vec![2]));
    assert_eq!(queue.try_frame().unwrap().seq, 0);
    assert_eq!(queue.try_frame().unwrap().seq, 1);
    queue.set_wake(None);
    queue.serve_wake();
    assert!(queue.try_frame().is_none());
}

/// Issue #9 end to end: a panicking holder poisons the zenity strip lock;
/// hiding recovers it and kills the strip child it was holding.
#[cfg(unix)]
#[test]
fn a_panicking_holder_poisons_the_zenity_strip_lock_and_hiding_kills_the_child() {
    let ui = ZenityHostUi::with_binary(
        "/bin/sh",
        Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>,
        Arc::new(|_: String| {}) as Arc<dyn Fn(String) + Send + Sync>,
        Arc::new(|_: String| {}) as Arc<dyn Fn(String) + Send + Sync>,
        Arc::new(|_: String| {}) as Arc<dyn Fn(String) + Send + Sync>,
        Duration::from_secs(5),
    );
    let child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("sleep 30")
        .spawn()
        .unwrap();
    let pid = child.id();
    *ui.strip.lock().unwrap() = Some(child);
    poison(&ui.strip);
    ui.hide_strip();

    // The recovered child was killed and reaped: its /proc entry is gone.
    let proc_path = format!("/proc/{pid}");
    let proc = std::path::Path::new(&proc_path);
    let deadline = Instant::now() + Duration::from_secs(5);
    while proc.exists() {
        assert!(Instant::now() < deadline, "the strip child must be reaped");
        std::thread::yield_now();
    }
}
