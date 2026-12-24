use std::path::{Path, PathBuf};

use base64ct::{Base64UrlUnpadded, Encoding};
use rhydesk_directory::{Clock, Computers, ComputersError, PeerRecord};
use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::bundle::{
    parse_bundle, verify_signature, BundleId, WalletBundle, BUNDLE_QR_PREFIX, MAX_BUNDLE_BYTES,
    MAX_ENTRIES, MAX_EXPIRY_SECS, MAX_QR_BYTES,
};
use crate::entry::{WalletError, MAX_HINTS, MAX_NAME_GRAPHEMES};
use crate::store::{read_json, write_json, StoreError, FORMAT_VERSION};

/// File name of the client's replay log inside the directory folder: the
/// bundle IDs this client has already imported.
const IMPORT_LOG_FILE: &str = "import-log.json";

/// Why a bundle import failed.
#[derive(Debug, Error)]
pub enum ImportError {
    #[error("bundle input is {0} bytes, over the {MAX_BUNDLE_BYTES}-byte limit")]
    InputTooLong(usize),
    #[error("bundle QR text is {0} bytes, over the {MAX_QR_BYTES}-byte limit")]
    QrTextTooLong(usize),
    #[error("bundle QR text does not start with the rhYdesk wallet prefix")]
    UnknownPrefix,
    #[error("QR payload is not valid URL-safe base64")]
    InvalidBase64,
    #[error("signed bundle is {0} bytes, too short to hold a signature")]
    PayloadTooShort(usize),
    #[error("unsupported bundle version {0}")]
    UnsupportedVersion(u8),
    #[error("invalid sender public key")]
    InvalidPublicKey,
    #[error("invalid device ID in the bundle")]
    InvalidDeviceId,
    #[error("canonical bundle is truncated")]
    Truncated,
    #[error("canonical bundle has {0} trailing bytes")]
    TrailingBytes(usize),
    #[error("bundle entry name is not valid UTF-8")]
    InvalidName,
    #[error("bundle entry name has {0} visible characters, over the {MAX_NAME_GRAPHEMES} limit")]
    NameTooLong(usize),
    #[error("bundle entry has {0} endpoint hints, over the {MAX_HINTS} limit")]
    TooManyHints(usize),
    #[error("unknown platform byte {0}")]
    InvalidPlatform(u8),
    #[error("bundle entry has an invalid ticket flag {0}")]
    InvalidTicketFlag(u8),
    #[error("invalid endpoint hint")]
    InvalidEndpoint,
    #[error("bundle expires before it is issued")]
    ExpiryBeforeIssue,
    #[error("bundle lifetime is {0} seconds, over the {MAX_EXPIRY_SECS}-second limit")]
    ExpiryTooLong(u64),
    #[error("bundle has {0} entries, over the {MAX_ENTRIES} limit")]
    TooManyEntries(usize),
    #[error("bundle signature is invalid")]
    BadSignature,
    #[error("bundle expired {elapsed_secs} s after issue (limit {expires_in_secs} s)")]
    Expired {
        /// Seconds elapsed since issue on the injected clock.
        elapsed_secs: u64,
        /// The bundle's expiry limit.
        expires_in_secs: u64,
    },
    #[error("bundle {0} was already imported")]
    Replayed(BundleId),
    #[error(transparent)]
    Directory(#[from] ComputersError),
    #[error(transparent)]
    Wallet(#[from] WalletError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What an import did (design section 08): added desktops, desktops already
/// in the client's list, and known device IDs whose key changed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ImportSummary {
    added: usize,
    already_present: usize,
    ready: usize,
    identity_changed: Vec<DeviceId>,
}

impl ImportSummary {
    /// How many desktops were added as Pending.
    pub fn added(&self) -> usize {
        self.added
    }

    /// How many desktops were already in the list and left untouched.
    pub fn already_present(&self) -> usize {
        self.already_present
    }

    /// How many desktops arrived with a pairing ticket (issue #39 step 3):
    /// they are listed ready and Connect works at once, with no host prompt.
    pub fn ready(&self) -> usize {
        self.ready
    }

    /// The device IDs whose public key changed; reported, never overwritten.
    pub fn identity_changed(&self) -> &[DeviceId] {
        &self.identity_changed
    }
}

/// Import a wallet bundle on the client (design section 08).
///
/// The raw bytes are untrusted: the size limit is checked first, then the
/// version, structure and entry limits, then the phone's signature, then the
/// expiry on the injected clock, then the replay log. Every desktop is added
/// to the directory as Pending - never approved, no grant - existing peers
/// are left untouched, and a known device ID with a new key is reported as
/// IdentityChanged without being overwritten. The bundle ID is recorded so a
/// replay of the same bundle is refused.
pub fn import(
    raw: &[u8],
    computers: &mut Computers,
    clock: &dyn Clock,
) -> Result<ImportSummary, ImportError> {
    let bundle = parse_bundle(raw)?;
    verify_signature(&bundle)?;
    check_expiry(&bundle, clock)?;

    let mut log = ImportLog::open(computers)?;
    if log.contains(bundle.bundle_id()) {
        return Err(ImportError::Replayed(*bundle.bundle_id()));
    }

    let mut summary = ImportSummary::default();
    for (index, entry) in bundle.entries().iter().enumerate() {
        // Issue #39 step 3: an entry that carries the phone's ticket for its
        // host is stored with the ticket, so the client connects with it and
        // the host lets it in on the grant the ticket's own use issued.
        let ticket = bundle.tickets().get(index).cloned().flatten();
        let existing = computers.get(entry.device_id()).cloned();
        match existing {
            None => {
                // A wallet bundle carries the public card only (names and
                // public fingerprints), so an imported desktop has no pinned
                // static key yet: it must be paired by invitation before a
                // session can pin its host.
                computers.add(PeerRecord::new(
                    *entry.device_id(),
                    *entry.public_key(),
                    [0u8; 32],
                    entry.display_name(),
                    entry.display_name(),
                    entry.platform(),
                ))?;
                summary.added += 1;
                if ticket.is_some() {
                    summary.ready += 1;
                }
            }
            Some(record) if record.public_key() == entry.public_key() => {
                summary.already_present += 1;
                if ticket.is_some() {
                    summary.ready += 1;
                }
            }
            Some(_) => match computers.update_public_key(entry.device_id(), *entry.public_key()) {
                Err(ComputersError::IdentityChanged(device_id)) => {
                    summary.identity_changed.push(device_id);
                }
                Err(error) => return Err(ImportError::Directory(error)),
                Ok(()) => {}
            },
        }
        if let Some(ticket) = ticket {
            computers.set_ticket(entry.device_id(), ticket)?;
        }
    }
    log.record(bundle.bundle_id())?;
    Ok(summary)
}

/// Import a wallet bundle from its QR text: the 1 KiB limit is checked before
/// any decoding, then the prefix and base64, and the payload goes through the
/// same checks as [`import`].
pub fn import_qr_text(
    text: &str,
    computers: &mut Computers,
    clock: &dyn Clock,
) -> Result<ImportSummary, ImportError> {
    if text.len() > MAX_QR_BYTES {
        return Err(ImportError::QrTextTooLong(text.len()));
    }
    let body = text
        .strip_prefix(BUNDLE_QR_PREFIX)
        .ok_or(ImportError::UnknownPrefix)?;
    let raw = Base64UrlUnpadded::decode_vec(body).map_err(|_| ImportError::InvalidBase64)?;
    import(&raw, computers, clock)
}

/// Expiry runs on the injected clock; a clock that moved backwards (issue in
/// the future) reads as expired.
fn check_expiry(bundle: &WalletBundle, clock: &dyn Clock) -> Result<(), ImportError> {
    let now = clock.now_unix_secs();
    let expires_in = bundle.expires_secs().wrapping_sub(bundle.issued_secs());
    let elapsed = now.wrapping_sub(bundle.issued_secs());
    if elapsed > expires_in {
        return Err(ImportError::Expired {
            elapsed_secs: elapsed,
            expires_in_secs: expires_in,
        });
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct ImportLogFile {
    version: u32,
    bundle_ids: Vec<BundleId>,
}

/// The client's replay log: bundle IDs already imported, persisted next to
/// the computer list with a version field, written atomically with mode 0600.
struct ImportLog {
    path: PathBuf,
    ids: Vec<BundleId>,
}

impl ImportLog {
    fn open(computers: &Computers) -> Result<Self, ImportError> {
        let path = log_path(computers);
        let file = read_json::<ImportLogFile>(&path)?;
        let ids = match file {
            Some(file) => {
                if file.version != FORMAT_VERSION {
                    return Err(StoreError::UnsupportedVersion(file.version).into());
                }
                file.bundle_ids
            }
            None => Vec::new(),
        };
        Ok(Self { path, ids })
    }

    fn contains(&self, id: &BundleId) -> bool {
        self.ids.contains(id)
    }

    fn record(&mut self, id: &BundleId) -> Result<(), ImportError> {
        self.ids.push(*id);
        let file = ImportLogFile {
            version: FORMAT_VERSION,
            bundle_ids: self.ids.clone(),
        };
        write_json(&self.path, &file)?;
        Ok(())
    }
}

fn log_path(computers: &Computers) -> PathBuf {
    let path = computers.path();
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    directory.join(IMPORT_LOG_FILE)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::path::Path;
    use std::sync::Arc;

    use rhydesk_directory::{Access, FixedClock, Platform};
    use rhydesk_identity::Identity;
    use rhydesk_invite::{
        EndpointHint, FakeClock, Invitation, InvitationBook, IssueSpec, Mode, Permissions,
        STATIC_KEY_LEN,
    };

    use super::*;
    use crate::bundle::{BundleError, Selection};
    use crate::wallet::Wallet;

    const HOST_STATIC_KEY: [u8; STATIC_KEY_LEN] = [7u8; STATIC_KEY_LEN];

    /// `count` ticketless slots, for bundles built without tickets.
    fn no_tickets(count: usize) -> Vec<Option<Vec<u8>>> {
        (0..count).map(|_| None).collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-wallet-import-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn one_hint() -> Vec<EndpointHint> {
        vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)]
    }

    fn issue_invitation(display_name: &str) -> (Identity, Invitation) {
        let host = Identity::generate();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let spec = IssueSpec {
            mode: Mode::Quick,
            display_name: display_name.to_string(),
            hints: one_hint(),
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
            mesh_invite: None,
        };
        let invitation = book.issue(&host, &HOST_STATIC_KEY, &clock, &spec).unwrap();
        (host, invitation)
    }

    fn hex(bytes: &[u8; 32]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A wallet holding one desktop ("Studio PC").
    fn wallet_with_one_desktop(dir: &Path) -> (Wallet, Identity) {
        let mut wallet = Wallet::open(dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC");
        wallet.add_from_invitation(&invitation).unwrap();
        (wallet, host)
    }

    #[test]
    fn an_imported_entry_with_a_ticket_is_ready_and_carries_the_ticket() {
        // Issue #39 step 3: the phone passed its ticket on with the card; the
        // client stores it and counts the desktop as ready, so Connect works
        // at once with no host prompt.
        use rhydesk_directory::{ScopeFlag, ScopeFlags, Ticket, TicketId};

        let dir = temp_dir("ready-import");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let mut id_bytes = [0u8; 16];
        id_bytes[0] = 7;
        let ticket = Ticket::issue(
            TicketId::from_bytes(id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            None,
            0,
            None,
        );
        let bundle = wallet
            .bundle(
                Selection::All,
                vec![Some(ticket.signed_bytes().to_vec())],
                &phone,
                &*clock,
            )
            .unwrap();

        let summary = import(bundle.signed_bytes(), &mut computers, &*clock).unwrap();
        assert_eq!(summary.added(), 1);
        assert_eq!(summary.ready(), 1);

        let record = computers
            .get(host.device_id())
            .expect("the desktop is in the list");
        assert_eq!(record.ticket(), Some(ticket.signed_bytes()));
        cleanup(&dir);
    }

    #[test]
    fn tampered_bundle_is_rejected() {
        let dir = temp_dir("tampered");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, _host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();

        // A flipped byte inside the signed contents fails the signature.
        // Canonical layout: 1 version + 16 bundle ID + 32 sender key + 8
        // issued + 8 expires + 2 entry count + 32 device ID + 32 public key
        // + 2 name length, so offset 135 is inside the 9-byte name
        // "Studio PC".
        let mut tampered = bundle.signed_bytes().to_vec();
        tampered[135] ^= 0x01;
        assert!(matches!(
            import(&tampered, &mut computers, &*clock),
            Err(ImportError::BadSignature)
        ));

        // A wrong version is rejected before anything else.
        let mut wrong_version = bundle.signed_bytes().to_vec();
        wrong_version[0] = 9;
        assert!(matches!(
            import(&wrong_version, &mut computers, &*clock),
            Err(ImportError::UnsupportedVersion(9))
        ));

        // Trailing bytes are rejected.
        let mut padded = bundle.signed_bytes().to_vec();
        padded.push(0xff);
        assert!(matches!(
            import(&padded, &mut computers, &*clock),
            Err(ImportError::TrailingBytes(1))
        ));

        cleanup(&dir);
    }

    #[test]
    fn bundle_expires_at_301_seconds() {
        let dir = temp_dir("expired");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, _host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(1000));
        let phone = Identity::generate();

        // Issued at 1000, expires at 1300: import at 1300 is valid.
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        let raw = bundle.signed_bytes().to_vec();
        clock.set(1300);
        let summary = import(&raw, &mut computers, &*clock).unwrap();
        assert_eq!(summary.added(), 1);

        // One second later the same bundle would be expired (fresh bundle,
        // fresh random ID, issued at 1000 again).
        clock.set(1000);
        let bundle2 = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        clock.set(1301);
        assert!(matches!(
            import(bundle2.signed_bytes(), &mut computers, &*clock),
            Err(ImportError::Expired {
                elapsed_secs: 301,
                expires_in_secs: 300,
            })
        ));

        cleanup(&dir);
    }

    #[test]
    fn replayed_bundle_id_is_rejected() {
        let dir = temp_dir("replay");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, _host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        let raw = bundle.signed_bytes().to_vec();

        let summary = import(&raw, &mut computers, &*clock).unwrap();
        assert_eq!(summary.added(), 1);

        // The same bundle again: refused as a replay.
        assert!(matches!(
            import(&raw, &mut computers, &*clock),
            Err(ImportError::Replayed(_))
        ));

        // The log is persisted: a reopened directory still refuses it.
        let mut reopened =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        assert!(matches!(
            import(&raw, &mut reopened, &*clock),
            Err(ImportError::Replayed(_))
        ));

        cleanup(&dir);
    }

    #[test]
    fn imported_peers_are_pending_with_no_grant() {
        let dir = temp_dir("pending");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();

        import(bundle.signed_bytes(), &mut computers, &*clock).unwrap();

        let record = computers.get(host.device_id()).unwrap();
        assert_eq!(record.alias(), "Studio PC");
        // Pending means no confirmed grant: no grant reference, and the
        // access list never gained an entry.
        assert_eq!(record.grant_ref(), None);
        let access = Access::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        assert!(access.list().is_empty());
        assert!(access.authorize(host.device_id()).is_err());

        cleanup(&dir);
    }

    #[test]
    fn existing_peers_are_left_untouched() {
        let dir = temp_dir("existing");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();

        // The client already knows this desktop under its own alias.
        computers
            .add(PeerRecord::new(
                *host.device_id(),
                *host.public_key().as_bytes(),
                [9u8; 32],
                "My Alias",
                "old name",
                Platform::Linux,
            ))
            .unwrap();
        computers
            .add_route(host.device_id(), "10.0.0.5:21118")
            .unwrap();

        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        let summary = import(bundle.signed_bytes(), &mut computers, &*clock).unwrap();

        assert_eq!(summary.added(), 0);
        assert_eq!(summary.already_present(), 1);
        assert!(summary.identity_changed().is_empty());

        // The existing record is untouched: alias, advertised name, routes.
        let record = computers.get(host.device_id()).unwrap();
        assert_eq!(record.alias(), "My Alias");
        assert_eq!(record.advertised_name(), "old name");
        assert_eq!(record.routes().to_vec(), vec!["10.0.0.5:21118".to_string()]);
        assert!(!record.is_identity_changed());

        cleanup(&dir);
    }

    #[test]
    fn changed_key_reports_identity_changed_and_is_not_overwritten() {
        let dir = temp_dir("changed-key");
        let stored = Identity::generate(); // the key the client holds
        let changed = Identity::generate(); // the key the bundle brings
        let device_id = DeviceId::from_public_key(stored.public_key().as_bytes());

        // A wallet card claiming the stored device ID but the changed key:
        // hand-crafted, exactly the "known device ID, new key" case.
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let card = serde_json::json!({
            "device_id": device_id.to_string(),
            "public_key": hex(changed.public_key().as_bytes()),
            "display_name": "Studio PC",
            "platform": "unknown",
            "hints": [],
        });
        let file = serde_json::json!({
            "version": crate::store::FORMAT_VERSION,
            "entries": [card],
        });
        std::fs::write(
            wallet_dir.join("wallet.json"),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
        let wallet = Wallet::open(&wallet_dir).unwrap();

        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        computers
            .add(PeerRecord::new(
                device_id,
                *stored.public_key().as_bytes(),
                [9u8; 32],
                "Studio",
                "Studio",
                Platform::Linux,
            ))
            .unwrap();

        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        let summary = import(bundle.signed_bytes(), &mut computers, &*clock).unwrap();

        assert_eq!(summary.added(), 0);
        assert_eq!(summary.already_present(), 0);
        assert_eq!(summary.identity_changed().to_vec(), vec![device_id]);

        // The stored key is not overwritten; the record is flagged instead.
        let record = computers.get(&device_id).unwrap();
        assert_eq!(record.public_key(), stored.public_key().as_bytes());
        assert!(record.is_identity_changed());

        cleanup(&dir);
    }

    #[test]
    fn oversize_import_input_is_rejected_before_parsing() {
        let dir = temp_dir("oversize");
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));

        let too_big = vec![0u8; MAX_BUNDLE_BYTES + 1];
        assert!(matches!(
            import(&too_big, &mut computers, &*clock),
            Err(ImportError::InputTooLong(_))
        ));

        let long_qr = format!("{BUNDLE_QR_PREFIX}{}", "A".repeat(MAX_QR_BYTES));
        assert!(matches!(
            import_qr_text(&long_qr, &mut computers, &*clock),
            Err(ImportError::QrTextTooLong(_))
        ));
        assert!(matches!(
            import_qr_text("RHYDW2:AA", &mut computers, &*clock),
            Err(ImportError::UnknownPrefix)
        ));
        assert!(matches!(
            import_qr_text(&format!("{BUNDLE_QR_PREFIX}!!!!"), &mut computers, &*clock),
            Err(ImportError::InvalidBase64)
        ));

        cleanup(&dir);
    }

    #[test]
    fn sending_257_entries_is_rejected() {
        let dir = temp_dir("send257");
        let mut wallet = Wallet::open(&dir).unwrap();
        for i in 0..=MAX_ENTRIES {
            let (_host, invitation) = issue_invitation(&format!("PC {i}"));
            wallet.add_from_invitation(&invitation).unwrap();
        }
        let phone = Identity::generate();
        let clock = FixedClock::new(0);
        assert!(matches!(
            wallet.bundle(Selection::All, no_tickets(257), &phone, &clock),
            Err(BundleError::TooManyEntries(257))
        ));
        cleanup(&dir);
    }

    #[test]
    fn importing_a_bundle_that_claims_257_entries_is_rejected() {
        let dir = temp_dir("import257");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, _host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let bundle = wallet
            .bundle(
                Selection::All,
                no_tickets(1),
                &Identity::generate(),
                &*clock,
            )
            .unwrap();

        // The entry count is the big-endian u16 after 1 version + 16 bundle ID + 32 sender key
        // + 8 issued + 8 expires = offset 65; it is checked before any entry is read.
        let mut forged = bundle.signed_bytes().to_vec();
        forged[65..67].copy_from_slice(&257u16.to_be_bytes());
        assert!(matches!(
            import(&forged, &mut computers, &*clock),
            Err(ImportError::TooManyEntries(257))
        ));
        cleanup(&dir);
    }

    #[test]
    fn import_round_trips_from_qr_text() {
        let dir = temp_dir("qr-round-trip");
        let wallet_dir = dir.join("wallet");
        std::fs::create_dir_all(&wallet_dir).unwrap();
        let (wallet, host) = wallet_with_one_desktop(&wallet_dir);
        let computers_dir = dir.join("computers");
        std::fs::create_dir_all(&computers_dir).unwrap();
        let mut computers =
            Computers::open_with(&computers_dir, Arc::new(FixedClock::new(0))).unwrap();
        let clock = Arc::new(FixedClock::new(0));
        let phone = Identity::generate();
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();

        let text = bundle.qr_text().expect("a one-entry bundle fits in one QR");
        let summary = import_qr_text(&text, &mut computers, &*clock).unwrap();
        assert_eq!(summary.added(), 1);
        assert!(computers.get(host.device_id()).is_some());

        cleanup(&dir);
    }
}
