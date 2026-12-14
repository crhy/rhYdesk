//! Launching the existing `rhydesk` and `rhydeskd` binaries. The app never
//! reimplements pairing, connecting or hosting: it spawns the same programs
//! the gate and the CLI use. Resolution order: `$RHYDESK_BIN_DIR/<name>`,
//! then `<name>` on `PATH`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;

use crate::FfiError;

/// The environment variable naming a directory that holds the binaries.
pub const BIN_DIR_VAR: &str = "RHYDESK_BIN_DIR";

/// The shape of the process spawner, overridable in tests.
pub type Spawner = dyn Fn(PathBuf, Vec<String>) -> std::io::Result<Child> + Send + Sync;

/// Serializes the tests that read or write the process environment.
#[cfg(test)]
pub static ENV_LOCK: Mutex<()> = Mutex::new(());

static SPAWN_OVERRIDE: Mutex<Option<Box<Spawner>>> = Mutex::new(None);

/// Tests only: replace the real process spawn with a recorder.
#[cfg(test)]
pub fn set_spawn_override(override_fn: Option<Box<Spawner>>) {
    *SPAWN_OVERRIDE.lock().unwrap() = override_fn;
}

/// Resolve one binary: `$RHYDESK_BIN_DIR/<name>` first, then `PATH`.
pub(crate) fn resolve_binary(name: &str) -> Result<PathBuf, FfiError> {
    if let Ok(dir) = std::env::var(BIN_DIR_VAR) {
        if !dir.is_empty() {
            let candidate = Path::new(&dir).join(name);
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            if dir.is_empty() {
                continue;
            }
            let candidate = Path::new(dir).join(name);
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err(FfiError::new(format!(
        "{name} not found: set {BIN_DIR_VAR} to the directory with the rhYdesk binaries"
    )))
}

fn is_executable(path: &Path) -> bool {
    path.is_file() && {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .map(|meta| meta.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

/// Spawn `program` with `args`, honouring the test override.
pub(crate) fn spawn(program: PathBuf, args: Vec<String>) -> Result<Child, FfiError> {
    if let Some(custom) = SPAWN_OVERRIDE.lock().unwrap().as_ref() {
        return custom(program, args).map_err(FfiError::new);
    }
    Command::new(program)
        .args(args)
        .spawn()
        .map_err(FfiError::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_prefers_the_bin_dir_then_path() {
        let _lock = super::ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("rhydesk-ffi-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("rhydesk-fake");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var(BIN_DIR_VAR, &dir);
        assert_eq!(resolve_binary("rhydesk-fake").unwrap(), program);
        std::env::remove_var(BIN_DIR_VAR);
        assert!(resolve_binary("rhydesk-fake").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
