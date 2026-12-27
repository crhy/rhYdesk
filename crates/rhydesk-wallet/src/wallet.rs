use std::path::PathBuf;

use rand_core::{OsRng, RngCore};
use rhydesk_directory::{Clock, Platform};
use rhydesk_identity::{DeviceId, Identity};
use rhydesk_invite::Invitation;
use serde::{Deserialize, Serialize};

use crate::bundle::{
    BundleError, BundleId, Selection, WalletBundle, BUNDLE_ID_LEN, MAX_EXPIRY_SECS,
};
use crate::entry::{Hint, WalletEntry, WalletError};
use crate::store::{read_json, write_json, StoreError, FORMAT_VERSION};

/// File name of the persisted wallet inside its folder.
const WALLET_FILE: &str = "wallet.json";

#[derive(Serialize, Deserialize)]
struct WalletFile {
    version: u32,
    entries: Vec<WalletEntry>,
}

/// The phone's wallet of remote desktops (design section 08): public cards
/// only, persisted as JSON with a version field, written atomically with mode
/// 0600. A lost phone reveals names and addresses only; it cannot open
/// anything, because every new client still needs the host's approval.
pub struct Wallet {
    directory: PathBuf,
    entries: Vec<WalletEntry>,
}

impl Wallet {
    /// Open (or create) the wallet stored in `directory`. A missing file is
    /// an empty wallet; corrupt or wrong-version files are errors - nothing
    /// is silently reset.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, WalletError> {
        let directory = directory.into();
        let path = directory.join(WALLET_FILE);
        let file = read_json::<WalletFile>(&path)?;
        let entries = match file {
            Some(file) => {
                if file.version != FORMAT_VERSION {
                    return Err(StoreError::UnsupportedVersion(file.version).into());
                }
                file.entries
            }
            None => Vec::new(),
        };
        Ok(Self { directory, entries })
    }

    /// Path of the persisted file.
    pub fn path(&self) -> PathBuf {
        self.directory.join(WALLET_FILE)
    }

    /// Add a desktop from a decoded invitation, keeping only its public card
    /// (device ID, public key, display name, endpoint hints); the
    /// invitation's pairing secret is never read, stored or copied. The
    /// platform is Unknown: an invitation never proves a platform.
    ///
    /// The same device ID with a different public key is refused with
    /// [`WalletError::IdentityChanged`]; the old card is never overwritten.
    /// The same device ID with the same key refreshes the card.
    pub fn add_from_invitation(&mut self, invitation: &Invitation) -> Result<(), WalletError> {
        let public_key = *invitation.host_public_key().as_bytes();
        let device_id = DeviceId::from_public_key(&public_key);
        let hints: Vec<Hint> = invitation.hints().iter().map(Hint::from).collect();
        let entry = WalletEntry::new_with_static_key(
            device_id,
            public_key,
            *invitation.host_static_key(),
            invitation.display_name(),
            Platform::Unknown,
            hints,
        )?;
        match self
            .entries
            .iter()
            .position(|existing| *existing.device_id() == device_id)
        {
            Some(index) if self.entries[index].public_key() != &public_key => {
                return Err(WalletError::IdentityChanged(device_id));
            }
            Some(index) => self.entries[index] = entry,
            None => self.entries.push(entry),
        }
        self.persist()
    }

    /// All entries in insertion order.
    pub fn list(&self) -> Vec<WalletEntry> {
        self.entries.clone()
    }

    /// The device IDs the selection resolves to, in bundle order (issue #39
    /// step 2: the caller issues one ticket per id, in the same order).
    pub fn resolve_ids(&self, selection: &Selection) -> Result<Vec<DeviceId>, BundleError> {
        Ok(selection
            .resolve(&self.entries)?
            .into_iter()
            .map(|entry| *entry.device_id())
            .collect())
    }

    /// Record that the phone claimed this host's invitation (issue #39 step
    /// 1): a paired entry is one the phone proved against, so a send carries
    /// a ticket for it. An unknown device ID is [`WalletError::NotFound`].
    pub fn mark_paired(&mut self, device_id: &DeviceId) -> Result<(), WalletError> {
        let entry = self.find_mut(device_id)?;
        entry.set_paired(true);
        self.persist()
    }

    /// Rename an entry. Only the display name changes: the device ID, the
    /// public key, the static key, the platform and the hints stay untouched.
    pub fn rename(&mut self, device_id: &DeviceId, candidate: &str) -> Result<(), WalletError> {
        let entry = self.find_mut(device_id)?;
        let renamed = WalletEntry::new_with_static_key(
            *entry.device_id(),
            *entry.public_key(),
            *entry.static_key(),
            candidate,
            entry.platform(),
            entry.hints().to_vec(),
        )?;
        *entry = renamed;
        self.persist()
    }

    /// Remove an entry. An unknown device ID is [`WalletError::NotFound`].
    pub fn remove(&mut self, device_id: &DeviceId) -> Result<(), WalletError> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.device_id() == device_id)
            .ok_or(WalletError::NotFound(*device_id))?;
        self.entries.remove(index);
        self.persist()
    }

    /// Wipe the wallet: every entry is gone and the file is emptied (it keeps
    /// its version field and an empty entry list).
    pub fn wipe(&mut self) -> Result<(), WalletError> {
        self.entries.clear();
        self.persist()
    }

    /// Build a signed bundle for the phone's identity (design section 08):
    /// the selected public cards, a random bundle ID, an issue time on the
    /// injected clock and an expiry of at most 300 seconds, signed with the
    /// phone's own identity key. `tickets` is parallel to the resolved
    /// entries: the pairing ticket for each host the phone is paired with
    /// (issue #39 step 2), `None` for the rest. The bundle's own five-minute
    /// limit stays for the bundle; the ticket's limit is the ticket's.
    pub fn bundle(
        &self,
        selection: Selection,
        tickets: Vec<Option<Vec<u8>>>,
        phone_identity: &Identity,
        clock: &dyn Clock,
    ) -> Result<WalletBundle, BundleError> {
        let mut id_bytes = [0u8; BUNDLE_ID_LEN];
        OsRng.fill_bytes(&mut id_bytes);
        let issued_secs = clock.now_unix_secs();
        let expires_secs = issued_secs.saturating_add(MAX_EXPIRY_SECS);
        let entries: Vec<WalletEntry> = selection
            .resolve(&self.entries)?
            .into_iter()
            .cloned()
            .collect();
        WalletBundle::new(
            BundleId::from_bytes(id_bytes),
            *phone_identity.public_key().as_bytes(),
            issued_secs,
            expires_secs,
            entries,
            tickets,
            phone_identity,
        )
    }

    fn find_mut(&mut self, device_id: &DeviceId) -> Result<&mut WalletEntry, WalletError> {
        self.entries
            .iter_mut()
            .find(|entry| entry.device_id() == device_id)
            .ok_or(WalletError::NotFound(*device_id))
    }

    fn persist(&mut self) -> Result<(), WalletError> {
        let file = WalletFile {
            version: FORMAT_VERSION,
            entries: self.entries.clone(),
        };
        write_json(&self.path(), &file).map_err(WalletError::Store)
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::path::Path;
    use std::sync::Arc;

    use rhydesk_directory::FixedClock;
    use rhydesk_invite::{
        EndpointHint, FakeClock, InvitationBook, IssueSpec, Mode, Permissions, STATIC_KEY_LEN,
    };

    use super::*;
    use crate::bundle::{Selection, MAX_QR_BYTES};

    const HOST_STATIC_KEY: [u8; STATIC_KEY_LEN] = [7u8; STATIC_KEY_LEN];

    /// `count` ticketless slots, for bundles built without tickets.
    fn no_tickets(count: usize) -> Vec<Option<Vec<u8>>> {
        (0..count).map(|_| None).collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-wallet-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Issue a fresh invitation from a fresh host identity.
    fn issue_invitation(display_name: &str, hints: Vec<EndpointHint>) -> (Identity, Invitation) {
        let host = Identity::generate();
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let spec = IssueSpec {
            mode: Mode::Quick,
            display_name: display_name.to_string(),
            hints,
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
            mesh_invite: None,
        };
        let invitation = book.issue(&host, &HOST_STATIC_KEY, &clock, &spec).unwrap();
        (host, invitation)
    }

    fn one_hint() -> Vec<EndpointHint> {
        vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)]
    }

    #[test]
    fn add_from_invitation_keeps_only_the_public_card_and_drops_the_pairing_secret() {
        let dir = temp_dir("public-card");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();

        let entries = wallet.list();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.device_id(), host.device_id());
        assert_eq!(entry.public_key(), host.public_key().as_bytes());
        assert_eq!(entry.display_name(), "Studio PC");
        assert_eq!(entry.platform(), Platform::Unknown);
        assert_eq!(entry.hints().len(), 1);
        // Issue #39: the card carries the host's Noise static key too, so a
        // session pinning it needs no invitation.
        assert_eq!(entry.static_key(), invitation.host_static_key());

        // The pairing secret bytes never appear in the persisted file.
        let secret_hex: String = invitation
            .pairing_secret()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let file_text = std::fs::read_to_string(wallet.path()).unwrap();
        assert!(!file_text.contains(&secret_hex));
        assert!(!file_text.contains(&secret_hex.to_uppercase()));
        cleanup(&dir);
    }

    #[test]
    fn same_device_id_with_a_different_public_key_is_refused_and_never_overwritten() {
        let dir = temp_dir("identity-changed");
        // A stored card whose device ID belongs to host B but whose key is
        // host A's: exactly the "same device ID, different key" situation
        // (a tampered or corrupted wallet file). Hand-craft it.
        let host_a = Identity::generate();
        let host_b = Identity::generate();
        let card = serde_json::json!({
            "device_id": host_b.device_id().to_string(),
            "public_key": hex(host_a.public_key().as_bytes()),
            "display_name": "Studio PC",
            "platform": "unknown",
            "hints": [],
        });
        let file = serde_json::json!({
            "version": FORMAT_VERSION,
            "entries": [card],
        });
        std::fs::write(dir.join(WALLET_FILE), serde_json::to_string(&file).unwrap()).unwrap();

        let mut wallet = Wallet::open(&dir).unwrap();
        assert_eq!(wallet.list().len(), 1);

        // Host B invites: same device ID as the stored card, different key.
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let invitation_b = book
            .issue(
                &host_b,
                &HOST_STATIC_KEY,
                &clock,
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: "Road Laptop".to_string(),
                    hints: one_hint(),
                    expires_in_secs: 300,
                    permissions: Permissions::VIEW,
                    mesh_invite: None,
                },
            )
            .unwrap();
        assert!(matches!(
            wallet.add_from_invitation(&invitation_b),
            Err(WalletError::IdentityChanged(_))
        ));

        // The old card is untouched.
        let entries = wallet.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].device_id(), host_b.device_id());
        assert_eq!(entries[0].public_key(), host_a.public_key().as_bytes());
        assert_eq!(entries[0].display_name(), "Studio PC");
        cleanup(&dir);
    }

    fn hex(bytes: &[u8; 32]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn same_device_id_with_the_same_public_key_refreshes_the_card() {
        let dir = temp_dir("refresh");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();
        wallet.rename(host.device_id(), "Studio Renamed").unwrap();

        // The same host re-invites with a new display name: the card refreshes.
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let refreshed = book
            .issue(
                &host,
                &HOST_STATIC_KEY,
                &clock,
                &IssueSpec {
                    mode: Mode::Quick,
                    display_name: "Studio PC".to_string(),
                    hints: one_hint(),
                    expires_in_secs: 300,
                    permissions: Permissions::VIEW,
                    mesh_invite: None,
                },
            )
            .unwrap();
        wallet.add_from_invitation(&refreshed).unwrap();

        let entries = wallet.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display_name(), "Studio PC");
        assert_eq!(entries[0].device_id(), host.device_id());
        cleanup(&dir);
    }

    #[test]
    fn rename_changes_only_the_name() {
        let dir = temp_dir("rename");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();

        wallet.rename(host.device_id(), "  Workstation  ").unwrap();
        let entry = wallet.list().into_iter().next().unwrap();
        assert_eq!(entry.display_name(), "Workstation");
        assert_eq!(entry.device_id(), host.device_id());
        assert_eq!(entry.public_key(), host.public_key().as_bytes());
        assert_eq!(entry.platform(), Platform::Unknown);
        assert_eq!(
            entry.hints().to_vec(),
            vec![Hint::new(IpAddr::from([192, 168, 1, 20]), 21000)]
        );

        // Invalid names are rejected and leave the entry untouched.
        assert!(wallet.rename(host.device_id(), "").is_err());
        assert_eq!(wallet.list()[0].display_name(), "Workstation");
        cleanup(&dir);
    }

    #[test]
    fn remove_deletes_the_entry_and_unknown_ids_are_not_found() {
        let dir = temp_dir("remove");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();

        wallet.remove(host.device_id()).unwrap();
        assert!(wallet.list().is_empty());
        assert!(matches!(
            wallet.remove(host.device_id()),
            Err(WalletError::NotFound(_))
        ));

        let reloaded = Wallet::open(&dir).unwrap();
        assert!(reloaded.list().is_empty());
        cleanup(&dir);
    }

    #[test]
    fn wipe_empties_the_file() {
        let dir = temp_dir("wipe");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (_host_a, invitation_a) = issue_invitation("Studio PC", one_hint());
        let (_host_b, invitation_b) = issue_invitation("Road Laptop", one_hint());
        wallet.add_from_invitation(&invitation_a).unwrap();
        wallet.add_from_invitation(&invitation_b).unwrap();
        assert_eq!(wallet.list().len(), 2);

        wallet.wipe().unwrap();
        assert!(wallet.list().is_empty());

        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(wallet.path()).unwrap()).unwrap();
        assert_eq!(file["version"], serde_json::json!(FORMAT_VERSION));
        assert_eq!(file["entries"].as_array().unwrap().len(), 0);

        let reloaded = Wallet::open(&dir).unwrap();
        assert!(reloaded.list().is_empty());
        cleanup(&dir);
    }

    #[test]
    fn wallet_persists_atomically_with_mode_0600_and_a_version_field() {
        let dir = temp_dir("persist");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();

        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(wallet.path()).unwrap()).unwrap();
        assert_eq!(json["version"], serde_json::json!(FORMAT_VERSION));
        assert_eq!(json["entries"].as_array().unwrap().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(wallet.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // No temp files are left behind.
        let files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec!["wallet.json".to_string()]);

        let reloaded = Wallet::open(&dir).unwrap();
        assert_eq!(reloaded.list(), wallet.list());
        assert_eq!(reloaded.list()[0].device_id(), host.device_id());
        cleanup(&dir);
    }

    #[test]
    fn a_version_2_bundle_carries_the_ticket_of_each_paired_entry() {
        use rhydesk_directory::{ScopeFlag, ScopeFlags, Ticket, TicketId};

        let dir = temp_dir("bundle-tickets");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();
        wallet.mark_paired(host.device_id()).unwrap();
        assert!(wallet.list()[0].is_paired());

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(1000));
        let mut id_bytes = [0u8; 16];
        id_bytes[0] = 42;
        let ticket = Ticket::issue(
            TicketId::from_bytes(id_bytes),
            &phone,
            *host.device_id(),
            ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            None,
            1000,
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

        // The bundle's own limit stays five minutes; the ticket's limit is
        // the ticket's: a full day, not the bundle's window.
        assert_eq!(bundle.version(), 2);
        assert_eq!(bundle.expires_secs(), 1300);
        let stored = bundle
            .tickets()
            .first()
            .and_then(|ticket| ticket.as_ref())
            .expect("the paired entry carries its ticket");
        let parsed = Ticket::parse(stored).expect("the carried ticket parses");
        assert_eq!(parsed.host_device_id(), *host.device_id());
        assert_eq!(parsed.expires_secs(), 1000 + 86_400);
        cleanup(&dir);
    }

    #[test]
    fn send_one_sends_only_the_selected_entry() {
        let dir = temp_dir("send-one");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host_a, invitation_a) = issue_invitation("Studio PC", one_hint());
        let (_host_b, invitation_b) = issue_invitation("Road Laptop", one_hint());
        wallet.add_from_invitation(&invitation_a).unwrap();
        wallet.add_from_invitation(&invitation_b).unwrap();

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(1000));
        let bundle = wallet
            .bundle(
                Selection::One(*host_a.device_id()),
                no_tickets(1),
                &phone,
                &*clock,
            )
            .unwrap();

        assert_eq!(bundle.entries().len(), 1);
        assert_eq!(bundle.entries()[0].device_id(), host_a.device_id());
        assert_eq!(bundle.issued_secs(), 1000);
        assert_eq!(bundle.expires_secs(), 1300);
        cleanup(&dir);
    }

    #[test]
    fn send_some_sends_the_selected_entries() {
        let dir = temp_dir("send-some");
        let mut wallet = Wallet::open(&dir).unwrap();
        let hosts: Vec<(Identity, Invitation)> = (0..3)
            .map(|i| issue_invitation(&format!("Desk {i}"), one_hint()))
            .collect();
        for (_, invitation) in &hosts {
            wallet.add_from_invitation(invitation).unwrap();
        }

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(0));
        let picked = vec![*hosts[2].0.device_id(), *hosts[0].0.device_id()];
        let bundle = wallet
            .bundle(Selection::Some(picked), no_tickets(2), &phone, &*clock)
            .unwrap();

        assert_eq!(bundle.entries().len(), 2);
        assert_eq!(bundle.entries()[0].device_id(), hosts[2].0.device_id());
        assert_eq!(bundle.entries()[1].device_id(), hosts[0].0.device_id());

        // An unknown device ID in the selection is refused.
        let stranger = Identity::generate();
        assert!(matches!(
            wallet.bundle(
                Selection::One(*stranger.device_id()),
                no_tickets(1),
                &phone,
                &*clock,
            ),
            Err(BundleError::NotFound(_))
        ));
        cleanup(&dir);
    }

    #[test]
    fn send_all_sends_every_entry() {
        let dir = temp_dir("send-all");
        let mut wallet = Wallet::open(&dir).unwrap();
        let hosts: Vec<Invitation> = (0..4)
            .map(|i| issue_invitation(&format!("Desk {i}"), one_hint()).1)
            .collect();
        for invitation in &hosts {
            wallet.add_from_invitation(invitation).unwrap();
        }

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(50));
        let bundle = wallet
            .bundle(Selection::All, no_tickets(4), &phone, &*clock)
            .unwrap();
        assert_eq!(bundle.entries().len(), 4);
        assert_eq!(bundle.entries()[0].display_name(), "Desk 0");
        cleanup(&dir);
    }

    #[test]
    fn the_pairing_secret_never_appears_in_the_serialized_wallet_or_bundle() {
        let dir = temp_dir("no-secret");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (host, invitation) = issue_invitation("Studio PC", one_hint());
        let secret_hex: String = invitation
            .pairing_secret()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        wallet.add_from_invitation(&invitation).unwrap();

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(0));
        let bundle = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();

        let wallet_text = std::fs::read_to_string(wallet.path()).unwrap();
        let bundle_hex: String = bundle
            .signed_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        for haystack in [&wallet_text, &bundle_hex] {
            assert!(!haystack.contains(&secret_hex));
            assert!(!haystack.contains(&secret_hex.to_uppercase()));
        }
        assert_eq!(bundle.entries()[0].device_id(), host.device_id());
        cleanup(&dir);
    }

    #[test]
    fn qr_text_exists_only_when_the_bundle_fits_in_one_qr() {
        let dir = temp_dir("qr-fit");
        let mut wallet = Wallet::open(&dir).unwrap();
        let (_host, invitation) = issue_invitation("Studio PC", one_hint());
        wallet.add_from_invitation(&invitation).unwrap();

        let phone = Identity::generate();
        let clock = Arc::new(FixedClock::new(0));
        let small = wallet
            .bundle(Selection::All, no_tickets(1), &phone, &*clock)
            .unwrap();
        let text = small.qr_text().expect("a one-entry bundle fits in one QR");
        assert!(text.starts_with("RHYDW1:"));
        assert!(text.len() <= MAX_QR_BYTES);

        // Twenty fat entries (64-character names, eight hints) exceed one QR
        // but stay within the 64 KiB bundle limit: file/link form only.
        let fat_dir = temp_dir("qr-fat");
        let mut fat_wallet = Wallet::open(&fat_dir).unwrap();
        let long_name = "a".repeat(64);
        let fat_hints: Vec<EndpointHint> = (0..8)
            .map(|i| {
                EndpointHint::new(
                    IpAddr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, i]),
                    21000,
                )
            })
            .collect();
        for _ in 0..20 {
            let (_, invitation) = issue_invitation(&long_name, fat_hints.clone());
            fat_wallet.add_from_invitation(&invitation).unwrap();
        }
        let big = fat_wallet
            .bundle(Selection::All, no_tickets(20), &phone, &*clock)
            .unwrap();
        assert!(big.qr_text().is_none());
        assert!(big.signed_bytes().len() <= 64 * 1024);

        cleanup(&dir);
        cleanup(&fat_dir);
    }
}
