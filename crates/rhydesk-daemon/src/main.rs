//! The `rhydeskd` binary: the rhYdesk host daemon (task rd12).
//!
//! Listens on a TCP port, answers one controller at a time over the reviewed
//! transport, and asks the host for consent on every new session. With the
//! `gtk4` feature and a desktop session, the prompt and strip are GTK4
//! windows; otherwise the stdin/stdout UI takes over (the sysvinit path). The
//! real desktop backends ([`desktop`]) capture the logged-in user's display and
//! inject input through XTEST; when the display cannot be opened, the null
//! [`FrameSource`] and [`InputSink`] keep the session loop honest.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rhydesk_daemon::{
    data_dir,
    desktop::{DesktopFrameSource, DesktopInputSink, VIDEO_BITRATE_KBPS, VIDEO_INTERVAL},
    hub::{DaemonHub, DEFAULT_PORT},
    load_identity,
    source::{FrameSource, InputSink, NoopInputSink, NullFrameSource},
    ui::{HostUi, StdioHostUi},
    DaemonError,
};
use rhydesk_transport::StaticKeys;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), DaemonError> {
    // The capture thread and the session thread both touch Xlib; this must run
    // before the first X call in the process (idempotent).
    rhydesk_session::init_x_threads();

    let mut port = DEFAULT_PORT;
    let mut data_dir_arg: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                let value = flag_value(args, &mut index, "--port")?;
                port = value
                    .parse()
                    .map_err(|_| DaemonError::Argument(format!("invalid port: {value}")))?;
            }
            "--data-dir" => {
                data_dir_arg = Some(PathBuf::from(flag_value(args, &mut index, "--data-dir")?));
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => return Err(DaemonError::Argument(format!("unknown option: {other}"))),
        }
        index += 1;
    }

    let dir = data_dir_arg.unwrap_or(data_dir()?);
    std::fs::create_dir_all(&dir)?;
    let (identity, static_secret) = load_identity(&dir)?;
    // The vault's static key is the one invitations and directory records
    // pin; the daemon presents it on every session (task rd20).
    let keys = StaticKeys::from_secret_bytes(static_secret);
    let hub = DaemonHub::new(identity, keys, dir);
    let listener = DaemonHub::bind(port)?;

    // The real desktop backends (task rd22): X11 capture with VP8/VP9 encoding
    // and XTEST input injection. When the display cannot be opened, the null
    // seams keep the session loop honest.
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
    let sink: Arc<dyn InputSink> = match DesktopInputSink::open(None) {
        Ok(desktop) => Arc::new(desktop),
        Err(error) => {
            eprintln!("cannot inject input ({error}); input is ignored");
            Arc::new(NoopInputSink)
        }
    };

    #[cfg(feature = "gtk4")]
    {
        let ui: Arc<dyn HostUi> = match gtk4::init() {
            Ok(()) => {
                let stop = {
                    let hub = hub.clone();
                    Arc::new(move || hub.stop_active())
                };
                Arc::new(rhydesk_daemon::gtk_ui::GtkHostUi::new(stop))
            }
            Err(error) => {
                eprintln!("no desktop session ({error}); using the stdio UI");
                Arc::new(StdioHostUi::new())
            }
        };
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
        Ok(())
    }
    #[cfg(not(feature = "gtk4"))]
    {
        let ui: Arc<dyn HostUi> = Arc::new(StdioHostUi::new());
        hub.run(listener, ui, source, sink)
    }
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
    println!(
        r#"rhydeskd - the rhYdesk host daemon

usage:
  rhydeskd [--port N] [--data-dir DIR]

Listens for one controller at a time; every new session asks for consent
(Deny / View only / Allow control, no answer within 30 s denies)."#
    );
}
