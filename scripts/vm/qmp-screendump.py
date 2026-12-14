#!/usr/bin/env python3
"""Take one QMP screendump of a running QEMU VM, as a P6 PPM on the host.

    qmp-screendump.py QMP_SOCKET OUT.ppm

QEMU 11 rejects the flat ``{"execute":"screendump","filename":...}`` form
("QMP input member 'filename' is unexpected"); the filename must be nested
under ``arguments``. The dump is written by the QEMU process, so OUT.ppm is a
host path. Exit 0 on success, 1 on any QMP error.
"""
import json
import socket
import sys


def _command(conn, payload):
    """Send one QMP command and return the first return-or-error message."""
    conn.sendall((json.dumps(payload) + "\n").encode())
    buffer = b""
    while True:
        chunk = conn.recv(65536)
        if not chunk:
            raise SystemExit("QMP socket closed")
        buffer += chunk
        for line in buffer.split(b"\n"):
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if message.get("return") is not None or "error" in message:
                return message


def main():
    if len(sys.argv) != 3:
        print(f"usage: {sys.argv[0]} QMP_SOCKET OUT.ppm", file=sys.stderr)
        return 2
    sock_path, out_path = sys.argv[1], sys.argv[2]
    conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    conn.settimeout(15)
    conn.connect(sock_path)
    conn.recv(65536)  # the greeting banner

    greeting = _command(conn, {"execute": "qmp_capabilities"})
    if "error" in greeting:
        print(f"capabilities failed: {greeting['error']}", file=sys.stderr)
        return 1

    dump = _command(
        conn,
        {"execute": "screendump", "arguments": {"filename": out_path}},
    )
    if "error" in dump:
        print(f"screendump failed: {dump['error']}", file=sys.stderr)
        return 1
    print("screendump ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())