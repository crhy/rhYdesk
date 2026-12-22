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

use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use rhydesk_mesh::config::{render_headscale_config, OwnerConfig};
use rhydesk_mesh::spawn_pinned;

mod support;
use support::*;

/// The test port both members may reach each other on (the ACL admits it).
const TEST_PORT: u16 = 24583;
/// The loopback control plane port, away from the owner PC's real 8443.
const CONTROL_PORT: u16 = 18443;
const GRPC_PORT: u16 = 18444;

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
