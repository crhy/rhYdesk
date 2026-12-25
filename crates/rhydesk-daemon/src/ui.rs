//! The host UI: the consent prompt and the host strip (task rd12).
//!
//! [`HostUi`] is the seam the hub drives; [`StdioHostUi`] asks on stdin and
//! prints the strip, which is what the sysvinit daemon uses when no desktop
//! session is running. The GTK4 prompt and strip ([`crate::gtk_ui`]) replaces
//! the stdio one when the feature is built; the Flutter UI comes later (rd15).

use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::Mutex;

use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};

/// The environment the local consent-UI choice sees (issue #13). Injected, so
/// the choice is tested without a real display or desktop session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiAvailability {
    /// The GTK4 prompt is available: the feature is built and it started.
    pub gtk4: bool,
    /// A desktop session is running: a display environment is set.
    pub display: bool,
    /// A zenity binary is on PATH.
    pub zenity: bool,
    /// The Windows host is running: the native consent dialog is available
    /// (task rd46).
    pub windows_dialog: bool,
}

/// The local consent UI the daemon falls back to when no desktop app is
/// connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackUi {
    /// The GTK4 window ([`crate::gtk_ui`]).
    Gtk4,
    /// A zenity dialog ([`crate::zenity_ui`]): the visible consent prompt on a
    /// desktop session without GTK4 (issue #13).
    Zenity,
    /// The native Windows consent dialog ([`crate::win_ui`]): the visible
    /// prompt on a Windows host (task rd46).
    WindowsDialog,
    /// stdin/stdout ([`StdioHostUi`]): the headless UI, or a desktop session
    /// where no visual prompt is possible - the daemon then warns loudly at
    /// startup naming the missing package, so the deny is never silent.
    Stdio,
}

/// The fallback chain of issue #13: the GTK4 prompt when it runs, else a
/// visible zenity dialog on a desktop session, else the native Windows dialog
/// on a Windows host (task rd46), else stdio. stdio is the end of the chain
/// only when there is no display, or when no visual prompt is possible and the
/// caller has warned loudly at startup.
pub fn select_fallback_ui(availability: UiAvailability) -> FallbackUi {
    if availability.gtk4 {
        FallbackUi::Gtk4
    } else if availability.display && availability.zenity {
        FallbackUi::Zenity
    } else if availability.windows_dialog {
        FallbackUi::WindowsDialog
    } else {
        FallbackUi::Stdio
    }
}

/// Whether a desktop session ends up with a visible consent prompt. False with
/// a display set means the daemon must warn loudly at startup naming the
/// missing package (issue #13: never a silent stdio deny inside a session).
pub fn visible_consent_prompt(availability: UiAvailability) -> bool {
    availability.gtk4
        || (availability.display && availability.zenity)
        || availability.windows_dialog
}

/// Whether a desktop session is running: a display environment is set
/// (`DISPLAY`, or `WAYLAND_DISPLAY` for a Wayland-only session).
pub fn desktop_session() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Whether a `zenity` binary is on PATH (the visible fallback of issue #13).
pub fn zenity_on_path() -> bool {
    zenity_available(std::env::var_os("PATH").as_deref())
}

/// The same PATH check with the environment injected, so the test never
/// depends on the machine's real PATH.
pub fn zenity_available(paths: Option<&std::ffi::OsStr>) -> bool {
    paths.is_some_and(|paths| std::env::split_paths(paths).any(|dir| dir.join("zenity").is_file()))
}

/// The warning's action button (qr4b step 1): a mesh visitor is blocked by
/// device ID - its address is the loopback sentinel every device shares - a
/// known device is revoked, an unknown visitor's address is blocked; a mesh
/// visitor with no proven device has no block button at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WarningAction {
    /// Revoke the named device now.
    Revoke(String),
    /// Block the named address for twenty-four hours.
    BlockAddress(String),
    /// Block the named device for twenty-four hours.
    BlockDevice(String),
    /// No action: the warning only offers Dismiss.
    None,
}

/// The action the warning offers, from what it carries.
pub fn warning_action(warning: &crate::protocol::Warning) -> WarningAction {
    if warning.mesh {
        warning
            .device
            .as_ref()
            .map_or(WarningAction::None, |device| {
                WarningAction::BlockDevice(device.clone())
            })
    } else if warning.known {
        WarningAction::Revoke(warning.device.clone().unwrap_or_default())
    } else {
        WarningAction::BlockAddress(warning.address.clone())
    }
}

impl WarningAction {
    /// The button's label, for the UIs that spell the mapping out.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Revoke(_) => "Revoke this device",
            Self::BlockAddress(_) => "Block this address",
            Self::BlockDevice(_) => "Block this device",
            Self::None => "Dismiss",
        }
    }

    /// Run the action through the UI's callbacks.
    pub fn apply(
        self,
        revoke: &std::sync::Arc<dyn Fn(String) + Send + Sync>,
        block: &std::sync::Arc<dyn Fn(String) + Send + Sync>,
        block_device: &std::sync::Arc<dyn Fn(String) + Send + Sync>,
    ) {
        match self {
            Self::Revoke(device) => (revoke)(device),
            Self::BlockAddress(address) => (block)(address),
            Self::BlockDevice(device) => (block_device)(device),
            Self::None => {}
        }
    }
}

/// One of the owner's own devices asking to connect while another is already
/// connected (task qr4c step 2): the host shows a calm line instead of the red
/// warning, and decides whether to end the first session and let this one in.
#[derive(Clone, Debug)]
pub struct ReplaceRequest {
    /// The device's name from the local inbound list.
    pub name: String,
    /// The short fingerprint of the device, for the line.
    pub fingerprint: String,
}

/// What the host answered to the calm "wants to connect too" line (task qr4c
/// step 2). Letting it in ends the running session and serves the newcomer;
/// dismissing keeps the running session and turns the newcomer away. No answer
/// within the consent window dismisses, like every other prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceDecision {
    /// End the running session and let this device in.
    LetItIn,
    /// Keep the running session and turn this device away.
    Dismiss,
}

/// What the daemon asks of the host UI for one session.
pub trait HostUi: Send + Sync {
    /// Ask the human for consent; an answer that never arrives denies.
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision;

    /// Ask the human about one of the owner's own devices trying to connect too
    /// (task qr4c step 2): a calm line, not the red warning. The default keeps
    /// the running session (dismiss), for UIs that do not raise it.
    fn ask_replace(&self, _request: &ReplaceRequest) -> ReplaceDecision {
        ReplaceDecision::Dismiss
    }

    /// Show the host strip: "Being viewed by <name> - Stop sharing".
    fn show_strip(&self, name: &str, scope: &[String]);

    /// Tell the app, when it is open, who is viewing. Unlike [`Self::show_strip`]
    /// it never puts a dialog on the desktop: the notification is up already.
    fn show_strip_in_app(&self, _name: &str, _scope: &[String]) {}

    /// Hide the host strip when the session ends.
    fn hide_strip(&self);

    /// Show the host's red warning that somebody else is trying to connect
    /// (issue #40 step 4): red, large, on top, stays until dismissed, never
    /// taking the keyboard from the running session and never covering the Stop
    /// sharing button. The default does nothing, for UIs that do not raise it.
    fn show_warning(&self, _warning: &crate::protocol::Warning) {}
}

/// The stdin/stdout UI used when no desktop session is running. The reader is
/// injectable and the window is configurable so tests never sleep.
pub struct StdioHostUi {
    timeout: Duration,
    read_line: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl StdioHostUi {
    /// The production UI: reads stdin, waits [`CONSENT_TIMEOUT_SECS`].
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(CONSENT_TIMEOUT_SECS),
            read_line: Arc::new(|| {
                let mut line = String::new();
                match std::io::stdin().lock().read_line(&mut line) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(line),
                }
            }),
        }
    }

    /// A UI that reads from `read_line` and waits at most `timeout` (tests).
    pub fn with_reader(
        read_line: Arc<dyn Fn() -> Option<String> + Send + Sync>,
        timeout: Duration,
    ) -> Self {
        Self { timeout, read_line }
    }

    /// Map one stdin line to an answer; nothing affirmative denies.
    fn answer_for(line: &str) -> Option<ConsentAnswer> {
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => Some(ConsentAnswer::AllowControl),
            "v" | "view" => Some(ConsentAnswer::ViewOnly),
            _ => Some(ConsentAnswer::Denied {
                reason: "not approved".to_string(),
            }),
        }
    }
}

impl Default for StdioHostUi {
    fn default() -> Self {
        Self::new()
    }
}

impl HostUi for StdioHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "Allow {} ({}) to connect? scope requested: {} - [y]es control / [v]iew only / [n]o, {}s",
            request.name,
            request.fingerprint,
            request.requested.join(", "),
            self.timeout.as_secs(),
        );
        let _ = out.flush();

        // Read the line on a worker so the wait is bounded: no answer within
        // the window denies (task rd12), and the worker never blocks the hub.
        let (tx, rx) = mpsc::channel();
        let read_line = Arc::clone(&self.read_line);
        std::thread::spawn(move || {
            let _ = tx.send(read_line());
        });
        let answer = match rx.recv_timeout(self.timeout) {
            Ok(Some(line)) => Self::answer_for(&line),
            Ok(None) | Err(_) => None,
        };
        resolve_consent(answer)
    }

    fn ask_replace(&self, request: &ReplaceRequest) -> ReplaceDecision {
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "{} ({}) wants to connect too - [y]es end the running session / [n]o keep it, {}s",
            request.name,
            request.fingerprint,
            self.timeout.as_secs(),
        );
        let _ = out.flush();
        let (tx, rx) = mpsc::channel();
        let read_line = Arc::clone(&self.read_line);
        std::thread::spawn(move || {
            let _ = tx.send(read_line());
        });
        match rx.recv_timeout(self.timeout) {
            Ok(Some(line)) if matches!(line.trim().to_lowercase().as_str(), "y" | "yes") => {
                ReplaceDecision::LetItIn
            }
            _ => ReplaceDecision::Dismiss,
        }
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "Being viewed by {name} ({}) - Stop sharing: revoke this device or stop the daemon",
            scope.join(", "),
        );
        let _ = out.flush();
    }

    fn hide_strip(&self) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "sharing stopped");
        let _ = out.flush();
    }
}

/// A UI with a fixed decision and a recorded strip, for the hub and session
/// tests (task rd12: consent timeout denies, view-only drops input, revoke
/// mid-session closes it). The red warnings it raised are recorded too
/// (issue #40 step 4), so a test reads them instead of watching the screen.
#[cfg(test)]
pub struct FixedHostUi {
    pub decision: ConsentDecision,
    /// The answer to the calm "wants to connect too" line (task qr4c step 2).
    pub replace: ReplaceDecision,
    pub strip: Mutex<Vec<(String, Vec<String>)>>,
    pub hidden: AtomicUsize,
    pub warnings: Mutex<Vec<crate::protocol::Warning>>,
    /// The replacement requests raised, so a test reads them (task qr4c step 2).
    pub replaces: Mutex<Vec<ReplaceRequest>>,
}

#[cfg(test)]
impl FixedHostUi {
    pub fn new(decision: ConsentDecision) -> Self {
        Self {
            decision,
            replace: ReplaceDecision::Dismiss,
            strip: Mutex::new(Vec::new()),
            hidden: AtomicUsize::new(0),
            warnings: Mutex::new(Vec::new()),
            replaces: Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
impl HostUi for FixedHostUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        self.decision.clone()
    }

    fn ask_replace(&self, request: &ReplaceRequest) -> ReplaceDecision {
        self.replaces.lock().unwrap().push(request.clone());
        self.replace
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        self.strip
            .lock()
            .unwrap()
            .push((name.to_string(), scope.to_vec()));
    }

    fn hide_strip(&self) {
        self.hidden.fetch_add(1, Ordering::Relaxed);
    }

    fn show_warning(&self, warning: &crate::protocol::Warning) {
        self.warnings.lock().unwrap().push(warning.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use std::time::Duration;

    fn request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
    }

    #[test]
    fn the_desktop_session_gets_the_silent_stdio_ui() {
        // Issue #13's repro, with the environment injected: on a host without
        // GTK4 inside a desktop session where no visual prompt is possible
        // either, the local UI is stdio - and the daemon must then warn loudly
        // at startup (visible_consent_prompt is false). The chain guarantees a
        // desktop session with a visible prompt available never lands here.
        let availability = UiAvailability {
            gtk4: false,
            display: true,
            zenity: false,
            windows_dialog: false,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::Stdio);
        assert!(!visible_consent_prompt(availability));
    }

    #[test]
    fn a_desktop_session_without_gtk4_gets_the_zenity_prompt() {
        // The fix for issue #13: GTK4 missing, desktop session running, zenity
        // on PATH -> the visible dialog, never the silent stdio prompt.
        let availability = UiAvailability {
            gtk4: false,
            display: true,
            zenity: true,
            windows_dialog: false,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::Zenity);
        assert!(visible_consent_prompt(availability));
    }

    #[test]
    fn gtk4_wins_the_chain_when_it_runs() {
        let availability = UiAvailability {
            gtk4: true,
            display: true,
            zenity: true,
            windows_dialog: false,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::Gtk4);
        assert!(visible_consent_prompt(availability));
    }

    #[test]
    fn a_windows_host_gets_the_native_dialog() {
        // Task rd46: a Windows host has no DISPLAY environment and no zenity,
        // so the chain must fall through to the native dialog - never to the
        // silent stdio prompt - and the startup check must call it visible.
        let availability = UiAvailability {
            gtk4: false,
            display: false,
            zenity: false,
            windows_dialog: true,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::WindowsDialog);
        assert!(visible_consent_prompt(availability));
    }

    #[test]
    fn the_headless_daemon_gets_the_stdio_ui() {
        // No display: stdio is the documented headless UI; the loud startup
        // message is for desktop sessions only (main.rs checks both).
        let availability = UiAvailability {
            gtk4: false,
            display: false,
            zenity: false,
            windows_dialog: false,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::Stdio);
    }

    #[test]
    fn zenity_is_found_only_on_an_injected_path_with_one() {
        // The chain picks zenity only when a binary is actually on PATH; the
        // check is injected so the test never depends on the real PATH.
        let dir = testutil::temp_dir("zenity-path");
        assert!(!zenity_available(Some(dir.as_os_str())));
        std::fs::write(dir.join("zenity"), "#!/bin/sh\nexit 1\n").unwrap();
        assert!(zenity_available(Some(dir.as_os_str())));
        assert!(!zenity_available(None));
        testutil::cleanup(&dir);
    }

    #[test]
    fn no_answer_within_the_window_denies() {
        // The reader parks forever, so only the window can end the wait: the
        // result must be a denial, which is the timeout rule of task rd12.
        let ui = StdioHostUi::with_reader(
            Arc::new(|| {
                std::thread::park();
                unreachable!()
            }),
            Duration::from_millis(20),
        );
        let decision = ui.ask_consent(&request());
        assert!(decision.is_denied());
        assert!(decision.reason.is_some());
    }

    #[test]
    fn stdin_lines_map_to_the_three_answers() {
        let yes =
            StdioHostUi::with_reader(Arc::new(|| Some("y\n".to_string())), Duration::from_secs(5));
        assert!(!yes.ask_consent(&request()).is_denied());

        let view = StdioHostUi::with_reader(
            Arc::new(|| Some("view".to_string())),
            Duration::from_secs(5),
        );
        let decision = view.ask_consent(&request());
        assert!(!decision.is_denied());
        assert_eq!(decision.granted, vec!["view".to_string()]);

        let no =
            StdioHostUi::with_reader(Arc::new(|| Some("n".to_string())), Duration::from_secs(5));
        assert!(no.ask_consent(&request()).is_denied());
    }

    #[test]
    fn end_of_input_denies_like_a_timeout() {
        let ui = StdioHostUi::with_reader(Arc::new(|| None), Duration::from_secs(5));
        assert!(ui.ask_consent(&request()).is_denied());
    }
}
