#!/usr/bin/env python3
"""Count key events a display delivers to a focused window, for the soak.

    xkey-listen.py SECONDS

Connects to $DISPLAY, creates and focuses its own window - the same pattern the
repository's X tests use (a mapped, focused window receives the injected keys,
where the bare root window of a windowless Xvfb does not) - then reads events
with xev, which observes reliably where a raw ctypes XNextEvent loop does not.
The daemon's input sink injects XTEST events on the host display, so a count
proves the viewer's typing and clicks really arrived. Prints
"keypress=N keyrelease=M".
"""
import ctypes
import ctypes.util
import os
import subprocess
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
    lib.XCreateSimpleWindow.restype = ctypes.c_ulong
    lib.XCreateSimpleWindow.argtypes = [
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_ulong,
        ctypes.c_ulong,
    ]
    lib.XSelectInput.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong]
    lib.XMapWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    lib.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    lib.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]

    display = lib.XOpenDisplay(os.environ.get("DISPLAY", "").encode())
    if not display:
        print("xkey-listen: cannot open $DISPLAY", file=sys.stderr)
        return 2
    root = lib.XDefaultRootWindow(display)
    window = lib.XCreateSimpleWindow(display, root, 40, 40, 300, 200, 0, 0, 0)
    # KeyPressMask | KeyReleaseMask | ButtonPressMask | ButtonReleaseMask
    lib.XSelectInput(display, window, 0x6 | 0x4 | 0x8)
    lib.XMapWindow(display, window)
    lib.XSync(display, 0)
    lib.XSetInputFocus(display, window, 2, 0)  # RevertToParent, as the repo's tests
    lib.XSync(display, 0)

    # xev runs until killed after `seconds`; its stdout is the event log.
    xev = subprocess.Popen(
        ["timeout", str(seconds), "xev", "-id", str(window)],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    out, _ = xev.communicate()
    press = out.count("KeyPress")
    release = out.count("KeyRelease")
    print(f"keypress={press} keyrelease={release}")
    return 0


if __name__ == "__main__":
    sys.exit(main())