use std::fmt;
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::bus::{Bus, DiscoveryError};
use crate::clock::{Clock, SystemClock};
use crate::mdns::MdnsWire;
use crate::record::Record;
use crate::token::{invitation_identifier, pair_token, Token, KEY_LEN, ROTATION_SECS, SECRET_LEN};

/// What a machine announces: the invitation secret while its share window is
/// open, the shared secret and its own public key for pair tokens when it is
/// paired, and the TCP port.
pub struct AnnounceSpec<'a> {
    /// The invitation's pairing secret; `None` while no share window is open.
    pub share_secret: Option<&'a [u8; SECRET_LEN]>,
    /// The shared secret of the paired peers; `None` when not paired. Pair
    /// tokens are derived from it, not from the share secret, so a machine can
    /// announce pair tokens without an open share window.
    pub pair_secret: Option<&'a [u8; SECRET_LEN]>,
    /// This machine's public key, needed to derive pair tokens; `None` when
    /// there are no paired peers.
    pub my_key: Option<&'a [u8; KEY_LEN]>,
    /// The public keys of the paired peers; one rotating token per peer.
    pub peer_keys: &'a [[u8; KEY_LEN]],
    /// The TCP port announced with the record.
    pub port: u16,
}

/// One machine's announcement session: it advertises while open and stops
/// when closed (design section 04: advertise only while the share window is
/// open). The tokens rotate every five minutes; [`Announcer::refresh`]
/// re-advertises when the window changes and is a no-op inside one window.
///
/// The secret is copied in, zeroized on drop and never printed by `Debug`.
pub struct Announcer {
    bus: Arc<dyn Bus>,
    record: Record,
    share_secret: Option<Zeroizing<[u8; SECRET_LEN]>>,
    pair_secret: Option<Zeroizing<[u8; SECRET_LEN]>>,
    my_key: Option<[u8; KEY_LEN]>,
    peer_keys: Vec<[u8; KEY_LEN]>,
    clock: Arc<dyn Clock>,
    announced_window: u64,
}

impl Announcer {
    /// Start announcing on `bus` and register the first announcement.
    pub fn open(
        bus: Arc<dyn Bus>,
        spec: &AnnounceSpec,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, DiscoveryError> {
        if !spec.peer_keys.is_empty() {
            if spec.pair_secret.is_none() {
                return Err(DiscoveryError::MissingSecret);
            }
            if spec.my_key.is_none() {
                return Err(DiscoveryError::MissingOwnKey);
            }
        }
        let mut record = Record::new(spec.port)?;
        if let Some(secret) = spec.share_secret {
            record = record.with_invitation(invitation_identifier(secret, &*clock));
        }
        let mut pair_tokens = Vec::new();
        if let (Some(my_key), Some(secret)) = (spec.my_key, spec.pair_secret) {
            for peer in spec.peer_keys {
                pair_tokens.push(pair_token(secret, my_key, peer, &*clock));
            }
        }
        record = record.with_pair_tokens(pair_tokens);
        let announced_window = clock.epoch_secs() / ROTATION_SECS;
        let announcer = Self {
            bus,
            record,
            share_secret: spec.share_secret.map(|secret| Zeroizing::new(*secret)),
            pair_secret: spec.pair_secret.map(|secret| Zeroizing::new(*secret)),
            my_key: spec.my_key.copied(),
            peer_keys: spec.peer_keys.to_vec(),
            clock,
            announced_window,
        };
        announcer.bus.register(&announcer.record)?;
        Ok(announcer)
    }

    /// Start announcing over real mDNS on the chosen interfaces, with only an
    /// invitation identifier (the share-window case).
    pub fn open_mdns(
        secret: &[u8; SECRET_LEN],
        port: u16,
        interfaces: &[String],
    ) -> Result<Self, DiscoveryError> {
        let wire = MdnsWire::new(interfaces)?;
        let spec = AnnounceSpec {
            share_secret: Some(secret),
            pair_secret: None,
            my_key: None,
            peer_keys: &[],
            port,
        };
        Self::open(Arc::new(wire), &spec, Arc::new(SystemClock))
    }

    /// Re-announce with fresh rotated tokens when the five-minute window
    /// changed; a no-op inside the same window.
    pub fn refresh(&mut self) -> Result<(), DiscoveryError> {
        let window = self.clock.epoch_secs() / ROTATION_SECS;
        if window == self.announced_window {
            return Ok(());
        }
        let (invitation, pair_tokens) = self.derive()?;
        self.record.rotate_tokens(invitation, pair_tokens)?;
        self.bus.register(&self.record)?;
        self.announced_window = window;
        Ok(())
    }

    /// Stop announcing (the share window closed). Best-effort again on drop.
    pub fn close(&mut self) -> Result<(), DiscoveryError> {
        self.bus.unregister(&self.record)
    }

    /// The random opaque instance name of this announcement.
    pub fn instance_name(&self) -> &str {
        self.record.instance_name()
    }

    /// The current announcement, for tests and tools that inspect what is on
    /// the wire.
    pub fn record(&self) -> &Record {
        &self.record
    }

    /// Re-derive the advertised tokens from the held secrets for the current
    /// window. A record that advertises nothing secret-backed keeps what it
    /// already carries; a missing secret keeps the previously derived value.
    fn derive(&self) -> Result<(Option<Token>, Vec<Token>), DiscoveryError> {
        let invitation = match (self.record.invitation().copied(), &self.share_secret) {
            (Some(_), Some(secret)) => Some(invitation_identifier(secret, &*self.clock)),
            (Some(previous), None) => Some(previous),
            (None, _) => None,
        };
        let mut pair_tokens = Vec::new();
        if let (Some(my_key), Some(secret)) = (self.my_key, self.pair_secret.as_deref()) {
            for peer in &self.peer_keys {
                pair_tokens.push(pair_token(secret, &my_key, peer, &*self.clock));
            }
        }
        Ok((invitation, pair_tokens))
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        let _ = self.bus.unregister(&self.record);
    }
}

impl fmt::Debug for Announcer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Announcer")
            .field("instance_name", &self.record.instance_name())
            .field("invitation", &self.record.invitation())
            .field("pair_token_count", &self.record.pair_tokens().len())
            .field("port", &self.record.port())
            .field(
                "share_secret",
                &if self.share_secret.is_some() {
                    "[redacted]"
                } else {
                    "none"
                },
            )
            .field(
                "pair_secret",
                &if self.pair_secret.is_some() {
                    "[redacted]"
                } else {
                    "none"
                },
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::bus::LoopbackBus;
    use crate::clock::FakeClock;
    use crate::record::SERVICE_TYPE;

    fn bus() -> Arc<LoopbackBus> {
        Arc::new(LoopbackBus::new())
    }

    #[test]
    fn share_window_advertises_rotating_identifier_and_close_stops_it() {
        let bus = bus();
        let clock = Arc::new(FakeClock::new(0));
        let secret = [0x21; SECRET_LEN];
        let spec = AnnounceSpec {
            share_secret: Some(&secret),
            pair_secret: None,
            my_key: None,
            peer_keys: &[],
            port: 21000,
        };
        let mut announcer = Announcer::open(bus.clone(), &spec, clock.clone()).unwrap();
        let first = announcer.record().invitation().copied().unwrap();
        let found = bus
            .browse(SERVICE_TYPE, std::time::Duration::from_millis(0))
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].invitation, Some(first));

        // Inside the same window, refresh changes nothing.
        clock.advance(10);
        announcer.refresh().unwrap();
        assert_eq!(announcer.record().invitation(), Some(&first));

        // Across the five-minute boundary the identifier rotates.
        clock.advance(ROTATION_SECS);
        announcer.refresh().unwrap();
        let second = announcer.record().invitation().copied().unwrap();
        assert_ne!(second, first);
        let found = bus
            .browse(SERVICE_TYPE, std::time::Duration::from_millis(0))
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].invitation, Some(second));

        announcer.close().unwrap();
        assert!(bus.is_empty());
    }

    #[test]
    fn pair_tokens_rotate_without_a_share_window() {
        let bus = bus();
        let clock = Arc::new(FakeClock::new(0));
        let pair_secret = [0x31; SECRET_LEN];
        let my_key = [0x11; KEY_LEN];
        let peer = [0x22; KEY_LEN];
        let spec = AnnounceSpec {
            share_secret: None,
            pair_secret: Some(&pair_secret),
            my_key: Some(&my_key),
            peer_keys: &[peer],
            port: 21000,
        };
        let mut announcer = Announcer::open(bus.clone(), &spec, clock.clone()).unwrap();
        assert_eq!(announcer.record().invitation(), None);
        let first = announcer.record().pair_tokens()[0];

        clock.advance(ROTATION_SECS);
        announcer.refresh().unwrap();
        let second = announcer.record().pair_tokens()[0];
        assert_ne!(second, first);
        assert_eq!(announcer.record().invitation(), None);
    }

    #[test]
    fn announcer_debug_never_shows_the_secrets() {
        let bus = bus();
        let clock = Arc::new(FakeClock::new(0));
        let share_secret = [0x11; SECRET_LEN];
        let pair_secret = [0x22; SECRET_LEN];
        let my_key = [0x33; KEY_LEN];
        let peer = [0x44; KEY_LEN];
        let spec = AnnounceSpec {
            share_secret: Some(&share_secret),
            pair_secret: Some(&pair_secret),
            my_key: Some(&my_key),
            peer_keys: &[peer],
            port: 21000,
        };
        let announcer = Announcer::open(bus.clone(), &spec, clock).unwrap();
        let shown = format!("{announcer:?}");
        assert!(shown.contains("[redacted]"), "{shown}");
        assert!(!shown.contains(&"11".repeat(SECRET_LEN)), "{shown}");
        assert!(!shown.contains(&"22".repeat(SECRET_LEN)), "{shown}");
    }

    #[test]
    fn pair_tokens_need_the_secret_and_the_own_key() {
        let bus = bus();
        let clock = Arc::new(FakeClock::new(0));
        let secret = [0x21; SECRET_LEN];
        let peer = [0x33; KEY_LEN];
        let no_secret = AnnounceSpec {
            share_secret: None,
            pair_secret: None,
            my_key: Some(&peer),
            peer_keys: &[peer],
            port: 21000,
        };
        assert_eq!(
            Announcer::open(bus.clone(), &no_secret, clock.clone()).unwrap_err(),
            DiscoveryError::MissingSecret
        );
        let no_own_key = AnnounceSpec {
            share_secret: None,
            pair_secret: Some(&secret),
            my_key: None,
            peer_keys: &[peer],
            port: 21000,
        };
        assert_eq!(
            Announcer::open(bus, &no_own_key, clock).unwrap_err(),
            DiscoveryError::MissingOwnKey
        );
    }

    #[test]
    fn pair_announcement_carries_one_token_per_peer() {
        let bus = bus();
        let clock = Arc::new(FakeClock::new(0));
        let pair_secret = [0x21; SECRET_LEN];
        let my_key = [0x11; KEY_LEN];
        let peer_a = [0x33; KEY_LEN];
        let peer_b = [0x44; KEY_LEN];
        let spec = AnnounceSpec {
            share_secret: None,
            pair_secret: Some(&pair_secret),
            my_key: Some(&my_key),
            peer_keys: &[peer_a, peer_b],
            port: 21000,
        };
        let announcer = Announcer::open(bus.clone(), &spec, clock).unwrap();
        assert_eq!(announcer.record().pair_tokens().len(), 2);
        assert_ne!(
            announcer.record().pair_tokens()[0],
            announcer.record().pair_tokens()[1]
        );
    }
}
