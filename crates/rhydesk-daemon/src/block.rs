//! The host's blocked addresses (issue #40 step 4): the "Block this address"
//! button on the red warning of an unknown visitor.
//!
//! A block lasts [`BLOCK_SECS`]: twenty-four hours, after which the address is
//! welcome again without the owner doing anything. The list is keyed by the
//! address's IP - the port a stranger picked never matters - persisted in the
//! data directory, and checked on every new connection before the hello is
//! read, so a blocked address never gets an ack.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::lock::lock_state;

/// The file the blocked addresses are persisted in, inside the data directory.
const BLOCK_FILE: &str = "blocks.json";

/// How long one block lasts: twenty-four hours (issue #40 step 4).
pub const BLOCK_SECS: u64 = 24 * 60 * 60;

/// One blocked address and when it stops being blocked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    /// The address's IP as the host saw it.
    pub address: String,
    /// When the block ends, unix seconds (the hub's clock).
    pub until: u64,
}

/// The persisted shape of the block list.
#[derive(Default, Serialize, Deserialize)]
struct BlockFile {
    entries: Vec<Block>,
}

/// The blocked addresses, checked on every new connection.
#[derive(Default)]
pub struct BlockList {
    inner: Mutex<BlockFile>,
    path: PathBuf,
}

impl BlockList {
    /// Open the list in `data_dir`, reading the persisted one when it is there
    /// and well-formed. A missing or corrupt file starts empty.
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(BLOCK_FILE);
        let inner = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BlockFile>(&bytes).ok())
            .unwrap_or_default();
        Self {
            inner: Mutex::new(inner),
            path,
        }
    }

    /// Block `ip` until `now + BLOCK_SECS`, replacing any earlier block of the
    /// same address, and persist the list.
    pub fn block(&self, ip: &str, now: u64) {
        let mut file = lock_state(&self.inner, "block list");
        file.entries.retain(|entry| entry.address != ip);
        file.entries.push(Block {
            address: ip.to_string(),
            until: now + BLOCK_SECS,
        });
        drop(file);
        self.save();
    }

    /// Whether `ip` is blocked now: a block that has run out is dropped, so the
    /// address is welcome again without the owner doing anything.
    pub fn is_blocked(&self, ip: &str, now: u64) -> bool {
        let mut file = lock_state(&self.inner, "block list");
        let blocked = file
            .entries
            .iter()
            .any(|entry| entry.address == ip && entry.until > now);
        if blocked {
            return true;
        }
        let before = file.entries.len();
        file.entries.retain(|entry| entry.until > now);
        if file.entries.len() != before {
            drop(file);
            self.save();
        }
        false
    }

    /// Persist the list, best effort: a failed write never breaks a session.
    fn save(&self) {
        let file = lock_state(&self.inner, "block list");
        if let Ok(bytes) = serde_json::to_vec(&*file) {
            let _ = std::fs::write(&self.path, bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    /// Issue #40 step 4: "Block this address" blocks the address's IP for
    /// twenty-four hours; the port a stranger picked never matters.
    #[test]
    fn blocking_an_address_blocks_its_ip_for_twenty_four_hours() {
        let dir = testutil::temp_dir("block");
        let list = BlockList::open(&dir);
        assert!(!list.is_blocked("203.0.113.9", 1_000));
        list.block("203.0.113.9", 1_000);
        assert!(
            list.is_blocked("203.0.113.9", 1_000 + BLOCK_SECS - 1),
            "the block holds for the whole day"
        );
        assert!(
            !list.is_blocked("203.0.113.9", 1_000 + BLOCK_SECS),
            "the block ends after twenty-four hours"
        );
        assert!(
            !list.is_blocked("198.51.100.4", 1_000),
            "another address is untouched"
        );
        testutil::cleanup(&dir);
    }

    /// Issue #40 step 4: the list survives a restart - the block is in the data
    /// directory, not in the running daemon.
    #[test]
    fn the_block_list_survives_a_restart() {
        let dir = testutil::temp_dir("block-persist");
        BlockList::open(&dir).block("203.0.113.9", 1_000);
        let reopened = BlockList::open(&dir);
        assert!(reopened.is_blocked("203.0.113.9", 1_001));
        testutil::cleanup(&dir);
    }
}
