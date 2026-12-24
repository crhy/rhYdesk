#!/usr/bin/env python3
"""Count key events a display receives, for the rk5 soak.

    xkey-listen.py SECONDS

Connects to $DISPLAY, selects KeyPressMask on the root window and counts
KeyPress and KeyRelease events for SECONDS seconds, printing
"keypress=N keyrelease=M". The daemon's input sink injects XTEST events on the
host display, so a count proves the viewer's typing and clicks really arrived.
"""
import ctypes
import ctypes.util
import os
import select
import sys
import time


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: xkey-listen.py SECONDS", file=sys.stderr)
        return 2
    seconds = int(sys.argv[1])
    lib = ctypes.CDLL(ctypes.util.find_library("X11") or "libX11.so.6")
    lib.XOpenDisplay.restype = ctypes.c_void_p
    lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
    lib.XDefaultRootWindow.restype = ctypes.c_ulong
    lib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    lib.XSelectInput.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong]
    lib.XConnectionNumber.restype = ctypes.c_int
    lib.XConnectionNumber.argtypes = [ctypes.c_void_p]
    lib.XNextEvent.restype = ctypes.c_int
    lib.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    lib.XFlush.argtypes = [ctypes.c_void_p]

    display = lib.XOpenDisplay(os.environ.get("DISPLAY", "").encode())
    if not display:
        print("xkey-listen: cannot open $DISPLAY", file=sys.stderr)
        return 2
    root = lib.XDefaultRootWindow(display)
    # KeyPressMask | KeyReleaseMask (0x2 | 0x4)
    lib.XSelectInput(display, root, 0x6)
    lib.XFlush(display)
    fd = lib.XConnectionNumber(display)
    buf = ctypes.create_string_buffer(96)  # an XEvent is large enough
    press = release = 0
    # XEvent: type is the first int16; KeyPress=2, KeyRelease=3.
    deadline = time.monotonic() + seconds
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        ready, _, _ = select.select([fd], [], [], remaining)
        if not ready:
            break
        # XNextEvent needs a buffer the size of an XEvent (96+ bytes on 64-bit).
        event = ctypes.create_string_buffer(256)
        if not lib.XNextEvent(display, event):
            break
        kind = ctypes.cast(event, ctypes.POINTER(ctypes.c_int16))[0]
        if kind == 2:
            press += 1
        elif kind == 3:
            release += 1
    print(f"keypress={press} keyrelease={release}")
    return 0


if __name__ == "__main__":
    sys.exit(main())