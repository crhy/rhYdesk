//! The phone-side enrollment gate (issue #27, feature `integration`): a phone
//! scans a version-3 share QR whose mesh invite points at a real loopback
//! Headscale owner, joins it in-process through the real [`TsnetMeshClient`]
//! (libtailscale/tsnet - no fake), and completes the link over the mesh-invite
//! QR. This is the seam the unit tests cover with a fake mesh client and the
//! tsnet crate covers with raw tsnet calls, but never the two together: the
//! FFI wallet join driving a real owner.
//!
//! The owner is exactly what the owner PC runs: a loopback Headscale (pinned
//! v0.29.8, sha256-verified) with the configuration rhydesk-mesh renders, a
//! throwaway CA and server certificate for 127.0.0.1. The test re-execs itself
//! once so the owner CA is in `SSL_CERT_FILE` before the Go runtime inside
//! libtailscale starts (tsnet exposes no root-CA field; Go snapshots the
//! environment at startup). Nothing outside this machine is contacted, and no
//! key is ever printed.
//!
//! Run it with:
//!
//!     cargo test -p rhydesk-ffi --features integration
//!
//! after `bash scripts/fetch-headscale.sh` (the test fetches the pinned binary
//! itself if it is missing).

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use rhydesk_ffi::complete_first_run_in;
use rhydesk_ffi::meshjoin::{status as mesh_status, TsnetMeshClient, MESH_PHASE_JOINED};
use rhydesk_ffi::wallet::{
    join_link_in_with_mesh, link_status, start_link_with_invitation_in, wallet_link_approve,
    wallet_link_cancel, LINK_PHASE_LINKED, LINK_PHASE_PHRASE, LINK_PHASE_WAITING, RUN_LOCK,
};
use rhydesk_identity::Vault;
use rhydesk_invite::{
    EndpointHint, InvitationBook, IssueSpec, MeshInvite, Mode, MonotonicClock, Permissions,
    MAX_EXPIRY_SECS,
};
use rhydesk_mesh::config::{render_headscale_config, OwnerConfig};
use rhydesk_mesh::{spawn_pinned, HEADSCALE_VERSION};
use rhydesk_transport::StaticKeys;
use zeroize::Zeroize;

/// The loopback control plane ports, away from the owner PC's real mesh.
const CONTROL_PORT: u16 = 18443;
const GRPC_PORT: u16 = 18444;
/// The mesh user the phone enrolls as, and the single-use key that admits it.
const MESH_USER: &str = "phone-enroll01";
/// How long the test waits for the link to complete: the real tsnet join plus
/// the race plus pairing, bounded, never unbounded.
const TEST_DEADLINE: Duration = Duration::from_secs(60);

/// Marks the re-exec'd run: the work directory (with the TLS material the
/// first run generated) travels through the environment.
const WORK_ENV: &str = "RHYDESK_FFI_ENROLLMENT_WORK";

/// The whole gate in one test: a phone joins a real loopback owner through the
/// real embedded mesh client and completes a link over the mesh-invite QR.
#[test]
fn a_phone_enrolls_against_a_real_loopback_owner_and_links_over_the_mesh() {
    let _lock = RUN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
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

    // The owner setup: rhydesk-mesh's loopback configuration, on ports away
    // from the owner PC's real mesh. The rendered config points at the TLS
    // material; everything else (noise key, DERP key, database) the pinned
    // headscale generates itself on first start.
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
    std::fs::write(owner_dir.join("policy.hujson"), "{\n  \"acls\": []\n}\n").unwrap();
    std::fs::copy(
        work.join("tls").join("cert.pem"),
        owner_dir.join("cert.pem"),
    )
    .unwrap();
    std::fs::copy(work.join("tls").join("key.pem"), owner_dir.join("key.pem")).unwrap();

    // The pinned Headscale, verified before it runs.
    let headscale = headscale_binary();
    let config_path = owner_dir.join("config.yaml");
    guard.child = Some(spawn_pinned(&headscale, &config_path).unwrap());
    wait_ready(&headscale, &config_path);

    // One mesh user and one single-use preauth key for the phone, through the
    // headscale CLI on the owner's unix socket - the flow the owner PC's invite
    // uses. The key never reaches a log: it goes straight into the invitation.
    let auth_key = preauth_key(&headscale, &config_path, MESH_USER);

    // The host: first-run its directory, issue a version-3 Quick invitation
    // carrying the owner's mesh invite, and listen on loopback.
    let computer_dir = work.join("computer");
    std::fs::create_dir_all(&computer_dir).unwrap();
    complete_first_run_in(&computer_dir, "Office PC").unwrap();
    let (identity, mut static_secret) = Vault::new(&computer_dir).load().unwrap();
    let keys = StaticKeys::from_secret_bytes(static_secret);
    static_secret.zeroize();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let book = InvitationBook::new();
    let invitation = book
        .issue(
            &identity,
            keys.public(),
            &MonotonicClock::new(),
            &IssueSpec {
                mode: Mode::Quick,
                display_name: "Office PC".to_string(),
                hints: vec![EndpointHint::new(
                    std::net::IpAddr::from(Ipv4Addr::LOCALHOST),
                    addr.port(),
                )],
                expires_in_secs: MAX_EXPIRY_SECS,
                permissions: Permissions::VIEW | Permissions::CONTROL,
                mesh_invite: Some(MeshInvite::new(
                    format!("https://127.0.0.1:{CONTROL_PORT}"),
                    auth_key.clone(),
                )),
            },
        )
        .unwrap();
    let host = start_link_with_invitation_in(
        &computer_dir,
        listener,
        std::sync::Arc::new(identity),
        std::sync::Arc::new(keys),
        book,
        invitation,
    )
    .unwrap();
    assert_eq!(host.phase, LINK_PHASE_WAITING);

    // The phone: first-run its directory, scan the QR. The join runs the real
    // mesh join first (TsnetMeshClient -> rhydesk_tsnet::start against the
    // loopback owner), then races the LAN candidate over loopback.
    let phone_dir = work.join("phone");
    std::fs::create_dir_all(&phone_dir).unwrap();
    complete_first_run_in(&phone_dir, "Pixel").unwrap();
    let join = join_link_in_with_mesh(
        &phone_dir,
        host.qr_text.as_deref().unwrap(),
        None,
        lan_dial,
        Some(std::sync::Arc::new(TsnetMeshClient::new(&phone_dir))),
    )
    .unwrap();
    assert_eq!(join.phase, LINK_PHASE_WAITING);

    spin_until("both devices show the phrase", || {
        link_status().phase == LINK_PHASE_PHRASE
    });
    wallet_link_approve("yes").unwrap();
    spin_until("the link completes over the mesh", || {
        link_status().phase == LINK_PHASE_LINKED
    });

    // The phone joined the owner's real mesh: the membership record holds the
    // public values only - the login server and the phone's own 100.64 address -
    // and never the single-use auth key.
    let status = mesh_status(&phone_dir);
    assert_eq!(
        status.phase, MESH_PHASE_JOINED,
        "the phone must report joined"
    );
    let address = status
        .address
        .expect("a joined phone must have a mesh address");
    assert!(
        in_owner_range(&address),
        "the mesh address must be in the owner's 100.64.0.0/10 range, got {address}"
    );
    let record = std::fs::read_to_string(phone_dir.join("mesh-join.json")).unwrap();
    assert!(record.contains(&format!("https://127.0.0.1:{CONTROL_PORT}")));
    assert!(record.contains(&address));
    assert!(
        !record.contains(&auth_key),
        "the auth key rode in the record"
    );

    // The owner knows the phone: the mesh user shows up in the owner's user list.
    let users = headscale_cli(&headscale, &config_path, &["users", "list"]);
    assert!(
        users.contains(MESH_USER),
        "the owner must know the enrolled mesh user, got {users}"
    );

    wallet_link_cancel().unwrap();
}

/// The LAN dialer the join race uses for the loopback candidate: the same
/// bounded connect the real path uses.
fn lan_dial(addr: SocketAddr) -> std::io::Result<TcpStream> {
    rhydesk_cli::connect_bounded(addr, Duration::from_secs(rhydesk_cli::CONNECT_TIMEOUT_SECS))
}

/// Whether `address` is in the owner's 100.64.0.0/10 range.
fn in_owner_range(address: &str) -> bool {
    let parts: Vec<u8> = address.split('.').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [100, second, _, _] => (64..=127).contains(second),
        _ => false,
    }
}

/// Spin until `check` holds, bounded by [`TEST_DEADLINE`]; never sleeps longer
/// than the deadline.
fn spin_until(label: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + TEST_DEADLINE;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::yield_now();
    }
}

/// The first run: hand the re-exec'd process the work directory and the CA in
/// SSL_CERT_FILE at startup, then report the child's status as ours.
fn reexec_with_ca(work: &Path) -> ! {
    let ca = work.join("tls").join("ca.pem");
    let exe = std::env::current_exe().expect("the test binary must know its own path");
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let status = std::process::Command::new(exe)
        .args(&args)
        .env("SSL_CERT_FILE", &ca)
        .env(WORK_ENV, work)
        .status()
        .expect("the re-exec'd test run must start");
    std::fs::remove_dir_all(work).ok();
    std::process::exit(status.code().unwrap_or(1));
}

/// The work directory for one run: under target/ (the repo's build area, never
/// /tmp which is RAM on this machine), unique per run, canonicalised and short.
fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/xd27-enrollment")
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

/// The throwaway TLS material: a CA and a server certificate whose names cover
/// 127.0.0.1 and localhost, generated with openssl.
fn generate_tls_material(work: &Path) {
    let tls = work.join("tls");
    std::fs::create_dir_all(&tls).unwrap();
    let path = |name: &str| tls.join(name).to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let status = std::process::Command::new("openssl").args(args).status();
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

/// The pinned Headscale binary, fetched (sha256-verified) if missing.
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
    let status = std::process::Command::new("bash")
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
        if headscale_cli(binary, config, &["users", "list"])
            .parse::<serde_json::Value>()
            .is_ok()
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("the owner's loopback Headscale never became ready");
}

/// One mesh user and one single-use preauth key, like the owner PC's invite.
fn preauth_key(binary: &Path, config: &Path, name: &str) -> String {
    let created = headscale_cli(binary, config, &["users", "create", name]);
    let user: serde_json::Value =
        serde_json::from_str(&created).unwrap_or_else(|e| panic!("users create ({e}): {created}"));
    let user_id = user
        .get("id")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| panic!("the CLI did not report the user's id: {created}"));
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
    let key: serde_json::Value =
        serde_json::from_str(&key).unwrap_or_else(|e| panic!("preauthkeys create ({e}): {key}"));
    key.get("key")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| panic!("the CLI did not report the preauth key: {key}"))
}

/// Run the headscale CLI and require success.
fn headscale_cli(binary: &Path, config: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new(binary)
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
