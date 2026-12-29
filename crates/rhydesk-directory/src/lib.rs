//! Local directory for rhYdesk (design sections 01 and 06, "Records and recovery").
//!
//! Two independent lists, stored in two JSON files:
//!
//! * [`Computers`] answers "What can I connect to?" - outgoing [`PeerRecord`]s
//!   with local aliases, pins, last good routes and the verified platform.
//! * [`Access`] answers "Who can connect here?" - inbound [`Grant`]s with
//!   issuer, subject, scope flags, expiry and revocation state.
//!
//! Sharing a computer with a peer never grants that peer access: the lists are
//! separate and one list never reads the other. [`GrantStore`] is the single
//! writer of `access.json` and compare-and-swaps on a persisted generation, so
//! concurrent writes keep the newest revocation; its [`GrantStore::revoke`] and
//! [`GrantStore::revoke_all`] take effect immediately, return the device IDs
//! whose sessions must be closed, and make the next [`Access::authorize`] check
//! fail. [`Access::revoke_plan`] and [`Access::revoke_all_plan`] describe
//! exactly what changes so the "Are you sure?" dialog can name the affected
//! clients.
//!
//! An address book export ([`AddressBook`]) carries names and public
//! fingerprints only - never grants or keys that authorize anything - so
//! importing one cannot restore access.
//!
//! Time comes from an injected [`Clock`] ([`SystemClock`] in production,
//! [`FixedClock`] in tests); nothing here sleeps.

mod access;
mod clock;
mod computers;
mod export;
mod grant;
mod grant_store;
mod hex;
mod peer;
mod plan;
mod rename;
mod route;
pub mod store;
pub mod system;
mod ticket;

pub use access::{Access, AccessError};
pub use clock::{Clock, FixedClock, SystemClock};
pub use computers::{Computers, ComputersError};
pub use export::{AddressBook, AddressBookEntry};
pub use grant::{Grant, ScopeFlag, ScopeFlags};
pub use grant_store::{GrantStore, GrantStoreError};
pub use peer::{PeerRecord, Platform, RouteEntry, RouteKind};
pub use plan::{PlannedClient, RevokePlan};
pub use rename::{validate_name, RenameError};
pub use route::{parse_route, ManualRoute, RouteError, MAX_ROUTE_LEN};
pub use system::System;
pub use ticket::{
    MeshTicket, ReplayLog, Ticket, TicketEpoch, TicketError, TicketId, MAX_EXPIRY_SECS,
    MAX_MESH_KEY_BYTES, MAX_MESH_SERVER_BYTES, MAX_TICKET_BYTES, SIGNATURE_LEN, TICKET_EPOCH_FILE,
    TICKET_ID_LEN, TICKET_LOG_FILE, TICKET_VERSION,
};

/// The directory format version written into every persisted file.
pub const FORMAT_VERSION: u32 = store::FORMAT_VERSION;

#[cfg(test)]
pub(crate) mod testutil {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A throwaway directory for one test (tiny JSON files; removed by
    /// `cleanup`).
    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-directory-{name}-{}-{}",
            std::process::id(),
            DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Remove a throwaway directory.
    pub fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }
}
