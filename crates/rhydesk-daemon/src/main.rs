//! The `rhydeskd` binary: the rhYdesk host daemon (task rd12).
//!
//! Listens on a TCP port, answers one controller at a time over the reviewed
//! transport, and asks the host for consent on every new session. With the
//! `gtk4` feature and a desktop session, the prompt and strip are GTK4
//! windows; otherwise the stdin/stdout UI takes over (the sysvinit path).
//! The capture, encode and input backends (rd10, rd11) are wired through
//! [`backends::X11FrameSource`] and [`backends::X11InputSink`]; without a
//! usable display the null seams keep the session loop honest. The
//! two-VM gate (rd13) drives the daemon with `--auto-consent`, which gives
//! every session a fixed decision without a human and says so on stderr.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rhydesk_daemon::{
    backends::{X11FrameSource, X11InputSink, DEFAULT_BITRATE_KBPS, DEFAULT_FPS},
    data_dir,
    hub::{DaemonHub, DEFAULT_PORT},
    load_identity,
    source::{FrameSource, InputSink, NoopInputSink, NullFrameSource},
    ui::{AutoConsent, AutoHostUi, HostUi, StdioHostUi},
    DaemonError,
};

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
    let mut port = DEFAULT_PORT;
    let mut data_dir_arg: Option<PathBuf> = None;
    let mut auto_consent: Option<AutoConsent> = None;
    let mut bitrate_kbps = DEFAULT_BITRATE_KBPS;
    let mut fps = DEFAULT_FPS;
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
            "--auto-consent" => {
                let value = flag_value(args, &mut index, "--auto-consent")?;
                auto_consent = Some(AutoConsent::parse(&value)?);
            }
            "--bitrate" => {
                let value = flag_value(args, &mut index, "--bitrate")?;
                bitrate_kbps = value
                    .parse()
                    .map_err(|_| DaemonError::Argument(format!("invalid bitrate: {value}")))?;
            }
            "--fps" => {
                let value = flag_value(args, &mut index, "--fps")?;
                fps = value
                    .parse()
                    .map_err(|_| DaemonError::Argument(format!("invalid fps: {value}")))?;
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
    let identity = load_identity(&dir)?;
    let hub = DaemonHub::new(identity, dir);
    let listener = DaemonHub::bind(port)?;

    // The real capture, encode and input backends (task rd13): capture and
    // encode run on a worker thread behind the frame queue; input owns one
    // X11 controller on the session thread. Without a usable display the null
    // seams keep the loop honest and say why on stderr.
    let source: Arc<dyn FrameSource> = match X11FrameSource::start(None, bitrate_kbps, fps) {
        Ok(real) => {
            println!(
                "capturing {}x{} at {} fps, {} kbps",
                real.width(),
                real.height(),
                fps,
                bitrate_kbps
            );
            Arc::new(real)
        }
        Err(error) => {
            eprintln!("cannot capture this display ({error}); frames will not stream");
            Arc::new(NullFrameSource)
        }
    };
    let sink: Arc<dyn InputSink> = match X11InputSink::open(None) {
        Ok(real) => Arc::new(real),
        Err(error) => {
            eprintln!("cannot inject input ({error}); input will not be applied");
            Arc::new(NoopInputSink)
        }
    };

    let ui = build_ui(&hub, auto_consent);

    #[cfg(feature = "gtk4")]
    {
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
        hub.run(listener, ui, source, sink)
    }
}

/// The host UI: the fixed `--auto-consent` decision when given (the two-VM
/// gate), otherwise GTK4 with a desktop session or the stdio UI.
fn build_ui(hub: &DaemonHub, auto_consent: Option<AutoConsent>) -> Arc<dyn HostUi> {
    if let Some(mode) = auto_consent {
        eprintln!(
            "auto-consent {}: every session gets this decision without a human (test flag)",
            mode.label()
        );
        return Arc::new(AutoHostUi::new(mode));
    }

    #[cfg(feature = "gtk4")]
    {
        match gtk4::init() {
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
        }
    }
    #[cfg(not(feature = "gtk4"))]
    {
        let _ = hub;
        Arc::new(StdioHostUi::new())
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
  rhydeskd [--port N] [--data-dir DIR] [--bitrate KBPS] [--fps N]
           [--auto-consent control|view|deny]

Listens for one controller at a time; every new session asks for consent
(Deny / View only / Allow control, no answer within 30 s denies).

--auto-consent is the two-VM gate flag (task rd13): every session gets the
fixed decision without asking a human, and the daemon says so on stderr."#
    );
}
