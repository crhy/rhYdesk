//! Clipboard sync for one session (0.1.1, rhY 2026-12-18: copy and paste
//! between computers, granted with Allow control, on Linux and Windows).
//!
//! A worker thread owns the [`SessionClipboard`] for the session. Clipboard
//! calls can block (an X11 owner has [`PUMP_INTERVAL`]-scale latency and a
//! slow owner up to 1.5 s), so they never run on the session pump: the pump
//! hands the worker text that arrived from the peer ([`ClipboardSync::set_remote`])
//! and takes the local changes it saw ([`ClipboardSync::take_local_change`]).
//!
//! The worker polls the local clipboard every [`PUMP_INTERVAL`]. On X11 the
//! poll is also what serves paste requests while this session owns the
//! CLIPBOARD selection, so it never stops while the session lives. A text the
//! worker set from the peer is remembered and never reported back (no echo),
//! and texts over [`CLIPBOARD_SYNC_MAX_BYTES`] are not reported at all (one
//! transport message carries one clipboard text). Dropping the sync stops the
//! worker; the session-scoped release then frees the selection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{ClipboardGrant, SessionClipboard};

/// The largest clipboard text one sync message carries: it must fit one
/// transport message (65 535 bytes minus framing) with room for the kind byte.
/// Larger texts stay local.
pub const CLIPBOARD_SYNC_MAX_BYTES: usize = 60 * 1024;

/// How often the worker looks at the local clipboard (and, on X11, serves
/// paste requests for text it owns).
pub const PUMP_INTERVAL: Duration = Duration::from_millis(200);

/// Back-off after the platform clipboard could not be opened (no display).
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

/// The clipboard worker of one session.
pub struct ClipboardSync {
    remote_tx: Sender<String>,
    changes_rx: Receiver<String>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ClipboardSync {
    /// Start the worker. `display` is the X11 display (`None` = `$DISPLAY`);
    /// Windows ignores it.
    pub fn start(display: Option<String>) -> Self {
        let (remote_tx, remote_rx) = mpsc::channel::<String>();
        let (changes_tx, changes_rx) = mpsc::channel::<String>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("rhydesk-clipboard".into())
            .spawn(move || worker(display, &remote_rx, &changes_tx, &worker_stop))
            .ok();
        Self {
            remote_tx,
            changes_rx,
            stop,
            handle,
        }
    }

    /// Text the peer copied: put it on the local clipboard.
    pub fn set_remote(&self, text: String) {
        let _ = self.remote_tx.send(text);
    }

    /// The newest local clipboard change since the last call, if any.
    pub fn take_local_change(&self) -> Option<String> {
        let mut latest = None;
        while let Ok(text) = self.changes_rx.try_recv() {
            latest = Some(text);
        }
        latest
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn open(display: Option<&str>) -> SessionClipboard {
    #[cfg(target_os = "windows")]
    {
        let _ = display;
        SessionClipboard::new(ClipboardGrant::Granted)
    }
    #[cfg(not(target_os = "windows"))]
    {
        SessionClipboard::new(display, ClipboardGrant::Granted)
    }
}

fn worker(
    display: Option<String>,
    remote_rx: &Receiver<String>,
    changes_tx: &Sender<String>,
    stop: &AtomicBool,
) {
    let mut clip = open(display.as_deref());
    // The text both sides already agree on: what the worker last set from the
    // peer or last reported. Seeded with the clipboard as the session found
    // it, so starting a session does not push whatever was copied earlier.
    let mut known: Option<String> = clip.get_text().ok().flatten();
    while !stop.load(Ordering::Relaxed) {
        loop {
            match remote_rx.try_recv() {
                Ok(text) => {
                    if clip.set_text(&text).is_ok() {
                        known = Some(text);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let probed = clip.get_text();
        match probed {
            Ok(Some(text)) => {
                if known.as_deref() != Some(text.as_str()) {
                    known = Some(text.clone());
                    if text.len() <= CLIPBOARD_SYNC_MAX_BYTES && changes_tx.send(text).is_err() {
                        return;
                    }
                }
            }
            Ok(None) => {}
            Err(_) => {
                // No display yet, or the clipboard is busy: try again later.
                sleep_unless_stopped(RETRY_INTERVAL, stop);
                continue;
            }
        }
        sleep_unless_stopped(PUMP_INTERVAL, stop);
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(step);
        waited += step;
    }
}

#[cfg(all(test, unix, not(target_os = "android")))]
mod tests {
    use super::*;
    use crate::xvfb;
    use std::time::Instant;

    fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Text from the peer lands on the host clipboard where any program can
    /// paste it, and a local copy is reported once - never echoed back.
    #[test]
    fn remote_text_is_pasteable_and_local_copies_are_reported_once() {
        xvfb::init_x_threads();
        let Some(xserver) = xvfb::Xvfb::start() else {
            assert!(
                std::env::var_os("RHYDESK_REQUIRE_XVFB").is_none(),
                "RHYDESK_REQUIRE_XVFB is set but Xvfb could not start"
            );
            eprintln!("skipping: no Xvfb");
            return;
        };
        let sync = ClipboardSync::start(Some(xserver.display.clone()));
        // Let the worker take the (empty) starting clipboard.
        std::thread::sleep(PUMP_INTERVAL * 2);

        // Peer -> host: another program on the host pastes the text.
        sync.set_remote("from the laptop".to_string());
        let mut other = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        let pasted = wait_for("the remote text on the host clipboard", || {
            other
                .get_text()
                .ok()
                .flatten()
                .filter(|text| text == "from the laptop")
        });
        assert_eq!(pasted, "from the laptop");
        // ...and it is not reported back to the peer.
        std::thread::sleep(PUMP_INTERVAL * 3);
        assert_eq!(sync.take_local_change(), None);

        // Host -> peer: a program on the host copies new text.
        other.set_text("copied on the host").unwrap();
        let reported = wait_for("the local copy", || {
            // Keep `other` serving the selection while the worker reads it.
            let _ = other.get_text();
            sync.take_local_change()
        });
        assert_eq!(reported, "copied on the host");
    }

    #[test]
    fn oversized_local_text_stays_local() {
        xvfb::init_x_threads();
        let Some(xserver) = xvfb::Xvfb::start() else {
            assert!(std::env::var_os("RHYDESK_REQUIRE_XVFB").is_none());
            return;
        };
        let sync = ClipboardSync::start(Some(xserver.display.clone()));
        std::thread::sleep(PUMP_INTERVAL * 2);
        let mut other = SessionClipboard::new(Some(&xserver.display), ClipboardGrant::Granted);
        other
            .set_text(&"x".repeat(CLIPBOARD_SYNC_MAX_BYTES + 1))
            .unwrap();
        for _ in 0..10 {
            let _ = other.get_text();
            std::thread::sleep(PUMP_INTERVAL);
        }
        assert_eq!(sync.take_local_change(), None);
    }
}
