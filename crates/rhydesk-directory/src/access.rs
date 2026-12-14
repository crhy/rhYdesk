use std::path::PathBuf;
use std::sync::Arc;

use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clock::{Clock, SystemClock};
use crate::grant::Grant;
use crate::plan::{PlannedClient, RevokePlan};
use crate::store::{access_version_supported, read_json, StoreError};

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

/// The persisted shape of `access.json`. `generation` counts every write
/// ([`crate::GrantStore`] is the only writer and compare-and-swaps on it);
/// files written before generations existed read as generation 0.
#[derive(Serialize, Deserialize)]
pub(crate) struct AccessFile {
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) generation: u64,
    pub(crate) grants: Vec<Grant>,
}

/// The inbound list, read-only: "Who can connect here?" (design section 06).
///
/// Independent of [`crate::Computers`]: reading here never changes the
/// outgoing computer list. This is the read view of `access.json`; every
/// write goes through [`crate::GrantStore`], the single writer that
/// compare-and-swaps on the persisted generation (task rd21).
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
                if !access_version_supported(file.version) {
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
}
#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use rhydesk_identity::DeviceId;

    use super::*;
    use crate::testutil;
    use crate::{FixedClock, GrantStore, ScopeFlags};

    fn device_id(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn open(dir: &Path) -> Access {
        Access::open_with(dir, Arc::new(FixedClock::new(1000))).unwrap()
    }

    #[test]
    fn revoke_plan_names_affected_clients_and_changes_nothing_until_revoke() {
        let dir = testutil::temp_dir("revoke-plan");
        GrantStore::open(&dir)
            .unwrap()
            .issue(
                device_id(9),
                device_id(1),
                "Road laptop",
                ScopeFlags::VIEW,
                None,
            )
            .unwrap();
        let access = open(&dir);
        let road = device_id(1);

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
        let store = GrantStore::open(&dir).unwrap();
        let host = device_id(9);
        store
            .issue(host, device_id(1), "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();
        store
            .issue(host, device_id(2), "Studio PC", ScopeFlags::VIEW, None)
            .unwrap();

        let access = open(&dir);
        let plan = access.revoke_all_plan();
        assert_eq!(plan.affected.len(), 2);
        assert_eq!(
            plan.describe(),
            "2 clients will be disconnected and can no longer connect: Road laptop, Studio PC."
        );

        // Already-revoked clients are not named again.
        store.revoke(&device_id(1)).unwrap();
        let plan = open(&dir).revoke_all_plan();
        assert_eq!(plan.affected.len(), 1);
        assert_eq!(plan.affected[0].name, "Studio PC");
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

    #[test]
    fn a_legacy_access_file_without_generations_reads() {
        let dir = testutil::temp_dir("access-legacy-read");
        let access = open(&dir);
        // Grant entries are unchanged between version 1 and 2 (task rd21):
        // the legacy file reads with generation 0 and the next write
        // upgrades it.
        std::fs::write(access.path(), "{\"version\": 1, \"grants\": []}").unwrap();
        assert!(Access::open(&dir).unwrap().list().is_empty());
        testutil::cleanup(&dir);
    }
}
