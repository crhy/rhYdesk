//! The name `add` sends for the claimant (issue #16): the display name the
//! install's first run chose, so the host labels the claimant with a name a
//! person picked instead of the machine's hostname ("bigboy"). A record with no
//! usable name falls back to the hostname, as before.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rhydesk_cli::{claimant_name, local_hostname};

/// A temporary data directory, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-claimant-{tag}-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_machine(dir: &Path, record: &str) {
    fs::write(dir.join("machine.json"), record).unwrap();
}

#[test]
fn the_claimant_is_labelled_with_the_name_first_run_chose() {
    let dir = TempDir::new("chosen");
    write_machine(
        dir.path(),
        r#"{"version":1,"display_name":"Road laptop","incoming_enabled":true,"theme":"system"}"#,
    );
    assert_eq!(claimant_name(dir.path()), "Road laptop");
}

#[test]
fn a_machine_record_with_no_usable_name_falls_back_to_the_hostname() {
    let missing = TempDir::new("missing");
    assert_eq!(claimant_name(missing.path()), local_hostname());

    let blank = TempDir::new("blank");
    write_machine(
        blank.path(),
        r#"{"version":1,"display_name":"   ","incoming_enabled":true,"theme":"system"}"#,
    );
    assert_eq!(claimant_name(blank.path()), local_hostname());

    // A record the reader cannot make sense of is no reason to fail a pairing.
    let broken = TempDir::new("broken");
    fs::write(broken.path().join("machine.json"), b"not json").unwrap();
    assert_eq!(claimant_name(broken.path()), local_hostname());
}
