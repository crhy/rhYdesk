//! The one route resolver shared by pairing, status probes and `connect`
//! (design section 04, "Find a route").
//!
//! Design 04: "Try the last authenticated address, fresh invitation hints and
//! user-supplied reachable addresses." The resolver keeps that order and adds
//! LAN discovery as the last, slowest source. Candidates are built in this
//! order, deduplicated, and never include an unspecified address:
//!
//! 1. the remembered last working routes (tried first),
//! 2. the manual `--host` endpoint,
//! 3. the invitation's concrete endpoint hints,
//! 4. the peer's manual routes — user-supplied reachable addresses (task rd17),
//!    tried as stored after the remembered routes, then their IPs at the
//!    service port; a DNS name is resolved with a bounded wait before the race,
//! 5. LAN discovery results.
//!
//! The share QR carries every non-loopback interface address of the host —
//! never the 0.0.0.0/:: wildcard the old QR used to carry — and a hint or
//! discovery result that carries a wildcard is dropped here, so no candidate
//! is ever an address that cannot be dialled. `connect` and the status probe
//! resolve one service port over the candidate IPs, so a remembered route with
//! its own port survives too.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rhydesk_directory::{parse_route, ManualRoute, PeerRecord};
use rhydesk_invite::EndpointHint;
use rhydesk_quic;
use rhydesk_transport::Link;

// The interface enumeration lives in this core crate, which offers the same
// addresses as post-handshake endpoint hints; the daemon and the CLI re-export
// them for the share QR and their own resolvers.
pub use crate::iface::{
    interface_addresses, is_mesh_address, usable_interface_addresses, InterfaceAddress,
};

/// How long one candidate's TCP connect may take before the resolver moves on
/// to the next candidate. A candidate that does not answer in time is not a
/// route from here; the design races viable paths and cancels losers.
pub const CONNECT_TIMEOUT_SECS: u64 = 5;

/// How long one manual route's DNS resolution may take before it is skipped
/// (design 04: "User-entered hostnames require explicit DNS resolution"). The
/// std resolver is unbounded, so a name that does not answer in time
/// contributes nothing and the race moves on; nothing is held.
pub const DNS_TIMEOUT_SECS: u64 = 5;

/// Resolve `host` with a bounded wait: the lookup runs on a helper thread and
/// is abandoned when the timeout lands. A name that cannot resolve, or does
/// not in time, yields no addresses.
pub fn resolve_bounded(host: &str, timeout: Duration) -> Vec<IpAddr> {
    let owned = host.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let resolved = (owned.as_str(), 0u16)
            .to_socket_addrs()
            .ok()
            .map(|addrs| addrs.map(|addr| addr.ip()).collect());
        let _ = tx.send(resolved);
    });
    match rx.recv_timeout(timeout) {
        Ok(Some(addrs)) => addrs,
        _ => Vec::new(),
    }
}

/// The peer's manual routes as dialable addresses, in stored order: literal
/// routes as stored, DNS names resolved with a bounded wait (design 04). A
/// route that no longer parses — a corrupt store entry — contributes nothing.
pub fn manual_route_candidates(record: &PeerRecord) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for stored in record.manual_routes() {
        let Ok(route) = parse_route(stored) else {
            continue;
        };
        match route {
            ManualRoute::Name(name, port) => {
                for ip in resolve_bounded(&name, Duration::from_secs(DNS_TIMEOUT_SECS)) {
                    push_candidate(&mut out, SocketAddr::from((ip, port)));
                }
            }
            other => {
                if let Some(addr) = other.literal() {
                    push_candidate(&mut out, addr);
                }
            }
        }
    }
    out
}

/// How long UDP gets before TCP joins the race (design direct-p2p.md §1): a
/// host that answers on UDP is preferred, and one that does not costs only
/// this much before the TCP way starts.
pub const UDP_HEAD_START: Duration = Duration::from_millis(250);

/// Connect to `addr` with a bounded wait, racing the QUIC way and the TCP way
/// (design direct-p2p.md §1): UDP starts first and has [`UDP_HEAD_START`] to
/// answer, TCP joins after that, and the first one that connects wins while
/// the loser is closed by dropping its link. A host that only speaks TCP - an
/// older version - is reached over TCP as always.
pub fn connect_bounded(addr: SocketAddr, timeout: Duration) -> io::Result<Link> {
    let (tx, rx) = mpsc::channel();
    let udp_tx = tx.clone();
    std::thread::spawn(move || {
        let _ = udp_tx.send(rhydesk_quic::dial(addr).map(Link::quic));
    });

    let started = Instant::now();
    // UDP first, for its head start: a host that answers on UDP is preferred.
    if let Ok(Ok(link)) = rx.recv_timeout(UDP_HEAD_START) {
        return Ok(link);
    }

    // No answer on UDP yet: the TCP way joins, and the first one to connect
    // wins. The loser is closed by dropping its link.
    let tcp_tx = tx.clone();
    std::thread::spawn(move || {
        let _ = tcp_tx.send(TcpStream::connect(addr).and_then(|stream| {
            // Session records are latency-bound (input, the tail of each
            // frame): never let Nagle hold them back.
            stream.set_nodelay(true).map(|()| Link::tcp(stream))
        }));
    });

    let left = timeout.saturating_sub(started.elapsed());
    match rx.recv_timeout(left) {
        Ok(Ok(link)) => Ok(link),
        Ok(Err(_)) => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            format!("no way to {addr}"),
        )),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("connect to {addr} timed out"),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            format!("no way to {addr}"),
        )),
    }
}

/// The route candidates for one peer, from every source design 04 allows.
#[derive(Debug, Default)]
pub struct RouteResolver {
    /// Remembered last working routes, newest first (the peer's stored routes).
    last_working: Vec<SocketAddr>,
    /// The manual `--host` endpoint, if the user gave one.
    manual: Vec<SocketAddr>,
    /// The invitation's endpoint hints; each carries its own port.
    hints: Vec<EndpointHint>,
    /// The peer's manual routes, already resolved (task rd17).
    user_supplied: Vec<SocketAddr>,
    /// LAN discovery results.
    discovered: Vec<SocketAddr>,
}

impl RouteResolver {
    /// An empty resolver; sources are added before [`RouteResolver::build`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember routes, newest first. An entry that does not parse is skipped:
    /// a corrupt store entry is not a route.
    pub fn remember(&mut self, routes: &[String]) {
        self.last_working.extend(
            routes
                .iter()
                .filter_map(|route| route.parse::<SocketAddr>().ok()),
        );
    }

    /// Add the manual endpoint.
    pub fn manual(&mut self, addr: SocketAddr) {
        self.manual.push(addr);
    }

    /// Add the invitation's hints.
    pub fn hints(&mut self, hints: &[EndpointHint]) {
        self.hints.extend_from_slice(hints);
    }

    /// Add the peer's manual routes — user-supplied reachable addresses (task
    /// rd17) — already resolved by the caller, in stored order.
    pub fn user_routes(&mut self, addrs: &[SocketAddr]) {
        self.user_supplied.extend_from_slice(addrs);
    }

    /// Add LAN discovery results.
    pub fn discovered(&mut self, addrs: &[SocketAddr]) {
        self.discovered.extend_from_slice(addrs);
    }

    /// The ordered candidate list: last working routes first, then the manual
    /// endpoint, then the QR hints, then the user-supplied manual routes, then
    /// discovery. Duplicates are dropped and no unspecified address (0.0.0.0/::)
    /// is ever a candidate — it is not a route a peer can answer on.
    pub fn build(&self) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = Vec::new();
        for addr in self
            .last_working
            .iter()
            .copied()
            .chain(self.manual.iter().copied())
            .chain(self.hints.iter().map(hint_endpoint))
            .chain(self.user_supplied.iter().copied())
            .chain(self.discovered.iter().copied())
        {
            push_candidate(&mut out, addr);
        }
        out
    }

    /// Candidates for one service port — `connect` and the status probe dial
    /// the daemon's port. Remembered routes are tried exactly as stored (a
    /// remembered custom daemon port survives), then the same IPs at `port`
    /// (pairing-era routes remember the share port, not the daemon port), then
    /// the manual endpoint at `port`, then the user-supplied manual routes as
    /// stored and their IPs at `port`. Duplicates and wildcards are dropped.
    pub fn service_candidates(&self, port: u16) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = Vec::new();
        for addr in &self.last_working {
            push_candidate(&mut out, *addr);
        }
        for addr in self.last_working.iter().chain(self.manual.iter()) {
            push_candidate(&mut out, SocketAddr::from((addr.ip(), port)));
        }
        for addr in &self.user_supplied {
            push_candidate(&mut out, *addr);
        }
        for addr in &self.user_supplied {
            push_candidate(&mut out, SocketAddr::from((addr.ip(), port)));
        }
        out
    }
}

fn hint_endpoint(hint: &EndpointHint) -> SocketAddr {
    SocketAddr::from((hint.addr(), hint.port()))
}

fn push_candidate(out: &mut Vec<SocketAddr>, addr: SocketAddr) {
    // A wildcard is not a route: never dial 0.0.0.0 or ::.
    if addr.ip().is_unspecified() || out.contains(&addr) {
        return;
    }
    out.push(addr);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};

    fn addr(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::from(ip), port))
    }

    fn hint(ip: [u8; 4], port: u16) -> EndpointHint {
        EndpointHint::new(Ipv4Addr::from(ip).into(), port)
    }

    #[test]
    fn candidates_keep_the_design_order_last_working_first() {
        // "Try the last authenticated address, fresh invitation hints and
        // user-supplied reachable addresses": remembered routes first, then
        // the manual endpoint, then hints, then discovery.
        let mut resolver = RouteResolver::new();
        resolver.remember(&["10.0.0.5:21001".to_string(), "10.0.0.9:21001".to_string()]);
        resolver.manual(addr([10, 1, 0, 1], 21001));
        resolver.hints(&[hint([10, 2, 0, 1], 21000), hint([10, 2, 0, 2], 21000)]);
        resolver.discovered(&[addr([10, 3, 0, 1], 21000)]);

        let candidates = resolver.build();
        assert_eq!(
            candidates,
            vec![
                addr([10, 0, 0, 5], 21001),
                addr([10, 0, 0, 9], 21001),
                addr([10, 1, 0, 1], 21001),
                addr([10, 2, 0, 1], 21000),
                addr([10, 2, 0, 2], 21000),
                addr([10, 3, 0, 1], 21000),
            ]
        );
    }

    #[test]
    fn hints_never_carry_an_unspecified_address() {
        // The old QR carried the 0.0.0.0 listen address; a wildcard hint is
        // not a route and is dropped from every candidate list.
        let mut resolver = RouteResolver::new();
        resolver.hints(&[
            hint([0, 0, 0, 0], 21000),
            EndpointHint::new(IpAddr::from(Ipv6Addr::UNSPECIFIED), 21000),
            hint([10, 2, 0, 0], 21000),
        ]);
        resolver.manual(addr([0, 0, 0, 0], 21001));

        let candidates = resolver.build();
        assert_eq!(candidates, vec![addr([10, 2, 0, 0], 21000)]);
    }

    #[test]
    fn duplicate_candidates_are_dropped_keeping_the_first() {
        let mut resolver = RouteResolver::new();
        resolver.remember(&["10.0.0.5:21001".to_string()]);
        resolver.manual(addr([10, 0, 0, 5], 21001));
        resolver.hints(&[hint([10, 0, 0, 5], 21001)]);
        resolver.discovered(&[addr([10, 0, 0, 5], 21001)]);

        assert_eq!(resolver.build(), vec![addr([10, 0, 0, 5], 21001)]);
    }

    #[test]
    fn a_route_that_does_not_parse_is_skipped() {
        let mut resolver = RouteResolver::new();
        resolver.remember(&["not-an-address".to_string(), "10.0.0.5:21001".to_string()]);
        assert_eq!(resolver.build(), vec![addr([10, 0, 0, 5], 21001)]);
    }

    #[test]
    fn service_candidates_keep_remembered_ports_and_add_the_service_port() {
        // A remembered route is tried exactly as stored; the same IP is also
        // tried at the service port, so a pairing-era route (which remembers
        // the share port) still reaches the daemon.
        let mut resolver = RouteResolver::new();
        resolver.remember(&["10.0.0.5:21000".to_string()]);
        resolver.manual(addr([10, 1, 0, 0], 22000));

        let candidates = resolver.service_candidates(21001);
        assert_eq!(
            candidates,
            vec![
                addr([10, 0, 0, 5], 21000),
                addr([10, 0, 0, 5], 21001),
                addr([10, 1, 0, 0], 21001),
            ]
        );

        // A remembered custom daemon port survives the service port.
        let mut resolver = RouteResolver::new();
        resolver.remember(&["10.0.0.5:22000".to_string()]);
        assert_eq!(
            resolver.service_candidates(21001),
            vec![addr([10, 0, 0, 5], 22000), addr([10, 0, 0, 5], 21001)]
        );
    }

    #[test]
    fn manual_routes_are_tried_as_stored_after_the_remembered_routes() {
        // design 04: "Try the last authenticated address, fresh invitation
        // hints and user-supplied reachable addresses": remembered routes
        // first (as stored, then at the service port), then the manual
        // endpoint, then the user-supplied manual routes as stored and their
        // IPs at the service port.
        let mut resolver = RouteResolver::new();
        resolver.remember(&["10.0.0.5:21001".to_string()]);
        resolver.manual(addr([10, 9, 0, 1], 21001));
        resolver.user_routes(&[addr([10, 5, 0, 1], 22000), addr([10, 5, 0, 2], 21001)]);

        assert_eq!(
            resolver.service_candidates(21001),
            vec![
                addr([10, 0, 0, 5], 21001),
                addr([10, 9, 0, 1], 21001),
                addr([10, 5, 0, 1], 22000),
                addr([10, 5, 0, 2], 21001),
                addr([10, 5, 0, 1], 21001),
            ]
        );
    }

    #[test]
    fn loopback_manual_routes_are_concrete_dialable_candidates() {
        // The task's loopback pass: 127.0.0.1 and ::1 manual routes are
        // concrete dialable candidates, and a live listener on the loopback
        // answers within the bound.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let mut resolver = RouteResolver::new();
        resolver.user_routes(&[peer, SocketAddr::from((Ipv6Addr::LOCALHOST, 21001))]);

        let candidates = resolver.service_candidates(peer.port());
        assert!(candidates.contains(&peer));
        assert!(candidates.contains(&SocketAddr::from((Ipv6Addr::LOCALHOST, 21001))));
        assert!(connect_bounded(peer, Duration::from_secs(CONNECT_TIMEOUT_SECS)).is_ok());
    }

    #[test]
    fn a_dns_name_resolves_with_a_bounded_wait() {
        // design 04: "User-entered hostnames require explicit DNS
        // resolution": localhost resolves to a loopback address; a name that
        // cannot resolve contributes nothing within the wait, never held.
        let local = resolve_bounded("localhost", Duration::from_secs(DNS_TIMEOUT_SECS));
        assert!(
            local.contains(&IpAddr::from(Ipv4Addr::LOCALHOST))
                || local.contains(&IpAddr::from(Ipv6Addr::LOCALHOST)),
            "localhost resolves to a loopback address: {local:?}"
        );
        assert!(
            resolve_bounded("rhYdesk.invalid", Duration::from_secs(DNS_TIMEOUT_SECS)).is_empty()
        );
    }

    #[test]
    fn connect_bounded_connects_to_a_listening_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let stream = connect_bounded(peer, Duration::from_secs(5)).unwrap();
        assert!(stream.as_tcp().unwrap().local_addr().is_ok());
    }

    #[test]
    fn session_sockets_disable_nagle() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let stream = connect_bounded(peer, Duration::from_secs(5)).unwrap();
        assert!(
            stream.as_tcp().unwrap().nodelay().unwrap(),
            "TCP_NODELAY must be set"
        );
    }

    #[test]
    fn connect_bounded_reports_a_refused_peer_without_waiting() {
        // A closed port on the loopback refuses immediately: a dead candidate
        // costs no wait, so the resolver moves to the next candidate at once.
        // Port 1 is never opened here; a port just freed can be taken by a test
        // running beside this one.
        let dead = SocketAddr::from(([127, 0, 0, 1], 1));
        assert!(connect_bounded(dead, Duration::from_secs(5)).is_err());
    }

    /// Task dp1 step 7: a host that does not answer on UDP costs only the head
    /// start; the TCP way joins and wins, and the session runs on it.
    #[test]
    fn udp_blocked_falls_back_to_tcp_in_under_one_second() {
        // A UDP socket that is bound and never reads: the QUIC packets go
        // nowhere, so the QUIC way never answers within the head start.
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = udp.local_addr().unwrap();
        let listener = TcpListener::bind(peer).unwrap();
        let accept = std::thread::spawn(move || listener.accept().ok());

        let started = Instant::now();
        let stream = connect_bounded(peer, Duration::from_secs(5)).unwrap();
        assert!(
            stream.as_quic().is_none(),
            "the blocked UDP way must lose to TCP"
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "the fallback took {elapsed:?}; the task bounds it at 1 s"
        );
        assert!(accept.join().unwrap().is_some());
    }
}
