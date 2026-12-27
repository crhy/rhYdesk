//! The supervisor end to end (task rd37, issue #14): the real `rhydeskd`
//! binary run with `--supervise`. The restart test uses a child that exits at
//! once with a restartable code (a held port: the child cannot bind it and
//! exits 1); the lock test starts a second supervisor against a held lock; the
//! SIGTERM test runs a real daemon with a live vault and proves the signal ends
//! both processes. No test sleeps: every wait blocks on a process pipe or a
//! bounded channel receive.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_rhydeskd");

/// A throwaway directory, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-supervise-{tag}-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A port nobody holds: bind 0, read it, release it.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// A port the caller holds: the listener is kept alive, so the daemon child
/// refuses to bind it and exits 1 - a restartable code (the supervisor itself
/// parses the same arguments, so the exit must come from the child's bind, not
/// from argument parsing).
fn held_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// A live vault in the data dir, so the child gets past `load_identity` and
/// only the held port stops it.
fn live_vault(dir: &std::path::Path) {
    rhydesk_identity::Vault::new(dir)
        .save(&rhydesk_identity::Identity::generate(), &[0x5a; 32])
        .unwrap();
}

/// The supervisor's own child, via /proc (the main thread's tid is the pid).
fn child_pids_of(pid: u32) -> Vec<u32> {
    fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .unwrap()
        .split_whitespace()
        .filter_map(|entry| entry.parse().ok())
        .collect()
}

/// Issue #14: the daemon exits (here it cannot bind the held port and exits 1,
/// a restartable code) and the supervisor restarts it, logging every exit in
/// the interim script's form; SIGTERM ends the supervisor with 0.
#[test]
fn a_fake_child_that_exits_is_restarted() {
    let data = TempDir::new("restart-data");
    let runtime = TempDir::new("restart-runtime");
    live_vault(&data.0);
    let (_held, port) = held_port();
    let mut supervisor = Command::new(BIN)
        .args(["--supervise", "--data-dir"])
        .arg(&data.0)
        .arg("--port")
        .arg(port.to_string())
        .env("XDG_RUNTIME_DIR", &runtime.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // The child's own error and the supervisor's restart lines share the
    // pipe; block on it, no sleeps, until two restarts are on record.
    let mut reader = BufReader::new(supervisor.stderr.take().unwrap());
    let mut restarts = 0;
    let mut saw_child_error = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line.starts_with("error: ") {
            saw_child_error = true;
        }
        if line.starts_with("rhydeskd exited with status ")
            && line.ends_with("; restarting in 3 s\n")
        {
            restarts += 1;
            if restarts == 2 {
                break;
            }
        }
    }
    assert!(saw_child_error, "the child must have run and been refused");
    assert_eq!(restarts, 2, "the child is restarted after every exit");

    assert_eq!(
        unsafe { libc::kill(supervisor.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let status = supervisor.wait().unwrap();
    assert!(
        status.success(),
        "SIGTERM ends the supervisor with 0: {status}"
    );
}

/// The lock: while one supervisor runs, a second one exits 0 at once and says
/// nothing; the first keeps supervising until its own SIGTERM.
#[test]
fn a_second_supervisor_with_the_lock_held_exits_zero() {
    let data = TempDir::new("lock-data");
    let runtime = TempDir::new("lock-runtime");
    live_vault(&data.0);
    let (_held, port) = held_port();
    let mut first = Command::new(BIN)
        .args(["--supervise", "--data-dir"])
        .arg(&data.0)
        .arg("--port")
        .arg(port.to_string())
        .env("XDG_RUNTIME_DIR", &runtime.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // The first child's refusal proves the first supervisor is up and holding
    // the lock before the second one is started. The reader is held for the
    // whole test: dropping it would close the supervisor's stderr, and the
    // next restart log would panic on the broken pipe and release the lock.
    let mut first_stderr = BufReader::new(first.stderr.take().unwrap());
    let mut line = String::new();
    first_stderr.read_line(&mut line).unwrap();
    assert!(
        line.starts_with("error: "),
        "the first supervisor must be running: {line}"
    );

    let mut second = Command::new(BIN)
        .args(["--supervise", "--data-dir"])
        .arg(&data.0)
        .arg("--port")
        .arg(port.to_string())
        .env("XDG_RUNTIME_DIR", &runtime.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = second.wait().unwrap();
    assert!(status.success(), "the second supervisor exits 0: {status}");
    let mut stderr = String::new();
    second
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.is_empty(),
        "the second supervisor says nothing: {stderr}"
    );

    assert_eq!(
        unsafe { libc::kill(first.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    assert!(first.wait().unwrap().success());
}

/// SIGTERM ends both: the supervisor forwards the signal to the child, and
/// the child - a real daemon with a live vault, up and listening - dies with
/// it. The child inherited the stderr pipe, so EOF on it arrives only when
/// both processes are gone; the freed port is the child's death certificate.
#[test]
fn sigterm_ends_the_supervisor_and_its_child() {
    let data = TempDir::new("sigterm-data");
    let runtime = TempDir::new("sigterm-runtime");
    // A live vault: the daemon binds its ports and stays up.
    rhydesk_identity::Vault::new(&data.0)
        .save(&rhydesk_identity::Identity::generate(), &[0x5a; 32])
        .unwrap();
    let port = free_port();
    let ui_port = free_port();
    let mut supervisor = Command::new(BIN)
        .args([
            "--supervise",
            "--port",
            &port.to_string(),
            "--ui-port",
            &ui_port.to_string(),
            "--data-dir",
        ])
        .arg(&data.0)
        .env("XDG_RUNTIME_DIR", &runtime.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = supervisor.stdout.take().unwrap();
    let stderr = supervisor.stderr.take().unwrap();

    // The child's first word is the hub's listening line; a thread reports
    // it and the main thread bounds the wait.
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stdout).read_line(&mut line);
        let _ = ready_tx.send((read.is_ok(), line));
    });
    let (_, first_line) = ready_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the daemon child never reported in");
    assert!(
        first_line.contains("rhydeskd listening on"),
        "the child must come up listening: {first_line}"
    );

    // The supervisor runs exactly one child; recorded so a hung teardown can
    // still be reaped.
    let children = child_pids_of(supervisor.id());
    assert_eq!(children.len(), 1, "the supervisor runs exactly one child");
    let child_pid = children[0];

    // The child inherited the supervisor's stderr: EOF on the pipe arrives
    // only when both processes are gone.
    let stderr_text = Arc::new(Mutex::new(String::new()));
    let (eof_tx, eof_rx) = mpsc::channel();
    std::thread::spawn({
        let stderr_text = Arc::clone(&stderr_text);
        move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => stderr_text.lock().unwrap().push_str(&line),
                }
            }
            let _ = eof_tx.send(());
        }
    });

    assert_eq!(
        unsafe { libc::kill(supervisor.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    if eof_rx.recv_timeout(Duration::from_secs(60)).is_err() {
        let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
        panic!(
            "SIGTERM did not end the supervisor and its child; stderr: {}",
            stderr_text.lock().unwrap()
        );
    }
    let status = supervisor.wait().unwrap();
    assert!(
        status.success(),
        "the supervisor exits 0 on SIGTERM: {status}"
    );

    // The child is gone, so its port is free again.
    assert!(
        TcpListener::bind(("0.0.0.0", port)).is_ok(),
        "the child must be gone once the supervisor ends"
    );
}
