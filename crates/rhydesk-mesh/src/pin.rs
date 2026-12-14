//! The pinned Headscale release: the version and sha256 recorded in the repo
//! ([`crate::HEADSCALE_PIN_FILE`]), and the runtime check the owner PC runs
//! before it ever executes the binary.
//!
//! The constants mirror the pin file; the test below proves they agree, so
//! bumping one without the other fails the gate.

use std::path::Path;

use crate::{sha256_of, MeshError};

/// The pinned Headscale release (must match `headscale.pin`).
pub const HEADSCALE_VERSION: &str = "v0.29.8";

/// The pinned release asset sha256 (must match `headscale.pin`).
pub const HEADSCALE_SHA256: &str =
    "4f55dc066924bdc234a4b300c7330df4fbd89d42ba180176b6335d4a3c19759b";

/// Verify that `path` is the pinned binary: its sha256 must equal
/// [`HEADSCALE_SHA256`]. A tampered, truncated or swapped binary fails here,
/// before the owner PC runs anything.
pub fn verify_binary(path: &Path, expected: &str) -> Result<(), MeshError> {
    let found = sha256_of(path)?;
    if found == expected {
        return Ok(());
    }
    Err(MeshError::HashMismatch {
        path: path.to_path_buf(),
        expected: expected.to_string(),
        found,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HEADSCALE_PIN_FILE;

    fn pin_value(key: &str) -> String {
        HEADSCALE_PIN_FILE
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{key} = ")))
            .next()
            .unwrap_or_else(|| panic!("pin file has no {key}"))
            .to_string()
    }

    #[test]
    fn the_pinned_constants_match_the_recorded_pin_file() {
        assert_eq!(HEADSCALE_VERSION, pin_value("version"));
        assert_eq!(HEADSCALE_SHA256, pin_value("sha256"));
        assert_eq!(HEADSCALE_SHA256.len(), 64);
    }

    #[test]
    fn verification_accepts_a_binary_whose_hash_matches() {
        let dir = std::env::temp_dir().join(format!("mesh-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("fake-headscale");
        std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        let expected = sha256_of(&binary).unwrap();
        verify_binary(&binary, &expected).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verification_refuses_a_tampered_binary() {
        let dir = std::env::temp_dir().join(format!("mesh-pin-tamper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pristine = dir.join("pristine-headscale");
        let tampered = dir.join("tampered-headscale");
        std::fs::write(&pristine, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(&tampered, b"#!/bin/sh\nexit 1\n").unwrap();
        let expected = sha256_of(&pristine).unwrap();
        match verify_binary(&tampered, &expected) {
            Err(MeshError::HashMismatch { found, .. }) => {
                assert_ne!(found, expected, "the tampered hash must differ");
            }
            other => panic!("a tampered binary must be refused, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
