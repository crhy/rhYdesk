#!/usr/bin/env python3
"""Raw IPv4 sniffer for the netlab middle network (task dp2 step 8).

Binds an AF_PACKET socket on one interface and prints one line per IPv4 packet:
`<src> -> <dst> proto <n> len <bytes>`. Run it inside the `internet` namespace on
the bridge that joins the routers' WANs, scoped to the window you care about, and
read back which addresses actually talked.

  --iface br0 --out FILE [--duration SECS]
"""
import argparse
import socket
import struct
import sys
import time

AF_PACKET = 17
ETHERTYPE_IPV4 = 0x0800


def parse_ipv4(packet):
    # Ethernet header is 14 bytes; the IP header starts there.
    if len(packet) < 34:
        return None
    ihl = packet[14] & 0x0F
    if ihl < 5:
        return None
    src = socket.inet_ntoa(packet[26:30])
    dst = socket.inet_ntoa(packet[30:34])
    proto = packet[23]
    note = ""
    if proto == 1 and len(packet) >= 35:
        # An ICMP error names the protocol and port of the packet it quotes.
        inner = packet[14 + ihl + 8:]
        if len(inner) >= 8:
            note = f" icmp={packet[34]}/{packet[35]} quoted_udp={socket.inet_ntoa(inner[12:16])}:{struct.unpack('>H', inner[14:16])[0]}->{socket.inet_ntoa(inner[16:20])}:{struct.unpack('>H', inner[18:20])[0]}"
    elif proto == 17 and len(packet) >= 42:
        payload = packet[14 + ihl + 8:]
        if len(payload) <= 200:
            note = " udp=" + payload.hex()
    return src, dst, proto, len(packet), note


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--iface", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--duration", type=float, default=0)
    args = ap.parse_args()

    sock = socket.socket(AF_PACKET, socket.SOCK_RAW, socket.htons(ETHERTYPE_IPV4))
    sock.bind((args.iface, 0))
    if args.duration > 0:
        sock.settimeout(args.duration)

    with open(args.out, "w") as out:
        deadline = time.time() + args.duration if args.duration > 0 else None
        while True:
            try:
                packet, _ = sock.recvfrom(2048)
            except socket.timeout:
                break
            except OSError:
                break
            parsed = parse_ipv4(packet)
            if parsed:
                src, dst, proto, length, note = parsed
                out.write(f"{src} -> {dst} proto {proto} len {length}{note}\n")
                out.flush()
            if deadline and time.time() >= deadline:
                break


if __name__ == "__main__":
    main()