//! The Windows host UI: the native consent dialog and the host strip
//! (task rd46).
//!
//! Windows has no zenity and no X11, so a desktop session there needs its own
//! visible prompt: this module shows a `MessageBoxW` dialog naming the device
//! and its fingerprint, and spells out what each button means - Yes allows
//! viewing and control, No denies, Cancel allows viewing only. A dialog that
//! gets no answer within [`CONSENT_TIMEOUT_SECS`] denies, the timeout rule of
//! task rd12: the dialog runs on a worker thread, so a wedged or orphaned
//! dialog never blocks the hub.
//!
//! The decision semantics are identical to every other UI: no answer denies
//! ([`resolve_consent`]), and the hub re-checks the grant after the prompt
//! returns, so a revoke landing during it is caught.
//!
//! The connected announcement and its persistent indicator are the tray's
//! (task rd46b, [`crate::win_tray`]): a `Shell_NotifyIcon` icon with a "Stop
//! sharing" menu while a session is live, and a balloon for each
//! announcement. The strip still goes to the log as well, so a session is
//! never silent. The dialog is a plain `MessageBoxW` because the daemon has
//! no comctl32 v6 manifest of its own to opt into `TaskDialogIndirect`; the
//! mapping it forces is written into the dialog text, which is the only place
//! the human learns it.

use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

#[cfg(any(windows, test))]
use crate::attempts::local_time_text;
use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::protocol::Warning;
use crate::ui::HostUi;

/// The MessageBox flags the production dialog uses; they exist only where the
/// call exists.
#[cfg(windows)]
const MB_YESNOCANCEL: u32 = 0x0000_0003;
#[cfg(windows)]
const MB_ICONQUESTION: u32 = 0x0000_0020;
#[cfg(windows)]
const MB_TOPMOST: u32 = 0x0004_0000;
/// The red error icon of the warning dialog (issue #40 step 4): Windows paints
/// it red, the closest the native dialog gets to the design's #C62828.
#[cfg(windows)]
const MB_ICONERROR: u32 = 0x0000_0010;
/// The button constants the mapping uses: the IDYES / IDNO / IDCANCEL results
/// of MB_YESNOCANCEL. They exist where the mapping does and in the unit tests,
/// which run on every platform.
#[cfg(any(windows, test))]
const IDYES: i32 = 6;
#[cfg(any(windows, test))]
const IDNO: i32 = 7;
#[cfg(any(windows, test))]
const IDCANCEL: i32 = 2;

/// The injectable dialog: shows the consent prompt and returns the answer, or
/// none when no answer arrived.
type ShowDialog = Arc<dyn Fn(&ConsentRequest) -> Option<ConsentAnswer> + Send + Sync>;

/// The injectable warning dialog: shows the red warning and returns whether its
/// button asked for the action (issue #40 step 4).
type ShowWarning = Arc<dyn Fn(&Warning) -> Option<bool> + Send + Sync>;

/// The Windows host UI: the native consent prompt and the host strip. The
/// dialog is injectable and the wait window configurable, so tests drive a
/// fake dialog and never sleep on the real window (AGENTS.md).
pub struct WindowsHostUi {
    timeout: Duration,
    show_dialog: ShowDialog,
    show_warning: ShowWarning,
    revoke: Arc<dyn Fn(String) + Send + Sync>,
    block: Arc<dyn Fn(String) + Send + Sync>,
    block_device: Arc<dyn Fn(String) + Send + Sync>,
}

impl WindowsHostUi {
    /// The production UI: the `MessageBoxW` dialog, waiting
    /// [`CONSENT_TIMEOUT_SECS`]. The warning's buttons call `revoke` with the
    /// device ID, `block` with the address and `block_device` with the device
    /// ID (qr4b step 1).
    pub fn new(
        revoke: Arc<dyn Fn(String) + Send + Sync>,
        block: Arc<dyn Fn(String) + Send + Sync>,
        block_device: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            timeout: Duration::from_secs(CONSENT_TIMEOUT_SECS),
            show_dialog: Arc::new(show_native_dialog),
            show_warning: Arc::new(show_native_warning),
            revoke,
            block,
            block_device,
        }
    }

    /// A UI that asks through `show_dialog` and waits at most `timeout`
    /// (tests).
    pub fn with_dialog(show_dialog: ShowDialog, timeout: Duration) -> Self {
        Self {
            timeout,
            show_dialog,
            show_warning: Arc::new(|_: &Warning| None),
            revoke: Arc::new(|_: String| {}),
            block: Arc::new(|_: String| {}),
            block_device: Arc::new(|_: String| {}),
        }
    }
}

impl Default for WindowsHostUi {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(CONSENT_TIMEOUT_SECS),
            show_dialog: Arc::new(show_native_dialog),
            show_warning: Arc::new(show_native_warning),
            revoke: Arc::new(|_: String| {}),
            block: Arc::new(|_: String| {}),
            block_device: Arc::new(|_: String| {}),
        }
    }
}

impl HostUi for WindowsHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        // The dialog runs on a worker thread so the wait is bounded: no answer
        // within the window denies (task rd12), and the dialog never blocks the
        // hub. The request is cloned into the thread so an orphaned dialog left
        // behind by a timeout never outlives the borrow.
        let request = request.clone();
        let (tx, rx) = mpsc::channel();
        let show_dialog = Arc::clone(&self.show_dialog);
        std::thread::spawn(move || {
            let _ = tx.send(show_dialog(&request));
        });
        let answer = rx.recv_timeout(self.timeout).unwrap_or_default();
        resolve_consent(answer)
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        // The tray (task rd46b) carries the "Stop sharing" menu while a
        // session is live; the strip goes to the log as well, so the session
        // is never silent.
        eprintln!(
            "being viewed by {name} ({}) - stop sharing from the tray, by revoking the device or by stopping the daemon",
            scope.join(", ")
        );
    }

    fn hide_strip(&self) {
        eprintln!("sharing stopped");
    }

    /// Show the red warning (issue #40 step 4): a topmost native dialog of its
    /// own, on top of the tray's strip and never taking the session's keyboard.
    /// Its button revokes a known device or blocks an unknown address; No and
    /// Cancel dismiss it. It stays until dismissed, so there is no timeout, and
    /// the dialog runs on a worker thread so a wedged one never blocks the hub.
    fn show_warning(&self, warning: &Warning) {
        let warning = warning.clone();
        let show_warning = Arc::clone(&self.show_warning);
        let revoke = Arc::clone(&self.revoke);
        let block = Arc::clone(&self.block);
        let block_device = Arc::clone(&self.block_device);
        let action = crate::ui::warning_action(&warning);
        std::thread::spawn(move || {
            // qr4b step 1: the button's action - revoke, block the address,
            // or block the device - is what the warning offers.
            if let Some(true) = show_warning(&warning) {
                action.clone().apply(&revoke, &block, &block_device);
            }
        });
    }
}

/// The dialog text: it names the device and its fingerprint and spells out
/// what each button means, because the mapping is the only place the human
/// learns that Cancel means view-only. It exists where a dialog is shown and
/// in the unit tests, which run on every platform.
#[cfg(any(windows, test))]
fn dialog_text(request: &ConsentRequest) -> String {
    let mut text = format!(
        "Allow {} ({}) to connect?\n\nRequested: {}\n",
        request.name,
        request.fingerprint,
        request.requested.join(", ")
    );
    if request.requested.iter().any(|name| name == "clipboard") {
        text.push_str("\nYes also lets this computer copy and paste text here.\n");
    }
    text.push_str("\nYes - allow viewing and control.\nNo - deny.\nCancel - allow viewing only.");
    text
}

/// Map the MessageBox result to a consent answer: Yes is control, No denies,
/// Cancel is view-only - the mapping the dialog text spells out. Anything else
/// is no answer, which denies.
#[cfg(any(windows, test))]
fn answer_for(result: i32) -> Option<ConsentAnswer> {
    match result {
        IDYES => Some(ConsentAnswer::AllowControl),
        IDNO => Some(ConsentAnswer::Denied {
            reason: "refused on the host".to_string(),
        }),
        IDCANCEL => Some(ConsentAnswer::ViewOnly),
        _ => None,
    }
}

/// UTF-16LE with the NUL terminator MessageBoxW wants.
#[cfg(windows)]
fn widestring(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The production dialog: `MessageBoxW` in the daemon's own window station,
/// mapped through [`answer_for`]. Off Windows there is no dialog, so the
/// answer is none and the window denies.
#[cfg(windows)]
fn show_native_dialog(request: &ConsentRequest) -> Option<ConsentAnswer> {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            flags: u32,
        ) -> i32;
    }

    let text = widestring(&dialog_text(request));
    let caption = widestring("rhYdesk consent");
    let result = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNOCANCEL | MB_ICONQUESTION | MB_TOPMOST,
        )
    };
    answer_for(result)
}

#[cfg(not(windows))]
fn show_native_dialog(_request: &ConsentRequest) -> Option<ConsentAnswer> {
    None
}

/// The warning's text (issue #40 step 4): who tried, from where, from what
/// place, when and why, with the folded count, and the button mapping the
/// native dialog has to spell out. It exists where a dialog is shown and in the
/// unit tests, which run on every platform.
#[cfg(any(windows, test))]
fn warning_text(warning: &Warning) -> String {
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
    // revoked, an unknown visitor's address is blocked; a mesh visitor with no
    // proven device has no block button, so Yes only dismisses.
    let action = crate::ui::warning_action(warning);
    text.push_str(&format!(
        "\nYes - {}.\nNo - dismiss.\nCancel - dismiss.",
        action.label()
    ));
    text
}

/// Map the warning dialog's result: Yes takes the action the warning offers,
/// No and Cancel dismiss it, anything else is no answer.
#[cfg(any(windows, test))]
fn warning_answer_for(result: i32) -> Option<bool> {
    match result {
        IDYES => Some(true),
        IDNO | IDCANCEL => Some(false),
        _ => None,
    }
}

/// The production warning dialog: a topmost `MessageBoxW` with the red error
/// icon, mapped through [`warning_answer_for`]. Off Windows there is no dialog.
#[cfg(windows)]
fn show_native_warning(warning: &Warning) -> Option<bool> {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            flags: u32,
        ) -> i32;
    }

    let text = widestring(&warning_text(warning));
    let caption = widestring("Someone else is trying to connect");
    let result = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNOCANCEL | MB_ICONERROR | MB_TOPMOST,
        )
    };
    warning_answer_for(result)
}

#[cfg(not(windows))]
fn show_native_warning(_warning: &Warning) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_directory::{ScopeFlag, ScopeFlags};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn request() -> ConsentRequest {
        ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec!["view".to_string(), "control".to_string()],
        }
    }

    #[test]
    fn the_dialog_text_names_the_device_and_the_button_mapping() {
        // The mapping is the only place the human learns that Cancel means
        // view-only, so the text has to carry it - and the device name and
        // fingerprint, so the human knows what they are approving.
        let text = dialog_text(&request());
        assert!(text.contains("Road laptop"));
        assert!(text.contains("aaaa"));
        assert!(text.contains("view, control"));
        assert!(text.contains("Yes - allow viewing and control."));
        assert!(text.contains("No - deny."));
        assert!(text.contains("Cancel - allow viewing only."));
        // A request without clipboard gets no clipboard line.
        assert!(!text.contains("copy and paste text"));
    }

    #[test]
    fn the_dialog_text_explains_the_clipboard_in_plain_words() {
        // Issue #20: when clipboard is requested, the text says in plain words
        // what Yes also shares.
        let with_clipboard = ConsentRequest {
            name: "Road laptop".to_string(),
            fingerprint: "aaaa".to_string(),
            requested: vec![
                "view".to_string(),
                "control".to_string(),
                "clipboard".to_string(),
            ],
        };
        let text = dialog_text(&with_clipboard);
        assert!(text.contains("copy and paste text"));
        assert!(text.contains("clipboard"));
    }

    #[test]
    fn the_warning_text_names_who_where_when_and_why_and_maps_the_buttons() {
        // Issue #40 step 4: the native dialog has no colours of its own, so
        // the text carries the words and the button mapping.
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
        let text = warning_text(&warning);
        assert!(text.contains("Road laptop"));
        assert!(text.contains("203.0.113.9:51234"));
        assert!(text.contains("approximately Dublin, Ireland"));
        assert!(text.contains("somebody is already connected"));
        assert!(text.contains("and 14 more attempts"));
        assert!(text.contains("Yes - Revoke this device."));
        assert!(text.contains("No - dismiss."));

        let stranger = Warning {
            known: false,
            device: None,
            more: 0,
            ..warning.clone()
        };
        let text = warning_text(&stranger);
        assert!(text.contains("Yes - Block this address."));
        assert!(!text.contains("and 0 more attempts"));

        // Yes takes the action, No and Cancel dismiss it.
        assert_eq!(warning_answer_for(IDYES), Some(true));
        assert_eq!(warning_answer_for(IDNO), Some(false));
        assert_eq!(warning_answer_for(IDCANCEL), Some(false));
        assert_eq!(warning_answer_for(99), None);
    }

    #[test]
    fn the_three_results_map_to_the_three_answers() {
        // Yes is control, No denies, Cancel is view-only: the mapping the
        // dialog text spells out, checked without a real window.
        assert_eq!(answer_for(IDYES), Some(ConsentAnswer::AllowControl));
        assert_eq!(
            answer_for(IDNO),
            Some(ConsentAnswer::Denied {
                reason: "refused on the host".to_string()
            })
        );
        assert_eq!(answer_for(IDCANCEL), Some(ConsentAnswer::ViewOnly));
        // Anything else is no answer, which denies.
        assert_eq!(answer_for(0), None);
    }

    #[test]
    fn an_answer_from_the_injected_dialog_decides_the_session() {
        // The production wait machinery with a fake dialog: an answer arriving
        // inside the window decides the session, view-only dropping control.
        let ui = WindowsHostUi::with_dialog(
            Arc::new(|_| Some(ConsentAnswer::ViewOnly)),
            Duration::from_secs(5),
        );
        let decision = ui.ask_consent(&request());
        assert!(decision.granted.contains(&"view".to_string()));
        assert!(!decision.granted.contains(&"control".to_string()));
        assert_eq!(decision.scope, ScopeFlags::from_flags([ScopeFlag::View]));
    }

    #[test]
    fn no_answer_within_the_window_denies() {
        // The dialog parks, so only the window can end the wait: the result
        // must be a denial, which is the timeout rule of task rd12 - and the
        // wait must be bounded, not the real 60 s.
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let ui = WindowsHostUi::with_dialog(
            {
                let calls = Arc::clone(&calls);
                Arc::new(move |_: &ConsentRequest| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    std::thread::park();
                    unreachable!()
                })
            },
            Duration::from_millis(20),
        );
        let decision = ui.ask_consent(&request());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(decision.granted.is_empty());
        assert_eq!(decision.scope, ScopeFlags::EMPTY);
        assert!(decision.reason.is_some());
    }

    #[test]
    fn the_production_ui_denies_off_windows_without_a_dialog() {
        // The module is platform-neutral so the gate runs it everywhere; off
        // Windows there is no MessageBoxW, so the production UI denies with
        // the no-answer reason rather than hanging.
        let ui =
            WindowsHostUi::with_dialog(Arc::new(show_native_dialog), Duration::from_millis(20));
        let decision = ui.ask_consent(&request());
        assert_eq!(decision.scope, ScopeFlags::EMPTY);
        assert!(decision.reason.is_some());
    }
}
