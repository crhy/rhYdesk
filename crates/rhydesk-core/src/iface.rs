//! The host's interface addresses: the share QR hints the CLI renders and the
//! endpoint hints the daemon offers a controller after a verified handshake
//! (design 04, "Find a route"). Only Linux is a target; elsewhere there are no
//! hints and the caller falls back to explicit addresses.

use std::net::IpAddr;
#[cfg(target_os = "linux")]
use std::net::{Ipv4Addr, Ipv6Addr};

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

/// The addresses a hint may carry: up, not loopback, not unspecified, and
/// routable. A link-local IPv6 address has no scope inside a [`std::net::SocketAddr`],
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

/// Every usable interface address of this host, for the share QR hints and the
/// daemon's post-handshake endpoint hints.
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
    use std::net::{Ipv4Addr, Ipv6Addr};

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
}
