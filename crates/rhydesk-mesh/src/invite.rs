//! Inviting a member to the owner's mesh (task rd38, issue #15): the owner
//! creates one mesh user and one single-use preauth key for the member
//! through the pinned headscale CLI on its unix socket, and prints the exact
//! command the member runs to enroll.
//!
//! The member command is the whole point: one copy-paste line on the member,
//! `sudo tailscale up --login-server https://<name> --authkey <key>
//! --hostname <n> --accept-dns=false`, with the owner's own name as the login
//! server and no DNS takeover. The key expires after [`INVITE_KEY_EXPIRY`]
//! and is single use (the CLI creates it non-reusable).

use std::path::Path;
use std::process::Command;

use crate::pin::verify_binary;
use crate::MeshError;

/// How long an invite key stays valid: twelve hours (task rd38). The key is
/// single use - the headscale CLI creates it non-reusable unless asked
/// otherwise, and nothing here asks.
pub const INVITE_KEY_EXPIRY: &str = "12h";

/// Invite one member to the owner's mesh. `binary` is the pinned headscale
/// program (verified against `expected_sha256` before it runs, like every
/// other start in this crate), `config_path` the owner configuration the CLI
/// reads its unix socket and server URL from, and `name` the member's mesh
/// name and hostname. Returns the exact command the member runs to enroll.
pub fn invite_member(
    binary: &Path,
    config_path: &Path,
    name: &str,
    expected_sha256: &str,
) -> Result<String, MeshError> {
    let (server_url, key) = issue_member_key(binary, config_path, name, expected_sha256)?;
    Ok(member_command(login_server(&server_url), &key, name))
}

/// Mint one single-use preauth key for `name` on the owner's mesh and return
/// the owner's enroll URL with the key (task rf11 step 2): what the owner's own
/// daemon joins with - no invite, no user step. The key is single use and
/// expires after [`INVITE_KEY_EXPIRY`], like every other invite key.
///
/// When the mesh user already exists (the owner rejoined after losing its
/// membership), the existing user's id is looked up instead of failing: the
/// key is minted for it the same way.
pub fn issue_member_key(
    binary: &Path,
    config_path: &Path,
    name: &str,
    expected_sha256: &str,
) -> Result<(String, String), MeshError> {
    verify_binary(binary, expected_sha256)?;
    validate_member_name(name)?;
    let config = std::fs::read_to_string(config_path)?;
    let server_url = config_string_value(&config, "server_url").ok_or_else(|| {
        MeshError::Argument(format!(
            "{} has no server_url - run the owner setup first",
            config_path.display()
        ))
    })?;
    let user_id = match headscale_cli(binary, config_path, &["users", "create", name]) {
        Ok(created) => json_u64(&created, "id").ok_or_else(|| {
            MeshError::Argument("the headscale CLI did not report the new user's id".to_string())
        })?,
        Err(create_failed) => {
            // The user may already exist: find its id in the listing, and only
            // then report the original failure.
            let listing = headscale_cli(binary, config_path, &["users", "list"])?;
            user_id_of(&listing, name).ok_or(create_failed)?
        }
    };
    let key = headscale_cli(
        binary,
        config_path,
        &[
            "preauthkeys",
            "create",
            "--user",
            &user_id.to_string(),
            "--expiration",
            INVITE_KEY_EXPIRY,
        ],
    )?;
    let key = json_str(&key, "key").ok_or_else(|| {
        MeshError::Argument("the headscale CLI did not report the preauth key".to_string())
    })?;
    Ok((server_url, key))
}

/// The id of the mesh user named `name` in a `users list -o json` listing.
/// Headscale's field names have drifted across versions, so the walk is by
/// content: any object whose `name` field equals `name` and carries an `id`.
fn user_id_of(listing: &str, name: &str) -> Option<u64> {
    fn walk(value: &serde_json::Value, name: &str) -> Option<u64> {
        match value {
            serde_json::Value::Array(items) => items.iter().find_map(|item| walk(item, name)),
            serde_json::Value::Object(fields) => {
                let named = fields
                    .get("name")
                    .and_then(|name| name.as_str())
                    .is_some_and(|found| found == name);
                if named {
                    fields.get("id").and_then(|id| match id {
                        serde_json::Value::Number(number) => number.as_u64(),
                        serde_json::Value::String(text) => text.parse().ok(),
                        _ => None,
                    })
                } else {
                    fields.values().find_map(|value| walk(value, name))
                }
            }
            _ => None,
        }
    }
    serde_json::from_str::<serde_json::Value>(listing)
        .ok()
        .and_then(|value| walk(&value, name))
}

/// The exact command the member runs to enroll (task rd38): the owner's name
/// as the login server, the single-use invite key, the member's hostname, and
/// no DNS takeover.
pub fn member_command(login_server: &str, key: &str, name: &str) -> String {
    format!(
        "sudo tailscale up --login-server {login_server} --authkey {key} --hostname {name} --accept-dns=false"
    )
}

/// The member's login server: the owner's enroll URL. `tailscale up` takes
/// the default https port implicitly, so a public owner's `:443` is dropped
/// and the command reads `--login-server https://<name>` (task rd38); any
/// other port stays as the owner configured it.
pub(crate) fn login_server(server_url: &str) -> &str {
    server_url.strip_suffix(":443").unwrap_or(server_url)
}

/// The mesh name must pass headscale's username rule before the CLI is asked
/// to create anything: two characters or more, starting with a letter, then
/// letters, digits, hyphens, dots and underscores (the rule
/// [`crate::policy::mesh_username`] is built for). A name that fails here
/// never reaches the server.
pub(crate) fn validate_member_name(name: &str) -> Result<(), MeshError> {
    let starts_with_letter = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    let valid = starts_with_letter
        && name.chars().count() >= 2
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    if valid {
        Ok(())
    } else {
        Err(MeshError::Argument(format!(
            "{name:?} is not a valid mesh name: two characters or more, starting with a letter, then letters, digits, hyphens, dots or underscores"
        )))
    }
}

/// Run the headscale CLI against the owner configuration (its unix socket
/// comes from the config), with JSON output. The binary is the one the caller
/// already verified ([`invite_member`], [`crate::phone::invite_phone`]).
pub(crate) fn headscale_cli(
    binary: &Path,
    config_path: &Path,
    args: &[&str],
) -> Result<String, MeshError> {
    let output = Command::new(binary)
        .arg("-c")
        .arg(config_path)
        .arg("-o")
        .arg("json")
        .args(args)
        .output()
        .map_err(|error| {
            MeshError::Argument(format!("could not run the headscale CLI: {error}"))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        let detail = if stderr.is_empty() {
            output.status.to_string()
        } else {
            stderr.to_string()
        };
        return Err(MeshError::Argument(format!(
            "the headscale CLI failed: {detail}"
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Read one `key: value` line from an owner configuration. This crate renders
/// the value quoted (`key: "value"`); an owner's own YAML may leave it unquoted
/// (`key: value`, task rq1 step 7), so both are read.
pub(crate) fn config_string_value(config: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    config.lines().find_map(|line| {
        let rest = line.strip_prefix(&prefix)?.trim();
        // The rendered form is quoted; an owner's own line may not be.
        let unquoted = rest
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(rest);
        if unquoted.is_empty() {
            None
        } else {
            Some(unquoted.to_string())
        }
    })
}

pub(crate) fn json_u64(text: &str, field: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get(field)?
        .as_u64()
}

pub(crate) fn json_str(text: &str, field: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()?
        .get(field)?
        .as_str()
        .map(str::to_string)
}

// The fake headscale these tests drive is a POSIX shell script run through
// /bin/sh and made executable (task rd38's pattern, the rd40b write), so
// every invite test runs on Unix only - the same gate service.rs puts on
// its fake-owner spawn tests. The production invite flow is unchanged on
// Windows; its coverage needs a Windows fake CLI the harness does not have.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sha256_of;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-invite-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A fake headscale CLI (task rd38, the existing fake headscale pattern):
    /// a shell script that records every argument it receives and answers
    /// with canned JSON, so the tests never need the network or the real
    /// binary. Written through [`write_executable`] (task rd40b) so the test
    /// process never holds a write fd on it.
    fn fake_headscale(dir: &Path, record: &Path) -> PathBuf {
        let binary = dir.join("fake-headscale");
        write_executable(
            dir,
            "fake-headscale",
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\ncase \"$*\" in\n  *\"users create\"*) echo '{{\"id\": 7, \"name\": \"{{NAME}}\"}}' ;;\n  *preauthkeys*) echo '{{\"id\": 1, \"key\": \"nodekey-abc\", \"reusable\": false}}' ;;\nesac\n",
                record.display()
            ),
        );
        binary
    }

    /// Write `contents` to `dir/<name>` and make it executable (task rd40b).
    ///
    /// The write, sync, chmod and rename all happen inside a short-lived
    /// `/bin/sh` subprocess, so the test process itself never holds an open
    /// write fd on the fake binary. A parallel test's `fork` inherits every
    /// open fd (CLOEXEC only takes effect at execve, not at fork), and
    /// execve of a file any process still holds open for writing fails with
    /// ETXTBSY; with the fd living and dying inside the subprocess there is
    /// no inherited writer left to block the test's own exec of the script.
    fn write_executable(dir: &Path, name: &str, contents: String) {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let target = dir.join(name);
        let staging = dir.join(format!("{name}.staging"));
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
            .arg("sh")
            .arg(&staging)
            .arg(&target)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(contents.as_bytes()).unwrap();
        drop(stdin);
        assert!(
            child.wait().unwrap().success(),
            "writing the fake binary {} failed",
            target.display()
        );
    }

    fn owner_config(dir: &Path, server_url: &str) -> PathBuf {
        let config = dir.join("config.yaml");
        std::fs::write(
            &config,
            format!(
                "server_url: \"{server_url}\"\nunix_socket: \"{}/headscale.sock\"\n",
                dir.display()
            ),
        )
        .unwrap();
        config
    }

    fn recorded(record: &Path) -> Vec<String> {
        std::fs::read_to_string(record)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Task rq1 step 7: an owner's own YAML may leave the value unquoted; both
    /// the rendered quoted form and an unquoted one are read.
    #[test]
    fn an_owner_config_with_an_unquoted_server_url_is_read_too() {
        let quoted = "server_url: \"https://owner:8443\"\n";
        assert_eq!(
            config_string_value(quoted, "server_url").as_deref(),
            Some("https://owner:8443"),
            "the rendered quoted form is read"
        );
        let unquoted = "server_url: https://owner:8443\n";
        assert_eq!(
            config_string_value(unquoted, "server_url").as_deref(),
            Some("https://owner:8443"),
            "an owner's unquoted YAML is read too"
        );
    }

    #[test]
    fn invite_member_creates_a_single_use_key_and_prints_the_member_command() {
        let dir = temp_dir("invite");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record);
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        let command = invite_member(&binary, &config, "laptop", &expected).unwrap();
        assert_eq!(
            command,
            "sudo tailscale up --login-server https://owner.example --authkey nodekey-abc --hostname laptop --accept-dns=false"
        );
        assert_eq!(
            recorded(&record),
            vec![
                "-c",
                config.to_str().unwrap(),
                "-o",
                "json",
                "users",
                "create",
                "laptop",
                "-c",
                config.to_str().unwrap(),
                "-o",
                "json",
                "preauthkeys",
                "create",
                "--user",
                "7",
                "--expiration",
                "12h",
            ],
            "the CLI must create the user and one single-use 12 h key on the unix socket"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Task rf11 step 2: issue_member_key returns the owner's enroll URL and
    /// the single-use key itself - what the owner's own daemon joins with, with
    /// no invite and no user step.
    #[test]
    fn issue_member_key_returns_the_server_and_the_key() {
        let dir = temp_dir("self-key");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record);
        let config = owner_config(&dir, "https://owner.example:8443");
        let expected = sha256_of(&binary).unwrap();
        let (server_url, key) =
            issue_member_key(&binary, &config, "owner-desk", &expected).unwrap();
        assert_eq!(server_url, "https://owner.example:8443");
        assert_eq!(key, "nodekey-abc");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Task rf11 step 2: when the owner rejoins and its mesh user already
    /// exists, the existing user's id is looked up in the listing and the key
    /// is minted for it - the join happens again, with no user step.
    #[test]
    fn issue_member_key_reuses_an_existing_user() {
        let dir = temp_dir("self-key-existing");
        let record = dir.join("args.txt");
        write_executable(
            &dir,
            "fake-headscale",
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\ncase \"$*\" in\n  *\"users create\"*) echo \"user owner-desk already exists\" >&2; exit 1 ;;\n  *\"users list\"*) echo '[{{\"id\": 9, \"name\": \"owner-desk\"}}, {{\"id\": 10, \"name\": \"other\"}}]' ;;\n  *preauthkeys*) echo '{{\"id\": 1, \"key\": \"nodekey-re\", \"reusable\": false}}' ;;\nesac\n",
                record.display()
            ),
        );
        let binary = dir.join("fake-headscale");
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        let (server_url, key) =
            issue_member_key(&binary, &config, "owner-desk", &expected).unwrap();
        assert_eq!(server_url, "https://owner.example:443");
        assert_eq!(key, "nodekey-re");
        let args = recorded(&record);
        assert!(
            args.windows(4)
                .any(|w| w == ["--user", "9", "--expiration", INVITE_KEY_EXPIRY]),
            "the key must be minted for the existing user's id: {args:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The id lookup reads the listing by content: the named user's id, whether
    /// Headscale reports it as a number or a string.
    #[test]
    fn user_id_of_finds_the_named_users_id_in_the_listing() {
        let listing = r#"[{"id": 9, "name": "owner-desk"}, {"id": "10", "name": "other"}]"#;
        assert_eq!(user_id_of(listing, "owner-desk"), Some(9));
        assert_eq!(user_id_of(listing, "other"), Some(10));
        assert_eq!(user_id_of(listing, "nobody"), None);
    }

    #[test]
    fn invite_member_keeps_a_non_default_port_in_the_login_server() {
        let dir = temp_dir("port");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record);
        let config = owner_config(&dir, "https://127.0.0.1:8443");
        let expected = sha256_of(&binary).unwrap();
        let command = invite_member(&binary, &config, "laptop", &expected).unwrap();
        assert!(
            command.contains("--login-server https://127.0.0.1:8443 "),
            "only the default https port is dropped:\n{command}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invite_member_refuses_a_binary_that_is_not_the_pin() {
        let dir = temp_dir("tamper");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record);
        let config = owner_config(&dir, "https://owner.example:443");
        match invite_member(&binary, &config, "laptop", crate::HEADSCALE_SHA256) {
            Err(MeshError::HashMismatch { .. }) => {}
            other => panic!("a non-pinned binary must be refused, got {other:?}"),
        }
        assert!(
            !record.exists(),
            "the CLI must never run a binary that is not the pin"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invite_member_refuses_a_name_headscale_would_reject() {
        let dir = temp_dir("name");
        let record = dir.join("args.txt");
        let binary = fake_headscale(&dir, &record);
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        for name in ["1aptop", "x", "lap top"] {
            match invite_member(&binary, &config, name, &expected) {
                Err(MeshError::Argument(_)) => {}
                other => panic!("{name:?} must be refused as a mesh name, got {other:?}"),
            }
        }
        assert!(
            !record.exists(),
            "an invalid name must never reach the headscale CLI"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invite_member_reports_a_cli_failure_instead_of_a_fake_key() {
        let dir = temp_dir("fail");
        let record = dir.join("args.txt");
        write_executable(
            &dir,
            "fake-headscale",
            "#!/bin/sh\necho \"user laptop already exists\" >&2\nexit 1\n".to_string(),
        );
        let binary = dir.join("fake-headscale");
        let config = owner_config(&dir, "https://owner.example:443");
        let expected = sha256_of(&binary).unwrap();
        match invite_member(&binary, &config, "laptop", &expected) {
            Err(MeshError::Argument(message)) => {
                assert!(
                    message.contains("user laptop already exists"),
                    "the CLI's own error must surface: {message}"
                );
            }
            other => panic!("a failing CLI must be reported, got {other:?}"),
        }
        let _ = record;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
