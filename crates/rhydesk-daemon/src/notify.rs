//! The host's "someone is connected" announcements (task rd44).
//!
//! Every approved session start - consent, existing grant or unattended -
//! shows one desktop notification ("<name> is connected", body the session's
//! mode, a "Stop sharing" action), every end shows "<name> disconnected", and
//! while a session is live the connected notification is re-shown every five
//! minutes: the persistent indicator. The host user turns the notifications
//! off in the app's settings (`machine.json`); the indicator is the one thing
//! that setting never turns off (the visible-consent rule).
//!
//! The notifications go over the session D-Bus
//! `org.freedesktop.Notifications` (zbus). One worker thread owns the
//! connection, so a session thread never blocks on the notification service:
//! the start, the end and the "Stop sharing" press are commands to it, and
//! the press runs the same stop path as the strip (task rd22). The setting is
//! read fresh from `machine.json` on every event, so the app can turn the
//! notifications off while the daemon runs.

use std::path::Path;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

// The session D-Bus backend below is the only user of these two outside the
// test module, and that backend is Unix-only, so on Windows an ungated import
// would be dead weight under -D warnings.
#[cfg(all(unix, not(target_os = "android")))]
use std::collections::HashMap;
#[cfg(all(unix, not(target_os = "android")))]
use std::sync::Mutex;

/// The app name and icon the notifications carry. The repository ships no
/// Linux desktop icon asset, so the icon is the app name: a notification
/// service with no "rhYdesk" icon of its own falls back to its default.
#[cfg(all(unix, not(target_os = "android")))]
const APP_NAME: &str = "rhYdesk";

/// The freedesktop notification service: destination, path and interface.
#[cfg(all(unix, not(target_os = "android")))]
const NOTIFICATIONS_DESTINATION: &str = "org.freedesktop.Notifications";
#[cfg(all(unix, not(target_os = "android")))]
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
#[cfg(all(unix, not(target_os = "android")))]
const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";

/// The signal a notification service emits when an action is pressed, and
/// the action the connected notification carries: the key and its label.
#[cfg(all(unix, not(target_os = "android")))]
const ACTION_INVOKED: &str = "ActionInvoked";
pub(crate) const ACTION_STOP_SHARING: &str = "stop_sharing";
const STOP_SHARING_LABEL: &str = "Stop sharing";

/// How long a live session waits before its connected notification is
/// re-shown (task rd44 step 3): the persistent indicator - never fully
/// silent, and the one thing the setting never turns off.
const RE_NOTIFY_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The action queue capacity of the signal listener: presses are rare.
#[cfg(all(unix, not(target_os = "android")))]
const ACTION_QUEUE: usize = 64;

/// The machine record the notification setting lives in.
const MACHINE_FILE: &str = "machine.json";

/// What a live session is doing, for the notification body (task rd44 step
/// 2): the session's effective scope decides - Control makes it "Controlling",
/// a view-only session is "View only".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionMode {
    /// The session carries Control.
    Controlling,
    /// The session is view only.
    Viewing,
}

impl SessionMode {
    /// The word the notification body shows.
    pub fn body_word(self) -> &'static str {
        match self {
            Self::Controlling => "Controlling",
            Self::Viewing => "View only",
        }
    }
}

/// The host's visible "someone is connected" announcements (task rd44). The
/// session runs them at the strip's seams: one announcement per approved
/// start, one per end, whatever ended it.
pub trait HostNotifier: Send + Sync {
    /// A session started: announce it with the session's mode. `true` when
    /// the announcement is on the screen, with its "Stop sharing" button;
    /// `false` asks the session to show the host strip instead.
    fn session_started(&self, name: &str, mode: SessionMode) -> bool;

    /// A session ended, whatever ended it: announce the disconnect.
    fn session_ended(&self, name: &str);
}

/// The notification service the notifier talks to. The real backend is the
/// session D-Bus on desktop Unix and the Shell_NotifyIcon tray on Windows;
/// the tests inject a fake, so the rules are checked without a desktop
/// (AGENTS.md).
pub trait NotifyBackend: Send + Sync {
    /// Show or replace a notification and return its id (0 when the service
    /// refused or is absent). `actions` are the key/label pairs the spec's
    /// `as` argument carries.
    fn notify(&self, replace_id: u32, summary: &str, body: &str, actions: &[String]) -> u32;

    /// Close the notification `id` showed (the spec's CloseNotification).
    fn close(&self, id: u32);

    /// The persistent indicator: `Some((name, mode))` while a session is
    /// live, `None` when none is. The default does nothing, for a platform
    /// with no indicator of its own - there the re-shown notification stays
    /// the indicator (task rd44 step 4). The Windows backend shows a tray
    /// icon with a "Stop sharing" menu while a session is live (task
    /// rd46b), so the host can see and end a session without a notification
    /// service at all.
    fn tray(&self, _active: Option<(&str, SessionMode)>) {}
}

/// How long a starting session waits to hear that its notification is up. A
/// service that takes longer counts as absent, and the host strip shows.
const SHOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// One command to the notifier's worker thread: the session never touches
/// the notification service directly.
pub(crate) enum NoticeCommand {
    /// A session started; `shown` hears whether its notification is up.
    Started {
        name: String,
        mode: SessionMode,
        shown: mpsc::Sender<bool>,
    },
    /// A session ended.
    Ended { name: String },
    /// A notification action was pressed.
    Action(String),
    /// The notifier is gone: end the worker.
    Shutdown,
}

/// The one live session's notification: its identity and the id to replace.
struct ActiveNotice {
    name: String,
    mode: SessionMode,
    id: u32,
}

/// The host's connected notifier (task rd44): one worker thread owns the
/// notification service, so a session start, an end or an action press never
/// blocks the session thread it comes from.
pub struct DesktopNotifier {
    commands: mpsc::Sender<NoticeCommand>,
}

impl DesktopNotifier {
    /// The production notifier: the session D-Bus notification service, the
    /// setting read fresh from `machine.json` in `data_dir` on every event
    /// (the app can turn it off while the daemon runs), and `stop` closing
    /// the live session - the notification's "Stop sharing" action.
    #[cfg(all(unix, not(target_os = "android")))]
    pub fn new(data_dir: &Path, stop: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let (commands, received) = mpsc::channel();
        let backend = Arc::new(ZbusNotifyBackend::new(commands.clone()));
        let data_dir = data_dir.to_path_buf();
        Self::start(
            backend,
            received,
            Arc::new(move || notify_setting(&data_dir)),
            stop,
            RE_NOTIFY_INTERVAL,
            commands,
        )
    }

    /// The production Windows notifier (task rd46b): the Shell_NotifyIcon
    /// tray - the persistent indicator, with a "Stop sharing" menu - and its
    /// balloon for the announcements, the setting read fresh from
    /// `machine.json` in `data_dir` on every event, and `stop` closing the
    /// live session. Windows has no session D-Bus, so this is the whole of
    /// the host's visible "someone is connected" story there.
    #[cfg(target_os = "windows")]
    pub fn new(data_dir: &Path, stop: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let (commands, received) = mpsc::channel();
        let backend = Arc::new(crate::win_tray::TrayBackend::new(commands.clone()));
        let data_dir = data_dir.to_path_buf();
        Self::start(
            backend,
            received,
            Arc::new(move || notify_setting(&data_dir)),
            stop,
            RE_NOTIFY_INTERVAL,
            commands,
        )
    }

    /// A notifier on an explicit bus address with the injected setting and
    /// interval: the loopback integration test runs a private dbus-daemon
    /// and a fake notification service on it (task rd44 step 5).
    #[cfg(all(unix, not(target_os = "android")))]
    pub fn on_bus(
        address: &str,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
        stop: Arc<dyn Fn() + Send + Sync>,
        interval: Duration,
    ) -> Arc<Self> {
        let (commands, received) = mpsc::channel();
        let backend = Arc::new(ZbusNotifyBackend::with_address(
            address.to_string(),
            commands.clone(),
        ));
        Self::start(backend, received, enabled, stop, interval, commands)
    }

    /// A notifier over an injected backend, setting and interval: the unit
    /// tests decide time and the setting without sleeping (AGENTS.md).
    pub fn with_parts(
        backend: Arc<dyn NotifyBackend>,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
        stop: Arc<dyn Fn() + Send + Sync>,
        interval: Duration,
    ) -> Arc<Self> {
        let (commands, received) = mpsc::channel();
        Self::start(backend, received, enabled, stop, interval, commands)
    }

    fn start(
        backend: Arc<dyn NotifyBackend>,
        received: mpsc::Receiver<NoticeCommand>,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
        stop: Arc<dyn Fn() + Send + Sync>,
        interval: Duration,
        commands: mpsc::Sender<NoticeCommand>,
    ) -> Arc<Self> {
        std::thread::spawn(move || worker(backend, received, enabled, stop, interval));
        Arc::new(Self { commands })
    }

    /// Run a notification action: the session D-Bus listener forwards the
    /// "Stop sharing" press here, and the tests press it directly.
    pub fn handle_action(&self, key: &str) {
        let _ = self.commands.send(NoticeCommand::Action(key.to_string()));
    }
}

impl HostNotifier for DesktopNotifier {
    fn session_started(&self, name: &str, mode: SessionMode) -> bool {
        let (shown, answer) = mpsc::channel();
        let _ = self.commands.send(NoticeCommand::Started {
            name: name.to_string(),
            mode,
            shown,
        });
        answer.recv_timeout(SHOWN_TIMEOUT).unwrap_or(false)
    }

    fn session_ended(&self, name: &str) {
        let _ = self.commands.send(NoticeCommand::Ended {
            name: name.to_string(),
        });
    }
}

impl Drop for DesktopNotifier {
    fn drop(&mut self) {
        let _ = self.commands.send(NoticeCommand::Shutdown);
    }
}

/// The notifier's worker thread: it owns the backend and the one live
/// session's notification. It announces the start and the end as they arrive,
/// re-shows the connected notification every `interval` while a session is
/// live (the persistent indicator - the setting never turns it off), and runs
/// the "Stop sharing" action through the hub's stop path.
fn worker(
    backend: Arc<dyn NotifyBackend>,
    commands: mpsc::Receiver<NoticeCommand>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    stop: Arc<dyn Fn() + Send + Sync>,
    interval: Duration,
) {
    let mut active: Option<ActiveNotice> = None;
    loop {
        match commands.recv_timeout(interval) {
            Ok(NoticeCommand::Shutdown) => return,
            Ok(NoticeCommand::Started { name, mode, shown }) => {
                // The session is tracked even when the setting is off: the
                // indicator still re-shows it (task rd44 step 4).
                active = Some(ActiveNotice { name, mode, id: 0 });
                // The indicator is the one thing the setting never turns off,
                // so the tray goes up whatever the setting says (task rd46b).
                backend.tray(indicator(active.as_ref()));
                if enabled() {
                    if let Some(active) = active.as_mut() {
                        active.id = show_connected(&*backend, 0, &active.name, active.mode);
                    }
                }
                let _ = shown.send(active.as_ref().is_some_and(|active| active.id != 0));
            }
            Ok(NoticeCommand::Ended { name }) => {
                let replace_id = active.take().map(|active| active.id).unwrap_or(0);
                // The session is over, so the indicator comes down with it.
                backend.tray(None);
                if enabled() {
                    // The disconnect replaces the connected notification in
                    // place, so its "Stop sharing" action goes away with it.
                    backend.notify(replace_id, &format!("{name} disconnected"), "", &[]);
                } else if replace_id != 0 {
                    // The setting is off but the indicator had re-shown the
                    // notification: close it rather than leave a dead action.
                    backend.close(replace_id);
                }
            }
            Ok(NoticeCommand::Action(key)) => {
                if key == ACTION_STOP_SHARING {
                    stop();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // The persistent indicator: re-show the connected
                // notification while a session is live, replacing the same
                // notification so the stack never grows.
                if let Some(active) = active.as_mut() {
                    active.id = show_connected(&*backend, active.id, &active.name, active.mode);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The tray indicator for the live session, or `None` when there is none.
fn indicator(active: Option<&ActiveNotice>) -> Option<(&str, SessionMode)> {
    active.map(|active| (active.name.as_str(), active.mode))
}

/// Show the "is connected" notification for a live session and return its
/// id: `replace_id` 0 starts a new one, an id replaces the one it names.
fn show_connected(
    backend: &dyn NotifyBackend,
    replace_id: u32,
    name: &str,
    mode: SessionMode,
) -> u32 {
    backend.notify(
        replace_id,
        &format!("{name} is connected"),
        mode.body_word(),
        &[
            ACTION_STOP_SHARING.to_string(),
            STOP_SHARING_LABEL.to_string(),
        ],
    )
}

/// The minimal view of `machine.json` the notifier reads: the notification
/// setting alone. The daemon does not depend on the FFI crate, so it parses
/// the record with its own struct; a record written before the setting
/// existed has no field and loads as on (the default).
#[derive(serde::Deserialize)]
struct NotifySettings {
    #[serde(default = "default_notify_connected")]
    notify_connected: bool,
}

fn default_notify_connected() -> bool {
    true
}

/// Whether the host user wants the connected notifications: the
/// `machine.json` setting, read fresh on every event so the app can turn it
/// off while the daemon runs. A missing or unreadable record is on.
pub fn notify_setting(data_dir: &Path) -> bool {
    std::fs::read(data_dir.join(MACHINE_FILE))
        .ok()
        .and_then(|contents| serde_json::from_slice::<NotifySettings>(&contents).ok())
        .is_none_or(|settings| settings.notify_connected)
}

/// The minimal view of `machine.json` the connection gate reads: the incoming
/// connections setting alone. The daemon does not depend on the FFI crate, so
/// it parses the record with its own struct; a record written before the field
/// existed, or no record at all, loads as on (the daemon has been serving
/// regardless).
#[derive(serde::Deserialize)]
struct IncomingSettings {
    #[serde(default = "default_incoming_enabled")]
    incoming_enabled: bool,
}

fn default_incoming_enabled() -> bool {
    true
}

/// Whether incoming connections are on: the `machine.json` setting, read
/// fresh on every connection so the app can turn it off while the daemon runs
/// (issue #39 step 3). A missing or unreadable record is on.
pub fn incoming_setting(data_dir: &Path) -> bool {
    std::fs::read(data_dir.join(MACHINE_FILE))
        .ok()
        .and_then(|contents| serde_json::from_slice::<IncomingSettings>(&contents).ok())
        .is_none_or(|settings| settings.incoming_enabled)
}

/// The session D-Bus notification backend (task rd44): the freedesktop
/// Notifications service over zbus. It connects lazily - a headless sysvinit
/// host has no session bus, and the connection is paid on the first
/// notification, never at daemon start. Action presses arrive on a listener
/// thread and are forwarded to the notifier's command channel.
#[cfg(all(unix, not(target_os = "android")))]
struct ZbusNotifyBackend {
    /// The private bus address for the tests; `None` is the session bus.
    address: Option<String>,
    /// Where the pressed actions go.
    on_action: mpsc::Sender<NoticeCommand>,
    /// The connection once it is up (zbus connections are cheap clones).
    conn: Mutex<Option<zbus::blocking::Connection>>,
}

#[cfg(all(unix, not(target_os = "android")))]
impl ZbusNotifyBackend {
    fn new(on_action: mpsc::Sender<NoticeCommand>) -> Self {
        Self {
            address: None,
            on_action,
            conn: Mutex::new(None),
        }
    }

    /// A backend on an explicit bus address: the integration test runs a
    /// private dbus-daemon and a fake notification service on it.
    fn with_address(address: String, on_action: mpsc::Sender<NoticeCommand>) -> Self {
        Self {
            address: Some(address),
            on_action,
            conn: Mutex::new(None),
        }
    }

    /// The connection, connecting on first use and subscribing to
    /// ActionInvoked once. `None` when there is no bus to reach.
    fn connection(&self) -> Option<zbus::blocking::Connection> {
        let mut held = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(conn) = held.as_ref() {
            return Some(conn.clone());
        }
        let conn = match &self.address {
            Some(address) => zbus::blocking::connection::Builder::address(address.as_str())
                .ok()
                .and_then(|builder| builder.build().ok())?,
            None => zbus::blocking::Connection::session().ok()?,
        };
        // Subscribed before the first notification goes out: a press right
        // after it appears must not be lost.
        if let Some(presses) = subscribe_to_actions(&conn) {
            let on_action = self.on_action.clone();
            std::thread::spawn(move || listen_for_actions(presses, on_action));
        }
        *held = Some(conn.clone());
        Some(conn)
    }
}

#[cfg(all(unix, not(target_os = "android")))]
impl NotifyBackend for ZbusNotifyBackend {
    fn notify(&self, replace_id: u32, summary: &str, body: &str, actions: &[String]) -> u32 {
        let Some(conn) = self.connection() else {
            return 0;
        };
        // The spec's argument order: app name, the id this replaces, the
        // icon, the summary, the body, the action pairs, the hints, the
        // timeout (susssasa{sv}i). Urgency normal is what task rd44 asks for; the spec has
        // no sound hint, so nothing asks for a sound.
        let mut hints: HashMap<&str, zbus::zvariant::OwnedValue> = HashMap::new();
        hints.insert("urgency", zbus::zvariant::OwnedValue::from(1u8));
        let actions: Vec<String> = actions.to_vec();
        match conn.call_method(
            Some(NOTIFICATIONS_DESTINATION),
            NOTIFICATIONS_PATH,
            Some(NOTIFICATIONS_INTERFACE),
            "Notify",
            &(
                APP_NAME, replace_id, APP_NAME, summary, body, &actions, &hints, -1i32,
            ),
        ) {
            Ok(message) => message.body().deserialize::<u32>().unwrap_or(0),
            Err(error) => {
                println!("the notification service refused: {error}");
                0
            }
        }
    }

    fn close(&self, id: u32) {
        if id == 0 {
            return;
        }
        if let Some(conn) = self.connection() {
            let _ = conn.call_method(
                Some(NOTIFICATIONS_DESTINATION),
                NOTIFICATIONS_PATH,
                Some(NOTIFICATIONS_INTERFACE),
                "CloseNotification",
                &(id,),
            );
        }
    }
}

/// The connection's ActionInvoked signals; the bus has the subscription when
/// this returns.
#[cfg(all(unix, not(target_os = "android")))]
fn subscribe_to_actions(
    conn: &zbus::blocking::Connection,
) -> Option<zbus::blocking::MessageIterator> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NOTIFICATIONS_INTERFACE)
        .and_then(|builder| builder.member(ACTION_INVOKED))
        .map(|builder| builder.build())
        .ok()?;
    zbus::blocking::MessageIterator::for_match_rule(rule, conn, Some(ACTION_QUEUE)).ok()
}

/// The ActionInvoked listener: it blocks on the connection's signal stream
/// and forwards the "Stop sharing" press to the notifier's command channel.
/// It ends when the connection closes or the channel is gone.
#[cfg(all(unix, not(target_os = "android")))]
fn listen_for_actions(
    messages: zbus::blocking::MessageIterator,
    on_action: mpsc::Sender<NoticeCommand>,
) {
    for message in messages {
        let Ok(message) = message else {
            continue;
        };
        // The spec's ActionInvoked body: the notification id and the key.
        if let Ok((_id, key)) = message.body().deserialize::<(u32, String)>() {
            if key == ACTION_STOP_SHARING && on_action.send(NoticeCommand::Action(key)).is_err() {
                return;
            }
        }
    }
}

/// Test kit for the loopback integration test (task rd44 step 5): a private
/// dbus-daemon and a fake notification service on it, so the real zbus
/// backend is exercised end to end without a desktop.
#[cfg(all(test, unix, not(target_os = "android")))]
pub(crate) mod dbus_testkit {
    use std::collections::HashMap;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;

    use super::{ACTION_INVOKED, NOTIFICATIONS_INTERFACE, NOTIFICATIONS_PATH};

    /// What the fake notification service saw, in order: the same shape the
    /// unit tests record.
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Call {
        /// A Notify call, exactly as the service would receive it.
        Notify {
            replace_id: u32,
            summary: String,
            body: String,
            actions: Vec<String>,
        },
        /// A CloseNotification call.
        Close(u32),
    }

    /// The fake notification service on the private bus: it records every
    /// call and reports it through a channel, so the test waits on the
    /// signal, never sleeps (AGENTS.md). The ids start at 1, like a real
    /// notification service's.
    struct FakeNotifier {
        reports: mpsc::Sender<Call>,
        next_id: AtomicU32,
    }

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl FakeNotifier {
        // The spec fixes the Notify signature: eight arguments, no fewer.
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            _app_name: &str,
            replace_id: u32,
            _app_icon: &str,
            summary: &str,
            body: &str,
            actions: Vec<String>,
            _hints: HashMap<&str, zbus::zvariant::OwnedValue>,
            _timeout: i32,
        ) -> u32 {
            let _ = self.reports.send(Call::Notify {
                replace_id,
                summary: summary.to_string(),
                body: body.to_string(),
                actions,
            });
            self.next_id.fetch_add(1, Ordering::SeqCst) + 1
        }

        fn close_notification(&self, id: u32) {
            let _ = self.reports.send(Call::Close(id));
        }
    }

    /// Start a private session bus: `dbus-daemon --session --print-address
    /// --print-pid --fork`. `None` when dbus-daemon is absent; the integration
    /// test skips then, unless `RHYDESK_REQUIRE_DBUS` asks for the bus.
    pub(crate) fn require_private_bus() -> Option<(String, u32)> {
        let bus = start_private_bus();
        if bus.is_none() && std::env::var_os("RHYDESK_REQUIRE_DBUS").is_some() {
            panic!("RHYDESK_REQUIRE_DBUS is set but no private dbus-daemon could start");
        }
        bus
    }

    fn start_private_bus() -> Option<(String, u32)> {
        let output = Command::new("dbus-daemon")
            .args(["--session", "--print-address=1", "--print-pid=1", "--fork"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let printed = String::from_utf8_lossy(&output.stdout);
        let mut lines = printed.lines();
        let address = lines.next()?.trim().to_string();
        let pid: u32 = lines.next()?.trim().parse().ok()?;
        Some((address, pid))
    }

    /// The fake notification service served on the private bus. The test
    /// holds the handle, so the service's connection stays alive; it can
    /// press actions and read the recorded calls. Dropping it kills the
    /// bus.
    pub(crate) struct FakeBus {
        /// The private bus address the notifier connects to.
        pub address: String,
        /// The dbus-daemon pid, for teardown.
        pub pid: u32,
        /// The service's own connection: it presses actions.
        pub conn: zbus::blocking::Connection,
        /// The recorded calls, in order.
        pub calls: mpsc::Receiver<Call>,
    }

    impl FakeBus {
        /// Serve the fake notification service on the private bus and own the
        /// freedesktop Notifications name on it. `None` when no bus could
        /// start (the test skips then, unless `RHYDESK_REQUIRE_DBUS` is set).
        pub(crate) fn start() -> Option<Self> {
            let (address, pid) = require_private_bus()?;
            let (reports, calls) = mpsc::channel();
            let conn = zbus::blocking::connection::Builder::address(address.as_str())
                .ok()?
                .build()
                .ok()?;
            conn.object_server()
                .at(
                    NOTIFICATIONS_PATH,
                    FakeNotifier {
                        reports,
                        next_id: AtomicU32::new(0),
                    },
                )
                .ok()?;
            conn.request_name(NOTIFICATIONS_INTERFACE).ok()?;
            Some(Self {
                address,
                pid,
                conn,
                calls,
            })
        }

        /// Press a notification action, as the notification service would:
        /// the ActionInvoked signal the notifier's listener listens for.
        pub(crate) fn press(&self, id: u32, key: &str) {
            self.conn
                .emit_signal(
                    Option::<&str>::None,
                    NOTIFICATIONS_PATH,
                    NOTIFICATIONS_INTERFACE,
                    ACTION_INVOKED,
                    &(id, key),
                )
                .ok();
        }
    }

    impl Drop for FakeBus {
        fn drop(&mut self) {
            let _ = Command::new("kill").arg(self.pid.to_string()).status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use std::sync::atomic::{AtomicU32, Ordering};
    // The production import is Unix-gated with the zbus backend; the tests'
    // fake backend runs on every platform and brings its own.
    use std::sync::Mutex;

    /// What the fake notification service saw, in order.
    #[derive(Clone, Debug, PartialEq)]
    enum Seen {
        /// A Notify call, exactly as the service would receive it.
        Notify {
            replace_id: u32,
            summary: String,
            body: String,
            actions: Vec<String>,
        },
        /// A CloseNotification call.
        Close(u32),
        /// A tray indicator change (task rd46b): the live session, or none.
        Tray(Option<(String, SessionMode)>),
    }

    /// A fake notification service: every call is recorded and reported
    /// through a channel, so tests wait on the signal, never sleep.
    struct RecordingBackend {
        seen: Mutex<Vec<Seen>>,
        reports: mpsc::Sender<Seen>,
        next_id: AtomicU32,
    }

    impl RecordingBackend {
        fn new() -> (Arc<Self>, mpsc::Receiver<Seen>) {
            let (reports, receiver) = mpsc::channel();
            (
                Arc::new(Self {
                    seen: Mutex::new(Vec::new()),
                    reports,
                    next_id: AtomicU32::new(0),
                }),
                receiver,
            )
        }

        /// Every call so far, in order: the tests that wait on one event can
        /// still assert the whole sequence.
        fn calls(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl NotifyBackend for RecordingBackend {
        fn notify(&self, replace_id: u32, summary: &str, body: &str, actions: &[String]) -> u32 {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
            let seen = Seen::Notify {
                replace_id,
                summary: summary.to_string(),
                body: body.to_string(),
                actions: actions.to_vec(),
            };
            self.seen.lock().unwrap().push(seen.clone());
            let _ = self.reports.send(seen);
            id
        }

        fn close(&self, id: u32) {
            let seen = Seen::Close(id);
            self.seen.lock().unwrap().push(seen.clone());
            let _ = self.reports.send(seen);
        }

        fn tray(&self, active: Option<(&str, SessionMode)>) {
            let seen = Seen::Tray(active.map(|(name, mode)| (name.to_string(), mode)));
            self.seen.lock().unwrap().push(seen.clone());
            let _ = self.reports.send(seen);
        }
    }

    /// A notifier over the fake service with the setting on and a long
    /// indicator interval: the unit tests of the announcements.
    fn notifier_with(
        backend: Arc<dyn NotifyBackend>,
        enabled: bool,
        stop: Arc<dyn Fn() + Send + Sync>,
        interval: Duration,
    ) -> Arc<DesktopNotifier> {
        DesktopNotifier::with_parts(backend, Arc::new(move || enabled), stop, interval)
    }

    #[test]
    fn a_control_session_announces_itself_and_the_stop_action_ends_it() {
        // task rd44 step 2: an approved start shows "<name> is connected"
        // with the mode word and the "Stop sharing" action; the press runs
        // the stop path; the end replaces the notification in place.
        let (backend, seen) = RecordingBackend::new();
        let (stop_tx, stop_rx) = mpsc::channel();
        let notifier = notifier_with(
            backend,
            true,
            Arc::new(move || {
                let _ = stop_tx.send(());
            }),
            Duration::from_secs(60),
        );

        assert!(
            notifier.session_started("Road laptop", SessionMode::Controlling),
            "the notification is up, so no strip is needed"
        );
        assert!(
            matches!(
                seen.recv_timeout(Duration::from_secs(5)).unwrap(),
                Seen::Tray(Some(_))
            ),
            "the indicator goes up whatever the setting says"
        );
        let announced = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            announced,
            Seen::Notify {
                replace_id: 0,
                summary: "Road laptop is connected".to_string(),
                body: "Controlling".to_string(),
                actions: vec![
                    ACTION_STOP_SHARING.to_string(),
                    STOP_SHARING_LABEL.to_string()
                ],
            }
        );

        notifier.handle_action(ACTION_STOP_SHARING);
        stop_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the action ran the stop path");

        notifier.session_ended("Road laptop");
        assert!(
            matches!(
                seen.recv_timeout(Duration::from_secs(5)).unwrap(),
                Seen::Tray(None)
            ),
            "the indicator comes down with the session"
        );
        let ended = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            ended,
            Seen::Notify {
                replace_id: 1,
                summary: "Road laptop disconnected".to_string(),
                body: String::new(),
                actions: Vec::new(),
            },
            "the disconnect replaces the connected notification in place"
        );
    }

    #[test]
    fn a_view_only_session_says_view_only() {
        // task rd44 step 2: the body word is the session's mode.
        let (backend, seen) = RecordingBackend::new();
        let notifier = notifier_with(backend, true, Arc::new(|| {}), Duration::from_secs(60));
        notifier.session_started("Road laptop", SessionMode::Viewing);
        assert!(matches!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Tray(Some(_))
        ));
        let announced = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(&announced, Seen::Notify { body, .. } if body == "View only"),
            "a view-only session announces itself as view only, got {announced:?}"
        );
    }

    #[test]
    fn the_setting_off_silences_the_announcements_but_not_the_indicator() {
        // task rd44 step 4: the setting turns the connected and disconnected
        // notifications off, but the persistent indicator - the re-show - is
        // the one thing it never turns off, and the end closes what the
        // indicator showed.
        let (backend, seen) = RecordingBackend::new();
        let recorder = backend.clone();
        let notifier = notifier_with(backend, false, Arc::new(|| {}), Duration::from_secs(1));

        assert!(
            !notifier.session_started("Road laptop", SessionMode::Controlling),
            "nothing announced it, so the strip has to show"
        );
        assert!(
            matches!(
                seen.recv_timeout(Duration::from_secs(5)).unwrap(),
                Seen::Tray(Some(_))
            ),
            "the indicator goes up whatever the setting says"
        );
        assert!(
            seen.recv_timeout(Duration::from_millis(200)).is_err(),
            "the setting off must silence the start announcement"
        );

        let re_shown = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("the indicator re-shows the connected notification");
        assert!(
            matches!(&re_shown, Seen::Notify { summary, .. } if summary == "Road laptop is connected"),
            "the indicator re-shows the connected notification, got {re_shown:?}"
        );

        notifier.session_ended("Road laptop");
        assert!(matches!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Tray(None)
        ));
        let ended = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(ended, Seen::Close(id) if id == 1),
            "the end closes what the indicator showed, got {ended:?}"
        );
        assert_eq!(
            recorder.calls(),
            vec![
                Seen::Tray(Some(("Road laptop".to_string(), SessionMode::Controlling))),
                Seen::Notify {
                    replace_id: 0,
                    summary: "Road laptop is connected".to_string(),
                    body: "Controlling".to_string(),
                    actions: vec![
                        ACTION_STOP_SHARING.to_string(),
                        STOP_SHARING_LABEL.to_string()
                    ],
                },
                Seen::Tray(None),
                Seen::Close(1),
            ],
            "the setting off shows nothing but the indicator, its re-show and the close"
        );
    }

    #[test]
    fn the_tray_indicator_names_the_live_session_and_goes_with_it() {
        // task rd46b step 2: the tray is the host's persistent indicator. It
        // goes up when a session starts, naming the session and its mode -
        // the menu the host reads - and comes down when the session ends,
        // whatever ended it. Its "Stop sharing" runs the same stop path as
        // the strip (task rd22), which is what keeps the bound the strip's
        // stop is held to (task rd22's 300 ms).
        let (backend, seen) = RecordingBackend::new();
        let (stop_tx, stop_rx) = mpsc::channel();
        let notifier = notifier_with(
            backend,
            true,
            Arc::new(move || {
                let _ = stop_tx.send(());
            }),
            Duration::from_secs(60),
        );

        notifier.session_started("Road laptop", SessionMode::Viewing);
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Tray(Some(("Road laptop".to_string(), SessionMode::Viewing)))
        );
        assert!(matches!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Notify {
                summary,
                body,
                ..
            } if summary == "Road laptop is connected" && body == "View only"
        ));

        notifier.handle_action(ACTION_STOP_SHARING);
        stop_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the tray's Stop sharing ran the stop path");

        notifier.session_ended("Road laptop");
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Tray(None)
        );
        assert!(matches!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Notify { summary, .. } if summary == "Road laptop disconnected"
        ));
    }

    #[test]
    fn the_indicator_re_shows_replace_the_same_notification() {
        // task rd44 step 3: the re-show replaces the notification it showed,
        // so a long session never stacks notifications.
        let (backend, seen) = RecordingBackend::new();
        let notifier = notifier_with(backend, true, Arc::new(|| {}), Duration::from_millis(20));
        notifier.session_started("Road laptop", SessionMode::Controlling);
        assert!(matches!(
            seen.recv_timeout(Duration::from_secs(5)).unwrap(),
            Seen::Tray(Some(_))
        ));
        let first = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        match (&first, &second) {
            (
                Seen::Notify {
                    replace_id: 0,
                    summary,
                    ..
                },
                Seen::Notify {
                    replace_id,
                    summary: again,
                    ..
                },
            ) => {
                assert_eq!(summary, again, "the re-show is the same notification");
                assert_eq!(*replace_id, 1, "the re-show replaces the one it showed");
            }
            other => panic!("expected the start and its re-show, got {other:?}"),
        }
    }

    #[test]
    fn a_record_without_the_setting_loads_notifications_on() {
        // task rd44 step 4: the setting defaults on; a machine.json written
        // before the setting existed has no field and loads as on.
        let dir = testutil::temp_dir("notify-setting");
        std::fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        assert!(notify_setting(&dir));
        std::fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system","notify_connected":false}"#,
        )
        .unwrap();
        assert!(!notify_setting(&dir));
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_missing_record_loads_notifications_on() {
        let dir = testutil::temp_dir("notify-setting-missing");
        assert!(notify_setting(&dir));
        testutil::cleanup(&dir);
    }

    #[test]
    fn the_incoming_setting_reads_the_record_fresh() {
        // Issue #39 step 3: online mode is read fresh on every connection, so
        // the app can turn it off and on while the daemon runs.
        let dir = testutil::temp_dir("incoming-setting");
        std::fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        assert!(!incoming_setting(&dir));
        std::fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":true,"theme":"system"}"#,
        )
        .unwrap();
        assert!(incoming_setting(&dir));
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_record_without_the_incoming_field_or_no_record_loads_on() {
        // A record written before the field existed, and no record at all,
        // load as on: the daemon has been serving regardless.
        let dir = testutil::temp_dir("incoming-setting-default");
        std::fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","theme":"system"}"#,
        )
        .unwrap();
        assert!(incoming_setting(&dir));
        testutil::cleanup(&dir);
        let missing = testutil::temp_dir("incoming-setting-missing");
        assert!(incoming_setting(&missing));
        testutil::cleanup(&missing);
    }
}
