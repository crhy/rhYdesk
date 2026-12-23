//! Issue #37 end to end: the sysvinit stop reaches the daemon as SIGTERM, and
//! the daemon stops its hub instead of dying where it stands - which is what
//! lets the live session end and release what the host holds. The hub's own
//! release proof lives in the hub tests; this file proves the signal path that
//! production takes on a desktop host.

#![cfg(unix)]

use std::time::Duration;

use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::term::watch_term;
use rhydesk_identity::Identity;
use rhydesk_transport::StaticKeys;

/// The stop a desktop host gets: SIGTERM ends the daemon's serving loop, so its
/// sessions end and release their input (issue #37).
#[test]
fn a_term_signal_stops_the_hub_the_daemon_serves() {
    let dir = std::env::temp_dir().join(format!(
        "rhydesk-term-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    ));
    let hub = DaemonHub::new(Identity::generate(), StaticKeys::generate(), dir);
    let stopped = watch_term(hub.clone());

    // Raise the signal on this process: the handler only raises the flag and the
    // watcher stops the hub, which is the stop the daemon's run loop waits for.
    let _ = unsafe { libc::raise(libc::SIGTERM) };
    assert!(
        stopped.recv_timeout(Duration::from_secs(5)).is_ok(),
        "SIGTERM must stop the hub the daemon serves"
    );
}
