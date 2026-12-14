#!/usr/bin/env python3
"""Capture live traffic on one interface into a standard pcap file.

    guest-pcap.py IFACE OUT.pcap [SECS] [PID_FILE]

Runs on the guest as root (AF_PACKET needs root). SECS is the maximum capture
length in seconds; 0 or omitted means run until terminated. PID_FILE, when
given, receives this process's PID so a controller can stop it with a plain
``kill`` (no pattern match, no self-match risk). Every packet is flushed
immediately, so a capture ended with SIGTERM/SIGINT is still a valid pcap. The
linktype is Ethernet (1). Exit 0 on a clean stop, 1 on a socket error.
"""
import os
import signal
import socket
import struct
import sys
import time

STOP = {"flag": False}


def _on_signal(_signum, _frame):
    STOP["flag"] = True


def main():
    args = sys.argv[1:]
    if len(args) < 2:
        print(f"usage: {sys.argv[0]} IFACE OUT.pcap [SECS] [PID_FILE]", file=sys.stderr)
        return 2
    iface, out_path = args[0], args[1]
    secs = float(args[2]) if len(args) > 2 and args[2] not in ("", "0") else 0.0
    pid_file = args[3] if len(args) > 3 else None

    signal.signal(signal.SIGTERM, _on_signal)
    signal.signal(signal.SIGINT, _on_signal)

    if pid_file:
        with open(pid_file, "w") as f:
            f.write(str(os.getpid()))

    # ETH_P_ALL (3) receives every ethertype on the interface; protocol 0 does
    # not capture on this kernel.
    sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
    sock.bind((iface, 0))
    # A short receive timeout so the stop flag is checked often: a blocking
    # recvfrom would be restarted after SIGTERM (PEP 475) and the capture would
    # not end until the next packet arrived.
    sock.settimeout(0.5)

    deadline = time.time() + secs if secs > 0 else None
    captured = 0
    try:
        with open(out_path, "wb") as out:
            # pcap global header: magic, version 2.4, thiszone 0, sigfigs 0,
            # snaplen 65535, linktype 1 (Ethernet).
            out.write(struct.pack("<IHHIIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, 1))
            out.flush()
            while not STOP["flag"]:
                if deadline is not None and time.time() >= deadline:
                    break
                try:
                    data, _addr = sock.recvfrom(65535)
                except socket.timeout:
                    continue
                except OSError:
                    break
                moment = time.time()
                sec = int(moment)
                usec = int((moment - sec) * 1_000_000)
                out.write(struct.pack("<IIII", sec, usec, len(data), len(data)))
                out.write(data)
                out.flush()
                captured += 1
    finally:
        sock.close()
    print(f"captured {captured} packets to {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())