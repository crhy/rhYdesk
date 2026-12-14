use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::store::{read_json, write_json, StoreError, FORMAT_VERSION};

/// One entry of an address book export: names and a public fingerprint only.
/// It never carries a key or anything that authorizes a connection.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct AddressBookEntry {
    /// The local alias.
    pub alias: String,
    /// The name the peer advertises.
    pub advertised_name: String,
    /// The short fingerprint of the device ID, telling duplicate names apart.
    pub fingerprint: String,
}

/// An address book export (design section 06: "An address book export may
/// restore names and public fingerprints only. It cannot restore access.").
///
/// Importing one updates the names of records whose fingerprint matches; it
/// never creates grants and never touches `access.json`, so it cannot restore
/// access.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AddressBook {
    version: u32,
    entries: Vec<AddressBookEntry>,
}

/// Hard limits applied when parsing an untrusted address book file.
const MAX_ENTRIES: usize = 4096;
const MAX_NAME_LEN: usize = 1024;
const MAX_FINGERPRINT_LEN: usize = 64;

impl AddressBook {
    /// A book with `entries`, stamped with the current format version.
    pub fn new(entries: Vec<AddressBookEntry>) -> Self {
        Self {
            version: FORMAT_VERSION,
            entries,
        }
    }

    /// The entries, in order.
    pub fn entries(&self) -> &[AddressBookEntry] {
        &self.entries
    }

    /// The format version of the book.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Render the book as JSON for export.
    pub fn to_json(&self) -> Result<String, StoreError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Parse an untrusted book: version first, then explicit size limits on
    /// every field before anything else is trusted (project rule: parse
    /// untrusted input with explicit limits).
    pub fn parse(json: &str) -> Result<Self, StoreError> {
        let book: Self = serde_json::from_str(json)?;
        if book.version != FORMAT_VERSION {
            return Err(StoreError::UnsupportedVersion(book.version));
        }
        if book.entries.len() > MAX_ENTRIES {
            return Err(StoreError::Io(io::Error::other(format!(
                "address book has {} entries, at most {MAX_ENTRIES}",
                book.entries.len()
            ))));
        }
        for entry in &book.entries {
            if entry.alias.len() > MAX_NAME_LEN
                || entry.advertised_name.len() > MAX_NAME_LEN
                || entry.fingerprint.len() > MAX_FINGERPRINT_LEN
            {
                return Err(StoreError::Io(io::Error::other(
                    "address book entry exceeds the size limits",
                )));
            }
        }
        Ok(book)
    }

    /// Read a book from a file path.
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let book = read_json::<Self>(path)?.ok_or(StoreError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            "address book file is missing",
        )))?;
        if book.version != FORMAT_VERSION {
            return Err(StoreError::UnsupportedVersion(book.version));
        }
        Ok(book)
    }

    /// Write a book to a file path, atomically with mode 0600.
    pub fn save(&self, path: &std::path::Path) -> Result<(), StoreError> {
        write_json(path, self)
    }
}
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rhydesk_identity::DeviceId;

    use super::*;
    use crate::testutil;
    use crate::{
        Access, Computers, ComputersError, FixedClock, GrantStore, PeerRecord, Platform, ScopeFlags,
    };

    fn device_id(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn entry(alias: &str, advertised_name: &str, fingerprint: &str) -> AddressBookEntry {
        AddressBookEntry {
            alias: alias.to_string(),
            advertised_name: advertised_name.to_string(),
            fingerprint: fingerprint.to_string(),
        }
    }

    #[test]
    fn address_book_export_contains_names_and_fingerprints_only() {
        let dir = testutil::temp_dir("export");
        let mut computers = Computers::open_with(&dir, Arc::new(FixedClock::new(1000))).unwrap();
        let studio = device_id(1);
        computers
            .add(PeerRecord::new(
                studio,
                [1u8; 32],
                [11u8; 32],
                "Studio PC",
                "workshop",
                Platform::Linux,
            ))
            .unwrap();

        let book = computers.export_address_book();
        assert_eq!(book.entries().len(), 1);
        assert_eq!(book.entries()[0].alias, "Studio PC");
        assert_eq!(book.entries()[0].advertised_name, "workshop");
        assert_eq!(book.entries()[0].fingerprint, studio.short_fingerprint());

        let json = book.to_json().unwrap();
        assert!(json.contains("Studio PC"));
        assert!(json.contains("workshop"));
        assert!(json.contains(&studio.short_fingerprint()));
        // Never keys or anything that authorizes: no public key, no full
        // device ID, no grant fields.
        let public_key_hex: String = [1u8; 32].iter().map(|byte| format!("{byte:02x}")).collect();
        assert!(!json.contains(&public_key_hex));
        assert!(!json.contains(&studio.to_string()));
        assert!(!json.contains("scope"));
        assert!(!json.contains("revoked"));
        testutil::cleanup(&dir);
    }

    #[test]
    fn address_book_import_restores_names_but_cannot_restore_access() {
        let dir = testutil::temp_dir("import");
        let mut computers = Computers::open_with(&dir, Arc::new(FixedClock::new(1000))).unwrap();
        let store = GrantStore::open(&dir).unwrap();
        let studio = device_id(1);
        let road = device_id(2);
        computers
            .add(PeerRecord::new(
                studio,
                [1u8; 32],
                [11u8; 32],
                "Studio PC",
                "workshop",
                Platform::Linux,
            ))
            .unwrap();
        store
            .issue(device_id(9), road, "Road laptop", ScopeFlags::VIEW, None)
            .unwrap();

        let book = computers.export_address_book();
        computers.rename(&studio, "scratch").unwrap();
        assert_eq!(computers.get(&studio).unwrap().alias(), "scratch");

        let access = Access::open_with(&dir, Arc::new(FixedClock::new(1000))).unwrap();
        let access_before = std::fs::read_to_string(access.path()).unwrap();
        let updated = computers.import_address_book(&book).unwrap();
        assert_eq!(updated, 1);
        assert_eq!(computers.get(&studio).unwrap().alias(), "Studio PC");
        assert_eq!(
            computers.get(&studio).unwrap().advertised_name(),
            "workshop"
        );

        // Importing cannot restore access: the access file is byte-for-byte
        // unchanged and no new grant exists.
        assert_eq!(
            std::fs::read_to_string(access.path()).unwrap(),
            access_before
        );
        assert_eq!(access.list().len(), 1);
        assert!(access.authorize(&road).is_ok());

        // Unknown fingerprints are skipped.
        let unknown = AddressBook::new(vec![entry("Ghost", "ghost", "AAAA-BBBB-CCCC-DDDD")]);
        assert_eq!(computers.import_address_book(&unknown).unwrap(), 0);
        assert_eq!(computers.list().len(), 1);

        // An invalid name rejects the whole import and changes nothing.
        let bad = AddressBook::new(vec![entry(
            &"x".repeat(65),
            "ok",
            &studio.short_fingerprint(),
        )]);
        assert!(matches!(
            computers.import_address_book(&bad),
            Err(ComputersError::Rename(_))
        ));
        assert_eq!(computers.get(&studio).unwrap().alias(), "Studio PC");
        testutil::cleanup(&dir);
    }

    #[test]
    fn address_book_parse_enforces_version_and_size_limits() {
        let book = AddressBook::new(vec![entry("Studio", "studio", "AAAA-BBBB-CCCC-DDDD")]);
        let json = book.to_json().unwrap();
        let parsed = AddressBook::parse(&json).unwrap();
        assert_eq!(parsed.entries(), book.entries());
        assert_eq!(parsed.version(), crate::FORMAT_VERSION);

        assert!(matches!(
            AddressBook::parse("{\"version\": 9, \"entries\": []}"),
            Err(crate::store::StoreError::UnsupportedVersion(9))
        ));

        let oversized = format!(
            "{{\"version\": {}, \"entries\": [{{\"alias\": \"{}\", \"advertised_name\": \"a\", \"fingerprint\": \"f\"}}]}}",
            crate::FORMAT_VERSION,
            "x".repeat(MAX_NAME_LEN + 1)
        );
        assert!(AddressBook::parse(&oversized).is_err());

        let mut many = format!("{{\"version\": {}, \"entries\": [", crate::FORMAT_VERSION);
        for index in 0..=MAX_ENTRIES {
            if index > 0 {
                many.push(',');
            }
            many.push_str(&format!(
                "{{\"alias\": \"a{index}\", \"advertised_name\": \"a\", \"fingerprint\": \"f\"}}"
            ));
        }
        many.push_str("]}");
        assert!(AddressBook::parse(&many).is_err());
    }

    #[test]
    fn address_book_saves_and_loads_with_mode_0600() {
        let dir = testutil::temp_dir("book-file");
        let path = dir.join("book.json");
        let book = AddressBook::new(vec![entry("Studio", "studio", "AAAA-BBBB-CCCC-DDDD")]);
        book.save(&path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let loaded = AddressBook::load(&path).unwrap();
        assert_eq!(loaded.entries(), book.entries());
        assert!(AddressBook::load(&dir.join("missing.json")).is_err());
        testutil::cleanup(&dir);
    }
}
