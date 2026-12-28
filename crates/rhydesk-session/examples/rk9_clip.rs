//! rk9 repro helper: copy or read text on one X display through the product's
//! own clipboard seam, the way a desktop clipboard manager does. `--set` claims
//! the CLIPBOARD selection and keeps serving paste requests; `--get` reads the
//! current owner's text once. The X11 seam is Linux-only, so the example body
//! builds only there; elsewhere the binary is empty.

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use rhydesk_session::{ClipboardGrant, SessionClipboard};

fn main() {
    #[cfg(target_os = "linux")]
    linux_main();
}

#[cfg(target_os = "linux")]
fn linux_main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut display: Option<String> = None;
    let mut set: Option<String> = None;
    let mut get = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--display" => {
                display = Some(args[i + 1].clone());
                i += 2;
            }
            "--set" => {
                set = Some(args[i + 1].clone());
                i += 2;
            }
            "--get" => {
                get = true;
                i += 1;
            }
            other => panic!("unknown argument: {other}"),
        }
    }
    let mut clip = SessionClipboard::new(display.as_deref(), ClipboardGrant::Granted);
    if let Some(text) = set {
        clip.set_text(&text)
            .expect("the copy lands on the selection");
        // Stay the owner and serve paste requests, the way the copying side of
        // the passing in-process test does.
        loop {
            let _ = clip.get_text();
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if get {
        match clip.get_text() {
            Ok(Some(text)) => println!("{text}"),
            Ok(None) => println!("(empty)"),
            Err(error) => panic!("the read failed: {error}"),
        }
    }
}
