//! The sign-in startup setting (issue #7): whether the host daemon starts when
//! the user signs in. The preference lives in the machine record
//! (`machine.json`, `startup_enabled`); the platform mechanism is what the
//! setting drives — the XDG autostart entry `rhydeskd.desktop` on Spaced
//! Linux, where the sysvinit script is the separate boot service (never
//! enabled by this toggle, never named as systemd), and the user's HKCU Run
//! entry on Windows. The toggle only writes the registration and reads it
//! back before reporting success: it never spawns or stops the daemon, so
//! manual daemon control stays untouched, and the one shared desktop-entry
//! identity means a legacy and a new registration can never launch twice.

use flutter_rust_bridge::frb;

use crate::FfiError;

#[cfg(not(target_os = "android"))]
use crate::machine;
#[cfg(not(target_os = "android"))]
use crate::spawn;

#[cfg(not(target_os = "android"))]
use std::path::Path;
#[cfg(all(unix, not(target_os = "android")))]
use std::path::PathBuf;
#[cfg(all(unix, not(target_os = "android")))]
use std::sync::Mutex;

/// The one desktop-entry identity: the package installs the global entry, the
/// user override and the portable entry all carry this file name, so no
/// desktop session can launch the daemon twice from rhYdesk.
#[cfg(all(unix, not(target_os = "android")))]
const AUTOSTART_FILE: &str = "rhydeskd.desktop";

/// The Windows Run value name rhYdesk owns (never any other entry).
#[cfg(target_os = "windows")]
const WINDOWS_RUN_VALUE: &str = "rhYdesk";

/// The mechanism words the status reports.
#[cfg(all(unix, not(target_os = "android")))]
const MECH_XDG: &str = "xdg-autostart";
#[cfg(target_os = "windows")]
const MECH_WINDOWS_RUN: &str = "windows-run";

/// The user-override body that keeps an inherited global entry from
/// launching: deleting the override would re-enable the global entry, so
/// disabling writes this and enabling deletes it again.
#[cfg(all(unix, not(target_os = "android")))]
const HIDDEN_OVERRIDE: &str = "[Desktop Entry]\nType=Application\nHidden=true\n";

/// The boot-service note: the sysvinit service is a separate, optional boot
/// start. When its run-level links exist the host starts before anyone signs
/// in too, and the two daemons compete for the port. Spaced Linux is
/// sysvinit-only: the note names `update-rc.d` and never systemd.
#[cfg(all(unix, not(target_os = "android")))]
const BOOT_SERVICE_NOTE: &str = "The rhydeskd boot service is enabled, so the host \
 also starts before anyone signs in, and the two can compete for port 21001. Resolve \
 it with 'update-rc.d rhydeskd remove' to keep only the sign-in start.";

/// The Windows notes: the OS approval state rhYdesk reads but never writes.
#[cfg(target_os = "windows")]
const ADMIN_DISABLED_NOTE: &str = "Windows has this startup item disabled (Startup \
 settings or an administrator); enable rhYdesk under Settings > Apps > Startup.";
#[cfg(target_os = "windows")]
const APPROVAL_UNKNOWN_NOTE: &str = "Windows keeps a per-app startup approval that \
 rhYdesk never modifies; if the host does not start at sign-in, check Settings > \
 Apps > Startup.";

/// The sign-in startup registration as the UI shows it (issue #7): the
/// effective setting, the registration that was read back, the mechanism word
/// and a limitation note when there is one to show.
#[derive(Clone, Debug)]
pub struct StartupStatus {
    /// Whether the platform starts the host when the user signs in.
    pub enabled: bool,
    /// True once the platform's registration has been read back.
    pub registered: bool,
    /// The mechanism word: "xdg-autostart" or "windows-run".
    pub mechanism: String,
    /// A limitation or resolution hint, when there is one to show.
    pub note: Option<String>,
}

/// The autostart directories the Linux mechanism reads and writes, so the
/// tests run against throwaway directories and never touch the real install.
#[cfg(all(unix, not(target_os = "android")))]
#[derive(Clone)]
struct XdgPaths {
    /// The user's autostart directory (XDG config home plus `/autostart`).
    user_autostart: PathBuf,
    /// The distribution-wide autostart directory the package installs into.
    global_autostart: PathBuf,
    /// `/etc`, where the sysvinit run-level links live.
    etc: PathBuf,
}

#[cfg(all(unix, not(target_os = "android")))]
impl XdgPaths {
    /// The real directories: the XDG config home (or `$HOME/.config`) and
    /// `/etc`.
    fn from_system() -> Self {
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join(".config")
            });
        Self {
            user_autostart: config_home.join("autostart"),
            global_autostart: PathBuf::from("/etc/xdg/autostart"),
            etc: PathBuf::from("/etc"),
        }
    }
}

#[cfg(all(unix, not(target_os = "android")))]
static XDG_OVERRIDE: Mutex<Option<XdgPaths>> = Mutex::new(None);

/// Tests only: point the Linux mechanism at throwaway directories.
#[cfg(all(test, unix, not(target_os = "android")))]
fn set_xdg_override(paths: Option<XdgPaths>) {
    *XDG_OVERRIDE.lock().unwrap() = paths;
}

#[cfg(all(unix, not(target_os = "android")))]
fn startup_env() -> XdgPaths {
    if let Some(paths) = XDG_OVERRIDE.lock().unwrap().clone() {
        return paths;
    }
    XdgPaths::from_system()
}

/// The platform mechanism's state: the registration that exists, whether it
/// actually starts the host at sign-in, and the limitation note.
#[cfg(not(target_os = "android"))]
struct PlatformState {
    /// True once the platform's registration has been read back.
    registered: bool,
    /// Whether the platform starts the host at sign-in.
    effective: bool,
    /// The limitation or resolution note, when there is one.
    note: Option<String>,
}

#[cfg(all(unix, not(target_os = "android")))]
fn platform_state() -> Result<PlatformState, FfiError> {
    let env = startup_env();
    let registered = xdg_registered_in(&env);
    Ok(PlatformState {
        registered,
        effective: registered,
        note: sysvinit_note_with(&env.etc),
    })
}

#[cfg(all(unix, not(target_os = "android")))]
fn mechanism_word() -> &'static str {
    MECH_XDG
}

#[cfg(all(unix, not(target_os = "android")))]
fn apply_platform(enabled: bool) -> Result<(), FfiError> {
    xdg_apply_in(&startup_env(), enabled)
}

#[cfg(target_os = "windows")]
fn platform_state() -> Result<PlatformState, FfiError> {
    let registered = windows::run_registered();
    // The OS approval state is read but never written: rhYdesk owns only its
    // own Run entry.
    let approved = windows::approved_state();
    let note = match approved {
        Some(false) => Some(ADMIN_DISABLED_NOTE.to_string()),
        Some(true) => None,
        None if registered => Some(APPROVAL_UNKNOWN_NOTE.to_string()),
        None => None,
    };
    Ok(PlatformState {
        registered,
        effective: registered && approved.unwrap_or(true),
        note,
    })
}

#[cfg(target_os = "windows")]
fn mechanism_word() -> &'static str {
    MECH_WINDOWS_RUN
}

#[cfg(target_os = "windows")]
fn apply_platform(enabled: bool) -> Result<(), FfiError> {
    if enabled {
        let daemon = spawn::resolve_binary("rhydeskd")?;
        let command = windows_run_value(&daemon)?;
        windows::set_run_value(&command)
    } else {
        windows::delete_run_value()
    }
}

/// The sign-in startup registration, reconciled with the machine record: an
/// upgrade keeps the effective choice (including an entry the OS has
/// disabled), and a change made outside the app is adopted, never silently
/// reversed.
#[frb(sync)]
pub fn startup_status() -> Result<StartupStatus, FfiError> {
    #[cfg(target_os = "android")]
    {
        // The phone runs the host inside the app: there is no sign-in
        // mechanism to register, and the status stays neutral so the app's
        // reload never surfaces an error on the phone.
        Ok(StartupStatus {
            enabled: false,
            registered: false,
            mechanism: "none".to_string(),
            note: None,
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        startup_status_in(&machine::data_dir()?)
    }
}

/// Set the sign-in startup preference: the platform mechanism is updated
/// (idempotently, without touching the daemon process) and read back before
/// success is reported; the record follows.
#[frb(sync)]
pub fn set_startup_enabled(enabled: bool) -> Result<StartupStatus, FfiError> {
    #[cfg(target_os = "android")]
    {
        let _ = enabled;
        Err(FfiError::new(
            "sign-in startup is a desktop setting; the phone runs the host inside the app",
        ))
    }
    #[cfg(not(target_os = "android"))]
    {
        set_startup_enabled_in(&machine::data_dir()?, enabled)
    }
}

/// The status against an explicit data directory (tests).
#[cfg(not(target_os = "android"))]
pub(crate) fn startup_status_in(dir: &Path) -> Result<StartupStatus, FfiError> {
    let state = platform_state()?;
    match machine::load_config(dir)? {
        None => {
            // Before first run there is no preference yet; the registration
            // is still reported as found.
            Ok(StartupStatus {
                enabled: false,
                registered: state.registered,
                mechanism: mechanism_word().to_string(),
                note: state.note,
            })
        }
        Some(mut config) => {
            if config.startup_enabled != Some(state.effective) {
                config.startup_enabled = Some(state.effective);
                machine::save_config(dir, &config)?;
            }
            Ok(StartupStatus {
                enabled: state.effective,
                registered: state.registered,
                mechanism: mechanism_word().to_string(),
                note: state.note,
            })
        }
    }
}

/// The toggle against an explicit data directory (tests).
#[cfg(not(target_os = "android"))]
pub(crate) fn set_startup_enabled_in(dir: &Path, enabled: bool) -> Result<StartupStatus, FfiError> {
    let mut config = machine::load_config(dir)?
        .ok_or_else(|| FfiError::new("complete first run before changing settings"))?;
    apply_platform(enabled)?;
    // The registration is read back before success is reported (issue #7).
    let state = platform_state()?;
    if state.registered != enabled {
        return Err(FfiError::new(format!(
            "startup could not be updated: the {} registration still reads {}",
            mechanism_word(),
            if state.registered {
                "enabled"
            } else {
                "disabled"
            }
        )));
    }
    config.startup_enabled = Some(enabled);
    machine::save_config(dir, &config)?;
    Ok(StartupStatus {
        enabled: state.effective,
        registered: state.registered,
        mechanism: mechanism_word().to_string(),
        note: state.note,
    })
}

/// Whether the XDG mechanism currently launches the daemon at sign-in: the
/// user entry decides when it exists (a `Hidden=true` override disables), and
/// otherwise the global entry the package installed decides.
#[cfg(all(unix, not(target_os = "android")))]
fn xdg_registered_in(env: &XdgPaths) -> bool {
    let user = env.user_autostart.join(AUTOSTART_FILE);
    match std::fs::metadata(&user) {
        Ok(meta) if meta.is_file() => !contains_hidden_true(&user),
        _ => env.global_autostart.join(AUTOSTART_FILE).is_file(),
    }
}

/// Make the XDG mechanism launch (or not launch) the daemon at sign-in,
/// idempotently. With the global entry installed, disabling writes the
/// `Hidden=true` user override and enabling deletes it again — deleting the
/// override would re-enable the global entry, so the override is the only
/// honest way to disable an inherited entry. A portable install has no global
/// entry: enabling writes the user entry pointing at the resolved daemon, and
/// disabling removes it.
#[cfg(all(unix, not(target_os = "android")))]
fn xdg_apply_in(env: &XdgPaths, enabled: bool) -> Result<(), FfiError> {
    let user = env.user_autostart.join(AUTOSTART_FILE);
    let global = env.global_autostart.join(AUTOSTART_FILE);
    if enabled {
        if global.is_file() {
            if user.is_file() {
                std::fs::remove_file(&user).map_err(FfiError::new)?;
            }
            return Ok(());
        }
        if user.is_file() && !contains_hidden_true(&user) {
            return Ok(());
        }
        let daemon = spawn::resolve_binary("rhydeskd")?;
        write_autostart_entry(&user, &portable_entry(&daemon))?;
        return Ok(());
    }
    if global.is_file() {
        write_autostart_entry(&user, HIDDEN_OVERRIDE)?;
        return Ok(());
    }
    if user.is_file() {
        std::fs::remove_file(&user).map_err(FfiError::new)?;
    }
    Ok(())
}

/// The desktop entry a portable install registers: the same identity and the
/// resolved absolute daemon path, quoted per the desktop-entry specification.
#[cfg(all(unix, not(target_os = "android")))]
fn portable_entry(daemon: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=rhYdesk host\n\
         Comment=Let authorised peers view and control this machine\n\
         Exec={exec}\nTerminal=false\nCategories=Utility;\n",
        exec = desktop_exec_value(daemon)
    )
}

/// The Exec value for one program path: quoted only when it carries
/// whitespace, per the desktop-entry specification.
#[cfg(all(unix, not(target_os = "android")))]
fn desktop_exec_value(program: &Path) -> String {
    let text = program.to_string_lossy();
    if text.contains(char::is_whitespace) {
        format!("\"{text}\"")
    } else {
        text.into_owned()
    }
}

/// True when a desktop entry carries `Hidden=true`; the key and value are
/// matched case-insensitively.
#[cfg(all(unix, not(target_os = "android")))]
fn contains_hidden_true(path: &Path) -> bool {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    contents.lines().any(|line| {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        key.trim().eq_ignore_ascii_case("Hidden") && value.trim().eq_ignore_ascii_case("true")
    })
}

/// Write one autostart entry atomically (temp file, then rename), owner-only
/// like the machine record: the startup flag is not a secret, but the config
/// store's discipline is.
#[cfg(all(unix, not(target_os = "android")))]
fn write_autostart_entry(path: &Path, contents: &str) -> Result<(), FfiError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(FfiError::new)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, contents).map_err(FfiError::new)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))
            .map_err(FfiError::new)?;
    }
    std::fs::rename(&temp, path).map_err(FfiError::new)?;
    Ok(())
}

/// The boot-service note when the sysvinit service is enabled by hand: its
/// run-level links in `/etc/rc[2-5].d` are the enabled state.
#[cfg(all(unix, not(target_os = "android")))]
fn sysvinit_note_with(etc: &Path) -> Option<String> {
    for run_level in ["2", "3", "4", "5"] {
        let dir = etc.join(format!("rc{run_level}.d"));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let enabled = entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with('S') && name.ends_with("rhydeskd")
        });
        if enabled {
            return Some(BOOT_SERVICE_NOTE.to_string());
        }
    }
    None
}

/// The command the Windows Run entry registers: the supervised daemon's
/// verified absolute path, quoted, within the length the Run key accepts
/// (issue #7). The `--supervise` flag matches the XDG autostart entry's Exec
/// (task rd46): from logon the daemon runs behind the supervisor's restart
/// loop, exactly as it does on desktop Unix, and the named-mutex lock keeps
/// it a single instance per session.
#[cfg(target_os = "windows")]
fn windows_run_value(daemon: &Path) -> Result<String, FfiError> {
    if !daemon.is_absolute() {
        return Err(FfiError::new(
            "the daemon path must be absolute to register startup",
        ));
    }
    let command = format!("\"{}\" --supervise", daemon.to_string_lossy());
    if command.chars().count() > 260 {
        return Err(FfiError::new(
            "the daemon path is too long for the startup entry",
        ));
    }
    Ok(command)
}

/// The Windows registry mechanism: rhYdesk owns exactly one Run value and
/// never writes the undocumented approval state.
#[cfg(target_os = "windows")]
mod windows {
    use std::process::Command;

    use super::{FfiError, WINDOWS_RUN_VALUE};

    const RUN_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const APPROVED_KEY: &str =
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

    /// True once the Run entry has been read back.
    pub(super) fn run_registered() -> bool {
        crate::spawn::no_console(&mut Command::new("reg.exe"))
            .args(["query", RUN_KEY, "/v", WINDOWS_RUN_VALUE])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    /// The OS approval state for the entry: `None` when Windows keeps no
    /// approval record (the limitation the status exposes), `Some(false)` when
    /// the item is disabled, `Some(true)` otherwise.
    pub(super) fn approved_state() -> Option<bool> {
        let out = crate::spawn::no_console(&mut Command::new("reg.exe"))
            .args(["query", APPROVED_KEY, "/v", WINDOWS_RUN_VALUE])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        // REG_BINARY prints as comma-separated hex bytes; the first byte is
        // the status (0x02 and 0x06 are the disabled forms).
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let line = line.trim_start();
            let Some(rest) = line.strip_prefix(WINDOWS_RUN_VALUE) else {
                continue;
            };
            let first = rest.trim_start().split(',').next()?.trim();
            let status = u8::from_str_radix(first, 16).ok()?;
            return Some(status != 0x02 && status != 0x06);
        }
        None
    }

    pub(super) fn set_run_value(command: &str) -> Result<(), FfiError> {
        let status = crate::spawn::no_console(&mut Command::new("reg.exe"))
            .args([
                "add",
                RUN_KEY,
                "/v",
                WINDOWS_RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                command,
                "/f",
            ])
            .status()
            .map_err(FfiError::new)?;
        if status.success() {
            Ok(())
        } else {
            Err(FfiError::new(
                "Windows refused the startup registration; check the Startup settings",
            ))
        }
    }

    pub(super) fn delete_run_value() -> Result<(), FfiError> {
        let status = crate::spawn::no_console(&mut Command::new("reg.exe"))
            .args(["delete", RUN_KEY, "/v", WINDOWS_RUN_VALUE, "/f"])
            .status()
            .map_err(FfiError::new)?;
        if status.success() {
            Ok(())
        } else {
            Err(FfiError::new(
                "Windows refused to remove the startup registration",
            ))
        }
    }
}

#[cfg(all(test, unix, not(target_os = "android")))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Serializes the tests that move the shared XDG override.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// A throwaway environment: the user and global autostart directories, the
    /// `/etc` stand-in for the sysvinit scan, and a machine-record directory.
    struct Env {
        paths: XdgPaths,
        data: PathBuf,
    }

    fn env(name: &str) -> Env {
        let root = std::env::temp_dir().join(format!(
            "rhydesk-ffi-startup-{}-{}-{}",
            name,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = XdgPaths {
            user_autostart: root.join("config/autostart"),
            global_autostart: root.join("etc/xdg/autostart"),
            etc: root.join("etc"),
        };
        std::fs::create_dir_all(&paths.user_autostart).unwrap();
        std::fs::create_dir_all(&paths.global_autostart).unwrap();
        std::fs::create_dir_all(&paths.etc).unwrap();
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        Env { paths, data }
    }

    fn write_global(env: &Env) {
        std::fs::write(
            env.paths.global_autostart.join(AUTOSTART_FILE),
            "[Desktop Entry]\nType=Application\nExec=/usr/bin/rhydeskd\n",
        )
        .unwrap();
    }

    fn record(env: &Env, startup: Option<bool>) {
        let mut config = crate::machine::MachineConfig::first_run("Road laptop");
        config.startup_enabled = startup;
        crate::machine::save_config(&env.data, &config).unwrap();
    }

    fn user_entry(env: &Env) -> PathBuf {
        env.paths.user_autostart.join(AUTOSTART_FILE)
    }

    fn cleanup(env: &Env) {
        std::fs::remove_dir_all(env.paths.etc.parent().unwrap()).unwrap();
    }

    #[test]
    fn disabling_the_inherited_global_entry_writes_a_hidden_override_that_deleting_re_enables() {
        let _lock = TEST_LOCK.lock().unwrap();
        let env = env("hidden-override");
        write_global(&env);
        set_xdg_override(Some(env.paths.clone()));
        record(&env, Some(true));

        // Disabling writes the override and leaves the global entry in place:
        // deleting the override would re-enable the global entry.
        let status = set_startup_enabled_in(&env.data, false).unwrap();
        assert!(!status.enabled && !status.registered);
        assert!(env.paths.global_autostart.join(AUTOSTART_FILE).is_file());
        assert!(contains_hidden_true(&user_entry(&env)));
        assert_eq!(
            crate::machine::load_config(&env.data)
                .unwrap()
                .unwrap()
                .startup_enabled,
            Some(false)
        );

        // Enabling again deletes the override; the global entry starts the
        // host at sign-in.
        let status = set_startup_enabled_in(&env.data, true).unwrap();
        assert!(status.enabled && status.registered);
        assert!(!user_entry(&env).exists());
        assert_eq!(
            crate::machine::load_config(&env.data)
                .unwrap()
                .unwrap()
                .startup_enabled,
            Some(true)
        );
        cleanup(&env);
    }

    #[test]
    fn a_portable_install_registers_a_user_entry_pointing_at_the_resolved_daemon() {
        let _lock = TEST_LOCK.lock().unwrap();
        let _bin_lock = spawn::ENV_LOCK.lock().unwrap();
        let env = env("portable");
        // No global entry: this is the unpacked-tree install.
        let bin = std::env::temp_dir().join(format!(
            "rhydesk-ffi-startup-bin-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&bin).unwrap();
        let daemon = bin.join("rhydeskd");
        // Written through a short-lived /bin/sh subprocess (task rd40b): a
        // parallel test's fork inherits every open fd (CLOEXEC only applies
        // at execve), and execve of a file a process still holds open for
        // writing fails with ETXTBSY. The write, sync, chmod and rename all
        // happen in the subprocess, so the test process never holds a write
        // fd on the fake binary.
        let staging = bin.join("rhydeskd.staging");
        {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let mut child = Command::new("/bin/sh")
                .arg("-c")
                .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
                .arg("sh")
                .arg(&staging)
                .arg(&daemon)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
            drop(stdin);
            assert!(
                child.wait().unwrap().success(),
                "writing the fake binary {} failed",
                daemon.display()
            );
        }
        std::env::set_var(spawn::BIN_DIR_VAR, &bin);
        set_xdg_override(Some(env.paths.clone()));
        record(&env, Some(false));

        // Enabling registers the user entry with the resolved absolute path.
        let status = set_startup_enabled_in(&env.data, true).unwrap();
        assert!(status.enabled && status.registered);
        let entry = std::fs::read_to_string(user_entry(&env)).unwrap();
        assert!(entry.contains(&format!("Exec={}", daemon.display())));
        assert!(entry.starts_with("[Desktop Entry]"));

        // Disabling removes the entry again; nothing is left registered.
        let status = set_startup_enabled_in(&env.data, false).unwrap();
        assert!(!status.enabled && !status.registered);
        assert!(!user_entry(&env).exists());

        std::env::remove_var(spawn::BIN_DIR_VAR);
        std::fs::remove_dir_all(&bin).unwrap();
        cleanup(&env);
    }

    #[test]
    fn an_upgrade_keeps_the_effective_choice_including_an_os_disabled_entry() {
        let _lock = TEST_LOCK.lock().unwrap();

        // An installed machine upgrades: the global entry is the effective
        // choice and the record adopts it.
        let on = env("upgrade-on");
        write_global(&on);
        set_xdg_override(Some(on.paths.clone()));
        record(&on, None);
        let status = startup_status_in(&on.data).unwrap();
        assert!(status.enabled && status.registered);
        assert_eq!(
            crate::machine::load_config(&on.data)
                .unwrap()
                .unwrap()
                .startup_enabled,
            Some(true)
        );

        // A machine whose user disabled the entry through the OS before the
        // upgrade keeps Disabled: the override is the effective choice.
        let off = env("upgrade-off");
        write_global(&off);
        std::fs::write(user_entry(&off), HIDDEN_OVERRIDE).unwrap();
        set_xdg_override(Some(off.paths.clone()));
        record(&off, None);
        let status = startup_status_in(&off.data).unwrap();
        assert!(!status.enabled && !status.registered);
        assert_eq!(
            crate::machine::load_config(&off.data)
                .unwrap()
                .unwrap()
                .startup_enabled,
            Some(false)
        );

        cleanup(&on);
        cleanup(&off);
    }

    #[test]
    fn a_change_made_outside_the_app_is_adopted_not_reversed() {
        let _lock = TEST_LOCK.lock().unwrap();
        let env = env("external");
        write_global(&env);
        set_xdg_override(Some(env.paths.clone()));
        record(&env, Some(true));

        // The user disables the entry through the OS: the status follows the
        // OS and the record adopts it; the app never re-applies its stale
        // preference over the change.
        std::fs::write(user_entry(&env), HIDDEN_OVERRIDE).unwrap();
        let status = startup_status_in(&env.data).unwrap();
        assert!(!status.enabled);
        assert_eq!(
            crate::machine::load_config(&env.data)
                .unwrap()
                .unwrap()
                .startup_enabled,
            Some(false)
        );
        cleanup(&env);
    }

    #[test]
    fn the_boot_service_is_detected_and_its_resolution_explained_without_systemd() {
        let _lock = TEST_LOCK.lock().unwrap();
        let busy = env("sysvinit");
        write_global(&busy);
        std::fs::create_dir_all(busy.paths.etc.join("rc5.d")).unwrap();
        std::fs::write(busy.paths.etc.join("rc5.d/S40rhydeskd"), "").unwrap();
        set_xdg_override(Some(busy.paths.clone()));
        record(&busy, Some(true));
        let status = startup_status_in(&busy.data).unwrap();
        let note = status
            .note
            .expect("the enabled boot service explains itself");
        assert!(note.contains("update-rc.d rhydeskd remove"));
        assert!(!note.to_ascii_lowercase().contains("systemd"));

        // No run-level links: no note.
        let quiet = env("no-boot-service");
        set_xdg_override(Some(quiet.paths.clone()));
        record(&quiet, Some(true));
        assert!(startup_status_in(&quiet.data).unwrap().note.is_none());

        cleanup(&busy);
        cleanup(&quiet);
    }

    #[test]
    fn the_desktop_exec_value_quotes_only_when_the_path_carries_whitespace() {
        assert_eq!(
            desktop_exec_value(Path::new("/usr/bin/rhydeskd")),
            "/usr/bin/rhydeskd"
        );
        assert_eq!(
            desktop_exec_value(Path::new("/opt/my apps/rhydeskd")),
            "\"/opt/my apps/rhydeskd\""
        );
    }

    #[test]
    fn the_hidden_override_round_trips_through_the_reader() {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-ffi-startup-hidden-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(AUTOSTART_FILE);
        std::fs::write(&path, HIDDEN_OVERRIDE).unwrap();
        assert!(contains_hidden_true(&path));
        std::fs::write(&path, portable_entry(Path::new("/usr/bin/rhydeskd"))).unwrap();
        assert!(!contains_hidden_true(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn the_windows_run_command_is_the_quoted_supervised_daemon_path() {
        assert_eq!(
            windows_run_value(Path::new("C:\\rhydesk\\bin\\rhydeskd.exe")).unwrap(),
            "\"C:\\rhydesk\\bin\\rhydeskd.exe\" --supervise"
        );
        // A relative path is refused: the Run entry must not depend on the
        // shell's working directory.
        assert!(windows_run_value(Path::new("rhydeskd.exe")).is_err());
        assert!(windows_run_value(Path::new("")).is_err());
        // The command-length bound the Run key accepts, the `--supervise`
        // flag included.
        let long = PathBuf::from(format!("C:\\{}", "a".repeat(300)));
        assert!(windows_run_value(&long).is_err());
        let fits = PathBuf::from(format!("C:\\{}", "a".repeat(240)));
        assert!(windows_run_value(&fits).is_ok());
    }
}
