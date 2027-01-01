//! The `rhydeskd` binary: the rhYdesk host daemon (task rd12).
//!
//! Listens on a TCP port, answers one controller at a time over the reviewed
//! transport, and asks the host for consent on every new session. The desktop
//! app answers the prompts on the loopback control port ([`control`]); the GTK4
//! windows (with the feature) or the stdin/stdout UI stay as the fallback. The
//! real desktop backends ([`desktop`]) capture the logged-in user's display and
//! inject input through XTEST; when the display cannot be opened, the null
//! [`FrameSource`] and [`InputSink`] keep the session loop honest. With
//! `--supervise` (task rd37) the binary runs as its own supervisor: a
//! flock-guarded restart loop that keeps an unattended host alive after any
//! exit ([`supervisor`]).
// Windows: rhydeskd is started at sign-in (the Run entry) and by the app, never
// from a terminal, so it is a windows-subsystem program and Windows opens no
// console window for it (issue #18). The price: on Windows its stderr lines
// are discarded (a GUI program has no console; Rust treats the missing handle
// as a sink, not an error), so diagnostics there come from the app and tray.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(not(target_os = "android"))]
use rhydesk_daemon::desktop::{
    DesktopFrameSource, DesktopInputSink, VIDEO_BITRATE_KBPS, VIDEO_INTERVAL,
};
use rhydesk_daemon::{
    consent::CONSENT_TIMEOUT_SECS,
    control::{spawn, AppHostUi, DEFAULT_UI_PORT},
    data_dir,
    hub::{DaemonHub, DEFAULT_PORT},
    load_identity,
    source::{FrameSource, InputSink, NoopInputSink, NullFrameSource},
    ui::{
        desktop_session, select_fallback_ui, visible_consent_prompt, zenity_on_path, FallbackUi,
        HostUi, StdioHostUi, UiAvailability,
    },
    win_ui::WindowsHostUi,
    zenity_ui::ZenityHostUi,
    DaemonError, NO_IDENTITY_EXIT_CODE,
};
use rhydesk_transport::StaticKeys;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        // The supervised path records its own end code (the no-identity stop);
        // the plain path ends at 0.
        Ok(()) => rhydesk_daemon::supervisor::last_exit_code(),
        // Task rq1 step 6: no identity is a plain error the host ends with,
        // not a state to wait in. The supervisor watches for this code and
        // stops its restart loop instead of restarting a host that has
        // nothing to serve.
        Err(DaemonError::NoIdentity) => {
            let error = DaemonError::NoIdentity;
            eprintln!("error: {error}");
            NO_IDENTITY_EXIT_CODE
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    };
    leave(code)
}

/// End the process now that the hub has stopped and released everything. Not
/// through `exit()`: after a session NVIDIA's libnvcuvid can deadlock in its
/// own exit handler, and a host that never ends is never started again.
#[cfg(unix)]
fn leave(code: i32) -> ExitCode {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: `_exit` only ends the process; nothing is left to clean up.
    unsafe { libc::_exit(code) }
}

#[cfg(not(unix))]
fn leave(code: i32) -> ExitCode {
    ExitCode::from(code as u8)
}

fn run(args: &[String]) -> Result<(), DaemonError> {
    // The capture thread and the session thread both touch Xlib; this must run
    // before the first X call in the process (idempotent). Desktop Unix only:
    // Windows has no Xlib, its capturer and injector are per-thread by design.
    #[cfg(all(unix, not(target_os = "android")))]
    rhydesk_session::init_x_threads();

    let mut port = DEFAULT_PORT;
    let mut ui_port = DEFAULT_UI_PORT;
    let mut data_dir_arg: Option<PathBuf> = None;
    let mut supervise = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                let value = flag_value(args, &mut index, "--port")?;
                port = value
                    .parse()
                    .map_err(|_| DaemonError::Argument(format!("invalid port: {value}")))?;
            }
            "--ui-port" => {
                let value = flag_value(args, &mut index, "--ui-port")?;
                ui_port = value
                    .parse()
                    .map_err(|_| DaemonError::Argument(format!("invalid ui port: {value}")))?;
            }
            "--data-dir" => {
                data_dir_arg = Some(PathBuf::from(flag_value(args, &mut index, "--data-dir")?));
            }
            "--supervise" => {
                supervise = true;
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(DaemonError::Argument(format!("unknown option: {other}"))),
        }
        index += 1;
    }

    // The supervisor (task rd37, issue #14): hold the single-instance lock and
    // restart the daemon after every exit. The child runs with the same
    // arguments minus the flag; the supervisor itself never touches the
    // identity, the ports or the desktop. The lock is the flock file on
    // desktop Unix and a named mutex on Windows (task rd46).
    if supervise {
        return rhydesk_daemon::supervisor::supervise(args);
    }

    // Task rk9 step 4: one rhydeskd per user. The plain path takes the same
    // flock the supervisor does, on rhydeskd.lock in $XDG_RUNTIME_DIR; a
    // second instance for the same user finds it held and exits with a clear
    // line. The supervisor's child takes this lock too, so a manual start
    // contends with the supervised daemon exactly once.
    #[cfg(unix)]
    let _plain_lock = match rhydesk_daemon::supervisor::try_plain_lock()? {
        Some(lock) => lock,
        None => {
            eprintln!("another rhydeskd is already running for this user; exiting");
            return Ok(());
        }
    };

    // The identity vault is sealed by this platform's secure store (task rd29):
    // DPAPI on Windows, the app's key store on Android, the plain file
    // elsewhere. Nothing touches the vault before this, and an installed sealer
    // is never replaced.
    rhydesk_identity::install_platform_sealer();

    let dir = data_dir_arg.unwrap_or(data_dir()?);
    std::fs::create_dir_all(&dir)?;
    // The notifier reads the host's setting from the data directory itself,
    // so it keeps its own copy of the path (task rd44).
    #[cfg(any(all(unix, not(target_os = "android")), target_os = "windows"))]
    let notify_dir = dir.clone();
    let mesh_dir = dir.clone();
    let (identity, static_secret) = load_identity(&dir)?;
    // The vault's static key is the one invitations and directory records
    // pin; the daemon presents it on every session (task rd20).
    let keys = StaticKeys::from_secret_bytes(static_secret);
    let hub = DaemonHub::new(identity, keys, dir);
    // Issue #37: the sysvinit stop reaches the daemon as SIGTERM. Stopping the
    // hub here ends the live session through its own teardown, so whatever the
    // host holds is released before the daemon goes; dying on the signal would
    // leave the keys and buttons pressed on the display.
    #[cfg(unix)]
    let _term = rhydesk_daemon::term::watch_term(hub.clone());
    let listener = DaemonHub::bind(port)?;

    // Task rd44 + rd46b: the host announces every connected session, and the
    // announcement's "Stop sharing" action ends the live session. On desktop
    // Unix that is the session D-Bus notification service; on Windows it is
    // the Shell_NotifyIcon tray - the persistent indicator with its menu -
    // and its balloon. Android has neither: a session there simply says
    // nothing.
    #[cfg(any(all(unix, not(target_os = "android")), target_os = "windows"))]
    {
        let stop = {
            let hub = hub.clone();
            Arc::new(move || hub.stop_active())
        };
        hub.set_notifier(rhydesk_daemon::notify::DesktopNotifier::new(
            &notify_dir,
            stop,
        ));
    }

    // The control channel (task rd15): the desktop app connects here to answer
    // consent prompts and press Stop sharing. When the port cannot be bound the
    // daemon still serves sessions through the local UI alone.
    // The embedded mesh (task rk3m, issue #5): an invite joins this machine to
    // the owner's own Headscale once; after that the daemon resumes on its
    // stored server with no key, and the sessions its members dial arrive on
    // this same hub, with the same consent. Nothing runs without a record.
    // Boot never waits for it (task rk3n step 2): the mesh runs on its own
    // thread and a failed attempt is retried with growing pauses. The invite no
    // longer rides on the command line (task rk3n step 6): the app or the CLI
    // sends it to the daemon over the control channel (step 4), so the daemon
    // starts with no pending invite and resumes from its record when there is one.
    let mesh =
        rhydesk_daemon::mesh::spawn(hub.clone(), mesh_dir.clone(), port, mesh_hostname(), None);

    let control = match spawn(ui_port, hub.clone(), mesh) {
        Ok(server) => Some(server),
        Err(error) => {
            eprintln!("cannot open the app control port {ui_port} ({error}); using the local UI");
            None
        }
    };

    // The real desktop backends (task rd22): X11 capture with VP8/VP9 encoding
    // and XTEST input injection. When the display cannot be opened, the null
    // seams keep the session loop honest. Android has no display to capture and
    // no local input to inject; the null seams are all it serves.
    #[cfg(not(target_os = "android"))]
    let source: Arc<dyn FrameSource> = {
        let desktop = Arc::new(DesktopFrameSource::new());
        match desktop.start(
            None,
            rhydesk_session::VideoCodec::Vp9,
            VIDEO_INTERVAL,
            VIDEO_BITRATE_KBPS,
        ) {
            Ok(_handle) => desktop,
            Err(error) => {
                eprintln!("cannot capture the desktop ({error}); streaming no frames");
                Arc::new(NullFrameSource)
            }
        }
    };
    #[cfg(target_os = "android")]
    let source: Arc<dyn FrameSource> = Arc::new(NullFrameSource);
    #[cfg(not(target_os = "android"))]
    let sink: Arc<dyn InputSink> = match DesktopInputSink::open(None) {
        Ok(desktop) => Arc::new(desktop),
        Err(error) => {
            eprintln!("cannot inject input ({error}); input is ignored");
            Arc::new(NoopInputSink)
        }
    };
    #[cfg(target_os = "android")]
    let sink: Arc<dyn InputSink> = Arc::new(NoopInputSink);

    // The local consent UI for when no desktop app is connected: the GTK4
    // prompt when it runs, a visible zenity dialog on a desktop session, else
    // stdio (issue #13). A desktop session where no visual prompt is possible
    // gets the loud startup message below: never a silent stdio deny inside a
    // session.
    #[cfg(feature = "gtk4")]
    let gtk4_ui: Option<Arc<dyn HostUi>> = match gtk4::init() {
        Ok(()) => {
            let stop = {
                let hub = hub.clone();
                Arc::new(move || hub.stop_active())
            };
            let revoke = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.revoke_device_hex(&device);
                })
            };
            let block = {
                let hub = hub.clone();
                Arc::new(move |address: String| hub.block_ip(&address))
            };
            let block_device = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.block_device(&device);
                })
            };
            Some(Arc::new(rhydesk_daemon::gtk_ui::GtkHostUi::new(
                stop,
                revoke,
                block,
                block_device,
            )) as Arc<dyn HostUi>)
        }
        Err(error) => {
            eprintln!("the GTK4 consent prompt did not start ({error})");
            None
        }
    };
    #[cfg(not(feature = "gtk4"))]
    let gtk4_ui: Option<Arc<dyn HostUi>> = None;

    let availability = UiAvailability {
        gtk4: gtk4_ui.is_some(),
        display: desktop_session(),
        zenity: zenity_on_path(),
        // The native dialog is the visible prompt on a Windows host (task
        // rd46); it needs no display environment, only an interactive session.
        windows_dialog: cfg!(windows),
    };
    if availability.display && !visible_consent_prompt(availability) {
        eprintln!(
            "WARNING: this desktop session has no visible consent UI - install zenity \
             (or build rhYdesk with the gtk4 feature); until then consent prompts go \
             to the log and deny after {CONSENT_TIMEOUT_SECS} s if nobody answers."
        );
    }
    let fallback: Arc<dyn HostUi> = match select_fallback_ui(availability) {
        FallbackUi::Gtk4 => match &gtk4_ui {
            Some(gtk4) => Arc::clone(gtk4),
            None => unreachable!("the GTK4 prompt was selected but did not start"),
        },
        FallbackUi::Zenity => {
            let stop = {
                let hub = hub.clone();
                Arc::new(move || hub.stop_active())
            };
            let revoke = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.revoke_device_hex(&device);
                })
            };
            let block = {
                let hub = hub.clone();
                Arc::new(move |address: String| hub.block_ip(&address))
            };
            let block_device = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.block_device(&device);
                })
            };
            Arc::new(ZenityHostUi::new(stop, revoke, block, block_device))
        }
        FallbackUi::WindowsDialog => {
            let revoke = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.revoke_device_hex(&device);
                })
            };
            let block = {
                let hub = hub.clone();
                Arc::new(move |address: String| hub.block_ip(&address))
            };
            let block_device = {
                let hub = hub.clone();
                Arc::new(move |device: String| {
                    let _ = hub.block_device(&device);
                })
            };
            Arc::new(WindowsHostUi::new(revoke, block, block_device))
        }
        FallbackUi::Stdio => Arc::new(StdioHostUi::new()),
    };
    // The connected app drives the prompts and the strip (task rd15); the
    // fallback above stays in charge while no app is connected.
    let ui: Arc<dyn HostUi> = match control {
        Some(server) => Arc::new(AppHostUi::new(server.channel, fallback)),
        None => fallback,
    };
    #[cfg(feature = "gtk4")]
    if gtk4_ui.is_some() {
        // GTK owns the main thread; the hub runs on a worker.
        let worker = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                if let Err(error) = hub.run(listener, ui, source, sink) {
                    eprintln!("hub failed: {error}");
                }
            })
        };
        let context = gtk4::glib::MainContext::default();
        while context.iterate(true) {}
        let _ = worker.join();
        return Ok(());
    }
    hub.run(listener, ui, source, sink)
}

/// The name this machine shows on the owner's mesh: the computer's own host
/// name (sanitized for a tailnet name), else the plain fallback when none is
/// known (task rf11 step 3). Never a key, never an address.
fn mesh_hostname() -> String {
    rhydesk_daemon::mesh::sanitize_hostname(&raw_hostname())
        .unwrap_or_else(|| "rhydesk-host".to_string())
}

/// The platform's own host name: the system's on Unix (the COMPUTERNAME and
/// HOSTNAME environment variables are shell variables there and rarely reach
/// the daemon), the environment's on Windows. Empty when nothing is known.
fn raw_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is 256 bytes, the documented length argument, and
        // gethostname NUL-terminates what it writes.
        let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if rc == 0 {
            let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
            return String::from_utf8_lossy(&buffer[..end]).into_owned();
        }
    }
    #[cfg(not(unix))]
    {
        for var in ["COMPUTERNAME", "HOSTNAME"] {
            if let Ok(name) = std::env::var(var) {
                if !name.trim().is_empty() {
                    return name;
                }
            }
        }
    }
    String::new()
}

/// Read the value that follows a flag, advancing the index past it.
fn flag_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, DaemonError> {
    let value = args
        .get(*index + 1)
        .ok_or_else(|| DaemonError::Argument(format!("{flag} needs a value")))?
        .clone();
    *index += 1;
    Ok(value)
}

fn print_usage() {
    let supervise = "  rhydeskd --supervise [options]  restart the daemon after every exit\n                        (single instance; back-off capped)\n\n";
    println!(
        r#"rhydeskd - the rhYdesk host daemon

usage:
  rhydeskd [--port N] [--ui-port N] [--data-dir DIR]

{supervise}Listens for one controller at a time; every new session asks for consent
(Deny / View only / Allow control, no answer within 60 s denies). The desktop
app answers the prompts on the control port (default 21002); without an app
the local UI takes over."#
    );
}

#[cfg(test)]
mod tests {
    /// Task rf11 step 3: the mesh name is the computer's own name in the shape
    /// a tailnet node name takes - lower case, hyphens, no spaces or dots.
    #[test]
    fn the_mesh_name_is_the_sanitized_computer_name() {
        assert_eq!(
            rhydesk_daemon::mesh::sanitize_hostname("BigBoy"),
            Some("bigboy".to_string())
        );
        assert_eq!(
            rhydesk_daemon::mesh::sanitize_hostname("my_pc-1"),
            Some("my-pc-1".to_string())
        );
        assert_eq!(
            rhydesk_daemon::mesh::sanitize_hostname("a..b---c"),
            Some("a-b-c".to_string())
        );
        assert_eq!(rhydesk_daemon::mesh::sanitize_hostname("  "), None);
        assert_eq!(rhydesk_daemon::mesh::sanitize_hostname(""), None);
    }

    /// The plain fallback stands only when no name is known.
    #[test]
    fn the_plain_fallback_stands_only_when_no_name_is_known() {
        let name = rhydesk_daemon::mesh::sanitize_hostname("")
            .unwrap_or_else(|| "rhydesk-host".to_string());
        assert_eq!(name, "rhydesk-host");
        let named = rhydesk_daemon::mesh::sanitize_hostname("desk")
            .unwrap_or_else(|| "rhydesk-host".to_string());
        assert_eq!(named, "desk");
    }

    /// A tailnet name is at most 63 characters: the long name is cut, not
    /// rejected.
    #[test]
    fn the_mesh_name_is_capped_at_the_tailnet_length() {
        let long = "x".repeat(100);
        let name = rhydesk_daemon::mesh::sanitize_hostname(&long).expect("the name must survive");
        assert_eq!(name.len(), 63);
    }
}
