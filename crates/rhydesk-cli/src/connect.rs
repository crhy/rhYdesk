//! Client side of a live session: `rhydesk connect <name>` (task rd12).
//!
//! Resolves the peer from the outgoing computer list (refusing a record whose
//! identity changed), introduces itself with the bounded plaintext hello the
//! daemon expects, handshakes pinning the stored host key, requests the scopes,
//! and waits for the host's consent decision. Once approved it streams the
//! frames the host sends and forwards typed text as input events.
//!
//! Task rd13 adds what the two-VM gate drives from the terminal: `--save-frame
//! PATH` decodes every frame and writes the latest one as a PPM image
//! (atomically), and stdin directives `:move`, `:button`, `:scroll`, `:send`
//! and `:quit` inject pointer, button, scroll and text events. Plain lines
//! stay text, so the existing typing behaviour is unchanged.

use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rhydesk_daemon::consent::CONSENT_TIMEOUT_SECS;
use rhydesk_daemon::protocol::{
    message_kind, read_bounded, write_bounded, ConsentResult, Frame, FrameAssembler, Hello,
    HelloAck, InputEvent, MouseButton, SessionRequest, HELLO_MAX_BYTES, HELLO_VERSION,
    KIND_CONSENT, KIND_FRAME, KIND_INPUT, KIND_REQUEST,
};
use rhydesk_daemon::{hub::DEFAULT_PORT, DaemonError};
use rhydesk_directory::{Computers, PeerRecord};
use rhydesk_identity::{DeviceId, VerifyingKey};
use rhydesk_session::{Decoder, SessionError};
use rhydesk_transport::{connect, SessionConfig, StaticKeys, TransportError};

use crate::{hex_encode, load_identity, CliError};

/// How long one stream wait blocks before the loop checks for input or a close.
/// The same budget the daemon gives one stream wait, so a stalled peer is
/// dropped rather than held.
const POLL: Duration = Duration::from_millis(500);

/// Grace past the host's consent window before giving up on a decision.
const CONSENT_GRACE_SECS: u64 = 5;

/// What `connect` was asked to do.
pub struct ConnectOptions {
    /// The peer's alias or device ID.
    pub name: String,
    /// Host address override; otherwise the peer's first stored route.
    pub host: Option<SocketAddr>,
    /// Daemon port override; otherwise the daemon's default.
    pub port: Option<u16>,
    /// Write every decoded frame as a PPM image here (task rd13, the
    /// two-VM gate's frame evidence); `None` keeps the terminal viewer.
    pub save_frame: Option<PathBuf>,
}

/// One stdin line mapped to what the session sends. Plain lines are text (the
/// rd12 behaviour); `:` lines are the gate's input directives.
enum Directive {
    /// `:quit` ends the session.
    Quit,
    /// A directive's input event.
    Event(InputEvent),
    /// A plain line, sent as text.
    Text(String),
    /// A malformed `:` directive: reported on stdout, never sent.
    Unknown(String),
}

/// Map one stdin line to a directive. `:send <line>` appends the newline a
/// terminal expects; anything unparseable is `Unknown`, never an event.
fn parse_directive(line: &str) -> Directive {
    let Some(rest) = line.trim_end().strip_prefix(':') else {
        return Directive::Text(line.to_string());
    };
    let mut words = rest.split_whitespace();
    let Some(word) = words.next() else {
        return Directive::Unknown(rest.trim().to_string());
    };
    match word {
        "quit" => Directive::Quit,
        "move" => match (words.next(), words.next()) {
            (Some(x), Some(y)) => match (x.parse::<u16>(), y.parse::<u16>()) {
                (Ok(x), Ok(y)) => Directive::Event(InputEvent::PointerMove { x, y }),
                _ => Directive::Unknown(rest.trim().to_string()),
            },
            _ => Directive::Unknown(rest.trim().to_string()),
        },
        "button" => match (words.next(), words.next()) {
            (Some(button), Some(direction)) => {
                let button = match button {
                    "left" => MouseButton::Left,
                    "right" => MouseButton::Right,
                    "middle" => MouseButton::Middle,
                    _ => return Directive::Unknown(rest.trim().to_string()),
                };
                let down = match direction {
                    "down" => true,
                    "up" => false,
                    _ => return Directive::Unknown(rest.trim().to_string()),
                };
                Directive::Event(InputEvent::Button { button, down })
            }
            _ => Directive::Unknown(rest.trim().to_string()),
        },
        "scroll" => match words.next().and_then(|value| value.parse::<i32>().ok()) {
            Some(delta) => Directive::Event(InputEvent::Scroll { delta }),
            None => Directive::Unknown(rest.trim().to_string()),
        },
        "send" => {
            let tail = rest[word.len()..].trim_start();
            Directive::Event(InputEvent::Text {
                text: format!("{tail}\n"),
            })
        }
        _ => Directive::Unknown(rest.trim().to_string()),
    }
}

/// Decodes the session's frames and writes the latest one as a PPM image,
/// atomically (temporary file, then rename), so a saved frame is never
/// half-written (task rd13, the two-VM gate's screenshot evidence).
struct FrameWriter {
    decoder: Decoder,
    path: PathBuf,
    written: u64,
}

impl FrameWriter {
    fn new(path: PathBuf) -> Result<Self, CliError> {
        let decoder = Decoder::vp9().map_err(session_decode_error)?;
        Ok(Self {
            decoder,
            path,
            written: 0,
        })
    }

    /// Decode one frame's packets and write every completed frame as the
    /// image at this writer's path.
    fn write(&mut self, frame: &Frame) -> Result<(), CliError> {
        let frames = self
            .decoder
            .decode(&frame.bytes)
            .map_err(session_decode_error)?;
        for decoded in frames {
            let bgra = decoded.to_bgra();
            let rgb = bgra_to_rgb(&bgra, decoded.width as usize, decoded.height as usize);
            write_ppm(&self.path, decoded.width, decoded.height, &rgb)?;
            self.written += 1;
        }
        Ok(())
    }
}

/// Packed BGRA (byte order B, G, R, A) to packed RGB, dropping the alpha.
fn bgra_to_rgb(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width * height * 3);
    for pixel in bgra.as_chunks::<4>().0.iter().take(width * height) {
        rgb.push(pixel[2]);
        rgb.push(pixel[1]);
        rgb.push(pixel[0]);
    }
    rgb
}

/// Write one binary PPM (P6, maxval 255) atomically: the temporary file is
/// written and flushed, then renamed over the target.
fn write_ppm(path: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<(), CliError> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    let mut file = std::fs::File::create(PathBuf::from(&temporary))?;
    write!(file, "P6\n{width} {height}\n255\n")?;
    file.write_all(rgb)?;
    file.flush()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    Ok(())
}

/// Map a session-crate error into a CLI error.
fn session_decode_error(error: SessionError) -> CliError {
    CliError::Protocol(error.to_string())
}

/// Run `rhydesk connect`: resolve the peer, handshake, request, and pump.
pub fn run_connect(
    data_dir: &Path,
    options: &ConnectOptions,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let identity = load_identity(data_dir)?;
    let record = select_peer(data_dir, &options.name)?;
    if record.is_identity_changed() {
        return Err(CliError::Argument(format!(
            "{} has a changed identity and is blocked until it is explicitly replaced",
            record.device_id()
        )));
    }
    let addr = resolve_addr(&record, options)?;
    let pinned_key = VerifyingKey::from_bytes(record.public_key())
        .map_err(|_| CliError::Protocol("stored public key is invalid".into()))?;

    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(POLL))?;

    // The bounded plaintext hello: claim this machine's identity key.
    let hello = Hello {
        v: HELLO_VERSION,
        public_key: hex_encode(identity.public_key().as_bytes()),
    };
    write_bounded(&mut stream, &serde_json::to_vec(&hello)?, HELLO_MAX_BYTES)
        .map_err(session_error)?;
    let ack_bytes = read_bounded(&mut stream, HELLO_MAX_BYTES).map_err(session_error)?;
    let ack: HelloAck = serde_json::from_slice(&ack_bytes)
        .map_err(|_| CliError::Protocol("malformed hello ack".into()))?;
    if !ack.is_ok() {
        let reason = ack.reason.unwrap_or_else(|| "refused".to_string());
        return Err(CliError::Protocol(format!("host refused: {reason}")));
    }

    // Handshake pinning exactly the stored host key.
    let mut session = connect(
        &identity,
        &StaticKeys::generate(),
        &SessionConfig::new(pinned_key),
        stream,
    )?;

    // Request view and control inside the session.
    let scope = vec!["view".to_string(), "control".to_string()];
    let mut request = vec![KIND_REQUEST];
    request.extend_from_slice(&serde_json::to_vec(&SessionRequest::new(&scope))?);
    session.send(&request)?;

    // The host's consent decision; the host may prompt a human for up to
    // CONSENT_TIMEOUT_SECS, so wait past one stream poll rather than giving up.
    let mut buffer = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(CONSENT_TIMEOUT_SECS + CONSENT_GRACE_SECS);
    loop {
        match session.recv(&mut buffer) {
            Ok(()) => break,
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(CliError::Protocol(
                        "no consent decision from the host".into(),
                    ));
                }
            }
            Err(TransportError::Closed) => {
                return Err(CliError::Protocol("host closed before consenting".into()));
            }
            Err(error) => return Err(error.into()),
        }
    }
    if message_kind(&buffer).map_err(session_error)? != KIND_CONSENT {
        return Err(CliError::Protocol("expected a consent result".into()));
    }
    let result: ConsentResult = serde_json::from_slice(&buffer[1..])
        .map_err(|_| CliError::Protocol("malformed consent result".into()))?;
    if !result.is_approved() {
        let reason = result.reason.unwrap_or_else(|| "denied".to_string());
        return Err(CliError::Protocol(format!("host denied: {reason}")));
    }

    writeln!(
        out,
        "connected to {} ({}), scope: {}",
        record.alias(),
        record.device_id(),
        result.granted.join(", ")
    )?;
    writeln!(
        out,
        "type text and press Enter to send it; :move X Y, :button left|right|middle down|up, \
         :scroll N, :send LINE and :quit drive the session; the session ends when the host \
         stops or you press Ctrl-D"
    )?;
    out.flush()?;

    // A reader thread turns stdin lines into input events without blocking the
    // frame loop; the loop forwards them and prints frame statistics.
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let lock = stdin.lock();
        let mut lines = lock.lines();
        while let Some(Ok(line)) = lines.next() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    // The frame writer, when asked for: created once, fed every frame.
    let mut writer: Option<FrameWriter> = match &options.save_frame {
        Some(path) => Some(FrameWriter::new(path.clone())?),
        None => None,
    };

    let mut frames = 0u64;
    let mut quit = false;
    let mut assembler = FrameAssembler::new();
    loop {
        while let Ok(line) = rx.try_recv() {
            if line.is_empty() {
                continue;
            }
            match parse_directive(&line) {
                Directive::Quit => {
                    quit = true;
                    break;
                }
                Directive::Event(event) => {
                    let mut message = vec![KIND_INPUT];
                    message.extend_from_slice(&serde_json::to_vec(&event)?);
                    session.send(&message)?;
                }
                Directive::Text(text) => {
                    let mut message = vec![KIND_INPUT];
                    message.extend_from_slice(&serde_json::to_vec(&InputEvent::Text { text })?);
                    session.send(&message)?;
                }
                Directive::Unknown(word) => {
                    writeln!(
                        out,
                        "unknown directive {word:?}: use :move, :button, :scroll, :send or :quit"
                    )?;
                    out.flush()?;
                }
            }
        }
        if quit {
            break;
        }

        let mut message = Vec::new();
        match session.recv(&mut message) {
            Ok(()) => {
                let kind = message_kind(&message).map_err(session_error)?;
                if kind == KIND_FRAME {
                    let chunk = Frame::decode(&message).map_err(session_error)?;
                    if let Some(frame) = assembler.push(&chunk).map_err(session_error)? {
                        frames += 1;
                        writeln!(
                            out,
                            "frame {} ({}x{}, {} bytes)",
                            frame.seq,
                            frame.width,
                            frame.height,
                            frame.bytes.len()
                        )?;
                        out.flush()?;
                        if let Some(active) = writer.as_mut() {
                            active.write(&frame)?;
                        }
                    }
                }
            }
            Err(TransportError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(TransportError::Closed) => break,
            Err(error) => return Err(error.into()),
        }
    }

    if let Some(active) = writer.as_mut() {
        writeln!(
            out,
            "saved {} frames as PPM to {}",
            active.written,
            active.path.display()
        )?;
        out.flush()?;
    }
    writeln!(out, "session ended: {frames} frames received")?;
    out.flush()?;
    let _ = session.close();
    Ok(())
}

/// The peer record for `name`: a device ID, else a unique alias match.
fn select_peer(data_dir: &Path, name: &str) -> Result<PeerRecord, CliError> {
    let computers = Computers::open(data_dir)?;
    if let Ok(device_id) = name.parse::<DeviceId>() {
        return computers
            .get(&device_id)
            .cloned()
            .ok_or_else(|| CliError::Argument(format!("no computer {device_id}: pair it first")));
    }
    let needle = name.trim().to_lowercase();
    let matches: Vec<PeerRecord> = computers
        .list()
        .into_iter()
        .filter(|record| record.alias().to_lowercase() == needle)
        .collect();
    match matches.len() {
        0 => Err(CliError::Argument(format!(
            "no computer named {name}: pair it first (rhydesk list)"
        ))),
        1 => Ok(matches.into_iter().next().expect("one match")),
        _ => Err(CliError::Argument(format!(
            "several computers match {name}; use the device id"
        ))),
    }
}

/// The daemon address for a peer: `--host` (or `--port`) wins; otherwise the
/// first stored route's address with the daemon port.
fn resolve_addr(record: &PeerRecord, options: &ConnectOptions) -> Result<SocketAddr, CliError> {
    let port = options
        .port
        .or_else(|| options.host.map(|host| host.port()))
        .unwrap_or(DEFAULT_PORT);
    let ip = match options.host {
        Some(host) => host.ip(),
        None => {
            let route = record.routes().first().ok_or_else(|| {
                CliError::Argument(format!(
                    "no route for {}: pair it first or pass --host",
                    record.alias()
                ))
            })?;
            route
                .parse::<SocketAddr>()
                .map_err(|_| {
                    CliError::Argument(format!("stored route is not an address: {route}"))
                })?
                .ip()
        }
    };
    Ok(SocketAddr::from((ip, port)))
}

/// Map a daemon protocol error into a CLI error.
fn session_error(error: DaemonError) -> CliError {
    match error {
        DaemonError::Io(io) => CliError::Io(io),
        other => CliError::Protocol(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_directory::Platform;
    use rhydesk_session::Encoder;
    use std::fs;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rhydesk-cli-connect-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn select_peer_matches_a_unique_alias_case_insensitively() {
        let dir = temp_dir("alias");
        let mut computers = Computers::open(&dir).unwrap();
        let key = [7u8; 32];
        computers
            .add(PeerRecord::new(
                DeviceId::from_public_key(&key),
                key,
                "Studio PC",
                "Studio PC",
                Platform::Linux,
            ))
            .unwrap();

        let found = select_peer(&dir, "studio pc").unwrap();
        assert_eq!(found.alias(), "Studio PC");
        cleanup(&dir);
    }

    #[test]
    fn select_peer_resolves_a_device_id() {
        let dir = temp_dir("device-id");
        let key = [9u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                key,
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();

        let found = select_peer(&dir, &device_id.to_string()).unwrap();
        assert_eq!(found.device_id(), device_id);
        cleanup(&dir);
    }

    #[test]
    fn select_peer_reports_an_unknown_name() {
        let dir = temp_dir("unknown");
        Computers::open(&dir).unwrap();
        assert!(matches!(
            select_peer(&dir, "ghost"),
            Err(CliError::Argument(_))
        ));
        cleanup(&dir);
    }

    #[test]
    fn resolve_addr_prefers_host_then_route_then_default_port() {
        let key = [3u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let mut record = PeerRecord::new(device_id, key, "Road", "Road", Platform::Linux);
        // Seed a route through the store so the private field is set the real way.
        let dir = temp_dir("route");
        let mut computers = Computers::open(&dir).unwrap();
        computers.add(record.clone()).unwrap();
        computers.add_route(&device_id, "10.0.0.5:21000").unwrap();
        record = computers.get(&device_id).unwrap().clone();

        // --host is an explicit endpoint: its port is respected.
        let options = ConnectOptions {
            name: "Road".into(),
            host: Some("10.9.0.1:22000".parse().unwrap()),
            port: None,
            save_frame: None,
        };
        let addr = resolve_addr(&record, &options).unwrap();
        assert_eq!(addr.ip().to_string(), "10.9.0.1");
        assert_eq!(addr.port(), 22000);

        // --port overrides the host's port.
        let options = ConnectOptions {
            name: "Road".into(),
            host: Some("10.9.0.1:22000".parse().unwrap()),
            port: Some(3000),
            save_frame: None,
        };
        assert_eq!(resolve_addr(&record, &options).unwrap().port(), 3000);

        // No host: the stored route's address with the daemon port.
        let options = ConnectOptions {
            name: "Road".into(),
            host: None,
            port: None,
            save_frame: None,
        };
        let addr = resolve_addr(&record, &options).unwrap();
        assert_eq!(addr.ip().to_string(), "10.0.0.5");
        assert_eq!(addr.port(), DEFAULT_PORT);
        cleanup(&dir);
    }

    #[test]
    fn resolve_addr_needs_a_route_or_a_host() {
        let key = [4u8; 32];
        let device_id = DeviceId::from_public_key(&key);
        let record = PeerRecord::new(device_id, key, "Road", "Road", Platform::Linux);
        let options = ConnectOptions {
            name: "Road".into(),
            host: None,
            port: None,
            save_frame: None,
        };
        assert!(matches!(
            resolve_addr(&record, &options),
            Err(CliError::Argument(_))
        ));
    }

    #[test]
    fn plain_lines_stay_text_and_directives_map_to_events() {
        assert!(matches!(
            parse_directive("hello"),
            Directive::Text(text) if text == "hello"
        ));
        assert!(matches!(
            parse_directive(":move 640 480"),
            Directive::Event(InputEvent::PointerMove { x: 640, y: 480 })
        ));
        assert!(matches!(
            parse_directive(":button left down"),
            Directive::Event(InputEvent::Button {
                button: MouseButton::Left,
                down: true,
            })
        ));
        assert!(matches!(
            parse_directive(":button right up"),
            Directive::Event(InputEvent::Button {
                button: MouseButton::Right,
                down: false,
            })
        ));
        assert!(matches!(
            parse_directive(":scroll -2"),
            Directive::Event(InputEvent::Scroll { delta: -2 })
        ));
        assert!(matches!(
            parse_directive(":send hi there"),
            Directive::Event(InputEvent::Text { text }) if text == "hi there\n"
        ));
        assert!(matches!(parse_directive(":quit"), Directive::Quit));
    }

    #[test]
    fn malformed_directives_are_reported_not_sent() {
        assert!(matches!(
            parse_directive(":move abc"),
            Directive::Unknown(_)
        ));
        assert!(matches!(parse_directive(":move 1"), Directive::Unknown(_)));
        assert!(matches!(
            parse_directive(":button up down"),
            Directive::Unknown(_)
        ));
        assert!(matches!(
            parse_directive(":scroll left"),
            Directive::Unknown(_)
        ));
        assert!(matches!(
            parse_directive(":teleport"),
            Directive::Unknown(_)
        ));
        assert!(matches!(parse_directive(":"), Directive::Unknown(_)));
    }

    #[test]
    fn bgra_to_rgb_orders_channels_and_drops_alpha() {
        // One pixel in packed BGRA: B=0x11, G=0x22, R=0x33, A=0xFF.
        let bgra = [0x11, 0x22, 0x33, 0xFF];
        assert_eq!(bgra_to_rgb(&bgra, 1, 1), vec![0x33, 0x22, 0x11]);
    }

    #[test]
    fn the_ppm_writer_replaces_the_previous_image_atomically() {
        let dir = temp_dir("ppm");
        let path = dir.join("shot.ppm");
        let blue = bgra_to_rgb(&[0xFF, 0x00, 0x00, 0x00], 1, 1);
        let red = bgra_to_rgb(&[0x00, 0x00, 0xFF, 0x00], 1, 1);
        write_ppm(&path, 1, 1, &blue).unwrap();
        write_ppm(&path, 1, 1, &red).unwrap();

        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..11], b"P6\n1 1\n255\n");
        assert_eq!(&bytes[11..], &[0xFF, 0x00, 0x00]);
        let temporary = {
            let mut name = path.as_os_str().to_os_string();
            name.push(".tmp");
            PathBuf::from(name)
        };
        assert!(
            !temporary.exists(),
            "the temporary file must be renamed away"
        );
        cleanup(&dir);
    }

    #[test]
    fn a_saved_frame_decodes_to_the_pixels_that_were_sent() {
        let dir = temp_dir("frame-writer");
        let path = dir.join("shot.ppm");
        let (width, height) = (64u32, 48u32);
        let mut bgra = Vec::new();
        for _ in 0..(width as usize) * (height as usize) {
            bgra.extend_from_slice(&[0x33, 0x66, 0x99, 0x00]);
        }
        let mut encoder = Encoder::vp9(width, height, 500).expect("encoder");
        let mut packets = encoder.encode(0, &bgra).expect("encode");
        packets.extend(encoder.flush().expect("flush"));
        assert!(!packets.is_empty(), "no packets encoded");

        let frame = Frame::new(0, 0, width, height, packets[0].data.clone());
        let mut writer = FrameWriter::new(path.clone()).expect("writer");
        writer.write(&frame).expect("write");

        let bytes = fs::read(&path).unwrap();
        let header = format!("P6\n{width} {height}\n255\n");
        assert_eq!(&bytes[..header.len()], header.as_bytes());
        let rgb = &bytes[header.len()..];
        assert_eq!(rgb.len(), (width as usize) * (height as usize) * 3);
        // A solid colour survives VP9 closely; the centre pixel is checked.
        let centre = &rgb[((height as usize) / 2 * (width as usize) + (width as usize) / 2) * 3..];
        assert!((i32::from(centre[0]) - 0x99).abs() <= 2, "red channel");
        assert!((i32::from(centre[1]) - 0x66).abs() <= 2, "green channel");
        assert!((i32::from(centre[2]) - 0x33).abs() <= 2, "blue channel");
        cleanup(&dir);
    }
}
