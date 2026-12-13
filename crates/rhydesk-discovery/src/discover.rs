use std::net::SocketAddr;
use std::time::Duration;

use crate::bus::{Bus, DiscoveryError};
use crate::clock::Clock;
use crate::record::{Discovered, Source, SERVICE_TYPE};
use crate::token::{invitation_matches, pair_matches, KEY_LEN, SECRET_LEN};

/// Find the share windows open for one invitation: hosts advertising the
/// rotating opaque identifier derived from this secret (design section 04).
/// Only someone holding the secret can compute the identifier, so other
/// hosts' announcements never match.
pub fn discover_sharing(
    bus: &dyn Bus,
    secret: &[u8; SECRET_LEN],
    clock: &dyn Clock,
    within: Duration,
) -> Result<Vec<Discovered>, DiscoveryError> {
    let found = bus.browse(SERVICE_TYPE, within)?;
    Ok(found
        .into_iter()
        .filter(|discovered| {
            discovered
                .invitation
                .is_some_and(|token| invitation_matches(secret, &token, clock))
        })
        .collect())
}

/// One paired peer found by its rotating token.
#[derive(Clone, Debug)]
pub struct PeerHit {
    /// The public key of the paired peer that matched.
    pub peer_key: [u8; KEY_LEN],
    /// What was discovered about it.
    pub discovered: Discovered,
}

/// Find paired peers on the LAN: hosts advertising a rotating pair-specific
/// token derived from the shared secret and this pair of keys (design section
/// 04: paired machines discover one another).
pub fn discover_peers(
    bus: &dyn Bus,
    secret: &[u8; SECRET_LEN],
    my_key: &[u8; KEY_LEN],
    peer_keys: &[[u8; KEY_LEN]],
    clock: &dyn Clock,
    within: Duration,
) -> Result<Vec<PeerHit>, DiscoveryError> {
    let found = bus.browse(SERVICE_TYPE, within)?;
    let mut hits = Vec::new();
    for peer_key in peer_keys {
        for discovered in &found {
            let matched = discovered
                .pair_tokens
                .iter()
                .any(|token| pair_matches(secret, my_key, peer_key, token, clock));
            if matched {
                hits.push(PeerHit {
                    peer_key: *peer_key,
                    discovered: discovered.clone(),
                });
            }
        }
    }
    Ok(hits)
}

/// The explicit address fallback for when multicast is blocked (design
/// section 04): user-supplied addresses join the discovered hosts as
/// [`Source::Explicit`] candidates, deduplicated by address. An explicit
/// candidate carries no tokens; the caller verifies it by connecting.
pub fn with_explicit_fallback(
    discovered: &[Discovered],
    explicit: &[SocketAddr],
) -> Vec<Discovered> {
    let mut candidates: Vec<Discovered> = discovered.to_vec();
    for addr in explicit {
        let known = candidates
            .iter()
            .any(|candidate| candidate.addresses.contains(addr));
        if !known {
            candidates.push(Discovered {
                instance_name: String::new(),
                addresses: vec![*addr],
                invitation: None,
                pair_tokens: Vec::new(),
                source: Source::Explicit,
            });
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};

    use super::*;
    use crate::bus::LoopbackBus;
    use crate::clock::FakeClock;
    use crate::record::Record;
    use crate::token::invitation_identifier;

    #[test]
    fn sharing_discovery_matches_only_the_invitations_secret() {
        let bus = LoopbackBus::new();
        let clock = FakeClock::new(0);
        let secret_a = [0x21; SECRET_LEN];
        let secret_b = [0x22; SECRET_LEN];
        for secret in [secret_a, secret_b] {
            let record = Record::new(21000)
                .unwrap()
                .with_invitation(invitation_identifier(&secret, &clock))
                .with_addresses(vec![IpAddr::from([127, 0, 0, 1])]);
            bus.register(&record).unwrap();
        }
        let matched = discover_sharing(&bus, &secret_a, &clock, Duration::from_millis(0)).unwrap();
        assert_eq!(matched.len(), 1);
        assert_eq!(
            matched[0].addresses,
            vec![SocketAddr::from((IpAddr::from([127, 0, 0, 1]), 21000))]
        );
        assert_eq!(matched[0].source, Source::Multicast);
    }

    #[test]
    fn explicit_fallback_adds_addresses_when_multicast_is_blocked() {
        let blocked: Vec<Discovered> = Vec::new();
        let explicit = [SocketAddr::from(([10, 0, 0, 5], 21000))];
        let candidates = with_explicit_fallback(&blocked, &explicit);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].source, Source::Explicit);
        assert_eq!(candidates[0].addresses, explicit.to_vec());
        // An address already discovered over multicast is not added twice.
        let multicast = vec![Discovered {
            instance_name: "x".to_string(),
            addresses: explicit.to_vec(),
            invitation: None,
            pair_tokens: Vec::new(),
            source: Source::Multicast,
        }];
        let merged = with_explicit_fallback(&multicast, &explicit);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source, Source::Multicast);
    }
}
