//! The local machine record: where this install keeps its identity and the
//! choices first run and the bottom strip make (display name, incoming
//! settings, theme, sign-in startup, connected notifications). Stored beside
//! the vault in the data directory as `machine.json`; nothing secret is ever
//! written here.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

use crate::FfiError;

/// The theme choice: follow the desktop, or a persistent manual override
/// (design 01: "Follow the system theme, with a persistent manual override").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    /// Parse a theme word from the UI; unknown words are the system theme.
    pub fn parse(word: &str) -> Self {
        match word {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    /// The word the UI round-trips.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// The persisted machine record (`machine.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MachineConfig {
    /// File format version; a different version refuses to load.
    pub version: u32,
    /// The display name asked at first run.
    pub display_name: String,
    /// Incoming connections start disabled (design 01, first run).
    pub incoming_enabled: bool,
    /// Whether the user switched incoming off by hand (task rn2): showing a
    /// code opens the way by itself unless the hand was that deliberate, in
    /// which case the share window asks once. A record written before the
    /// field existed has no field and loads as not-by-hand.
    #[serde(default)]
    pub incoming_off_by_user: bool,
    /// The theme choice.
    pub theme: ThemeChoice,
    /// The sign-in startup setting (issue #7): whether the host daemon is
    /// registered to start when the user signs in. `None` is the pre-setting
    /// state: the first status read reconciles it with what the OS mechanism
    /// actually does, so an upgrade keeps the user's effective choice
    /// (including an entry the OS has disabled) while a fresh install starts
    /// On, matching the packaging's autostart entry.
    #[serde(default)]
    pub startup_enabled: Option<bool>,
    /// Whether the host announces connected sessions on the desktop (task
    /// rd44): default On; a record written before the setting existed has no
    /// field and loads as On. The daemon reads this record itself.
    #[serde(default = "default_notify_connected")]
    pub notify_connected: bool,
}

fn default_notify_connected() -> bool {
    true
}

impl MachineConfig {
    /// The first-run record: a display name, incoming disabled, system theme,
    /// startup On - the packaging ships the daemon with autostart, so the
    /// setting preserves that behavior (issue #7) - and notifications On
    /// (task rd44).
    pub fn first_run(display_name: &str) -> Self {
        Self {
            version: FORMAT_VERSION,
            display_name: display_name.to_string(),
            incoming_enabled: false,
            incoming_off_by_user: false,
            theme: ThemeChoice::System,
            startup_enabled: Some(true),
            notify_connected: true,
        }
    }
}

/// The file format version of `machine.json`.
pub const FORMAT_VERSION: u32 = 1;

/// The file name of the machine record inside the data directory.
pub const MACHINE_FILE: &str = "machine.json";

static DATA_DIR_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Tests only: redirect the data directory to a throwaway path.
pub(crate) fn set_data_dir_override(path: Option<PathBuf>) {
    *DATA_DIR_OVERRIDE.lock().unwrap() = path;
}

/// The test/Android data-directory override, if one is set: the viewer log
/// resolves its directory through here too (task rd54), so a test that
/// redirects the data directory keeps its log in the throwaway directory.
pub(crate) fn data_dir_override() -> Option<PathBuf> {
    DATA_DIR_OVERRIDE.lock().unwrap().clone()
}

/// The data directory: the test override, else the daemon's XDG location.
/// On Android the app must pass its private directory at startup
/// (`set_android_data_dir`); there is no XDG or HOME there to fall back to.
///
/// This is also where the platform's secure store is installed (task rd29):
/// every vault read in this crate resolves its directory through here, so the
/// app seals the identity the same way the daemon and the CLI do. Installing is
/// idempotent and never replaces a sealer that is already there — Android's app
/// installs its own key store sealer in `set_android_data_dir`. A test override
/// returns before the install, so tests keep the plain-file backend.
pub(crate) fn data_dir() -> Result<PathBuf, FfiError> {
    if let Some(path) = DATA_DIR_OVERRIDE.lock().unwrap().clone() {
        return Ok(path);
    }
    rhydesk_identity::install_platform_sealer();
    #[cfg(target_os = "android")]
    {
        return Err(FfiError::new(
            "the app has not set its data directory yet; reinstall or restart it",
        ));
    }
    #[cfg(not(target_os = "android"))]
    {
        rhydesk_daemon::data_dir().map_err(FfiError::new)
    }
}

/// Read `machine.json`; `Ok(None)` when first run has not happened yet.
pub(crate) fn load_config(directory: &Path) -> Result<Option<MachineConfig>, FfiError> {
    let path = directory.join(MACHINE_FILE);
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(FfiError::new(error)),
    };
    let config: MachineConfig = serde_json::from_slice(&contents).map_err(FfiError::new)?;
    if config.version != FORMAT_VERSION {
        return Err(FfiError::new(format!(
            "machine.json version {} is not supported",
            config.version
        )));
    }
    Ok(Some(config))
}

/// Write `machine.json` atomically (temp file, then rename), 0600 like the
/// directory crate's writes.
pub(crate) fn save_config(directory: &Path, config: &MachineConfig) -> Result<(), FfiError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(directory).map_err(FfiError::new)?;
    let contents = serde_json::to_vec_pretty(config).map_err(FfiError::new)?;
    let temp = directory.join(format!("{MACHINE_FILE}.tmp"));
    fs::write(&temp, &contents).map_err(FfiError::new)?;
    set_owner_only(&temp)?;
    fs::rename(&temp, directory.join(MACHINE_FILE)).map_err(FfiError::new)?;
    Ok(())
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), FfiError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(FfiError::new)
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), FfiError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_json_round_trips_and_is_owner_only() {
        let dir = std::env::temp_dir().join(format!("rhydesk-ffi-machine-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let config = MachineConfig::first_run("Road laptop");
        assert_eq!(config.startup_enabled, Some(true));
        save_config(&dir, &config).unwrap();
        let loaded = load_config(&dir).unwrap().unwrap();
        assert_eq!(loaded.display_name, "Road laptop");
        assert!(!loaded.incoming_enabled);
        assert_eq!(loaded.theme, ThemeChoice::System);
        assert_eq!(loaded.startup_enabled, Some(true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(MACHINE_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pre_setting_record_loads_with_startup_unset() {
        // issue #7 migration: a machine.json written before the startup
        // setting existed has no `startup_enabled` field; it must still load
        // (the setting reconciles with the OS on the first status read) and
        // the version stays 1 - the optional field does not change the shape.
        let dir =
            std::env::temp_dir().join(format!("rhydesk-ffi-machine-legacy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        let loaded = load_config(&dir).unwrap().unwrap();
        assert_eq!(loaded.startup_enabled, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_record_without_the_notify_setting_loads_with_notifications_on() {
        // task rd44: the setting defaults On. A machine.json written before
        // the setting existed has no field and must still load, as On.
        let dir =
            std::env::temp_dir().join(format!("rhydesk-ffi-machine-notify-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":1,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        let loaded = load_config(&dir).unwrap().unwrap();
        assert!(loaded.notify_connected);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_wrong_version_refuses_to_load() {
        let dir =
            std::env::temp_dir().join(format!("rhydesk-ffi-machine-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MACHINE_FILE),
            br#"{"version":99,"display_name":"x","incoming_enabled":false,"theme":"system"}"#,
        )
        .unwrap();
        assert!(load_config(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn theme_words_round_trip() {
        assert_eq!(ThemeChoice::parse("light"), ThemeChoice::Light);
        assert_eq!(ThemeChoice::parse("dark"), ThemeChoice::Dark);
        assert_eq!(ThemeChoice::parse("nonsense"), ThemeChoice::System);
        assert_eq!(ThemeChoice::Dark.as_str(), "dark");
    }
}
