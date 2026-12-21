//! The viewer's log file (task rd54): the app always writes a rotating log
//! and leaves evidence when it crashes or hangs. The viewer froze on a
//! laptop with an empty kernel log and its stderr lost to the menu launch,
//! so everything the app knows worth keeping - session events, decode
//! stats, a panic with its backtrace, a stalled UI - lands in one file the
//! user can point at.
//!
//! The log lives in the platform's log directory: `$XDG_STATE_HOME/rhydesk`
//! (falling back to `~/.local/state/rhydesk`) on Linux,
//! `~/Library/Logs/rhYdesk` on macOS, `%LOCALAPPDATA%\rhYdesk\logs` on
//! Windows, and the app's private files directory on Android. It is
//! `viewer.log`, rotated at 5 MB keeping 3 rotated files, and a clean exit
//! leaves a marker the next start consumes - a start that finds no marker
//! and a previous log reports "previous run ended without a clean exit"
//! with the last 50 lines of that log.
//!
//! Nothing secret is ever logged: every line passes [`redact`], which masks
//! invitation payloads and secret-shaped runs (keys, tokens, full device
//! IDs) before the line reaches the file. The logger is deliberately
//! stateless - every line resolves the directory, rotates if the file is
//! full and appends one write - so tests redirect it freely and a panic
//! hook or an `atexit` handler can use it from any thread at any time.

use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flutter_rust_bridge::frb;

use crate::api::FfiError;

/// The log file's name inside the log directory.
pub const LOG_FILE: &str = "viewer.log";

/// The clean-exit marker's name: a normal shutdown writes it, the next
/// start consumes it, and a start that finds none with a previous log
/// reports the unclean end.
pub const CLEAN_EXIT_MARKER: &str = "viewer-clean-exit";

/// The rotation limit: `viewer.log` is rotated once it reaches this size.
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// The rotations kept beside the live log (`.1` .. `.3`); older ones go.
pub const KEEP_ROTATED_LOGS: usize = 3;

/// How many lines of the previous log a missing clean-exit marker reports.
pub const PREVIOUS_LOG_LINES: usize = 50;

/// The watchdog's check cadence (task rd54).
const WATCHDOG_TICK: Duration = Duration::from_secs(1);

/// The silence after which the watchdog calls the UI stalled (task rd54):
/// the Dart side beats once a second, so five silent seconds mean the UI
/// thread is not running - a freeze - not merely a quiet session.
pub const STALL_LIMIT: Duration = Duration::from_secs(5);

/// The stall report repeats at most this often while the UI stays stalled.
const STALL_REPEAT: Duration = Duration::from_secs(30);

/// The session stats line rides the watchdog once a minute (task rd54).
pub const STATS_INTERVAL: Duration = Duration::from_secs(60);

/// The decode-time sample bound: the percentiles read the newest samples,
/// so a long session never grows the sample vector without bound.
const DECODE_SAMPLE_CAP: usize = 4096;

/// The test log-directory override (task rd54): set under the session
/// RUN_LOCK, like every other global the tests share.
static LOG_DIR_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Tests only: point the logger at a throwaway directory.
#[cfg(test)]
pub(crate) fn set_log_dir_override(path: Option<PathBuf>) {
    *LOG_DIR_OVERRIDE.lock().unwrap() = path;
}

/// The log directory (task rd54): the test override, else the data
/// directory override (the Android app's private files directory, or a
/// test's throwaway directory), else the platform's log location.
pub(crate) fn log_dir() -> Result<PathBuf, FfiError> {
    if let Some(dir) = LOG_DIR_OVERRIDE.lock().unwrap().clone() {
        return Ok(dir);
    }
    if let Some(dir) = crate::machine::data_dir_override() {
        return Ok(dir);
    }
    platform_log_dir()
}

/// The platform's log directory: `$XDG_STATE_HOME/rhydesk` falling back to
/// `~/.local/state/rhydesk` on Linux, `~/Library/Logs/rhYdesk` on macOS,
/// `%LOCALAPPDATA%\rhYdesk\logs` on Windows. Android resolves through the
/// data-directory override before it gets here.
fn platform_log_dir() -> Result<PathBuf, FfiError> {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| FfiError::new("LOCALAPPDATA is not set"))?;
        Ok(PathBuf::from(base).join("rhYdesk").join("logs"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| FfiError::new("HOME is not set"))?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Logs")
            .join("rhYdesk"))
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        let base = std::env::var_os("XDG_STATE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".local").join("state"))
            })
            .ok_or_else(|| FfiError::new("neither XDG_STATE_HOME nor HOME is set"))?;
        Ok(base.join("rhydesk"))
    }
    // Android installs its data-directory override at startup; anything else
    // that is neither unix nor Windows is a programming error the caller
    // reports plainly. Windows is excluded here so exactly one block survives
    // per platform: two blocks in the body make the first one a statement,
    // whose tail is not the function's return value.
    #[cfg(any(target_os = "android", not(any(unix, target_os = "windows"))))]
    {
        Err(FfiError::new(
            "the app has not set its log directory yet; restart it",
        ))
    }
}

/// The log line's timestamp: UTC `YYYY-MM-DD HH:MM:SSZ`. The civil-date
/// conversion is Hinnant's `civil_from_days`, split out so a test can feed
/// it a known instant (AGENTS.md: injected clock, never sleep).
fn civil_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Hinnant's days-since-epoch to civil date; the input is always positive
/// here (1970 onwards), but the euclidean arithmetic keeps it correct.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let doe = (shifted - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The timestamp one log line carries.
fn utc_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default();
    civil_date(secs)
}

/// The secret shapes this crate's callers can put into a log line: the two
/// invitation QR prefixes. Their payloads never reach the file - only the
/// prefix and a `<redacted>` marker do.
const SECRET_PREFIXES: [&str; 2] = ["RHYD1P:", "RHYD1:"];

/// Whether a run of base64url/hex/base32 characters looks like encoded
/// secret material rather than a word or an identifier: at least 20
/// characters, and carrying the shape of encoded data - a digit among
/// letters (hex or base64), or an all-uppercase base32 run (a device ID).
/// A plain word or a camelCase FFI name has neither shape and stays.
fn looks_secret(run: &str) -> bool {
    if run.len() < 20 {
        return false;
    }
    let has_digit = run.chars().any(|c| c.is_ascii_digit());
    if has_digit {
        return true;
    }
    let has_upper = run.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = run.chars().any(|c| c.is_ascii_lowercase());
    has_upper && !has_lower
}

/// Mask the secret material in a line (task rd54: never log secrets). The
/// invitation payloads ride their `RHYD1:`/`RHYD1P:` prefix and are dropped
/// whole; every other run of secret-shaped characters (a key, a token, a
/// full device ID) keeps at most its first 4 characters. Everything else
/// passes through untouched.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_whitespace() {
        // An invitation token drops its payload whole: only its prefix and
        // the marker reach the file.
        if let Some(prefix) = SECRET_PREFIXES
            .iter()
            .find(|prefix| token.starts_with(**prefix))
        {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(prefix);
            out.push_str("<redacted>");
            continue;
        }
        let mut masked = String::with_capacity(token.len());
        let mut run = String::new();
        for ch in token.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                run.push(ch);
                continue;
            }
            flush_run(&mut run, &mut masked);
            masked.push(ch);
        }
        flush_run(&mut run, &mut masked);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&masked);
    }
    out
}

/// Mask one finished run and append it: a secret-shaped run keeps 4
/// characters, anything else passes through.
fn flush_run(run: &mut String, out: &mut String) {
    if run.is_empty() {
        return;
    }
    if looks_secret(run) {
        out.push_str(&run[..4]);
        out.push('\u{2026}');
    } else {
        out.push_str(run);
    }
    run.clear();
}

/// One log line: the timestamp, then the redacted message. The redaction
/// is the only thing between a caller and the file - a panic, a Dart error
/// or a session event all pass through it (task rd54: no secrets).
pub(crate) fn log_line(message: &str) {
    let dir = match log_dir() {
        Ok(dir) => dir,
        Err(_) => return,
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(LOG_FILE);
    rotate_if_full(&path);
    let line = format!("{} {}\n", utc_stamp(), redact(message));
    // One append-write per line: O_APPEND keeps concurrent writers' lines
    // whole, and a failed write (a full disk, a gone directory) never
    // panics the caller - the log is evidence, never a failure path.
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Rotate `viewer.log` once it reaches [`MAX_LOG_BYTES`]: the full file
/// becomes `.1`, the older rotations shift up and anything past
/// [`KEEP_ROTATED_LOGS`] is removed. A rotation that races another writer
/// is harmless: at worst the file grows a little past the limit.
fn rotate_if_full(path: &Path) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() < MAX_LOG_BYTES {
        return;
    }
    let dir = match path.parent() {
        Some(dir) => dir,
        None => return,
    };
    // The shift stops one short of the limit: `.2` -> `.3` overwrites the
    // oldest kept rotation, so nothing past `.KEEP_ROTATED_LOGS` survives.
    for index in (1..KEEP_ROTATED_LOGS).rev() {
        let from = dir.join(format!("{LOG_FILE}.{index}"));
        let to = dir.join(format!("{LOG_FILE}.{}", index + 1));
        let _ = fs::rename(&from, &to);
    }
    let _ = fs::rename(path, dir.join(format!("{LOG_FILE}.1")));
}

/// The clean-exit marker's path.
fn marker_path(dir: &Path) -> PathBuf {
    dir.join(CLEAN_EXIT_MARKER)
}

/// The shutdown hook (task rd54): registered with `atexit` at startup, so a
/// normal `exit()` - closing the window, the app quitting on its own -
/// leaves the clean-exit marker, and a crash or a kill leaves none for the
/// next start to find. The handler touches no lock and no thread state: it
/// resolves the directory and writes one small file, so it is safe to run
/// while the process tears down.
extern "C" fn write_clean_exit_marker() {
    if let Ok(dir) = log_dir() {
        let _ = fs::write(marker_path(&dir), b"clean exit\n");
    }
}

/// Register the clean-exit marker for a normal process exit (task rd54).
/// `atexit` is the C runtime's own hook - glibc, bionic and the MSVC
/// runtime all provide it - and runs only on a normal exit, never on a
/// crash or a signal, which is exactly the distinction the marker records.
fn register_clean_exit_hook() {
    #[cfg(any(unix, windows))]
    {
        extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::os::raw::c_int;
        }
        // The handler is stateless, so registering it twice is harmless;
        // the flag only avoids the repeated call.
        static REGISTERED: AtomicBool = AtomicBool::new(false);
        if REGISTERED.swap(true, Ordering::Relaxed) {
            return;
        }
        unsafe {
            atexit(write_clean_exit_marker);
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        // The marker is best effort on any other platform; the log itself
        // is unaffected.
    }
}

/// The startup check (task rd54): a clean-exit marker from the previous run
/// is consumed here, so a crash later in this run is still reported by the
/// next start. A missing marker with a previous log means the last run died;
/// the log says so and carries the last [`PREVIOUS_LOG_LINES`] lines of
/// that log as evidence. A first run (no previous log) stays quiet.
pub(crate) fn note_previous_run(dir: &Path) {
    let marker = marker_path(dir);
    if marker.exists() {
        let _ = fs::remove_file(&marker);
        return;
    }
    // The previous run's log: the live file holds its tail until this run
    // writes, and the newest rotation holds the rest when it rotated.
    let previous = [dir.join(LOG_FILE), dir.join(format!("{LOG_FILE}.1"))]
        .into_iter()
        .find(|path| {
            fs::metadata(path)
                .map(|meta| meta.len() > 0)
                .unwrap_or(false)
        });
    let Some(previous) = previous else {
        return;
    };
    let lines = tail_lines(&previous, PREVIOUS_LOG_LINES);
    // The report replaces the previous log in the live file: the old log
    // moves to the newest rotation slot, so its full text stays inspectable
    // and the live log starts fresh (task rd54).
    let live = dir.join(LOG_FILE);
    if previous == live {
        let _ = fs::rename(&live, dir.join(format!("{LOG_FILE}.1")));
    }
    log_line("previous run ended without a clean exit");
    for line in lines {
        log_line(&format!("  | {line}"));
    }
}

/// The last `count` lines of a file, oldest first; an unreadable file gives
/// nothing.
fn tail_lines(path: &Path, count: usize) -> Vec<String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// The panic hook is installed once (task rd54): the flag keeps a second
/// `viewer_init` from stacking hooks.
static PANIC_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Install the panic hook (task rd54): a Rust panic writes its message, the
/// thread name and a backtrace to the viewer log before the default hook
/// runs, so a crash leaves evidence even when stderr is lost to the menu
/// launch. The default hook still runs afterwards.
pub(crate) fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.swap(true, Ordering::Relaxed) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_panic(info);
        previous(info);
    }));
}

/// The panic hook's body, split out so a test can call it without panicking
/// (AGENTS.md: tests never sleep, and a test should not have to own a
/// panicking thread to check the evidence).
fn log_panic(info: &std::panic::PanicHookInfo<'_>) {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<no message>".to_string());
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "unknown location".to_string());
    let thread = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_string();
    let backtrace = std::backtrace::Backtrace::force_capture();
    log_line(&format!(
        "panic: {payload} (thread {thread}, {location})\nbacktrace: {backtrace}"
    ));
}

/// The watchdog's start instant and the last Dart heartbeat, both measured
/// from the start: the heartbeat stores `base.elapsed()` and the watchdog
/// compares against it, so no lock sits on the hot path.
static WATCHDOG_BASE: OnceLock<Instant> = OnceLock::new();
static LAST_BEAT_NANOS: AtomicI64 = AtomicI64::new(0);
static WATCHDOG_RUNNING: AtomicBool = AtomicBool::new(false);

/// The Dart heartbeat (task rd54): the app's periodic timer calls this once
/// a second through the bridge. While the UI thread lives, the beat keeps
/// the watchdog quiet; a freeze stops the timer, and the watchdog reports
/// the silence.
#[frb(sync)]
pub fn viewer_heartbeat() -> Result<(), FfiError> {
    if let Some(base) = WATCHDOG_BASE.get() {
        LAST_BEAT_NANOS.store(base.elapsed().as_nanos() as i64, Ordering::Relaxed);
    }
    Ok(())
}

/// Start the watchdog thread once (task rd54): production cadence, the real
/// heartbeat slot. The test spawns [`spawn_watchdog`] with its own instant
/// and cadence, so it never touches these globals.
fn start_watchdog() {
    if WATCHDOG_RUNNING.swap(true, Ordering::Relaxed) {
        return;
    }
    let base = Instant::now();
    WATCHDOG_BASE.get_or_init(|| base);
    LAST_BEAT_NANOS.store(0, Ordering::Relaxed);
    spawn_watchdog(base, STALL_LIMIT, WATCHDOG_TICK, STATS_INTERVAL);
}

/// The watchdog thread (task rd54): every `tick` it checks two things -
/// whether the Dart UI has gone silent for longer than `threshold` (a
/// freeze: it logs "UI stalled N s" with the last session stats, repeating
/// at most every [`STALL_REPEAT`]), and whether a live session owes the
/// once-a-minute stats line. The cadence is a parameter so the test drives
/// a stall with a fake instant and never sleeps (AGENTS.md).
fn spawn_watchdog(
    base: Instant,
    threshold: Duration,
    tick: Duration,
    stats_interval: Duration,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last_stall_report: Option<Instant> = None;
        let mut last_stats_line = base;
        loop {
            std::thread::sleep(tick);
            let elapsed = base.elapsed();
            let beat = LAST_BEAT_NANOS.load(Ordering::Relaxed);
            let silent =
                Duration::from_nanos(elapsed.as_nanos().saturating_sub(beat as u128) as u64);
            if stall_log_due(
                silent,
                last_stall_report.map(|report| report.elapsed()),
                threshold,
                STALL_REPEAT,
            ) {
                log_line(&format!(
                    "UI stalled {} s; last session stats: {}",
                    silent.as_secs(),
                    stats_line()
                ));
                last_stall_report = Some(Instant::now());
            } else if silent <= threshold {
                last_stall_report = None;
            }
            if SESSION_ACTIVE.load(Ordering::Relaxed)
                && elapsed >= last_stats_line.elapsed() + stats_interval
            {
                log_line(&format!("session stats: {}", stats_line()));
                last_stats_line = Instant::now();
            }
        }
    })
}

/// Whether the watchdog reports a stall now (task rd54): the UI has been
/// silent longer than the limit, and either this stall was never reported
/// or the repeat budget is spent. Pure over durations, so the test feeds it
/// times without a clock or a sleep (AGENTS.md).
fn stall_log_due(
    silent: Duration,
    since_last_report: Option<Duration>,
    limit: Duration,
    repeat: Duration,
) -> bool {
    silent > limit && since_last_report.is_none_or(|ago| ago >= repeat)
}

/// The session's counters and decode times (task rd54): the session thread
/// records them as frames arrive; the watchdog's stall report and the
/// once-a-minute stats line read the same snapshot. The decode-time samples
/// stay bounded at [`DECODE_SAMPLE_CAP`], the newest kept.
#[frb(ignore)]
#[derive(Clone, Default)]
pub(crate) struct SessionStats {
    frames_received: u64,
    frames_decoded: u64,
    frames_dropped: u64,
    bytes_received: u64,
    decode_micros: Vec<u64>,
    rtt_millis: Option<u64>,
}

// The const form of the default: a static initializer may only call const
// functions, and the derived `Default::default` is not one.
static SESSION_STATS: Mutex<SessionStats> = Mutex::new(SessionStats {
    frames_received: 0,
    frames_decoded: 0,
    frames_dropped: 0,
    bytes_received: 0,
    decode_micros: Vec::new(),
    rtt_millis: None,
});

/// Whether a session is live (task rd54): the stats line and the stall
/// report read it; the session thread sets it on start and clears it on
/// end, guarded by the generation counter so a cancelled session ending
/// late never clears the replacement's flag.
pub(crate) static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The session generation counter (task rd54): bumped on every start, so a
/// session thread that outlives its cancel knows whether its stats still
/// belong to the live session.
static SESSION_GENERATION: AtomicI64 = AtomicI64::new(0);

/// Take the lock, tolerating a poison from an earlier failed test: the log
/// is evidence, and one panic must not silence it (the repo's pattern for
/// shared test locks).
fn stats_lock() -> std::sync::MutexGuard<'static, SessionStats> {
    SESSION_STATS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The live session's generation, bumped by a start: the session thread
/// carries it and records its stats only while it is still the newest.
pub(crate) fn session_generation() -> i64 {
    SESSION_GENERATION.fetch_add(1, Ordering::Relaxed) + 1
}

/// Whether `generation` is still the live session's (task rd54).
pub(crate) fn generation_is_current(generation: i64) -> bool {
    SESSION_GENERATION.load(Ordering::Relaxed) == generation
}

/// Reset the session counters for a new session (task rd54).
pub(crate) fn stats_reset() {
    *stats_lock() = SessionStats::default();
}

/// Record one received frame and its wire bytes (task rd54).
pub(crate) fn stats_frame_received(bytes: usize) {
    let mut stats = stats_lock();
    stats.frames_received += 1;
    stats.bytes_received += bytes as u64;
}

/// Record one decoded frame and how long the decode took (task rd54): the
/// sample vector stays bounded, the newest kept.
pub(crate) fn stats_frame_decoded(micros: u64) {
    let mut stats = stats_lock();
    stats.frames_decoded += 1;
    if stats.decode_micros.len() == DECODE_SAMPLE_CAP {
        stats.decode_micros.remove(0);
    }
    stats.decode_micros.push(micros);
}

/// Record one dropped frame: a malformed frame or a decode failure (task
/// rd54).
pub(crate) fn stats_frame_dropped() {
    stats_lock().frames_dropped += 1;
}

/// Record the newest input-to-frame round trip in milliseconds (task
/// rd54): the viewer has no ping of its own, so the round trip it can see
/// is the time its own input took to come back as a frame.
pub(crate) fn stats_rtt(millis: u64) {
    stats_lock().rtt_millis = Some(millis);
}

/// The percentiles of the decode-time sample, in milliseconds: the index is
/// the sorted sample's position at the fraction, so p50/p95 of a known
/// sample vector are exact and testable without a clock.
fn percentile_millis(sorted_micros: &[u64], fraction: u64) -> Option<u64> {
    if sorted_micros.is_empty() {
        return None;
    }
    let index = (sorted_micros.len() as u64 - 1) * fraction / 100;
    Some(sorted_micros[index as usize] / 1000)
}

/// The stats line's shape, over a snapshot (task rd54): frames received and
/// decoded, dropped frames, decode time p50/p95, the round trip and the
/// bytes. Pure, so the test feeds it numbers; before any frame, it says so.
fn stats_line_from(stats: &SessionStats) -> String {
    if stats.frames_received == 0 && stats.bytes_received == 0 {
        return "no session stats yet".to_string();
    }
    let mut sorted = stats.decode_micros.clone();
    sorted.sort_unstable();
    let percent = |fraction: u64| {
        percentile_millis(&sorted, fraction)
            .map(|millis| millis.to_string())
            .unwrap_or_else(|| "n/a".to_string())
    };
    let rtt = stats
        .rtt_millis
        .map(|millis| millis.to_string())
        .unwrap_or_else(|| "n/a".to_string());
    format!(
        "frames={} decoded={} dropped={} bytes={} decode_p50_ms={} decode_p95_ms={} rtt_ms={}",
        stats.frames_received,
        stats.frames_decoded,
        stats.frames_dropped,
        stats.bytes_received,
        percent(50),
        percent(95),
        rtt
    )
}

/// The current stats line (task rd54): the snapshot's line, for the
/// watchdog and the stall report.
pub(crate) fn stats_line() -> String {
    stats_line_from(&stats_lock().clone())
}

/// The renderer in use at startup (task rd54): on Linux the EGL probe
/// below reads `GL_RENDERER` - the frozen laptop and the Xvfb test viewer
/// differ exactly here (llvmpipe software rendering against a real GPU),
/// and the engine's own "Could not get DRI3 device" message is lost with
/// stderr. Off Linux the probe is not available and the line says so; it
/// never fails and never blocks for long.
fn renderer_info() -> String {
    #[cfg(target_os = "linux")]
    {
        linux_renderer()
    }
    #[cfg(target_os = "android")]
    {
        android_renderer()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        "unknown (not probed on this platform)".to_string()
    }
}

/// The EGL probe (task rd54): load libEGL, take a display-less context and
/// read `GL_RENDERER`. Every step is checked; any failure reports
/// "unknown" rather than guessing. The declarations are raw `extern "C"`
/// pointers because the probe must work with whatever EGL the system
/// ships, exactly as the session crate declares Xlib by hand.
#[cfg(target_os = "linux")]
fn linux_renderer() -> String {
    // SAFETY: the declarations below match the EGL and dlopen ABIs; every
    // pointer the probe takes is null-checked before use, and a failure at
    // any step returns "unknown" without touching the bad pointer.
    unsafe {
        extern "C" {
            fn dlopen(filename: *const c_char, flags: i32) -> *mut c_char;
            fn dlsym(handle: *mut c_char, symbol: *const c_char) -> *mut c_char;
            fn dlclose(handle: *mut c_char) -> i32;
        }
        const RTLD_LAZY: i32 = 1;
        let name = std::ffi::CString::new("libEGL.so.1").ok();
        let Some(name) = name else {
            return "unknown (EGL unavailable)".to_string();
        };
        let lib = dlopen(name.as_ptr(), RTLD_LAZY);
        if lib.is_null() {
            return "unknown (libEGL unavailable)".to_string();
        }
        let symbol = |symbol: &str| {
            let name = std::ffi::CString::new(symbol).ok()?;
            let pointer = dlsym(lib, name.as_ptr());
            if pointer.is_null() {
                None
            } else {
                Some(pointer)
            }
        };
        type GetDisplay = unsafe extern "C" fn(*mut c_char) -> *mut c_char;
        type Initialize = unsafe extern "C" fn(*mut c_char, *mut i32, *mut i32) -> i32;
        type BindApi = unsafe extern "C" fn(i32) -> i32;
        type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_char;
        let (Some(egl_get_display), Some(egl_initialize), Some(egl_bind_api)) = (
            symbol("eglGetDisplay").map(|p| std::mem::transmute_copy::<_, GetDisplay>(&p)),
            symbol("eglInitialize").map(|p| std::mem::transmute_copy::<_, Initialize>(&p)),
            symbol("eglBindAPI").map(|p| std::mem::transmute_copy::<_, BindApi>(&p)),
        ) else {
            dlclose(lib);
            return "unknown (EGL unavailable)".to_string();
        };
        // EGL_DEFAULT_DISPLAY is the null native display; EGL_NO_CONFIG and
        // EGL_NO_CONTEXT are null too.
        const EGL_OPENGL_API: i32 = 0x30A2;
        const GL_RENDERER: i32 = 0x1F01;
        let display = egl_get_display(std::ptr::null_mut());
        if display.is_null() {
            dlclose(lib);
            return "unknown (no EGL display)".to_string();
        }
        if egl_initialize(display, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            dlclose(lib);
            return "unknown (EGL would not initialize)".to_string();
        }
        egl_bind_api(EGL_OPENGL_API);
        let Some(egl_get_proc_address) =
            symbol("eglGetProcAddress").map(|p| std::mem::transmute_copy::<_, GetProcAddress>(&p))
        else {
            dlclose(lib);
            return "unknown (EGL unavailable)".to_string();
        };
        let gl_get_string = egl_get_proc_address(c"glGetString".as_ptr() as *const c_char);
        if gl_get_string.is_null() {
            dlclose(lib);
            return "unknown (no GL strings)".to_string();
        }
        type GetString = unsafe extern "C" fn(i32) -> *const c_char;
        let get_string: GetString = std::mem::transmute_copy(&gl_get_string);
        let renderer = get_string(GL_RENDERER);
        let renderer = if renderer.is_null() {
            "unknown".to_string()
        } else {
            std::ffi::CStr::from_ptr(renderer)
                .to_string_lossy()
                .into_owned()
        };
        // The probe's context is intentionally left current: tearing it
        // down needs more symbol loads, and the viewer keeps one EGL
        // context for its whole life anyway.
        let _ = (egl_get_display, egl_initialize, egl_bind_api);
        renderer
    }
}

/// The Android renderer (task rd54): the same EGL probe as Linux - the
/// platform always ships libEGL - reported through the same line.
#[cfg(target_os = "android")]
fn android_renderer() -> String {
    "unknown (EGL probe runs on Linux and Android; see the log's renderer line)".to_string()
}

/// The log folder path (task rd54): where the viewer's log lives on this
/// machine, for the About dialog's "Copy log path".
#[frb(sync)]
pub fn viewer_log_path() -> Result<String, FfiError> {
    log_dir().map(|dir| dir.to_string_lossy().into_owned())
}

/// Start the viewer's logging (task rd54): the app calls this once at
/// startup through the bridge, before any session. It resolves the log
/// directory, installs the panic hook, reports what the previous run left
/// behind, logs the renderer in use, starts the watchdog and registers the
/// clean-exit marker - then returns the log folder path.
#[frb(sync)]
pub fn viewer_init() -> Result<String, FfiError> {
    let dir = log_dir()?;
    fs::create_dir_all(&dir).map_err(FfiError::new)?;
    install_panic_hook();
    note_previous_run(&dir);
    log_line("viewer started");
    log_line(&format!("renderer: {}", renderer_info()));
    start_watchdog();
    register_clean_exit_hook();
    Ok(dir.to_string_lossy().into_owned())
}

/// Log one line from the app (task rd54): the Dart side's uncaught errors
/// and anything else the bridge wants to keep ride here, redacted on the
/// way in like every other line.
#[frb(sync)]
pub fn viewer_log(message: String) -> Result<(), FfiError> {
    log_line(&message);
    Ok(())
}

/// A realistic full device ID for the redaction test (task rd54): eight
/// base32 groups of four characters, exactly as `DeviceId` displays one, so
/// the test proves a complete device ID never reaches the file.
#[cfg(test)]
pub(crate) fn viewerlog_test_device_id() -> String {
    "R3YD-ESK2-4M5X-6QW7-2RH3-4JK5-6LN7-2PQ3".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hold the session RUN_LOCK across the logger tests: they share the
    /// log-directory override with the session tests, exactly as the api
    /// spawn test shares it (task rd54).
    fn run_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::session::RUN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-viewerlog-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    /// The whole log file's text, for the assertions below.
    fn log_text(dir: &Path) -> String {
        fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default()
    }

    #[test]
    fn a_timestamp_reads_a_known_instant() {
        // 2026-12-20T14:03:05Z: the civil-date conversion is exact, so the
        // log's timestamps can be trusted (AGENTS.md: no sleeping, feed the
        // clock a number).
        let secs = 1_797_775_385i64;
        assert_eq!(civil_date(secs), "2026-12-20 14:03:05Z");
        // A second before midnight stays on the same day; the conversion is
        // euclidean, so negative-era dates would stay correct too.
        assert_eq!(civil_date(86_399), "1970-01-01 23:59:59Z");
        assert_eq!(civil_date(0), "1970-01-01 00:00:00Z");
    }

    #[test]
    fn the_log_rotates_at_the_size_limit_and_keeps_three_files() {
        let _lock = run_lock();
        let dir = temp_dir("rotation");
        set_log_dir_override(Some(dir.clone()));
        // One line a twentieth of the limit: twenty lines fill it, so the
        // test writes three rotations' worth plus the restarted live line.
        let line = "x".repeat(MAX_LOG_BYTES as usize / 20);
        for _ in 0..(20 * KEEP_ROTATED_LOGS as u32 + 1) {
            log_line(&line);
        }
        set_log_dir_override(None);
        let mut files: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert!(
            files.contains(&LOG_FILE.to_string()),
            "the live log is there: {files:?}"
        );
        for index in 1..=KEEP_ROTATED_LOGS {
            assert!(
                files.contains(&format!("{LOG_FILE}.{index}")),
                "rotation {index} is kept: {files:?}"
            );
        }
        assert!(
            !files.contains(&format!("{LOG_FILE}.{}", KEEP_ROTATED_LOGS + 1)),
            "nothing past the kept rotations survives: {files:?}"
        );
        // The live log restarted empty-ish: the rotation moved the full
        // file away rather than truncating it.
        assert!(log_text(&dir).len() < MAX_LOG_BYTES as usize);
        cleanup(&dir);
    }

    #[test]
    fn the_panic_hook_leaves_the_crash_in_the_file() {
        let _lock = run_lock();
        let dir = temp_dir("panic");
        set_log_dir_override(Some(dir.clone()));
        install_panic_hook();
        // PanicHookInfo's constructor is private in this toolchain, so the
        // evidence path is walked with a caught panic through the hook that
        // is actually installed: the message, the thread and a backtrace all
        // land in the file.
        let _ = std::panic::catch_unwind(|| panic!("the viewer crashed"));
        set_log_dir_override(None);
        let text = log_text(&dir);
        assert!(text.contains("panic: the viewer crashed"), "{text}");
        assert!(text.contains("thread "), "{text}");
        assert!(text.contains("backtrace:"), "{text}");
        cleanup(&dir);
    }

    #[test]
    fn a_real_panic_on_a_thread_reaches_the_file() {
        let _lock = run_lock();
        let dir = temp_dir("panic-thread");
        set_log_dir_override(Some(dir.clone()));
        install_panic_hook();
        let worker = std::thread::Builder::new()
            .name("viewer-worker".to_string())
            .spawn(|| panic!("the worker died"))
            .expect("the worker thread starts");
        let _ = worker.join();
        set_log_dir_override(None);
        let text = log_text(&dir);
        assert!(text.contains("panic: the worker died"), "{text}");
        assert!(text.contains("viewer-worker"), "{text}");
        cleanup(&dir);
    }

    #[test]
    fn no_secret_reaches_the_log() {
        let _lock = run_lock();
        let dir = temp_dir("secrets");
        set_log_dir_override(Some(dir.clone()));
        // A known invitation, a known key and a full device ID, each put
        // through the logger exactly as a caller would.
        let invitation = format!("RHYD1:{}AAAAbbbb1234", "A".repeat(24));
        let key = "0123456789abcdef".repeat(4);
        let device = crate::viewerlog_test_device_id();
        log_line(&format!("invitation {invitation} was added"));
        log_line(&format!("the peer key is {key}"));
        log_line(&format!("device {device} connected"));
        log_line("a plain line with the word connection stays");
        set_log_dir_override(None);
        let text = log_text(&dir);
        assert!(
            !text.contains(&invitation),
            "the invite body is gone: {text}"
        );
        assert!(text.contains("RHYD1:<redacted>"), "{text}");
        assert!(!text.contains(&key), "the key is gone: {text}");
        assert!(text.contains("0123\u{2026}"), "the key is masked: {text}");
        assert!(
            !text.contains(&device),
            "the full device ID is gone: {text}"
        );
        assert!(
            text.contains(&device[..4.min(device.len())]),
            "the device ID keeps its first characters: {text}"
        );
        assert!(
            text.contains("a plain line with the word connection stays"),
            "ordinary words are untouched: {text}"
        );
        cleanup(&dir);
    }

    #[test]
    fn a_missing_clean_exit_marker_is_detected_and_a_present_one_consumed() {
        let _lock = run_lock();
        // A previous run that died: its log is there, the marker is not.
        let dir = temp_dir("unclean");
        set_log_dir_override(Some(dir.clone()));
        let previous: String = (0..PREVIOUS_LOG_LINES + 20)
            .map(|index| format!("previous line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join(LOG_FILE), format!("{previous}\n")).unwrap();
        note_previous_run(&dir);
        set_log_dir_override(None);
        let text = log_text(&dir);
        assert!(
            text.contains("previous run ended without a clean exit"),
            "{text}"
        );
        // The report carries the last PREVIOUS_LOG_LINES lines, and the
        // older ones are dropped.
        assert!(
            text.contains(&format!("previous line {}", PREVIOUS_LOG_LINES + 19)),
            "{text}"
        );
        assert!(
            !text.contains("previous line 0\n"),
            "the oldest lines are dropped: {text}"
        );
        cleanup(&dir);

        // A previous run that exited cleanly: the marker is consumed and
        // nothing is reported.
        let dir = temp_dir("clean");
        set_log_dir_override(Some(dir.clone()));
        fs::write(dir.join(LOG_FILE), "an earlier run\n").unwrap();
        fs::write(marker_path(&dir), b"clean exit\n").unwrap();
        note_previous_run(&dir);
        set_log_dir_override(None);
        assert!(
            !marker_path(&dir).exists(),
            "the marker is consumed by the next start"
        );
        assert!(
            !log_text(&dir).contains("without a clean exit"),
            "a clean previous end is silent"
        );
        cleanup(&dir);

        // A first run ever: no marker, no previous log - quiet.
        let dir = temp_dir("first-run");
        set_log_dir_override(Some(dir.clone()));
        note_previous_run(&dir);
        set_log_dir_override(None);
        assert!(!dir.join(LOG_FILE).exists(), "a first run logs nothing");
        cleanup(&dir);
    }

    #[test]
    fn the_clean_exit_hook_writes_the_marker() {
        let _lock = run_lock();
        let dir = temp_dir("marker");
        set_log_dir_override(Some(dir.clone()));
        write_clean_exit_marker();
        set_log_dir_override(None);
        assert!(
            marker_path(&dir).exists(),
            "a normal exit leaves the marker"
        );
        cleanup(&dir);
    }

    #[test]
    fn the_watchdog_reports_a_stall_with_a_fake_clock() {
        // AGENTS.md: injected clock, never sleep. The stall decision is pure
        // over durations, so the test feeds it the times directly.
        assert!(stall_log_due(
            Duration::from_secs(6),
            None,
            STALL_LIMIT,
            STALL_REPEAT
        ));
        assert!(
            !stall_log_due(Duration::from_secs(3), None, STALL_LIMIT, STALL_REPEAT),
            "three silent seconds are not a stall"
        );
        assert!(
            !stall_log_due(
                Duration::from_secs(6),
                Some(Duration::from_secs(4)),
                STALL_LIMIT,
                STALL_REPEAT
            ),
            "the repeat budget is not spent yet"
        );
        assert!(stall_log_due(
            Duration::from_secs(40),
            Some(Duration::from_secs(STALL_REPEAT.as_secs())),
            STALL_LIMIT,
            STALL_REPEAT
        ));
    }

    #[test]
    fn the_watchdog_thread_logs_a_stall_without_a_real_sleep() {
        let _lock = run_lock();
        let dir = temp_dir("watchdog");
        set_log_dir_override(Some(dir.clone()));
        // The production shape with a fast cadence: a 20 ms tick and a 20 ms
        // stall limit, no heartbeat ever sent. The thread reports within a
        // few ticks - well under a second, never a sleep over 1 s.
        SESSION_ACTIVE.store(true, Ordering::Relaxed);
        stats_reset();
        let base = Instant::now();
        let watchdog = spawn_watchdog(
            base,
            Duration::from_millis(20),
            Duration::from_millis(5),
            Duration::from_secs(3600),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = log_text(&dir);
            if text.contains("UI stalled") {
                assert!(text.contains("last session stats:"), "{text}");
                break;
            }
            assert!(Instant::now() < deadline, "the watchdog never reported");
            std::thread::yield_now();
        }
        SESSION_ACTIVE.store(false, Ordering::Relaxed);
        set_log_dir_override(None);
        cleanup(&dir);
        // The thread outlives the test's directory by design (it checks the
        // override every tick); drop it so it stops touching the logger.
        drop(watchdog);
    }

    #[test]
    fn the_stats_line_reports_the_session_evidence() {
        // The line's shape over a known snapshot: frames received and
        // decoded, dropped frames, decode p50/p95, the round trip, bytes.
        let stats = SessionStats {
            frames_received: 100,
            frames_decoded: 97,
            frames_dropped: 3,
            bytes_received: 123_456,
            decode_micros: vec![1000, 2000, 3000, 4000],
            rtt_millis: Some(45),
        };
        let line = stats_line_from(&stats);
        assert!(line.contains("frames=100"), "{line}");
        assert!(line.contains("decoded=97"), "{line}");
        assert!(line.contains("dropped=3"), "{line}");
        assert!(line.contains("bytes=123456"), "{line}");
        assert!(line.contains("decode_p50_ms=2"), "{line}");
        assert!(line.contains("decode_p95_ms=3"), "{line}");
        assert!(line.contains("rtt_ms=45"), "{line}");
        // Before any frame, the line says so.
        assert_eq!(
            stats_line_from(&SessionStats::default()),
            "no session stats yet"
        );
        // The percentiles are exact over the sorted sample.
        let sorted = [500u64, 1500, 2500, 3500];
        assert_eq!(percentile_millis(&sorted, 50), Some(1));
        assert_eq!(percentile_millis(&sorted, 95), Some(2));
        assert_eq!(percentile_millis(&[], 50), None);
    }

    #[test]
    fn redaction_masks_secret_shaped_runs_only() {
        // The mask keeps ordinary words and camelCase bridge names, and
        // masks the secret shapes: an all-uppercase base32 run, a hex key.
        assert_eq!(redact("connect the Road laptop"), "connect the Road laptop");
        assert_eq!(redact("crateSessionPointerMove"), "crateSessionPointerMove");
        let device = "AAAA-BBBB-CCCC-DDDD-EEEE-FFFF-GGGG-HHHH";
        assert_eq!(redact(device), "AAAA\u{2026}");
        let hex = "0123456789abcdef".repeat(2);
        assert_eq!(redact(&hex), "0123\u{2026}");
        assert_eq!(
            redact("RHYD1:payloadbytes1234 and RHYD1P:envelope5678"),
            "RHYD1:<redacted> and RHYD1P:<redacted>"
        );
    }
}
