use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rhydesk_discovery::{
    discover_peers, discover_sharing, invitation_identifier, pair_matches, with_explicit_fallback,
    AnnounceSpec, Announcer, Bus, Discovered, FakeClock, LoopbackBus, Record, Source, Token,
    KEY_LEN, ROTATION_SECS, SECRET_LEN, SERVICE_TYPE, TOKEN_LEN,
};

fn no_wait() -> Duration {
    Duration::from_millis(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn two_in_process_responders_are_discovered_by_the_right_secret_only() {
    let bus = Arc::new(LoopbackBus::new());
    let clock = Arc::new(FakeClock::new(0));
    let secret_a = [0x21; SECRET_LEN];
    let secret_b = [0x33; SECRET_LEN];

    let spec_a = AnnounceSpec {
        share_secret: Some(&secret_a),
        pair_secret: None,
        my_key: None,
        peer_keys: &[],
        port: 21000,
    };
    let _host_a = Announcer::open(bus.clone(), &spec_a, clock.clone()).unwrap();
    let spec_b = AnnounceSpec {
        share_secret: Some(&secret_b),
        pair_secret: None,
        my_key: None,
        peer_keys: &[],
        port: 21001,
    };
    let _host_b = Announcer::open(bus.clone(), &spec_b, clock.clone()).unwrap();

    // Only the holder of secret A finds exactly one host: the one advertising
    // the identifier derived from A's secret.
    let found_a = discover_sharing(&*bus, &secret_a, &*clock, no_wait()).unwrap();
    assert_eq!(found_a.len(), 1);
    assert_eq!(
        found_a[0].invitation,
        Some(invitation_identifier(&secret_a, &*clock))
    );

    // Only the holder of secret B finds exactly one host.
    let found_b = discover_sharing(&*bus, &secret_b, &*clock, no_wait()).unwrap();
    assert_eq!(found_b.len(), 1);
    assert_eq!(
        found_b[0].invitation,
        Some(invitation_identifier(&secret_b, &*clock))
    );

    // A stranger's secret finds nobody: the identifier is unforgeable.
    let stranger = [0x77; SECRET_LEN];
    let found_stranger = discover_sharing(&*bus, &stranger, &*clock, no_wait()).unwrap();
    assert!(found_stranger.is_empty());
}

#[test]
fn paired_peers_discover_each_other_with_rotating_tokens() {
    let bus = Arc::new(LoopbackBus::new());
    let clock = Arc::new(FakeClock::new(0));
    let secret = [0x5a; SECRET_LEN];
    let key_a = [0x11; KEY_LEN];
    let key_b = [0x22; KEY_LEN];

    // Both paired machines announce a pair token for the pair {A, B}.
    let spec_a = AnnounceSpec {
        share_secret: None,
        pair_secret: Some(&secret),
        my_key: Some(&key_a),
        peer_keys: &[key_b],
        port: 21000,
    };
    let mut host_a = Announcer::open(bus.clone(), &spec_a, clock.clone()).unwrap();
    let spec_b = AnnounceSpec {
        share_secret: None,
        pair_secret: Some(&secret),
        my_key: Some(&key_b),
        peer_keys: &[key_a],
        port: 21001,
    };
    let mut host_b = Announcer::open(bus.clone(), &spec_b, clock.clone()).unwrap();

    // The pair token is symmetric: both machines derive the same value, so each
    // recognises the other with the secret and the two keys alone.
    let token_a = host_a.record().pair_tokens()[0];
    let token_b = host_b.record().pair_tokens()[0];
    assert_eq!(token_a, token_b);

    // A discovers the pair. On the loopback bus a browser also sees its own
    // announcement, so every hit is attributed to peer B.
    let hits_a = discover_peers(&*bus, &secret, &key_a, &[key_b], &*clock, no_wait()).unwrap();
    assert!(!hits_a.is_empty());
    assert!(hits_a.iter().all(|hit| hit.peer_key == key_b));

    // B discovers the pair the same way, attributed to peer A.
    let hits_b = discover_peers(&*bus, &secret, &key_b, &[key_a], &*clock, no_wait()).unwrap();
    assert!(!hits_b.is_empty());
    assert!(hits_b.iter().all(|hit| hit.peer_key == key_a));

    // Rotate past two windows and refresh both announcements.
    clock.advance(2 * ROTATION_SECS + 1);
    host_a.refresh().unwrap();
    host_b.refresh().unwrap();
    let fresh_token = host_a.record().pair_tokens()[0];
    assert_ne!(fresh_token, token_a);

    // The fresh tokens still discover the pair.
    let hits_fresh = discover_peers(&*bus, &secret, &key_a, &[key_b], &*clock, no_wait()).unwrap();
    assert!(!hits_fresh.is_empty());

    // The stale token from the first window no longer matches.
    assert!(!pair_matches(&secret, &key_a, &key_b, &token_a, &*clock));
}

#[test]
fn no_plaintext_identity_in_any_record() {
    let bus = Arc::new(LoopbackBus::new());
    let clock = Arc::new(FakeClock::new(0));
    let share_secret = [0xaa; SECRET_LEN];
    let pair_secret = [0xbb; SECRET_LEN];
    let my_key = [0x11; KEY_LEN];
    let peer_key = [0x22; KEY_LEN];
    let spec = AnnounceSpec {
        share_secret: Some(&share_secret),
        pair_secret: Some(&pair_secret),
        my_key: Some(&my_key),
        peer_keys: &[peer_key],
        port: 21000,
    };
    let announcer = Announcer::open(bus.clone(), &spec, clock).unwrap();
    let record = announcer.record();

    // The wire view a passer-by sees: instance name, hostname and every TXT.
    let mut wire = String::new();
    wire.push_str(record.instance_name());
    wire.push_str(record.hostname());
    for (key, value) in record.txt() {
        wire.push_str(&key);
        wire.push_str(&value);
    }
    // The discovered view a browser builds from the same announcement.
    for found in bus.browse(SERVICE_TYPE, no_wait()).unwrap() {
        wire.push_str(&found.instance_name);
        if let Some(invitation) = found.invitation {
            wire.push_str(&invitation.to_hex());
        }
        for token in &found.pair_tokens {
            wire.push_str(&token.to_hex());
        }
    }
    let wire = wire.to_lowercase();

    // No secret, no public key and no display name reach the wire in the clear.
    assert!(!wire.contains(&hex(&share_secret)), "share secret leaked");
    assert!(!wire.contains(&hex(&pair_secret)), "pair secret leaked");
    assert!(!wire.contains(&hex(&my_key)), "own key leaked");
    assert!(!wire.contains(&hex(&peer_key)), "peer key leaked");
    assert!(!wire.contains("studio"), "display name leaked");
    // Instance name and hostname are opaque random hex, never identity-derived.
    assert!(record
        .instance_name()
        .chars()
        .all(|c| c.is_ascii_hexdigit()));
    assert!(record.hostname().ends_with(".local."));
}

#[test]
fn explicit_address_fallback_when_multicast_is_blocked() {
    // Multicast blocked: the bus sees nothing, so only the explicit address is
    // a candidate.
    let blocked_bus = LoopbackBus::new();
    let blocked = blocked_bus.browse(SERVICE_TYPE, no_wait()).unwrap();
    assert!(blocked.is_empty());
    let explicit = [SocketAddr::from(([10, 0, 0, 5], 21000))];
    let candidates = with_explicit_fallback(&blocked, &explicit);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].source, Source::Explicit);
    assert_eq!(candidates[0].addresses, explicit.to_vec());

    // Multicast works: a discovered host is kept, and an explicit address
    // already announced is not added twice.
    let bus = LoopbackBus::new();
    let record = Record::new(21000)
        .unwrap()
        .with_invitation(Token::from_bytes([0x7c; TOKEN_LEN]))
        .with_addresses(vec![IpAddr::from([10, 0, 0, 7])]);
    bus.register(&record).unwrap();
    let discovered: Vec<Discovered> = bus.browse(SERVICE_TYPE, no_wait()).unwrap();
    assert_eq!(discovered.len(), 1);
    let same = [SocketAddr::from(([10, 0, 0, 7], 21000))];
    let merged = with_explicit_fallback(&discovered, &same);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].source, Source::Multicast);
}
