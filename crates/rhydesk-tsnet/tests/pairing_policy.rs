//! The owner's real policy on a real Headscale (issue #29, feature
//! `integration`): no permissive test rule anywhere. The policy file is the
//! one the owner process writes from the rhYdesk directory, and every check is
//! a connection between two mesh nodes that Headscale lets through or not.
//!
//!     cargo test -p rhydesk-tsnet --features integration --test pairing_policy

use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags, SystemClock};
use rhydesk_identity::DeviceId;
use rhydesk_mesh::config::{render_headscale_config, OwnerConfig};
use rhydesk_mesh::owner::{self, PolicyFollower};
use rhydesk_mesh::{
    bind_phone, mesh_username, phone_has_address, PairingWindow, DESK_PORT, HEADSCALE_SHA256,
};
use rhydesk_tsnet::Node;

mod support;
use support::*;

const CONTROL_PORT: u16 = 18453;
const GRPC_PORT: u16 = 18454;
const PAIR_PORT: u16 = 24591;
const OTHER_PORT: u16 = 24592;
const ATTEMPT: Duration = Duration::from_secs(5);

#[test]
fn the_owner_policy_opens_a_pairing_only_while_it_runs_and_control_only_with_a_grant() {
    if let Some(work) = std::env::var_os(WORK_ENV) {
        run_gate(PathBuf::from(work));
        return;
    }
    let work = work_dir();
    generate_tls_material(&work);
    reexec_with_ca(&work);
}

fn run_gate(work: PathBuf) {
    let owner_dir = work.join("owner");
    let directory = work.join("directory");
    std::fs::create_dir_all(&owner_dir).unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let mut config = OwnerConfig::new(
        format!("https://127.0.0.1:{CONTROL_PORT}"),
        owner_dir.clone(),
    );
    config.listen_addr = format!("127.0.0.1:{CONTROL_PORT}");
    config.grpc_listen_addr = format!("127.0.0.1:{GRPC_PORT}");
    let config_path = owner_dir.join("config.yaml");
    std::fs::write(&config_path, render_headscale_config(&config)).unwrap();
    std::fs::copy(work.join("tls/cert.pem"), owner_dir.join("cert.pem")).unwrap();
    std::fs::copy(work.join("tls/key.pem"), owner_dir.join("key.pem")).unwrap();

    // The owner process itself. Headscale is tied to this thread and stops
    // with the test, also when an assertion fails.
    let headscale = headscale_binary();
    let mut follower = PolicyFollower::new(
        &directory,
        &owner_dir.join("policy.hujson"),
        Arc::new(SystemClock),
    );
    let (binary, path) = (headscale.clone(), config_path.clone());
    std::thread::spawn(move || {
        let ended = owner::run(&binary, &path, HEADSCALE_SHA256, &mut follower);
        eprintln!("the owner process ended: {ended:?}");
    });
    wait_ready(&headscale, &config_path);

    let (host_id, phone_id) = (
        DeviceId::from_public_key(&[1; 32]),
        DeviceId::from_public_key(&[2; 32]),
    );
    let (first, second) = ("phone-0000000000aa", "phone-0000000000bb");
    let join = |user: &str| {
        let key = preauth_key(&headscale, &config_path, user);
        rhydesk_tsnet::start(
            &work.join(user),
            user,
            &format!("https://127.0.0.1:{CONTROL_PORT}"),
            &key,
        )
        .map(Arc::new)
        .unwrap_or_else(|error| panic!("{user} must join: {error}"))
    };
    let host = join(&mesh_username(&host_id));
    let phone_a = join(first);
    let phone_b = join(second);
    let host_ip = host.ip4().unwrap();
    for port in [PAIR_PORT, OTHER_PORT, DESK_PORT] {
        let listener = host.listen_tcp(port).unwrap();
        std::thread::spawn(move || {
            while let Ok(mut stream) = listener.accept() {
                std::thread::spawn(move || {
                    let mut byte = [0u8; 1];
                    if stream.read_exact(&mut byte).is_ok() {
                        let _ = stream.write_all(&byte);
                    }
                });
            }
        });
    }

    let window = |phone: &str, port| {
        PairingWindow::open(
            &directory,
            &SystemClock,
            &[phone.to_string()],
            &host_id,
            port,
        )
        .unwrap()
    };

    // The phone is on the mesh. That alone reaches nothing.
    assert!(!answers(&phone_a, host_ip, PAIR_PORT));
    assert!(!answers(&phone_a, host_ip, DESK_PORT));

    // Its own window opens its own listener, and nothing else.
    let a = window(first, PAIR_PORT);
    becomes(&phone_a, host_ip, PAIR_PORT, true);
    assert!(
        !answers(&phone_a, host_ip, DESK_PORT),
        "pairing gives no control"
    );
    assert!(
        !answers(&phone_a, host_ip, OTHER_PORT),
        "one listener, no other"
    );
    assert!(
        !answers(&phone_b, host_ip, PAIR_PORT),
        "one phone, no other"
    );

    // A is cancelled, B starts, and A's cleanup arrives last: once with the
    // same port used again, once with a new one.
    let b = window(second, PAIR_PORT);
    drop(a);
    becomes(&phone_b, host_ip, PAIR_PORT, true);
    becomes(&phone_a, host_ip, PAIR_PORT, false);
    let a = window(first, OTHER_PORT);
    drop(b);
    becomes(&phone_a, host_ip, OTHER_PORT, true);
    becomes(&phone_b, host_ip, PAIR_PORT, false);

    // The claim came from this phone's address, so its grant is its own.
    let from = |phone: &Node, user| {
        phone_has_address(
            &headscale,
            &config_path,
            user,
            phone.ip4().unwrap().into(),
            HEADSCALE_SHA256,
        )
        .unwrap()
    };
    assert!(from(&phone_a, first));
    assert!(!from(&phone_b, first));
    let store = GrantStore::open(&directory).unwrap();
    let scope = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]);
    store
        .issue(host_id, phone_id, "phone", scope, None)
        .unwrap();
    assert!(
        !answers(&phone_a, host_ip, DESK_PORT),
        "an unknown phone gets no route"
    );
    bind_phone(&directory, first, &phone_id).unwrap();
    drop(a);
    becomes(&phone_a, host_ip, DESK_PORT, true);
    becomes(&phone_a, host_ip, OTHER_PORT, false);
    assert!(!answers(&phone_b, host_ip, DESK_PORT));

    // Revoking the grant takes the route away without touching the owner.
    store.revoke(&phone_id).unwrap();
    becomes(&phone_a, host_ip, DESK_PORT, false);

    let _ = std::fs::remove_dir_all(&work);
}

/// Whether a byte sent to the host's `port` comes back within a few seconds.
/// A blocked dial hangs for minutes, so it is left behind on its own thread.
fn answers(from: &Arc<Node>, ip: Ipv4Addr, port: u16) -> bool {
    let (from, (send, receive)) = (from.clone(), mpsc::channel());
    std::thread::spawn(move || {
        let echoed = from
            .dial_tcp(&format!("{ip}:{port}"))
            .is_ok_and(|mut stream| {
                let mut byte = [0u8; 1];
                stream.set_read_timeout(Some(ATTEMPT)).is_ok()
                    && stream.write_all(b"x").is_ok()
                    && stream.read_exact(&mut byte).is_ok()
            });
        let _ = send.send(echoed);
    });
    receive.recv_timeout(ATTEMPT).unwrap_or(false)
}

/// Wait for a policy change to reach the nodes.
fn becomes(from: &Arc<Node>, ip: Ipv4Addr, port: u16, expected: bool) {
    let start = Instant::now();
    while answers(from, ip, port) != expected {
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "port {port} must become {}",
            if expected { "reachable" } else { "unreachable" }
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    eprintln!(
        "port {port} {} after {:.1?}",
        if expected { "open" } else { "closed" },
        start.elapsed()
    );
}
