//! rk9 reproduction harness (issue #20): the app-side session against a real
//! `rhydeskd` daemon. Two modes:
//!   --mode ffi    the app's own path (`rhydesk-ffi` calls the Flutter app
//!                 makes): vault identity, `connect_computer`, the ffi session
//!                 thread with its clipboard worker on `$DISPLAY`.
//!   --mode direct the shipped CLI viewer path: `establish_with_dial` plus the
//!                 viewer window pump on `$DISPLAY` (the `clipboard_both_ways`
//!                 shape, but against the real daemon binary).
//! The app directory is `--dir`, the host's `--host-dir`, the daemon's port
//! `--port`. Prints the session phase as it moves and stays up so the clipboard
//! worker keeps serving paste requests. The X11 viewer and clipboard worker are
//! Linux-only, so the body builds only there; elsewhere the binary is empty.

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use rhydesk_cli::viewer::Window;
#[cfg(target_os = "linux")]
use rhydesk_core::client::{establish_with_dial, ClientOptions};
#[cfg(target_os = "linux")]
use rhydesk_daemon::load_identity;
#[cfg(target_os = "linux")]
use rhydesk_directory::{Computers, GrantStore, PeerRecord, Platform, ScopeFlag, ScopeFlags};
#[cfg(target_os = "linux")]
use rhydesk_ffi::{complete_first_run_in, connect_computer, session_status, set_data_dir_override};
#[cfg(target_os = "linux")]
use rhydesk_identity::{DeviceId, Identity, Vault};
#[cfg(target_os = "linux")]
use rhydesk_transport::StaticKeys;

#[cfg(target_os = "linux")]
struct SendWindow(Window);

// SAFETY: the window is only used by the one thread it is moved into.
#[cfg(target_os = "linux")]
unsafe impl Send for SendWindow {}

/// The viewer's side of the run: pump the window until the session ends.
#[cfg(target_os = "linux")]
fn pump_viewer(mut window: SendWindow, mut established: rhydesk_core::client::Established) -> u64 {
    let session = &mut established.session;
    let fd = established.viewer_stream.as_tcp().unwrap().as_raw_fd();
    window
        .0
        .pump(session, fd, true, None, true, None)
        .expect("the viewer pumps")
}

fn main() {
    #[cfg(target_os = "linux")]
    linux_main();
}

#[cfg(target_os = "linux")]
fn linux_main() {
    let mut dir = PathBuf::new();
    let mut host_dir = PathBuf::new();
    let mut port: u16 = 0;
    let mut name = String::from("host");
    let mut direct = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = PathBuf::from(args.next().expect("--dir needs a value")),
            "--host-dir" => {
                host_dir = PathBuf::from(args.next().expect("--host-dir needs a value"))
            }
            "--port" => {
                port = args
                    .next()
                    .expect("--port needs a value")
                    .parse()
                    .expect("--port is a number")
            }
            "--name" => name = args.next().expect("--name needs a value"),
            "--mode" => {
                let value = args.next().expect("--mode needs a value");
                direct = value == "direct";
                assert!(value == "ffi" || value == "direct", "mode is ffi or direct");
            }
            other => panic!("unknown argument: {other}"),
        }
    }
    let scope = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]);
    let (host_identity, host_secret) = load_identity(&host_dir).expect("the host identity loads");
    let host_public = *host_identity.public_key().as_bytes();
    let host_device = DeviceId::from_public_key(&host_public);
    let host_static = *StaticKeys::from_secret_bytes(host_secret).public();
    let route = format!("127.0.0.1:{port}");

    if direct {
        let controller = Identity::generate();
        GrantStore::open(&host_dir)
            .expect("the grant store opens")
            .issue_standing(
                host_device,
                *controller.device_id(),
                "rk9",
                scope,
                None,
                None,
            )
            .expect("the grant is issued");
        let mut computers = Computers::open(&dir).expect("the computer list opens");
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                &name,
                &name,
                Platform::Linux,
            ))
            .expect("the host record is saved");
        computers
            .add_route(&host_device, &route)
            .expect("the route is remembered");
        let established = establish_with_dial(
            &mut computers,
            &controller,
            &StaticKeys::generate(),
            ClientOptions {
                name: name.clone(),
                host: None,
                port: Some(port),
                rate_hz: None,
                width: None,
                height: None,
                i444: true,
                ticket: None,
                self_name: String::new(),
                mesh_join: None,
                meeting: Vec::new(),
            },
            &mut |_| {},
            Arc::new(|addr: std::net::SocketAddr| {
                Ok(rhydesk_transport::Link::tcp(std::net::TcpStream::connect(
                    addr,
                )?))
            }),
        )
        .expect("the session establishes");
        println!(
            "established granted={:?} clipboard={}",
            established.granted, established.clipboard
        );
        let window = SendWindow(Window::open(None).expect("the viewer opens"));
        std::thread::spawn(move || {
            let result = pump_viewer(window, established);
            eprintln!("viewer pump ended: {result:?}");
        });
    } else {
        set_data_dir_override(Some(dir.clone()));
        complete_first_run_in(dir.clone(), "laptop").expect("the first run completes");
        let (app_identity, _) = Vault::new(&dir).load().expect("the vault loads");
        GrantStore::open(&host_dir)
            .expect("the grant store opens")
            .issue_standing(
                host_device,
                *app_identity.device_id(),
                "laptop",
                scope,
                None,
                None,
            )
            .expect("the standing grant is issued");
        let mut computers = Computers::open(&dir).expect("the computer list opens");
        computers
            .add(PeerRecord::new(
                host_device,
                host_public,
                host_static,
                &name,
                &name,
                Platform::Linux,
            ))
            .expect("the host record is saved");
        computers
            .add_route(&host_device, &route)
            .expect("the route is remembered");
        connect_computer(&name).expect("the session starts");
        let mut seen = String::new();
        loop {
            let status = session_status().expect("the status reads");
            if status.phase != seen {
                seen = status.phase.clone();
                println!(
                    "phase: {seen} granted={:?} clipboard={}",
                    status.granted, status.clipboard
                );
            }
            if seen == "failed" {
                eprintln!("session failed: {:?}", status.error);
                std::process::exit(1);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    loop {
        std::thread::sleep(Duration::from_millis(500));
    }
}
