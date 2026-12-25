//! End-to-end pairing: two `rhydesk` processes in temporary data directories
//! on 127.0.0.1 pair over the real transport. Both ends must show the same
//! verification phrase, the host approves a proving claim without asking
//! (issue #39), and both list each other afterwards. A recording proxy proves the pairing secret never rides
//! in the clear before the Noise handshake; a denied claimant leaves the
//! invitation usable; an approved device recovers its receipt without a new
//! invitation; wrong words, a reused invitation and a revoked device are all
//! refused. No test sleeps: every read blocks on the process pipes, and a
//! hung host exits by itself when its share window closes.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rhydesk_core::messages::{SessionMessage, SessionOutcome};
use rhydesk_core::preface::{
    read_preface, write_preface, ClientPreface, HostPreface, PREFACE_VERSION,
};
use rhydesk_identity::Identity;
use rhydesk_invite::{seal_proof, Invitation, SECRET_LEN};
use rhydesk_transport::{connect, SessionConfig, StaticKeys};

const BIN: &str = env!("CARGO_BIN_EXE_rhydesk");

/// A valid BIP-39 phrase that is not the issued envelope's words.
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

/// A spawned `rhydesk` process with its output pipes connected.
struct Proc {
    child: Child,
    stdout: BufReader<std::process::ChildStdout>,
    stderr: BufReader<std::process::ChildStderr>,
}

impl Proc {
    fn new(mut child: Child) -> Self {
        Self {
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

/// Every environment variable `data_dir()` consults, so a test's identity and
/// directory stay inside its own temporary directory on every platform. Windows
/// reads `LOCALAPPDATA` alone (rhydesk_cli::data_dir, task rd29); leaving it at
/// the runner's value made the tests share one data directory and one install
/// identity, so a device revoked by one test was refused by all of them.
fn data_env(command: &mut Command, dir: &Path) {
    command
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .env("LOCALAPPDATA", dir);
}

fn spawn(dir: &Path, args: &[&str]) -> Proc {
    let mut command = Command::new(BIN);
    data_env(&mut command, dir);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Proc::new(command.spawn().expect("spawn rhydesk"))
}

/// Run a short-lived command to completion and report its outputs.
fn run(dir: &Path, args: &[&str]) -> (String, String, bool) {
    let mut command = Command::new(BIN);
    data_env(&mut command, dir);
    let output = command.args(args).output().expect("run rhydesk");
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

/// The device ID from a host `approved <name> (<id>)` line (the claimant's).
fn device_id_from(line: &str) -> String {
    let rest = line.trim_start_matches("approved ");
    rest.rsplit_once('(')
        .map(|(_, tail)| tail.trim().trim_end_matches(')').trim().to_string())
        .unwrap_or_default()
}

/// The device ID from a client `paired with <alias> (<id>)` line (the host's).
fn host_id_from(line: &str) -> String {
    let rest = line.trim_start_matches("paired with ");
    rest.rsplit_once('(')
        .map(|(_, tail)| tail.trim().trim_end_matches(')').trim().to_string())
        .unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A raw claimant that completes the preface and the handshake but seals its
/// possession proof over a different secret: the host refuses it inside the
/// session and the returned reason is the host's denial.
fn claim_with_wrong_proof(host_arg: &str, invitation: &Invitation) -> String {
    let identity = Identity::generate();
    let keys = StaticKeys::generate();
    let mut stream = TcpStream::connect(host_arg).expect("connect to the host");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    let preface = ClientPreface {
        v: PREFACE_VERSION,
        public_key: hex(identity.public_key().as_bytes()),
        invitation: Some(invitation.id().to_hex()),
        receipt: None,
    };
    write_preface(&mut stream, &preface).expect("the preface is written");
    let bytes = read_preface(&mut stream).expect("the host answers");
    let host_preface: HostPreface = serde_json::from_slice(&bytes).expect("a host preface");
    assert_eq!(host_preface.invitation, Some(invitation.id().to_hex()));
    let config = SessionConfig::new(*invitation.host_public_key())
        .with_remote_static_key(invitation.host_static_key());
    let mut session = connect(&identity, &keys, &config, stream).expect("the handshake");
    let wrong_secret = [9u8; SECRET_LEN];
    let proof = seal_proof(&wrong_secret, session.handshake_hash());
    let message = SessionMessage {
        r#type: "pair".to_string(),
        name: Some("Laptop".to_string()),
        proof: Some(hex(&proof)),
    };
    session
        .send(&serde_json::to_vec(&message).expect("the message encodes"))
        .expect("the pair message is sent");
    let mut buffer = Vec::new();
    session.recv(&mut buffer).expect("the host decides");
    let outcome: SessionOutcome = serde_json::from_slice(&buffer).expect("the decision decodes");
    outcome.reason.unwrap_or_else(|| "approved".to_string())
}

/// A recording TCP proxy between the client and the host: every byte that
/// crosses is captured, so a test can prove what rode in the clear.
fn start_proxy(host: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let capture = Arc::new(Mutex::new(Vec::new()));
    let returned_capture = Arc::clone(&capture);
    let handle = std::thread::spawn(move || {
        let (client, _) = listener.accept().expect("the proxy accepts one client");
        let mut upstream = TcpStream::connect(host).expect("the proxy reaches the host");
        // Each direction gets its own handle on the socket: the forward
        // thread reads the client and writes the upstream clone, the main
        // loop reads the upstream and writes the client clone.
        let mut client_out = client.try_clone().expect("clone the client stream");
        let mut forward_upstream = upstream.try_clone().expect("clone the upstream stream");

        // Client -> host, recording every byte.
        let forward_capture = Arc::clone(&capture);
        let to_host = std::thread::spawn(move || {
            let mut client = client;
            let mut buffer = [0u8; 4096];
            loop {
                match client.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        forward_capture
                            .lock()
                            .unwrap()
                            .extend_from_slice(&buffer[..count]);
                        if forward_upstream.write_all(&buffer[..count]).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = client.shutdown(Shutdown::Write);
        });

        // Host -> client, recording every byte.
        let mut buffer = [0u8; 4096];
        loop {
            match upstream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    capture.lock().unwrap().extend_from_slice(&buffer[..count]);
                    if client_out.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = client_out.shutdown(Shutdown::Write);
        let _ = to_host.join();
    });
    (addr, returned_capture, handle)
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

    // Issue #39: the host never asks. The approval stands on the proof alone.
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");

    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the client must succeed: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    assert!(
        stdout.contains("scope: view, control, clipboard"),
        "{stdout}"
    );
    host.kill();

    // The host saved the client and issued its grant; the client saved the host.
    let list = run_ok(host_dir.path(), &["list"]);
    assert!(list.contains("Laptop"), "{list}");
    let access = run_ok(host_dir.path(), &["access"]);
    assert!(access.contains("Laptop"), "{access}");
    assert!(access.contains("active"), "{access}");
    assert!(access.contains("view, control, clipboard"), "{access}");
    let client_list = run_ok(client_dir.path(), &["list"]);
    assert!(client_list.contains("Studio"), "{client_list}");
}

/// Issue #39: a valid QR code is the permission. A claim that proves the
/// secret is approved at once without the host waiting for an answer, and the
/// grant carries view, control and clipboard.
#[test]
fn a_valid_qr_pairs_without_the_host_answering() {
    let host_dir = TempDir::new("auto-host");
    let client_dir = TempDir::new("auto-client");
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
    host.read_until("verification phrase: ");
    client.read_until("verification phrase: ");

    // Nothing is written to the host's stdin: the proof alone approves.
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");
    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the client must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    assert!(
        stdout.contains("scope: view, control, clipboard"),
        "{stdout}"
    );
    host.kill();
}

#[test]
fn the_host_labels_the_claimant_with_the_name_its_machine_record_chose() {
    // Issue #16: `add` without --name used to send the hostname, so the host
    // labelled the claimant "bigboy". The install's machine.json carries the
    // display name first run chose, and that is what the claimant sends.
    let host_dir = TempDir::new("label-host");
    let client_dir = TempDir::new("label-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);
    fs::write(
        client_dir.path().join("rhydesk").join("machine.json"),
        br#"{"version":1,"display_name":"Road laptop","incoming_enabled":true,"theme":"system"}"#,
    )
    .unwrap();

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_arg = format!("127.0.0.1:{port}");

    let mut client = spawn(
        client_dir.path(),
        &["add", qr.as_str(), "--host", host_arg.as_str()],
    );

    let host_phrase = phrase_of(&host.read_until("verification phrase: "));
    let client_phrase = phrase_of(&client.read_until("verification phrase: "));
    assert_eq!(
        host_phrase, client_phrase,
        "both ends must show the same phrase"
    );

    let approved = host.read_until("approved ");
    assert!(
        approved.contains("Road laptop"),
        "the host must label the claimant with its machine name: {approved}"
    );

    let (_stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the client must succeed: {stderr}");
    host.kill();

    let access = run_ok(host_dir.path(), &["access"]);
    assert!(access.contains("Road laptop"), "{access}");
}

#[test]
fn protected_words_round_trip_and_wrong_words_leave_the_invitation_usable() {
    let host_dir = TempDir::new("words-host");
    let client_dir = TempDir::new("words-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", true);
    let port = listen_port(&host.read_until("listening on "));
    let envelope_qr = qr_text(&host.read_until("qr: "));
    let real_words = words_text(&host.read_until("words: "));
    let host_arg = format!("127.0.0.1:{port}");

    // A wrong guess is refused on the client before anything reaches the
    // host: the envelope cannot be opened, and nothing about the pairing
    // leaks to stdout.
    let (stdout, stderr, ok) = run(
        client_dir.path(),
        &[
            "add",
            envelope_qr.as_str(),
            "--words",
            WRONG_WORDS,
            "--host",
            host_arg.as_str(),
        ],
    );
    assert!(!ok, "the wrong words must fail");
    assert!(stderr.contains("envelope cannot be opened"), "{stderr}");
    assert!(
        stdout.is_empty(),
        "a refused claim prints nothing: {stdout}"
    );

    // The real words still pair: the wrong guess did not consume the
    // single-use invitation.
    let mut client = spawn(
        client_dir.path(),
        &[
            "add",
            envelope_qr.as_str(),
            "--words",
            real_words.as_str(),
            "--host",
            host_arg.as_str(),
            "--name",
            "Laptop",
        ],
    );
    host.read_until("verification phrase: ");
    client.read_until("verification phrase: ");
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");
    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the real words must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    host.kill();
}

#[test]
fn words_without_a_protected_qr_is_an_argument_error() {
    let dir = TempDir::new("args");
    run_ok(dir.path(), &["init"]);

    // Words with no QR at all.
    let (_, stderr, ok) = run(dir.path(), &["add", "--words", WRONG_WORDS]);
    assert!(!ok, "words without a QR must fail");
    assert!(stderr.contains("pass the invitation QR text"), "{stderr}");

    // Words with a Quick QR: the Quick QR carries no envelope to unlock.
    let (_, stderr, ok) = run(
        dir.path(),
        &["add", "RHYD1:not-a-real-qr", "--words", WRONG_WORDS],
    );
    assert!(!ok, "words with a Quick QR must fail");
    assert!(
        stderr.contains("--words belongs to a protected invitation QR"),
        "{stderr}"
    );

    // A protected QR without its words.
    let (_, stderr, ok) = run(dir.path(), &["add", "RHYD1P:not-a-real-envelope"]);
    assert!(!ok, "a protected QR without words must fail");
    assert!(
        stderr.contains("a protected invitation needs --words"),
        "{stderr}"
    );
}

#[test]
fn a_denied_claimant_leaves_the_invitation_usable() {
    let host_dir = TempDir::new("deny-host");
    let client_dir = TempDir::new("deny-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_arg = format!("127.0.0.1:{port}");
    let invitation = rhydesk_invite::decode_qr(&qr).expect("the QR decodes");

    // The first claimant proves nothing real: its proof is sealed over a
    // different secret, so the host refuses it inside the session.
    let reason = claim_with_wrong_proof(&host_arg, &invitation);
    assert_eq!(reason, "possession proof does not verify");
    let refused = host.read_until("claim refused: ");
    assert!(
        refused.contains("possession proof does not verify"),
        "{refused}"
    );

    // The invitation was not consumed: a second claimant still pairs.
    let mut second = spawn(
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
    second.read_until("verification phrase: ");
    let approved = host.read_until("approved ");
    assert!(approved.contains("Laptop"), "{approved}");
    let (_, stderr, ok) = second.wait_output();
    assert!(ok, "the second claim must pair: {stderr}");
    host.kill();
}

#[test]
fn the_pairing_secret_never_rides_before_the_noise_handshake() {
    let host_dir = TempDir::new("secret-host");
    let client_dir = TempDir::new("secret-client");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    let mut host = start_share(host_dir.path(), "Studio", false);
    let port = listen_port(&host.read_until("listening on "));
    let qr = qr_text(&host.read_until("qr: "));
    let host_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let (proxy_addr, capture, proxy) = start_proxy(host_addr);

    // The signed QR itself tells the test which bytes must never appear.
    let invitation = rhydesk_invite::decode_qr(&qr).expect("the QR decodes");
    let id_hex = invitation.id().to_hex();
    let secret_hex = hex(invitation.pairing_secret());

    let mut client = spawn(
        client_dir.path(),
        &[
            "add",
            qr.as_str(),
            "--host",
            proxy_addr.to_string().as_str(),
            "--name",
            "Laptop",
        ],
    );
    host.read_until("verification phrase: ");
    client.read_until("verification phrase: ");
    host.read_until("approved ");
    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the client must pair through the proxy: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");
    host.kill();
    proxy
        .join()
        .expect("the proxy finishes when both ends close");

    let bytes = capture.lock().unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains(&id_hex),
        "the plaintext preface carries the invitation ID"
    );
    assert!(
        !text.contains(&secret_hex),
        "the pairing secret must never ride in the clear"
    );
}

#[test]
fn receipt_recovery_returns_the_granted_scope_and_stops_after_revoke() {
    let host_dir = TempDir::new("receipt-host");
    let client_dir = TempDir::new("receipt-client");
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
    let approved = host.read_until("approved ");
    let client_device = device_id_from(&approved);
    assert!(!client_device.is_empty(), "{approved}");
    let (stdout, stderr, ok) = first.wait_output();
    assert!(ok, "the first claim must pair: {stderr}");
    let host_device = host_id_from(
        stdout
            .lines()
            .find(|line| line.starts_with("paired with"))
            .unwrap_or_default(),
    );
    assert!(!host_device.is_empty(), "{stdout}");

    // The approved device re-fetches its receipt without a new invitation:
    // it pins the stored host key and proves its own key in the session.
    let receipt = run_ok(client_dir.path(), &["receipt", host_device.as_str()]);
    assert!(
        receipt.contains(&format!("receipt for {host_device}")),
        "{receipt}"
    );
    assert!(
        receipt.contains("scope: view, control, clipboard"),
        "{receipt}"
    );

    // After revoke the same device can no longer recover its receipt.
    run_ok(host_dir.path(), &["revoke", client_device.as_str()]);
    let (_, stderr, ok) = run(client_dir.path(), &["receipt", host_device.as_str()]);
    assert!(!ok, "a revoked device must not recover its receipt");
    assert!(
        stderr.contains("failed to fill whole buffer"),
        "the refusal is silence: the connection closes with no reply, {stderr}"
    );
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
    host.read_until("approved ");
    let (stdout, stderr, ok) = first.wait_output();
    assert!(ok, "the first claim must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");

    // Exactly one destination can redeem an invitation; the copy fails. The
    // host peeks the invitation before the handshake, so the copy is refused
    // without burning anything.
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
        stderr.contains("failed to fill whole buffer"),
        "the refusal is silence: the connection closes with no reply, {stderr}"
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
    let approved = host.read_until("approved ");
    let client_device = device_id_from(&approved);
    assert!(!client_device.is_empty(), "{approved}");
    let (stdout, stderr, ok) = first.wait_output();
    assert!(ok, "the first claim must pair: {stderr}");
    assert!(stdout.contains("paired with Studio"), "{stdout}");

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
    assert!(
        stderr.contains("failed to fill whole buffer"),
        "the refusal is silence: the connection closes with no reply, {stderr}"
    );
    let refused = host2.read_until("claim refused: ");
    assert!(refused.contains("access revoked"), "{refused}");
    host2.kill();
    host.kill();
}
