//! The GTK4 consent prompt and host strip (task rd12 stopgap; the Flutter UI
//! replaces it in rd15).
//!
//! GTK is not thread-safe, so every widget is built inside a closure the hub
//! schedules on the main thread ([`glib::idle_add`]); the connection threads
//! only touch channels and the stop action. The prompt offers Deny / View only
//! / Allow control and closes itself with no answer after
//! [`CONSENT_TIMEOUT_SECS`] - the timeout rule of task rd12. The strip shows
//! "Being viewed by <name>" with a "Stop sharing" button that stops the
//! session (the local disconnect shortcut).
//!
//! Building this feature needs `libgtk-4-dev`; it is off by default, so the
//! crate builds and the gate passes without GTK installed.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;

use crate::consent::{
    resolve_consent, ConsentAnswer, ConsentDecision, ConsentRequest, CONSENT_TIMEOUT_SECS,
};
use crate::ui::HostUi;

thread_local! {
    /// The strip window of the active session, on the main thread only.
    static STRIP: RefCell<Option<gtk4::Window>> = const { RefCell::new(None) };
}

/// The GTK4 host UI: consent prompt and host strip.
pub struct GtkHostUi {
    stop: Arc<dyn Fn() + Send + Sync>,
}

impl GtkHostUi {
    /// A UI whose strip's "Stop sharing" button calls `stop` (the hub's
    /// [`crate::hub::DaemonHub::stop_active`]).
    pub fn new(stop: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { stop }
    }
}

impl HostUi for GtkHostUi {
    fn ask_consent(&self, request: &ConsentRequest) -> ConsentDecision {
        let (tx, rx) = mpsc::channel();
        let request = request.clone();
        glib::idle_add(move || {
            let window = gtk4::Window::builder()
                .title("rhYdesk - consent")
                .default_width(440)
                .default_height(180)
                .build();
            window.set_resizable(false);

            let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
            let label = gtk4::Label::new(Some(&format!(
                "Allow {} ({}) to connect?\nScope requested: {}\n\nNo answer within {} s denies.",
                request.name,
                request.fingerprint,
                request.requested.join(", "),
                CONSENT_TIMEOUT_SECS,
            )));
            content.append(&label);

            let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            let answered = Arc::new(AtomicBool::new(false));
            add_choice(
                &buttons,
                &window,
                "Deny",
                &answered,
                tx.clone(),
                ConsentAnswer::Denied {
                    reason: "denied by host".to_string(),
                },
            );
            add_choice(
                &buttons,
                &window,
                "View only",
                &answered,
                tx.clone(),
                ConsentAnswer::ViewOnly,
            );
            add_choice(
                &buttons,
                &window,
                "Allow control",
                &answered,
                tx.clone(),
                ConsentAnswer::AllowControl,
            );
            content.append(&buttons);
            window.set_child(Some(&content));

            // The window itself closes the prompt with no answer, so the
            // denial does not depend on the caller's wait expiring first.
            let timeout_tx = tx.clone();
            let timeout_window = window.clone();
            let timeout_answered = Arc::clone(&answered);
            glib::timeout_add_seconds_local(CONSENT_TIMEOUT_SECS as u32, move || {
                if !timeout_answered.swap(true, Ordering::Relaxed) {
                    let _ = timeout_tx.send(None);
                    timeout_window.destroy();
                }
                glib::ControlFlow::Break
            });

            window.present();
            glib::ControlFlow::Break
        });

        // Wait a little past the window so the window's own timer answers
        // first; either way, no answer denies.
        let answer = rx
            .recv_timeout(Duration::from_secs(CONSENT_TIMEOUT_SECS + 2))
            .ok()
            .flatten();
        resolve_consent(answer)
    }

    fn show_strip(&self, name: &str, scope: &[String]) {
        let name = name.to_string();
        let scope = scope.to_vec();
        let stop = Arc::clone(&self.stop);
        glib::idle_add(move || {
            STRIP.with(|strip| {
                let mut strip = strip.borrow_mut();
                if let Some(old) = strip.take() {
                    old.destroy();
                }
                let window = gtk4::Window::builder()
                    .title("rhYdesk")
                    .default_width(380)
                    .default_height(64)
                    .build();
                window.set_resizable(false);

                let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                let label = gtk4::Label::new(Some(&format!(
                    "Being viewed by {name} ({})",
                    scope.join(", "),
                )));
                row.append(&label);
                let stop_button = gtk4::Button::with_label("Stop sharing");
                stop_button.connect_clicked(move |_| stop());
                row.append(&stop_button);
                window.set_child(Some(&row));

                *strip = Some(window.clone());
                window.present();
            });
            glib::ControlFlow::Break
        });
    }

    fn hide_strip(&self) {
        glib::idle_add(move || {
            STRIP.with(|strip| {
                if let Some(window) = strip.borrow_mut().take() {
                    window.destroy();
                }
            });
            glib::ControlFlow::Break
        });
    }
}

/// One prompt button: the first to fire answers and closes the window.
fn add_choice(
    buttons: &gtk4::Box,
    window: &gtk4::Window,
    label: &str,
    answered: &Arc<AtomicBool>,
    tx: mpsc::Sender<Option<ConsentAnswer>>,
    answer: ConsentAnswer,
) {
    let button = gtk4::Button::with_label(label);
    let (window, answered, tx) = (window.clone(), Arc::clone(answered), tx);
    button.connect_clicked(move |_| {
        if !answered.swap(true, Ordering::Relaxed) {
            let _ = tx.send(Some(answer.clone()));
            window.destroy();
        }
    });
    buttons.append(&button);
}
