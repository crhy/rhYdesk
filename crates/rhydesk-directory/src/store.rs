use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;

/// The format version written into every persisted file. Version 2 adds the
/// pinned static Noise X25519 key to every peer record; version 1 computer
/// lists are rejected so a stale list can never pair against an unpinned host.
pub(crate) const FORMAT_VERSION: u32 = 2;

/// The `access.json` format version written before `generation` existed (task
/// rd21). Grant entries are unchanged between it and version 2 — version 2
/// only adds the pinned static key to peer records — so a legacy access file
/// reads with generation 0 and is rewritten at the current version on the
/// next write. There is no legacy computer list or address book.
pub(crate) const LEGACY_ACCESS_VERSION: u32 = 1;

/// Whether an `access.json` version can be read: the current format or the
/// legacy one without generations. Any other version is unsupported.
pub(crate) fn access_version_supported(version: u32) -> bool {
    version == FORMAT_VERSION || version == LEGACY_ACCESS_VERSION
}

/// Persistence failures shared by the computer list and the access list.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("directory I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("directory file is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported directory format version {0}")]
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
        .unwrap_or_else(|| "directory".to_string());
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
