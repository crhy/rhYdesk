use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use thiserror::Error;
use zeroize::Zeroize;

use crate::identity::Identity;

/// Seals the vault bytes before they are written and unseals them after
/// they are read (design section 03: "Keep private material in the OS key
/// store or a locally encrypted vault").
///
/// The plain-file backend leaves this unset: the secret sits in a 0600 file
/// inside the app's own data directory. Android installs an OS key store
/// sealer (task rd27) so the stored secret is never readable without the
/// key store's non-exportable key. Implementations must not log or copy the
/// plaintext.
pub trait Sealer: Send + Sync {
    /// Seal the exact vault bytes; the result replaces the file contents.
    fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, VaultError>;
    /// Unseal the file contents back to the exact vault bytes.
    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError>;
}

static SEALER: OnceLock<Mutex<Option<Arc<dyn Sealer>>>> = OnceLock::new();

fn sealer_slot() -> &'static Mutex<Option<Arc<dyn Sealer>>> {
    SEALER.get_or_init(|| Mutex::new(None))
}

/// Install the sealer every vault uses, or `None` for the plain-file backend.
/// The Android app installs its key store sealer at startup; tests install a
/// fake and reset it afterwards.
pub fn set_sealer(sealer: Option<Arc<dyn Sealer>>) {
    *sealer_slot().lock().unwrap() = sealer;
}

/// The installed sealer, if any.
pub fn active_sealer() -> Option<Arc<dyn Sealer>> {
    sealer_slot().lock().unwrap().clone()
}

/// Make `directory` a private home for secrets - the check TailRemote makes on
/// its settings directory (`tr_settings.c` `verify_or_repair_parent_dir`):
/// create it with mode 0700 when missing (`create` true), repair a directory
/// that carries group or other bits back to 0700, and refuse one owned by
/// another user, whose owner could swap the file between writes. On non-Unix
/// targets the directory is simply created; the platform matrix carries no
/// permission model there.
pub fn ensure_private_dir(directory: &Path, create: bool) -> Result<(), VaultError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(directory) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(VaultError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{} is not a directory", directory.display()),
                    )));
                }
                let c_path = std::ffi::CString::new(directory.as_os_str().as_bytes())
                    .map_err(|_| {
                        VaultError::Io(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "directory path contains a NUL byte",
                        ))
                    })?;
                let mut info: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::stat(c_path.as_ptr(), &mut info) } != 0 {
                    return Err(VaultError::Io(io::Error::last_os_error()));
                }
                let owner = unsafe { libc::getuid() };
                if info.st_uid != owner {
                    return Err(VaultError::Io(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is owned by another user", directory.display()),
                    )));
                }
                if meta.permissions().mode() & 0o777 != 0o700 {
                    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(());
                }
                let mut builder = fs::DirBuilder::new();
                builder.recursive(true);
                builder.mode(0o700);
                builder.create(directory).map_err(VaultError::Io)
            }
            Err(error) => Err(VaultError::Io(error)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = create;
        if !directory.exists() {
            fs::DirBuilder::new().recursive(true).create(directory)?;
        }
        Ok(())
    }
}

/// File name of the stored identity inside the vault directory.
const VAULT_FILE_NAME: &str = "identity.bin";

/// Format version of the stored identity file. Version 2 stores the
/// Ed25519 secret beside the Noise static secret; version 1 files (identity
/// only) are rejected so an install re-initializes instead of pairing with a
/// host key it cannot reproduce.
const VAULT_FORMAT_VERSION: u8 = 2;

/// Length of the Ed25519 secret key.
const SECRET_LEN: usize = 32;

/// Length of the Noise static X25519 secret key.
const STATIC_SECRET_LEN: usize = 32;

/// Total file length: version byte + Ed25519 secret + static secret.
const FILE_LEN: usize = 1 + SECRET_LEN + STATIC_SECRET_LEN;

/// Plain-file backend for the install identity.
///
/// The file holds the Ed25519 secret and the Noise static secret side by side
/// (format version 2). It is written atomically (temp file in the same
/// directory, then rename) with mode 0600 and a leading format version byte.
/// Corrupt, truncated or wrong-version files are errors; the vault never
/// silently regenerates an identity.
///
/// `secure_storage()` is `false` for the plain-file backend: the design
/// disables persistent unattended access without secure storage. Android
/// installs an OS key store [`Sealer`] (task rd27), which makes the stored
/// secret unreadable without the key store's non-exportable key.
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
    #[error("secure storage failed: {0}")]
    SecureStorage(String),
}

impl Vault {
    /// A vault rooted at `directory`; the identity file lives inside it.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// True when a sealer is installed (the OS key store backend); false for
    /// the plain-file backend (design section 03).
    pub fn secure_storage(&self) -> bool {
        active_sealer().is_some()
    }

    /// Path of the identity file inside the vault directory.
    pub fn path(&self) -> PathBuf {
        self.directory.join(VAULT_FILE_NAME)
    }

    /// Store the identity and its Noise static secret, creating the directory
    /// if needed. Atomic: a temp file with mode 0600 is written and renamed
    /// over the target.
    pub fn save(
        &self,
        identity: &Identity,
        static_secret: &[u8; STATIC_SECRET_LEN],
    ) -> Result<(), VaultError> {
        // Restrictive permissions are a Unix guarantee; on other targets the
        // store is unsupported (the platform matrix), so the directory is simply
        // created. A directory that already exists is repaired to 0700 (task tr3).
        ensure_private_dir(&self.directory, true)?;

        let mut secret = identity.secret_bytes();
        let mut contents = Vec::with_capacity(FILE_LEN);
        contents.push(VAULT_FORMAT_VERSION);
        contents.extend_from_slice(&secret);
        contents.extend_from_slice(static_secret);
        secret.zeroize();

        // With a sealer installed the file never holds the plain bytes: the
        // seal runs before the write, and the plaintext buffer is zeroized
        // before it is dropped.
        if let Some(sealer) = active_sealer() {
            let sealed = sealer.seal(&contents).inspect_err(|_| contents.zeroize())?;
            contents.zeroize();
            contents = sealed;
        }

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

    /// Load the stored identity and its Noise static secret. Corrupt,
    /// truncated or wrong-version files are errors; nothing is regenerated or
    /// rewritten. The version byte is checked before the length, so a version
    /// 1 file reports its version rather than a length mismatch.
    pub fn load(&self) -> Result<(Identity, [u8; STATIC_SECRET_LEN]), VaultError> {
        // A directory loosened after the save is private again before the
        // secret is read (task tr3); a missing directory is left to the read,
        // which reports [`VaultError::Missing`].
        ensure_private_dir(&self.directory, false)?;
        let mut contents = match fs::read(self.path()) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VaultError::Missing);
            }
            Err(error) => return Err(VaultError::Io(error)),
        };
        // With a sealer installed the file holds sealed bytes; unsealing runs
        // before the version and length checks, so a plain file left over from
        // before the sealer was installed is refused, never read as plain.
        if let Some(sealer) = active_sealer() {
            let unsealed = sealer
                .unseal(&contents)
                .inspect_err(|_| contents.zeroize())?;
            contents.zeroize();
            contents = unsealed;
        }
        if contents.is_empty() {
            contents.zeroize();
            return Err(VaultError::UnexpectedLength(0));
        }
        if contents[0] != VAULT_FORMAT_VERSION {
            let version = contents[0];
            contents.zeroize();
            return Err(VaultError::UnsupportedVersion(version));
        }
        if contents.len() != FILE_LEN {
            let actual_length = contents.len();
            contents.zeroize();
            return Err(VaultError::UnexpectedLength(actual_length));
        }
        let mut secret: [u8; SECRET_LEN] = contents[1..1 + SECRET_LEN]
            .try_into()
            .map_err(|_| VaultError::UnexpectedLength(contents.len()))?;
        let static_secret: [u8; STATIC_SECRET_LEN] = contents[1 + SECRET_LEN..]
            .try_into()
            .map_err(|_| VaultError::UnexpectedLength(contents.len()))?;
        contents.zeroize();
        let identity = Identity::from_secret_bytes(&secret);
        secret.zeroize();
        Ok((identity, static_secret))
    }

    fn write_temp(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Restrictive permissions are a Unix guarantee; on other targets the
        // store is unsupported (the platform matrix).
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(path)?;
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

    /// Serializes every vault test: the sealer is global state, so a test
    /// that installs one must not run beside tests that read or write a
    /// vault without it.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// An obviously fake sealer for the wiring tests: a marker prefix and
    /// reversed bytes. Not crypto — it only proves the seam is applied.
    struct FakeSealer;

    impl Sealer for FakeSealer {
        fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, VaultError> {
            let mut sealed = b"RHYDESK-SEAL-V1".to_vec();
            sealed.extend_from_slice(
                contents
                    .iter()
                    .rev()
                    .copied()
                    .collect::<Vec<u8>>()
                    .as_slice(),
            );
            Ok(sealed)
        }
        fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
            let prefix = b"RHYDESK-SEAL-V1";
            if !sealed.starts_with(prefix) {
                return Err(VaultError::SecureStorage(
                    "the file is not sealed".to_string(),
                ));
            }
            Ok(sealed[prefix.len()..].iter().rev().copied().collect())
        }
    }

    /// A sealer that always fails, for the error path.
    struct BrokenSealer;

    impl Sealer for BrokenSealer {
        fn seal(&self, _contents: &[u8]) -> Result<Vec<u8>, VaultError> {
            Err(VaultError::SecureStorage(
                "the key store is locked".to_string(),
            ))
        }
        fn unseal(&self, _sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
            Err(VaultError::SecureStorage(
                "the key store is locked".to_string(),
            ))
        }
    }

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
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("stable");
        let vault = Vault::new(&dir);
        let identity = Identity::generate();
        let device_id = *identity.device_id();
        let message = b"stable across save and load";
        let signature = identity.sign(message);
        let static_secret = [0x5a; STATIC_SECRET_LEN];

        vault.save(&identity, &static_secret).unwrap();
        let (loaded, loaded_static) = vault.load().unwrap();

        assert_eq!(loaded.device_id(), &device_id);
        assert_eq!(loaded.public_key(), identity.public_key());
        assert!(Identity::verify(&loaded.public_key(), message, &signature));
        assert_eq!(loaded_static, static_secret);
        cleanup(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn vault_file_mode_is_0600() {
        let _lock = TEST_LOCK.lock().unwrap();
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_vault_dir("mode");
        let vault = Vault::new(&dir);
        vault
            .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
            .unwrap();

        let metadata = fs::metadata(vault.path()).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        cleanup(&dir);
    }

    /// Task tr3: the vault directory is a secret store's home, so a directory
    /// that already exists with group/other bits is repaired to 0700 on save
    /// (TailRemote does the same to its settings directory, tr_settings.c
    /// verify_or_repair_parent_dir). The file mode alone is not enough: a 0755
    /// directory lists the vault's name and hands a foreign owner a swap vector.
    #[cfg(unix)]
    #[test]
    fn vault_directory_is_repaired_to_0700_on_save() {
        let _lock = TEST_LOCK.lock().unwrap();
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_vault_dir("dir-mode");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let vault = Vault::new(&dir);
        vault
            .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
            .unwrap();

        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "save repairs a loose vault directory to 0700");
        cleanup(&dir);
    }

    /// Task tr3: loading repairs the directory too - a directory loosened
    /// after the save is private again before the secret is read.
    #[cfg(unix)]
    #[test]
    fn vault_directory_is_repaired_to_0700_on_load() {
        let _lock = TEST_LOCK.lock().unwrap();
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_vault_dir("dir-mode-load");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let vault = Vault::new(&dir);
        vault
            .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
            .unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();

        let (_loaded, _static) = vault.load().unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "load repairs a loosened vault directory");
        cleanup(&dir);
    }

    #[test]
    fn vault_save_leaves_only_the_identity_file() {
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("atomic");
        let vault = Vault::new(&dir);
        vault
            .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
            .unwrap();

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
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("corrupt");
        let vault = Vault::new(&dir);

        // Truncated file: the version byte is valid, so the length check fires.
        fs::write(vault.path(), [VAULT_FORMAT_VERSION]).unwrap();
        assert!(matches!(vault.load(), Err(VaultError::UnexpectedLength(1))));

        // A version 1 file reports its version, not a length mismatch: the
        // install must re-initialize rather than pair without a static key.
        let mut v1 = vec![1u8];
        v1.extend_from_slice(&[0u8; SECRET_LEN]);
        fs::write(vault.path(), &v1).unwrap();
        assert!(matches!(
            vault.load(),
            Err(VaultError::UnsupportedVersion(1))
        ));

        // Wrong version byte.
        let mut wrong_version = vec![VAULT_FORMAT_VERSION + 1];
        wrong_version.extend_from_slice(&[0u8; FILE_LEN - 1]);
        fs::write(vault.path(), &wrong_version).unwrap();
        assert!(matches!(
            vault.load(),
            Err(VaultError::UnsupportedVersion(3))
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
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("missing");
        let vault = Vault::new(&dir);
        assert!(matches!(vault.load(), Err(VaultError::Missing)));
        cleanup(&dir);
    }

    #[test]
    fn vault_reports_secure_storage_false() {
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("secure");
        let vault = Vault::new(&dir);
        assert!(!vault.secure_storage());
        cleanup(&dir);
    }

    /// Design section 03: "Keep private material in the OS key store or a
    /// locally encrypted vault." The installed sealer is applied on save and
    /// load; the file never holds the plain bytes.
    #[test]
    fn an_installed_sealer_seals_the_vault_file_and_load_unseals_it() {
        let _lock = TEST_LOCK.lock().unwrap();
        set_sealer(Some(Arc::new(FakeSealer)));
        let dir = temp_vault_dir("sealed");
        let vault = Vault::new(&dir);
        let identity = Identity::generate();
        let static_secret = [0x5a; STATIC_SECRET_LEN];

        vault.save(&identity, &static_secret).unwrap();

        let on_disk = fs::read(vault.path()).unwrap();
        assert!(on_disk.starts_with(b"RHYDESK-SEAL-V1"));
        // The plain format version byte is not the first byte of the file.
        assert_ne!(on_disk[0], VAULT_FORMAT_VERSION);

        let (loaded, loaded_static) = vault.load().unwrap();
        assert_eq!(loaded.device_id(), identity.device_id());
        assert_eq!(loaded_static, static_secret);

        assert!(vault.secure_storage());
        set_sealer(None);
        cleanup(&dir);
    }

    /// A plain file left over from before the sealer was installed is
    /// refused, never read as plain: the unseal fails first.
    #[test]
    fn a_plain_vault_file_is_refused_when_a_sealer_is_installed() {
        let _lock = TEST_LOCK.lock().unwrap();
        let dir = temp_vault_dir("plain-refused");
        // Write a plain vault with no sealer, then install one.
        {
            let vault = Vault::new(&dir);
            vault
                .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
                .unwrap();
        }
        set_sealer(Some(Arc::new(FakeSealer)));
        let vault = Vault::new(&dir);
        assert!(matches!(vault.load(), Err(VaultError::SecureStorage(_))));
        set_sealer(None);
        cleanup(&dir);
    }

    /// A sealer that fails surfaces its error; nothing is written or
    /// regenerated.
    #[test]
    fn a_failing_sealer_surfaces_as_a_secure_storage_error() {
        let _lock = TEST_LOCK.lock().unwrap();
        set_sealer(Some(Arc::new(BrokenSealer)));
        let dir = temp_vault_dir("broken");
        let vault = Vault::new(&dir);
        assert!(matches!(
            vault.save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN]),
            Err(VaultError::SecureStorage(_))
        ));
        assert!(matches!(vault.load(), Err(VaultError::Missing)));
        set_sealer(None);
        cleanup(&dir);
    }

    /// The production entry points install the platform sealer, and installing
    /// never clobbers a sealer that is already there: the app's key store and a
    /// test's fake both keep the slot. Repeating the call is safe.
    #[test]
    fn the_platform_sealer_never_clobbers_an_installed_sealer() {
        let _lock = TEST_LOCK.lock().unwrap();
        set_sealer(Some(Arc::new(FakeSealer)));
        crate::install_platform_sealer();
        crate::install_platform_sealer();

        let dir = temp_vault_dir("install");
        let vault = Vault::new(&dir);
        vault
            .save(&Identity::generate(), &[0x5a; STATIC_SECRET_LEN])
            .unwrap();
        // Still the fake: the file carries its marker.
        assert!(fs::read(vault.path())
            .unwrap()
            .starts_with(b"RHYDESK-SEAL-V1"));

        set_sealer(None);
        crate::install_platform_sealer();
        #[cfg(target_os = "windows")]
        assert!(active_sealer().is_some());
        #[cfg(not(target_os = "windows"))]
        assert!(active_sealer().is_none());
        set_sealer(None);
        cleanup(&dir);
    }
}
