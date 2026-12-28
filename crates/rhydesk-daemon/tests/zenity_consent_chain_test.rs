//! Issue #13 end to end: the visible zenity consent chain through the real hub.
//!
//! The chain was proven piecewise - `ui.rs` tests the selection, `zenity_ui.rs`
//! the dialog alone, the hub's unit tests drive `FixedHostUi`. This test
//! composes them: a host without GTK4 in a desktop session gets the visible
//! zenity consent dialog (the chain's arguments, the controller's name and
//! fingerprint, the bounded window), the Allow control answer grants view and
//! control to the controller, and the session shows the visible host strip. A
//! fake zenity with the verified exit-code contract stands in for the real
//! dialog: no real UI, no display needed. Unix-only because the chain picks
//! zenity only on a desktop Unix session (the rd46 rule).

#![cfg(unix)]

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::hub::DaemonHub;
use rhydesk_daemon::protocol::{
    hex_encode, read_bounded, write_bounded, ConsentResult, Hello, HelloAck, SessionRequest,
    HELLO_MAX_BYTES, HELLO_VERSION, KIND_CONSENT, KIND_ENDPOINTS, KIND_OBSERVED, KIND_REQUEST,
};
use rhydesk_daemon::source::{NoopInputSink, NullFrameSource};
use rhydesk_daemon::zenity_ui::ZenityHostUi;
use rhydesk_directory::{GrantStore, ScopeFlag, ScopeFlags, SystemClock};
use rhydesk_identity::{DeviceId, Identity, VerifyingKey};
use rhydesk_transport::{connect, Session, SessionConfig, StaticKeys};

/// A throwaway directory for the test (tiny files; removed at the end).
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhydesk-zenity-chain-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fake zenity running `script`, with the exit-code contract verified
/// against zenity 4.2.2 under Xvfb: 0 for the OK button, 1 with "View only"
/// on stdout for the extra button, 1 for Deny/Escape, 5 for the dialog's own
/// timeout. The write, sync, chmod and rename happen inside a short-lived
/// `/bin/sh` subprocess (task rd40b): a parallel test's fork inherits every
/// open fd (CLOEXEC only applies at execve), and execve of a file a process
/// still holds open for writing fails with ETXTBSY.
fn fake_zenity(dir: &Path, script: &str) -> PathBuf {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let bin = dir.join("zenity");
    let staging = dir.join("zenity.staging");
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
        .arg("sh")
        .arg(&staging)
        .arg(&bin)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(format!("#!/bin/sh\n{script}\n").as_bytes())
        .unwrap();
    drop(stdin);
    assert!(
        child.wait().unwrap().success(),
        "writing the fake zenity failed"
    );
    bin
}

/// Connect a controller: hello, ack, handshake pinning the hub's static key,
/// request, and the consent result the host decided. The session is kept open
/// by the caller, so the pump (and the strip it shows) stays alive.
fn establish(
    addr: SocketAddr,
    controller: &Identity,
    host_key: VerifyingKey,
    host_static: &[u8; 32],
    scope: &[&str],
) -> Result<(Session<TcpStream>, ConsentResult), String> {
    let mut stream = TcpStream::connect(addr).map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| error.to_string())?;

    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(controller.public_key().as_bytes()),
        ticket: false,
        name: None,
        mesh_only: false,
        mux: false,
        probe: false,
    };
    write_bounded(
        &mut stream,
        &serde_json::to_vec(&hello).map_err(|error| error.to_string())?,
        HELLO_MAX_BYTES,
    )
    .map_err(|error| error.to_string())?;
    let ack_bytes =
        read_bounded(&mut stream, HELLO_MAX_BYTES).map_err(|error| error.to_string())?;
    let ack: HelloAck = serde_json::from_slice(&ack_bytes).map_err(|error| error.to_string())?;
    if !ack.is_ok() {
        return Err(ack.reason.unwrap_or_else(|| "refused".to_string()));
    }

    let mut session = connect(
        controller,
        &StaticKeys::generate(),
        &SessionConfig::new(host_key).with_remote_static_key(host_static),
        stream,
    )
    .map_err(|error| error.to_string())?;
    let request = SessionRequest::new(
        &scope
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>(),
    );
    let mut message = vec![KIND_REQUEST];
    message.extend_from_slice(&serde_json::to_vec(&request).map_err(|error| error.to_string())?);
    session.send(&message).map_err(|error| error.to_string())?;

    let mut buffer = Vec::new();
    loop {
        session
            .recv(&mut buffer)
            .map_err(|error| error.to_string())?;
        match buffer.first().copied() {
            // The host may offer endpoint hints and its observed address right
            // after the handshake (design 04); they are not the consent result.
            Some(KIND_ENDPOINTS) | Some(KIND_OBSERVED) => continue,
            Some(KIND_CONSENT) => {
                let consent =
                    serde_json::from_slice(&buffer[1..]).map_err(|error| error.to_string())?;
                return Ok((session, consent));
            }
            _ => return Err("expected a consent result".to_string()),
        }
    }
}

#[test]
fn the_desktop_session_without_gtk4_prompts_through_a_visible_zenity_dialog() {
    // Issue #13: the host without GTK4 runs the visible chain - the real hub
    // drives a real ZenityHostUi against a fake zenity, and the consent
    // dialog's arguments, the answer and the host strip all reach the session
    // exactly as the chain promises.
    let dir = temp_dir("hub");
    let host_keys = StaticKeys::generate();
    let host = Identity::generate();
    let host_key = host.public_key();
    let controller = Identity::generate();
    GrantStore::open(&dir)
        .unwrap()
        .issue(
            *host.device_id(),
            *controller.device_id(),
            "Road laptop",
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            None,
        )
        .unwrap();

    // The fake zenity answers Allow control (exit 0) and records every
    // invocation's arguments: the consent dialog, and the strip the session
    // shows right after the approval.
    let args_file = dir.join("zenity-args.txt");
    let fake = fake_zenity(
        &dir,
        &format!("printf '%s\\n' \"$@\" >> '{}'\nexit 0", args_file.display()),
    );
    let stop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let revoke: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|_: String| {});
    let block: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|_: String| {});
    let ui = Arc::new(ZenityHostUi::with_binary(
        &fake,
        stop,
        revoke,
        block,
        Arc::new(|_: String| {}) as Arc<dyn Fn(String) + Send + Sync>,
        Duration::from_secs(5),
    ));

    let hub = DaemonHub::new_with_clock(
        host,
        StaticKeys::from_secret_bytes(*host_keys.secret()),
        dir.clone(),
        Arc::new(SystemClock),
    );
    let listener = DaemonHub::bind(0).unwrap();
    // The hub listens on 0.0.0.0; dial loopback (the hub tests' rule).
    let mut addr = listener.local_addr().unwrap();
    addr.set_ip(Ipv4Addr::LOCALHOST.into());
    let hub_thread = hub.clone();
    std::thread::spawn(move || {
        let _ = hub_thread.run(
            listener,
            ui,
            Arc::new(NullFrameSource),
            Arc::new(NoopInputSink),
        );
    });

    let (mut session, consent) = establish(
        addr,
        &controller,
        host_key,
        host_keys.public(),
        &["view", "control"],
    )
    .unwrap();
    assert!(consent.is_approved());
    assert_eq!(
        consent.granted,
        vec!["view".to_string(), "control".to_string()],
        "the Allow control answer must grant view and control"
    );

    // The strip appears right after the approval: wait for its invocation on
    // the recorded args (bounded spin on the real condition, never a sleep).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let args = std::fs::read_to_string(&args_file).unwrap_or_default();
        if args.contains("--switch") {
            break;
        }
        assert!(Instant::now() < deadline, "the host strip never appeared");
        std::thread::yield_now();
    }
    let args = std::fs::read_to_string(&args_file).unwrap();

    // The consent dialog: the visible chain's arguments, carrying the
    // controller's name and fingerprint and the bounded window.
    let fingerprint =
        DeviceId::from_public_key(controller.public_key().as_bytes()).short_fingerprint();
    assert!(args.contains("--question"));
    assert!(args.contains("--extra-button=View only"));
    assert!(args.contains("--ok-label=Allow control"));
    assert!(args.contains("--cancel-label=Deny"));
    assert!(args.contains("--default-cancel"));
    assert!(args.contains("--timeout=5"));
    assert!(args.contains("Road laptop"));
    assert!(args.contains(&fingerprint));
    assert!(args.contains("view, control"));
    // The strip: the visible "Stop sharing" treatment.
    assert!(args.contains("--extra-button=Stop sharing"));

    let _ = session.close();
    hub.stop();
    std::fs::remove_dir_all(&dir).ok();
}
