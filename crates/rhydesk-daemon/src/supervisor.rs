//! `rhydeskd --supervise` (task rd37, issue #14): keep the host daemon alive.
//!
//! The interim supervisor (`~/.local/bin/rhydeskd-supervise`) ran the daemon
//! in a restart loop behind a flock, because an xrandr change once ended the
//! daemon (X BadMatch on ShmGetImage) and nothing brought it back until the
//! next login, locking out unattended hosts. The flag moves that behaviour
//! into the daemon itself: the supervisor takes the single-instance lock
//! (the flock file `$XDG_RUNTIME_DIR/rhydeskd-supervise.lock` on desktop Unix,
//! a named mutex in the logon session's namespace on Windows - task rd46), a
//! second instance exits 0, runs the daemon as a child with the same arguments
//! minus `--supervise`, logs every exit and restarts it after 3 s. More than
//! 10 exits within 60 s trip a 60 s back-off before the next start. SIGTERM is
//! forwarded to the child and ends the loop; Windows has no SIGTERM, so there
//! the supervisor simply stops when the process is killed (docs/WINDOWS.md).
//!
//! The restart loop itself ([`supervise_loop`]) is the same on both platforms:
//! the child spawner, the clock, the pause and the log are injected, and the
//! Windows Run entry starts the supervised daemon from logon exactly as the
//! XDG autostart entry does on desktop Unix.

use std::collections::VecDeque;
#[cfg(unix)]
use std::ffi::OsString;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::Duration;

use rhydesk_directory::{Clock, SystemClock};

use crate::{DaemonError, NO_IDENTITY_EXIT_CODE};

/// The pause between restarts, in seconds (the interim script's `sleep 3`).
pub const RESTART_DELAY_SECS: u64 = 3;
/// The back-off cap: more than this many exits inside the window trip it.
pub const BACKOFF_LIMIT: usize = 10;
/// The back-off window, in seconds.
pub const BACKOFF_WINDOW_SECS: u64 = 60;
/// The wait the back-off cap imposes before the next start, in seconds.
pub const BACKOFF_WAIT_SECS: u64 = 60;
/// The lock file's name in `$XDG_RUNTIME_DIR` (the interim script's).
pub const LOCK_FILE_NAME: &str = "rhydeskd-supervise.lock";
/// The plain daemon's lock file (task rk9 step 4): one `rhydeskd` per user,
/// the same flock shape as the supervisor's, on a file of its own so the
/// supervisor's child and a manual start contend exactly once.
pub const PLAIN_LOCK_FILE_NAME: &str = "rhydeskd.lock";

/// Set by the SIGTERM handler; the loop checks it before every start and the
/// pause ends early when it is set, so the signal is answered at once.
static STOP: AtomicBool = AtomicBool::new(false);
/// The child's pid while it runs, for the handler to forward SIGTERM to.
static CHILD_PID: AtomicU32 = AtomicU32::new(0);
/// The code the supervisor ends with: 0 for a normal stop, or
/// [`NO_IDENTITY_EXIT_CODE`] when the child ended because no identity exists
/// (task rq1 step 6). [`last_exit_code`] reads it after the loop.
static SUPERVISOR_EXIT_CODE: AtomicI32 = AtomicI32::new(0);

/// The code the supervised run ended with, for the binary's exit: 0 unless the
/// child ended with [`NO_IDENTITY_EXIT_CODE`], which stops the restart loop so
/// a host with no identity ends with its error instead of waiting quietly.
pub fn last_exit_code() -> i32 {
    SUPERVISOR_EXIT_CODE.load(Ordering::SeqCst)
}

/// `rhydeskd --supervise`: hold the single-instance lock and restart the
/// daemon after every exit. The exit code is 0 in every case the supervisor
/// handled itself: another supervisor holds the lock, or SIGTERM ended the
/// loop. The daemon's own output is never captured; it flows to the
/// supervisor's stdio, as the interim script's log redirection did.
pub fn supervise(args: &[String]) -> Result<(), DaemonError> {
    // The lock is held by this function's frame for the whole loop; the child
    // never inherits it (O_CLOEXEC on Unix; on Windows the mutex handle is not
    // inherited by a spawned child at all), exactly as the interim script
    // closed its lock descriptor in the daemon.
    let Some(_lock) = try_lock()? else {
        // A second login or a manual start: one daemon per session.
        return Ok(());
    };
    install_sigterm_handler()?;
    STOP.store(false, Ordering::SeqCst);
    CHILD_PID.store(0, Ordering::SeqCst);
    SUPERVISOR_EXIT_CODE.store(0, Ordering::SeqCst);
    let program = std::env::current_exe()?;
    let child_args: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--supervise")
        .cloned()
        .collect();
    supervise_loop(
        &mut || {
            let mut command = Command::new(&program);
            command.args(&child_args);
            // Windows: the supervised daemon runs without a console window
            // (issue #18), the same way the supervisor itself does.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            command.spawn()
        },
        &SystemClock,
        &|delay| sleep_or_stop(delay, &STOP),
        &mut |line| eprintln!("{line}"),
        &STOP,
    )
}

/// The supervision loop, with the child spawner, the clock, the pause and the
/// log injected so the tests drive restarts and the back-off without real
/// time (AGENTS.md: never sleep in tests). Returns when `stop` is set; the
/// child's exit is logged and the loop pauses before every next start.
pub fn supervise_loop(
    spawn_child: &mut dyn FnMut() -> io::Result<Child>,
    clock: &dyn Clock,
    pause: &dyn Fn(Duration),
    log: &mut dyn FnMut(&str),
    stop: &AtomicBool,
) -> Result<(), DaemonError> {
    // The exits inside the back-off window, oldest first.
    let mut exits: VecDeque<u64> = VecDeque::new();
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut child = match spawn_child() {
            Ok(child) => child,
            Err(error) => {
                // The daemon could not be started at all; the interim script
                // kept retrying too, so retry behind the same pause.
                log(&format!(
                    "cannot start rhydeskd ({error}); restarting in {RESTART_DELAY_SECS} s"
                ));
                pause(Duration::from_secs(RESTART_DELAY_SECS));
                continue;
            }
        };
        CHILD_PID.store(child.id(), Ordering::SeqCst);
        if stop.load(Ordering::SeqCst) {
            // SIGTERM landed between the spawn and the wait: the handler may
            // have run before the pid was recorded, so forward it here.
            finish_child(&mut child);
            return Ok(());
        }
        let status = wait_child(&mut child)?;
        CHILD_PID.store(0, Ordering::SeqCst);
        if stop.load(Ordering::SeqCst) {
            // SIGTERM ended the child; the loop ends with it, silently.
            return Ok(());
        }
        // Task rq1 step 6: the child ended because no identity exists. That is
        // a plain error, not a state to wait in: stop the restart loop and end
        // with the child's code so the "run `rhydesk init` first" error reaches
        // whoever started the host, instead of restarting a host with nothing
        // to serve every three seconds.
        if status.code() == Some(NO_IDENTITY_EXIT_CODE) {
            log(&format!(
                "rhydeskd ended with status {NO_IDENTITY_EXIT_CODE} (no identity yet); \
                 not restarting"
            ));
            SUPERVISOR_EXIT_CODE.store(NO_IDENTITY_EXIT_CODE, Ordering::SeqCst);
            return Ok(());
        }
        let now = clock.now_unix_secs();
        log(&format!(
            "rhydeskd exited with status {} at {}; restarting in {RESTART_DELAY_SECS} s",
            exit_text(&status),
            iso_timestamp(now),
        ));
        exits.push_back(now);
        while exits
            .front()
            .is_some_and(|&front| now.saturating_sub(front) >= BACKOFF_WINDOW_SECS)
        {
            exits.pop_front();
        }
        if exits.len() > BACKOFF_LIMIT {
            log(&format!(
                "rhydeskd exited more than {BACKOFF_LIMIT} times within {BACKOFF_WINDOW_SECS} s; \
                 waiting {BACKOFF_WAIT_SECS} s before restarting"
            ));
            pause(Duration::from_secs(BACKOFF_WAIT_SECS));
        } else {
            pause(Duration::from_secs(RESTART_DELAY_SECS));
        }
    }
}

/// Wait for the child, re-waiting if a caught signal interrupts the blocking
/// wait. SIGTERM needs no special handling here: the handler already
/// forwarded it to the child, so the wait ends with the child's status.
fn wait_child(child: &mut Child) -> Result<ExitStatus, DaemonError> {
    loop {
        match child.wait() {
            Ok(status) => return Ok(status),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(DaemonError::Io(error)),
        }
    }
}

/// Send the child SIGTERM and reap it, so a stop never leaves it running.
#[cfg(unix)]
fn finish_child(child: &mut Child) {
    let _ = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let _ = child.wait();
    CHILD_PID.store(0, Ordering::SeqCst);
}

/// End the child on Windows: there is no SIGTERM to forward, so the child is
/// terminated and reaped. The stop flag nothing sets yet (see
/// [`install_sigterm_handler`]) ends the loop with it either way.
#[cfg(windows)]
fn finish_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    CHILD_PID.store(0, Ordering::SeqCst);
}

/// The shell's `$?` for the child: its exit code, or 128 + the signal number
/// when a signal ended it (the form the interim script's `echo $?` printed).
#[cfg(unix)]
fn exit_text(status: &ExitStatus) -> String {
    match status.code() {
        Some(code) => code.to_string(),
        None => (128 + status.signal().unwrap_or(0)).to_string(),
    }
}

/// The child's exit code on Windows: processes there end with a code rather
/// than a signal, so the 128 + signal form of the interim script does not
/// exist there.
#[cfg(windows)]
fn exit_text(status: &ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "unknown".to_string(), |code| code.to_string())
}

/// Catch SIGTERM once: the handler raises the stop flag and forwards the
/// signal to the running child (kill is async-signal-safe). The action is
/// installed without SA_RESTART; the pause checks the flag in chunks and the
/// child wait ends with the child's status either way.
#[cfg(unix)]
fn install_sigterm_handler() -> Result<(), DaemonError> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigterm as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            return Err(DaemonError::Io(io::Error::last_os_error()));
        }
    }
    Ok(())
}

#[cfg(unix)]
extern "C" fn on_sigterm(_signal: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid != 0 {
        // SAFETY: kill is async-signal-safe; the pid is the live child's.
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

/// The stop signal on Windows: there is no SIGTERM, and the daemon started at
/// logon from the Run entry has no console to catch Ctrl-C on, so the
/// supervisor stops when the process is killed - the uninstall's `taskkill`
/// (which ends supervisor and child together, both being `rhydeskd.exe`) or a
/// logoff. The pause still checks the stop flag in chunks, so a future stop
/// path lands in the loop without touching it.
#[cfg(windows)]
fn install_sigterm_handler() -> Result<(), DaemonError> {
    Ok(())
}

/// Take the supervisor lock: flock(2) LOCK_EX | LOCK_NB on
/// `$XDG_RUNTIME_DIR/rhydeskd-supervise.lock` (/tmp as the fallback, the
/// interim script's path). The returned file holds the lock for as long as it
/// lives; `None` means another supervisor holds it and this one exits 0.
#[cfg(unix)]
pub fn try_lock() -> io::Result<Option<std::fs::File>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("/tmp"));
    lock_in(&PathBuf::from(dir), LOCK_FILE_NAME)
}

/// The plain daemon's lock (task rk9 step 4): the same flock on
/// `$XDG_RUNTIME_DIR/rhydeskd.lock`, so one `rhydeskd` runs per user. A
/// second one finds it held and exits with a clear line; `None` means it is
/// held. The supervisor's child takes this lock too, so a manual start
/// contends with the supervised daemon exactly once.
#[cfg(unix)]
pub fn try_plain_lock() -> io::Result<Option<std::fs::File>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("/tmp"));
    lock_in(&PathBuf::from(dir), PLAIN_LOCK_FILE_NAME)
}

/// The lock on `dir/<name>`, split out so the tests hold it in a throwaway
/// directory.
#[cfg(unix)]
fn lock_in(dir: &Path, name: &str) -> io::Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        // The child must not inherit the lock: the interim script closed its
        // lock descriptor in the daemon for the same reason.
        .custom_flags(libc::O_CLOEXEC)
        .open(dir.join(name))?;
    // SAFETY: the fd belongs to this File for as long as it lives.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(file));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        return Ok(None);
    }
    Err(error)
}

/// The supervisor lock on Windows (task rd46): a named mutex in the logon
/// session's namespace - the flock file's counterpart, with the same meaning:
/// `None` means another supervisor holds it and this one exits 0.
#[cfg(windows)]
pub fn try_lock() -> io::Result<Option<MutexLock>> {
    MutexLock::acquire(SUPERVISE_MUTEX_NAME)
}

/// The mutex the Windows supervisor holds while it runs (task rd46): the
/// flock file's counterpart, in the session namespace, so the Run entry's
/// supervisor and a manually started one contend exactly as the flock file
/// does on desktop Unix.
#[cfg(windows)]
const SUPERVISE_MUTEX_NAME: &str = "Local\\rhydeskd-supervise";

/// Holds the supervisor mutex for as long as it lives; dropping it - or the
/// process ending - frees the mutex for the next supervisor, exactly as the
/// flock file's lifetime ends the Unix lock.
#[cfg(windows)]
pub struct MutexLock {
    handle: *mut std::os::raw::c_void,
}

#[cfg(windows)]
impl MutexLock {
    /// Take the named mutex; `None` when it already exists (another
    /// supervisor holds it), an error when it could not be created at all.
    fn acquire(name: &str) -> io::Result<Option<MutexLock>> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: kernel32 is linked for the Windows target, the name is
        // NUL-terminated and stays alive across the call, and the null
        // attributes give the mutex the default (non-inherited) security.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetLastError is read before any other win32 call, so it
        // describes the CreateMutexW above.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle belongs to this failed acquire and is closed
            // exactly once, here.
            let _ = unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(MutexLock { handle }))
    }
}

#[cfg(windows)]
impl Drop for MutexLock {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW and is closed once, here.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// ERROR_ALREADY_EXISTS (winerror.h): the mutex already existed, so another
/// supervisor holds it.
#[cfg(windows)]
const ERROR_ALREADY_EXISTS: u32 = 183;

/// Wait `delay`, but end early when SIGTERM sets the stop flag, so the
/// supervisor answers the signal during the restart pause too. The chunks are
/// the price of an interruptible pause without a self-pipe.
fn sleep_or_stop(delay: Duration, stop: &AtomicBool) {
    let mut remaining = delay;
    while remaining > Duration::ZERO && !stop.load(Ordering::SeqCst) {
        let chunk = remaining.min(Duration::from_millis(100));
        std::thread::sleep(chunk);
        remaining -= chunk;
    }
}

/// Render a unix timestamp as an ISO-8601 local timestamp with its UTC
/// offset, the form the interim supervisor's `date -Is` printed.
#[cfg(unix)]
fn iso_timestamp(secs: u64) -> String {
    let secs = secs as libc::time_t;
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&secs, &mut tm).is_null() {
            return secs.to_string();
        }
        let offset = tm.tm_gmtoff.unsigned_abs();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            if tm.tm_gmtoff < 0 { '-' } else { '+' },
            offset / 3600,
            (offset % 3600) / 60,
        )
    }
}

/// The same timestamp on Windows, rendered from the local clock: there is no
/// libc `localtime_r` there, and `GetLocalTime` carries no UTC offset, so the
/// Windows form drops the offset the interim script's `date -Is` printed. The
/// production clock is the current time, so the rendered instant is the one
/// the log line describes; the tests never assert on it.
#[cfg(windows)]
fn iso_timestamp(_secs: u64) -> String {
    // SAFETY: every field is an integer, so the zeroed value is valid for
    // SystemTimeWin.
    let mut st: SystemTimeWin = unsafe { std::mem::zeroed() };
    // SAFETY: kernel32 is linked for the Windows target; the struct is
    // initialized and lives across the call.
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        st.w_year, st.w_month, st.w_day, st.w_hour, st.w_minute, st.w_second
    )
}

/// The SYSTEMTIME layout (SystemTimeToDateTime in minwindef.h): the local
/// date and time `GetLocalTime` fills.
#[cfg(windows)]
#[repr(C)]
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
    fn CreateMutexW(
        lpMutexAttributes: *const std::os::raw::c_void,
        bInitialOwner: i32,
        lpName: *const u16,
    ) -> *mut std::os::raw::c_void;
    fn GetLastError() -> u32;
    fn CloseHandle(hObject: *mut std::os::raw::c_void) -> i32;
    fn GetLocalTime(lpSystemTime: *mut SystemTimeWin);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::testutil;
    use rhydesk_directory::FixedClock;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    /// The fake child the restart tests spawn: this test binary run with
    /// `--exact` and the env var, exiting at once with the code in
    /// `RHYDESKD_FAKE_CHILD_EXIT` (0 by default). In the ordinary suite run
    /// it does nothing.
    #[test]
    fn fake_child_exits_at_once() {
        if std::env::var_os("RHYDESKD_FAKE_CHILD").is_some() {
            let code = std::env::var("RHYDESKD_FAKE_CHILD_EXIT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            std::process::exit(code);
        }
    }

    fn spawn_fake_child() -> io::Result<Child> {
        Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("supervisor::tests::fake_child_exits_at_once")
            .env("RHYDESKD_FAKE_CHILD", "1")
            .spawn()
    }

    /// A fake child that ends with the no-identity code (task rq1 step 6).
    fn spawn_no_identity_child() -> io::Result<Child> {
        Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("supervisor::tests::fake_child_exits_at_once")
            .env("RHYDESKD_FAKE_CHILD", "1")
            .env(
                "RHYDESKD_FAKE_CHILD_EXIT",
                NO_IDENTITY_EXIT_CODE.to_string(),
            )
            .spawn()
    }

    /// Task rq1 step 6: a child that ends with the no-identity code stops the
    /// supervisor instead of restarting; the loop ends at once and the code
    /// the binary reads back is the no-identity code.
    #[test]
    fn a_child_that_ends_with_the_no_identity_code_stops_the_supervisor() {
        let clock = FixedClock::new(1_000_000);
        let stop = AtomicBool::new(false);
        let pauses = AtomicUsize::new(0);
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());

        let result = supervise_loop(
            &mut spawn_no_identity_child,
            &clock,
            &|_delay| {
                pauses.fetch_add(1, Ordering::SeqCst);
            },
            &mut |line| logs.lock().unwrap().push(line.to_string()),
            &stop,
        );

        assert!(
            result.is_ok(),
            "the loop ends when the child has no identity"
        );
        assert_eq!(
            pauses.load(Ordering::SeqCst),
            0,
            "no restart pause for a missing identity"
        );
        assert_eq!(
            last_exit_code(),
            NO_IDENTITY_EXIT_CODE,
            "the binary ends with the no-identity code"
        );
        let logs = logs.lock().unwrap();
        assert!(
            logs.iter()
                .any(|line| line.contains("no identity yet") && line.contains("not restarting")),
            "the stop is logged in the interim script's form: {logs:?}"
        );
    }

    /// Issue #14: a child that exits at once is restarted, and every exit is
    /// logged in the interim script's form.
    #[test]
    fn a_child_that_exits_is_restarted_and_every_exit_is_logged() {
        const RESTARTS: usize = 3;
        let clock = FixedClock::new(1_000_000);
        let stop = AtomicBool::new(false);
        let pauses = AtomicUsize::new(0);
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());

        let result = supervise_loop(
            &mut spawn_fake_child,
            &clock,
            &|_delay| {
                if pauses.fetch_add(1, Ordering::SeqCst) + 1 >= RESTARTS {
                    stop.store(true, Ordering::SeqCst);
                }
            },
            &mut |line| logs.lock().unwrap().push(line.to_string()),
            &stop,
        );

        assert!(result.is_ok(), "the loop must end when stop is set");
        assert_eq!(pauses.load(Ordering::SeqCst), RESTARTS);
        let logs = logs.lock().unwrap();
        assert_eq!(logs.len(), RESTARTS, "every exit is logged: {logs:?}");
        for line in logs.iter() {
            assert!(
                line.starts_with("rhydeskd exited with status 0 at ")
                    && line.ends_with("; restarting in 3 s"),
                "the exit line must keep the interim script's form: {line}"
            );
        }
    }

    /// The back-off cap: more than 10 exits within 60 s wait 60 s before the
    /// next start; once the exits fall out of the window the short pause
    /// returns. The pause is the only thing that moves time, so it advances
    /// the injected clock with the delay it was given (never sleeps).
    #[test]
    fn more_than_ten_exits_within_sixty_seconds_wait_sixty_before_restarting() {
        const PAUSES: usize = 12;
        let clock = FixedClock::new(1_000_000);
        let stop = AtomicBool::new(false);
        let pauses: Mutex<Vec<Duration>> = Mutex::new(Vec::new());
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());

        let result = supervise_loop(
            &mut spawn_fake_child,
            &clock,
            &|delay| {
                pauses.lock().unwrap().push(delay);
                clock.advance(delay.as_secs());
                if pauses.lock().unwrap().len() >= PAUSES {
                    stop.store(true, Ordering::SeqCst);
                }
            },
            &mut |line| logs.lock().unwrap().push(line.to_string()),
            &stop,
        );

        assert!(result.is_ok());
        let delays = pauses.lock().unwrap().clone();
        let mut expected = vec![Duration::from_secs(RESTART_DELAY_SECS); BACKOFF_LIMIT];
        expected.push(Duration::from_secs(BACKOFF_WAIT_SECS));
        expected.push(Duration::from_secs(RESTART_DELAY_SECS));
        assert_eq!(
            delays, expected,
            "the 11th exit trips the cap; the window then expires"
        );
        let backoff = logs
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(&format!("waiting {BACKOFF_WAIT_SECS} s")))
            .count();
        assert_eq!(backoff, 1, "the back-off is logged once");
    }

    /// Upper bound on the probes that wait for the supervisor lock to free
    /// after its holder drops it. The only thing that can still hold the lock
    /// past `drop` is a parallel test's forked child: `fork` copies the whole
    /// fd table and the lock descriptor's `O_CLOEXEC` closes it only at
    /// `execve`, so that child keeps the open file description - and the flock
    /// with it - alive for the fork-to-execve window (about a millisecond, the
    /// test binary's exec). The bound is orders of magnitude past that window,
    /// so the probe returns the moment the lock is genuinely free and a lock
    /// that never frees still fails the test rather than spinning forever.
    #[cfg(unix)]
    const LOCK_RELEASE_PROBES: usize = 100_000;

    /// The single-instance rule: the lock admits one supervisor, and a second
    /// attempt finds it held (flock on two descriptors of the same file
    /// contends even within one process); it frees with the holder.
    #[cfg(unix)]
    #[test]
    fn the_supervisor_lock_admits_one_supervisor_and_refuses_a_second() {
        let dir = testutil::temp_dir("supervise-lock");
        let first = lock_in(&dir, LOCK_FILE_NAME).unwrap();
        assert!(first.is_some(), "the first supervisor takes the lock");
        let second = lock_in(&dir, LOCK_FILE_NAME).unwrap();
        assert!(second.is_none(), "a second supervisor finds it held");
        drop(first);
        // The release is not instantaneous while a parallel test's fork is in
        // its execve window holding the descriptor (see LOCK_RELEASE_PROBES):
        // wait on the real release event - the flock itself turning free -
        // probing it, never sleeping (AGENTS.md: never sleep in tests).
        let mut third = None;
        for _ in 0..LOCK_RELEASE_PROBES {
            third = lock_in(&dir, LOCK_FILE_NAME).unwrap();
            if third.is_some() {
                break;
            }
            std::hint::spin_loop();
        }
        assert!(third.is_some(), "the lock frees with the holder");
        testutil::cleanup(&dir);
    }

    /// Task rk9 step 4: the plain daemon's lock admits one rhydeskd per user,
    /// and a second finds it held - the shape rhY's laptop hit, two daemons
    /// running for one user. It frees with the holder, like the supervisor's.
    #[cfg(unix)]
    #[test]
    fn the_plain_lock_admits_one_daemon_and_refuses_a_second() {
        let dir = testutil::temp_dir("plain-lock");
        let first = lock_in(&dir, PLAIN_LOCK_FILE_NAME).unwrap();
        assert!(first.is_some(), "the first daemon takes the lock");
        let second = lock_in(&dir, PLAIN_LOCK_FILE_NAME).unwrap();
        assert!(second.is_none(), "a second daemon finds it held");
        drop(first);
        let mut third = None;
        for _ in 0..LOCK_RELEASE_PROBES {
            third = lock_in(&dir, PLAIN_LOCK_FILE_NAME).unwrap();
            if third.is_some() {
                break;
            }
            std::hint::spin_loop();
        }
        assert!(third.is_some(), "the lock frees with the holder");
        testutil::cleanup(&dir);
    }

    /// The single-instance rule on Windows: the named mutex admits one
    /// supervisor, and a second acquire within the same process finds it held
    /// (ERROR_ALREADY_EXISTS, exactly as the flock contends on two descriptors
    /// of one file); dropping the holder frees it for the next, with no fork
    /// window to probe around - CloseHandle ends the mutex at once.
    #[cfg(windows)]
    #[test]
    fn the_supervisor_lock_admits_one_supervisor_and_refuses_a_second() {
        let name = "Local\\rhydeskd-supervise-test";
        let first = MutexLock::acquire(name).unwrap();
        assert!(first.is_some(), "the first supervisor takes the lock");
        let second = MutexLock::acquire(name).unwrap();
        assert!(second.is_none(), "a second supervisor finds it held");
        drop(first);
        let third = MutexLock::acquire(name).unwrap();
        assert!(third.is_some(), "the lock frees with the holder");
    }
}
