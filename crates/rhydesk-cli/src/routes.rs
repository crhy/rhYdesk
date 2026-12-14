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
//! 4. LAN discovery results.
//!
//! The share QR carries every non-loopback interface address of the host —
//! never the 0.0.0.0/:: wildcard the old QR used to carry — and a hint or
//! discovery result that carries a wildcard is dropped here, so no candidate
//! is ever an address that cannot be dialled. `connect` and the status probe
//! resolve one service port over the candidate IPs, so a remembered route with
//! its own port survives too.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

use rhydesk_invite::EndpointHint;

/// How long one candidate's TCP connect may take before the resolver moves on
/// to the next candidate. A candidate that does not answer in time is not a
/// route from here; the design races viable paths and cancels losers.
pub const CONNECT_TIMEOUT_SECS: u64 = 5;

/// Connect to `addr` with a bounded wait: the std connect is unbounded, so a
/// dead candidate would hold the whole resolve. The connect runs on a helper
/// thread and is abandoned when the timeout lands; the thread ends on its own
/// when the OS gives up on the connect.
pub fn connect_bounded(addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(TcpStream::connect(addr));
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("connect to {addr} timed out"),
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

    /// Add LAN discovery results.
    pub fn discovered(&mut self, addrs: &[SocketAddr]) {
        self.discovered.extend_from_slice(addrs);
    }

    /// The ordered candidate list: last working routes first, then the manual
    /// endpoint, then the QR hints, then discovery. Duplicates are dropped and
    /// no unspecified address (0.0.0.0/::) is ever a candidate — it is not a
    /// route a peer can answer on.
    pub fn build(&self) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = Vec::new();
        for addr in self
            .last_working
            .iter()
            .copied()
            .chain(self.manual.iter().copied())
            .chain(self.hints.iter().map(hint_endpoint))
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
    /// the manual endpoint at `port`. Duplicates and wildcards are dropped.
    pub fn service_candidates(&self, port: u16) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = Vec::new();
        for addr in &self.last_working {
            push_candidate(&mut out, *addr);
        }
        for addr in self.last_working.iter().chain(self.manual.iter()) {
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

/// One interface address as the system reports it.
#[derive(Debug, PartialEq, Eq)]
pub struct InterfaceAddress {
    /// The interface name (e.g. `eth0`).
    pub name: String,
    /// The address on that interface.
    pub addr: IpAddr,
    /// Whether the interface is up.
    pub up: bool,
    /// Whether the interface is the loopback.
    pub loopback: bool,
}

/// The addresses a QR hint may carry: up, not loopback, not unspecified, and
/// routable. A link-local IPv6 address has no scope inside a [`SocketAddr`],
/// so it is skipped: it is not a concrete address another PC can dial.
pub fn usable_interface_addresses(addresses: &[InterfaceAddress]) -> Vec<IpAddr> {
    addresses
        .iter()
        .filter(|iface| iface.up && !iface.loopback)
        .map(|iface| iface.addr)
        .filter(|addr| {
            !addr.is_unspecified()
                && match addr {
                    IpAddr::V4(v4) => !v4.is_link_local(),
                    IpAddr::V6(v6) => !v6.is_unicast_link_local(),
                }
        })
        .collect()
}

/// Every usable interface address of this host, for the share QR hints.
pub fn interface_addresses() -> Vec<IpAddr> {
    usable_interface_addresses(&raw_interface_addresses())
}

/// The interface addresses as the system reports them, before filtering.
#[cfg(target_os = "linux")]
fn raw_interface_addresses() -> Vec<InterfaceAddress> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs writes the list head through the pointer; the list is
    // released with freeifaddrs below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut node = head;
    while !node.is_null() {
        // SAFETY: every node of the list lives until freeifaddrs below.
        let entry = unsafe { &*node };
        if let Some(addr) = sockaddr_to_ip(entry.ifa_addr) {
            out.push(InterfaceAddress {
                name: interface_name(entry.ifa_name),
                addr,
                up: entry.ifa_flags & (libc::IFF_UP as libc::c_uint) != 0,
                loopback: entry.ifa_flags & (libc::IFF_LOOPBACK as libc::c_uint) != 0,
            });
        }
        node = entry.ifa_next;
    }
    // SAFETY: head is the list getifaddrs filled; it is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The interface addresses as the system reports them. Only Linux is a target;
/// elsewhere there are no hints and the caller falls back to explicit
/// addresses.
#[cfg(not(target_os = "linux"))]
fn raw_interface_addresses() -> Vec<InterfaceAddress> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn sockaddr_to_ip(addr: *mut libc::sockaddr) -> Option<IpAddr> {
    if addr.is_null() {
        return None;
    }
    // SAFETY: addr points at a sockaddr whose sa_family matches its payload.
    let family = unsafe { (*addr).sa_family as libc::c_int };
    match family {
        libc::AF_INET => {
            // SAFETY: an AF_INET sockaddr is a sockaddr_in.
            let sin = unsafe { &*(addr.cast::<libc::sockaddr_in>()) };
            Some(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).into())
        }
        libc::AF_INET6 => {
            // SAFETY: an AF_INET6 sockaddr is a sockaddr_in6.
            let sin6 = unsafe { &*(addr.cast::<libc::sockaddr_in6>()) };
            Some(Ipv6Addr::from(sin6.sin6_addr.s6_addr).into())
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn interface_name(name: *mut libc::c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: ifa_name is a NUL-terminated C string that lives until
    // freeifaddrs releases the list.
    unsafe { std::ffi::CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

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
    fn usable_interface_addresses_drop_loopback_wildcards_and_link_local() {
        // "list every non-loopback address of the host"; a link-local address
        // has no scope in a SocketAddr, so it is not a concrete hint either.
        let ifaces = vec![
            InterfaceAddress {
                name: "lo".into(),
                addr: Ipv4Addr::LOCALHOST.into(),
                up: true,
                loopback: true,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: Ipv4Addr::new(10, 0, 0, 5).into(),
                up: true,
                loopback: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: IpAddr::from(Ipv6Addr::UNSPECIFIED),
                up: true,
                loopback: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1).into(),
                up: true,
                loopback: false,
            },
            InterfaceAddress {
                name: "eth1".into(),
                addr: Ipv4Addr::new(10, 0, 1, 5).into(),
                up: false,
                loopback: false,
            },
            InterfaceAddress {
                name: "wlan0".into(),
                addr: Ipv4Addr::new(192, 168, 1, 5).into(),
                up: true,
                loopback: false,
            },
        ];
        assert_eq!(
            usable_interface_addresses(&ifaces),
            vec![
                IpAddr::from(Ipv4Addr::new(10, 0, 0, 5)),
                IpAddr::from(Ipv4Addr::new(192, 168, 1, 5)),
            ]
        );
    }

    #[test]
    fn connect_bounded_connects_to_a_listening_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let stream = connect_bounded(peer, Duration::from_secs(5)).unwrap();
        assert!(stream.local_addr().is_ok());
    }

    #[test]
    fn connect_bounded_reports_a_refused_peer_without_waiting() {
        // A closed port on the loopback refuses immediately: a dead candidate
        // costs no wait, so the resolver moves to the next candidate at once.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = listener.local_addr().unwrap();
        drop(listener);
        assert!(connect_bounded(dead, Duration::from_secs(5)).is_err());
    }
}
