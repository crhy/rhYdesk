//! The owner setup's prerequisites (issue #30): what a fresh Linux install
//! needs in place before `rhydesk-meshd owner` can run, and the fix for each
//! missing piece, so the failure names the command that resolves it instead of
//! leaving headscale's raw error as the only guidance.
//!
//! The loopback owner (the default) serves manual TLS material: `cert.pem`,
//! `key.pem` and `noise.key` inside the data directory. Public mode
//! ([`crate::config::OwnerConfig::public`]) takes its certificate from
//! Let's Encrypt at start, so it needs no manual material.

use std::path::Path;

use crate::pin::verify_binary;

/// One missing prerequisite and the command or step that resolves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrereqProblem {
    /// What is missing or wrong.
    pub problem: String,
    /// How to resolve it, naming the exact command or file.
    pub fix: String,
}

/// Check the owner setup's inputs: the pinned binary, the data directory and
/// its TLS material, the enroll URL and the rhYdesk directory. Returns every
/// problem found, in order; an empty vector means the owner can start.
///
/// `expected_sha256` is the pin the binary is checked against (the bin passes
/// [`crate::HEADSCALE_SHA256`; tests pass the hash of their fake binary).
pub fn check_owner_inputs(
    binary: &Path,
    data_dir: &Path,
    server_url: Option<&str>,
    public_host: Option<&str>,
    directory: Option<&Path>,
    expected_sha256: &str,
) -> Vec<PrereqProblem> {
    let mut problems = Vec::new();

    if !binary.is_file() {
        problems.push(PrereqProblem {
            problem: format!(
                "{} is missing - the owner PC runs the pinned Headscale release",
                binary.display()
            ),
            fix: "download it: bash scripts/fetch-headscale.sh <dir> (verifies the pin)"
                .to_string(),
        });
    } else if let Err(error) = verify_binary(binary, expected_sha256) {
        problems.push(PrereqProblem {
            problem: format!("{error}; re-download the pinned release"),
            fix: format!(
                "bash scripts/fetch-headscale.sh <dir> replaces {} with the verified binary",
                binary.display()
            ),
        });
    }

    // The data directory is the owner setup's own doing: it creates the
    // directory it writes its configuration into, so a fresh install needs
    // nothing there beforehand (issue #15, "in a few steps"). Only a path
    // that cannot be a directory is a problem.
    if data_dir.exists() && !data_dir.is_dir() {
        problems.push(PrereqProblem {
            problem: format!(
                "{} is not a directory - the owner setup writes its configuration here",
                data_dir.display()
            ),
            fix: "remove that file: the owner setup creates the directory it writes into"
                .to_string(),
        });
    }
    if public_host.is_none() {
        // Loopback mode serves manual TLS material; public mode certifies at
        // start and needs none of these files beforehand.
        for file in ["cert.pem", "key.pem", "noise.key"] {
            if !data_dir.join(file).is_file() {
                problems.push(PrereqProblem {
                    problem: format!(
                        "{}/{} is missing - the loopback owner serves manual TLS material",
                        data_dir.display(),
                        file
                    ),
                    fix: "generate the TLS material the configuration names (docs/MESH.md, \
                          \"Owner setup\"); the certificate's names must cover the server URL \
                          and members must trust its CA"
                        .to_string(),
                });
            }
        }
        if server_url.unwrap_or("").is_empty() {
            problems.push(PrereqProblem {
                problem:
                    "no server URL - the loopback owner serves manual TLS material for one name"
                        .to_string(),
                fix: "pass --server-url https://<name>:<port>, the URL members enroll against"
                    .to_string(),
            });
        }
    }

    if let Some(directory) = directory {
        if !directory.is_dir() {
            problems.push(PrereqProblem {
                problem: format!(
                    "{} is missing - the owner reads its grants and records the owner pointer here",
                    directory.display()
                ),
                fix: "create the rhYdesk directory on this machine: rhydesk init".to_string(),
            });
        }
    }

    problems
}

/// The problems as lines the CLI prints: each problem followed by its fix.
pub fn format_problems(problems: &[PrereqProblem]) -> String {
    let mut out = String::new();
    for problem in problems {
        out.push_str(&format!(
            "  {}\n    fix: {}\n",
            problem.problem, problem.fix
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-prereq-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A fake headscale: any file, with the test computing its hash as the pin.
    fn fake_binary(dir: &Path) -> std::path::PathBuf {
        let binary = dir.join("fake-headscale");
        std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        binary
    }

    fn pin_of(binary: &Path) -> String {
        crate::sha256_of(binary).unwrap()
    }

    fn ready_loopback(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
        let binary = fake_binary(dir);
        let pin = pin_of(&binary);
        let data_dir = dir.join("owner");
        std::fs::create_dir_all(&data_dir).unwrap();
        for file in ["cert.pem", "key.pem", "noise.key"] {
            std::fs::write(data_dir.join(file), b"material").unwrap();
        }
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        (binary, data_dir, pin)
    }

    #[test]
    fn a_complete_loopback_owner_setup_has_no_problems() {
        let dir = temp_dir("complete");
        let (binary, data_dir, pin) = ready_loopback(&dir);
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            Some("https://owner.example:8443"),
            None,
            Some(&dir.join("rhYdesk-directory")),
            &pin,
        );
        assert!(
            problems.is_empty(),
            "a complete setup must pass: {problems:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A fresh install names no data directory (issue #15, "in a few steps"):
    /// the owner setup creates the directory it writes its configuration into,
    /// so the check must not block on one.
    #[test]
    fn a_fresh_install_needs_no_data_directory_of_its_own() {
        let dir = temp_dir("fresh-data-dir");
        let binary = fake_binary(&dir);
        let directory = dir.join("rhYdesk-directory");
        std::fs::create_dir_all(&directory).unwrap();
        let data_dir = dir.join("fresh-owner");
        assert!(
            !data_dir.exists(),
            "the test needs a data directory that does not exist yet"
        );
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            None,
            Some("owner.example"),
            Some(&directory),
            &pin_of(&binary),
        );
        assert!(
            problems.is_empty(),
            "the owner setup creates its own data directory: {problems:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_data_directory_path_that_is_a_file_names_its_fix() {
        let dir = temp_dir("file-data-dir");
        let (binary, _material, pin) = ready_loopback(&dir);
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let problems = check_owner_inputs(
            &binary,
            &blocked,
            Some("https://owner.example:8443"),
            None,
            Some(&dir.join("rhYdesk-directory")),
            &pin,
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.problem.contains("is not a directory")),
            "{:?}",
            problems
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_binary_names_the_fetch_command() {
        let dir = temp_dir("missing-binary");
        let (_binary, data_dir, _pin) = ready_loopback(&dir);
        let problems = check_owner_inputs(
            &dir.join("headscale"),
            &data_dir,
            Some("https://owner.example:8443"),
            None,
            None,
            &pin_of(&dir.join("fake-headscale")),
        );
        assert_eq!(problems.len(), 1);
        assert!(problems[0].problem.contains("missing"), "{:?}", problems);
        assert!(
            problems[0].fix.contains("scripts/fetch-headscale.sh"),
            "{:?}",
            problems
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_binary_that_is_not_the_pin_names_the_expected_hash() {
        let dir = temp_dir("wrong-hash");
        let binary = fake_binary(&dir);
        let data_dir = dir.join("owner");
        std::fs::create_dir_all(&data_dir).unwrap();
        for file in ["cert.pem", "key.pem", "noise.key"] {
            std::fs::write(data_dir.join(file), b"material").unwrap();
        }
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            Some("https://owner.example:8443"),
            None,
            None,
            &"0".repeat(64),
        );
        assert_eq!(problems.len(), 1, "{:?}", problems);
        assert!(
            problems[0].problem.contains(&"0".repeat(64)),
            "the mismatch must name the pin: {:?}",
            problems
        );
        assert!(
            problems[0].fix.contains("scripts/fetch-headscale.sh"),
            "{:?}",
            problems
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_loopback_owner_without_tls_material_names_every_missing_file() {
        let dir = temp_dir("no-tls");
        let binary = fake_binary(&dir);
        let data_dir = dir.join("owner");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(data_dir.join("cert.pem"), b"material").unwrap();
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            Some("https://owner.example:8443"),
            None,
            None,
            &pin_of(&binary),
        );
        let missing: Vec<&str> = problems
            .iter()
            .map(|problem| problem.problem.as_str())
            .collect();
        assert!(
            missing.iter().any(|problem| problem.contains("key.pem")),
            "{:?}",
            problems
        );
        assert!(
            missing.iter().any(|problem| problem.contains("noise.key")),
            "{:?}",
            problems
        );
        assert!(
            !missing.iter().any(|problem| problem.contains("cert.pem")),
            "the present file must not be reported: {:?}",
            problems
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_loopback_owner_without_a_server_url_names_the_flag() {
        let dir = temp_dir("no-url");
        let (binary, data_dir, pin) = ready_loopback(&dir);
        let problems = check_owner_inputs(&binary, &data_dir, None, None, None, &pin);
        assert_eq!(problems.len(), 1, "{:?}", problems);
        assert!(problems[0].fix.contains("--server-url"), "{:?}", problems);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_public_owner_needs_no_manual_tls_material() {
        let dir = temp_dir("public");
        let binary = fake_binary(&dir);
        let data_dir = dir.join("owner");
        std::fs::create_dir_all(&data_dir).unwrap();
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            None,
            Some("owner.example"),
            None,
            &pin_of(&binary),
        );
        assert!(
            problems.is_empty(),
            "public mode certifies at start: {problems:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_rhydesk_directory_names_the_init_command() {
        let dir = temp_dir("no-directory");
        let (binary, data_dir, pin) = ready_loopback(&dir);
        std::fs::remove_dir_all(dir.join("rhYdesk-directory")).unwrap();
        let problems = check_owner_inputs(
            &binary,
            &data_dir,
            Some("https://owner.example:8443"),
            None,
            Some(&dir.join("rhYdesk-directory")),
            &pin,
        );
        assert_eq!(problems.len(), 1, "{:?}", problems);
        assert!(problems[0].fix.contains("rhydesk init"), "{:?}", problems);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_problems_render_one_fix_line_per_problem() {
        let dir = temp_dir("format");
        let problems = check_owner_inputs(
            &dir.join("headscale"),
            &dir,
            None,
            None,
            None,
            &"0".repeat(64),
        );
        let text = format_problems(&problems);
        assert_eq!(text.matches("fix: ").count(), problems.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
