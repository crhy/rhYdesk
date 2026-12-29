use std::path::PathBuf;
use std::sync::Arc;

use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::clock::{Clock, SystemClock};
use crate::export::{AddressBook, AddressBookEntry};
use crate::peer::{PeerRecord, RouteEntry, RouteKind};
use crate::rename::{validate_name, RenameError};
use crate::route::{parse_route, RouteError};
use crate::store::{read_json, write_json, StoreError, FORMAT_VERSION};

/// File name of the outgoing list inside the directory folder.
const COMPUTERS_FILE: &str = "computers.json";

/// Design section 01: at most eight last good routes are kept per peer.
const MAX_ROUTES: usize = 8;

/// At most eight manual routes are kept per peer (design 04: "user-supplied
/// reachable addresses"; the same bound as the last good routes).
const MAX_MANUAL_ROUTES: usize = 8;

/// Why a computer-list operation failed.
#[derive(Debug, Error)]
pub enum ComputersError {
    #[error(transparent)]
    Directory(#[from] StoreError),
    #[error("no computer record for device {0}")]
    NotFound(DeviceId),
    #[error("device {0} is already in the computer list")]
    Duplicate(DeviceId),
    #[error("device {0} has a changed identity and is blocked until it is explicitly replaced")]
    IdentityChanged(DeviceId),
    #[error(transparent)]
    Rename(#[from] RenameError),
    #[error("route must not be empty")]
    EmptyRoute,
    #[error(transparent)]
    Route(#[from] RouteError),
    #[error("a computer holds at most eight manual routes; remove one first")]
    ManualRoutesFull,
}

#[derive(Serialize, Deserialize)]
struct ComputersFile {
    version: u32,
    peers: Vec<PeerRecord>,
}

/// The outgoing list: "What can I connect to?" (design section 01).
///
/// Independent of [`crate::Access`]: adding a computer here never creates an
/// inbound grant. Persisted as `computers.json` with a format version field,
/// written atomically with mode 0600.
pub struct Computers {
    directory: PathBuf,
    clock: Arc<dyn Clock>,
    records: Vec<PeerRecord>,
}

impl Computers {
    /// Open (or create) the list stored in `directory`, using the system clock.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, ComputersError> {
        Self::open_with(directory, Arc::new(SystemClock))
    }

    /// Open the list with an injected clock (tests never sleep).
    pub fn open_with(
        directory: impl Into<PathBuf>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ComputersError> {
        let directory = directory.into();
        let path = directory.join(COMPUTERS_FILE);
        let file = read_json::<ComputersFile>(&path)?;
        let records = match file {
            Some(file) => {
                if file.version != FORMAT_VERSION {
                    return Err(StoreError::UnsupportedVersion(file.version).into());
                }
                file.peers
            }
            None => Vec::new(),
        };
        Ok(Self {
            directory,
            clock,
            records,
        })
    }

    /// Path of the persisted file.
    pub fn path(&self) -> PathBuf {
        self.directory.join(COMPUTERS_FILE)
    }

    /// Add a peer to the list. The alias must pass the name rules; a device
    /// ID already present is rejected.
    pub fn add(&mut self, record: PeerRecord) -> Result<(), ComputersError> {
        validate_name(record.alias())?;
        if self.get(&record.device_id()).is_some() {
            return Err(ComputersError::Duplicate(record.device_id()));
        }
        self.records.push(record);
        self.persist()
    }

    /// The record for `device_id`, if present.
    pub fn get(&self, device_id: &DeviceId) -> Option<&PeerRecord> {
        self.records
            .iter()
            .find(|record| record.device_id() == *device_id)
    }

    /// All records: pinned first, then alphabetical by alias
    /// (case-insensitive), with the device ID breaking exact ties so the
    /// order is stable. Status changes never reorder the list because status
    /// is not part of the sort.
    pub fn list(&self) -> Vec<PeerRecord> {
        let mut sorted = self.records.clone();
        sorted.sort_by(|a, b| {
            b.is_pinned()
                .cmp(&a.is_pinned())
                .then_with(|| a.alias().to_lowercase().cmp(&b.alias().to_lowercase()))
                .then_with(|| a.device_id().to_string().cmp(&b.device_id().to_string()))
        });
        sorted
    }

    /// Records whose alias or advertised name contains `query`
    /// (case-insensitive), in list order. An empty query matches everything.
    pub fn search(&self, query: &str) -> Vec<PeerRecord> {
        let needle = query.trim().to_lowercase();
        self.list()
            .into_iter()
            .filter(|record| {
                needle.is_empty()
                    || record.alias().to_lowercase().contains(&needle)
                    || record.advertised_name().to_lowercase().contains(&needle)
            })
            .collect()
    }

    /// The name to display for `record`: the alias, with the short fingerprint
    /// appended when another record shares the alias (design section 01:
    /// "Keep duplicate names distinct with a short fingerprint").
    pub fn display_name(&self, record: &PeerRecord) -> String {
        if self.has_duplicate_alias(record.alias()) {
            format!(
                "{} ({})",
                record.alias(),
                record.device_id().short_fingerprint()
            )
        } else {
            record.alias().to_string()
        }
    }

    /// Rename a peer. Only the alias changes: the key, the routes, the pins
    /// and every grant stay untouched.
    pub fn rename(&mut self, device_id: &DeviceId, candidate: &str) -> Result<(), ComputersError> {
        let alias = validate_name(candidate)?;
        let record = self.find_mut(device_id)?;
        record.alias = alias;
        // Issue #5 step 4: a name the owner chose stands against the name a
        // device says it goes by at its next connection.
        record.renamed = true;
        self.persist()
    }

    /// Correct the name a computer is stored under when it says a different one
    /// (issue #5 step 4): the alias and the advertised name both take the name
    /// the device gives, unless the owner renamed it by hand. `true` when the
    /// stored name changed; the routes, the pins and every grant stay untouched.
    pub fn refresh_name(
        &mut self,
        device_id: &DeviceId,
        name: &str,
    ) -> Result<bool, ComputersError> {
        let name = validate_name(name)?;
        let record = self.find_mut(device_id)?;
        if record.renamed || record.alias == name {
            return Ok(false);
        }
        record.alias = name.clone();
        record.advertised_name = name;
        self.persist()?;
        Ok(true)
    }

    /// Pin or unpin a peer (favorites list first).
    pub fn pin(&mut self, device_id: &DeviceId, pinned: bool) -> Result<(), ComputersError> {
        self.find_mut(device_id)?.pinned = pinned;
        self.persist()
    }

    /// Remove the outgoing record and return its device ID so the caller can
    /// end any sessions. Inbound grants are never touched.
    pub fn forget(&mut self, device_id: &DeviceId) -> Result<DeviceId, ComputersError> {
        let index = self
            .records
            .iter()
            .position(|record| record.device_id() == *device_id)
            .ok_or(ComputersError::NotFound(*device_id))?;
        self.records.remove(index);
        self.persist()?;
        Ok(*device_id)
    }

    /// Record a last good route, most recent first; the list never exceeds
    /// eight entries. The route log (task dp3 step 3) records it with the
    /// current time and the kind `observed`: learned from a live session.
    pub fn add_route(&mut self, device_id: &DeviceId, route: &str) -> Result<(), ComputersError> {
        self.remember_route(device_id, route, RouteKind::Observed)
    }

    /// Record a working address handed over by the phone or a paired device
    /// (design direct-p2p.md §6.2 and §6.3), with the kind `given`. Same bound
    /// and newest-first order as [`Computers::add_route`].
    pub fn add_route_given(
        &mut self,
        device_id: &DeviceId,
        route: &str,
    ) -> Result<(), ComputersError> {
        self.remember_route(device_id, route, RouteKind::Given)
    }

    fn remember_route(
        &mut self,
        device_id: &DeviceId,
        route: &str,
        kind: RouteKind,
    ) -> Result<(), ComputersError> {
        let route = route.trim();
        if route.is_empty() {
            return Err(ComputersError::EmptyRoute);
        }
        let now = self.clock.now_unix_secs();
        let record = self.find_mut(device_id)?;
        record.routes.retain(|existing| existing != route);
        record.routes.insert(0, route.to_string());
        record.routes.truncate(MAX_ROUTES);
        record.route_log.retain(|entry| entry.addr != route);
        record.route_log.insert(
            0,
            RouteEntry {
                addr: route.to_string(),
                when: now,
                kind,
            },
        );
        record.route_log.truncate(MAX_ROUTES);
        self.persist()
    }

    /// Remember a manual route for `device_id`: a reachable address the user
    /// supplied for use beyond the LAN (design 04: "user-supplied reachable
    /// addresses"). The shape is validated when stored; a DNS name is resolved
    /// only when a session dials it. Adding a route the computer already holds
    /// changes nothing. Returns the stored form.
    pub fn add_manual_route(
        &mut self,
        device_id: &DeviceId,
        route: &str,
    ) -> Result<String, ComputersError> {
        let stored = parse_route(route)?.as_stored();
        let record = self.find_mut(device_id)?;
        if record.manual_routes.contains(&stored) {
            return Ok(stored);
        }
        if record.manual_routes.len() >= MAX_MANUAL_ROUTES {
            return Err(ComputersError::ManualRoutesFull);
        }
        record.manual_routes.push(stored.clone());
        self.persist()?;
        Ok(stored)
    }

    /// Forget a manual route: `true` when the computer held it, `false` when
    /// it did not. The shape is validated, so a typo is refused rather than
    /// silently "removing" nothing.
    pub fn remove_manual_route(
        &mut self,
        device_id: &DeviceId,
        route: &str,
    ) -> Result<bool, ComputersError> {
        let stored = parse_route(route)?.as_stored();
        let record = self.find_mut(device_id)?;
        let before = record.manual_routes.len();
        record.manual_routes.retain(|existing| *existing != stored);
        if record.manual_routes.len() == before {
            return Ok(false);
        }
        self.persist()?;
        Ok(true)
    }

    /// Remember what a computer runs, from the session it last had (issue #5):
    /// the family, the distribution and the families it derives from, cleaned
    /// before it is stored because it came from the other side. Refreshed at
    /// every connection, so a computer that changed its system says so next time.
    pub fn set_system(
        &mut self,
        device_id: &DeviceId,
        system: &crate::system::System,
    ) -> Result<(), ComputersError> {
        let record = self.find_mut(device_id)?;
        record.system = Some(system.clean());
        self.persist()
    }

    /// Note that the peer authenticated successfully, stamped with the
    /// injected clock.
    pub fn note_authenticated(&mut self, device_id: &DeviceId) -> Result<(), ComputersError> {
        let now = self.clock.now_unix_secs();
        let record = self.find_mut(device_id)?;
        record.last_authenticated = Some(now);
        self.persist()
    }

    /// Complete a pending wallet card only after an approved, authenticated
    /// pairing. A previously pinned key or an identity alert must never be
    /// overwritten by a new invitation.
    pub fn complete_pending_pairing(
        &mut self,
        id: &DeviceId,
        public_key: [u8; 32],
        verified_static: [u8; 32],
    ) -> Result<(), ComputersError> {
        self.update_public_key(id, public_key)?;
        let record = self.find_mut(id)?;
        if record.identity_changed
            || (record.static_key != [0; 32] && record.static_key != verified_static)
        {
            record.identity_changed = true;
            self.persist()?;
            return Err(ComputersError::IdentityChanged(*id));
        }
        if record.static_key == [0; 32] {
            record.static_key = verified_static;
            self.persist()?;
        }
        Ok(())
    }

    /// Present the peer's public key. A key that differs from the stored one
    /// flags the record IdentityChanged and blocks it until explicitly
    /// replaced; an identical key changes nothing.
    pub fn update_public_key(
        &mut self,
        device_id: &DeviceId,
        new_public_key: [u8; 32],
    ) -> Result<(), ComputersError> {
        let record = self.find_mut(device_id)?;
        if record.public_key == new_public_key {
            return Ok(());
        }
        record.identity_changed = true;
        self.persist()?;
        Err(ComputersError::IdentityChanged(*device_id))
    }

    /// Explicitly replace a blocked record's public key after a verified
    /// re-pairing, clearing the IdentityChanged flag.
    pub fn replace_identity(
        &mut self,
        device_id: &DeviceId,
        new_public_key: [u8; 32],
    ) -> Result<(), ComputersError> {
        let record = self.find_mut(device_id)?;
        record.public_key = new_public_key;
        record.identity_changed = false;
        self.persist()
    }

    /// Whether a session to `device_id` may start: blocked while the identity
    /// is changed.
    pub fn connectable(&self, device_id: &DeviceId) -> Result<&PeerRecord, ComputersError> {
        let record = self
            .get(device_id)
            .ok_or(ComputersError::NotFound(*device_id))?;
        if record.is_identity_changed() {
            return Err(ComputersError::IdentityChanged(*device_id));
        }
        Ok(record)
    }

    /// Reference the access grant governing this peer (looked up by subject
    /// in the access list); `None` clears the reference.
    pub fn set_grant_ref(
        &mut self,
        device_id: &DeviceId,
        grant_ref: Option<DeviceId>,
    ) -> Result<(), ComputersError> {
        self.find_mut(device_id)?.grant_ref = grant_ref;
        self.persist()
    }

    /// Store the pairing ticket passed on with this peer (issue #39 step 3):
    /// the client presents it on connect, so the host admits it on the grant
    /// the ticket's own use issued, with no prompt.
    pub fn set_ticket(
        &mut self,
        device_id: &DeviceId,
        ticket: Vec<u8>,
    ) -> Result<(), ComputersError> {
        self.find_mut(device_id)?.ticket = Some(ticket);
        self.persist()
    }

    /// The address book export: names and public fingerprints only, never
    /// grants or keys that authorize anything.
    pub fn export_address_book(&self) -> AddressBook {
        let entries = self
            .list()
            .iter()
            .map(|record| AddressBookEntry {
                alias: record.alias().to_string(),
                advertised_name: record.advertised_name().to_string(),
                fingerprint: record.device_id().short_fingerprint(),
            })
            .collect();
        AddressBook::new(entries)
    }

    /// Restore names from an address book: records whose fingerprint matches
    /// take the book's names. Unmatched fingerprints are skipped and invalid
    /// names reject the whole import. Grants are never created or touched, so
    /// importing cannot restore access.
    pub fn import_address_book(&mut self, book: &AddressBook) -> Result<usize, ComputersError> {
        for entry in book.entries() {
            validate_name(&entry.alias)?;
            validate_name(&entry.advertised_name)?;
        }
        let mut updated = 0;
        for entry in book.entries() {
            if let Some(record) = self
                .records
                .iter_mut()
                .find(|record| record.device_id().short_fingerprint() == entry.fingerprint)
            {
                record.alias = entry.alias.clone();
                record.advertised_name = entry.advertised_name.clone();
                updated += 1;
            }
        }
        if updated > 0 {
            self.persist()?;
        }
        Ok(updated)
    }

    fn find_mut(&mut self, device_id: &DeviceId) -> Result<&mut PeerRecord, ComputersError> {
        self.records
            .iter_mut()
            .find(|record| record.device_id() == *device_id)
            .ok_or(ComputersError::NotFound(*device_id))
    }

    fn has_duplicate_alias(&self, alias: &str) -> bool {
        let lowered = alias.to_lowercase();
        self.records
            .iter()
            .filter(|record| record.alias().to_lowercase() == lowered)
            .count()
            > 1
    }

    fn persist(&mut self) -> Result<(), ComputersError> {
        let file = ComputersFile {
            version: FORMAT_VERSION,
            peers: self.records.clone(),
        };
        write_json(&self.path(), &file).map_err(ComputersError::Directory)
    }
}
#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use rhydesk_identity::DeviceId;

    use super::*;
    use crate::system::System;
    use crate::testutil;
    use crate::{Access, FixedClock, GrantStore, Platform, ScopeFlag, ScopeFlags};

    fn device_id(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn record(seed: u8, alias: &str) -> PeerRecord {
        PeerRecord::new(
            device_id(seed),
            [seed; 32],
            [seed ^ 0x5a; 32],
            alias,
            alias,
            Platform::Linux,
        )
    }

    fn open(dir: &Path) -> Computers {
        Computers::open_with(dir, Arc::new(FixedClock::new(1000))).unwrap()
    }

    #[test]
    fn approved_pairing_completes_a_wallet_card_without_replacing_existing_pins() {
        let dir = testutil::temp_dir("wallet-pin");
        let mut computers = open(&dir);
        let mut pending = record(2, "Office");
        pending.static_key = [0; 32];
        computers.add(pending).unwrap();
        let id = device_id(2);
        computers
            .complete_pending_pairing(&id, [2; 32], [3; 32])
            .unwrap();
        assert_eq!(open(&dir).get(&id).unwrap().static_key(), &[3; 32]);
        assert!(computers
            .complete_pending_pairing(&id, [2; 32], [4; 32])
            .is_err());
        assert_eq!(open(&dir).get(&id).unwrap().static_key(), &[3; 32]);
        assert!(open(&dir).get(&id).unwrap().is_identity_changed());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn listing_pins_first_then_alphabetical_case_insensitive() {
        let dir = testutil::temp_dir("order");
        let mut computers = open(&dir);
        for (alias, seed, pinned) in [
            ("studio", 1u8, false),
            ("Beta", 2u8, false),
            ("alpha", 3u8, true),
            ("Zed", 4u8, true),
        ] {
            computers.add(record(seed, alias)).unwrap();
            if pinned {
                computers.pin(&device_id(seed), true).unwrap();
            }
        }
        let listed = computers.list();
        let aliases: Vec<&str> = listed.iter().map(|r| r.alias()).collect();
        assert_eq!(aliases, ["alpha", "Zed", "Beta", "studio"]);
        testutil::cleanup(&dir);
    }

    #[test]
    fn order_stays_stable_when_only_status_changes() {
        let dir = testutil::temp_dir("stable-order");
        let mut computers = open(&dir);
        computers.add(record(1, "Road")).unwrap();
        computers.add(record(2, "Studio")).unwrap();
        let before: Vec<String> = computers
            .list()
            .iter()
            .map(|r| r.alias().to_string())
            .collect();
        computers
            .add_route(&device_id(1), "10.0.0.5:21118")
            .unwrap();
        computers.note_authenticated(&device_id(1)).unwrap();
        let after: Vec<String> = computers
            .list()
            .iter()
            .map(|r| r.alias().to_string())
            .collect();
        assert_eq!(before, after);
        assert_eq!(before, ["Road", "Studio"]);
        testutil::cleanup(&dir);
    }

    #[test]
    fn duplicate_aliases_get_the_short_fingerprint_appended() {
        let dir = testutil::temp_dir("duplicates");
        let mut computers = open(&dir);
        let first = device_id(1);
        let second = device_id(2);
        computers.add(record(1, "Studio")).unwrap();
        computers.add(record(2, "studio")).unwrap();
        computers.add(record(3, "Road")).unwrap();

        let display = |computers: &Computers, id: &DeviceId| {
            let record = computers.get(id).unwrap();
            computers.display_name(record)
        };
        assert_eq!(
            display(&computers, &first),
            format!("Studio ({})", first.short_fingerprint())
        );
        assert_eq!(
            display(&computers, &second),
            format!("studio ({})", second.short_fingerprint())
        );
        assert_eq!(display(&computers, &device_id(3)), "Road");
        testutil::cleanup(&dir);
    }

    #[test]
    fn search_matches_alias_and_advertised_name_case_insensitively() {
        let dir = testutil::temp_dir("search");
        let mut computers = open(&dir);
        computers
            .add(PeerRecord::new(
                device_id(1),
                [1u8; 32],
                [11u8; 32],
                "Studio PC",
                "workshop",
                Platform::Linux,
            ))
            .unwrap();
        computers
            .add(PeerRecord::new(
                device_id(2),
                [2u8; 32],
                [22u8; 32],
                "Road",
                "laptop-x",
                Platform::Windows,
            ))
            .unwrap();

        let aliases = |results: Vec<PeerRecord>| -> Vec<String> {
            results.into_iter().map(|r| r.alias().to_string()).collect()
        };
        assert_eq!(aliases(computers.search("st")), ["Studio PC"]);
        assert_eq!(aliases(computers.search("WORK")), ["Studio PC"]);
        assert_eq!(aliases(computers.search("laptop")), ["Road"]);
        assert!(computers.search("zzz").is_empty());
        assert_eq!(aliases(computers.search("")), ["Road", "Studio PC"]);
        testutil::cleanup(&dir);
    }

    #[test]
    fn rename_never_changes_the_key_or_any_grant() {
        let dir = testutil::temp_dir("rename");
        let mut computers = open(&dir);
        let store = GrantStore::open(&dir).unwrap();
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        store
            .issue(device_id(9), studio, "Studio", ScopeFlags::VIEW, None)
            .unwrap();

        computers.rename(&studio, "  Studio Renamed  ").unwrap();
        let after = computers.get(&studio).unwrap();
        assert_eq!(after.alias(), "Studio Renamed");
        assert_eq!(after.device_id(), studio);
        assert_eq!(*after.public_key(), [1u8; 32]);
        assert!(!after.is_pinned());

        let access = Access::open_with(&dir, Arc::new(FixedClock::new(1000))).unwrap();
        let grant = access.get(&studio).unwrap();
        assert_eq!(grant.scope(), ScopeFlags::VIEW);
        assert!(!grant.is_revoked());
        assert!(access.authorize(&studio).is_ok());

        // An invalid rename is rejected and leaves the record untouched.
        assert!(matches!(
            computers.rename(&studio, ""),
            Err(ComputersError::Rename(_))
        ));
        assert_eq!(computers.get(&studio).unwrap().alias(), "Studio Renamed");
        testutil::cleanup(&dir);
    }

    #[test]
    fn forget_removes_only_the_outgoing_record_and_returns_the_device_id() {
        let dir = testutil::temp_dir("forget");
        let mut computers = open(&dir);
        let store = GrantStore::open(&dir).unwrap();
        let studio = device_id(1);
        let road = device_id(2);
        computers.add(record(1, "Studio")).unwrap();
        computers.add(record(2, "Road")).unwrap();
        store
            .issue(
                device_id(9),
                road,
                "Road laptop",
                ScopeFlags::from_flags([ScopeFlag::View]),
                None,
            )
            .unwrap();

        let returned = computers.forget(&studio).unwrap();
        assert_eq!(returned, studio);
        assert!(computers.get(&studio).is_none());
        assert!(computers.get(&road).is_some());

        // Inbound grants are never touched by forgetting.
        let access = Access::open_with(&dir, Arc::new(FixedClock::new(1000))).unwrap();
        assert!(access.authorize(&road).is_ok());
        assert_eq!(access.list().len(), 1);

        let reloaded = open(&dir);
        assert!(reloaded.get(&studio).is_none());
        assert_eq!(reloaded.list().len(), 1);

        assert!(matches!(
            computers.forget(&device_id(7)),
            Err(ComputersError::NotFound(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn identity_changed_blocks_until_explicitly_replaced() {
        let dir = testutil::temp_dir("identity");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();

        // The same key changes nothing.
        computers.update_public_key(&studio, [1u8; 32]).unwrap();
        assert!(!computers.get(&studio).unwrap().is_identity_changed());

        // A changed key flags the record and blocks it.
        assert!(matches!(
            computers.update_public_key(&studio, [2u8; 32]),
            Err(ComputersError::IdentityChanged(_))
        ));
        assert!(computers.get(&studio).unwrap().is_identity_changed());
        assert!(matches!(
            computers.connectable(&studio),
            Err(ComputersError::IdentityChanged(_))
        ));

        // Explicit replacement unblocks the record with the new key.
        computers.replace_identity(&studio, [3u8; 32]).unwrap();
        let after = computers.get(&studio).unwrap();
        assert!(!after.is_identity_changed());
        assert_eq!(*after.public_key(), [3u8; 32]);
        assert!(computers.connectable(&studio).is_ok());

        let reloaded = open(&dir);
        assert!(!reloaded.get(&studio).unwrap().is_identity_changed());

        assert!(matches!(
            computers.update_public_key(&device_id(9), [1u8; 32]),
            Err(ComputersError::NotFound(_))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn last_good_routes_are_capped_at_eight_newest_first() {
        let dir = testutil::temp_dir("routes");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        for index in 1..=9 {
            computers
                .add_route(&studio, &format!("10.0.0.{index}:21118"))
                .unwrap();
        }
        let routes = computers.get(&studio).unwrap().routes().to_vec();
        assert_eq!(routes.len(), 8);
        assert_eq!(routes[0], "10.0.0.9:21118");
        assert_eq!(routes[7], "10.0.0.2:21118");
        assert!(!routes.contains(&"10.0.0.1:21118".to_string()));

        // Re-adding an existing route moves it to the front.
        computers.add_route(&studio, "10.0.0.5:21118").unwrap();
        let routes = computers.get(&studio).unwrap().routes().to_vec();
        assert_eq!(routes[0], "10.0.0.5:21118");
        assert_eq!(routes.len(), 8);

        assert!(matches!(
            computers.add_route(&studio, "   "),
            Err(ComputersError::EmptyRoute)
        ));

        let reloaded = open(&dir);
        assert_eq!(reloaded.get(&studio).unwrap().routes().to_vec(), routes);
        testutil::cleanup(&dir);
    }

    /// Task dp3 step 3: the route log remembers the last working addresses with
    /// their time and kind, newest first, at most eight, and forget clears them.
    #[test]
    fn the_route_log_keeps_time_and_kind_newest_first_and_forget_clears_it() {
        let dir = testutil::temp_dir("route-log");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        computers.add_route(&studio, "10.0.0.5:21118").unwrap();
        computers
            .add_route_given(&studio, "10.0.0.6:21118")
            .unwrap();

        let log = computers.get(&studio).unwrap().route_log().to_vec();
        assert_eq!(log.len(), 2);
        // Newest first: the handed-over route is at the front.
        assert_eq!(log[0].addr, "10.0.0.6:21118");
        assert_eq!(log[0].kind, RouteKind::Given);
        assert_eq!(log[0].when, 1000);
        assert_eq!(log[1].addr, "10.0.0.5:21118");
        assert_eq!(log[1].kind, RouteKind::Observed);

        // Capped at eight, newest first.
        for index in 1..=9 {
            computers
                .add_route(&studio, &format!("10.1.0.{index}:21118"))
                .unwrap();
        }
        let log = computers.get(&studio).unwrap().route_log().to_vec();
        assert_eq!(log.len(), 8);
        assert_eq!(log[0].addr, "10.1.0.9:21118");

        // Forgetting the pairing clears the log with the record.
        computers.forget(&studio).unwrap();
        assert!(computers.get(&studio).is_none());
        testutil::cleanup(&dir);
    }

    #[test]
    fn manual_routes_are_validated_deduplicated_and_capped() {
        let dir = testutil::temp_dir("manual-routes");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();

        // The stored form is normalized; whitespace is trimmed.
        assert_eq!(
            computers
                .add_manual_route(&studio, " 10.0.0.5:21001 ")
                .unwrap(),
            "10.0.0.5:21001"
        );
        // Adding a route the computer already holds changes nothing.
        assert_eq!(
            computers
                .add_manual_route(&studio, "10.0.0.5:21001")
                .unwrap(),
            "10.0.0.5:21001"
        );
        assert_eq!(computers.get(&studio).unwrap().manual_routes().len(), 1);

        computers
            .add_manual_route(&studio, "[fd00::1]:21001")
            .unwrap();
        computers
            .add_manual_route(&studio, "studio.example:21001")
            .unwrap();
        assert_eq!(
            computers.get(&studio).unwrap().manual_routes(),
            ["10.0.0.5:21001", "[fd00::1]:21001", "studio.example:21001"]
        );

        // A bad shape is refused and stored nowhere.
        assert!(matches!(
            computers.add_manual_route(&studio, "fd00::1:21001"),
            Err(ComputersError::Route(_))
        ));
        assert_eq!(computers.get(&studio).unwrap().manual_routes().len(), 3);

        let reloaded = open(&dir);
        assert_eq!(
            reloaded.get(&studio).unwrap().manual_routes().to_vec(),
            vec![
                "10.0.0.5:21001".to_string(),
                "[fd00::1]:21001".to_string(),
                "studio.example:21001".to_string()
            ]
        );
        testutil::cleanup(&dir);

        // At most eight manual routes, in the order added.
        let dir = testutil::temp_dir("manual-routes-cap");
        let mut computers = open(&dir);
        let road = device_id(2);
        computers.add(record(2, "Road")).unwrap();
        for index in 1..=8 {
            computers
                .add_manual_route(&road, &format!("10.1.0.{index}:21001"))
                .unwrap();
        }
        assert!(matches!(
            computers.add_manual_route(&road, "10.1.0.9:21001"),
            Err(ComputersError::ManualRoutesFull)
        ));
        let routes = computers.get(&road).unwrap().manual_routes().to_vec();
        assert_eq!(routes.len(), 8);
        assert_eq!(routes[0], "10.1.0.1:21001");
        assert_eq!(routes[7], "10.1.0.8:21001");
        testutil::cleanup(&dir);
    }

    #[test]
    fn remove_manual_route_takes_effect_and_persists() {
        let dir = testutil::temp_dir("manual-route-remove");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        computers
            .add_manual_route(&studio, "10.0.0.5:21001")
            .unwrap();
        computers
            .add_manual_route(&studio, "studio.example:21001")
            .unwrap();

        assert!(computers
            .remove_manual_route(&studio, "10.0.0.5:21001")
            .unwrap());
        assert_eq!(
            computers.get(&studio).unwrap().manual_routes(),
            ["studio.example:21001"]
        );
        // Removing a route the computer does not hold changes nothing.
        assert!(!computers
            .remove_manual_route(&studio, "10.0.0.5:21001")
            .unwrap());
        // A typo is refused, not silently ignored.
        assert!(matches!(
            computers.remove_manual_route(&studio, "fd00::1:21001"),
            Err(ComputersError::Route(_))
        ));

        let reloaded = open(&dir);
        assert_eq!(
            reloaded.get(&studio).unwrap().manual_routes().to_vec(),
            vec!["studio.example:21001".to_string()]
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_computer_file_written_before_manual_routes_loads_empty() {
        // The manual_routes field is additive: a version-2 file without it
        // loads with no manual routes, so old directories keep working.
        let dir = testutil::temp_dir("manual-routes-legacy");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        computers.add_route(&studio, "10.0.0.5:21001").unwrap();

        // Strip the field a pre-rd17 file never had.
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(computers.path()).unwrap()).unwrap();
        json["peers"][0]
            .as_object_mut()
            .unwrap()
            .remove("manual_routes");
        std::fs::write(computers.path(), serde_json::to_string(&json).unwrap()).unwrap();

        let reloaded = open(&dir);
        let record = reloaded.get(&studio).unwrap();
        assert!(record.manual_routes().is_empty());
        assert_eq!(record.routes(), ["10.0.0.5:21001"]);
        assert_eq!(record.alias(), "Studio");
        testutil::cleanup(&dir);
    }

    #[test]
    fn last_authenticated_is_stamped_from_the_injected_clock_and_persisted() {
        let dir = testutil::temp_dir("auth-time");
        let clock = Arc::new(FixedClock::new(5000));
        let mut computers = Computers::open_with(&dir, clock.clone()).unwrap();
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        assert_eq!(computers.get(&studio).unwrap().last_authenticated(), None);

        computers.note_authenticated(&studio).unwrap();
        assert_eq!(
            computers.get(&studio).unwrap().last_authenticated(),
            Some(5000)
        );
        clock.advance(20);
        computers.note_authenticated(&studio).unwrap();
        assert_eq!(
            computers.get(&studio).unwrap().last_authenticated(),
            Some(5020)
        );

        let reloaded = Computers::open_with(&dir, Arc::new(FixedClock::new(0))).unwrap();
        assert_eq!(
            reloaded.get(&studio).unwrap().last_authenticated(),
            Some(5020)
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn add_rejects_duplicate_device_ids_and_invalid_aliases() {
        let dir = testutil::temp_dir("add-rejects");
        let mut computers = open(&dir);
        computers.add(record(1, "Studio")).unwrap();

        assert!(matches!(
            computers.add(record(1, "Studio 2")),
            Err(ComputersError::Duplicate(_))
        ));
        assert!(matches!(
            computers.add(PeerRecord::new(
                device_id(2),
                [2u8; 32],
                [22u8; 32],
                "",
                "x",
                Platform::Linux
            )),
            Err(ComputersError::Rename(_))
        ));
        assert!(matches!(
            computers.add(PeerRecord::new(
                device_id(3),
                [3u8; 32],
                [33u8; 32],
                "a\u{7f}",
                "x",
                Platform::Linux
            )),
            Err(ComputersError::Rename(_))
        ));

        assert!(computers.get(&device_id(2)).is_none());
        assert!(computers.get(&device_id(3)).is_none());
        assert_eq!(computers.list().len(), 1);
        testutil::cleanup(&dir);
    }

    #[test]
    fn grant_reference_is_stored_and_survives_reload() {
        let dir = testutil::temp_dir("grant-ref");
        let mut computers = open(&dir);
        let studio = device_id(1);
        let road = device_id(2);
        computers.add(record(1, "Studio")).unwrap();
        computers.set_grant_ref(&studio, Some(road)).unwrap();

        let reloaded = open(&dir);
        assert_eq!(reloaded.get(&studio).unwrap().grant_ref(), Some(road));

        let mut reloaded = reloaded;
        reloaded.set_grant_ref(&studio, None).unwrap();
        let reloaded = open(&dir);
        assert_eq!(reloaded.get(&studio).unwrap().grant_ref(), None);
        testutil::cleanup(&dir);
    }

    #[test]
    fn computers_round_trip_through_computers_json() {
        let dir = testutil::temp_dir("persist");
        let mut computers = open(&dir);
        let studio = device_id(1);
        computers.add(record(1, "Studio")).unwrap();
        computers.add_route(&studio, "10.0.0.5:21118").unwrap();
        computers.pin(&studio, true).unwrap();
        computers
            .set_grant_ref(&studio, Some(device_id(2)))
            .unwrap();

        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(computers.path()).unwrap()).unwrap();
        assert_eq!(json["version"], serde_json::json!(crate::FORMAT_VERSION));
        assert_eq!(json["peers"].as_array().unwrap().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(computers.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["computers.json".to_string()]);

        let reloaded = open(&dir);
        let record = reloaded.get(&studio).unwrap();
        assert_eq!(record.alias(), "Studio");
        assert_eq!(*record.public_key(), [1u8; 32]);
        assert!(record.is_pinned());
        assert_eq!(record.routes().to_vec(), vec!["10.0.0.5:21118".to_string()]);
        assert_eq!(record.grant_ref(), Some(device_id(2)));
        testutil::cleanup(&dir);
    }

    #[test]
    fn wrong_format_version_is_an_error_and_never_resets_the_file() {
        let dir = testutil::temp_dir("bad-version");
        let mut computers = open(&dir);
        computers.add(record(1, "Studio")).unwrap();

        let corrupted = "{\"version\": 9, \"peers\": []}";
        std::fs::write(computers.path(), corrupted).unwrap();
        assert!(matches!(
            Computers::open(&dir),
            Err(ComputersError::Directory(
                crate::store::StoreError::UnsupportedVersion(9)
            ))
        ));
        assert_eq!(
            std::fs::read_to_string(computers.path()).unwrap(),
            corrupted
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_version_one_computer_list_is_rejected_so_it_cannot_pair_unpinned() {
        let dir = testutil::temp_dir("legacy-computers");
        let computers = open(&dir);
        // Version 1 records carry no pinned static key (task rd20): the list
        // is rejected, and re-pairing is the migration.
        std::fs::write(computers.path(), "{\"version\": 1, \"peers\": []}").unwrap();
        assert!(matches!(
            Computers::open(&dir),
            Err(ComputersError::Directory(
                crate::store::StoreError::UnsupportedVersion(1)
            ))
        ));
        testutil::cleanup(&dir);
    }

    #[test]
    fn missing_computers_file_starts_empty() {
        let dir = testutil::temp_dir("fresh");
        let computers = open(&dir);
        assert!(computers.list().is_empty());
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_record_from_before_the_system_field_reads_with_no_system() {
        // Issue #5: the field is additive, so a computer list written before it
        // opens and keeps every field it has; the next write adds the new ones.
        let dir = testutil::temp_dir("legacy-system");
        let id = device_id(4);
        std::fs::write(
            dir.join("computers.json"),
            format!(
                r#"{{"version":2,"peers":[{{"device_id":"{}","public_key":"{}","static_key":"{}","alias":"bigboy","advertised_name":"bigboy","platform":"linux","pinned":true,"routes":["10.0.0.5:21001"],"manual_routes":[],"last_authenticated":900,"grant_ref":null,"identity_changed":false,"ticket":null}}]}}"#,
                id,
                "11".repeat(32),
                "22".repeat(32)
            ),
        )
        .unwrap();
        let mut computers = open(&dir);
        let record = computers.get(&id).unwrap();
        assert_eq!(record.alias(), "bigboy");
        assert_eq!(record.advertised_name(), "bigboy");
        assert_eq!(record.platform(), Platform::Linux);
        assert!(record.is_pinned());
        assert_eq!(record.routes(), ["10.0.0.5:21001"]);
        assert_eq!(record.last_authenticated(), Some(900));
        assert_eq!(record.system(), None);
        assert!(!record.is_renamed());

        // Nothing is lost by the rewrite: the system lands beside the rest.
        computers
            .set_system(&id, &System::new("linux", "spaced", vec!["debian".into()]))
            .unwrap();
        let reopened = open(&dir);
        let record = reopened.get(&id).unwrap();
        assert_eq!(record.alias(), "bigboy");
        assert_eq!(record.routes(), ["10.0.0.5:21001"]);
        assert_eq!(
            record.system(),
            Some(&System::new("linux", "spaced", vec!["debian".to_string()]))
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_stored_system_is_cleaned_before_it_is_kept() {
        let dir = testutil::temp_dir("system-clean");
        let id = device_id(5);
        let mut computers = open(&dir);
        computers.add(record(5, "Studio")).unwrap();
        computers
            .set_system(
                &id,
                &System::new(
                    "LINUX",
                    "../etc/passwd",
                    vec!["Debian".to_string(), "".into()],
                ),
            )
            .unwrap();
        let reopened = open(&dir);
        let record = reopened.get(&id).unwrap();
        assert_eq!(
            record.system(),
            Some(&System::new(
                "linux",
                "..etcpasswd",
                vec!["debian".to_string()]
            ))
        );
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_device_that_says_a_different_name_is_stored_under_it() {
        // Issue #5 step 4: pairing stored the host's name for the laptop, so the
        // laptop's next connection corrects it in the list.
        let dir = testutil::temp_dir("refresh-name");
        let id = device_id(6);
        let mut computers = open(&dir);
        computers.add(record(6, "bigboy")).unwrap();
        assert!(computers.refresh_name(&id, "Road laptop").unwrap());
        let record = computers.get(&id).unwrap();
        assert_eq!(record.alias(), "Road laptop");
        assert_eq!(record.advertised_name(), "Road laptop");
        assert!(!record.is_renamed());

        // The same name again changes nothing and writes nothing.
        assert!(!computers.refresh_name(&id, "Road laptop").unwrap());
        testutil::cleanup(&dir);
    }

    #[test]
    fn a_name_the_owner_chose_stands_against_the_devices_own() {
        let dir = testutil::temp_dir("renamed-name");
        let id = device_id(7);
        let mut computers = open(&dir);
        computers.add(record(7, "bigboy")).unwrap();
        computers.rename(&id, "Workshop").unwrap();
        assert!(computers.get(&id).unwrap().is_renamed());
        // The device says "bigboy"; the owner's word wins.
        assert!(!computers.refresh_name(&id, "bigboy").unwrap());
        assert_eq!(computers.get(&id).unwrap().alias(), "Workshop");
        testutil::cleanup(&dir);
    }
}
