//! Stopping the daemon on a term signal (issue #37): sysvinit stops the host by
//! sending SIGTERM, and a daemon that dies where it stands leaves whatever its
//! sessions still hold pressed on the display - the X server keeps the keys and
//! buttons down until something else moves them.
//!
//! The handler only raises a flag (a signal handler cannot take a lock); a
//! watcher thread notices it and calls [`DaemonHub::stop`], which ends the live
//! session through its own teardown and releases its input before the daemon
//! goes. Windows has no SIGTERM: there the daemon ends with the process, and the
//! app's stop is a kill.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::hub::DaemonHub;

/// Raised by the SIGTERM handler; the watcher reads it.
#[cfg(unix)]
static TERM: AtomicBool = AtomicBool::new(false);

/// The signal handler: raise the flag (both calls are async-signal-safe).
#[cfg(unix)]
extern "C" fn on_term(_signal: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}

/// Catch SIGTERM and stop the hub when it lands, so the daemon releases what its
/// sessions hold before it goes (issue #37). The returned channel receives once
/// the hub has been stopped, so a caller waits for it instead of sleeping.
///
/// Call it once, before the hub starts serving: the watcher thread lives as long
/// as the process, and the hub it stops is the one the daemon serves.
#[cfg(unix)]
pub fn watch_term(hub: DaemonHub) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_term as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            eprintln!("cannot watch for SIGTERM: the daemon will not release its input on stop");
            return rx;
        }
    }
    thread::spawn(move || {
        while !TERM.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        hub.stop();
        let _ = tx.send(());
    });
    rx
}
