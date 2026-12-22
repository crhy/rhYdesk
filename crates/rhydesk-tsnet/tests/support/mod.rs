//! What the loopback Headscale tests share: throwaway TLS material, the pinned
//! binary and its CLI, and the one re-exec that puts the owner CA into the
//! environment before the Go runtime starts.

// Each test binary uses its own part of this file.
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rhydesk_mesh::HEADSCALE_VERSION;

/// Marks the re-exec'd run: the work directory (with the TLS material the
/// first run generated) travels through the environment.
pub const WORK_ENV: &str = "RHYDESK_TSNET_TEST_WORK";

/// The first run: hand the re-exec'd process the work directory and the CA
/// in SSL_CERT_FILE at startup, then report the child's status as ours.
pub fn reexec_with_ca(work: &Path) -> ! {
    let ca = work.join("tls").join("ca.pem");
    let exe = std::env::current_exe().expect("the test binary must know its own path");
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let status = Command::new(exe)
        .args(&args)
        .env("SSL_CERT_FILE", &ca)
        .env(WORK_ENV, work)
        .status()
        .expect("the re-exec'd test run must start");
    std::fs::remove_dir_all(work).ok();
    std::process::exit(status.code().unwrap_or(1));
}

/// The work directory for one run: under target/ (the repo's build area,
/// never /tmp which is RAM on this machine), unique per run. Canonicalised,
/// and kept short: headscale's unix socket path must fit the kernel's
/// 108-byte sun_path limit, and target/ is a symlink on this machine.
pub fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/rd58a")
        .join(format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// The throwaway TLS material: a CA and a server certificate whose names
/// cover 127.0.0.1 and localhost, generated with openssl exactly like
/// scripts/vm/mesh-gate.sh does for the VM gate.
pub struct Tls {
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
}

pub fn generate_tls_material(work: &Path) {
    let tls = work.join("tls");
    std::fs::create_dir_all(&tls).unwrap();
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
    std::fs::write(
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
}

/// The pinned Headscale binary, fetched (sha256-verified by the script) if
/// this checkout does not have it yet.
pub fn headscale_binary() -> PathBuf {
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

/// Wait until the owner's Headscale answers the CLI (its unix socket up).
pub fn wait_ready(binary: &Path, config: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if probe_cli(binary, config).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("the owner's loopback Headscale never became ready");
}

/// The CLI as a readiness probe: `None` until the owner's socket answers.
pub fn probe_cli(binary: &Path, config: &Path) -> Option<()> {
    let output = Command::new(binary)
        .arg("-c")
        .arg(config)
        .arg("-o")
        .arg("json")
        .arg("users")
        .arg("list")
        .output()
        .ok()?;
    output.status.success().then_some(())
}

/// One mesh user and one single-use preauth key, like the owner PC's invite.
pub fn preauth_key(binary: &Path, config: &Path, name: &str) -> String {
    let created = headscale_cli(binary, config, &["users", "create", name]);
    let user = serde_json::from_str::<serde_json::Value>(&created)
        .unwrap_or_else(|e| panic!("headscale users create ({e}): {created}"));
    let user_id = user
        .get("id")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| panic!("the headscale CLI did not report the user's id: {created}"));
    let key = headscale_cli(
        binary,
        config,
        &[
            "preauthkeys",
            "create",
            "--user",
            &user_id.to_string(),
            "--expiration",
            "24h",
        ],
    );
    let key = serde_json::from_str::<serde_json::Value>(&key)
        .unwrap_or_else(|e| panic!("headscale preauthkeys create ({e}): {key}"));
    key.get("key")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| panic!("the headscale CLI did not report the preauth key: {key}"))
}

/// Run the headscale CLI and require success.
pub fn headscale_cli(binary: &Path, config: &Path, args: &[&str]) -> String {
    let output = Command::new(binary)
        .arg("-c")
        .arg(config)
        .arg("-o")
        .arg("json")
        .args(args)
        .output()
        .expect("the headscale CLI must run");
    assert!(
        output.status.success(),
        "headscale {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
