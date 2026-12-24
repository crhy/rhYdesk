use std::net::IpAddr;

use rhydesk_directory::{validate_name, Platform, RenameError};
use rhydesk_identity::DeviceId;
use rhydesk_invite::EndpointHint;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::store::StoreError;

/// Maximum endpoint hints per wallet entry (design section 03: compact
/// endpoint hints; the invitation limit carried over by design section 08).
pub const MAX_HINTS: usize = 8;

/// Maximum display name length, counted as visible characters (grapheme
/// clusters), the same rule the computer list uses (design section 01).
pub const MAX_NAME_GRAPHEMES: usize = 64;

/// The static key of a wallet entry stored before the field existed: zeroes,
/// which pins no host and fails the handshake rather than trusting anybody.
fn no_static_key() -> [u8; 32] {
    [0u8; 32]
}

/// Why a wallet operation failed.
#[derive(Debug, Error)]
pub enum WalletError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(
        "device {0} changed its identity: the wallet keeps the old card and never overwrites it"
    )]
    IdentityChanged(DeviceId),
    #[error("no wallet entry for device {0}")]
    NotFound(DeviceId),
    #[error(transparent)]
    Name(#[from] RenameError),
    #[error("entry has {0} endpoint hints, over the {MAX_HINTS} limit")]
    TooManyHints(usize),
}

/// One endpoint hint of a wallet entry: an IP address and a port. Mirrors the
/// invitation's hint so a decoded invitation's hints copy straight across;
/// hostnames are never allowed (design section 03).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Hint {
    addr: IpAddr,
    port: u16,
}

impl Hint {
    /// A hint for `addr:port`.
    pub fn new(addr: IpAddr, port: u16) -> Self {
        Self { addr, port }
    }

    /// The IP address.
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl From<&EndpointHint> for Hint {
    fn from(hint: &EndpointHint) -> Self {
        Self::new(hint.addr(), hint.port())
    }
}

/// A desktop's public card in the wallet (design section 08): device ID,
/// Ed25519 public key, Noise static public key, display name, platform and
/// endpoint hints. Nothing else - there is no field for passwords, invitation
/// secrets or grants, so it is impossible to put a secret in a wallet entry.
/// The static key is a public key like the other two: it is what the Noise
/// handshake pins, so a wallet entry authenticates its host without holding
/// the invitation (issue #39).
///
/// Invariants, enforced at construction: the display name passes the
/// computer-list name rules (trimmed, non-empty, no control characters, at
/// most 64 visible characters) and there are at most [`MAX_HINTS`] hints.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WalletEntry {
    device_id: DeviceId,
    #[serde(with = "crate::hex")]
    public_key: [u8; 32],
    /// The host's Noise static public key the handshake pins. An entry stored
    /// before this field reads as [`no_static_key`], which pins nobody.
    #[serde(with = "crate::hex", default = "no_static_key")]
    static_key: [u8; 32],
    display_name: String,
    platform: Platform,
    hints: Vec<Hint>,
    /// Whether the phone has claimed this host's invitation (issue #39 step
    /// 1): a claimed entry is paired, so a send carries a ticket for it.
    /// Older wallet files read as unpaired.
    #[serde(default)]
    paired: bool,
}

impl WalletEntry {
    /// Assemble a validated wallet entry.
    pub fn new(
        device_id: DeviceId,
        public_key: [u8; 32],
        display_name: &str,
        platform: Platform,
        hints: Vec<Hint>,
    ) -> Result<Self, WalletError> {
        if hints.len() > MAX_HINTS {
            return Err(WalletError::TooManyHints(hints.len()));
        }
        Ok(Self {
            device_id,
            public_key,
            static_key: no_static_key(),
            display_name: validate_name(display_name)?,
            platform,
            hints,
            paired: false,
        })
    }

    /// Assemble a validated wallet entry that also carries the host's Noise
    /// static public key, so a later session can pin it (issue #39).
    pub fn new_with_static_key(
        device_id: DeviceId,
        public_key: [u8; 32],
        static_key: [u8; 32],
        display_name: &str,
        platform: Platform,
        hints: Vec<Hint>,
    ) -> Result<Self, WalletError> {
        if hints.len() > MAX_HINTS {
            return Err(WalletError::TooManyHints(hints.len()));
        }
        Ok(Self {
            device_id,
            public_key,
            static_key,
            display_name: validate_name(display_name)?,
            platform,
            hints,
            paired: false,
        })
    }

    /// The pinned device ID of the desktop.
    pub fn device_id(&self) -> &DeviceId {
        &self.device_id
    }

    /// The 32-byte Ed25519 public key of the desktop.
    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    /// The desktop's Noise static public key, what the handshake pins.
    pub fn static_key(&self) -> &[u8; 32] {
        &self.static_key
    }

    /// The display name shown in the wallet.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// The verified platform of the desktop.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The endpoint hints, at most eight.
    pub fn hints(&self) -> &[Hint] {
        &self.hints
    }

    /// Whether the phone has claimed this host's invitation.
    pub fn is_paired(&self) -> bool {
        self.paired
    }

    /// Record the claim: a paired entry is one the phone proved against.
    pub fn set_paired(&mut self, paired: bool) {
        self.paired = paired;
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    fn sample_entry() -> WalletEntry {
        WalletEntry::new(
            DeviceId::from_public_key(&[1u8; 32]),
            [1u8; 32],
            "Studio PC",
            Platform::Linux,
            vec![Hint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
        )
        .unwrap()
    }

    #[test]
    fn entry_holds_only_the_public_card_and_nothing_secret() {
        let entry = sample_entry();
        let json: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&entry).unwrap()).unwrap();
        let keys: Vec<String> = json.as_object().unwrap().keys().cloned().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            vec![
                "device_id",
                "display_name",
                "hints",
                "paired",
                "platform",
                "public_key",
                "static_key"
            ]
        );
        assert_eq!(entry.device_id(), &DeviceId::from_public_key(&[1u8; 32]));
        assert_eq!(entry.public_key(), &[1u8; 32]);
        assert_eq!(entry.static_key(), &[0u8; 32]);
        assert_eq!(entry.display_name(), "Studio PC");
        assert_eq!(entry.platform(), Platform::Linux);
        assert_eq!(entry.hints().len(), 1);
    }

    #[test]
    fn entry_rejects_names_over_64_visible_characters() {
        let too_long = "a".repeat(MAX_NAME_GRAPHEMES + 1);
        assert!(matches!(
            WalletEntry::new(
                DeviceId::from_public_key(&[1u8; 32]),
                [1u8; 32],
                &too_long,
                Platform::Linux,
                vec![]
            ),
            Err(WalletError::Name(_))
        ));
        // Exactly 64 visible characters is fine.
        let exactly = "a".repeat(MAX_NAME_GRAPHEMES);
        assert!(WalletEntry::new(
            DeviceId::from_public_key(&[1u8; 32]),
            [1u8; 32],
            &exactly,
            Platform::Linux,
            vec![]
        )
        .is_ok());
    }

    #[test]
    fn entry_rejects_empty_names_and_control_characters() {
        for bad in ["", "   ", "St\u{7f}udio", "line\nbreak"] {
            assert!(
                WalletEntry::new(
                    DeviceId::from_public_key(&[1u8; 32]),
                    [1u8; 32],
                    bad,
                    Platform::Linux,
                    vec![]
                )
                .is_err(),
                "name {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn entry_rejects_more_than_eight_endpoint_hints() {
        let hints: Vec<Hint> = (0..=MAX_HINTS)
            .map(|i| Hint::new(IpAddr::from([10, 0, 0, u8::try_from(i).unwrap()]), 21000))
            .collect();
        assert!(matches!(
            WalletEntry::new(
                DeviceId::from_public_key(&[1u8; 32]),
                [1u8; 32],
                "Studio",
                Platform::Linux,
                hints
            ),
            Err(WalletError::TooManyHints(9))
        ));
    }
}
