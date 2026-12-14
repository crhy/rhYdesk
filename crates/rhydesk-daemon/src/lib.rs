//! The rhYdesk host daemon (task rd12): consent, grants and live sessions
//! over [`rhydesk_transport`].
//!
//! [`hub::DaemonHub`] listens on a TCP port and answers one controller at a
//! time. Every new session pins the controller's identity from a bounded
//! plaintext hello, checks the inbound grant ([`rhydesk_directory::Access`]
//! answers "Who can connect here?") and only then runs the handshake. The
//! controller requests scopes; the host UI asks the human (Deny / View only /
//! Allow control, [`consent::CONSENT_TIMEOUT_SECS`] seconds, no answer denies);
//! on approval the grant is re-issued with the decided scope. Frames stream to
//! the controller and input is applied only when Control was granted. The hub
//! watches `access.json`, so revoking (or re-issuing) access closes live
//! sessions at once.
//!
//! The capture, encode and input backends (rd10, rd11) plug into the
//! [`source::FrameSource`] and [`source::InputSink`] seams through
//! [`backends::X11FrameSource`] and [`backends::X11InputSink`] (task rd13);
//! without a usable display, [`source::NullFrameSource`] and
//! [`source::NoopInputSink`] keep the loop honest. The two-VM gate drives the
//! daemon with `--auto-consent` ([`ui::AutoHostUi`]), a fixed decision that
//! skips the human prompt and is announced on stderr.

pub mod backends;
pub mod consent;
pub mod hub;
pub mod protocol;
pub mod session;
pub mod source;
pub mod ui;

#[cfg(feature = "gtk4")]
pub mod gtk_ui;

use std::path::{Path, PathBuf};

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
}

/// Where this machine keeps its identity and directory files:
/// `$XDG_DATA_HOME/rhydesk`, defaulting to `~/.local/share/rhydesk`.
pub fn data_dir() -> Result<PathBuf, DaemonError> {
    let base: PathBuf = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| DaemonError::Argument("neither XDG_DATA_HOME nor HOME is set".into()))?;
    Ok(base.join("rhydesk"))
}

/// Load this install's identity from the vault; a missing vault is the
/// "run `rhydesk init` first" error.
pub fn load_identity(data_dir: &Path) -> Result<Identity, DaemonError> {
    let vault = Vault::new(data_dir);
    match vault.load() {
        Ok(identity) => Ok(identity),
        Err(VaultError::Missing) => Err(DaemonError::Argument(
            "no identity yet: run `rhydesk init` first".into(),
        )),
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

    #[test]
    fn data_dir_ends_with_rhydesk() {
        let dir = data_dir();
        assert!(dir.is_ok());
        assert!(dir.unwrap().ends_with("rhydesk"));
    }
}
