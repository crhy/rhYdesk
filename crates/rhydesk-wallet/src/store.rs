use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;

/// The format version written into every persisted file.
pub(crate) const FORMAT_VERSION: u32 = 1;

/// Persistence failures for wallet files.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("wallet I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("wallet file is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported wallet format version {0}")]
    UnsupportedVersion(u32),
}

/// Write `contents` to `path` atomically: a temp file in the same directory
/// with mode 0600 is written and synced, then renamed over the target. The
/// parent directory is created if needed (mode 0700).
pub(crate) fn write_json(path: &Path, contents: &impl Serialize) -> Result<(), StoreError> {
    let directory = parent_directory(path);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(directory)?;

    let json = serde_json::to_vec_pretty(contents)?;
    let temp_path = temp_path(path);
    if let Err(error) = write_temp(&temp_path, &json) {
        let _ = fs::remove_file(&temp_path);
        return Err(StoreError::Io(error));
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(StoreError::Io(error));
    }
    Ok(())
}

/// Read `path` as JSON. A missing file is `Ok(None)` (first run); corrupt or
/// wrong-shaped files are errors - nothing is silently reset or regenerated.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Io(error)),
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn temp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wallet".to_string());
    parent_directory(path).join(format!(
        ".{file_name}.tmp.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn write_temp(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}
