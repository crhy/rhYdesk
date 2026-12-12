use std::path::PathBuf;
use std::sync::Arc;

use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clock::{Clock, SystemClock};
use crate::grant::{Grant, ScopeFlags};
use crate::plan::{PlannedClient, RevokePlan};
use crate::store::{read_json, write_json, StoreError, FORMAT_VERSION};

/// File name of the inbound list inside the directory folder.
const ACCESS_FILE: &str = "access.json";

/// Why an access-list operation failed.
#[derive(Debug, Error)]
pub enum AccessError {
    #[error(transparent)]
    Directory(#[from] StoreError),
    #[error("device {0} has no access grant")]
    NoGrant(DeviceId),
    #[error("access for device {0} is revoked")]
    Revoked(DeviceId),
    #[error("access grant for device {0} has expired")]
    Expired(DeviceId),
}

#[derive(Serialize, Deserialize)]
struct AccessFile {
    version: u32,
    grants: Vec<Grant>,
}

/// The inbound list: "Who can connect here?" (design section 06).
///
/// Independent of [`crate::Computers`]: revoking or granting here never
/// changes the outgoing computer list. Persisted as `access.json` with a
/// format version field, written atomically with mode 0600.
pub struct Access {
    directory: PathBuf,
    clock: Arc<dyn Clock>,
    grants: Vec<Grant>,
}

impl Access {
    /// Open (or create) the list stored in `directory`, using the system clock.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, AccessError> {
        Self::open_with(directory, Arc::new(SystemClock))
    }

    /// Open the list with an injected clock (tests never sleep).
    pub fn open_with(
        directory: impl Into<PathBuf>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, AccessError> {
        let directory = directory.into();
        let path = directory.join(ACCESS_FILE);
        let file = read_json::<AccessFile>(&path)?;
        let grants = match file {
            Some(file) => {
                if file.version != FORMAT_VERSION {
                    return Err(StoreError::UnsupportedVersion(file.version).into());
                }
                file.grants
            }
            None => Vec::new(),
        };
        Ok(Self {
            directory,
            clock,
            grants,
        })
    }

    /// Path of the persisted file.
    pub fn path(&self) -> PathBuf {
        self.directory.join(ACCESS_FILE)
    }

    /// Approve `subject` to connect: one grant per subject, replacing any
    /// previous grant for that device (including a revoked one). `expiry` is
    /// in Unix seconds; `None` means the grant does not expire.
    pub fn issue(
        &mut self,
        issuer: DeviceId,
        subject: DeviceId,
        subject_name: &str,
        scope: ScopeFlags,
        expiry: Option<u64>,
    ) -> Result<Grant, AccessError> {
        self.grants.retain(|grant| grant.subject != subject);
        let grant = Grant {
            issuer,
            subject,
            subject_name: subject_name.to_string(),
            scope,
            expiry,
            revoked: false,
        };
        self.grants.push(grant.clone());
        self.persist()?;
        Ok(grant)
    }

    /// The grant for `subject`, if present (revoked or expired grants
    /// included; use [`Access::authorize`] for the live check).
    pub fn get(&self, subject: &DeviceId) -> Option<&Grant> {
        self.grants.iter().find(|grant| grant.subject == *subject)
    }

    /// All grants, in approval order.
    pub fn list(&self) -> Vec<Grant> {
        self.grants.clone()
    }

    /// The live check the host runs on every new session and every change in
    /// requested permissions: fails when there is no grant, the grant is
    /// revoked, or its expiry has passed on the injected clock.
    pub fn authorize(&self, device_id: &DeviceId) -> Result<&Grant, AccessError> {
        let grant = self
            .grants
            .iter()
            .find(|grant| grant.subject == *device_id)
            .ok_or(AccessError::NoGrant(*device_id))?;
        if grant.revoked {
            return Err(AccessError::Revoked(*device_id));
        }
        if let Some(expiry) = grant.expiry {
            if self.clock.now_unix_secs() >= expiry {
                return Err(AccessError::Expired(*device_id));
            }
        }
        Ok(grant)
    }

    /// Revoke `subject` immediately and return the device IDs whose sessions
    /// must be closed now. The next [`Access::authorize`] check for a revoked
    /// device fails.
    pub fn revoke(&mut self, subject: &DeviceId) -> Result<Vec<DeviceId>, AccessError> {
        let mut closed = Vec::new();
        for grant in &mut self.grants {
            if grant.subject == *subject && !grant.revoked {
                grant.revoked = true;
                closed.push(grant.subject);
            }
        }
        if !closed.is_empty() {
            self.persist()?;
        }
        Ok(closed)
    }

    /// Revoke every grant immediately and return the device IDs whose
    /// sessions must be closed now.
    pub fn revoke_all(&mut self) -> Result<Vec<DeviceId>, AccessError> {
        let mut closed = Vec::new();
        for grant in &mut self.grants {
            if !grant.revoked {
                grant.revoked = true;
                closed.push(grant.subject);
            }
        }
        if !closed.is_empty() {
            self.persist()?;
        }
        Ok(closed)
    }

    /// Exactly what revoking `subject` will change, for the "Are you sure?"
    /// dialog. Producing a plan changes nothing.
    pub fn revoke_plan(&self, subject: &DeviceId) -> RevokePlan {
        RevokePlan {
            affected: self
                .grants
                .iter()
                .filter(|grant| grant.subject == *subject && !grant.revoked)
                .map(|grant| PlannedClient {
                    name: grant.subject_name.clone(),
                    fingerprint: grant.subject.short_fingerprint(),
                })
                .collect(),
        }
    }

    /// Exactly what revoking everything will change, for the "Are you sure?"
    /// dialog. Producing a plan changes nothing.
    pub fn revoke_all_plan(&self) -> RevokePlan {
        RevokePlan {
            affected: self
                .grants
                .iter()
                .filter(|grant| !grant.revoked)
                .map(|grant| PlannedClient {
                    name: grant.subject_name.clone(),
                    fingerprint: grant.subject.short_fingerprint(),
                })
                .collect(),
        }
    }

    fn persist(&mut self) -> Result<(), AccessError> {
        let file = AccessFile {
            version: FORMAT_VERSION,
            grants: self.grants.clone(),
        };
        write_json(&self.path(), &file).map_err(AccessError::Directory)
    }
}
#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use rhydesk_identity::DeviceId;

    use super::*;
    use crate::testutil;
    use crate::{FixedClock, ScopeFlag};

    fn device_id(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn open(dir: &Path) -> Access {
        Access::open_with(dir, Arc::new(FixedClock::new(1000))).unwrap()
    }

    #[test]
    fn revoke_marks_the_grant_revoked_and_returns_the_device_id_to_close() {
        let dir = testutil::temp_dir("revoke");
        let mut access = open(&dir);
        let host = device_id(9);
        let road = device_id(1);
        let studio = device_id(2);
        access
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        access
            .issue(host, studio, "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let closed = access.revoke(&road).unwrap();
        assert_eq!(closed, vec![road]);
        assert!(access.get(&road).unwrap().is_revoked());
        // The other grant is untouched.
        assert!(access.authorize(&studio).is_ok());
        assert!(!access.get(&studio).unwrap().is_revoked());

        // Revoking again closes nothing new.
        assert!(access.revoke(&road).unwrap().is_empty());

        // The revocation is persisted.
        let reloaded = open(&dir);
        assert!(reloaded.get(&road).unwrap().is_revoked());
        assert!(matches!(
            reloaded.authorize(&road),
            Err(AccessError::Revoked(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_all_returns_every_active_subject_and_is_idempotent() {
        let dir = testutil::temp_dir("revoke-all");
        let mut access = open(&dir);
        let host = device_id(9);
        let road = device_id(1);
        let studio = device_id(2);
        access
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        access
            .issue(host, studio, "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let closed = access.revoke_all().unwrap();
        assert_eq!(closed, vec![road, studio]);
        assert!(matches!(
            access.authorize(&road),
            Err(AccessError::Revoked(_))
        ));
        assert!(matches!(
            access.authorize(&studio),
            Err(AccessError::Revoked(_))
        ));
        assert!(access.revoke_all().unwrap().is_empty());
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_revoked_device_fails_its_next_authorization_check() {
        let dir = testutil::temp_dir("authorize-revoked");
        let mut access = open(&dir);
        let road = device_id(1);
        access
            .issue(
                device_id(9),
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
                None,
            )
            .unwrap();

        let grant = access.authorize(&road).unwrap();
        assert!(grant.scope().has(ScopeFlag::View));
        assert!(grant.scope().has(ScopeFlag::Control));
        assert!(!grant.scope().has(ScopeFlag::Clipboard));

        access.revoke(&road).unwrap();
        assert!(matches!(
            access.authorize(&road),
            Err(AccessError::Revoked(_))
        ));
        // A device that never had a grant also fails.
        assert!(matches!(
            access.authorize(&device_id(7)),
            Err(AccessError::NoGrant(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn an_expired_grant_fails_authorization_on_the_injected_clock() {
        let dir = testutil::temp_dir("authorize-expired");
        let clock = Arc::new(FixedClock::new(1000));
        let mut access = Access::open_with(&dir, clock.clone()).unwrap();
        let road = device_id(1);
        access
            .issue(
                device_id(9),
                road,
                "Road laptop",
                ScopeFlags::VIEW,
                Some(2000),
            )
            .unwrap();

        clock.set(1999);
        assert!(access.authorize(&road).is_ok());
        clock.set(2000);
        assert!(matches!(
            access.authorize(&road),
            Err(AccessError::Expired(_))
        ));
        // A grant without an expiry never expires.
        access
            .issue(
                device_id(9),
                device_id(2),
                "Studio PC",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        clock.set(u64::MAX);
        assert!(access.authorize(&device_id(2)).is_ok());
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_plan_names_affected_clients_and_changes_nothing_until_revoke() {
        let dir = testutil::temp_dir("revoke-plan");
        let mut access = open(&dir);
        let road = device_id(1);
        access
            .issue(device_id(9), road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();

        let plan = access.revoke_plan(&road);
        assert_eq!(plan.affected.len(), 1);
        assert_eq!(plan.affected[0].name, "Road laptop");
        assert_eq!(plan.affected[0].fingerprint, road.short_fingerprint());
        assert_eq!(
            plan.describe(),
            "Road laptop will be disconnected and can no longer connect."
        );
        // Producing a plan changes nothing.
        assert!(access.authorize(&road).is_ok());

        // A device without an active grant has an empty plan.
        let empty = access.revoke_plan(&device_id(7));
        assert!(empty.is_empty());
        assert_eq!(empty.describe(), "No approved clients will be affected.");
        testutil::cleanup(&dir);
    }

    #[test]
    fn revoke_all_plan_names_every_active_client() {
        let dir = testutil::temp_dir("revoke-all-plan");
        let mut access = open(&dir);
        let host = device_id(9);
        access
            .issue(host, device_id(1), "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        access
            .issue(host, device_id(2), "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let plan = access.revoke_all_plan();
        assert_eq!(plan.affected.len(), 2);
        assert_eq!(
            plan.describe(),
            "2 clients will be disconnected and can no longer connect: Road laptop, Studio PC."
        );

        // Already-revoked clients are not named again.
        access.revoke(&device_id(1)).unwrap();
        let plan = access.revoke_all_plan();
        assert_eq!(plan.affected.len(), 1);
        assert_eq!(plan.affected[0].name, "Studio PC");
        testutil::cleanup(&dir);
    }

    #[test]
    fn issuing_again_replaces_the_previous_grant_for_the_subject() {
        let dir = testutil::temp_dir("reissue");
        let mut access = open(&dir);
        let host = device_id(9);
        let road = device_id(1);
        access
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert_eq!(access.list().len(), 1);

        access
            .issue(
                host,
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::Control, ScopeFlag::Clipboard]),
                Some(5000),
            )
            .unwrap();
        assert_eq!(access.list().len(), 1);
        let grant = access.get(&road).unwrap();
        assert_eq!(
            grant.scope(),
            ScopeFlags::from_flags([ScopeFlag::Control, ScopeFlag::Clipboard])
        );
        assert_eq!(grant.expiry(), Some(5000));

        // A revoked subject gets a fresh grant when approved again.
        access.revoke(&road).unwrap();
        access
            .issue(host, road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        assert!(!access.get(&road).unwrap().is_revoked());
        assert!(access.authorize(&road).is_ok());
        testutil::cleanup(&dir);
    }

    #[test]
    fn access_round_trips_through_access_json() {
        let dir = testutil::temp_dir("access-persist");
        let mut access = open(&dir);
        let host = device_id(9);
        let road = device_id(1);
        access
            .issue(
                host,
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Clipboard]),
                Some(7000),
            )
            .unwrap();

        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(access.path()).unwrap()).unwrap();
        assert_eq!(json["version"], serde_json::json!(crate::FORMAT_VERSION));
        assert_eq!(json["grants"].as_array().unwrap().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(access.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let reloaded = open(&dir);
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
    fn wrong_format_version_is_an_error_for_access_too() {
        let dir = testutil::temp_dir("access-bad-version");
        let access = open(&dir);
        std::fs::write(access.path(), "{\"version\": 9, \"grants\": []}").unwrap();
        assert!(matches!(
            Access::open(&dir),
            Err(AccessError::Directory(
                crate::store::StoreError::UnsupportedVersion(9)
            ))
        ));
        testutil::cleanup(&dir);
    }
}
