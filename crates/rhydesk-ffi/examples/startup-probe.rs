//! examples/startup-probe.rs (task rd34): the sign-in startup toggle proven on
//! a real system, not on injected directories. scripts/vm/startup-gate.rd34.sh
//! builds this and runs it on a Spaced Linux VM that has the .deb installed,
//! where /etc/xdg/autostart/rhydeskd.desktop exists and the real user XDG
//! directories are in play. It exits nonzero on any mismatch, so the gate can
//! trust it.
//!
//! The sequence is the one the app runs: first run records the preference
//! (default on), the toggle writes the platform registration and reads it
//! back, and the registration itself is checked on the filesystem — with the
//! package's global entry present, disabling must leave a Hidden=true user
//! override and enabling must delete it again. The daemon process is never
//! spawned or stopped here; the toggle must not touch it.

// The probe is a Spaced Linux VM check; on other platforms main() below skips.
// The autostart paths belong to the Unix-only probe body, so they are compiled
// only there (otherwise they are dead code on Windows).
#[cfg(unix)]
use std::path::PathBuf;
use std::process::exit;

#[cfg(unix)]
const AUTOSTART_FILE: &str = "rhydeskd.desktop";
#[cfg(unix)]
const GLOBAL_AUTOSTART: &str = "/etc/xdg/autostart/rhydeskd.desktop";

#[cfg(unix)]
fn user_autostart() -> PathBuf {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from(".config"));
    config_home.join("autostart").join(AUTOSTART_FILE)
}

#[cfg(unix)]
fn check(condition: bool, what: &str) -> Result<(), String> {
    if condition {
        println!("ok: {what}");
        Ok(())
    } else {
        Err(format!("FAIL: {what}"))
    }
}

#[cfg(unix)]
fn status_line(label: &str, status: &rhydesk_ffi::StartupStatus) {
    println!(
        "{label}: enabled={} registered={} mechanism={} note={:?}",
        status.enabled, status.registered, status.mechanism, status.note
    );
}

#[cfg(unix)]
fn run() -> Result<(), String> {
    let global = PathBuf::from(GLOBAL_AUTOSTART);
    check(
        global.is_file(),
        "the package installed /etc/xdg/autostart/rhydeskd.desktop",
    )?;

    let before = rhydesk_ffi::startup_status().map_err(|e| e.to_string())?;
    status_line("before first run", &before);
    check(
        !before.enabled && before.registered && before.mechanism == "xdg-autostart",
        "before first run the record is empty but the registration is found",
    )?;

    rhydesk_ffi::complete_first_run("startup-probe").map_err(|e| e.to_string())?;
    let first = rhydesk_ffi::startup_status().map_err(|e| e.to_string())?;
    status_line("after first run", &first);
    check(
        first.enabled && first.registered,
        "first run records the default-on preference",
    )?;

    let off = rhydesk_ffi::set_startup_enabled(false).map_err(|e| e.to_string())?;
    status_line("after disabling", &off);
    check(
        !off.enabled && !off.registered,
        "disabling reads back disabled",
    )?;
    let override_file = user_autostart();
    let contents = std::fs::read_to_string(&override_file)
        .map_err(|e| format!("FAIL: the Hidden=true override is missing: {e}"))?;
    check(
        contents.contains("Hidden=true"),
        "disabling wrote the Hidden=true user override",
    )?;

    let on = rhydesk_ffi::set_startup_enabled(true).map_err(|e| e.to_string())?;
    status_line("after enabling", &on);
    check(on.enabled && on.registered, "enabling reads back enabled")?;
    check(
        !override_file.exists(),
        "enabling deleted the user override again",
    )?;

    // The record follows the toggle: the app's next status read adopts it.
    let again = rhydesk_ffi::startup_status().map_err(|e| e.to_string())?;
    check(
        again.enabled && again.registered,
        "the status is stable after both toggles",
    )?;
    Ok(())
}

#[cfg(unix)]
fn main() {
    match run() {
        Ok(()) => {
            println!("PASS: the sign-in startup toggle works on this system");
            exit(0);
        }
        Err(e) => {
            println!("{e}");
            exit(1);
        }
    }
}

#[cfg(not(unix))]
fn main() {
    println!("the startup probe is a Spaced Linux VM check; skipping");
    exit(0);
}
