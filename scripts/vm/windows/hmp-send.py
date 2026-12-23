#!/usr/bin/env python3
"""hmp-send.py (task rd47): type text into a QEMU guest through its HMP socket.

HMP only knows key names, and the names for punctuation are not the punctuation
itself ("colon" is rejected; the US layout wants shift-semicolon). This helper
maps plain text onto those names so the gate scripts can drive guest shells
without a serial console. Usage:

    hmp-send.py <hmp-socket> <text-to-type>

The guest keyboard layout must be US, which the Windows setup environment is.
"""
import socket
import sys
import time

PLAIN = {
    " ": "spc", "\n": "ret", "\r": "ret", "\t": "tab",
    ".": "dot", ",": "comma", ";": "semicolon", "/": "slash",
    "\\": "backslash", "-": "minus", "=": "equal", "'": "apostrophe",
    "*": "asterisk", "[": "bracket_left", "]": "bracket_right",
}
SHIFTED = {
    ":": "shift-semicolon", '"': "shift-apostrophe", "(": "shift-9",
    ")": "shift-0", "_": "shift-minus", "+": "shift-equal",
    "<": "shift-comma", ">": "shift-dot", "?": "shift-slash",
    "|": "shift-backslash", "!": "shift-1", "@": "shift-2", "#": "shift-3",
    "$": "shift-4", "%": "shift-5", "^": "shift-6", "&": "shift-7",
    "{": "shift-bracket_left", "}": "shift-bracket_right",
    "~": "shift-grave_accent",
}


def key_names(text):
    names = []
    for ch in text:
        if ch in PLAIN:
            names.append(PLAIN[ch])
        elif ch in SHIFTED:
            names.append(SHIFTED[ch])
        elif ch.isalnum() and ch.isascii():
            names.append(("shift-" if ch.isupper() else "") + ch.lower())
        else:
            raise ValueError(f"no HMP key name for {ch!r}")
    return names


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    sock_path, text = sys.argv[1], sys.argv[2]
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(5)
    s.connect(sock_path)
    s.recv(65536)
    for name in key_names(text):
        s.sendall(f"sendkey {name}\n".encode())
        time.sleep(0.03)
        try:
            s.recv(65536)
        except socket.timeout:
            pass
    s.close()


if __name__ == "__main__":
    main()