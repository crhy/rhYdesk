#!/usr/bin/env python3
"""Report whether an X keysym is currently pressed on the display.

    key-state.py KEYSYM_NAME

KEYSYM_NAME is an X keysym name such as Shift_L or Control_L. Uses
XKeysymToKeycode and XQueryKeymap, the server-side key state, so it
reports a key that arrived through XTEST (the daemon's input sink) whether the
viewer that sent it is still alive or was killed mid-press. Prints "down" or
"up"; exit 0 when the key is down, 1 when it is up, 2 on a usage or X error.
"""
import ctypes
import ctypes.util
import sys


def main():
    if len(sys.argv) != 2:
        print(f"usage: {sys.argv[0]} KEYSYM_NAME", file=sys.stderr)
        return 2
    lib = ctypes.CDLL(ctypes.util.find_library("X11") or "libX11.so.6")
    lib.XStringToKeysym.restype = ctypes.c_ulong
    lib.XStringToKeysym.argtypes = [ctypes.c_char_p]
    lib.XOpenDisplay.restype = ctypes.c_void_p
    lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
    lib.XKeysymToKeycode.restype = ctypes.c_ubyte
    lib.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    lib.XQueryKeymap.restype = ctypes.c_int
    lib.XQueryKeymap.argtypes = [ctypes.c_void_p, ctypes.c_ubyte * 32]

    keysym = lib.XStringToKeysym(sys.argv[1].encode())
    if keysym == 0:
        print(f"unknown keysym: {sys.argv[1]}", file=sys.stderr)
        return 2
    display = lib.XOpenDisplay(None)
    if not display:
        print("no X display", file=sys.stderr)
        return 2
    keycode = lib.XKeysymToKeycode(display, keysym)
    if keycode == 0:
        print(f"no keycode for {sys.argv[1]}", file=sys.stderr)
        return 2
    keymap = (ctypes.c_ubyte * 32)()
    if lib.XQueryKeymap(display, keymap) == 0:
        print("XQueryKeymap failed", file=sys.stderr)
        return 2
    down = bool(keymap[keycode >> 3] & (1 << (keycode & 7)))
    print("down" if down else "up")
    return 0 if down else 1


if __name__ == "__main__":
    sys.exit(main())