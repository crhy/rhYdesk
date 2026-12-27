//! The zenity consent prompt and host strip: the visible fallback for a
//! desktop session without GTK4 (issue #13).
//!
//! Zenity needs no GTK linkage, so a host without `libgtk-4-dev` (the
//! standalone GTK4 prompt) still gets a visible consent dialog: Deny /
//! View only / Allow control, closing itself with no answer after
//! [`CONSENT_TIMEOUT_SECS`] - the timeout rule of task rd12. The decision
//! semantics are identical to every other UI: no answer denies
//! ([`resolve_consent`]), and the hub re-checks the grant after the prompt
//! returns, so a revoke landing during it is caught.
//!
//! The dialog contract was verified against zenity 4.2.2 under Xvfb: the OK
//! button ("Allow control") exits 0; Cancel ("Deny"), Escape and closing the
//! dialog exit 1 with no output; the extra button ("View only") exits 1 with
//! its label on stdout; the `--timeout` window expires with exit 5. The host
//! strip gets the visible treatment too - a "Stop sharing" dialog wired to
//! the hub's stop callback. Both are zenity processes, so the tests drive a
//! fake zenity binary and never a real UI.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::attempts::local_time_text;
use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::lock::lock_state;
use crate::protocol::Warning;
use crate::ui::HostUi;

/// The grace past the consent window before a wedged zenity is killed: the
/// dialog's own `--timeout` closes it first, so the kill only catches a binary
/// that never honours it (the gtk_ui "+2 s" pattern: either way, no answer
/// denies).
const KILL_GRACE: Duration = Duration::from_secs(2);

/// The zenity host UI: a visible consent prompt and host strip. The binary
/// and the wait window are injectable, so tests drive a fake zenity and never
/// sleep on the 60 s window (AGENTS.md).
pub struct ZenityHostUi {
    binary: PathBuf,
    stop: Arc<dyn Fn() + Send + Sync>,
    revoke: Arc<dyn Fn(String) + Send + Sync>,
    block: Arc<dyn Fn(String) + Send + Sync>,
    block_device: Arc<dyn Fn(String) + Send + Sync>,
    timeout: Duration,
    pub strip: Mutex<Option<Child>>,
}

impl ZenityHostUi {
    /// The production UI: `zenity` from PATH, the [`CONSENT_TIMEOUT_SECS`]
    /// window. The strip's "Stop sharing" button calls `stop` (the hub's
    /// [`crate::hub::DaemonHub::stop_active`]); the red warning's buttons call
    /// `revoke` with the device ID, `block` with the address and
    /// `block_device` with the device ID (issue #40 step 4, qr4b step 1).
    pub fn new(
        stop: Arc<dyn Fn() + Send + Sync>,
        revoke: Arc<dyn Fn(String) + Send + Sync>,
        block: Arc<dyn Fn(String) + Send + Sync>,
        block_device: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self::with_binary(
            "zenity",
            stop,
            revoke,
            block,
            block_device,
            Duration::from_secs(CONSENT_TIMEOUT_SECS),
        )
    }

    /// A UI that runs `binary` and waits at most `timeout` (tests).
    pub fn with_binary(
        binary: impl Into<PathBuf>,
        stop: Arc<dyn Fn() + Send + Sync>,
        revoke: Arc<dyn Fn(String) + Send + Sync>,
        block: Arc<dyn Fn(String) + Send + Sync>,
        block_device: Arc<dyn Fn(String) + Send + Sync>,
        timeout: Duration,
    ) -> Self {
        Self {
            binary: binary.into(),
            stop,
            revoke,
            block,
            block_device,
            timeout,
            strip: Mutex::new(None),
        }
    }

    /// The consent dialog: the three answers as labelled zenity buttons and
    /// the bounded window, so the request and the 60 s rule travel with it.
    /// When the controller asked for clipboard, the text says in plain words
    /// what Allow control also shares (issue #20).
    fn consent_args(&self, request: &ConsentRequest) -> Vec<String> {
        let mut text = format!(
            "Allow {} ({}) to connect?\nScope requested: {}\n",
            request.name,
            request.fingerprint,
            request.requested.join(", "),
        );
        if request.requested.iter().any(|name| name == "clipboard") {
            text.push_str("\nAllow control also lets this computer copy and paste text here.\n");
        }
        text.push_str(&format!(
            "\nNo answer within {} s denies.",
            self.timeout.as_secs()
        ));
        vec![
            "--question".to_string(),
            "--title=rhYdesk - consent".to_string(),
            format!("--text={text}"),
            "--extra-button=View only".to_string(),
            "--ok-label=Allow control".to_string(),
            "--cancel-label=Deny".to_string(),
            "--default-cancel".to_string(),
            format!("--timeout={}", self.timeout.as_secs()),
        ]
    }

    /// The host strip: one "Stop sharing" button (`--switch` suppresses the
    /// OK/Cancel pair) and no timeout - the strip lives until it is clicked or
    /// the session ends ([`HostUi::hide_strip`]).
    fn strip_args(&self, name: &str, scope: &[String]) -> Vec<String> {
        vec![
            "--question".to_string(),
            "--title=rhYdesk".to_string(),
            format!(
                "--text=Being viewed by {name} ({})\n\nStop sharing ends the session now.",
                scope.join(", "),
            ),
            "--switch".to_string(),
            "--extra-button=Stop sharing".to_string(),
        ]
    }

    /// The red warning (issue #40 step 4): a zenity `--error` dialog - the red
    /// one - titled "Someone else is trying to connect", naming who tried, from
    /// where, from what place, when and why, with the folded count. A known
    /// device gets "Revoke this device" as the OK button; an unknown one gets
    /// "Block this address". Dismiss closes it and does nothing; no timeout, so
    /// it stays until dismissed. Zenity draws no colour of its own, so the red
    /// is the dialog's own error treatment and the text carries the words.
    fn warning_args(&self, warning: &Warning) -> Vec<String> {
        let mut text = format!(
            "{} tried from {}{}\nat {}\n{}\n",
            warning.who,
            warning.address,
            if warning.place.is_empty() {
                String::new()
            } else {
                format!(", {}", warning.place)
            },
            local_time_text(warning.time),
            warning.reason,
        );
        if warning.more > 0 {
            text.push_str(&format!("\nand {} more attempts\n", warning.more));
        }
        // qr4b step 1: a mesh visitor is blocked by device, a known device is
        // revoked, an unknown visitor's address is blocked; a mesh visitor
        // with no proven device has no block button, so its OK button only
        // dismisses.
        let action = crate::ui::warning_action(warning);
        vec![
            "--error".to_string(),
            "--title=Someone else is trying to connect".to_string(),
            format!("--text={text}"),
            format!("--ok-label={}", action.label()),
            "--extra-button=Dismiss".to_string(),
            "--cancel-label=Dismiss".to_string(),
        ]
    }

    /// Spawn a zenity dialog: stdout piped for the answer, everything else
    /// silent.
    fn spawn(&self, args: &[String]) -> std::io::Result<Child> {
        Command::new(&self.binary)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    }

    /// Map one zenity answer to the consent answer (the contract in the module
    /// docs). Anything that is not one of the three buttons is not an
    /// approval; the 60 s rule itself lives in [`resolve_consent`].
    fn answer_for(status: Option<&ExitStatus>, stdout: &str) -> Option<ConsentAnswer> {
        match status.and_then(|status| status.code()) {
            Some(0) => Some(ConsentAnswer::AllowControl),
            Some(5) => None,
            Some(1) if stdout.trim() == "View only" => Some(ConsentAnswer::ViewOnly),
            _ => Some(ConsentAnswer::Denied {
                reason: "denied by host".to_string(),
            }),
        }
    }
}

impl HostUi for ZenityHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let mut child = match self.spawn(&self.consent_args(request)) {
            Ok(child) => child,
            Err(error) => {
                // The chain only picks zenity when it is on PATH; a spawn that
                // still fails (removed in the meantime, a broken binary)
                // denies with the reason rather than hanging the hub.
                eprintln!("zenity could not be started ({error}); denying the session");
                return ConsentDecision::denied("zenity could not be started");
            }
        };

        // The dialog is read on its own thread so the wait stays bounded: the
        // dialog's own --timeout closes it within the window, and a wedged
        // binary is killed a little past it. Either way, no answer denies.
        let stdout = child.stdout.take();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            let _ = tx.send(buffer);
        });
        let answer = match rx.recv_timeout(self.timeout + KILL_GRACE) {
            Ok(buffer) => {
                let status = child.wait().ok();
                Self::answer_for(status.as_ref(), &String::from_utf8_lossy(&buffer))
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        };
        resolve_consent(answer)
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        // Close a strip still showing, the way the GTK4 UI destroys the old
        // window.
        close_strip(&self.strip);
        let mut child = match self.spawn(&self.strip_args(name, scope)) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("zenity could not be started ({error}); the host strip stays hidden");
                return;
            }
        };
        let stdout = child.stdout.take();
        let stop = Arc::clone(&self.stop);
        std::thread::spawn(move || {
            // The strip lives until "Stop sharing" is clicked (the extra
            // button: its label on stdout) or until hide_strip closes it;
            // closing the dialog any other way keeps sharing.
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            if String::from_utf8_lossy(&buffer).trim() == "Stop sharing" {
                stop();
            }
        });
        *lock_state(&self.strip, "host strip") = Some(child);
    }

    fn hide_strip(&self) {
        close_strip(&self.strip);
    }

    /// Show the red warning (issue #40 step 4): a dialog of its own, on top of
    /// the strip and never taking the session's keyboard. Its buttons revoke the
    /// device or block the address; Dismiss and closing do nothing. It stays
    /// until dismissed, so there is no timeout, and the worker thread owns the
    /// dialog: a wedged one never blocks the hub.
    fn show_warning(&self, warning: &Warning) {
        let mut child = match self.spawn(&self.warning_args(warning)) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("zenity could not be started ({error}); the warning stays hidden");
                return;
            }
        };
        let stdout = child.stdout.take();
        let revoke = Arc::clone(&self.revoke);
        let block = Arc::clone(&self.block);
        let block_device = Arc::clone(&self.block_device);
        let action = crate::ui::warning_action(warning);
        std::thread::spawn(move || {
            // The OK button (exit 0) takes the action the warning offers; the
            // extra button and closing the dialog dismiss it. Reading stdout to
            // the end is what makes the wait bounded by the dialog itself.
            let mut buffer = Vec::new();
            if let Some(mut stdout) = stdout {
                let _ = stdout.read_to_end(&mut buffer);
            }
            if !child.wait().map(|status| status.success()).unwrap_or(false) {
                return;
            }
            action.clone().apply(&revoke, &block, &block_device);
        });
    }
}

/// Close the strip dialog when one is showing: kill it and reap it, so
/// neither the window nor the process leaks.
fn close_strip(strip: &Mutex<Option<Child>>) {
    if let Some(mut child) = lock_state(strip, "host strip").take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

// The zenity tests drive a fake zenity, which is a `/bin/sh` script, and
// zenity itself is a GNOME tool the fallback chain only picks on a desktop
// Unix session - on Windows the chain selects the native dialog or stdio and
// never constructs this UI. The tests are Unix-only for that reason (the task
// rd46 rule: cfg-gating a Unix-only test is fine when the behaviour is
// Unix-only); the production ZenityHostUi still compiles on every target.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::lock::poison;
    use crate::testutil;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn noop_stop() -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(|| {})
    }

    fn consent_request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
    }

    /// A fake zenity running `script`, with the exit-code contract verified
    /// against zenity 4.2.2 under Xvfb: 0 for the OK button, 1 with "View
    /// only" on stdout for the extra button, 1 for Deny/Escape, 5 for the
    /// dialog's own timeout. No real UI, no display needed.
    ///
    /// The write, sync, chmod and rename happen inside a short-lived
    /// `/bin/sh` subprocess (task rd40b): a parallel test's fork inherits
    /// every open fd (CLOEXEC only applies at execve), and execve of a file
    /// a process still holds open for writing fails with ETXTBSY. The test
    /// process never holds a write fd on the fake binary, so no inherited
    /// writer can block the dialog's spawn of it.
    fn fake_zenity(dir: &std::path::Path, script: &str) -> PathBuf {
        use std::io::Write;
        let bin = dir.join("zenity");
        let staging = dir.join("zenity.staging");
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&bin)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("#!/bin/sh\n{script}\n").as_bytes())
            .unwrap();
        drop(stdin);
        assert!(
            child.wait().unwrap().success(),
            "writing the fake zenity failed"
        );
        bin
    }

    fn ui_with(fake: &std::path::Path, timeout: Duration) -> ZenityHostUi {
        ZenityHostUi::with_binary(
            fake,
            noop_stop(),
            noop_action(),
            noop_action(),
            noop_action(),
            timeout,
        )
    }

    /// An action that records what the warning's button asked for, so a test
    /// reads the click instead of watching the screen.
    fn recorder() -> Arc<Mutex<Vec<String>>> {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn noop_action() -> Arc<dyn Fn(String) + Send + Sync> {
        Arc::new(|_: String| {})
    }

    /// The fake zenity runs in a thread of its own: spin until it has written
    /// the argument file and its contents, bounded and never a sleep
    /// (AGENTS.md). The shell creates the file before `printf` fills it, so an
    /// empty read is not yet the answer.
    fn wait_for_args(path: &std::path::Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let args = std::fs::read_to_string(path).unwrap_or_default();
            if !args.is_empty() {
                return args;
            }
            assert!(
                Instant::now() < deadline,
                "the fake zenity never wrote {}",
                path.display()
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_consent_dialog_carries_the_request_and_the_bounded_window() {
        // The chain's promise: the prompt is a zenity --question dialog with
        // the Deny / View only / Allow control buttons and the 60 s rule (the
        // test injects a 5 s window; production uses CONSENT_TIMEOUT_SECS).
        let dir = testutil::temp_dir("zenity-args");
        let args_file = dir.join("args.txt");
        let fake = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        );
        let ui = ui_with(&fake, Duration::from_secs(5));
        let decision = ui.ask_consent(&consent_request());
        assert!(!decision.is_denied());

        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("--question"));
        assert!(args.contains("--extra-button=View only"));
        assert!(args.contains("--ok-label=Allow control"));
        assert!(args.contains("--cancel-label=Deny"));
        assert!(args.contains("--default-cancel"));
        assert!(args.contains("--timeout=5"));
        assert!(args.contains("Road laptop"));
        assert!(args.contains("aaaa"));
        assert!(args.contains("view, control"));
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_consent_prompt_explains_the_clipboard_in_plain_words() {
        // Issue #20: when the controller asked for clipboard, the prompt says
        // in plain words what Allow control also shares; a request without it
        // gets no clipboard line.
        let dir = testutil::temp_dir("zenity-clipboard-text");
        let args_file = dir.join("args.txt");
        let fake = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        );
        let ui = ui_with(&fake, Duration::from_secs(5));
        let request = ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec![
                "view".to_string(),
                "control".to_string(),
                "clipboard".to_string(),
            ],
        };
        let decision = ui.ask_consent(&request);
        assert!(!decision.is_denied());
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("copy and paste text"));
        assert!(args.contains("clipboard"));

        // Without clipboard in the request, the plain-words line is absent.
        let plain = ConsentRequest {
            name: "Studio".to_string(),
            fingerprint: "bbbb".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        };
        let args_file2 = dir.join("args2.txt");
        let fake2 = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file2.display()),
        );
        let ui2 = ui_with(&fake2, Duration::from_secs(5));
        let _ = ui2.ask_consent(&plain);
        let args2 = std::fs::read_to_string(&args_file2).unwrap();
        assert!(!args2.contains("copy and paste text"));
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_zenity_allow_button_grants_view_control_and_clipboard() {
        let dir = testutil::temp_dir("zenity-allow");
        let fake = fake_zenity(&dir, "exit 0");
        let ui = ui_with(&fake, Duration::from_secs(5));
        let decision = ui.ask_consent(&consent_request());
        assert!(!decision.is_denied());
        assert_eq!(
            decision.granted,
            vec![
                "view".to_string(),
                "control".to_string(),
                "clipboard".to_string()
            ]
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_zenity_view_only_button_grants_view_never_control() {
        let dir = testutil::temp_dir("zenity-view");
        let fake = fake_zenity(&dir, "echo 'View only'\nexit 1");
        let ui = ui_with(&fake, Duration::from_secs(5));
        let decision = ui.ask_consent(&consent_request());
        assert!(!decision.is_denied());
        assert_eq!(decision.granted, vec!["view".to_string()]);
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_zenity_deny_button_and_closing_the_dialog_deny() {
        let dir = testutil::temp_dir("zenity-deny");
        let fake = fake_zenity(&dir, "exit 1");
        let ui = ui_with(&fake, Duration::from_secs(5));
        let decision = ui.ask_consent(&consent_request());
        assert!(decision.is_denied());
        assert_eq!(decision.reason.as_deref(), Some("denied by host"));
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_zenity_timeout_denies_with_the_timeout_reason() {
        // The dialog's own --timeout expiry (exit 5) must carry the same
        // "no answer within 60 s" denial as every other UI: identical decision
        // semantics across the chain (task rd12, issue #13).
        let dir = testutil::temp_dir("zenity-timeout");
        let fake = fake_zenity(&dir, "exit 5");
        let ui = ui_with(&fake, Duration::from_secs(5));
        let decision = ui.ask_consent(&consent_request());
        assert!(decision.is_denied());
        assert_eq!(
            decision.reason.as_deref(),
            Some("no answer within 60 s"),
            "the reason names the {CONSENT_TIMEOUT_SECS} s window"
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_wedged_zenity_is_killed_and_denies_like_a_timeout() {
        // A binary that ignores its --timeout must not hang the hub: the wait
        // is bounded, the dialog is killed, and the timeout rule denies.
        let dir = testutil::temp_dir("zenity-wedged");
        let fake = fake_zenity(&dir, "sleep 30");
        let ui = ui_with(&fake, Duration::from_secs(0));
        let decision = ui.ask_consent(&consent_request());
        assert!(decision.is_denied());
        assert_eq!(decision.reason.as_deref(), Some("no answer within 60 s"));
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_strip_offers_stop_sharing_and_the_click_reaches_the_callback() {
        let dir = testutil::temp_dir("zenity-strip");
        let fake = fake_zenity(&dir, "echo 'Stop sharing'\nexit 1");
        let stopped = Arc::new(AtomicUsize::new(0));
        let ui = ZenityHostUi::with_binary(
            &fake,
            {
                let stopped = Arc::clone(&stopped);
                Arc::new(move || {
                    stopped.fetch_add(1, Ordering::Relaxed);
                })
            },
            noop_action(),
            noop_action(),
            noop_action(),
            Duration::from_secs(5),
        );
        ui.show_strip("Road laptop", &["view".to_string(), "control".to_string()]);
        // The fake exits at once; the strip thread reports the click. A
        // bounded spin on the real condition, never a sleep.
        let deadline = Instant::now() + Duration::from_secs(5);
        while stopped.load(Ordering::Relaxed) == 0 {
            assert!(
                Instant::now() < deadline,
                "Stop sharing never reached the callback"
            );
            std::thread::yield_now();
        }
        ui.hide_strip();
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: the red warning is a dialog of its own, titled
    /// "Someone else is trying to connect", naming who, where from, when and
    /// why, with the folded count. A known device's OK button revokes it; an
    /// unknown one blocks the address; Dismiss and closing do nothing.
    #[test]
    fn the_red_warning_names_who_where_when_and_why_and_its_button_acts() {
        let dir = testutil::temp_dir("zenity-warning");
        let args_file = dir.join("args.txt");
        let fake = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        );
        let revoked = recorder();
        let ui = ZenityHostUi::with_binary(
            &fake,
            noop_stop(),
            {
                let revoked = Arc::clone(&revoked);
                Arc::new(move |device: String| revoked.lock().unwrap().push(device))
            },
            noop_action(),
            noop_action(),
            Duration::from_secs(5),
        );

        let warning = Warning {
            time: 1_800_000_000,
            who: "Road laptop".to_string(),
            address: "203.0.113.9:51234".to_string(),
            place: "approximately Dublin, Ireland".to_string(),
            reason: "somebody is already connected".to_string(),
            known: true,
            mesh: false,
            device: Some("ab12".to_string()),
            more: 14,
        };
        ui.show_warning(&warning);

        let args = wait_for_args(&args_file);
        assert!(args.contains("--error"), "the red dialog: {args:?}");
        assert!(
            args.contains("--title=Someone else is trying to connect"),
            "the title the issue asks for"
        );
        assert!(args.contains("Road laptop"), "who tried");
        assert!(args.contains("203.0.113.9:51234"), "the address");
        assert!(args.contains("approximately Dublin, Ireland"), "the place");
        assert!(args.contains("somebody is already connected"), "the reason");
        assert!(args.contains("and 14 more attempts"), "the folded count");
        assert!(
            args.contains("--ok-label=Revoke this device"),
            "a known device is revoked"
        );
        assert!(args.contains("--extra-button=Dismiss"), "Dismiss is there");
        assert!(!args.contains("--timeout"), "it stays until dismissed");

        // The OK button (exit 0) reaches the revoke callback with the device.
        let deadline = Instant::now() + Duration::from_secs(5);
        while revoked.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the revoke never reached the callback"
            );
            std::thread::yield_now();
        }
        assert_eq!(revoked.lock().unwrap().as_slice(), ["ab12"]);
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: an unknown visitor's warning offers "Block this
    /// address", and its click blocks the address the warning names.
    #[test]
    fn an_unknown_visitors_warning_blocks_its_address() {
        let dir = testutil::temp_dir("zenity-warning-block");
        let args_file = dir.join("args.txt");
        let fake = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        );
        let blocked = recorder();
        let ui = ZenityHostUi::with_binary(
            &fake,
            noop_stop(),
            noop_action(),
            {
                let blocked = Arc::clone(&blocked);
                Arc::new(move |address: String| blocked.lock().unwrap().push(address))
            },
            noop_action(),
            Duration::from_secs(5),
        );

        let warning = Warning {
            time: 1_800_000_000,
            who: "says it is mystery (not verified)".to_string(),
            address: "198.51.100.4:4000".to_string(),
            place: String::new(),
            reason: "wrong credentials".to_string(),
            known: false,
            mesh: false,
            device: None,
            more: 0,
        };
        ui.show_warning(&warning);

        let args = wait_for_args(&args_file);
        assert!(args.contains("--ok-label=Block this address"));
        assert!(args.contains("says it is mystery (not verified)"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while blocked.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the block never reached the callback"
            );
            std::thread::yield_now();
        }
        assert_eq!(blocked.lock().unwrap().as_slice(), ["198.51.100.4:4000"]);
        testutil::cleanup(&dir);
    }

    /// qr4b step 1: a mesh visitor's warning offers "Block this device" - its
    /// address is the loopback sentinel every device shares - and the click
    /// blocks the device, not the address.
    #[test]
    fn a_mesh_visitors_warning_blocks_the_device_not_the_sentinel_address() {
        let dir = testutil::temp_dir("zenity-warning-mesh");
        let args_file = dir.join("args.txt");
        let fake = fake_zenity(
            &dir,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        );
        let blocked_devices = recorder();
        let ui = ZenityHostUi::with_binary(
            &fake,
            noop_stop(),
            noop_action(),
            noop_action(),
            {
                let blocked = Arc::clone(&blocked_devices);
                Arc::new(move |device: String| blocked.lock().unwrap().push(device))
            },
            Duration::from_secs(5),
        );

        let warning = Warning {
            time: 1_800_000_000,
            who: "says it is Dad's phone (not verified)".to_string(),
            address: "127.0.0.1:0".to_string(),
            place: "over your mesh, pixel".to_string(),
            reason: "somebody is already connected".to_string(),
            known: false,
            mesh: true,
            device: Some("AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA".to_string()),
            more: 0,
        };
        ui.show_warning(&warning);

        let args = wait_for_args(&args_file);
        assert!(
            args.contains("--ok-label=Block this device"),
            "the mesh visitor is blocked by device: {args:?}"
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while blocked_devices.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the device block never reached the callback"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            blocked_devices.lock().unwrap().as_slice(),
            ["AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA"]
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn hiding_the_strip_without_one_is_quiet() {
        let ui = ui_with(
            std::path::Path::new("zenity-missing"),
            Duration::from_secs(5),
        );
        ui.hide_strip();
    }

    /// Issue #9: a panicking holder poisons the strip lock; hiding recovers
    /// it and kills the strip child it was holding.
    #[test]
    fn the_host_ui_recovers_a_poisoned_strip_lock_and_kills_the_child() {
        let ui = ZenityHostUi::with_binary(
            "/bin/sh",
            noop_stop(),
            noop_action(),
            noop_action(),
            noop_action(),
            Duration::from_secs(5),
        );
        let child = Command::new("/bin/sh")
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
}
