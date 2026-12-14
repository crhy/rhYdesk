#!/usr/bin/env python3
"""Check a pcap against the mesh gate's rules (task rd18).

    mesh-pcap-check.py FILE.pcap --mode mesh-lan --ips IP_A IP_B [--require-udp PORT --require-tcp PORT]
    mesh-pcap-check.py FILE.pcap --mode mesh-wan

mesh-lan (a member's LAN interface during the mesh phase): every IPv4 packet is
unicast between the two members, and the only flows are WireGuard UDP (on the
endpoint port --require-udp names; tailscaled picks it at random, so the gate
reads it from the direct-path proof) and the rhYdesk desk port TCP (21001 by
default). With --require-udp / --require-tcp the capture must also contain at
least one packet on that port - the direct WireGuard path and the session over
the mesh route have to be seen, not just allowed.

mesh-wan (a member's WAN interface): the member has no internet, so every IPv4
packet stays inside the slirp subnet 10.0.2.0/24 or is link-local broadcast or
multicast; no DNS port, no IPv6, no third-party host - no public DERP and no
other relay can appear.

ARP frames are allowed everywhere (they carry no IP). Prints a summary and the
ports seen, then PASS or every violation. Exit 0 if every rule holds, 1 if any
is violated, 2 on a parse error.
"""
import ipaddress
import struct
import sys
from collections import Counter

ETHERTYPE_IPV4 = 0x0800
ETHERTYPE_ARP = 0x0806
ETHERTYPE_IPV6 = 0x86DD
IPPROTO_TCP = 6
IPPROTO_UDP = 17
DNS_PORT = 53
DESK_PORT = 21001
SLIRP_NET = ipaddress.ip_network("10.0.2.0/24")
LINK_LOCAL_MULTICAST = ipaddress.ip_network("224.0.0.0/4")


def open_pcap(data):
    """Return the byte order after validating the global header."""
    if len(data) < 24:
        raise ValueError("file too short for a pcap global header")
    if struct.unpack("<I", data[:4])[0] == 0xA1B2C3D4:
        return "<"
    if struct.unpack(">I", data[:4])[0] == 0xA1B2C3D4:
        return ">"
    raise ValueError("not a pcap file (bad magic)")


def iter_packets(data, endian):
    pos = 24
    while pos + 16 <= len(data):
        _sec, _usec, incl_len, _orig_len = struct.unpack(endian + "IIII", data[pos : pos + 16])
        pos += 16
        if pos + incl_len > len(data):
            raise ValueError("truncated packet record")
        yield data[pos : pos + incl_len]
        pos += incl_len


def ipv4_address(raw):
    return ".".join(str(byte) for byte in raw)


def is_broadcast_or_multicast(address):
    return address == ipaddress.ip_address("255.255.255.255") or address in LINK_LOCAL_MULTICAST


def main():
    args = sys.argv[1:]
    mode = None
    path = None
    allowed = set()
    require_udp = None
    require_tcp = None
    i = 0
    while i < len(args):
        if args[i] == "--mode" and i + 1 < len(args):
            mode = args[i + 1]
            i += 2
        elif args[i] == "--ips" and i + 2 < len(args):
            allowed = {args[i + 1], args[i + 2]}
            i += 3
        elif args[i] == "--require-udp" and i + 1 < len(args):
            require_udp = int(args[i + 1])
            i += 2
        elif args[i] == "--require-tcp" and i + 1 < len(args):
            require_tcp = int(args[i + 1])
            i += 2
        else:
            path = args[i]
            i += 1
    if path is None or mode not in ("mesh-lan", "mesh-wan"):
        print(f"usage: {sys.argv[0]} FILE.pcap --mode mesh-lan --ips IP_A IP_B "
              "[--require-udp PORT --require-tcp PORT] | --mode mesh-wan", file=sys.stderr)
        return 2
    if mode == "mesh-lan" and len(allowed) != 2:
        print("mesh-lan needs --ips IP_A IP_B", file=sys.stderr)
        return 2
    try:
        with open(path, "rb") as handle:
            data = handle.read()
        endian = open_pcap(data)
    except (OSError, ValueError) as error:
        print(f"cannot read pcap: {error}", file=sys.stderr)
        return 2

    violations = []
    ports = Counter()
    udp_ports = Counter()
    tcp_ports = Counter()
    total = 0
    arp = 0
    ipv4 = 0
    for frame in iter_packets(data, endian):
        total += 1
        if len(frame) < 14:
            violations.append(f"frame {total}: shorter than an Ethernet header")
            continue
        ethertype = struct.unpack(">H", frame[12:14])[0]
        if ethertype == ETHERTYPE_ARP:
            arp += 1
            continue
        if ethertype == ETHERTYPE_IPV6:
            violations.append(f"frame {total}: IPv6 ethertype 0x86dd")
            continue
        if ethertype != ETHERTYPE_IPV4:
            violations.append(f"frame {total}: unexpected ethertype 0x{ethertype:04x}")
            continue
        ipv4 += 1
        if len(frame) < 14 + 20:
            violations.append(f"frame {total}: truncated IPv4 header")
            continue
        version_ihl = frame[14]
        if version_ihl >> 4 != 4:
            violations.append(f"frame {total}: not IPv4 (version {version_ihl >> 4})")
            continue
        ihl = (version_ihl & 0x0F) * 4
        if len(frame) < 14 + ihl:
            violations.append(f"frame {total}: truncated IPv4 options")
            continue
        proto = frame[14 + 9]
        src = ipv4_address(frame[14 + 12 : 14 + 16])
        dst = ipv4_address(frame[14 + 16 : 14 + 20])
        if mode == "mesh-lan":
            if src not in allowed or dst not in allowed:
                violations.append(f"frame {total}: IPv4 {src} -> {dst} outside the allowed pair")
        else:
            src_net = ipaddress.ip_address(src)
            dst_net = ipaddress.ip_address(dst)
            inside = src_net in SLIRP_NET and dst_net in SLIRP_NET
            local = is_broadcast_or_multicast(src_net) or is_broadcast_or_multicast(dst_net)
            if not inside and not local:
                violations.append(f"frame {total}: IPv4 {src} -> {dst} leaves the slirp subnet")
        if proto in (IPPROTO_TCP, IPPROTO_UDP):
            payload = frame[14 + ihl :]
            if len(payload) >= 4:
                sport, dport = struct.unpack(">HH", payload[:4])
                ports[sport] += 1
                ports[dport] += 1
                if proto == IPPROTO_UDP:
                    udp_ports[sport] += 1
                    udp_ports[dport] += 1
                else:
                    tcp_ports[sport] += 1
                    tcp_ports[dport] += 1
                if sport == DNS_PORT or dport == DNS_PORT:
                    violations.append(
                        f"frame {total}: DNS port 53 in {src} -> {dst} (proto {proto})"
                    )
                if mode == "mesh-lan":
                    wireguard = (
                        proto == IPPROTO_UDP
                        and require_udp is not None
                        and (sport == require_udp or dport == require_udp)
                    )
                    desk = proto == IPPROTO_TCP and (
                        sport == DESK_PORT or dport == DESK_PORT
                    )
                    if not (wireguard or desk):
                        violations.append(
                            f"frame {total}: flow {src}:{sport} -> {dst}:{dport} is not "
                            "WireGuard UDP or the desk port on the mesh"
                        )

    if total == 0:
        violations.append("capture is empty")
    if require_udp is not None and udp_ports.get(require_udp, 0) == 0:
        violations.append(f"no UDP port {require_udp} packet: no direct WireGuard path was seen")
    if require_tcp is not None and tcp_ports.get(require_tcp, 0) == 0:
        violations.append(f"no TCP port {require_tcp} packet: no session over the mesh was seen")

    print(f"packets: {total} (ARP {arp}, IPv4 {ipv4})")
    if ports:
        seen = ", ".join(f"{port}x{count}" for port, count in sorted(ports.items()))
        print(f"ports seen: {seen}")
    if violations:
        print("FAIL")
        for violation in violations[:50]:
            print(f"  {violation}")
        if len(violations) > 50:
            print(f"  ... and {len(violations) - 50} more")
        return 1
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())