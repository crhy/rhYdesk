//! The host UI: the consent prompt and the host strip (task rd12).
//!
//! [`HostUi`] is the seam the hub drives; [`StdioHostUi`] asks on stdin and
//! prints the strip, which is what the sysvinit daemon uses when no desktop
//! session is running. The GTK4 prompt and strip ([`crate::gtk_ui`]) replaces
//! the stdio one when the feature is built; the Flutter UI comes later (rd15).

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use std::sync::Mutex;

use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::DaemonError;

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

/// The fixed decision [`AutoHostUi`] gives every session (task rd13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoConsent {
    /// Approve view and control without asking.
    Control,
    /// Approve view only without asking.
    View,
    /// Deny every session without asking.
    Deny,
}

impl AutoConsent {
    /// Parse the `--auto-consent` flag value; anything else is an argument error.
    pub fn parse(name: &str) -> Result<Self, DaemonError> {
        match name.trim().to_lowercase().as_str() {
            "control" => Ok(Self::Control),
            "view" => Ok(Self::View),
            "deny" => Ok(Self::Deny),
            other => Err(DaemonError::Argument(format!(
                "unknown --auto-consent mode: {other} (control, view or deny)"
            ))),
        }
    }

    /// The mode name, for logs and the usage text.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::View => "view",
            Self::Deny => "deny",
        }
    }
}

/// A UI with a fixed decision, for the two-VM gate (task rd13): the daemon
/// only reaches it behind `--auto-consent`, and says so on stderr, so a human
/// session never gets it by accident. The strip still prints, so the gate can
/// watch "Being viewed by" and "sharing stopped" on the daemon's stdout.
pub struct AutoHostUi {
    /// The decision every session gets.
    pub mode: AutoConsent,
    /// How many consent decisions were made.
    pub asked: AtomicUsize,
    /// How many strips were shown.
    pub shown: AtomicUsize,
    /// How many strips were hidden.
    pub hidden: AtomicUsize,
}

impl AutoHostUi {
    /// The fixed-decision UI for mode `mode`.
    pub fn new(mode: AutoConsent) -> Self {
        Self {
            mode,
            asked: AtomicUsize::new(0),
            shown: AtomicUsize::new(0),
            hidden: AtomicUsize::new(0),
        }
    }
}

impl HostUi for AutoHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let decision = match self.mode {
            AutoConsent::Control => resolve_consent(Some(ConsentAnswer::AllowControl)),
            AutoConsent::View => resolve_consent(Some(ConsentAnswer::ViewOnly)),
            AutoConsent::Deny => resolve_consent(Some(ConsentAnswer::Denied {
                reason: "auto-consent: no human approved this session".to_string(),
            })),
        };
        self.asked.fetch_add(1, Ordering::Relaxed);
        let granted = if decision.is_denied() {
            "nothing".to_string()
        } else {
            decision.granted.join(", ")
        };
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "auto-consent {} for {} ({}) - granted: {granted}",
            self.mode.label(),
            request.name,
            request.fingerprint,
        );
        let _ = out.flush();
        decision
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        self.shown.fetch_add(1, Ordering::Relaxed);
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "Being viewed by {name} ({}) - Stop sharing: revoke this device or stop the daemon",
            scope.join(", "),
        );
        let _ = out.flush();
    }

    fn hide_strip(&self) {
        self.hidden.fetch_add(1, Ordering::Relaxed);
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
    use rhydesk_directory::ScopeFlag;
    use std::time::Duration;

    fn request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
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

    #[test]
    fn the_auto_consent_modes_parse_from_their_names() {
        assert_eq!(AutoConsent::parse("control").unwrap(), AutoConsent::Control);
        assert_eq!(AutoConsent::parse("VIEW").unwrap(), AutoConsent::View);
        assert_eq!(AutoConsent::parse("deny").unwrap(), AutoConsent::Deny);
        assert!(matches!(
            AutoConsent::parse("teleport"),
            Err(DaemonError::Argument(_))
        ));
        assert_eq!(AutoConsent::Control.label(), "control");
        assert_eq!(AutoConsent::View.label(), "view");
        assert_eq!(AutoConsent::Deny.label(), "deny");
    }

    #[test]
    fn auto_consent_control_approves_view_and_control() {
        let ui = AutoHostUi::new(AutoConsent::Control);
        let decision = ui.ask_consent(&request());
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(decision.scope.has(ScopeFlag::Control));
        assert_eq!(ui.asked.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn auto_consent_view_grants_view_only() {
        let ui = AutoHostUi::new(AutoConsent::View);
        let decision = ui.ask_consent(&request());
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(!decision.scope.has(ScopeFlag::Control));
    }

    #[test]
    fn auto_consent_denied_refuses_every_session_with_a_reason() {
        let ui = AutoHostUi::new(AutoConsent::Deny);
        let decision = ui.ask_consent(&request());
        assert!(decision.is_denied());
        assert_eq!(
            decision.reason.as_deref(),
            Some("auto-consent: no human approved this session")
        );
    }

    #[test]
    fn the_auto_ui_counts_the_strips_it_shows_and_hides() {
        let ui = AutoHostUi::new(AutoConsent::Control);
        ui.show_strip("Road laptop", &["view".to_string(), "control".to_string()]);
        ui.hide_strip();
        assert_eq!(ui.shown.load(Ordering::Relaxed), 1);
        assert_eq!(ui.hidden.load(Ordering::Relaxed), 1);
    }
}
