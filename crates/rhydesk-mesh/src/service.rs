//! Running the pinned Headscale binary on the owner PC.
//!
//! Every start verifies the binary against the recorded sha256 before the
//! process spawns, so a tampered, truncated or swapped binary never runs.
//! Tests use a fake binary (a script whose hash the test knows), so the crate
//! never needs the network or the real release at test time.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use crate::config::{render_headscale_config, settings_path, MeshSettings, OwnerConfig};
use crate::phone::MeshOwnerPointer;
use crate::pin::{verify_binary, HEADSCALE_SHA256, HEADSCALE_VERSION};
use crate::policy::policy_for_directory;
use crate::MeshError;

/// The files the owner setup writes into the data directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnerSetup {
    pub config_path: PathBuf,
    pub policy_path: PathBuf,
    pub settings_path: PathBuf,
}

/// Write the owner setup into `config.data_dir`: the Headscale configuration,
/// the default-deny strategy generated from the rhYdesk directory, and the
/// settings record marking the mesh enabled. Also records the owner pointer
/// ([`MeshOwnerPointer`]) in the rhYdesk directory, so the host CLI and the app
/// find the owner's binary and data directory without extra flags (task rd58c).
/// Returns the three paths.
pub fn write_owner_files(
    config: &OwnerConfig,
    directory: &Path,
    binary: &Path,
) -> Result<OwnerSetup, MeshError> {
    std::fs::create_dir_all(&config.data_dir)?;
    let config_path = config.data_dir.join("config.yaml");
    std::fs::write(&config_path, render_headscale_config(config))?;
    let policy_path = config.data_dir.join("policy.hujson");
    std::fs::write(&policy_path, policy_for_directory(directory)?)?;
    let settings = MeshSettings {
        enabled: true,
        server_url: config.server_url.clone(),
        listen_addr: config.listen_addr.clone(),
        headscale_version: HEADSCALE_VERSION.to_string(),
    };
    let settings_path = settings_path(&config.data_dir);
    std::fs::write(&settings_path, serde_json::to_string_pretty(&settings)?)?;
    MeshOwnerPointer::save(
        directory,
        &MeshOwnerPointer {
            binary: binary.to_path_buf(),
            data_dir: config.data_dir.clone(),
        },
    )?;
    Ok(OwnerSetup {
        config_path,
        policy_path,
        settings_path,
    })
}

/// Spawn the owner process: verify `binary` against `expected_sha256`, then
/// run `binary serve -c <config>`. The verification happens before the
/// spawn, so a binary that is not the pinned release never runs.
pub fn spawn(binary: &Path, config: &Path, expected_sha256: &str) -> Result<Child, MeshError> {
    verify_binary(binary, expected_sha256)?;
    let child = Command::new(binary)
        .arg("serve")
        .arg("-c")
        .arg(config)
        .spawn()?;
    Ok(child)
}

/// Spawn the owner process with the pinned hash from [`crate::HEADSCALE_PIN_FILE`].
pub fn spawn_pinned(binary: &Path, config: &Path) -> Result<Child, MeshError> {
    spawn(binary, config, HEADSCALE_SHA256)
}

/// The configuration the running headscale process serves from (task rf11
/// step 4): every process's command line is read for `headscale serve -c
/// <config>`, the first running server wins. `None` when no headscale is
/// running or the platform has no process table, so the recorded configuration
/// stands.
#[cfg(unix)]
pub fn running_headscale_config() -> Option<PathBuf> {
    let processes = std::fs::read_dir("/proc").ok()?;
    for entry in processes.flatten() {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if !pid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        // A process that exits between the listing and the read must not
        // end the scan: the next one is still worth looking at.
        let cmdline = match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(cmdline) => cmdline,
            Err(_) => continue,
        };
        let args: Vec<String> = cmdline
            .split(|byte| *byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .filter(|arg| !arg.is_empty())
            .collect();
        // The program's own name first: its basename must be headscale.
        let is_headscale = args
            .first()
            .map(|name| {
                Path::new(name)
                    .file_name()
                    .is_some_and(|base| base == "headscale")
            })
            .unwrap_or(false);
        if !is_headscale {
            continue;
        }
        // `serve` then `-c <config>`: the config the server actually reads.
        for index in 0..args.len() {
            if args[index] != "serve" {
                continue;
            }
            for pair in args[index + 1..].windows(2) {
                if pair[0] == "-c" {
                    let config = PathBuf::from(&pair[1]);
                    if config.is_file() {
                        return Some(config);
                    }
                }
            }
        }
    }
    None
}

/// No process table to read: the recorded configuration stands everywhere else.
#[cfg(not(unix))]
pub fn running_headscale_config() -> Option<PathBuf> {
    None
}

/// Refuse when the headscale actually running serves a different server than
/// the recorded configuration (task rf11 step 4): an invite minted against the
/// recorded one would be keys for a server nobody uses. `Ok(())` when no
/// headscale is running, the running one is this very configuration, or both
/// serve the same URL; a clear refusal names both servers and both paths.
pub fn check_running_owner(config_path: &Path) -> Result<(), MeshError> {
    check_running_owner_with(running_headscale_config(), config_path)
}

/// The comparison behind [`check_running_owner`], with the running
/// configuration injected so the tests decide it without a process table.
fn check_running_owner_with(running: Option<PathBuf>, config_path: &Path) -> Result<(), MeshError> {
    let Some(running) = running else {
        return Ok(());
    };
    if running == config_path {
        return Ok(());
    }
    let running_url =
        crate::invite::config_string_value(&std::fs::read_to_string(&running)?, "server_url");
    let recorded_url =
        crate::invite::config_string_value(&std::fs::read_to_string(config_path)?, "server_url");
    if running_url == recorded_url && running_url.is_some() {
        return Ok(());
    }
    Err(MeshError::Argument(format!(
        "the running headscale serves {} from {}; {} says {}; point --data-dir at the running server's directory",
        running_url.unwrap_or_else(|| "an unknown server".to_string()),
        running.display(),
        config_path.display(),
        recorded_url.unwrap_or_else(|| "an unknown server".to_string()),
    )))
}

#[cfg(test)]
mod tests {
    use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags};
    use rhydesk_identity::DeviceId;
    use serde_json::json;

    use super::*;

    // The fake owner is a POSIX shell script run through /bin/sh and made
    // executable, so the spawn tests drive it on Unix only. The file-writing
    // test below is plain I/O and runs everywhere.
    #[cfg(unix)]
    use crate::sha256_of;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-service-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A fake headscale: a script whose sha256 the test computes, standing in
    /// for the pinned release (task rd18: tests never need the network).
    ///
    /// The write, sync, chmod and rename happen inside a short-lived
    /// `/bin/sh` subprocess (task rd40b): a parallel test's fork inherits
    /// every open fd (CLOEXEC only applies at execve), and execve of a file
    /// a process still holds open for writing fails with ETXTBSY. The test
    /// process never holds a write fd on the fake binary, so no inherited
    /// writer can block the spawn below.
    #[cfg(unix)]
    fn fake_binary(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let binary = dir.join(name);
        let staging = dir.join(format!("{name}.staging"));
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&binary)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("#!/bin/sh\n{body}").as_bytes())
            .unwrap();
        drop(stdin);
        assert!(
            child.wait().unwrap().success(),
            "writing the fake binary {} failed",
            binary.display()
        );
        binary
    }

    #[cfg(unix)]
    #[test]
    fn spawning_refuses_a_binary_whose_hash_does_not_match_the_pin() {
        let dir = temp_dir("tamper");
        let binary = fake_binary(&dir, "fake-headscale", "echo tampered");
        match spawn(&binary, &dir.join("config.yaml"), HEADSCALE_SHA256) {
            Err(MeshError::HashMismatch { .. }) => {}
            other => panic!("a non-pinned binary must be refused, got {other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_service_starts_the_binary_and_stops_it() {
        let dir = temp_dir("lifecycle");
        let binary = fake_binary(&dir, "fake-headscale", "sleep 30\n");
        let config = dir.join("config.yaml");
        std::fs::write(&config, "server_url: \"https://owner:8443\"\n").unwrap();
        let expected = sha256_of(&binary).unwrap();
        let mut child = spawn(&binary, &config, &expected).unwrap();
        assert!(
            child.try_wait().unwrap().is_none(),
            "the owner process must be running"
        );
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(
            !status.success(),
            "a killed owner process must not report success"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_owner_service_passes_serve_and_the_config_path() {
        let dir = temp_dir("args");
        let record = dir.join("args.txt");
        let config = dir.join("config.yaml");
        std::fs::write(&config, "server_url: \"https://owner:8443\"\n").unwrap();
        let binary = fake_binary(
            &dir,
            "fake-headscale",
            &format!("printf '%s\\n' \"$@\" > {}\n", record.display()),
        );
        let expected = sha256_of(&binary).unwrap();
        let mut child = spawn(&binary, &config, &expected).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "the fake owner must exit cleanly");
        let recorded = std::fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(lines, vec!["serve", "-c", config.to_str().unwrap()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_owner_setup_writes_config_policy_and_settings() {
        let dir = temp_dir("setup");
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        GrantStore::open(&directory)
            .unwrap()
            .issue(
                DeviceId::from_public_key(&[2u8; 32]),
                DeviceId::from_public_key(&[1u8; 32]),
                "controller",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();
        let config = OwnerConfig::new("https://10.0.2.2:8443", dir.join("owner"));
        let setup = write_owner_files(&config, &directory, &dir.join("headscale")).unwrap();
        assert!(setup.config_path.is_file());
        assert!(setup.policy_path.is_file());
        assert!(setup.settings_path.is_file());
        let written_config = std::fs::read_to_string(&setup.config_path).unwrap();
        assert!(written_config.contains("https://10.0.2.2:8443"));
        let policy: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&setup.policy_path).unwrap()).unwrap();
        assert_eq!(policy["acls"].as_array().map(|rules| rules.len()), Some(1));
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&setup.settings_path).unwrap()).unwrap();
        assert_eq!(settings["enabled"], json!(true));
        assert_eq!(settings["headscale_version"], json!(HEADSCALE_VERSION));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The owner setup records the owner pointer (task rd58c): the phone invite
    // flow on the host CLI and in the app reads it to find the owner's headscale
    // binary and data directory, so the setup has to write it here.
    #[test]
    fn the_owner_setup_records_the_phone_invite_owner_pointer() {
        let dir = temp_dir("pointer-setup");
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        GrantStore::open(&directory)
            .unwrap()
            .issue(
                DeviceId::from_public_key(&[2u8; 32]),
                DeviceId::from_public_key(&[1u8; 32]),
                "controller",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();
        let binary = dir.join("headscale");
        let config = OwnerConfig::new("https://10.0.2.2:8443", dir.join("owner"));
        write_owner_files(&config, &directory, &binary).unwrap();
        let pointer = MeshOwnerPointer::load(&directory)
            .unwrap()
            .expect("the owner setup must record the owner pointer");
        assert_eq!(pointer.binary, binary);
        assert_eq!(pointer.data_dir, dir.join("owner"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Task rf11 step 4: the running server's configuration is found from the
    /// process table - a headscale (named by `exec -a`) serving a config path.
    #[cfg(unix)]
    #[test]
    fn the_running_headscale_config_is_found_from_the_process_table() {
        let dir = temp_dir("running");
        let config = dir.join("config.yaml");
        std::fs::write(&config, "server_url: \"https://owner:8443\"\n").unwrap();
        // A real program under the name headscale (exec -a, bash's), serving
        // the config: the process table shows it as the owner's server does.
        // A shebang-less script would show the interpreter's name instead.
        let mut child = std::process::Command::new("/bin/bash")
            .arg("-c")
            .arg("exec -a headscale /bin/sh -c \"sleep 30\" serve -c \"$0\"")
            .arg(&config)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let found = loop {
            if let Some(found) = running_headscale_config() {
                break found;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the fake headscale must be found in the process table"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        // On a machine running its own headscale the scan may find that one
        // first; either way a real configuration path comes back.
        assert!(
            found.is_file(),
            "the found configuration must exist: {}",
            found.display()
        );
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Task rf11 step 4: the running server decides. No running server: the
    /// recorded configuration stands. The running one is this very config or
    /// serves the same server: it stands. Different servers: a clear refusal
    /// naming both.
    #[test]
    fn the_running_owner_check_accepts_matching_servers_and_refuses_mismatched_ones() {
        let dir = temp_dir("running-check");
        let written = |name: &str, url: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("server_url: \"{url}\"\n")).unwrap();
            path
        };
        let running = written("running.yaml", "https://running.invalid");
        let recorded = written("recorded.yaml", "https://recorded.invalid");
        assert!(check_running_owner_with(None, &recorded).is_ok());
        assert!(check_running_owner_with(Some(running.clone()), &running).is_ok());
        let same = written("same.yaml", "https://running.invalid");
        assert!(check_running_owner_with(Some(running.clone()), &same).is_ok());
        let error = check_running_owner_with(Some(running), &recorded)
            .expect_err("mismatched servers must be refused");
        let message = error.to_string();
        assert!(
            message.contains("https://running.invalid")
                && message.contains("https://recorded.invalid"),
            "the refusal must name both servers: {message}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
