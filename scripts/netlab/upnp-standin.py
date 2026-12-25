#!/usr/bin/env python3
"""miniupnpd stand-in for scripts/netlab.sh (task rz1, issue #41).

The bench uses miniupnpd when present; this is the stand-in written for the
test. It speaks the two pieces of the real wire rhYdesk would use:

  PCP (RFC 6887) on UDP LAN_IP:5351 — opcode 0x01 (ADD_EXTERNAL_IP): the
    standin reads the suggested external port, the internal port and the
    protocol, adds an nftables DNAT rule on the router's WAN, and replies
    with a success response.

  UPnP IGD — SSDP on 239.255.255.250:1900 answering M-SEARCH with a STUP
    header, and a control server on TCP LAN_IP:49152 accepting a SOAP
    AddPortMapping (NewExternalPort, NewInternalPort, NewInternalClient,
    NewProtocol) and adding the same DNAT rule.

Every mapping added prints "PCP MAPPING ext=.. int=.. proto=.." or
"UPnP MAPPING ext=.. int=.. proto=.." so the bench check can prove the
router really opened the port.
"""
import re
import socket
import struct
import subprocess
import sys
import threading

LAN_IP = sys.argv[1]
WAN_IP = sys.argv[2]
NFT = sys.argv[3]


def dnat(proto, ext_port, int_ip, int_port):
    num = {"17": "udp", "6": "tcp"}[proto]
    # Qualify with iifname weth so the mapping only catches WAN-side traffic,
    # like nat_base_rules in netlab.sh. Without it, a node's own outbound SYN
    # to the peer's WAN address gets hairpinned back through this router.
    rule = f"iifname weth {num} dport {ext_port} dnat ip to {int_ip}:{int_port}"
    subprocess.run([NFT, "add", "rule", "inet", "r", "prt", rule], check=True)


def pcp_loop():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind((LAN_IP, 5351))
    while True:
        data, addr = sock.recvfrom(2048)
        if len(data) < 24 or data[0] != 0x02 or data[1] != 0x01:
            continue
        nonce = data[4:12]
        lifetime = struct.unpack(">I", data[12:16])[0]
        proto = data[16]
        ext_port = struct.unpack(">H", data[18:20])[0]
        int_port = struct.unpack(">H", data[22:24])[0]
        if ext_port == 0:
            ext_port = int_port
        dnat(str(proto), ext_port, addr[0], int_port)
        print(f"PCP MAPPING ext={ext_port} int={int_port} proto={proto}", flush=True)
        # RFC 6887 success response, 40 bytes: version, opcode, reserved,
        # nonce echo, lifetime, epoch, millis, external address (the router's
        # WAN address), reserved, mapped port, reserved.
        reply = (
            bytes([0x02, 0x01])
            + b"\x00\x00"
            + nonce
            + struct.pack(">I", lifetime)
            + struct.pack(">I", 0)
            + struct.pack(">I", 0)
            + socket.inet_aton(WAN_IP)
            + b"\x00\x00\x00\x00"
            + struct.pack(">H", ext_port)
            + b"\x00" * 6
        )
        sock.sendto(reply, addr)


def upnp_control():
    tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    tcp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    tcp.bind((LAN_IP, 49152))
    tcp.listen(8)
    while True:
        conn, _ = tcp.accept()
        try:
            request = conn.recv(65536).decode(errors="replace")
        except OSError:
            conn.close()
            continue
        body = request.split("\r\n\r\n", 1)[-1]
        ext = re.search(r"<NewExternalPort>(\d+)</NewExternalPort>", body)
        intra = re.search(r"<NewInternalPort>(\d+)</NewInternalPort>", body)
        client = re.search(r"<NewInternalClient>([\d.]+)</NewInternalClient>", body)
        proto = re.search(r"<NewProtocol>(TCP|UDP)</NewProtocol>", body)
        if ext and intra and client and proto:
            dnat("6" if proto.group(1) == "TCP" else "17", int(ext.group(1)), client.group(1), int(intra.group(1)))
            print(f"UPnP MAPPING ext={ext.group(1)} int={intra.group(1)} proto={proto.group(1)}", flush=True)
        conn.sendall(
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
        )
        conn.close()


def ssdp_loop():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("", 1900))
    sock.setsockopt(
        socket.IPPROTO_IP,
        socket.IP_ADD_MEMBERSHIP,
        socket.inet_aton("239.255.255.250") + socket.inet_aton("0.0.0.0"),
    )
    while True:
        data, addr = sock.recvfrom(2048)
        if b"M-SEARCH" in data:
            reply = (
                "HTTP/1.1 200 OK\r\n"
                "STUP: uuid:rhYdesk-standin\r\n"
                "LOCATION: http://" + LAN_IP + ":49152/desc.xml\r\n"
                "SERVER: rhYdesk-standin/1.0 UPnP/1.0\r\n"
                "EXT:\r\n\r\n"
            )
            sock.sendto(reply.encode(), addr)


if __name__ == "__main__":
    threading.Thread(target=pcp_loop, daemon=True).start()
    threading.Thread(target=upnp_control, daemon=True).start()
    threading.Thread(target=ssdp_loop, daemon=True).start()
    while True:
        threading.Event().wait(3600)