//! The owner commands of issue #15 end to end through the shipped
//! `rhydesk-meshd`: the public owner a fresh install starts in a few steps, its
//! prerequisite check, and the member invite that prints the join line.
//!
//! The owner runs the pinned Headscale (`target/headscale`, fetched by
//! `scripts/fetch-headscale.sh` like the rhydesk-tsnet tests) on 127.0.0.1 with
//! throwaway TLS material, never on a public address and never with a third
//! party. No test sleeps unboundedly: every wait polls a bounded deadline.

#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rhydesk_mesh::config::{render_headscale_config, OwnerConfig};
use rhydesk_mesh::policy::render_policy;
use rhydesk_mesh::HEADSCALE_VERSION;

const MESHD: &str = env!("CARGO_BIN_EXE_rhydesk-meshd");

/// A throwaway directory, removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-meshd-{tag}-{}-{nanos}-{}",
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

/// The pinned Headscale, fetched (sha256-verified by the script) when this
/// checkout does not have it yet.
fn headscale_binary() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/headscale");
    let asset = format!(
        "headscale_{}_linux_amd64",
        HEADSCALE_VERSION.trim_start_matches('v')
    );
    let binary = dir.join(&asset);
    if binary.is_file() {
        return binary;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/fetch-headscale.sh");
    let status = Command::new("bash")
        .arg(&script)
        .arg(&dir)
        .status()
        .expect("scripts/fetch-headscale.sh must be runnable");
    assert!(status.success(), "fetch-headscale.sh failed");
    assert!(
        binary.is_file(),
        "the pinned headscale binary must exist after the fetch"
    );
    binary
}

/// A port nothing is listening on: the OS picks it, then we let it go.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Throwaway TLS material for the loopback owner: a CA and a server
/// certificate whose names cover 127.0.0.1, generated with openssl exactly
/// like `crates/rhydesk-tsnet/tests/support` does for the VM gate.
fn tls_material(work: &Path) -> (PathBuf, PathBuf) {
    let tls = work.join("tls");
    fs::create_dir_all(&tls).unwrap();
    let path = |name: &str| tls.join(name).to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let status = Command::new("openssl").args(args).status();
        assert!(
            status.map(|s| s.success()).unwrap_or(false),
            "openssl {args:?} failed - the test needs openssl on PATH"
        );
    };
    run(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "2",
        "-keyout",
        &path("ca.key"),
        "-out",
        &path("ca.pem"),
        "-subj",
        "/CN=rhydesk-mesh-ca",
    ]);
    run(&[
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        &path("key.pem"),
        "-out",
        &path("server.csr"),
        "-subj",
        "/CN=127.0.0.1",
    ]);
    fs::write(
        tls.join("san.ext"),
        "subjectAltName=IP:127.0.0.1,DNS:localhost\n",
    )
    .unwrap();
    run(&[
        "x509",
        "-req",
        "-in",
        &path("server.csr"),
        "-CA",
        &path("ca.pem"),
        "-CAkey",
        &path("ca.key"),
        "-CAcreateserial",
        "-out",
        &path("cert.pem"),
        "-days",
        "2",
        "-extfile",
        &path("san.ext"),
    ]);
    (tls.join("cert.pem"), tls.join("key.pem"))
}

/// Wait until `path` exists, up to 30 seconds.
fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if path.is_file() {
            return fs::read_to_string(path).unwrap();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("{} was never written", path.display());
}

/// The public owner of issue #15 on a fresh install: the data directory does
/// not exist yet, and `owner --public-host` creates it and writes the
/// configuration members enroll against.
#[test]
fn the_public_owner_command_creates_its_data_directory_and_writes_its_configuration() {
    let work = TempDir::new("public-owner");
    let data = work.path().join("owner");
    let directory = work.path().join("rhYdesk-directory");
    fs::create_dir_all(&directory).unwrap();
    let binary = headscale_binary();

    let mut owner = Command::new(MESHD)
        .args([
            "owner",
            "--binary",
            binary.to_str().unwrap(),
            "--data-dir",
            data.to_str().unwrap(),
            "--public-host",
            "owner.example",
            "--directory",
            directory.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let config = wait_for_file(&data.join("config.yaml"));
    assert!(
        config.contains("server_url: \"https://owner.example:443\""),
        "members enroll against the owner's own name:\n{config}"
    );
    assert!(
        config.contains("listen_addr: \"0.0.0.0:443\""),
        "the owner must be reachable from anywhere:\n{config}"
    );
    assert!(
        config.contains("tls_letsencrypt_challenge_type: \"TLS-ALPN-01\""),
        "the certificate comes from Let's Encrypt:\n{config}"
    );
    assert!(
        config.contains("stun_listen_addr: \"0.0.0.0:3478\""),
        "members behind NAT need a public STUN:\n{config}"
    );
    assert!(
        config.contains("urls: []") && !config.contains("tailscale.com"),
        "the embedded DERP region only, no public DERP map:\n{config}"
    );

    // The owner stays beside its server; ending it ends the server too.
    let _ = owner.kill();
    let _ = owner.wait();
}

/// The prerequisite check of the public owner: no manual TLS material, so a
/// fresh install passes it and starts. The loopback owner still names the
/// material it serves.
#[test]
fn the_public_owner_check_needs_no_manual_tls_material() {
    let work = TempDir::new("check");
    let binary = headscale_binary();
    let directory = work.path().join("rhYdesk-directory");
    fs::create_dir_all(&directory).unwrap();

    let public_data = work.path().join("public-owner");
    fs::create_dir_all(&public_data).unwrap();
    let passed = Command::new(MESHD)
        .args([
            "check",
            "--binary",
            binary.to_str().unwrap(),
            "--data-dir",
            public_data.to_str().unwrap(),
            "--public-host",
            "owner.example",
            "--directory",
            directory.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        passed.status.success(),
        "the public owner check must pass: {}",
        String::from_utf8_lossy(&passed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&passed.stdout).contains("prerequisites are met"),
        "stdout: {}",
        String::from_utf8_lossy(&passed.stdout)
    );

    let loopback_data = work.path().join("loopback-owner");
    fs::create_dir_all(&loopback_data).unwrap();
    let refused = Command::new(MESHD)
        .args([
            "check",
            "--binary",
            binary.to_str().unwrap(),
            "--data-dir",
            loopback_data.to_str().unwrap(),
            "--server-url",
            "https://owner.example:8443",
            "--directory",
            directory.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "the loopback owner needs its TLS material"
    );
    let problems = String::from_utf8_lossy(&refused.stderr).into_owned();
    for file in ["cert.pem", "key.pem", "noise.key"] {
        assert!(
            problems.contains(file),
            "the loopback owner must name {file}:\n{problems}"
        );
    }
}

/// Public mode derives the enroll URL and the listener from the owner's name;
/// mixing it with the loopback inputs is refused, never silently resolved.
#[test]
fn the_owner_command_refuses_to_mix_public_mode_with_the_loopback_inputs() {
    let work = TempDir::new("flags");
    let binary = headscale_binary();
    let directory = work.path().join("rhYdesk-directory");
    fs::create_dir_all(&directory).unwrap();
    let data = work.path().join("owner");
    fs::create_dir_all(&data).unwrap();

    let run = |extra: &[&str]| {
        Command::new(MESHD)
            .args([
                "owner",
                "--binary",
                binary.to_str().unwrap(),
                "--data-dir",
                data.to_str().unwrap(),
                "--directory",
                directory.to_str().unwrap(),
            ])
            .args(extra)
            .output()
            .unwrap()
    };

    let mixed = run(&[
        "--public-host",
        "owner.example",
        "--server-url",
        "https://x:8443",
    ]);
    assert!(!mixed.status.success());
    assert!(
        String::from_utf8_lossy(&mixed.stderr).contains("drop --server-url"),
        "stderr: {}",
        String::from_utf8_lossy(&mixed.stderr)
    );

    let listened = run(&["--public-host", "owner.example", "--listen", "0.0.0.0:8443"]);
    assert!(!listened.status.success());
    assert!(
        String::from_utf8_lossy(&listened.stderr).contains("drop --listen"),
        "stderr: {}",
        String::from_utf8_lossy(&listened.stderr)
    );

    let neither = run(&[]);
    assert!(!neither.status.success());
    assert!(
        String::from_utf8_lossy(&neither.stderr).contains("--server-url or --public-host"),
        "stderr: {}",
        String::from_utf8_lossy(&neither.stderr)
    );
}

/// The member invite end to end: a real loopback owner is serving, and
/// `invite-member` creates one user and one single-use key through the pinned
/// CLI and prints the exact line the member runs.
#[test]
fn the_invite_member_command_prints_the_line_the_member_runs() {
    let work = TempDir::new("invite");
    let binary = headscale_binary();
    let data = work.path().join("owner");
    fs::create_dir_all(&data).unwrap();
    let (cert, key) = tls_material(work.path());
    fs::copy(&cert, data.join("cert.pem")).unwrap();
    fs::copy(&key, data.join("key.pem")).unwrap();

    let http = free_port();
    let grpc = free_port();
    let stun = free_port();
    let config = render_headscale_config(&OwnerConfig::new(
        format!("https://127.0.0.1:{http}"),
        &data,
    ))
    .replace("127.0.0.1:8443", &format!("127.0.0.1:{http}"))
    .replace("127.0.0.1:15043", &format!("127.0.0.1:{grpc}"))
    .replace("127.0.0.1:13478", &format!("127.0.0.1:{stun}"));
    let config_path = data.join("config.yaml");
    fs::write(&config_path, &config).unwrap();
    fs::write(data.join("policy.hujson"), render_policy(&[])).unwrap();

    let mut owner: Child = Command::new(&binary)
        .args(["serve", "-c", config_path.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let probe = Command::new(&binary)
            .args([
                "-c",
                config_path.to_str().unwrap(),
                "-o",
                "json",
                "users",
                "list",
            ])
            .output();
        if probe.map(|out| out.status.success()).unwrap_or(false) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the loopback owner never became ready"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    let invited = Command::new(MESHD)
        .args([
            "invite-member",
            "--name",
            "laptop",
            "--binary",
            binary.to_str().unwrap(),
            "--data-dir",
            data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let _ = owner.kill();
    let _ = owner.wait();

    assert!(
        invited.status.success(),
        "the invite must succeed: {}",
        String::from_utf8_lossy(&invited.stderr)
    );
    let command = String::from_utf8_lossy(&invited.stdout).trim().to_string();
    assert!(
        command.starts_with(&format!(
            "sudo tailscale up --login-server https://127.0.0.1:{http} --authkey "
        )) && command.ends_with("--hostname laptop --accept-dns=false"),
        "the member's exact join line: {command}"
    );
    let key = command
        .split("--authkey ")
        .nth(1)
        .and_then(|rest| rest.split(" --hostname").next())
        .unwrap_or_default();
    assert!(
        key.len() > 20,
        "a single-use preauth key must be printed: {command}"
    );
}
