//! The host's interface addresses: the share QR hints the CLI renders and the
//! endpoint hints the daemon offers a controller after a verified handshake
//! (design 04, "Find a route"). Linux lists every interface (getifaddrs);
//! other systems (Windows) report the addresses the OS routes from (see
//! [`route_addresses`]), so their QR still carries a LAN address.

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
    /// Whether this is a temporary (privacy) address: it rotates, so a hint
    /// built from it stops being true when the address changes.
    pub temporary: bool,
}

/// The addresses a hint may carry: up, not loopback, not unspecified, and
/// routable. A link-local IPv6 address has no scope inside a [`std::net::SocketAddr`],
/// so it is skipped: it is not a concrete address another PC can dial. A
/// temporary (privacy) address loses to a stable address of the same
/// interface: the stable one is the hint that stays true.
pub fn usable_interface_addresses(addresses: &[InterfaceAddress]) -> Vec<IpAddr> {
    let kept: Vec<&InterfaceAddress> = addresses
        .iter()
        .filter(|iface| iface.up && !iface.loopback)
        .filter(|iface| !iface.addr.is_unspecified())
        .filter(|iface| match iface.addr {
            IpAddr::V4(v4) => !v4.is_link_local(),
            IpAddr::V6(v6) => !v6.is_unicast_link_local(),
        })
        .collect();
    kept.iter()
        .filter(|iface| {
            !iface.temporary
                || !kept
                    .iter()
                    .any(|other| other.name == iface.name && !other.temporary)
        })
        .map(|iface| iface.addr)
        .collect()
}

/// Every usable interface address of this host, for the share QR hints and the
/// daemon's post-handshake endpoint hints.
pub fn interface_addresses() -> Vec<IpAddr> {
    usable_interface_addresses(&raw_interface_addresses())
}

/// Whether an address is inside the rhYdesk mesh: Headscale hands tailnet
/// members addresses from 100.64.0.0/10 (the CGNAT range), the block other
/// members dial from anywhere. Task rd57: the phone checks its own addresses
/// against this to tell "the computer is unreachable" from "this phone is not
/// on the mesh yet".
pub fn is_mesh_address(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]),
        IpAddr::V6(_) => false,
    }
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
                temporary: entry.ifa_flags & (libc::IFA_F_TEMPORARY as libc::c_uint) != 0,
            });
        }
        node = entry.ifa_next;
    }
    // SAFETY: head is the list getifaddrs filled; it is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The interface addresses on systems without getifaddrs (Windows): the
/// addresses the OS would send from. Issue #19 follow-up: a Windows host's
/// share QR carried no address at all, so the phone had nowhere to connect.
#[cfg(not(target_os = "linux"))]
fn raw_interface_addresses() -> Vec<InterfaceAddress> {
    route_addresses()
        .into_iter()
        .map(|addr| InterfaceAddress {
            name: String::from("route"),
            addr,
            up: true,
            loopback: addr.is_loopback(),
            temporary: false,
        })
        .collect()
}

/// The local address the OS picks for an outbound route, per IP family. A UDP
/// `connect` only selects a route and a source address: no packet is sent.
/// The targets are documentation addresses (RFC 5737 / RFC 3849) that nothing
/// answers. A host without a route for a family simply yields no address.
pub fn route_addresses() -> Vec<IpAddr> {
    use std::net::UdpSocket;
    // The default route (the LAN), and the mesh: 100.100.100.100 is Tailscale's
    // own service address, routed only through the tailnet interface, so on a
    // host joined to the rhYdesk mesh (Headscale) it yields the 100.64.x.x
    // address other members dial from anywhere. Without a tailnet it follows
    // the default route and is deduplicated.
    let probes = [
        ("0.0.0.0:0", "192.0.2.1:9"),
        ("0.0.0.0:0", "100.100.100.100:9"),
        ("[::]:0", "[2001:db8::1]:9"),
    ];
    let mut out = Vec::new();
    for (bind, target) in probes {
        let Ok(socket) = UdpSocket::bind(bind) else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        if let Ok(local) = socket.local_addr() {
            let addr = local.ip();
            if !addr.is_unspecified() && !addr.is_loopback() && !out.contains(&addr) {
                out.push(addr);
            }
        }
    }
    out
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

    #[test]
    fn route_addresses_are_concrete_addresses_another_pc_can_dial() {
        // Every system with a default route (CI, a desk PC) has at least one;
        // whatever comes back is never a wildcard or the loopback.
        for addr in route_addresses() {
            assert!(!addr.is_unspecified() && !addr.is_loopback(), "{addr}");
        }
    }

    /// Issue #19 follow-up: the Windows host's share QR carried no address.
    /// The Windows CI runner has a default route, so its hints are not empty.
    #[cfg(windows)]
    #[test]
    fn a_windows_host_has_at_least_one_hint_address() {
        assert!(!interface_addresses().is_empty());
    }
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
                temporary: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: Ipv4Addr::new(10, 0, 0, 5).into(),
                up: true,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: IpAddr::from(Ipv6Addr::UNSPECIFIED),
                up: true,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1).into(),
                up: true,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "eth1".into(),
                addr: Ipv4Addr::new(10, 0, 1, 5).into(),
                up: false,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "wlan0".into(),
                addr: Ipv4Addr::new(192, 168, 1, 5).into(),
                up: true,
                loopback: false,
                temporary: false,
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

    /// A temporary (privacy) address rotates, so a hint built from it stops
    /// being true: when the interface also carries a stable address, the
    /// temporary one is dropped from the hints. Alone, it is still usable.
    #[test]
    fn a_temporary_address_loses_to_the_stable_address_of_its_interface() {
        let stable = Ipv6Addr::new(0xfd10, 0, 0, 0, 0, 0, 0, 5);
        let privacy = Ipv6Addr::new(0xfd10, 0, 0, 0, 0, 0, 0, 9);
        let ifaces = vec![
            InterfaceAddress {
                name: "eth0".into(),
                addr: stable.into(),
                up: true,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "eth0".into(),
                addr: privacy.into(),
                up: true,
                loopback: false,
                temporary: true,
            },
            InterfaceAddress {
                name: "wlan0".into(),
                addr: privacy.into(),
                up: true,
                loopback: false,
                temporary: true,
            },
        ];
        assert_eq!(
            usable_interface_addresses(&ifaces),
            vec![IpAddr::from(stable), IpAddr::from(privacy)],
            "eth0 keeps only its stable address; wlan0's temporary one stands alone"
        );
    }

    /// Task rd57: the mesh range is exactly 100.64.0.0/10, the CGNAT block
    /// Headscale hands tailnet members.
    #[test]
    fn is_mesh_address_covers_exactly_the_cgnat_mesh_range() {
        assert!(is_mesh_address(Ipv4Addr::new(100, 64, 0, 1).into()));
        assert!(is_mesh_address(Ipv4Addr::new(100, 127, 255, 255).into()));
        assert!(!is_mesh_address(Ipv4Addr::new(100, 63, 255, 255).into()));
        assert!(!is_mesh_address(Ipv4Addr::new(100, 128, 0, 0).into()));
        assert!(!is_mesh_address(Ipv4Addr::new(10, 0, 0, 5).into()));
        assert!(!is_mesh_address(Ipv6Addr::LOCALHOST.into()));
    }

    /// Task rd57: a tailnet member's 100.64.x.x address is a usable hint, so
    /// the share QR carries it next to the LAN address.
    #[test]
    fn the_mesh_address_survives_the_usable_hint_filter() {
        let ifaces = vec![
            InterfaceAddress {
                name: "tailscale0".into(),
                addr: IpAddr::from(Ipv4Addr::new(100, 64, 0, 1)),
                up: true,
                loopback: false,
                temporary: false,
            },
            InterfaceAddress {
                name: "wlan0".into(),
                addr: IpAddr::from(Ipv4Addr::new(192, 168, 1, 5)),
                up: true,
                loopback: false,
                temporary: false,
            },
        ];
        let usable = usable_interface_addresses(&ifaces);
        assert!(usable.contains(&IpAddr::from(Ipv4Addr::new(100, 64, 0, 1))));
    }

    /// Task rd57: a host on the mesh offers its 100.64.x.x address to the
    /// share QR. The Windows hints come from [`route_addresses`]; the Linux
    /// ones from getifaddrs - on a tailnet-joined host both carry the mesh
    /// address, so the phone's QR never depends on which platform built it.
    #[test]
    fn a_host_on_the_mesh_offers_its_mesh_address_to_the_share_hints() {
        let Some(mesh) = route_addresses()
            .into_iter()
            .find(|addr| is_mesh_address(*addr))
        else {
            // The host is not on the tailnet: there is no mesh address to offer.
            return;
        };
        assert!(
            interface_addresses().contains(&mesh),
            "the routable mesh address {mesh} is missing from the share hints"
        );
    }
}
