#!/usr/bin/env python3
"""miniupnpd stand-in for scripts/netlab.sh (task rz1, issue #41).

The bench uses miniupnpd when present; this is the stand-in written for the
test. It speaks the real wire rhYdesk uses (issue #44):

  PCP (RFC 6887) on UDP LAN_IP:5351 — version byte 2, opcode 0x01 (MAP): the
    60-byte request carries the client's IPv4-mapped address in the 24-byte
    header, then a 12-byte nonce, protocol + reserved, the internal and
    suggested external ports and the 16-byte suggested external address. The
    standin reads the suggested external port, the internal port and the
    protocol, adds an nftables DNAT rule on the router's WAN, and replies with
    the 60-byte success response (opcode 0x81, result code 0).

  NAT-PMP (RFC 6886) on the same UDP LAN_IP:5351 — version byte 0 tells it
    apart from PCP: opcode 0 is the public address request (2 bytes, answer
    opcode 128 with the WAN address), opcodes 1/2 are the UDP/TCP mapping
    requests (12 bytes with the lifetime, answer opcode 128+x with the mapped
    external port).

  UPnP IGD — SSDP on 239.255.255.250:1900 answering M-SEARCH with a STUP
    header whose LOCATION carries the description path, and a control server
    on TCP LAN_IP:49152 serving that description (a WANIPConnection service
    block with its controlURL) and a SOAP AddPortMapping (NewExternalPort,
    NewInternalPort, NewInternalClient, NewProtocol) adding the DNAT rule.

Every mapping added prints "PCP MAPPING ext=.. int=.. proto=..",
"NATPMP MAPPING ext=.. int=.. proto=.." or "UPnP MAPPING ext=.. int=..
proto=.." so the bench check can prove the router really opened the port.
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


def v4_mapped(addr):
    return b"\x00" * 10 + b"\xff\xff" + socket.inet_aton(addr)


def pcp_loop():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind((LAN_IP, 5351))
    while True:
        data, addr = sock.recvfrom(2048)
        if not data:
            continue
        if data[0] == 2:
            pcp_request(sock, data, addr)
        elif data[0] == 0:
            natpmp_request(sock, data, addr)


def pcp_request(sock, data, addr):
    if len(data) < 60 or data[1] != 0x01:
        return
    nonce = data[24:36]
    lifetime = struct.unpack(">I", data[4:8])[0]
    proto = data[36]
    int_port = struct.unpack(">H", data[40:42])[0]
    ext_port = struct.unpack(">H", data[42:44])[0]
    if ext_port == 0:
        ext_port = int_port
    dnat(str(proto), ext_port, addr[0], int_port)
    print(f"PCP MAPPING ext={ext_port} int={int_port} proto={proto}", flush=True)
    # RFC 6887 MAP success response, 60 bytes: version, 0x81, reserved,
    # result code 0, lifetime, epoch, 12 reserved bytes, nonce echo, protocol +
    # reserved, internal port, assigned external port, assigned external
    # address (the router's WAN address, IPv4-mapped).
    reply = (
        bytes([0x02, 0x81, 0x00, 0x00])
        + struct.pack(">I", lifetime)
        + struct.pack(">I", 0)
        + b"\x00" * 12
        + nonce
        + bytes([proto, 0, 0, 0])
        + struct.pack(">H", int_port)
        + struct.pack(">H", ext_port)
        + v4_mapped(WAN_IP)
    )
    sock.sendto(reply, addr)


def natpmp_request(sock, data, addr):
    if len(data) < 2:
        return
    opcode = data[1]
    if opcode == 0:
        # Public address request: answer opcode 128, result 0, epoch, WAN IP.
        reply = bytes([0x00, 0x80]) + struct.pack(">H", 0) + struct.pack(">I", 0) + socket.inet_aton(WAN_IP)
        sock.sendto(reply, addr)
        return
    if opcode in (1, 2) and len(data) >= 12:
        int_port = struct.unpack(">H", data[4:6])[0]
        ext_port = struct.unpack(">H", data[6:8])[0]
        lifetime = struct.unpack(">I", data[8:12])[0]
        if ext_port == 0:
            ext_port = int_port
        dnat(str(6 if opcode == 2 else 17), ext_port, addr[0], int_port)
        proto = "TCP" if opcode == 2 else "UDP"
        print(f"NATPMP MAPPING ext={ext_port} int={int_port} proto={proto}", flush=True)
        # RFC 6886 mapping response: version, 128+opcode, result 0, epoch,
        # internal port, mapped external port, lifetime.
        reply = (
            bytes([0x00, 128 + opcode])
            + struct.pack(">H", 0)
            + struct.pack(">I", 0)
            + struct.pack(">H", int_port)
            + struct.pack(">H", ext_port)
            + struct.pack(">I", lifetime)
        )
        sock.sendto(reply, addr)


DESCRIPTION = (
    "<?xml version=\"1.0\"?>\n"
    "<root><device>\n"
    "<service>\n"
    "<serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType>\n"
    "<controlURL>/WANCommonInterfaceConfigControl</controlURL>\n"
    "</service>\n"
    "<service>\n"
    "<serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>\n"
    "<controlURL>/WANIPConnectionControl</controlURL>\n"
    "</service>\n"
    "</device></root>\n"
)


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
        head, _, body = request.partition("\r\n\r\n")
        if head.startswith("GET"):
            payload = DESCRIPTION.encode()
            conn.sendall(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: "
                + str(len(payload)).encode()
                + b"\r\n\r\n"
                + payload
            )
            conn.close()
            continue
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