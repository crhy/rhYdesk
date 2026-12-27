//! The seven-day record of refused connection attempts and the red warning
//! they raise (issue #40).
//!
//! Every refused connection - busy, revoked, expired, wrong credentials, not
//! accepting - is one [`Attempt`]: when it happened, from where, which device
//! (when the hello proved one), the name the inbound list knows and the name
//! the stranger claimed, and why it was refused. The list is bounded to
//! [`ATTEMPTS_MAX`] entries and kept for [`ATTEMPT_KEEP_SECS`], persisted in
//! the data directory so a restart does not lose the week.
//!
//! A warning is raised at most once per address in [`WARN_WINDOW_SECS`]: the
//! attempts folded into a suppressed warning are counted and shown as "and N
//! more", so a port scan that sends no valid preface is counted, not shown one
//! connection at a time. The place is an offline estimate built by
//! [`crate::place`]; this module only shapes the words.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rhydesk_core::protocol::Warning;
use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};

use crate::lock::lock_state;

/// The file the attempt list is persisted in, inside the data directory.
const ATTEMPTS_FILE: &str = "attempts.json";

/// How many attempts the list keeps: the bounded tail (issue #40 step 2).
pub const ATTEMPTS_MAX: usize = 500;

/// How long an attempt is kept: seven days (issue #40 step 2).
pub const ATTEMPT_KEEP_SECS: u64 = 7 * 24 * 60 * 60;

/// How long one address waits between two warnings: sixty seconds (issue
/// #40 step 2). Attempts inside the window are folded into the next warning.
pub const WARN_WINDOW_SECS: u64 = 60;

/// How many addresses the warning gate remembers at once (qr4b step 4): an
/// entry whose window has passed is dropped, and the map is capped, so a scan
/// from thousands of addresses cannot grow it without bound.
const WARNED_MAX: usize = 1000;

/// How long attempts.json waits between two writes (qr4b step 4): five seconds,
/// plus one final write at shutdown, so a scan does not turn every attempt into
/// a file write.
const SAVE_INTERVAL_SECS: u64 = 5;

/// Why one connection attempt was refused (issue #40 step 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptReason {
    /// Somebody is already connected (one controller at a time).
    Busy,
    /// The device's access was revoked.
    Revoked,
    /// The device's grant expired.
    Expired,
    /// The credentials were wrong, malformed or unknown.
    WrongCredentials,
    /// The machine is not accepting connections right now.
    NotAccepting,
    /// The owner blocked this address for twenty-four hours (issue #40 step 4).
    Blocked,
}

impl AttemptReason {
    /// The plain words the warning shows for this reason.
    pub fn words(self) -> &'static str {
        match self {
            Self::Busy => "somebody is already connected",
            Self::Revoked => "access revoked",
            Self::Expired => "access grant expired",
            Self::WrongCredentials => "wrong credentials",
            Self::NotAccepting => "this computer is not accepting connections right now",
            Self::Blocked => "this address is blocked by the host",
        }
    }
}

/// One refused connection attempt (issue #40 step 2).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    /// When it happened, unix seconds (the hub's clock).
    pub time: u64,
    /// The peer address the daemon saw, "ip:port".
    pub peer: String,
    /// The device ID, when the hello proved one.
    pub device: Option<DeviceId>,
    /// The name the inbound list knows for the device, when there is one.
    pub name: Option<String>,
    /// The name the stranger claimed in its hello, untrusted.
    pub claimed: Option<String>,
    /// Why it was refused.
    pub reason: AttemptReason,
    /// Whether the connection said `probe` in its hello (task qr4c step 1): an
    /// online check, not a real reach. A probe is kept in the list but never
    /// counted in "and N more" (task qr4c step 4).
    #[serde(default)]
    pub probe: bool,
}

/// Whether to raise a warning now, and how many further attempts from this
/// address it folds in ("and N more").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gate {
    /// Show a warning now.
    pub warn: bool,
    /// How many further attempts from this address were folded into it.
    pub more: u32,
}

/// The last warning shown for one address, and how many were folded since.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct WarnState {
    last: u64,
    suppressed: u32,
}

/// The persisted shape of the attempt list.
#[derive(Default, Serialize, Deserialize)]
struct LogFile {
    entries: Vec<Attempt>,
    warned: HashMap<String, WarnState>,
    /// When the file was last written, unix seconds (qr4b step 4): the write
    /// is throttled to [`SAVE_INTERVAL_SECS`], plus one at shutdown.
    #[serde(default)]
    saved_at: u64,
}

/// The bounded, seven-day record of refused attempts and the warning gate.
pub struct AttemptLog {
    inner: Mutex<LogFile>,
    path: PathBuf,
}

impl AttemptLog {
    /// Open the log in `data_dir`, reading the persisted list when it is there
    /// and well-formed. A missing or corrupt file starts an empty week.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(ATTEMPTS_FILE);
        let inner = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LogFile>(&bytes).ok())
            .unwrap_or_default();
        Self {
            inner: Mutex::new(inner),
            path,
        }
    }

    /// Record one attempt, prune the list to seven days and [`ATTEMPTS_MAX`],
    /// and decide whether to raise a warning now. The gate folds attempts from
    /// one address inside [`WARN_WINDOW_SECS`] into the next warning, so a scan
    /// is counted, not shown one connection at a time.
    pub fn record(&self, attempt: &Attempt, now: u64) -> Gate {
        let mut log = lock_state(&self.inner, "attempt log");
        // Task rz2b step 2: a stranger - one that proved no paired key - is
        // logged at most one line per address and day, so a scanner knocking
        // all day does not fill the record. A proven key (a device) is always
        // kept: those are the cases that mean something. The duplicate only
        // withholds the record line; the warning gate below still runs for
        // every knock, so a scan is counted even when the record keeps one.
        let duplicate_stranger = attempt.device.is_none()
            && log.entries.iter().any(|entry| {
                entry.device.is_none()
                    && day_key(&entry.peer, entry.time) == day_key(&attempt.peer, attempt.time)
            });
        if !duplicate_stranger {
            log.entries.push(attempt.clone());
        }
        let cutoff = now.saturating_sub(ATTEMPT_KEEP_SECS);
        log.entries.retain(|entry| entry.time >= cutoff);
        if log.entries.len() > ATTEMPTS_MAX {
            let drop = log.entries.len() - ATTEMPTS_MAX;
            log.entries.drain(0..drop);
        }

        // Task qr4c step 4: "and N more" never counts attempts from this
        // computer or probes. They stay in the list and keep the warning window,
        // but they add nothing to the folded count.
        let counts = !attempt.probe && !peer_is_local(&attempt.peer);
        let key = ip_key(&attempt.peer);
        let gate = match log.warned.get(&key) {
            Some(state) if now.saturating_sub(state.last) < WARN_WINDOW_SECS => {
                let state = log.warned.get_mut(&key).expect("the key was just read");
                if counts {
                    state.suppressed = state.suppressed.saturating_add(1);
                }
                Gate {
                    warn: false,
                    more: state.suppressed,
                }
            }
            _ => {
                // Show now: carry the folded count from the last window, then
                // start a fresh window.
                let more = log
                    .warned
                    .get(&key)
                    .map(|state| state.suppressed)
                    .unwrap_or(0);
                log.warned.insert(
                    key,
                    WarnState {
                        last: now,
                        suppressed: 0,
                    },
                );
                Gate { warn: true, more }
            }
        };
        // qr4b step 4: the gate's map stays bounded. Entries whose window has
        // passed are stale; past the cap, the oldest go first.
        log.warned
            .retain(|_, state| now.saturating_sub(state.last) < WARN_WINDOW_SECS);
        if log.warned.len() > WARNED_MAX {
            let mut order: Vec<(u64, String)> = log
                .warned
                .iter()
                .map(|(key, state)| (state.last, key.clone()))
                .collect();
            order.sort();
            for (_, key) in order.drain(..log.warned.len() - WARNED_MAX) {
                log.warned.remove(&key);
            }
        }
        // qr4b step 4: the file is written at most once per five seconds; the
        // shutdown flush ([`AttemptLog::flush`]) writes what the throttle held.
        let due = now.saturating_sub(log.saved_at) >= SAVE_INTERVAL_SECS;
        if due {
            log.saved_at = now;
        }
        drop(log);
        if due {
            self.save();
        }
        gate
    }

    /// The attempts kept, oldest first.
    pub fn entries(&self) -> Vec<Attempt> {
        lock_state(&self.inner, "attempt log").entries.clone()
    }

    /// Write the list now, regardless of the throttle (qr4b step 4): the
    /// shutdown path calls this so the last attempts are not held back.
    pub fn flush(&self) {
        self.save();
    }

    /// Persist the list, best effort: a failed write never breaks a session.
    fn save(&self) {
        let log = lock_state(&self.inner, "attempt log");
        if let Ok(bytes) = serde_json::to_vec(&*log) {
            let _ = std::fs::write(&self.path, bytes);
        }
    }
}

/// Whether `peer` started on this computer (task qr4c step 4): only an address
/// of a local interface can be bound here. The mesh sentinel (loopback, port 0)
/// is a visitor from elsewhere, not this computer. Mirrors the hub's check.
fn peer_is_local(peer: &str) -> bool {
    match peer.parse::<SocketAddr>() {
        Ok(addr) if addr.port() != 0 => std::net::UdpSocket::bind((addr.ip(), 0)).is_ok(),
        _ => false,
    }
}

/// The address's IP as the warning gate's key: the port never throttles a
/// warning, only the host does.
fn ip_key(peer: &str) -> String {
    match peer.parse::<SocketAddr>() {
        // Mesh visitors share the loopback sentinel with port 0. A program on
        // this computer comes from the same address and must not use up the
        // warning a mesh visitor deserves.
        Ok(addr) if addr.ip().is_loopback() && addr.port() == 0 => "mesh".to_string(),
        Ok(addr) => addr.ip().to_string(),
        Err(_) => peer.to_string(),
    }
}

/// The address and the day, for the one-line-per-stranger-per-day record
/// (task rz2b step 2): the port never separates two knocks from the same place.
/// The key is [`ip_key`], so the mesh sentinel (loopback, port 0) is its own
/// address and does not fold into a program on this computer.
fn day_key(peer: &str, time: u64) -> String {
    format!("{}/{}", ip_key(peer), time / 86_400)
}

/// The warning's time in plain words: "2026-12-23 17:05:44 UTC". The daemon
/// carries no date library, so the civil date is computed from the day count
/// (days since 1970-01-01), which is exact for every unix second this record
/// holds.
pub fn time_text(unix: u64) -> String {
    let days = i64::try_from(unix / 86_400).unwrap_or(i64::MAX);
    let seconds = unix % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

/// The warning's time the way rhY reads it (qr4b step 7): the machine's local
/// time, "today at 5:05 p.m." for today and "Dec 23 at 5:05 p.m." for another
/// day - never UTC, never a military clock.
pub fn local_time_text(unix: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let offset = local_offset_secs(now);
    render_local(now + offset, unix as i64 + offset)
}

/// Render two local-clock instants: the current one decides whether the
/// warning's is "today", and both feed the 12-hour clock.
fn render_local(now: i64, at: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let clock = clock_text(at.rem_euclid(86_400) as u32);
    let (year, month, day) = civil_from_days(at.div_euclid(86_400));
    let (now_year, now_month, now_day) = civil_from_days(now.div_euclid(86_400));
    if (year, month, day) == (now_year, now_month, now_day) {
        return format!("today at {clock}");
    }
    let day_text = format!("{} {}", MONTHS[(month - 1) as usize], day);
    if year == now_year {
        format!("{day_text} at {clock}")
    } else {
        format!("{day_text}, {year} at {clock}")
    }
}

/// A unix second of day as rhY writes the clock: "5:05 p.m.", no leading zero
/// on the hour, no seconds.
fn clock_text(seconds: u32) -> String {
    let hour = seconds / 3_600;
    let minute = (seconds % 3_600) / 60;
    let hour12 = if hour.is_multiple_of(12) {
        12
    } else {
        hour % 12
    };
    let suffix = if hour < 12 { "a.m." } else { "p.m." };
    format!("{hour12}:{minute:02} {suffix}")
}

/// The days from 1970-01-01 to a civil date (the reverse of
/// [`civil_from_days`], Howard Hinnant's algorithm); only the Windows offset
/// needs it, since unix reads the offset straight from `localtime_r`.
#[cfg(windows)]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = if shifted >= 0 { shifted } else { shifted - 399 } / 400;
    let year_of_era = shifted - era * 400;
    let month_of_era = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month_of_era + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The machine's UTC offset in seconds right now.
#[cfg(unix)]
fn local_offset_secs(_now: i64) -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64) as libc::time_t;
    unsafe {
        let mut broken: libc::tm = std::mem::zeroed();
        // SAFETY: `broken` is a zeroed tm that localtime_r fills; the pointer
        // is valid for the call.
        if libc::localtime_r(&secs, &mut broken).is_null() {
            return 0;
        }
        // A C long: 32 bits on 32-bit phones.
        #[allow(clippy::useless_conversion)]
        i64::from(broken.tm_gmtoff)
    }
}

/// The machine's UTC offset on Windows: `GetLocalTime` and `GetSystemTime`
/// both fill the current instant, so their civil difference is the offset.
#[cfg(windows)]
fn local_offset_secs(_now: i64) -> i64 {
    let mut local = SystemTimeWin::default();
    let mut utc = SystemTimeWin::default();
    unsafe {
        // SAFETY: kernel32 is linked for the Windows target; both structs are
        // initialized integers and live across the calls.
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
    }
    let local_secs = days_from_civil(
        i64::from(local.w_year),
        u32::from(local.w_month),
        u32::from(local.w_day),
    ) * 86_400
        + i64::from(local.w_hour) * 3_600
        + i64::from(local.w_minute) * 60
        + i64::from(local.w_second);
    let utc_secs = days_from_civil(
        i64::from(utc.w_year),
        u32::from(utc.w_month),
        u32::from(utc.w_day),
    ) * 86_400
        + i64::from(utc.w_hour) * 3_600
        + i64::from(utc.w_minute) * 60
        + i64::from(utc.w_second);
    // The two reads can straddle a second; every real offset is whole minutes.
    (local_secs - utc_secs + 30).div_euclid(60) * 60
}

/// `SYSTEMTIME` (minwinbase.h).
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct SystemTimeWin {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
    fn GetSystemTime(lp_system_time: *mut SystemTimeWin);
}

/// The civil date `days` after 1970-01-01 (Howard Hinnant's algorithm): exact
/// for the whole range of unix seconds, leap years included.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let of_era = shifted - era * 146_097;
    let of_year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let year = of_year + era * 400;
    let day_of_year = of_era - (365 * of_year + of_year / 4 - of_year / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    (year + i64::from(u32::from(month <= 2)), month, day)
}

/// Build the warning for one attempt: who, address, place, time, reason and
/// the folded count (issue #40 step 4). The stranger's claimed name is cut and
/// cleaned; a known device's name is shown as the inbound list knows it.
pub fn warning_for(attempt: &Attempt, more: u32, place: &str) -> Warning {
    // A mesh visitor arrives as the loopback sentinel (127.0.0.1:0): its
    // warning names the mesh, and its block names the device, not the address
    // (qr4b step 1).
    let mesh = attempt
        .peer
        .parse::<SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback() && addr.port() == 0);
    Warning {
        time: attempt.time,
        who: who_text(attempt),
        address: attempt.peer.clone(),
        place: place.to_string(),
        reason: attempt.reason.words().to_string(),
        known: attempt.name.is_some(),
        mesh,
        device: attempt.device.map(|id| id.to_string()),
        more,
    }
}

/// Who tried, for the warning: the known name for a post-handshake refusal,
/// "says it is ... (not verified)" for a hello's unproven claim (qr4b step 2),
/// or "Unknown device" (issue #40 step 4).
pub fn who_text(attempt: &Attempt) -> String {
    if let Some(name) = &attempt.name {
        return name.clone();
    }
    if let Some(claimed) = &attempt.claimed {
        return format!("says it is {} (not verified)", sanitize_name(claimed));
    }
    "Unknown device".to_string()
}

/// A stranger's claimed name, made safe to show (issue #40 step 4): at most
/// 40 characters, no control or direction characters. A name a stranger sends
/// is untrusted, so it is cut and cleaned before it reaches the warning.
pub fn sanitize_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_control() || is_direction_character(ch) {
            continue;
        }
        out.push(ch);
        if out.chars().count() >= 40 {
            break;
        }
    }
    out.trim().to_string()
}

/// Whether `ch` is a Unicode bidirectional control or override character that
/// can hide text on screen: the embedding, override, isolate and mark
/// characters of the BiDi algorithm (U+202A..U+202E, U+2066..U+2069, U+200E,
/// U+200F).
fn is_direction_character(ch: char) -> bool {
    matches!(ch,
        '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}'
        | '\u{200E}'
        | '\u{200F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn attempt(peer: &str, reason: AttemptReason) -> Attempt {
        Attempt {
            time: 1_000,
            peer: peer.to_string(),
            device: None,
            name: None,
            claimed: None,
            reason,
            probe: false,
        }
    }

    /// The real system calls on every platform: an offset is whole quarter
    /// hours and within the range the world uses (-12 to +14 hours).
    #[test]
    fn the_machines_offset_is_a_real_one() {
        let offset = local_offset_secs(0);
        assert_eq!(offset % 900, 0, "{offset}");
        assert!((-12 * 3_600..=14 * 3_600).contains(&offset), "{offset}");
    }

    /// Issue #40 step 2: the list is bounded to [`ATTEMPTS_MAX`] and keeps
    /// seven days; an older entry is pruned and the tail is cut.
    #[test]
    fn the_list_is_bounded_and_kept_seven_days() {
        let dir = testutil::temp_dir("attempts-bound");
        let log = AttemptLog::open(&dir);
        for index in 0..(ATTEMPTS_MAX + 50) {
            log.record(
                &attempt(&format!("203.0.113.{index}:4000"), AttemptReason::Busy),
                1_000,
            );
        }
        let entries = log.entries();
        assert_eq!(entries.len(), ATTEMPTS_MAX, "the list is bounded");
        // An entry older than seven days is pruned.
        log.record(
            &attempt("198.51.100.7:4000", AttemptReason::Busy),
            1_000 + ATTEMPT_KEEP_SECS + 1,
        );
        let entries = log.entries();
        assert!(
            entries.iter().all(|entry| entry.time >= 1_001),
            "entries older than seven days are pruned"
        );
        testutil::cleanup(&dir);
    }

    /// qr4b step 4: the warning gate's map is bounded to [`WARNED_MAX`]
    /// entries, and entries whose window has passed are dropped, so a scan from
    /// thousands of addresses cannot grow it without bound.
    #[test]
    fn the_warned_map_is_bounded_and_drops_stale_entries() {
        let dir = testutil::temp_dir("attempts-warned-bound");
        let log = AttemptLog::open(&dir);
        // Five thousand distinct addresses warn in the same second: the map
        // stays capped at 1000.
        for index in 0..5000 {
            log.record(
                &attempt(&format!("203.0.113.{index}:4000"), AttemptReason::Busy),
                1_000,
            );
        }
        log.flush();
        let file: LogFile =
            serde_json::from_slice(&std::fs::read(dir.join("attempts.json")).unwrap()).unwrap();
        assert_eq!(
            file.warned.len(),
            WARNED_MAX,
            "the warned map is capped at 1000 entries"
        );
        // Past the window, the stale entries drop: only the newest address
        // remains.
        log.record(
            &attempt("198.51.100.9:4000", AttemptReason::Busy),
            1_000 + WARN_WINDOW_SECS + 1,
        );
        log.flush();
        let file: LogFile =
            serde_json::from_slice(&std::fs::read(dir.join("attempts.json")).unwrap()).unwrap();
        assert_eq!(
            file.warned.len(),
            1,
            "warned entries past their window are dropped"
        );
        testutil::cleanup(&dir);
    }

    /// qr4b step 4: attempts.json is written at most once per five seconds and
    /// on shutdown, so a scan does not turn every attempt into a file write.
    #[test]
    fn attempts_json_is_written_at_most_once_per_five_secs_and_on_shutdown() {
        let dir = testutil::temp_dir("attempts-throttle");
        let log = AttemptLog::open(&dir);
        let read = |_: &AttemptLog| -> LogFile {
            serde_json::from_slice(&std::fs::read(dir.join("attempts.json")).unwrap()).unwrap()
        };
        log.record(&attempt("203.0.113.9:4000", AttemptReason::Busy), 1_000);
        for host in 10..14 {
            log.record(
                &attempt(&format!("203.0.113.{host}:4001"), AttemptReason::Busy),
                1_001,
            );
        }
        assert_eq!(
            read(&log).entries.len(),
            1,
            "within five seconds the file is written once"
        );
        log.record(&attempt("203.0.113.14:4002", AttemptReason::Busy), 1_005);
        assert_eq!(
            read(&log).entries.len(),
            6,
            "five seconds later the file catches up"
        );
        // Shutdown: the flush writes what the throttle held back.
        log.record(&attempt("198.51.100.4:4000", AttemptReason::Busy), 1_006);
        log.flush();
        assert_eq!(
            read(&log).entries.len(),
            7,
            "the shutdown flush writes the held-back attempt"
        );
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 2: at most one warning per address in sixty seconds; the
    /// attempts inside the window are folded and counted ("and N more").
    #[test]
    fn one_warning_per_address_in_sixty_seconds_folds_the_rest() {
        let dir = testutil::temp_dir("attempts-gate");
        let log = AttemptLog::open(&dir);
        let first = log.record(&attempt("203.0.113.9:4000", AttemptReason::Busy), 1_000);
        assert!(first.warn, "the first attempt warns");
        assert_eq!(first.more, 0);
        for _ in 0..14 {
            let gate = log.record(&attempt("203.0.113.9:4001", AttemptReason::Busy), 1_030);
            assert!(!gate.warn, "an attempt inside the window is folded");
        }
        // After the window, the next attempt warns and carries the folded count.
        let after = log.record(&attempt("203.0.113.9:4002", AttemptReason::Busy), 1_061);
        assert!(after.warn, "after the window the next attempt warns");
        assert_eq!(after.more, 14, "the folded attempts are counted");
        // A different address warns on its own.
        let other = log.record(&attempt("198.51.100.4:4000", AttemptReason::Busy), 1_000);
        assert!(other.warn && other.more == 0);
        testutil::cleanup(&dir);
    }

    /// Task rz2b step 2: a stranger - one that proved no paired key - is logged
    /// at most one line per address and day, so a scanner knocking all day does
    /// not fill the record. A proven key is always kept.
    #[test]
    fn a_stranger_is_logged_one_line_per_address_per_day() {
        let dir = testutil::temp_dir("attempts-stranger-day");
        let log = AttemptLog::open(&dir);
        // Five knocks from one stranger address on one day: one line.
        for port in 4000..4005 {
            log.record(
                &attempt(&format!("203.0.113.9:{port}"), AttemptReason::Busy),
                1_000,
            );
        }
        assert_eq!(log.entries().len(), 1, "one line per stranger per day");
        // A proven key from the same address on the same day is kept in full.
        let mut known = attempt("203.0.113.9:4009", AttemptReason::Revoked);
        known.device = Some(DeviceId::from_public_key(&[7u8; 32]));
        log.record(&known, 1_000);
        assert_eq!(log.entries().len(), 2, "a proven key is always kept");
        testutil::cleanup(&dir);
    }

    /// Task qr4c step 4: "and N more" never counts attempts from this computer
    /// or probes. They stay in the list, but they neither fold into the next
    /// warning nor open a window of their own.
    #[test]
    fn and_n_more_never_counts_this_computer_or_probes() {
        let dir = testutil::temp_dir("attempts-count-exclude");
        let log = AttemptLog::open(&dir);
        // A real remote attempt warns and opens the window.
        let first = log.record(&attempt("203.0.113.9:4000", AttemptReason::Busy), 1_000);
        assert!(first.warn && first.more == 0);
        // A probe from the same address is not counted.
        let mut probe = attempt("203.0.113.9:4001", AttemptReason::Busy);
        probe.probe = true;
        let gate = log.record(&probe, 1_010);
        assert!(!gate.warn && gate.more == 0, "a probe is not counted");
        // A this-computer attempt is not counted either.
        let local = log.record(&attempt("127.0.0.1:5000", AttemptReason::Busy), 1_020);
        assert_eq!(local.more, 0, "this computer is not counted");
        // After the window, the next real attempt warns and carries only the
        // real folds: the probe and the local attempt added nothing.
        let after = log.record(&attempt("203.0.113.9:4002", AttemptReason::Busy), 1_061);
        assert!(after.warn);
        assert_eq!(
            after.more, 0,
            "the probe and the local attempt were not counted"
        );
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: a stranger's claimed name is cut to 40 characters and
    /// loses control and direction characters; it is shown as "says it is ... (not
    /// verified)" (qr4b step 2).
    #[test]
    fn a_strangers_name_is_cut_cleaned_and_shown_as_an_unverified_claim() {
        let raw = format!("{}\u{202E}{}", "A".repeat(60), "B".repeat(60));
        let cleaned = sanitize_name(&raw);
        assert_eq!(cleaned.chars().count(), 40, "cut to 40 characters");
        assert!(
            !cleaned.contains('\u{202E}'),
            "direction characters are dropped"
        );
        assert!(
            cleaned.chars().all(|ch| !ch.is_control()),
            "control characters are dropped"
        );

        let mut claimer = attempt("203.0.113.9:4000", AttemptReason::Busy);
        claimer.claimed = Some(raw);
        assert_eq!(
            who_text(&claimer),
            format!("says it is {cleaned} (not verified)")
        );

        let mut known = attempt("203.0.113.9:4000", AttemptReason::Busy);
        known.name = Some("Road laptop".to_string());
        assert_eq!(who_text(&known), "Road laptop");

        let stranger = attempt("203.0.113.9:4000", AttemptReason::Busy);
        assert_eq!(who_text(&stranger), "Unknown device");
    }

    /// Issue #40 step 2: a known device offers "Revoke this device" (known),
    /// an unknown one "Block this address" (unknown); the device ID rides the
    /// warning for the revoke action.
    #[test]
    fn the_warning_marks_known_devices_and_carries_their_id() {
        let dir = testutil::temp_dir("attempts-warning");
        let log = AttemptLog::open(&dir);
        let mut known = attempt("203.0.113.9:4000", AttemptReason::Revoked);
        known.name = Some("Road laptop".to_string());
        known.device = Some(DeviceId::from_public_key(&[7u8; 32]));
        let gate = log.record(&known, 1_000);
        assert!(gate.warn && gate.more == 0);
        let warning = warning_for(&known, gate.more, "approximately Dublin, Ireland");
        assert!(warning.known, "a known device offers revoke");
        assert_eq!(warning.who, "Road laptop");
        assert_eq!(warning.place, "approximately Dublin, Ireland");
        assert_eq!(warning.reason, "access revoked");
        assert!(warning.device.is_some(), "the device ID rides the warning");

        let mut stranger = attempt("198.51.100.4:4000", AttemptReason::WrongCredentials);
        stranger.claimed = Some("mystery".to_string());
        let warning = warning_for(&stranger, 3, "");
        assert!(!warning.known, "an unknown device offers block");
        assert_eq!(warning.who, "says it is mystery (not verified)");
        assert_eq!(warning.more, 3);
        testutil::cleanup(&dir);
    }
}
