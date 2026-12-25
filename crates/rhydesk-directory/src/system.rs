//! What a computer says about its own system inside the session (issue #5).
//!
//! The value is small on purpose: the operating-system family, the
//! distribution ID and the families it derives from. No version, no kernel —
//! both would only help whoever reads them. It travels only inside the
//! encrypted session, in the controller's session request and the host's consent
//! decision (rhydesk-core's protocol), never in the clear hello, so both sides
//! learn what the other runs.
//!
//! The value arrives from the other side and is untrusted: [`System::clean`]
//! bounds every field before anything reads it, and the logo a screen draws
//! comes from a fixed table keyed by the cleaned value, never from the value
//! itself (AGENTS.md: bounded parse of untrusted input).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The most characters one field of a [`System`] holds. A distribution ID is
/// short; anything longer is not a name but a payload.
pub const SYSTEM_FIELD_MAX_CHARS: usize = 32;

/// The most families a `like` list may name.
pub const SYSTEM_MAX_LIKE: usize = 8;

/// The value every unusable field becomes.
pub const SYSTEM_UNKNOWN: &str = "unknown";

/// The operating-system families rhYdesk draws a shape for.
pub const OS_LINUX: &str = "linux";
pub const OS_WINDOWS: &str = "windows";
pub const OS_MACOS: &str = "macos";
pub const OS_ANDROID: &str = "android";
pub const OS_OTHER: &str = "other";

/// What a computer says about its own system: the family, the distribution and
/// the families it derives from. Spaced has `ID=spaced` with `ID_LIKE=debian`,
/// so its record is `linux`, `spaced`, `["debian"]` — the closest family first.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct System {
    /// The family: one of [`OS_LINUX`], [`OS_WINDOWS`], [`OS_MACOS`],
    /// [`OS_ANDROID`] or [`OS_OTHER`].
    pub os: String,
    /// The distribution ID from `/etc/os-release` (`spaced`, `debian`,
    /// `ubuntu`, `linuxmint`, `fedora`, `arch`, …). For the families that have
    /// no distributions this is the family itself.
    pub distro: String,
    /// The families this system derives from, closest first (`ID_LIKE`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub like: Vec<String>,
}

impl System {
    /// A system with the given family, distribution and families.
    pub fn new(os: impl Into<String>, distro: impl Into<String>, like: Vec<String>) -> Self {
        Self {
            os: os.into(),
            distro: distro.into(),
            like,
        }
    }

    /// The system of a computer that says nothing usable about itself.
    pub fn unknown() -> Self {
        Self::new(SYSTEM_UNKNOWN, SYSTEM_UNKNOWN, Vec::new())
    }

    /// This machine's own system, read the way issue #5 describes: the family
    /// from the target, the distribution from `/etc/os-release` on Linux.
    pub fn local() -> Self {
        if cfg!(target_os = "windows") {
            return Self::new(OS_WINDOWS, OS_WINDOWS, Vec::new());
        }
        if cfg!(target_os = "android") {
            return Self::new(OS_ANDROID, OS_ANDROID, Vec::new());
        }
        if cfg!(target_os = "macos") {
            return Self::new(OS_MACOS, OS_MACOS, Vec::new());
        }
        read_os_release(Path::new("/etc/os-release"))
    }

    /// The bounded copy of this system: every field cleaned to at most
    /// [`SYSTEM_FIELD_MAX_CHARS`] characters of `[a-z0-9._-]`, `like` cut to
    /// [`SYSTEM_MAX_LIKE`] entries, anything unusable becoming
    /// [`SYSTEM_UNKNOWN`].
    pub fn clean(&self) -> Self {
        Self {
            os: clean_field(&self.os),
            distro: clean_field(&self.distro),
            like: clean_like(&self.like),
        }
    }
}

/// One field of a [`System`], bounded and lowercased. Empty, over-long or
/// wholly unusable text becomes [`SYSTEM_UNKNOWN`].
fn clean_field(value: &str) -> String {
    let cleaned: String = value
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        .take(SYSTEM_FIELD_MAX_CHARS)
        .collect();
    if cleaned.is_empty() {
        SYSTEM_UNKNOWN.to_string()
    } else {
        cleaned
    }
}

/// The `like` list of a [`System`]: each entry cleaned, unusable entries
/// dropped, at most [`SYSTEM_MAX_LIKE`] kept, closest first.
fn clean_like(like: &[String]) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for entry in like {
        let entry = clean_field(entry);
        if entry != SYSTEM_UNKNOWN && !cleaned.contains(&entry) {
            cleaned.push(entry);
        }
        if cleaned.len() == SYSTEM_MAX_LIKE {
            break;
        }
    }
    cleaned
}

/// Read a system from an `/etc/os-release` file. A missing or unreadable file,
/// or one without a usable `ID`, gives the Linux family with an unknown
/// distribution: a computer that says nothing about itself still draws as Linux.
pub fn read_os_release(path: &Path) -> System {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return linux_without_distro(),
    };
    let mut id = None;
    let mut id_like = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        let value = unquote(value.trim());
        match key.trim() {
            "ID" if id.is_none() => id = Some(value.to_string()),
            "ID_LIKE" => id_like.extend(
                value
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<String>>(),
            ),
            _ => {}
        }
    }
    let distro = id.unwrap_or_else(|| SYSTEM_UNKNOWN.to_string());
    System::new(OS_LINUX, distro, id_like)
}

/// Linux with no distribution named: what a computer with no readable
/// `/etc/os-release` says about itself.
fn linux_without_distro() -> System {
    System::new(OS_LINUX, SYSTEM_UNKNOWN, Vec::new())
}

/// Strip one layer of matching quotes, as `/etc/os-release` values carry them.
fn unquote(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Spaced `/etc/os-release`, written the way crhy/spaced ships it.
    const SPACED_OS_RELEASE: &str = "NAME=\"Spaced Linux\"\nID=spaced\nID_LIKE=debian\nVERSION=\"12.26.3\"\nPRETTY_NAME=\"Spaced Linux 12.26.3\"\n";

    fn write_os_release(dir: &Path, name: &str, text: &str) -> System {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        read_os_release(&path)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rhYdesk-system-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn spaced_reads_as_linux_spaced_deriving_from_debian() {
        let system = write_os_release(&temp_dir("spaced"), "os-release", SPACED_OS_RELEASE);
        assert_eq!(system.os, OS_LINUX);
        assert_eq!(system.distro, "spaced");
        assert_eq!(system.like, vec!["debian".to_string()]);
    }

    #[test]
    fn the_real_os_release_of_this_machine_is_read() {
        let path = Path::new("/etc/os-release");
        if !path.exists() {
            return;
        }
        let system = read_os_release(path);
        assert_eq!(system.os, OS_LINUX);
        assert_ne!(system.distro, SYSTEM_UNKNOWN, "this machine names its ID");
        assert!(system.like.len() <= SYSTEM_MAX_LIKE);
    }

    #[test]
    fn a_machine_without_an_os_release_is_still_linux() {
        let dir = temp_dir("missing");
        let system = read_os_release(&dir.join("no-such-file"));
        assert_eq!(system.os, OS_LINUX);
        assert_eq!(system.distro, SYSTEM_UNKNOWN);
        assert!(system.like.is_empty());
    }

    #[test]
    fn several_families_are_read_closest_first() {
        let dir = temp_dir("like");
        let system = write_os_release(&dir, "os-release", "ID=arch\nID_LIKE=linux\n");
        assert_eq!(system.distro, "arch");
        assert_eq!(system.like, vec!["linux".to_string()]);
    }

    #[test]
    fn an_untrusted_system_is_bounded_before_use() {
        let flood = System::new(
            "linux".repeat(20),
            "../etc/shadow\u{0}root",
            (0..40).map(|n| format!("family{n}")).collect(),
        );
        let clean = flood.clean();
        assert_eq!(clean.os.len(), SYSTEM_FIELD_MAX_CHARS);
        assert_eq!(clean.os, "linuxlinuxlinuxlinuxlinuxlinuxli");
        // The path separators and the NUL are gone; what is left is a name.
        assert_eq!(clean.distro, "..etcshadowroot");
        assert_eq!(clean.like.len(), SYSTEM_MAX_LIKE);
        assert!(clean
            .like
            .iter()
            .all(|entry| entry.len() <= SYSTEM_FIELD_MAX_CHARS));
        // Uppercase is folded away, so "Debian" arrives as the ID it is.
        assert_eq!(
            System::new(OS_LINUX, "Debian", vec!["Debian".into()])
                .clean()
                .distro,
            "debian"
        );
    }

    #[test]
    fn a_system_that_says_nothing_becomes_unknown() {
        let blank = System::new("", "   ", vec!["".to_string(), "???".to_string()]);
        let clean = blank.clean();
        assert_eq!(clean, System::unknown());
    }

    #[test]
    fn a_clean_system_survives_the_wire_unchanged() {
        let system = System::new(OS_LINUX, "spaced", vec!["debian".to_string()]);
        let round: System = serde_json::from_slice(&serde_json::to_vec(&system).unwrap()).unwrap();
        assert_eq!(round, system);
        // The wire form of a system without families carries no empty list.
        let json = serde_json::to_string(&System::new(OS_WINDOWS, OS_WINDOWS, Vec::new())).unwrap();
        assert_eq!(json, r#"{"os":"windows","distro":"windows"}"#);
    }
}
