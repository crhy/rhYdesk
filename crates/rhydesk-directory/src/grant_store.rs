//! [`GrantStore`]: the single component that writes `access.json` (task
//! rd21).
//!
//! Grant writes used to happen in several places, and a write could replace a
//! revocation that had just landed. Here every write is a compare-and-swap on
//! the persisted `generation`: a writer that has not seen the newest state
//! gets [`GrantStoreError::Conflict`] instead of silently overwriting it, so
//! concurrent writes keep the newest revocation. Reads go through
//! [`crate::Access`]; consent in the daemon records a session decision and
//! never writes a grant.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rhydesk_identity::DeviceId;
use thiserror::Error;

use crate::access::AccessFile;
use crate::grant::{Grant, ScopeFlag, ScopeFlags};
use crate::store::{access_version_supported, read_json, write_json, StoreError, FORMAT_VERSION};

/// File name of the inbound list inside the directory folder.
const ACCESS_FILE: &str = "access.json";

/// Why a grant write failed.
#[derive(Debug, Error)]
pub enum GrantStoreError {
    /// The file could not be read or written.
    #[error(transparent)]
    Directory(#[from] StoreError),
    /// The list changed under this writer: the write was refused, nothing
    /// was persisted, and the newest revocation stands. Re-open the store to
    /// see the current generation and decide again.
    #[error(
        "access list changed under this writer (expected generation {expected}, found {actual})"
    )]
    Conflict { expected: u64, actual: u64 },
    /// An unattended approval was refused; the reason names the rule.
    #[error("{0}")]
    Unattended(String),
    /// A scope change was refused; the reason names the rule.
    #[error("{0}")]
    Scope(String),
}

/// The one writer of `access.json` (design section 06, task rd21).
///
/// Holds the last seen state (grants plus generation); every mutating method
/// re-reads the file, refuses when the generation moved on, applies the
/// change, and persists atomically with the next generation. Safe to share
/// between threads: the state is mutex-guarded and the compare-and-swap runs
/// under the same lock.
pub struct GrantStore {
    path: PathBuf,
    state: Mutex<State>,
}

#[derive(Clone)]
struct State {
    grants: Vec<Grant>,
    generation: u64,
}

impl GrantStore {
    /// Open the store for the directory holding `access.json`.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, GrantStoreError> {
        let path = directory.into().join(ACCESS_FILE);
        let state = load(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    /// The generation this store last saw: the base a compare-and-swap write
    /// is checked against.
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    /// The grants this store last saw, in approval order.
    pub fn grants(&self) -> Vec<Grant> {
        self.state.lock().unwrap().grants.clone()
    }

    /// Apply `change` to the persisted grant list only while the file still
    /// reads `expected`; then persist with the next generation. `change`
    /// returns whether it altered anything: a change that altered nothing is
    /// not written and the generation stands. `Err(Conflict)` when the file
    /// moved on - the write is refused and nothing is persisted.
    pub fn compare_and_swap(
        &self,
        expected: u64,
        change: impl FnOnce(&mut Vec<Grant>) -> bool,
    ) -> Result<u64, GrantStoreError> {
        let mut state = self.state.lock().unwrap();
        // Re-read the file: another process may have written since this
        // store was opened or last wrote.
        let disk = load(&self.path)?;
        if disk.generation != expected {
            return Err(GrantStoreError::Conflict {
                expected,
                actual: disk.generation,
            });
        }
        let mut grants = disk.grants;
        if !change(&mut grants) {
            // Nothing altered: no write, the generation stands.
            *state = State {
                grants,
                generation: disk.generation,
            };
            return Ok(disk.generation);
        }
        let generation = disk.generation + 1;
        let file = AccessFile {
            version: FORMAT_VERSION,
            generation,
            grants: grants.clone(),
        };
        write_json(&self.path, &file).map_err(GrantStoreError::Directory)?;
        *state = State { grants, generation };
        Ok(generation)
    }

    /// Approve `subject` to connect: one grant per subject, replacing any
    /// previous grant for that device (including a revoked one). `expiry` is
    /// in Unix seconds; `None` means the grant does not expire. This is the
    /// pairing approval path - consent never calls it (task rd21).
    pub fn issue(
        &self,
        issuer: DeviceId,
        subject: DeviceId,
        subject_name: &str,
        scope: ScopeFlags,
        expiry: Option<u64>,
    ) -> Result<Grant, GrantStoreError> {
        let expected = self.generation();
        let grant = Grant {
            issuer,
            subject,
            subject_name: subject_name.to_string(),
            scope,
            expiry,
            revoked: false,
            unattended_until: None,
            standing: false,
            via: None,
        };
        self.compare_and_swap(expected, |grants| {
            grants.retain(|existing| existing.subject != subject);
            grants.push(grant.clone());
            true
        })?;
        Ok(grant)
    }

    /// Approve `subject` as a standing grant (issue #39: a valid QR code is
    /// the permission): the host approved at QR pairing and serves the device
    /// without the consent prompt until the grant is revoked or expires.
    /// `via` names the phone that passed the grant on, if any. The same
    /// replacement rule as [`GrantStore::issue`]: one grant per subject.
    pub fn issue_standing(
        &self,
        issuer: DeviceId,
        subject: DeviceId,
        subject_name: &str,
        scope: ScopeFlags,
        expiry: Option<u64>,
        via: Option<DeviceId>,
    ) -> Result<Grant, GrantStoreError> {
        let expected = self.generation();
        let grant = Grant {
            issuer,
            subject,
            subject_name: subject_name.to_string(),
            scope,
            expiry,
            revoked: false,
            unattended_until: None,
            standing: true,
            via,
        };
        self.compare_and_swap(expected, |grants| {
            grants.retain(|existing| existing.subject != subject);
            grants.push(grant.clone());
            true
        })?;
        Ok(grant)
    }

    /// Give `subject`'s grant the name it goes by now (issue #5 step 4): the
    /// connected notification and the access list show this word. `true` when a
    /// grant for the device existed and its name changed; a device with no grant
    /// changes nothing and writes nothing.
    pub fn rename_subject(&self, subject: &DeviceId, name: &str) -> Result<bool, GrantStoreError> {
        let expected = self.generation();
        let mut changed = false;
        self.compare_and_swap(expected, |grants| {
            let Some(grant) = grants.iter_mut().find(|grant| grant.subject == *subject) else {
                return false;
            };
            if grant.subject_name == name {
                return false;
            }
            grant.subject_name = name.to_string();
            changed = true;
            true
        })?;
        Ok(changed)
    }

    /// Approve (`Some(until)`) or withdraw (`None`) unattended access for
    /// `subject` (design 06). Approval needs a live grant and a window that ends
    /// in the future - the explicit expiry choice, never open-ended - and the
    /// window may not outlast a grant that expires. Re-issuing a grant drops the window, so every pairing starts
    /// attended. Withdrawing is always allowed and never fails for a missing
    /// window. `now` is the caller's clock, so tests never sleep.
    pub fn set_unattended(
        &self,
        subject: &DeviceId,
        until: Option<u64>,
        now: u64,
    ) -> Result<u64, GrantStoreError> {
        let expected = self.generation();
        let mut refusal: Option<GrantStoreError> = None;
        let generation = self.compare_and_swap(expected, |grants| {
            let Some(grant) = grants.iter_mut().find(|grant| grant.subject == *subject) else {
                if until.is_some() {
                    refusal = Some(GrantStoreError::Unattended(format!(
                        "device {subject} has no access grant"
                    )));
                }
                return false;
            };
            match until {
                None => {
                    let changed = grant.unattended_until.is_some();
                    grant.unattended_until = None;
                    changed
                }
                Some(until) => {
                    let problem = if grant.revoked {
                        Some("its access is revoked".to_string())
                    } else if grant.expiry.is_some_and(|expiry| now >= expiry) {
                        Some("its access has expired".to_string())
                    } else if let Some(expiry) = grant.expiry.filter(|expiry| until > *expiry) {
                        Some(format!(
                            "the window would outlast the grant, which expires at {expiry}"
                        ))
                    } else if until <= now {
                        Some("the window must end in the future".to_string())
                    } else {
                        None
                    };
                    if let Some(problem) = problem {
                        refusal = Some(GrantStoreError::Unattended(format!(
                            "cannot allow unattended access for {subject}: {problem}"
                        )));
                        return false;
                    }
                    grant.unattended_until = Some(until);
                    true
                }
            }
        })?;
        match refusal {
            Some(error) => Err(error),
            None => Ok(generation),
        }
    }

    /// Switch clipboard text on (`true`) or off (`false`) for an
    /// already-approved `subject` (issue #20): the owner can allow clipboard
    /// for a device approved for view/control without re-prompting. Enabling
    /// needs a live grant - revoked or expired access is refused. Turning the
    /// flag to where it already is changes nothing and is not written. `now` is
    /// the caller's clock, so tests never sleep.
    pub fn set_clipboard(
        &self,
        subject: &DeviceId,
        enabled: bool,
        now: u64,
    ) -> Result<u64, GrantStoreError> {
        let expected = self.generation();
        let mut refusal: Option<GrantStoreError> = None;
        let generation = self.compare_and_swap(expected, |grants| {
            let Some(grant) = grants.iter_mut().find(|grant| grant.subject == *subject) else {
                refusal = Some(GrantStoreError::Scope(format!(
                    "device {subject} has no access grant"
                )));
                return false;
            };
            if enabled {
                if grant.revoked {
                    refusal = Some(GrantStoreError::Scope(format!(
                        "cannot allow clipboard for {subject}: its access is revoked"
                    )));
                    return false;
                }
                if grant.expiry.is_some_and(|expiry| now >= expiry) {
                    refusal = Some(GrantStoreError::Scope(format!(
                        "cannot allow clipboard for {subject}: its access has expired"
                    )));
                    return false;
                }
                if grant.scope.has(ScopeFlag::Clipboard) {
                    return false;
                }
                let mut flags = grant.scope.flags();
                flags.push(ScopeFlag::Clipboard);
                grant.scope = ScopeFlags::from_flags(flags);
                true
            } else {
                if !grant.scope.has(ScopeFlag::Clipboard) {
                    return false;
                }
                grant.scope = ScopeFlags::from_flags(
                    grant
                        .scope
                        .flags()
                        .into_iter()
                        .filter(|flag| *flag != ScopeFlag::Clipboard),
                );
                true
            }
        })?;
        match refusal {
            Some(error) => Err(error),
            None => Ok(generation),
        }
    }

    /// Revoke `subject` immediately and return the device IDs whose sessions
    /// must be closed now, plus the generation after the write (unchanged when
    /// there was nothing to revoke). The next [`crate::Access::authorize`]
    /// check for a revoked device fails.
    pub fn revoke(&self, subject: &DeviceId) -> Result<(Vec<DeviceId>, u64), GrantStoreError> {
        let expected = self.generation();
        let mut closed = Vec::new();
        let generation = self.compare_and_swap(expected, |grants| {
            let mut changed = false;
            for grant in grants.iter_mut() {
                if grant.subject == *subject && !grant.revoked {
                    grant.revoked = true;
                    changed = true;
                    closed.push(grant.subject);
                }
            }
            changed
        })?;
        Ok((closed, generation))
    }

    /// Revoke every grant immediately and return the device IDs whose
    /// sessions must be closed now, plus the generation after the write.
    pub fn revoke_all(&self) -> Result<(Vec<DeviceId>, u64), GrantStoreError> {
        let expected = self.generation();
        let mut closed = Vec::new();
        let generation = self.compare_and_swap(expected, |grants| {
            let mut changed = false;
            for grant in grants.iter_mut() {
                if !grant.revoked {
                    grant.revoked = true;
                    changed = true;
                    closed.push(grant.subject);
                }
            }
            changed
        })?;
        Ok((closed, generation))
    }

    /// Revoke a phone and everything it passed on (issue #39 step 5): the
    /// phone's own grant, and every grant whose `via` is this phone. Returns
    /// the device IDs whose sessions must be closed now, plus the generation
    /// after the write. Unused tickets are invalidated separately by the
    /// ticket epoch (the host does not store issued tickets, only used ones).
    pub fn revoke_phone(&self, phone: &DeviceId) -> Result<(Vec<DeviceId>, u64), GrantStoreError> {
        let expected = self.generation();
        let mut closed = Vec::new();
        let generation = self.compare_and_swap(expected, |grants| {
            let mut changed = false;
            for grant in grants.iter_mut() {
                let is_phone = grant.subject == *phone;
                let is_passed_on = grant.via() == Some(*phone);
                if (is_phone || is_passed_on) && !grant.revoked {
                    grant.revoked = true;
                    changed = true;
                    closed.push(grant.subject);
                }
            }
            changed
        })?;
        Ok((closed, generation))
    }
}

fn load(path: &Path) -> Result<State, GrantStoreError> {
    let file = read_json::<AccessFile>(path)?;
    Ok(match file {
        Some(file) => {
            if !access_version_supported(file.version) {
                return Err(StoreError::UnsupportedVersion(file.version).into());
            }
            State {
                grants: file.grants,
                generation: file.generation,
            }
        }
        None => State {
            grants: Vec::new(),
            generation: 0,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rhydesk_identity::DeviceId;

    use super::*;
    use crate::testutil;
    use crate::{Access, FixedClock, ScopeFlag};

    fn device_id(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn read_access(dir: &Path) -> Access {
        Access::open_with(dir, Arc::new(FixedClock::new(u64::MAX))).unwrap()
    }

    #[test]
    fn every_write_bumps_the_generation_and_is_persisted() {
        let dir = testutil::temp_dir("grant-generation");
        let store = GrantStore::open(&dir).unwrap();
        assert_eq!(store.generation(), 0);

        let host = device_id(9);
        let road = device_id(1);
        store
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert_eq!(store.generation(), 1);

        let (closed, generation) = store.revoke(&road).unwrap();
        assert_eq!(closed, vec![road]);
        assert_eq!(generation, 2);
        assert_eq!(store.generation(), 2);

        // The generation survives a re-open: it is persisted, not memory.
        let reloaded = GrantStore::open(&dir).unwrap();
        assert_eq!(reloaded.generation(), 2);
        testutil::cleanup(&dir);
    }

    #[test]
    fn issue_standing_writes_a_standing_grant_and_records_the_phone() {
        // Issue #39: QR pairing writes a standing grant; the phone that passed
        // it on is recorded when there is one.
        let dir = testutil::temp_dir("standing-issue");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road, phone) = (device_id(9), device_id(1), device_id(2));
        let grant = store
            .issue_standing(
                host,
                road,
                "Road laptop",
                ScopeFlags::VIEW,
                None,
                Some(phone),
            )
            .unwrap();
        assert!(grant.is_standing());
        assert_eq!(grant.via(), Some(phone));

        let access = read_access(&dir);
        let loaded = access.get(&road).unwrap();
        assert!(loaded.is_standing());
        assert_eq!(loaded.via(), Some(phone));

        // An attended issue leaves the flag out, so older readers see the same file.
        let studio = device_id(3);
        store
            .issue(host, studio, "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();
        let access = read_access(&dir);
        let attended = access.get(&studio).unwrap();
        assert!(!attended.is_standing());
        assert_eq!(attended.via(), None);
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_phone_revokes_the_phone_and_every_grant_it_passed_on() {
        // Issue #39 step 5: revoking a phone revokes its own grant and every
        // grant with via = it; other phones' grants stay.
        let dir = testutil::temp_dir("revoke-phone-store");
        let store = GrantStore::open(&dir).unwrap();
        let (host, phone, passed, other) = (device_id(9), device_id(1), device_id(2), device_id(3));
        store
            .issue_standing(host, phone, "Phone", ScopeFlags::VIEW, None, None)
            .unwrap();
        store
            .issue_standing(host, passed, "Passed", ScopeFlags::VIEW, None, Some(phone))
            .unwrap();
        store
            .issue_standing(host, other, "Other", ScopeFlags::VIEW, None, None)
            .unwrap();

        let (closed, _) = store.revoke_phone(&phone).unwrap();
        assert!(closed.contains(&passed));

        let access = read_access(&dir);
        assert!(access.get(&phone).unwrap().is_revoked());
        assert!(access.get(&passed).unwrap().is_revoked());
        assert!(!access.get(&other).unwrap().is_revoked());
        testutil::cleanup(&dir);
    }

    #[test]
    fn unattended_needs_a_window_that_ends_in_the_future() {
        let dir = testutil::temp_dir("unattended-window");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road) = (device_id(9), device_id(1));
        store
            .issue(host, road, "Road", ScopeFlags::VIEW, None)
            .unwrap();
        assert!(matches!(
            store.set_unattended(&road, Some(1_000), 1_000),
            Err(GrantStoreError::Unattended(_))
        ));
        assert_eq!(
            read_access(&dir).get(&road).unwrap().unattended_until(),
            None
        );
        // A grant that never expires takes a bounded window.
        store.set_unattended(&road, Some(2_000), 1_000).unwrap();
        assert_eq!(
            read_access(&dir).get(&road).unwrap().unattended_until(),
            Some(2_000)
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn unattended_window_cannot_outlast_the_grant() {
        let dir = testutil::temp_dir("unattended-outlast");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road) = (device_id(9), device_id(1));
        store
            .issue(host, road, "Road", ScopeFlags::VIEW, Some(5_000))
            .unwrap();
        assert!(store.set_unattended(&road, Some(5_001), 1_000).is_err());
        assert!(store.set_unattended(&road, Some(900), 1_000).is_err());
        store.set_unattended(&road, Some(5_000), 1_000).unwrap();
        assert_eq!(
            read_access(&dir).get(&road).unwrap().unattended_until(),
            Some(5_000)
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn unattended_is_refused_for_revoked_or_missing_grants() {
        let dir = testutil::temp_dir("unattended-revoked");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road, other) = (device_id(9), device_id(1), device_id(2));
        assert!(store.set_unattended(&other, Some(2_000), 1_000).is_err());
        store
            .issue(host, road, "Road", ScopeFlags::VIEW, Some(5_000))
            .unwrap();
        store.revoke(&road).unwrap();
        assert!(store.set_unattended(&road, Some(2_000), 1_000).is_err());
        testutil::cleanup(&dir);
    }

    #[test]
    fn withdrawing_unattended_and_reissuing_both_return_to_asking() {
        let dir = testutil::temp_dir("unattended-withdraw");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road) = (device_id(9), device_id(1));
        store
            .issue(host, road, "Road", ScopeFlags::VIEW, Some(5_000))
            .unwrap();
        store.set_unattended(&road, Some(4_000), 1_000).unwrap();
        store.set_unattended(&road, None, 1_000).unwrap();
        assert_eq!(
            read_access(&dir).get(&road).unwrap().unattended_until(),
            None
        );
        // Withdrawing twice changes nothing and is not an error.
        let generation = store.generation();
        assert_eq!(
            store.set_unattended(&road, None, 1_000).unwrap(),
            generation
        );

        store.set_unattended(&road, Some(4_000), 1_000).unwrap();
        store
            .issue(host, road, "Road", ScopeFlags::VIEW, Some(5_000))
            .unwrap();
        assert_eq!(
            read_access(&dir).get(&road).unwrap().unattended_until(),
            None
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn set_clipboard_switches_the_flag_on_an_approved_device_and_back() {
        let dir = testutil::temp_dir("grant-clipboard");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road) = (device_id(9), device_id(1));
        store
            .issue(
                host,
                road,
                "Road",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();
        assert!(!read_access(&dir)
            .get(&road)
            .unwrap()
            .scope()
            .has(ScopeFlag::Clipboard));

        store.set_clipboard(&road, true, 1_000).unwrap();
        let scope = read_access(&dir).get(&road).unwrap().scope();
        assert!(scope.has(ScopeFlag::Clipboard));
        assert!(scope.has(ScopeFlag::View));
        assert!(scope.has(ScopeFlag::Control));

        // Turning it on again changes nothing and keeps the generation.
        let generation = store.generation();
        store.set_clipboard(&road, true, 1_000).unwrap();
        assert_eq!(store.generation(), generation);

        store.set_clipboard(&road, false, 1_000).unwrap();
        assert!(!read_access(&dir)
            .get(&road)
            .unwrap()
            .scope()
            .has(ScopeFlag::Clipboard));
        // Turning it off again is quiet too.
        let generation = store.generation();
        store.set_clipboard(&road, false, 1_000).unwrap();
        assert_eq!(store.generation(), generation);
        testutil::cleanup(&dir);
    }

    #[test]
    fn set_clipboard_is_refused_for_missing_revoked_and_expired_grants() {
        let dir = testutil::temp_dir("grant-clipboard-refusal");
        let store = GrantStore::open(&dir).unwrap();
        let (host, road, other) = (device_id(9), device_id(1), device_id(2));
        assert!(matches!(
            store.set_clipboard(&other, true, 1_000),
            Err(GrantStoreError::Scope(_))
        ));

        store
            .issue(
                host,
                road,
                "Road",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                Some(5_000),
            )
            .unwrap();
        // An expired grant is refused on the injected clock.
        assert!(matches!(
            store.set_clipboard(&road, true, 5_000),
            Err(GrantStoreError::Scope(_))
        ));
        // A live grant is allowed.
        store.set_clipboard(&road, true, 4_000).unwrap();
        assert!(read_access(&dir)
            .get(&road)
            .unwrap()
            .scope()
            .has(ScopeFlag::Clipboard));

        // Revoking drops the clipboard flag's usefulness: enabling is refused.
        store.revoke(&road).unwrap();
        assert!(matches!(
            store.set_clipboard(&road, true, 4_000),
            Err(GrantStoreError::Scope(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_legacy_file_without_generations_reads_as_generation_zero() {
        let dir = testutil::temp_dir("grant-legacy");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ACCESS_FILE), r#"{"version": 1, "grants": []}"#).unwrap();
        let store = GrantStore::open(&dir).unwrap();
        assert_eq!(store.generation(), 0);
        // A write from generation zero lands and adds the generation field.
        store
            .issue(
                device_id(9),
                device_id(1),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        assert_eq!(store.generation(), 1);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(ACCESS_FILE)).unwrap()).unwrap();
        assert_eq!(json["generation"], serde_json::json!(1));
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_marks_the_grant_revoked_and_returns_the_device_id_to_close() {
        let dir = testutil::temp_dir("grant-revoke");
        let store = GrantStore::open(&dir).unwrap();
        let host = device_id(9);
        let road = device_id(1);
        let studio = device_id(2);
        store
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        store
            .issue(host, studio, "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let (closed, _) = store.revoke(&road).unwrap();
        assert_eq!(closed, vec![road]);
        assert!(read_access(&dir).get(&road).unwrap().is_revoked());
        // The other grant is untouched.
        assert!(read_access(&dir).authorize(&studio).is_ok());

        // Revoking again closes nothing new and does not write.
        let generation = store.generation();
        let (closed, after) = store.revoke(&road).unwrap();
        assert!(closed.is_empty());
        assert_eq!(after, generation);
        assert_eq!(GrantStore::open(&dir).unwrap().generation(), generation);

        // The revocation is persisted.
        let reloaded = read_access(&dir);
        assert!(matches!(
            reloaded.authorize(&road),
            Err(crate::AccessError::Revoked(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_all_returns_every_active_subject_and_is_idempotent() {
        let dir = testutil::temp_dir("grant-revoke-all");
        let store = GrantStore::open(&dir).unwrap();
        let host = device_id(9);
        let road = device_id(1);
        let studio = device_id(2);
        store
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        store
            .issue(host, studio, "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let (closed, _) = store.revoke_all().unwrap();
        assert_eq!(closed, vec![road, studio]);
        let access = read_access(&dir);
        assert!(matches!(
            access.authorize(&road),
            Err(crate::AccessError::Revoked(_))
        ));
        assert!(matches!(
            access.authorize(&studio),
            Err(crate::AccessError::Revoked(_))
        ));
        assert!(store.revoke_all().unwrap().0.is_empty());
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_revoked_device_fails_its_next_authorization_check() {
        let dir = testutil::temp_dir("grant-authorize-revoked");
        let store = GrantStore::open(&dir).unwrap();
        let road = device_id(1);
        store
            .issue(
                device_id(9),
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();

        let access = read_access(&dir);
        let grant = access.authorize(&road).unwrap();
        assert!(grant.scope().has(ScopeFlag::View));
        assert!(grant.scope().has(ScopeFlag::Control));

        store.revoke(&road).unwrap();
        assert!(matches!(
            read_access(&dir).authorize(&road),
            Err(crate::AccessError::Revoked(_))
        ));
        // A device that never had a grant also fails.
        assert!(matches!(
            read_access(&dir).authorize(&device_id(7)),
            Err(crate::AccessError::NoGrant(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn an_expired_grant_fails_authorization_on_the_injected_clock() {
        let dir = testutil::temp_dir("grant-authorize-expired");
        let store = GrantStore::open(&dir).unwrap();
        let road = device_id(1);
        store
            .issue(
                device_id(9),
                road,
                "Road laptop",
                ScopeFlags::VIEW,
                Some(2000),
            )
            .unwrap();

        let clock = Arc::new(FixedClock::new(1999));
        assert!(Access::open_with(&dir, clock.clone())
            .unwrap()
            .authorize(&road)
            .is_ok());
        clock.set(2000);
        assert!(matches!(
            Access::open_with(&dir, clock).unwrap().authorize(&road),
            Err(crate::AccessError::Expired(_))
        ));
        // A grant without an expiry never expires.
        store
            .issue(
                device_id(9),
                device_id(2),
                "Studio PC",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        assert!(Access::open_with(&dir, Arc::new(FixedClock::new(u64::MAX)))
            .unwrap()
            .authorize(&device_id(2))
            .is_ok());
        testutil::cleanup(&dir);
    }

    #[test]
    fn issuing_again_replaces_the_previous_grant_for_the_subject() {
        let dir = testutil::temp_dir("grant-reissue");
        let store = GrantStore::open(&dir).unwrap();
        let host = device_id(9);
        let road = device_id(1);
        store
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert_eq!(store.grants().len(), 1);

        store
            .issue(
                host,
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::Control, ScopeFlag::Clipboard]),
                Some(5000),
            )
            .unwrap();
        assert_eq!(store.grants().len(), 1);
        let access = read_access(&dir);
        let grant = access.get(&road).unwrap();
        assert_eq!(
            grant.scope(),
            ScopeFlags::from_flags([ScopeFlag::Control, ScopeFlag::Clipboard])
        );
        assert_eq!(grant.expiry(), Some(5000));

        // A revoked subject gets a fresh grant when approved again.
        store.revoke(&road).unwrap();
        store
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert!(!read_access(&dir).get(&road).unwrap().is_revoked());
        assert!(read_access(&dir).authorize(&road).is_ok());
        testutil::cleanup(&dir);
    }

    #[test]
    fn concurrent_writes_keep_the_newest_revocation() {
        let dir = testutil::temp_dir("grant-concurrent");
        let host = device_id(9);
        let road = device_id(1);
        let first = GrantStore::open(&dir).unwrap();
        first
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        // `second` opens at the same generation the first write landed on.
        let second = GrantStore::open(&dir).unwrap();
        assert_eq!(second.generation(), 1);

        // The revocation lands from generation 1 (generation 1 -> 2).
        let (closed, _) = second.revoke(&road).unwrap();
        assert_eq!(closed, vec![road]);
        assert_eq!(second.generation(), 2);

        // `first` still believes generation 1: its write is refused, and the
        // revocation stands - it was not overwritten by the stale writer.
        let error = first.issue(host, road, "Road laptop", ScopeFlags::VIEW, None);
        assert!(matches!(
            error,
            Err(GrantStoreError::Conflict {
                expected: 1,
                actual: 2
            })
        ));
        assert!(read_access(&dir).get(&road).unwrap().is_revoked());

        // A writer that re-opens and sees the revocation can approve again -
        // explicitly, from the current generation.
        let fresh = GrantStore::open(&dir).unwrap();
        fresh
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert_eq!(fresh.generation(), 3);
        assert!(!read_access(&dir).get(&road).unwrap().is_revoked());
        testutil::cleanup(&dir);
    }

    #[test]
    fn compare_and_swap_refuses_a_write_from_a_stale_generation() {
        let dir = testutil::temp_dir("grant-cas");
        let store = GrantStore::open(&dir).unwrap();
        let road = device_id(1);
        store
            .issue(device_id(9), road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();

        // A raw compare-and-swap from generation 0 is refused: the file is
        // at generation 1.
        let error = store.compare_and_swap(0, |grants| {
            grants.clear();
            true
        });
        assert!(matches!(
            error,
            Err(GrantStoreError::Conflict {
                expected: 0,
                actual: 1
            })
        ));
        // Nothing was persisted: the grant list is untouched.
        assert_eq!(store.grants().len(), 1);
        assert_eq!(GrantStore::open(&dir).unwrap().generation(), 1);

        // From the current generation the write lands.
        let generation = store
            .compare_and_swap(1, |grants| {
                grants.clear();
                true
            })
            .unwrap();
        assert_eq!(generation, 2);
        assert!(store.grants().is_empty());
        testutil::cleanup(&dir);
    }

    #[test]
    fn access_round_trips_through_access_json() {
        let dir = testutil::temp_dir("grant-persist");
        let store = GrantStore::open(&dir).unwrap();
        let host = device_id(9);
        let road = device_id(1);
        store
            .issue(
                host,
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Clipboard]),
                Some(7000),
            )
            .unwrap();

        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(ACCESS_FILE)).unwrap()).unwrap();
        assert_eq!(json["version"], serde_json::json!(crate::FORMAT_VERSION));
        assert_eq!(json["generation"], serde_json::json!(1));
        assert_eq!(json["grants"].as_array().unwrap().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(ACCESS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let reloaded = read_access(&dir);
        let grant = reloaded.get(&road).unwrap();
        assert_eq!(grant.issuer(), host);
        assert_eq!(grant.subject(), road);
        assert_eq!(grant.subject_name(), "Road laptop");
        assert_eq!(
            grant.scope(),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Clipboard])
        );
        assert_eq!(grant.expiry(), Some(7000));
        assert!(!grant.is_revoked());
        testutil::cleanup(&dir);
    }

    #[test]
    fn wrong_format_version_is_an_error_for_the_store_too() {
        let dir = testutil::temp_dir("grant-bad-version");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ACCESS_FILE), "{\"version\": 9, \"grants\": []}").unwrap();
        assert!(matches!(
            GrantStore::open(&dir),
            Err(GrantStoreError::Directory(
                crate::store::StoreError::UnsupportedVersion(9)
            ))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_grant_takes_the_name_its_device_goes_by_now() {
        // Issue #5 step 4: pairing stored the host's name for the laptop, so the
        // grant - the word the connected notification shows - is corrected too.
        let dir = testutil::temp_dir("grant-rename");
        let store = GrantStore::open(&dir).unwrap();
        let subject = device_id(3);
        store
            .issue_standing(
                device_id(1),
                subject,
                "bigboy",
                ScopeFlags::from_flags([ScopeFlag::View]),
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            read_access(&dir).get(&subject).unwrap().subject_name(),
            "bigboy"
        );

        assert!(store.rename_subject(&subject, "Road laptop").unwrap());
        assert_eq!(
            read_access(&dir).get(&subject).unwrap().subject_name(),
            "Road laptop"
        );
        // The same name changes nothing, and a device with no grant changes
        // nothing either.
        assert!(!store.rename_subject(&subject, "Road laptop").unwrap());
        assert!(!store.rename_subject(&device_id(9), "Nobody").unwrap());
        testutil::cleanup(&dir);
    }
}
