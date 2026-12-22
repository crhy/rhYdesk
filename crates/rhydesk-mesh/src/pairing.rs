//! Time-limited transport for pairing over the mesh (issue #29).
//!
//! The policy admits live grants on the desk port only, but a first pairing
//! happens before any grant exists and on a temporary port. A
//! [`PairingWindow`] opens exactly that: named phones may reach this host on
//! one listener port until the window closes. Joining the mesh opens nothing,
//! and a window authorizes no control - the invitation, the verification
//! phrase and the local approval still decide that.
//!
//! Every window is its own file in the rhYdesk directory, so the late cleanup
//! of one invitation can never close another one. The owner process
//! ([`crate::owner`]) reads the files again every second and judges them
//! itself: a window counts only while its process runs and its expiry lies
//! ahead, so a crash, a kill or a forgotten file closes it without any help
//! from the process that opened it.
//!
//! A phone joins as `phone-<random>`, not under its device ID, so the grant a
//! pairing ends with names a mesh user that does not exist. A [`PhoneBinding`]
//! records which device a phone user turned out to be, and the policy then
//! gives that phone the rule its grant earns - and only while the grant lives.

use std::io::Write;
use std::path::{Path, PathBuf};

use rand_core::{OsRng, RngCore};
use rhydesk_directory::Clock;
use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};

use crate::invite::validate_member_name;
use crate::phone::PHONE_USER_PREFIX;
use crate::policy::{mesh_username, MeshRule};
use crate::MeshError;

/// The longest a window lasts without a renewal, in seconds: the life of a
/// phone's enrolment key and of an invitation.
pub const PAIRING_WINDOW_SECS: u64 = 15 * 60;

/// The directory of open windows inside the rhYdesk directory.
const WINDOWS_DIR: &str = "mesh-pairing";
/// The directory of phone bindings inside the rhYdesk directory.
const PHONES_DIR: &str = "mesh-phones";
/// The largest record read back: these files are a few hundred bytes.
const MAX_RECORD_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WindowRecord {
    phones: Vec<String>,
    host: String,
    port: u16,
    expires_at: u64,
    pid: u32,
    started: Option<u64>,
}

/// Which device a phone's mesh user belongs to.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhoneBinding {
    /// The phone's mesh user (`phone-<random>`).
    pub phone: String,
    /// The mesh user name its grants are written for ([`mesh_username`]).
    pub device: String,
}

/// An open pairing window. Closing or dropping it removes this window and no
/// other.
#[derive(Debug)]
pub struct PairingWindow {
    path: PathBuf,
    record: WindowRecord,
}

impl PairingWindow {
    /// Let `phones` reach `host` on `port` for [`PAIRING_WINDOW_SECS`].
    pub fn open(
        directory: &Path,
        clock: &dyn Clock,
        phones: &[String],
        host: &DeviceId,
        port: u16,
    ) -> Result<PairingWindow, MeshError> {
        if phones.is_empty() || port == 0 {
            return Err(MeshError::Argument(
                "a pairing window needs a phone and a listener port".to_string(),
            ));
        }
        phones.iter().try_for_each(|phone| check_phone(phone))?;
        let mut id = [0u8; 8];
        OsRng.fill_bytes(&mut id);
        let pid = std::process::id();
        let window = PairingWindow {
            path: directory
                .join(WINDOWS_DIR)
                .join(format!("{:016x}.json", u64::from_be_bytes(id))),
            record: WindowRecord {
                phones: phones.to_vec(),
                host: mesh_username(host),
                port,
                expires_at: clock.now_unix_secs() + PAIRING_WINDOW_SECS,
                pid,
                started: process_start(pid),
            },
        };
        write_record(&window.path, &window.record)?;
        Ok(window)
    }

    /// Start the window's time again, for a listener that stays open.
    pub fn renew(&mut self, clock: &dyn Clock) -> Result<(), MeshError> {
        self.record.expires_at = clock.now_unix_secs() + PAIRING_WINDOW_SECS;
        write_record(&self.path, &self.record)
    }

    /// Whether less than half of the window's time is left.
    pub fn needs_renewal(&self, clock: &dyn Clock) -> bool {
        self.record.expires_at < clock.now_unix_secs() + PAIRING_WINDOW_SECS / 2
    }

    /// Close the window now.
    pub fn close(self) {}
}

impl Drop for PairingWindow {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Record that the mesh user `phone` is the paired device `device`. The caller
/// has seen the approved claim arrive from that phone's own mesh address.
pub fn bind_phone(directory: &Path, phone: &str, device: &DeviceId) -> Result<(), MeshError> {
    check_phone(phone)?;
    let binding = PhoneBinding {
        phone: phone.to_string(),
        device: mesh_username(device),
    };
    write_record(
        &directory.join(PHONES_DIR).join(format!("{phone}.json")),
        &binding,
    )
}

/// The recorded phone bindings. A record that cannot be read binds nothing.
pub fn phone_bindings(directory: &Path) -> Result<Vec<PhoneBinding>, MeshError> {
    Ok(read_records::<PhoneBinding>(&directory.join(PHONES_DIR))?
        .into_iter()
        .map(|(_, binding)| binding)
        .filter(|binding| {
            check_phone(&binding.phone).is_ok() && validate_member_name(&binding.device).is_ok()
        })
        .collect())
}

/// The rules of every window that is open right now. Files of windows that
/// ended are removed.
pub(crate) fn window_rules(directory: &Path, now: u64) -> Result<Vec<MeshRule>, MeshError> {
    let mut rules = Vec::new();
    for (path, window) in read_records::<WindowRecord>(&directory.join(WINDOWS_DIR))? {
        if !is_open(&window, now) {
            let _ = std::fs::remove_file(path);
            continue;
        }
        rules.extend(window.phones.iter().map(|phone| MeshRule {
            src_user: phone.clone(),
            dst_user: window.host.clone(),
            port: window.port,
        }));
    }
    Ok(rules)
}

fn is_open(window: &WindowRecord, now: u64) -> bool {
    // An expiry further ahead than any window lasts was never written here.
    let in_time = window.expires_at > now && window.expires_at <= now + PAIRING_WINDOW_SECS;
    in_time
        && window.port != 0
        && validate_member_name(&window.host).is_ok()
        && window.phones.iter().all(|phone| check_phone(phone).is_ok())
        && process_start(window.pid) == window.started
}

/// Only a phone's own user may be named, never another member.
fn check_phone(name: &str) -> Result<(), MeshError> {
    validate_member_name(name)?;
    if name.starts_with(PHONE_USER_PREFIX) {
        Ok(())
    } else {
        Err(MeshError::Argument(format!(
            "{name:?} is not a phone's mesh name"
        )))
    }
}

/// When process `pid` started, so a reused pid is not mistaken for it. `None`
/// when there is no such process, and always outside Linux, where a window
/// ends by closing or expiring.
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22, counted after the command name, which may hold spaces.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start(_pid: u32) -> Option<u64> {
    None
}

fn write_record(path: &Path, record: &impl Serialize) -> Result<(), MeshError> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)?;
    // Written beside the target and renamed, so a reader never sees half.
    let temp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp)?;
    file.write_all(&serde_json::to_vec_pretty(record)?)?;
    file.sync_all()?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Every readable record in `directory`; unreadable ones are skipped, which
/// for a policy means they allow nothing.
fn read_records<T: serde::de::DeserializeOwned>(
    directory: &Path,
) -> Result<Vec<(PathBuf, T)>, MeshError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            let small = std::fs::metadata(&path).ok()?.len() <= MAX_RECORD_BYTES;
            let bytes = small.then(|| std::fs::read(&path).ok()).flatten()?;
            Some((path, serde_json::from_slice(&bytes).ok()?))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rhydesk_directory::{FixedClock, GrantStore, ScopeFlag, ScopeFlags};

    use super::*;
    use crate::policy::{policy_for_directory_with_clock, DESK_PORT};

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let mut id = [0u8; 8];
            OsRng.fill_bytes(&mut id);
            let path = std::env::temp_dir().join(format!(
                "mesh-pairing-{name}-{:016x}",
                u64::from_be_bytes(id)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Dir(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn device(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    /// What the policy allows, as `source > destination:port` lines.
    fn allowed(dir: &Dir, clock: &Arc<FixedClock>) -> Vec<String> {
        let policy = policy_for_directory_with_clock(&dir.0, clock.clone()).unwrap();
        let policy: serde_json::Value = serde_json::from_str(&policy).unwrap();
        policy["acls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|rule| {
                assert_eq!(rule["action"], "accept");
                assert_eq!(rule["proto"], "tcp");
                format!(
                    "{} > {}",
                    rule["src"][0].as_str().unwrap(),
                    rule["dst"][0].as_str().unwrap()
                )
            })
            .collect()
    }

    fn open(dir: &Dir, clock: &Arc<FixedClock>, phone: &str, port: u16) -> PairingWindow {
        PairingWindow::open(
            &dir.0,
            clock.as_ref(),
            &[phone.to_string()],
            &device(1),
            port,
        )
        .unwrap()
    }

    fn rule(phone: &str, port: u16) -> String {
        format!("{phone}@ > {}@:{port}", mesh_username(&device(1)))
    }

    #[test]
    fn a_window_admits_only_its_phone_on_its_port_until_it_closes() {
        let (dir, clock) = (Dir::new("scope"), Arc::new(FixedClock::new(1_000)));
        assert!(
            allowed(&dir, &clock).is_empty(),
            "enrolment alone opens nothing"
        );
        let window = open(&dir, &clock, "phone-aa", 40_001);
        assert_eq!(allowed(&dir, &clock), [rule("phone-aa", 40_001)]);
        window.close();
        assert!(allowed(&dir, &clock).is_empty());
    }

    #[test]
    fn a_window_expires_and_a_renewed_one_stays() {
        let (dir, clock) = (Dir::new("expiry"), Arc::new(FixedClock::new(1_000)));
        let _short = open(&dir, &clock, "phone-aa", 40_001);
        let mut long = open(&dir, &clock, "phone-bb", 40_002);
        clock.advance(PAIRING_WINDOW_SECS - 1);
        assert_eq!(allowed(&dir, &clock).len(), 2);
        assert!(long.needs_renewal(clock.as_ref()));
        long.renew(clock.as_ref()).unwrap();
        assert!(!long.needs_renewal(clock.as_ref()));
        clock.advance(1);
        assert_eq!(allowed(&dir, &clock), [rule("phone-bb", 40_002)]);
    }

    #[test]
    fn the_late_cleanup_of_one_invitation_leaves_the_next_one_open() {
        for (first, second) in [(40_001, 40_002), (40_001, 40_001)] {
            let (dir, clock) = (Dir::new("late"), Arc::new(FixedClock::new(1_000)));
            let a = open(&dir, &clock, "phone-aa", first);
            // A was cancelled; its cleanup comes only after B has started.
            let b = open(&dir, &clock, "phone-bb", second);
            drop(a);
            assert_eq!(allowed(&dir, &clock), [rule("phone-bb", second)]);
            drop(b);
            assert!(allowed(&dir, &clock).is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_window_ends_with_the_process_that_opened_it() {
        let (dir, clock) = (Dir::new("crash"), Arc::new(FixedClock::new(1_000)));
        let window = open(&dir, &clock, "phone-aa", 40_001);
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let mut record = window.record.clone();
        record.pid = child.id();
        record.started = process_start(child.id());
        write_record(&window.path, &record).unwrap();
        assert_eq!(allowed(&dir, &clock).len(), 1);
        // The pid is in use, but by a process that started at another time.
        record.started = record.started.map(|ticks| ticks + 1);
        write_record(&window.path, &record).unwrap();
        assert!(allowed(&dir, &clock).is_empty());
        record.started = process_start(child.id());
        write_record(&window.path, &record).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(allowed(&dir, &clock).is_empty());
        assert!(
            !window.path.exists(),
            "the file of an ended window is removed"
        );
    }

    #[test]
    fn a_record_nobody_here_wrote_opens_nothing() {
        let (dir, clock) = (Dir::new("forged"), Arc::new(FixedClock::new(1_000)));
        let window = open(&dir, &clock, "phone-aa", 40_001);
        let forge = |change: &dyn Fn(&mut WindowRecord)| {
            let mut record = window.record.clone();
            change(&mut record);
            write_record(&window.path, &record).unwrap();
            assert!(allowed(&dir, &clock).is_empty(), "{record:?}");
        };
        forge(&|record| record.expires_at = u64::MAX);
        forge(&|record| record.phones = vec!["*".to_string()]);
        forge(&|record| record.phones = vec!["dev-other".to_string()]);
        forge(&|record| record.host = "x\", \"*".to_string());
        std::fs::write(&window.path, b"{").unwrap();
        assert!(allowed(&dir, &clock).is_empty());
        let refused = PairingWindow::open(
            &dir.0,
            clock.as_ref(),
            &["dev-other".to_string()],
            &device(1),
            40_001,
        );
        assert!(refused.is_err());
    }

    #[test]
    fn a_bound_phone_gets_the_desk_port_only_while_its_grant_lives() {
        let (dir, clock) = (Dir::new("bound"), Arc::new(FixedClock::new(1_000)));
        bind_phone(&dir.0, "phone-aa", &device(2)).unwrap();
        assert!(
            allowed(&dir, &clock).is_empty(),
            "a binding alone opens nothing"
        );
        let store = GrantStore::open(&dir.0).unwrap();
        let scope = ScopeFlags::from_flags([ScopeFlag::View]);
        store
            .issue(device(1), device(2), "phone", scope, None)
            .unwrap();
        store
            .issue(device(1), device(3), "laptop", scope, None)
            .unwrap();
        let rules = allowed(&dir, &clock);
        assert_eq!(rules.len(), 3, "{rules:?}");
        assert!(rules.contains(&rule("phone-aa", DESK_PORT)));
        store.revoke(&device(2)).unwrap();
        let rules = allowed(&dir, &clock);
        assert_eq!(rules, [rule(&mesh_username(&device(3)), DESK_PORT)]);
    }
}
