//! The three-device end-to-end flow of task rd25: a host daemon, the phone's
//! wallet and a client, three identities over loopback. The host shares a
//! card into the wallet; the wallet sends it to the client as a signed
//! bundle QR; the client imports it - the desktop lands as Pending with the
//! bundle's endpoint hint as a route candidate - and connects over that route
//! alone. The host shows consent for the new client (no prior grant), the
//! approval creates the grant through rd21's store, and the client controls
//! the host. Then the wallet is gone (phone off) and the client reconnects
//! without it: the pinned static key and the grant carry the second session.
//! No test sleeps: every read blocks on the process pipes, and a session ends
//! only when its daemon is stopped.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rhydesk_directory::{Computers, SystemClock};
use rhydesk_identity::{Identity, Vault};
use rhydesk_invite::{EndpointHint, FakeClock, InvitationBook, IssueSpec, Mode, Permissions};
use rhydesk_transport::StaticKeys;
use rhydesk_wallet::{Selection, Wallet};

const CLI: &str = env!("CARGO_BIN_EXE_rhydesk");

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
            "rhydesk-wallet-flow-{tag}-{}-{}-{nanos}",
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

/// A spawned process with all three pipes connected.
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

/// Spawn one of the test binaries with an isolated environment: its own data
/// directory, no X display (the daemon streams no frames and injects no
/// input; the client falls back to the terminal viewer), and piped stdio.
fn spawn(bin: &Path, dir: &Path, args: &[&str]) -> Proc {
    let mut command = Command::new(bin);
    command
        .args(args)
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .env_remove("DISPLAY")
        .env_remove("XAUTHORITY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Proc::new(command.spawn().expect("spawn the test binary"))
}

/// Spawn the host daemon in `dir` on the given port.
fn spawn_daemon(dir: &Path, port: &str) -> Proc {
    let daemon = daemon_bin();
    spawn(&daemon, dir, &["--port", port])
}

/// Spawn the CLI in `dir`.
fn spawn_cli(dir: &Path, args: &[&str]) -> Proc {
    spawn(Path::new(CLI), dir, args)
}

/// Run a short-lived CLI command to completion; it must succeed.
fn run_ok(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(CLI)
        .args(args)
        .env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .output()
        .expect("run rhydesk");
    assert!(
        output.status.success(),
        "`rhydesk {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The daemon binary, next to the CLI in the same target directory.
fn daemon_bin() -> PathBuf {
    let bin = Path::new(CLI)
        .parent()
        .expect("the CLI binary has a parent directory")
        .join("rhydeskd");
    assert!(
        bin.exists(),
        "rhydeskd is not built; run `cargo test --workspace` so the daemon crate builds too"
    );
    bin
}

fn listen_port(line: &str) -> u16 {
    let addr = line.trim_start_matches("rhydeskd listening on ");
    addr.rsplit(':')
        .next()
        .unwrap_or("")
        .trim()
        .parse()
        .expect("a listening port")
}

/// The device ID from a daemon `approved <name> (<id>) ...` line (the
/// controller's).
fn device_id_from(line: &str) -> String {
    let rest = line.trim_start_matches("approved ");
    let after_paren = rest
        .split_once('(')
        .map_or("", |(_, tail)| tail)
        .split_once(')')
        .map_or("", |(head, _)| head);
    after_paren.to_string()
}

#[test]
fn a_wallet_imported_desktop_connects_by_first_contact_and_survives_the_phone() {
    let host_dir = TempDir::new("host");
    let client_dir = TempDir::new("client");
    let wallet_dir = TempDir::new("wallet");
    run_ok(host_dir.path(), &["init"]);
    run_ok(client_dir.path(), &["init"]);

    // The host daemon listens on an ephemeral port; the line names it. The
    // same port serves the second daemon below: a restarted daemon keeps the
    // port, exactly as the sysvinit service does, so the remembered route
    // survives the phone's absence.
    let mut daemon = spawn_daemon(host_dir.path(), "0");
    let port = listen_port(&daemon.read_until("rhydeskd listening on "));

    // The host's identity and static key, as `init` wrote them: the
    // invitation the wallet receives carries the same public keys the daemon
    // presents on every session.
    let (host_identity, host_secret) = Vault::new(host_dir.path().join("rhydesk"))
        .load()
        .expect("the host identity");
    let host_static = *StaticKeys::from_secret_bytes(host_secret).public();

    // H shares a card into W: an invitation whose hint is the daemon's real
    // endpoint. The wallet keeps only the public card; the pairing secret is
    // dropped (the wallet API never reads it).
    let invitation = InvitationBook::new()
        .issue(
            &host_identity,
            &host_static,
            &FakeClock::new(0),
            &IssueSpec {
                mode: Mode::Quick,
                display_name: "Studio PC".to_string(),
                hints: vec![EndpointHint::new(IpAddr::from([127, 0, 0, 1]), port)],
                expires_in_secs: 300,
                permissions: Permissions::VIEW | Permissions::CONTROL,
            },
        )
        .expect("the invitation issues");
    let mut wallet = Wallet::open(wallet_dir.path()).expect("the wallet opens");
    wallet
        .add_from_invitation(&invitation)
        .expect("the card lands");

    // W sends the card to C as a signed bundle QR, stamped on the wall clock
    // so the bundle is fresh when C imports it.
    let phone = Identity::generate();
    let bundle = wallet
        .bundle(Selection::All, &phone, &SystemClock)
        .expect("the bundle signs");
    let qr = bundle.qr_text().expect("a one-entry bundle fits in one QR");

    // C imports the bundle: the desktop lands as Pending with the hint as a
    // route candidate. Nothing is dialed and no pairing happens.
    let imported = run_ok(client_dir.path(), &["add", qr.as_str()]);
    assert!(
        imported.contains("wallet bundle imported: 1 added, 0 already present"),
        "{imported}"
    );

    // Pending at the data level: no grant reference, no pinned static key,
    // never authenticated - and the hint is a route candidate. The CLI never
    // shows the word Pending; the outgoing list shows the record and its route.
    let computers = Computers::open(client_dir.path().join("rhydesk")).expect("the list opens");
    let record = computers
        .get(host_identity.device_id())
        .expect("the imported desktop");
    assert_eq!(record.grant_ref(), None);
    assert_eq!(record.static_key(), &[0u8; 32]);
    assert_eq!(record.last_authenticated(), None);
    assert!(record.routes().contains(&format!("127.0.0.1:{port}")));
    let list = run_ok(client_dir.path(), &["list"]);
    assert!(list.contains("Studio PC"), "{list}");
    assert!(list.contains("never"), "{list}");

    // C connects over the imported route alone - no --host, no pairing. The
    // host shows consent for the new client (no prior grant), the host says
    // yes, and C controls H.
    let mut client = spawn_cli(
        client_dir.path(),
        &["connect", "Studio PC", "--name", "Road phone"],
    );
    let prompt = daemon.read_until("Allow ");
    assert!(prompt.contains("Road phone"), "{prompt}");
    assert!(prompt.contains("view, control"), "{prompt}");
    daemon.write_line("y\n");
    let approved = daemon.read_until("approved ");
    assert!(approved.contains("Road phone"), "{approved}");
    let client_device = device_id_from(&approved);
    assert!(!client_device.is_empty(), "{approved}");
    let connected = client.read_until("connected to ");
    assert!(
        connected.contains(&format!("Studio PC ({})", host_identity.device_id())),
        "{connected}"
    );
    assert!(connected.contains("scope: view, control"), "{connected}");

    // The phone is not needed for the session itself: end it by stopping the
    // daemon (the strip's documented stop path) and the client reports the end.
    daemon.kill();
    let (stdout, stderr, ok) = client.wait_output();
    assert!(ok, "the first connection must succeed: {stderr}");
    assert!(stdout.contains("session ended"), "{stdout}");

    // H's approval created the grant through rd21's store: it is durable and
    // labelled with the name the request carried.
    let access = run_ok(host_dir.path(), &["access"]);
    assert!(access.contains("Road phone"), "{access}");
    assert!(access.contains(&client_device), "{access}");
    assert!(access.contains("active"), "{access}");
    assert!(access.contains("view, control"), "{access}");

    // C pinned the host's static key the handshake proved, remembered the
    // route it connected through, and authenticated.
    let computers = Computers::open(client_dir.path().join("rhydesk")).expect("the list opens");
    let record = computers
        .get(host_identity.device_id())
        .expect("the host record");
    assert_eq!(record.static_key(), &host_static);
    assert!(record.last_authenticated().is_some());
    assert!(record.routes().contains(&format!("127.0.0.1:{port}")));

    // W is gone (phone off): C reconnects without it. The stored pin and the
    // existing grant carry the session - the host still asks, and the approval
    // runs under the grant the first contact created; nothing is re-paired and
    // nothing is re-issued.
    fs::remove_dir_all(wallet_dir.path()).expect("the phone's wallet is gone");
    let mut daemon2 = spawn_daemon(host_dir.path(), &port.to_string());
    daemon2.read_until("rhydeskd listening on ");
    let mut client2 = spawn_cli(
        client_dir.path(),
        &["connect", "Studio PC", "--name", "Road phone"],
    );
    let prompt2 = daemon2.read_until("Allow ");
    assert!(prompt2.contains("Road phone"), "{prompt2}");
    daemon2.write_line("y\n");
    daemon2.read_until("approved ");
    let connected2 = client2.read_until("connected to ");
    assert!(connected2.contains("scope: view, control"), "{connected2}");
    daemon2.kill();
    let (stdout2, stderr2, ok2) = client2.wait_output();
    assert!(
        ok2,
        "the reconnect without the phone must succeed: {stderr2}"
    );
    assert!(stdout2.contains("session ended"), "{stdout2}");

    // The grant is still the one the first contact created: one entry, active.
    let access = run_ok(host_dir.path(), &["access"]);
    assert!(access.contains("Road phone"), "{access}");
    assert!(access.contains(&client_device), "{access}");
    assert!(access.contains("active"), "{access}");
}
