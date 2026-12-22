//! The owner process: the pinned Headscale plus a policy that follows the
//! rhYdesk directory (issue #29).
//!
//! The owner used to become `headscale serve`, which left nobody to notice a
//! new grant, a revocation or an expired pairing window. It now stays beside
//! the server, works the policy out again every [`POLL`], and tells Headscale
//! to reload when it changed. Whatever ended is gone from the policy within
//! that time, also when the process that opened it crashed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rhydesk_directory::Clock;

use crate::policy::{policy_for_directory_with_clock, render_policy};
use crate::MeshError;

/// How often the owner looks at the directory again.
pub const POLL: Duration = Duration::from_secs(1);

/// Keeps one policy file equal to what the directory allows now.
pub struct PolicyFollower {
    directory: PathBuf,
    policy_path: PathBuf,
    clock: Arc<dyn Clock>,
    written: Option<String>,
}

impl PolicyFollower {
    pub fn new(directory: &Path, policy_path: &Path, clock: Arc<dyn Clock>) -> PolicyFollower {
        PolicyFollower {
            directory: directory.to_path_buf(),
            policy_path: policy_path.to_path_buf(),
            clock,
            written: None,
        }
    }

    /// Bring the policy file up to date. `true` when it changed and Headscale
    /// has to reload it. A directory that cannot be read allows nothing.
    pub fn refresh(&mut self) -> Result<bool, MeshError> {
        let policy = policy_for_directory_with_clock(&self.directory, self.clock.clone())
            .unwrap_or_else(|_| render_policy(&[]));
        if self.written.as_ref() == Some(&policy) {
            return Ok(false);
        }
        let temp = self.policy_path.with_extension("tmp");
        std::fs::write(&temp, &policy)?;
        std::fs::rename(&temp, &self.policy_path)?;
        self.written = Some(policy);
        Ok(true)
    }
}

/// Run Headscale until it exits or this process is told to stop, keeping its
/// policy current. SIGTERM, SIGINT and SIGHUP reach the server too, and the
/// server never outlives this process.
#[cfg(unix)]
pub fn run(
    binary: &Path,
    config: &Path,
    expected_sha256: &str,
    follower: &mut PolicyFollower,
) -> Result<std::process::ExitStatus, MeshError> {
    use std::sync::atomic::{AtomicI32, Ordering};
    static RECEIVED: AtomicI32 = AtomicI32::new(0);
    extern "C" fn note(signal: libc::c_int) {
        RECEIVED.store(signal, Ordering::Relaxed);
    }

    follower.refresh()?;
    let mut server = spawn_tied(binary, config, expected_sha256)?;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is
        // async-signal-safe, and it lives for the whole program.
        unsafe { libc::signal(signal, note as *const () as libc::sighandler_t) };
    }
    let send = |server: &std::process::Child, signal| {
        // SAFETY: the pid is our own child, not yet waited for, so it cannot
        // have been reused.
        unsafe { libc::kill(server.id() as libc::pid_t, signal) };
    };
    let mut reload = false;
    loop {
        if let Some(status) = server.try_wait()? {
            return Ok(status);
        }
        match RECEIVED.swap(0, Ordering::Relaxed) {
            0 => {}
            libc::SIGHUP => reload = true,
            signal => send(&server, signal),
        }
        match follower.refresh() {
            Ok(changed) => reload |= changed,
            // A policy that cannot be written could keep an ended window open.
            Err(error) => {
                send(&server, libc::SIGTERM);
                server.wait()?;
                return Err(error);
            }
        }
        // Before Headscale handles SIGHUP the signal would end it.
        if reload && handles_hangup(server.id()) {
            send(&server, libc::SIGHUP);
            reload = false;
        }
        std::thread::sleep(POLL);
    }
}

/// Start the verified server so that it stops when this process dies, however
/// it dies: a server nobody watches would keep ended windows open.
#[cfg(unix)]
fn spawn_tied(
    binary: &Path,
    config: &Path,
    expected_sha256: &str,
) -> Result<std::process::Child, MeshError> {
    #[cfg(target_os = "linux")]
    use std::os::unix::process::CommandExt;
    crate::pin::verify_binary(binary, expected_sha256)?;
    let mut command = std::process::Command::new(binary);
    command.arg("serve").arg("-c").arg(config);
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is a plain system call, allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    Ok(command.spawn()?)
}

/// Whether process `pid` has installed a SIGHUP handler.
#[cfg(target_os = "linux")]
fn handles_hangup(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|status| {
            let mask = status
                .lines()
                .find_map(|line| line.strip_prefix("SigCgt:"))?;
            u64::from_str_radix(mask.trim(), 16).ok()
        })
        .is_some_and(|mask| mask & (1 << (libc::SIGHUP - 1)) != 0)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn handles_hangup(_pid: u32) -> bool {
    true
}
