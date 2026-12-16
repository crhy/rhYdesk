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
}

/// The local consent UI the daemon falls back to when no desktop app is
/// connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackUi {
    /// The GTK4 window ([`crate::gtk_ui`]).
    Gtk4,
    /// stdin/stdout ([`StdioHostUi`]).
    Stdio,
}

/// The local UI to use: the GTK4 prompt when it is available, stdio otherwise.
/// Issue #13 replaces the else side with a visible chain (a zenity dialog on a
/// desktop session); this seam is the choice the issue's repro pins.
pub fn select_fallback_ui(availability: UiAvailability) -> FallbackUi {
    if availability.gtk4 {
        FallbackUi::Gtk4
    } else {
        FallbackUi::Stdio
    }
}

/// Whether a desktop session is running: a display environment is set
/// (`DISPLAY`, or `WAYLAND_DISPLAY` for a Wayland-only session).
pub fn desktop_session() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// What the daemon asks of the host UI for one session.
pub trait HostUi: Send + Sync {
    /// Ask the human for consent; an answer that never arrives denies.
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision;

    /// Show the host strip: "Being viewed by <name> - Stop sharing".
    fn show_strip(&self, name: &str, scope: &[String]);

    /// Hide the host strip when the session ends.
    fn hide_strip(&self);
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
/// mid-session closes it).
#[cfg(test)]
pub struct FixedHostUi {
    pub decision: ConsentDecision,
    pub strip: Mutex<Vec<(String, Vec<String>)>>,
    pub hidden: AtomicUsize,
}

#[cfg(test)]
impl FixedHostUi {
    pub fn new(decision: ConsentDecision) -> Self {
        Self {
            decision,
            strip: Mutex::new(Vec::new()),
            hidden: AtomicUsize::new(0),
        }
    }
}

#[cfg(test)]
impl HostUi for FixedHostUi {
    fn ask_consent(&self, _request: &ConsentRequest) -> ConsentDecision {
        self.decision.clone()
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
}

#[cfg(test)]
mod tests {
    use super::*;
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
        // GTK4 inside a desktop session, the local UI is today's stdio prompt
        // - the prompt goes to the log, denies after 30 s, and nobody at the
        // screen ever sees it. The visible chain replaces this choice; until
        // then this pins the silent behaviour it replaces.
        let availability = UiAvailability {
            gtk4: false,
            display: true,
        };
        assert_eq!(select_fallback_ui(availability), FallbackUi::Stdio);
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
