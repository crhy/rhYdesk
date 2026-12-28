//! Candidates (design [direct-p2p.md](../../../docs/design/direct-p2p.md) §4):
//! the addresses a side might be reached at — its own network, its global IPv6,
//! an address the router opened, one the person typed, the outside address a
//! paired device sees it from, and the last addresses that worked.
//!
//! A candidate list received from outside is untrusted. It is capped at
//! [`MAX_CANDIDATES`] entries, its unusable addresses (unspecified, multicast,
//! broadcast, loopback) are dropped, and it may make us send only
//! [`MAX_SENDS_PER_LIST`] datagrams while opening, so a list of unrelated
//! addresses cannot be used to flood a third party through rhYdesk.

use std::net::{IpAddr, SocketAddr};

/// How many entries one candidate list may hold.
pub const MAX_CANDIDATES: usize = 16;

/// The total datagrams one candidate list may make us send while opening. With
/// at most [`MAX_CANDIDATES`] candidates this bounds how much one list can push
/// through our socket, so nobody can use rhYdesk to flood a third party.
pub const MAX_SENDS_PER_LIST: usize = 256;

/// Sanitise an untrusted candidate list: at most [`MAX_CANDIDATES`] entries,
/// dropping unspecified, multicast, broadcast and loopback addresses, and
/// duplicates, keeping the order.
pub fn sanitize(list: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for &addr in list.iter().take(MAX_CANDIDATES) {
        if !usable(addr.ip()) {
            continue;
        }
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

fn usable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_unspecified() && !v4.is_multicast() && !v4.is_loopback() && !v4.is_broadcast()
        }
        // IPv6 has no broadcast; unspecified, multicast and loopback are dropped.
        IpAddr::V6(v6) => !v6.is_unspecified() && !v6.is_multicast() && !v6.is_loopback(),
    }
}

/// How much one candidate list may make us send, counted down as we send. A
/// round of knocks to `n` candidates costs `n`; once the budget is used up the
/// list has had its say and no more datagrams go out because of it.
#[derive(Default, Debug)]
pub struct SendBudget {
    remaining: usize,
}

impl SendBudget {
    /// A fresh budget for one list: [`MAX_SENDS_PER_LIST`] datagrams.
    pub fn new() -> Self {
        Self {
            remaining: MAX_SENDS_PER_LIST,
        }
    }

    /// Reserve `n` datagrams for a round: false when the list has used up its
    /// budget, so the opener stops rather than flooding.
    pub fn try_send(&mut self, n: usize) -> bool {
        if n > self.remaining {
            return false;
        }
        self.remaining -= n;
        true
    }

    /// How many datagrams are left.
    pub fn remaining(&self) -> usize {
        self.remaining
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// A list received from outside is capped at sixteen entries.
    #[test]
    fn a_candidate_list_is_capped_at_sixteen() {
        let list: Vec<SocketAddr> = (0..40)
            .map(|i| addr(&format!("10.0.0.{}:4000", i + 1)))
            .collect();
        let clean = sanitize(&list);
        assert_eq!(clean.len(), MAX_CANDIDATES);
    }

    /// Unusable addresses are dropped: unspecified, multicast, broadcast and
    /// loopback, in both stacks.
    #[test]
    fn unusable_addresses_are_dropped() {
        let list = vec![
            addr("0.0.0.0:4000"),
            addr("224.0.0.1:4000"),
            addr("255.255.255.255:4000"),
            addr("127.0.0.1:4000"),
            addr("10.0.0.5:4000"),
            addr("[::]:4000"),
            addr("[ff02::1]:4000"),
            addr("[::1]:4000"),
            addr("[fd00::5]:4000"),
        ];
        let clean = sanitize(&list);
        assert_eq!(clean, vec![addr("10.0.0.5:4000"), addr("[fd00::5]:4000")]);
    }

    /// Duplicates collapse, order kept.
    #[test]
    fn duplicates_collapse_and_order_is_kept() {
        let list = vec![
            addr("10.0.0.1:4000"),
            addr("10.0.0.2:4000"),
            addr("10.0.0.1:4000"),
        ];
        assert_eq!(
            sanitize(&list),
            vec![addr("10.0.0.1:4000"), addr("10.0.0.2:4000")]
        );
    }

    /// The send budget bounds how much one list can make us send: once it is
    /// used up, no more datagrams go out because of it.
    #[test]
    fn the_send_budget_bounds_what_one_list_makes_us_send() {
        let mut budget = SendBudget::new();
        assert_eq!(budget.remaining(), MAX_SENDS_PER_LIST);
        // Sixteen candidates per round: the budget allows sixteen rounds.
        for _ in 0..(MAX_SENDS_PER_LIST / MAX_CANDIDATES) {
            assert!(budget.try_send(MAX_CANDIDATES));
        }
        assert_eq!(budget.remaining(), 0);
        assert!(!budget.try_send(1));
    }

    /// A round larger than what is left is refused whole, not partially.
    #[test]
    fn a_round_beyond_the_budget_is_refused() {
        let mut budget = SendBudget::new();
        assert!(!budget.try_send(MAX_SENDS_PER_LIST + 1));
        assert_eq!(budget.remaining(), MAX_SENDS_PER_LIST);
    }
}
