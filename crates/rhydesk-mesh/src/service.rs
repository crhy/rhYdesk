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
}
