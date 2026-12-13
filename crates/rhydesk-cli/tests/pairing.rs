//! End-to-end pairing: two `rhydesk` processes in temporary data directories
//! on 127.0.0.1 pair over the real transport. Both ends must show the same
//! verification phrase, the host answers the stdin prompt, and both list each
//! other afterwards. Wrong words, a reused invitation and a revoked device are
//! all refused. No test sleeps: every read blocks on the process pipes, and a
//! hung host exits by itself when its share window closes.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_rhydesk");

/// A valid BIP-39 phrase that is not the issued invitation's secret.
const WRONG_WORDS: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

/// The share window of every test host, in seconds; a hung host exits by
/// itself so no test can block forever.
const WINDOW_SECS: &str = "20";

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
            "rhydesk-pairing-{tag}-{}-{}-{nanos}",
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

/// A spawned `rhydesk` process with all three pipes connected.
struct Proc {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    stderr: BufReader<std::process::ChildStderr>,
}

impl Proc {
    fn new(mut child: Child) -> Self {
        Self {
            stdin: child.stdin.take().expect("stdin is piped"),
            stdout: BufReader::new(child.stdout.take().expect("stdout is piped")),
            stderr: BufReader::new(child.stderr.take().expect("stderr is piped")),
            child,
        }
    }

    /// Read lines until one starts with `prefix`; the lines seen on the way are
    /// reported if the process ends first.
    fn read_until(&mut self, prefix: &str) -> String {
        let mut seen = Vec::new();
        loop {
            let mut line = String::new();
            match self.stdout.read_line(&mut line) {
                Ok(0) => self.fail_eof(prefix, &seen),
                Ok(_) => {
                    if line.starts_with(prefix) {
                        return line;
                    }
                    seen.push(line);
                }
                Err(error) => panic!("read error: {error}"),
            }
        }
    }

    fn fail_eof(&mut self, prefix: &str, seen: &[String]) -> ! {
        let status = self.child.wait().expect("wait for the child");
        let mut stderr = String::new();
        let _ = self.stderr.read_to_string(&mut stderr);
        panic!(
            "expected a line starting {prefix:?}; the stream ended after {seen:?}; \
             status: {status}; stderr: {stderr}"
        );
    }

    fn write_line(&mut self, text: &str) {
        self.stdin.write_all(text.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    /// Collect everything the process still writes, then reap it.
    fn wait_output(mut self) -> (String, String, bool) {
        let mut stdout = String::new();
        let mut stderr = String::new();
        self.stdout.read_to_string(&mut stdout).unwrap();
        self.stderr.read_to_string(&mut stderr).unwrap();
        let status = self.child.wait().unwrap();
        (stdout, stderr, status.success())
    }

    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(dir: &Path, args: &[&str]) -> Proc {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Proc::new(command.spawn().expect("spawn rhydesk"))
}

/// Run a short-lived command to completion and report its outputs.
fn run(dir: &Path, args: &[&str]) -> (String, String, bool) {
    let output = Command::new(BIN)
        .args(args)
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .output()
        .expect("run rhydesk");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

fn run_ok(dir: &Path, args: &[&str]) -> String {
    let (stdout, stderr, ok) = run(dir, args);
    assert!(ok, "`rhydesk {}` failed: {stderr}", args.join(" "));
    stdout
}

/// Start `share` on port 0 with the test's share window.
fn start_share(dir: &Path, name: &str, words: bool) -> Proc {
    let mut args: Vec<String> = vec![
        "share".into(),
        "--port".into(),
        "0".into(),
        "--timeout".into(),
        WINDOW_SECS.into(),
        "--name".into(),
        name.into(),
    ];
    if words {
        args.push("--words".into());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    spawn(dir, &refs)
}

fn listen_port(line: &str) -> u16 {
    let addr = line.trim_start_matches("listening on ");
    let port = addr.rsplit(':').next().unwrap_or("").trim();
    port.parse().expect("a listening port")
}

fn qr_text(line: &str) -> String {
    line.trim_start_matches("qr: ").trim_end().to_string()
}

fn words_text(line: &str) -> String {
    line.trim_start_matches("words: ").trim_end().to_string()
}

fn phrase_of(line: &str) -> String {
    line.trim_start_matches("verification phrase: ")
        .trim_end()
        .to_string()
}

fn device_id_from(line: &str) -> String {
    let rest = line.trim_start_matches("approved ");
    rest.rsplit_once('(')
        .map(|(_, tail)| tail.trim().trim_end_matches(')').trim().to_string())
        .unwrap_or_default()
}

#[test]
fn pair_both_ends_show_the_same_phrase_and_list_each_other() {
    let host_dir = TempDir::new("pair-host");
    let client_dir = TempDir::new("pair-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_arg = format!("127.0.0.1:{port}");

    let mut client = spawn(
        client_dir.path(),
        &[
            "add",
            qr.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );

    // Both ends derive the same five-word phrase; the human compares them.
    let host_phrase = phrase_of(&host.read_until("verification phrase: "));
    let client_phrase = phrase_of(&client.read_until("verification phrase: "));
    assert_eq!(
        host_phrase, client_phrase,
        "both ends must show the same phrase"
    );

    host.write_line("y\n");
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");

    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the client must succeed: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    assert!(stdout.contains("scope: view, control"), "{stdout}");
    host.kill();

    // The host saved the client and issued its grant; the client saved the host.
    let list = run_ok(host_dir.path(), &["list"]);
    assert!(list.contains("Laptop"), "{list}");
    let access = run_ok(host_dir.path(), &["access"]);
    assert!(access.contains("Laptop"), "{access}");
    assert!(access.contains("active"), "{access}");
    assert!(access.contains("view, control"), "{access}");
    let client_list = run_ok(client_dir.path(), &["list"]);
    assert!(client_list.contains("Studio"), "{client_list}");
}

#[test]
fn wrong_words_fail_without_burning_the_invitation() {
    let host_dir = TempDir::new("words-host");
    let client_dir = TempDir::new("words-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", true);
    let port = listen_port(&host.read_until("listening on "));
    let real_words = words_text(&host.read_until("words: "));
    let host_arg = format!("127.0.0.1:{port}");

    // A wrong guess is refused, and nothing about the pairing leaks to stdout.
    let (stdout, stderr, ok) = run(
        client_dir.path(),
        &["add", "--words", WRONG_WORDS, "--host", host_arg.as_str()],
    );
    assert!(!ok, "the wrong words must fail");
    assert!(
        stderr.contains("words do not match the issued invitation"),
        "{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "a refused claim prints nothing: {stdout}"
    );
    let refused = host.read_until("claim refused: ");
    assert!(refused.contains("words do not match"), "{refused}");

    // The real words still pair: the wrong guess did not consume the
    // single-use invitation.
    let client = spawn(
        client_dir.path(),
        &[
            "add",
            "--words",
            real_words.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    host.write_line("y\n");
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");
    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the real words must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    host.kill();
}

#[test]
fn a_reused_invitation_is_rejected() {
    let host_dir = TempDir::new("reuse-host");
    let client_dir = TempDir::new("reuse-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_arg = format!("127.0.0.1:{port}");

    // The first claim pairs.
    let mut first = spawn(
        client_dir.path(),
        &[
            "add",
            qr.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    host.read_until("verification phrase: ");
    first.read_until("verification phrase: ");
    host.write_line("y\n");
    host.read_until("approved ");
    let (stdout, stderr, ok) = first.wait_output();
    assert!(ok, "the first claim must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");

    // Exactly one destination can redeem an invitation; the copy fails.
    let (_, stderr, ok) = run(
        client_dir.path(),
        &[
            "add",
            qr.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    assert!(!ok, "the reused invitation must fail");
    assert!(
        stderr.contains("invitation was already redeemed"),
        "{stderr}"
    );
    let refused = host.read_until("claim refused: ");
    assert!(
        refused.contains("invitation was already redeemed"),
        "{refused}"
    );
    host.kill();
}

#[test]
fn a_revoked_device_is_refused_even_with_a_fresh_invitation() {
    let host_dir = TempDir::new("revoke-host");
    let client_dir = TempDir::new("revoke-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_arg = format!("127.0.0.1:{port}");

    let mut first = spawn(
        client_dir.path(),
        &[
            "add",
            qr.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    host.read_until("verification phrase: ");
    first.read_until("verification phrase: ");
    host.write_line("y\n");
    let approved = host.read_until("approved ");
    let client_device = device_id_from(&approved);
    assert!(!client_device.is_empty(), "{approved}");
    let (stdout, stderr, ok) = first.wait_output();
    assert!(ok, "the first claim must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    host.kill();

    // Revoke the client on the host.
    let revoked = run_ok(host_dir.path(), &["revoke", client_device.as_str()]);
    assert!(!revoked.contains("no active grant"), "{revoked}");
    assert!(revoked.contains("revoked"), "{revoked}");

    // A fresh QR from the same host still refuses the revoked device.
    let mut host2 = start_share(host_dir.path(), "Studio", false);
    let port2 = listen_port(&host2.read_until("listening on "));
    let qr2 = qr_text(&host2.read_until("qr: "));
    let host2_arg = format!("127.0.0.1:{port2}");

    let (_, stderr, ok) = run(
        client_dir.path(),
        &[
            "add",
            qr2.as_str(),
            "--host",
            host2_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    assert!(!ok, "the revoked device must be refused");
    assert!(stderr.contains("access revoked"), "{stderr}");
    let refused = host2.read_until("claim refused: ");
    assert!(refused.contains("access revoked"), "{refused}");
    host2.kill();
}
