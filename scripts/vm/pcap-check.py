#!/usr/bin/env python3
"""Check a LAN pcap against the two-VM gate's isolation rules.

    pcap-check.py FILE.pcap --ips IP_A IP_B

The capture must be non-empty. Every frame is ARP or IPv4. Every IPv4 packet is
unicast between the two allowed addresses (so no multicast, broadcast, or a third
host). No TCP or UDP packet uses port 53. There is no IPv6 (ethertype 0x86dd) and
no other ethertype. Prints a summary and the ports seen, then PASS or every
violation. Exit 0 if every rule holds, 1 if any is violated, 2 on a parse error.
"""
import struct
import sys
from collections import Counter

ETHERTYPE_IPV4 = 0x0800
ETHERTYPE_ARP = 0x0806
ETHERTYPE_IPV6 = 0x86DD
IPPROTO_TCP = 6
IPPROTO_UDP = 17
DNS_PORT = 53


def open_pcap(data):
    """Return (endian, linktype) after validating the global header."""
    if len(data) < 24:
        raise ValueError("file too short for a pcap global header")
    if struct.unpack("<I", data[:4])[0] == 0xA1B2C3D4:
        endian = "<"
    elif struct.unpack(">I", data[:4])[0] == 0xA1B2C3D4:
        endian = ">"
    else:
        raise ValueError("not a pcap file (bad magic)")
    _ver_maj, _ver_min, _tz, _sig, _snaplen, linktype = struct.unpack(
        endian + "HHIIII", data[4:24]
    )
    if linktype != 1:
        raise ValueError(f"unsupported linktype {linktype} (want Ethernet, 1)")
    return endian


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


def main():
    args = sys.argv[1:]
    allowed = set()
    path = None
    i = 0
    while i < len(args):
        if args[i] == "--ips" and i + 2 < len(args):
            allowed = {args[i + 1], args[i + 2]}
            i += 3
        else:
            path = args[i]
            i += 1
    if path is None or len(allowed) != 2:
        print(f"usage: {sys.argv[0]} FILE.pcap --ips IP_A IP_B", file=sys.stderr)
        return 2
    try:
        with open(path, "rb") as f:
            data = f.read()
        endian = open_pcap(data)
    except (OSError, ValueError) as error:
        print(f"cannot read pcap: {error}", file=sys.stderr)
        return 2

    violations = []
    ports = Counter()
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
        if src not in allowed or dst not in allowed:
            violations.append(f"frame {total}: IPv4 {src} -> {dst} outside the allowed pair")
        if proto in (IPPROTO_TCP, IPPROTO_UDP):
            payload = frame[14 + ihl :]
            if len(payload) >= 4:
                sport, dport = struct.unpack(">HH", payload[:4])
                ports[sport] += 1
                ports[dport] += 1
                if sport == DNS_PORT or dport == DNS_PORT:
                    violations.append(
                        f"frame {total}: DNS port 53 in {src} -> {dst} (proto {proto})"
                    )

    if total == 0:
        violations.append("capture is empty")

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