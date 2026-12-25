//! Task rz2 step 6: when a paired computer cannot be reached, `connect` gives a
//! normal person a plain sentence instead of a raw socket error. The peer is
//! paired with a route to a closed port, so every candidate refuses at once and
//! the resolve race gives up within its few seconds; the sentence lands on
//! stdout while the technical detail still goes to stderr.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use rhydesk_directory::{Computers, PeerRecord, Platform};
use rhydesk_identity::Identity;
use rhydesk_transport::StaticKeys;

const BIN: &str = env!("CARGO_BIN_EXE_rhydesk");

/// A temporary data directory, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-connect-unreachable-{tag}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("the temp dir is created");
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

/// Run a short-lived command to completion and report its outputs.
fn run(dir: &Path, args: &[&str]) -> (String, String, bool) {
    let mut command = Command::new(BIN);
    command
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .env("LOCALAPPDATA", dir);
    let output = command.args(args).output().expect("run rhydesk");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

#[test]
fn an_unreachable_computer_gets_a_plain_sentence_not_a_socket_error() {
    let dir = TempDir::new("unreachable");
    run(dir.path(), &["init"]);

    // A paired peer whose only remembered route is a closed loopback port: the
    // dial refuses at once, so the race gives up immediately and the sentence is
    // not delayed by the search window.
    let host = Identity::generate();
    let static_keys = StaticKeys::generate();
    let mut computers = Computers::open(dir.path().join("rhydesk")).expect("the list opens");
    computers
        .add(PeerRecord::new(
            *host.device_id(),
            *host.public_key().as_bytes(),
            *static_keys.public(),
            "gone",
            "gone",
            Platform::Linux,
        ))
        .expect("the peer is saved");
    let route = SocketAddr::from(([127, 0, 0, 1], 1));
    computers
        .add_route(host.device_id(), &route.to_string())
        .expect("the route is remembered");

    let (stdout, stderr, ok) = run(dir.path(), &["connect", "gone"]);
    assert!(!ok, "connecting to a dead route must fail");
    assert!(
        stdout.contains("Could not reach gone"),
        "the plain sentence names the computer: {stdout}"
    );
    assert!(
        stdout.contains("router is not forwarding"),
        "the sentence says why the connection may fail: {stdout}"
    );
    assert!(
        !stderr.is_empty(),
        "the technical detail still goes to stderr: {stderr}"
    );
}
