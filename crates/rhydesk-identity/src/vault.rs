use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use thiserror::Error;
use zeroize::Zeroize;

use crate::identity::Identity;

/// File name of the stored identity inside the vault directory.
const VAULT_FILE_NAME: &str = "identity.bin";

/// Format version of the stored identity file.
const VAULT_FORMAT_VERSION: u8 = 1;

/// Length of the Ed25519 secret key.
const SECRET_LEN: usize = 32;

/// Total file length: version byte + secret key.
const FILE_LEN: usize = 1 + SECRET_LEN;

/// Plain-file backend for the install identity.
///
/// The identity file is written atomically (temp file in the same directory,
/// then rename) with mode 0600 and a leading format version byte. Corrupt,
/// truncated or wrong-version files are errors; the vault never silently
/// regenerates an identity.
///
/// `secure_storage()` is `false` for this backend: the design disables
/// persistent unattended access without secure storage, and an OS key store
/// backend comes later.
pub struct Vault {
    directory: PathBuf,
}

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("vault I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("no identity stored in the vault")]
    Missing,
    #[error("unsupported vault format version {0}")]
    UnsupportedVersion(u8),
    #[error("vault file has unexpected length {0}, expected {FILE_LEN} bytes")]
    UnexpectedLength(usize),
}

impl Vault {
    /// A vault rooted at `directory`; the identity file lives inside it.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// False for the plain-file backend (design section 03).
    pub fn secure_storage(&self) -> bool {
        false
    }

    /// Path of the identity file inside the vault directory.
    pub fn path(&self) -> PathBuf {
        self.directory.join(VAULT_FILE_NAME)
    }

    /// Store the identity, creating the directory if needed. Atomic: a temp
    /// file with mode 0600 is written and renamed over the target.
    pub fn save(&self, identity: &Identity) -> Result<(), VaultError> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.directory)?;

        let mut secret = identity.secret_bytes();
        let mut contents = Vec::with_capacity(FILE_LEN);
        contents.push(VAULT_FORMAT_VERSION);
        contents.extend_from_slice(&secret);
        secret.zeroize();

        let temp_path = self.temp_path();
        let result = self.write_temp(&temp_path, &contents);
        contents.zeroize();
        if let Err(error) = result {
            let _ = fs::remove_file(&temp_path);
            return Err(VaultError::Io(error));
        }
        if let Err(error) = fs::rename(&temp_path, self.path()) {
            let _ = fs::remove_file(&temp_path);
            return Err(VaultError::Io(error));
        }
        Ok(())
    }

    /// Load the stored identity. Corrupt, truncated or wrong-version files
    /// are errors; nothing is regenerated or rewritten.
    pub fn load(&self) -> Result<Identity, VaultError> {
        let mut contents = match fs::read(self.path()) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VaultError::Missing);
            }
            Err(error) => return Err(VaultError::Io(error)),
        };
        if contents.len() != FILE_LEN {
            let actual_length = contents.len();
            contents.zeroize();
            return Err(VaultError::UnexpectedLength(actual_length));
        }
        if contents[0] != VAULT_FORMAT_VERSION {
            let version = contents[0];
            contents.zeroize();
            return Err(VaultError::UnsupportedVersion(version));
        }
        let mut secret: [u8; SECRET_LEN] = contents[1..]
            .try_into()
            .map_err(|_| VaultError::UnexpectedLength(contents.len()))?;
        contents.zeroize();
        let identity = Identity::from_secret_bytes(&secret);
        secret.zeroize();
        Ok(identity)
    }

    fn write_temp(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    }

    fn temp_path(&self) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        self.directory.join(format!(
            ".{VAULT_FILE_NAME}.tmp.{}.{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_vault_dir(test_name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-identity-{test_name}-{}-{}",
            std::process::id(),
            DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn device_id_is_stable_across_save_and_load() {
        let dir = temp_vault_dir("stable");
        let vault = Vault::new(&dir);
        let identity = Identity::generate();
        let device_id = *identity.device_id();
        let message = b"stable across save and load";
        let signature = identity.sign(message);

        vault.save(&identity).unwrap();
        let loaded = vault.load().unwrap();

        assert_eq!(loaded.device_id(), &device_id);
        assert_eq!(loaded.public_key(), identity.public_key());
        assert!(Identity::verify(&loaded.public_key(), message, &signature));
        cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn vault_file_mode_is_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_vault_dir("mode");
        let vault = Vault::new(&dir);
        vault.save(&Identity::generate()).unwrap();

        let metadata = fs::metadata(vault.path()).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        cleanup(&dir);
    }

    #[test]
    fn vault_save_leaves_only_the_identity_file() {
        let dir = temp_vault_dir("atomic");
        let vault = Vault::new(&dir);
        vault.save(&Identity::generate()).unwrap();

        let mut entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries, vec![VAULT_FILE_NAME.to_string()]);
        cleanup(&dir);
    }

    #[test]
    fn corrupt_vault_file_is_an_error() {
        let dir = temp_vault_dir("corrupt");
        let vault = Vault::new(&dir);

        // Truncated file.
        fs::write(vault.path(), [VAULT_FORMAT_VERSION]).unwrap();
        assert!(matches!(vault.load(), Err(VaultError::UnexpectedLength(1))));

        // Wrong version byte.
        let mut wrong_version = vec![VAULT_FORMAT_VERSION + 1];
        wrong_version.extend_from_slice(&[0u8; SECRET_LEN]);
        fs::write(vault.path(), &wrong_version).unwrap();
        assert!(matches!(
            vault.load(),
            Err(VaultError::UnsupportedVersion(2))
        ));

        // Garbage of the right shape but unknown version.
        fs::write(vault.path(), vec![0xff; FILE_LEN]).unwrap();
        assert!(matches!(
            vault.load(),
            Err(VaultError::UnsupportedVersion(0xff))
        ));

        // The vault never regenerates or rewrites the file.
        let contents = fs::read(vault.path()).unwrap();
        assert_eq!(contents, vec![0xff; FILE_LEN]);
        cleanup(&dir);
    }

    #[test]
    fn missing_vault_file_is_an_error() {
        let dir = temp_vault_dir("missing");
        let vault = Vault::new(&dir);
        assert!(matches!(vault.load(), Err(VaultError::Missing)));
        cleanup(&dir);
    }

    #[test]
    fn vault_reports_secure_storage_false() {
        let dir = temp_vault_dir("secure");
        let vault = Vault::new(&dir);
        assert!(!vault.secure_storage());
        cleanup(&dir);
    }
}
