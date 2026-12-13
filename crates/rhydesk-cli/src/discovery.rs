//! LAN discovery glue for the CLI (design section 04, "Find a route"): resolve
//! a host address from the rotating opaque invitation identifier while a share
//! window is open. The wire and the clock are injected, so tests run two
//! responders on the in-process bus without a network and without sleeps; the
//! explicit `--host` address remains the fallback when multicast is blocked.

use std::net::SocketAddr;
use std::time::Duration;

use rhydesk_discovery::{discover_sharing, Bus, Clock, SECRET_LEN};

use crate::CliError;

/// How long `add --discover` collects mDNS answers before giving up and falling
/// back to an explicit address.
pub const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);

/// The single host advertising the identifier derived from `secret`: the one
/// whose rotating invitation token matches. `None` when no host matches, so the
/// caller falls back to an explicit address. More than one match is an error:
/// the caller must narrow with `--host`.
pub fn discovered_host(
    secret: &[u8; SECRET_LEN],
    bus: &dyn Bus,
    clock: &dyn Clock,
    within: Duration,
) -> Result<Option<SocketAddr>, CliError> {
    let matches = discover_sharing(bus, secret, clock, within)?;
    match matches.as_slice() {
        [] => Ok(None),
        [only] => Ok(only.addresses.first().copied()),
        many => Err(CliError::Argument(format!(
            "discovery found {} hosts; pass --host to choose one",
            many.len()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::Duration;

    use rhydesk_discovery::{invitation_identifier, FakeClock, LoopbackBus, Record};

    use super::*;

    /// Advertise `secret`'s rotating identifier at `addr` on port 21000.
    fn advertise(bus: &LoopbackBus, clock: &FakeClock, secret: &[u8; SECRET_LEN], addr: IpAddr) {
        let record = Record::new(21000)
            .unwrap()
            .with_invitation(invitation_identifier(secret, clock))
            .with_addresses(vec![addr]);
        bus.register(&record).unwrap();
    }

    #[test]
    fn a_single_advertising_host_is_resolved_to_its_address() {
        let bus = LoopbackBus::new();
        let clock = FakeClock::new(0);
        let secret = [0x42; SECRET_LEN];
        advertise(&bus, &clock, &secret, IpAddr::from([127, 0, 0, 1]));
        let found = discovered_host(&secret, &bus, &clock, Duration::from_millis(0)).unwrap();
        assert_eq!(
            found,
            Some(SocketAddr::from((IpAddr::from([127, 0, 0, 1]), 21000)))
        );
    }

    #[test]
    fn only_the_matching_secret_resolves_a_host() {
        let bus = LoopbackBus::new();
        let clock = FakeClock::new(0);
        let secret_a = [0x21; SECRET_LEN];
        let secret_b = [0x22; SECRET_LEN];
        advertise(&bus, &clock, &secret_a, IpAddr::from([127, 0, 0, 1]));
        advertise(&bus, &clock, &secret_b, IpAddr::from([127, 0, 0, 2]));
        let found = discovered_host(&secret_a, &bus, &clock, Duration::from_millis(0)).unwrap();
        assert_eq!(
            found,
            Some(SocketAddr::from((IpAddr::from([127, 0, 0, 1]), 21000)))
        );
        // A secret no host advertises resolves to nothing: fall back.
        let none =
            discovered_host(&[0x33; SECRET_LEN], &bus, &clock, Duration::from_millis(0)).unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn two_hosts_sharing_one_secret_are_ambiguous() {
        let bus = LoopbackBus::new();
        let clock = FakeClock::new(0);
        let secret = [0x42; SECRET_LEN];
        advertise(&bus, &clock, &secret, IpAddr::from([127, 0, 0, 1]));
        advertise(&bus, &clock, &secret, IpAddr::from([127, 0, 0, 2]));
        let error = discovered_host(&secret, &bus, &clock, Duration::from_millis(0)).unwrap_err();
        assert!(matches!(error, CliError::Argument(_)));
    }

    #[test]
    fn no_advertising_host_resolves_to_nothing() {
        let bus = LoopbackBus::new();
        let clock = FakeClock::new(0);
        let found =
            discovered_host(&[0x42; SECRET_LEN], &bus, &clock, Duration::from_millis(0)).unwrap();
        assert_eq!(found, None);
    }
}
