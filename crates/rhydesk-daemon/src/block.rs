//! The host's blocked addresses and devices (issue #40 step 4): the "Block
//! this address" button on the red warning of an unknown visitor, and the
//! "Block this device" button on a mesh visitor's warning (qr4b step 1).
//!
//! A block lasts [`BLOCK_SECS`]: twenty-four hours, after which the address or
//! device is welcome again without the owner doing anything. The address list
//! is keyed by the address's IP - the port a stranger picked never matters -
//! persisted in the data directory, and checked on every new connection before
//! the hello is read, so a blocked address never gets an ack. A loopback
//! address is never put on the list and never matches it: a mesh visitor
//! arrives as 127.0.0.1 with port 0, and blocking that would lock out every
//! one of rhY's own devices. A mesh visitor is blocked by device ID instead,
//! checked after the handshake proved the key.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::lock::lock_state;

/// The file the blocked addresses and devices are persisted in, inside the
/// data directory.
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

/// One blocked device ID and when it stops being blocked (qr4b step 1): a mesh
/// visitor has no address of its own to block, so the block names the device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceBlock {
    /// The device ID as its display string.
    pub device: String,
    /// When the block ends, unix seconds (the hub's clock).
    pub until: u64,
}

/// The persisted shape of the block list. `devices` defaults to empty, so a
/// block list written before device blocks still loads.
#[derive(Default, Serialize, Deserialize)]
struct BlockFile {
    entries: Vec<Block>,
    #[serde(default)]
    devices: Vec<DeviceBlock>,
}

/// Whether `address` ("ip" or "ip:port") is a loopback address: the mesh
/// sentinel and everything on the host itself, which is never blocked (qr4b
/// step 1). A malformed address is not loopback, so it is blocked normally.
fn is_loopback(address: &str) -> bool {
    address
        .parse::<IpAddr>()
        .or_else(|_| {
            address
                .parse::<std::net::SocketAddr>()
                .map(|addr| addr.ip())
        })
        .is_ok_and(|ip| ip.is_loopback())
}

/// The blocked addresses and devices, checked on every new connection.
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
    /// same address, and persist the list. A loopback address changes nothing
    /// (qr4b step 1): it is never put on the list, so blocking the mesh
    /// sentinel never locks out rhY's own devices.
    pub fn block(&self, ip: &str, now: u64) {
        if is_loopback(ip) {
            return;
        }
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
    /// address is welcome again without the owner doing anything. A loopback
    /// address never matches, even when an old blocks.json holds one (qr4b
    /// step 1).
    pub fn is_blocked(&self, ip: &str, now: u64) -> bool {
        if is_loopback(ip) {
            return false;
        }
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

    /// Block the device ID `device` until `now + BLOCK_SECS`, replacing any
    /// earlier block of the same device, and persist the list (qr4b step 1):
    /// a mesh visitor's block names the device, not the sentinel address.
    pub fn block_device(&self, device: &str, now: u64) {
        let mut file = lock_state(&self.inner, "block list");
        file.devices.retain(|entry| entry.device != device);
        file.devices.push(DeviceBlock {
            device: device.to_string(),
            until: now + BLOCK_SECS,
        });
        drop(file);
        self.save();
    }

    /// Whether the device ID `device` is blocked now, with run-out blocks
    /// dropped (qr4b step 1).
    pub fn is_device_blocked(&self, device: &str, now: u64) -> bool {
        let mut file = lock_state(&self.inner, "block list");
        let blocked = file
            .devices
            .iter()
            .any(|entry| entry.device == device && entry.until > now);
        if blocked {
            return true;
        }
        let before = file.devices.len();
        file.devices.retain(|entry| entry.until > now);
        if file.devices.len() != before {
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

    /// qr4b step 1: a loopback address is never put on the block list and never
    /// matches it - blocking the mesh sentinel (127.0.0.1:0) would lock out
    /// every one of rhY's own devices for twenty-four hours.
    #[test]
    fn a_loopback_address_is_never_blocked_and_never_matches() {
        let dir = testutil::temp_dir("block-loopback");
        let list = BlockList::open(&dir);
        list.block("127.0.0.1:0", 1_000);
        list.block("127.0.0.1", 1_000);
        assert!(!list.is_blocked("127.0.0.1:0", 1_000));
        assert!(!list.is_blocked("127.0.0.1", 1_001));
        // A real address on the same list is blocked, and the persisted list
        // holds nothing loopback: the loopback block changed nothing.
        list.block("203.0.113.9", 1_000);
        let bytes = std::fs::read(dir.join("blocks.json")).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            file["entries"].as_array().unwrap().len(),
            1,
            "only the real address is on the list"
        );
        assert_eq!(
            file["entries"][0]["address"].as_str().unwrap(),
            "203.0.113.9"
        );
        testutil::cleanup(&dir);
    }

    /// qr4b step 1: an old blocks.json that already holds a loopback entry
    /// never matches it either - the rule predates the entry, not the file.
    #[test]
    fn an_old_blocks_json_loopback_entry_never_matches() {
        let dir = testutil::temp_dir("block-old-loopback");
        std::fs::write(
            dir.join("blocks.json"),
            br#"{"entries":[{"address":"127.0.0.1","until":99999999999}],"devices":[]}"#,
        )
        .unwrap();
        let list = BlockList::open(&dir);
        assert!(!list.is_blocked("127.0.0.1", 1_000));
        assert!(!list.is_blocked("127.0.0.1:0", 1_000));
        testutil::cleanup(&dir);
    }

    /// qr4b step 1: a mesh visitor is blocked by device ID instead of address:
    /// the block lasts twenty-four hours and survives a restart.
    #[test]
    fn a_blocked_device_is_refused_for_twenty_four_hours_and_survives_a_restart() {
        let dir = testutil::temp_dir("block-device");
        let list = BlockList::open(&dir);
        assert!(!list.is_device_blocked("AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA", 1_000));
        list.block_device("AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA", 1_000);
        assert!(
            list.is_device_blocked(
                "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA",
                1_000 + BLOCK_SECS - 1
            ),
            "the device block holds for the whole day"
        );
        assert!(
            !list.is_device_blocked("BBBB-BBBB-BBBB-BBBB-BBBB-BBBB-BBBB-BBBB", 1_000),
            "another device is untouched"
        );
        let reopened = BlockList::open(&dir);
        assert!(
            reopened.is_device_blocked("AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA", 1_001),
            "the device block survives a restart"
        );
        // The block ends after twenty-four hours: a device blocked at 1_000 is
        // welcome again at 1_000 + BLOCK_SECS.
        list.block_device("CCCC-CCCC-CCCC-CCCC-CCCC-CCCC-CCCC-CCCC", 1_000);
        assert!(
            !list.is_device_blocked(
                "CCCC-CCCC-CCCC-CCCC-CCCC-CCCC-CCCC-CCCC",
                1_000 + BLOCK_SECS
            ),
            "the device block ends after twenty-four hours"
        );
        testutil::cleanup(&dir);
    }
}
