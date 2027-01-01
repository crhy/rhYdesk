//! The rhYdesk host daemon (task rd12): consent, grants and live sessions
//! over [`rhydesk_transport`].
//!
//! [`hub::DaemonHub`] listens on a TCP port and answers one controller at a
//! time. Every new session pins the controller's identity from a bounded
//! plaintext hello, checks the inbound grant ([`rhydesk_directory::Access`]
//! answers "Who can connect here?") and only then runs the handshake. The
//! controller requests scopes; the host UI asks the human (Deny / View only /
//! Allow control, [`consent::CONSENT_TIMEOUT_SECS`] seconds, no answer denies).
//! Consent never writes a grant: it records only the session's decision, the
//! grant is re-checked after the prompt returns, and a running session's
//! rights are the intersection of the current grant, the request and the
//! decision, re-evaluated on every grant change and on a timer for expiry
//! (task rd21). Frames stream while View holds and input is applied only
//! while Control holds. The hub watches `access.json` and re-checks on its
//! tick, so revoking, re-issuing or expiring access closes live sessions at
//! once.
//!
//! The daemon wires the real desktop backends ([`desktop`]) into the
//! [`source::FrameSource`] and [`source::InputSink`] seams: X11 MIT-SHM
//! capture with VP8/VP9 encoding and XTEST input injection (task rd22). When
//! the display cannot be opened, [`source::NullFrameSource`] and
//! [`source::NoopInputSink`] keep the loop honest.

// The seven-day record of refused connection attempts and the red warning they
// raise (issue #40): one warning per address per minute, attempts counted, a
// bounded persisted list, and the offline place estimate it shows.
pub mod attempts;
// The addresses the host blocked from the red warning's "Block this address"
// button (issue #40 step 4): twenty-four hours, persisted in the data
// directory, checked before the hello is read.
pub mod block;
pub mod consent;
pub mod control;
// The X11 desktop backends exist on the computer; Android is a controller
// only, so a daemon there serves sessions through the null seams.
#[cfg(not(target_os = "android"))]
pub mod desktop;
pub mod hub;
// The host's embedded mesh membership (task rk3m): joining the owner's
// Headscale in-process and serving the sessions its members dial.
pub mod mesh;
// The mesh bookkeeping a revoke needs (issue #39 step 3): which mesh user each
// client's key created, and the node removals still owed when the mesh was down.
pub mod mesh_clients;
// The meeting point (task dp5): a sealed note in the mainline DHT so a pair that
// lost each other's address finds it again; off until rhY decides.
pub mod meeting;
// The daemon's state-lock helper (issue #9): one place recovers a poisoned
// mutex with a diagnostic, shared by hub, control, desktop, zenity and source.
mod lock;
// The host's "someone is connected" announcements (task rd44): the session
// D-Bus backend is Unix desktop only; the seams themselves are pure std.
pub mod notify;
// The offline place of an address (issue #40 step 3): a database file on this
// computer, never a request to a website.
pub mod place;
pub mod session;
pub mod source;
// The supervisor (task rd37): the restart loop runs on every platform since
// task rd46; the single-instance lock is the flock file on desktop Unix and a
// named mutex in the logon session's namespace on Windows.
pub mod supervisor;
// Stopping the daemon on SIGTERM (issue #37): the sysvinit stop ends the live
// session and releases what the host holds before the daemon goes.
#[cfg(unix)]
pub mod term;
pub mod ui;
// The visible consent fallback for a desktop session without GTK4 (issue #13);
// pure std, so it compiles on every target and simply finds no zenity there.
pub mod zenity_ui;
// The native Windows consent dialog (task rd46): platform-neutral so the gate
// runs it everywhere; off Windows the production dialog finds no MessageBoxW
// and denies, and the chain only selects it on a Windows host.
pub mod win_ui;
// The Windows tray backend for the host's connected indicator (task rd46b):
// the Windows shape of the notifier seam - a Shell_NotifyIcon tray icon with
// a "Stop sharing" menu and its balloon announcements. Only the Windows
// notifier builds it, so it is gated with the platform it serves.
#[cfg(target_os = "windows")]
pub(crate) mod win_tray;

pub use rhydesk_core::iface;
pub use rhydesk_core::protocol;

#[cfg(feature = "gtk4")]
pub mod gtk_ui;

use std::path::{Path, PathBuf};

use rhydesk_core::CoreError;
use rhydesk_identity::{Identity, Vault, VaultError};
use thiserror::Error;

/// Failures of the daemon.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// The underlying stream or file failed at the IO layer.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The authenticated transport failed.
    #[error("transport failed: {0}")]
    Transport(#[from] rhydesk_transport::TransportError),
    /// The inbound list refused or could not be read.
    #[error(transparent)]
    Access(#[from] rhydesk_directory::AccessError),
    /// A wire message was malformed or unexpected.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The daemon was started with a bad argument.
    #[error("invalid input: {0}")]
    Argument(String),
    /// A JSON message could not be parsed or written.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// The identity vault could not be read.
    #[error("vault error: {0}")]
    Vault(#[from] VaultError),
    /// No identity exists yet: the daemon ends with [`NO_IDENTITY_EXIT_CODE`]
    /// so the supervisor stops the restart loop instead of waiting quietly
    /// (task rq1 step 6).
    #[error("no identity yet: run `rhydesk init` first")]
    NoIdentity,
    /// The session backend (capture, encode or input) failed.
    #[error("session backend: {0}")]
    Session(#[from] rhydesk_session::SessionError),
}

/// The exit code the daemon ends with when no identity exists. The supervisor
/// watches for it and stops the restart loop: a host with no identity has
/// nothing to wait for, so restarting it every three seconds only hides the
/// "run `rhydesk init` first" error.
pub const NO_IDENTITY_EXIT_CODE: i32 = 3;

/// The portable core's failures map onto the daemon's: a moved protocol module
/// keeps its own error type, and `?` lifts it into [`DaemonError`] unchanged.
impl From<CoreError> for DaemonError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Io(error) => DaemonError::Io(error),
            CoreError::Transport(error) => DaemonError::Transport(error),
            // The daemon never writes the outgoing computer list; the arm keeps
            // the mapping total should a core call ever surface it.
            CoreError::Computers(error) => DaemonError::Protocol(error.to_string()),
            CoreError::Protocol(message) => DaemonError::Protocol(message),
            CoreError::Argument(message) => DaemonError::Argument(message),
            CoreError::Json(error) => DaemonError::Json(error),
        }
    }
}

/// What `rhydeskd --version` prints (task rk4): the workspace version and the
/// commit the binary was built from, so a running host names its source. The
/// commit comes from build.rs (`RHYDESK_COMMIT`, "unknown" outside a git
/// checkout); the workspace version is a compile-time constant.
pub fn version_line() -> String {
    format!(
        "rhydeskd {} ({})",
        env!("CARGO_PKG_VERSION"),
        env!("RHYDESK_COMMIT")
    )
}

/// Where this machine keeps its identity and directory files:
/// `$XDG_DATA_HOME/rhydesk`, defaulting to `~/.local/share/rhydesk`. On Windows
/// the per-user local app data directory (task rd29) — not roaming, so the
/// identity does not follow the account to another machine.
pub fn data_dir() -> Result<PathBuf, DaemonError> {
    #[cfg(target_os = "windows")]
    let base: PathBuf = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| DaemonError::Argument("LOCALAPPDATA is not set".into()))?;
    #[cfg(not(target_os = "windows"))]
    let base: PathBuf = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| DaemonError::Argument("neither XDG_DATA_HOME nor HOME is set".into()))?;
    Ok(base.join("rhydesk"))
}

/// Load this install's identity and its static Noise secret from the vault; a
/// missing vault is the "run `rhydesk init` first" error. The secret is the
/// key the pairing invitation and the directory records pin, so the daemon
/// presents the same static key on every session.
pub fn load_identity(data_dir: &Path) -> Result<(Identity, [u8; 32]), DaemonError> {
    let vault = Vault::new(data_dir);
    match vault.load() {
        Ok((identity, static_secret)) => Ok((identity, static_secret)),
        Err(VaultError::Missing) => Err(DaemonError::NoIdentity),
        Err(other) => Err(DaemonError::Vault(other)),
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A throwaway directory for one test (tiny files; removed by `cleanup`).
    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-daemon-{name}-{}-{}",
            std::process::id(),
            DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Remove a throwaway directory.
    pub fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn data_dir_ends_with_rhydesk() {
        let dir = data_dir();
        assert!(dir.is_ok());
        assert!(dir.unwrap().ends_with("rhydesk"));
    }

    /// Task rq1 step 6: a host with no identity ends with the no-identity
    /// error, not a generic vault failure - the message tells the user to run
    /// `rhydesk init` first.
    #[test]
    fn a_host_with_no_identity_ends_with_the_no_identity_error() {
        let dir = testutil::temp_dir("no-identity");
        let result = load_identity(&dir);
        assert!(matches!(result, Err(DaemonError::NoIdentity)), "{result:?}");
        testutil::cleanup(&dir);
    }

    #[test]
    fn version_line_names_the_binary_and_a_commit() {
        let line = version_line();
        assert!(line.starts_with("rhydeskd "), "{line}");
        assert!(line.contains('(') && line.ends_with(')'), "{line}");
        let commit = line
            .rsplit_once('(')
            .map(|(_, rest)| rest.trim_end_matches(')'))
            .unwrap_or("");
        assert!(!commit.is_empty(), "{line}");
    }
}
