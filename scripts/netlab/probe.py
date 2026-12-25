#!/usr/bin/env python3
"""NAT behaviour probe for scripts/netlab.sh (task rz1, issue #41).

One file, two roles:

  --role server --bind IP --udp UDPPORT --tcp TCPPORT
      Runs in the internet namespace. Replies "OBS <src>" to a PING (the
      observed source proves the NAT mapping), fires CMD tests, echoes
      b"PONG" on TCP so a UDP-blocked router can still be shown to pass TCP.

  --role node --server IP:UDPPORT --server IP:UDPPORT --server IP:UDPPORT
      --local-port N [--tcp-check IP:TCPPORT] [--udp-dead IP:UDPPORT]
      Runs inside a NAT. Binds one local socket, sends PING to the first two
      servers to learn both mappings, fires six filter tests from the three
      servers, then classifies the NAT per the RFC 3489 / STUN behaviour
      types: cone, restricted cone, port-restricted cone, symmetric.

Test set (node sends PING to S1 then S2, so the last contacted peers are S1:5000 and S2:5000):
  T1  S1:5000    -> mapping1   (exact peer of mapping1)
  T2  S2:5000    -> mapping2   (exact peer of mapping2)
  T3  S3:5000    -> mapping1   (stranger IP, never sent to)
  T4  S1:ephemeral -> mapping1 (same IP, different port)
  T5  S2:5000    -> mapping1   (peer of mapping2 aimed at mapping1)
  T6  S1:5000    -> mapping2   (peer of mapping1 aimed at mapping2)

Classification:
  mappings differ (endpoint-dependent mapping)        -> symmetric
  same mapping, T3 arrives                            -> full cone
  same mapping, T4 arrives (IP filter, port free)     -> restricted cone
  same mapping, T4 blocked (exact IP:port filter)     -> port-restricted cone
"""
import argparse
import socket
import sys
import time


def recv_obs(sock, timeout=2.0):
    sock.settimeout(timeout)
    try:
        data, addr = sock.recvfrom(2048)
    except socket.timeout:
        return None, None
    if data.startswith(b"OBS "):
        ip, _, port = data[4:].decode().partition(":")
        return ip, int(port)
    return None, None


def run_server(bind_ip, udp_port, tcp_port):
    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    udp.bind((bind_ip, udp_port))
    tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    tcp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    tcp.bind((bind_ip, tcp_port))
    tcp.listen(16)

    def tcp_loop():
        while True:
            try:
                conn, _ = tcp.accept()
            except OSError:
                return
            try:
                conn.recv(4096)
                conn.sendall(b"PONG")
            except OSError:
                pass
            conn.close()

    import threading

    threading.Thread(target=tcp_loop, daemon=True).start()
    while True:
        try:
            data, addr = udp.recvfrom(2048)
        except OSError:
            return
        if data.startswith(b"TAG "):
            # Send the tag from the listening socket (source = bind_ip:udp_port).
            _, dst, tag = data.split(b" ", 2)
            ip, _, port = dst.decode().partition(":")
            udp.sendto(tag, (ip, int(port)))
        elif data.startswith(b"TAGP "):
            # Send the tag from a fresh ephemeral source port (same IP, new port).
            _, dst, tag = data.split(b" ", 2)
            ip, _, port = dst.decode().partition(":")
            sender = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            sender.bind((bind_ip, 0))
            sender.sendto(tag, (ip, int(port)))
        elif data == b"PING":
            udp.sendto(f"OBS {addr[0]}:{addr[1]}".encode(), addr)


def get_map(udp, server, tries=8):
    """PING a server and read its OBS, retrying to beat ARP/NAT startup races."""
    for _ in range(tries):
        udp.sendto(b"PING", server)
        m = recv_obs(udp)
        if m[0]:
            return m
        time.sleep(0.4)
    return (None, None)


def run_node(servers, local_port, tcp_check, udp_dead):
    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    udp.bind(("0.0.0.0", local_port))

    s1, s2, s3 = servers
    map1 = get_map(udp, s1)
    map2 = get_map(udp, s2)
    print(f"MAP1 {map1[0]}:{map1[1]}" if map1[0] else "MAP1 none")
    print(f"MAP2 {map2[0]}:{map2[1]}" if map2[0] else "MAP2 none")
    if not map1[0] or not map2[0]:
        print("CLASS no-reply")
    else:
        eim = map1[0] == map2[0] and map1[1] == map2[1]
        print(f"EIM {'yes' if eim else 'no'}")

        m1 = f"{map1[0]}:{map1[1]}"
        m2 = f"{map2[0]}:{map2[1]}"
        # Fire the six tests. Tags come back to the node's bound local socket.
        udp.sendto(f"TAG {m1} T1".encode(), s1)
        udp.sendto(f"TAG {m2} T2".encode(), s2)
        udp.sendto(f"TAG {m1} T3".encode(), s3)
        udp.sendto(f"TAGP {m1} T4".encode(), s1)
        udp.sendto(f"TAG {m1} T5".encode(), s2)
        udp.sendto(f"TAG {m2} T6".encode(), s1)

        arrived = set()
        udp.settimeout(1.5)
        deadline = time.time() + 1.5
        while time.time() < deadline:
            try:
                data, _ = udp.recvfrom(2048)
            except socket.timeout:
                continue
            tag = data.decode(errors="replace").strip()
            if tag in ("T1", "T2", "T3", "T4", "T5", "T6"):
                arrived.add(tag)
        for t in ("T1", "T2", "T3", "T4", "T5", "T6"):
            print(f"{t} {'yes' if t in arrived else 'no'}")

        if not eim:
            print("CLASS symmetric")
        elif "T3" in arrived:
            print("CLASS cone")
        elif "T4" in arrived:
            print("CLASS restricted")
        else:
            print("CLASS port-restricted")

    if tcp_check:
        ip, _, port = tcp_check.partition(":")
        try:
            s = socket.create_connection((ip, int(port)), timeout=3)
            s.sendall(b"PING")
            reply = s.recv(64)
            print("TCP OK" if reply == b"PONG" else "TCP BAD-REPLY")
            s.close()
        except OSError as exc:
            print(f"TCP FAIL {exc}")

    if udp_dead:
        ip, _, port = udp_dead.partition(":")
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("0.0.0.0", 0))
        probe.sendto(b"PING", (ip, int(port)))
        probe.settimeout(2.0)
        try:
            probe.recvfrom(2048)
            print("UDP ALIVE")
        except socket.timeout:
            print("UDP DEAD")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--role", required=True, choices=["server", "node"])
    ap.add_argument("--bind")
    ap.add_argument("--udp", type=int)
    ap.add_argument("--tcp", type=int)
    ap.add_argument("--server", action="append", default=[])
    ap.add_argument("--local-port", type=int, default=40000)
    ap.add_argument("--tcp-check")
    ap.add_argument("--udp-dead")
    args = ap.parse_args()
    if args.role == "server":
        run_server(args.bind, args.udp, args.tcp)
    else:
        servers = [tuple(s.rsplit(":", 1)) for s in args.server]
        servers = [(ip, int(port)) for ip, port in servers]
        run_node(servers, args.local_port, args.tcp_check, args.udp_dead)


if __name__ == "__main__":
    main()