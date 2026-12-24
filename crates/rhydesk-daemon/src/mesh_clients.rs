//! The mesh bookkeeping a revoked client needs (issue #39 step 3): which mesh
//! user each client's single-use key created, and which node removals are still
//! owed because the mesh could not be reached at revoke time. A client joins the
//! owner's mesh through the user its key made, so revoking it expires that
//! user's node and nothing else; revoking a phone expires the nodes of
//! everything it passed on.
//!
//! The record is a small JSON file beside the vault, written on every change so
//! it survives a restart: the mapping is what tells a revoke which node to
//! expire, and the pending list is what lets an unreachable mesh be caught up
//! later instead of losing the removal.

use std::path::{Path, PathBuf};

use rhydesk_identity::DeviceId;
use serde::{Deserialize, Serialize};

/// The bookkeeping file in the daemon's directory.
pub const MESH_CLIENTS_FILE: &str = "mesh-clients.json";

/// The on-disk shape: the mesh user each client's key created, and the mesh
/// usernames whose node removal is still owed.
#[derive(Serialize, Deserialize)]
struct MeshClientsFile {
    version: u32,
    /// Each client's device id as its base32 text, mapped to its mesh user.
    clients: Vec<(String, String)>,
    /// Mesh usernames whose node removal is owed because the mesh was unreachable.
    pending: Vec<String>,
}

/// Which mesh user each client's key created, and the removals still owed.
pub struct MeshClients {
    path: PathBuf,
    clients: Vec<(String, String)>,
    pending: Vec<String>,
}

impl MeshClients {
    /// Open the record in `directory`; a missing or unreadable file is empty.
    pub fn open(directory: &Path) -> Self {
        let path = directory.join(MESH_CLIENTS_FILE);
        let (clients, pending) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<MeshClientsFile>(&bytes).ok())
            .filter(|file| file.version == 1)
            .map(|file| (file.clients, file.pending))
            .unwrap_or_default();
        Self {
            path,
            clients,
            pending,
        }
    }

    /// The mesh user `client`'s key created, when it has one.
    pub fn username(&self, client: &DeviceId) -> Option<&str> {
        let key = client.to_string();
        self.clients
            .iter()
            .find(|(device, _)| *device == key)
            .map(|(_, username)| username.as_str())
    }

    /// Record that `client`'s key created the mesh user `username`, and persist.
    pub fn record(&mut self, client: &DeviceId, username: &str) {
        let key = client.to_string();
        match self.clients.iter_mut().find(|(device, _)| *device == key) {
            Some((_, current)) => *current = username.to_string(),
            None => self.clients.push((key, username.to_string())),
        }
        self.persist();
    }

    /// Forget `client`'s mesh user once its node is gone, and persist.
    pub fn forget(&mut self, client: &DeviceId) {
        let key = client.to_string();
        self.clients.retain(|(device, _)| *device != key);
        self.persist();
    }

    /// Note that `username`'s node removal is still owed, and persist. A user is
    /// never listed twice.
    pub fn note_pending(&mut self, username: &str) {
        if !self.pending.iter().any(|name| name == username) {
            self.pending.push(username.to_string());
        }
        self.persist();
    }

    /// The mesh usernames whose removal is owed.
    pub fn pending(&self) -> &[String] {
        &self.pending
    }

    /// Clear `username` from the owed list once its node is gone, and persist.
    pub fn resolve_pending(&mut self, username: &str) {
        self.pending.retain(|name| name != username);
        self.persist();
    }

    fn persist(&self) {
        let file = MeshClientsFile {
            version: 1,
            clients: self.clients.clone(),
            pending: self.pending.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&file) {
            let _ = std::fs::write(&self.path, bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_identity::Identity;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-mesh-clients-{name}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_recorded_client_maps_to_its_mesh_user_and_survives_a_restart() {
        let dir = temp_dir("record");
        let client = Identity::generate();
        MeshClients::open(&dir).record(client.device_id(), "phone-1");
        // A fresh open reads the same mapping back.
        assert_eq!(
            MeshClients::open(&dir).username(client.device_id()),
            Some("phone-1")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pending_removal_is_noted_once_and_cleared_when_done() {
        let dir = temp_dir("pending");
        let mut clients = MeshClients::open(&dir);
        clients.note_pending("phone-1");
        clients.note_pending("phone-1");
        assert_eq!(clients.pending(), ["phone-1"]);
        // It survives a restart, then clears when the node is gone.
        assert_eq!(MeshClients::open(&dir).pending(), ["phone-1"]);
        clients.resolve_pending("phone-1");
        assert!(clients.pending().is_empty());
        assert!(MeshClients::open(&dir).pending().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
