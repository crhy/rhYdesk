//! The embedded mesh client's loopback gate (task rd58a, issue #26, feature
//! `integration`): two tsnet nodes, the owner's own Headscale on the loopback
//! interface, and one byte exchange over the mesh - the whole owner rule in
//! one test.
//!
//! The test stands up exactly what the owner PC runs: a loopback Headscale
//! (pinned v0.29.8, sha256-verified before it runs) with the configuration
//! rhydesk-mesh renders - embedded DERP on the owner's machine only, no
//! public DERP map - plus a test-only ACL that admits the two test members on
//! the test port. The TLS material is a throwaway CA and server certificate
//! for 127.0.0.1, the same shape scripts/vm/mesh-gate.sh generates. Nothing
//! outside this machine is contacted, and no key is ever printed.
//!
//! The test re-execs itself once: the Go runtime inside libtailscale
//! snapshots the process environment at startup (Go's os.Getenv never sees a
//! later setenv), and tsnet exposes no public root-CA field, so the owner CA
//! has to be in SSL_CERT_FILE before the process starts. The first run
//! generates the throwaway TLS material and re-execs with it set; the
//! re-exec'd run does the actual gate.
//!
//! Run it with:
//!
//!     cargo test -p rhydesk-tsnet --features integration
//!
//! after `bash scripts/fetch-headscale.sh` (the test fetches the pinned
//! binary itself if it is missing).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rhydesk_mesh::config::{render_headscale_config, OwnerConfig};
use rhydesk_mesh::{spawn_pinned, HEADSCALE_VERSION};

/// The test port both members may reach each other on (the ACL admits it).
const TEST_PORT: u16 = 24583;
/// The loopback control plane port, away from the owner PC's real 8443.
const CONTROL_PORT: u16 = 18443;
const GRPC_PORT: u16 = 18444;
/// Marks the re-exec'd run: the work directory (with the TLS material the
/// first run generated) travels through the environment.
const WORK_ENV: &str = "RHYDESK_TSNET_TEST_WORK";

/// The whole gate in one test: two nodes join the owner's Headscale, one
/// listens, the other dials it over 100.64.x.x and they exchange bytes; then
/// the listener's node is expired and the dial must fail cleanly.
#[test]
fn two_embedded_nodes_exchange_bytes_over_the_owner_loopback_headscale() {
    if let Some(work) = std::env::var_os(WORK_ENV) {
        run_gate(PathBuf::from(work));
        return;
    }
    let work = work_dir();
    generate_tls_material(&work);
    reexec_with_ca(&work);
}

/// The first run: hand the re-exec'd process the work directory and the CA
/// in SSL_CERT_FILE at startup, then report the child's status as ours.
fn reexec_with_ca(work: &Path) -> ! {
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

/// The re-exec'd run: the actual gate, in the work directory the first run
/// prepared (TLS material included).
fn run_gate(work: PathBuf) {
    let mut guard = Guard {
        child: None,
        work: work.clone(),
    };
    let tls = Tls {
        ca: work.join("tls").join("ca.pem"),
        cert: work.join("tls").join("cert.pem"),
        key: work.join("tls").join("key.pem"),
    };

    // The owner setup: rhydesk-mesh's loopback configuration, on ports away
    // from the owner PC's real mesh, with a test-only ACL for the two test
    // members. The config rhydesk-mesh renders points at the TLS material and
    // the test ACL; everything else (noise key, DERP key, database) the
    // pinned headscale generates itself on first start, exactly like the
    // owner PC does.
    let owner_dir = work.join("owner");
    std::fs::create_dir_all(&owner_dir).unwrap();
    let mut config = OwnerConfig::new(
        format!("https://127.0.0.1:{CONTROL_PORT}"),
        owner_dir.clone(),
    );
    config.listen_addr = format!("127.0.0.1:{CONTROL_PORT}");
    config.grpc_listen_addr = format!("127.0.0.1:{GRPC_PORT}");
    std::fs::write(
        owner_dir.join("config.yaml"),
        render_headscale_config(&config),
    )
    .unwrap();
    std::fs::write(owner_dir.join("policy.hujson"), test_policy()).unwrap();
    std::fs::copy(tls.cert, owner_dir.join("cert.pem")).unwrap();
    std::fs::copy(tls.key, owner_dir.join("key.pem")).unwrap();

    // The pinned Headscale, verified before it runs (spawn_pinned checks the
    // sha256 from crates/rhydesk-mesh/headscale.pin).
    let headscale = headscale_binary();
    let config_path = owner_dir.join("config.yaml");
    guard.child = Some(spawn_pinned(&headscale, &config_path).unwrap());
    wait_ready(&headscale, &config_path);

    // One mesh user and one single-use preauth key per test member, through
    // the headscale CLI on the owner's unix socket - the same flow the owner
    // PC's invite uses (rhydesk-mesh::invite_member). The keys never reach a
    // log: they go straight into the embedded client.
    let key_a = preauth_key(&headscale, &config_path, "mesh-a");
    let key_b = preauth_key(&headscale, &config_path, "mesh-b");

    // SSL_CERT_FILE is already in this process's environment (the re-exec set
    // it at startup): the Go runtime inside libtailscale trusts the owner CA
    // through it, which is the only root-CA channel tsnet offers.
    let control_url = format!("https://127.0.0.1:{CONTROL_PORT}");
    let node_a = rhydesk_tsnet::start(&work.join("state-a"), "mesh-a", &control_url, &key_a)
        .expect("the first embedded node must join the owner's mesh");
    let ip_a = node_a
        .ip4()
        .expect("the first node must have a tailnet address");
    assert!(
        ip_a.octets()[0] == 100,
        "the tailnet address must be in the owner's 100.64.0.0/10 range, got {ip_a}"
    );
    let listener = node_a
        .listen_tcp(TEST_PORT)
        .expect("the first node must be able to listen on the mesh");

    let node_b = rhydesk_tsnet::start(&work.join("state-b"), "mesh-b", &control_url, &key_b)
        .expect("the second embedded node must join the owner's mesh");

    // The exchange: B dials A over the tailnet address and they trade bytes.
    // A's accept runs on its own thread while B writes.
    let accept = std::thread::spawn(move || {
        let mut conn = listener.accept().expect("A must accept B's connection");
        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).expect("A must read B's bytes");
        conn.write_all(&buf[..n]).expect("A must echo B's bytes");
    });
    let mut b = node_b
        .dial_tcp(&format!("{ip_a}:{TEST_PORT}"))
        .expect("B must be able to dial A over the mesh");
    b.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    b.write_all(b"rhYdesk-mesh").expect("B must write");
    let mut echoed = [0u8; 64];
    let n = read_upto(&mut b, &mut echoed, b"rhYdesk-mesh".len());
    accept.join().expect("A's accept thread must not panic");
    assert_eq!(
        &echoed[..n],
        b"rhYdesk-mesh",
        "the bytes must survive the mesh unchanged"
    );
    drop(b);

    // The owner revokes the listener's node: expiring it forces
    // reauthentication, and until it re-registers B's dial must fail - the
    // clean-error rule. Polling covers the moment the netmap update lands;
    // a dial that still succeeds means the node is still up.
    let node_id = node_id_for_ip(&headscale, &config_path, ip_a);
    headscale_cli(
        &headscale,
        &config_path,
        &["nodes", "expire", "-i", &node_id],
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut dial_error = None;
    while Instant::now() < deadline {
        match node_b.dial_tcp(&format!("{ip_a}:{TEST_PORT}")) {
            Err(error) => {
                dial_error = Some(error);
                break;
            }
            Ok(mut stream) => {
                // Still reachable: drain whatever the peer sends and keep
                // waiting for the expiry to land.
                stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                let mut probe = [0u8; 1];
                let _ = stream.read(&mut probe);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(
        dial_error.is_some(),
        "an expired node must stop answering dials cleanly"
    );

    node_a.close().expect("the first node must close cleanly");
    node_b.close().expect("the second node must close cleanly");
    drop(guard);
}

/// The test-only ACL: the two test members may reach each other on the test
/// port, TCP only - the same shape rhydesk-mesh renders from a directory
/// grant, widened from the desk port to the test port for the spike.
fn test_policy() -> String {
    format!(
        concat!(
            "{{\n  \"acls\": [\n",
            "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
            "      \"src\": [\"mesh-a@\"],\n      \"dst\": [\"mesh-b@:{port}\"]\n    }},\n",
            "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n",
            "      \"src\": [\"mesh-b@\"],\n      \"dst\": [\"mesh-a@:{port}\"]\n    }}\n",
            "  ]\n}}\n"
        ),
        port = TEST_PORT
    )
}

/// The work directory for one run: under target/ (the repo's build area,
/// never /tmp which is RAM on this machine), unique per run. Canonicalised,
/// and kept short: headscale's unix socket path must fit the kernel's
/// 108-byte sun_path limit, and target/ is a symlink on this machine.
fn work_dir() -> PathBuf {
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
struct Tls {
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
}

fn generate_tls_material(work: &Path) {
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

/// Wait until the owner's Headscale answers the CLI (its unix socket up).
fn wait_ready(binary: &Path, config: &Path) {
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
fn probe_cli(binary: &Path, config: &Path) -> Option<()> {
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
fn preauth_key(binary: &Path, config: &Path, name: &str) -> String {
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
fn headscale_cli(binary: &Path, config: &Path, args: &[&str]) -> String {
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

/// The identifier of the node whose addresses contain `ip`, as `nodes expire`
/// takes it.
fn node_id_for_ip(binary: &Path, config: &Path, ip: Ipv4Addr) -> String {
    let listing = headscale_cli(binary, config, &["nodes", "list"]);
    let value: serde_json::Value = serde_json::from_str(&listing).expect("nodes list must be JSON");
    let needle = ip.to_string();
    find_node_id(&value, &needle)
        .unwrap_or_else(|| panic!("no node with address {needle} in {listing}"))
}

/// Walk the nodes-list JSON looking for the node whose any string field
/// carries the address; headscale's node JSON field names differ across
/// versions, so the search is by content, not by schema.
fn find_node_id(value: &serde_json::Value, needle: &str) -> Option<String> {
    match value {
        serde_json::Value::Array(items) => items.iter().find_map(|item| find_node_id(item, needle)),
        serde_json::Value::Object(map) => {
            let hit = map.values().any(|v| match v {
                serde_json::Value::String(s) => s.contains(needle),
                serde_json::Value::Array(items) => items
                    .iter()
                    .any(|v| v.as_str().map(|s| s.contains(needle)).unwrap_or(false)),
                _ => false,
            });
            if !hit {
                return None;
            }
            map.get("id").and_then(|v| match v {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
        }
        _ => None,
    }
}

/// Read until `want` bytes arrive or the peer stops sending.
fn read_upto(stream: &mut std::net::TcpStream, buf: &mut [u8], want: usize) -> usize {
    let mut total = 0;
    while total < want && total < buf.len() {
        match stream.read(&mut buf[total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
    total
}

/// Keeps the headscale child alive until the test ends.
struct Guard {
    child: Option<Child>,
    work: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.work);
    }
}
