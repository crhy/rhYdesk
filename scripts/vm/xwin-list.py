#!/usr/bin/env python3
"""List every window below the root with its absolute geometry and name.

    xwin-list.py

Prints one tab-separated line per window: ID, absolute X, absolute Y, width,
height, parent window ID, window name (empty when unset). Coordinates are
relative to the root window, so a caller can crop a screenshot around a window
the window manager decorated or moved. The caller diffs two listings taken
before and after launching a program to find the window that program opened;
the parent ID lets it tell a reparented client (parent is a new window manager
frame) from the frame itself (parent is the old root). Exit 0 on success,
2 when no display answers.
"""
import ctypes
import ctypes.util
import sys

Window = ctypes.c_ulong


def main():
    lib = ctypes.CDLL(ctypes.util.find_library("X11") or "libX11.so.6")
    lib.XOpenDisplay.restype = ctypes.c_void_p
    lib.XOpenDisplay.argtypes = [ctypes.c_char_p]
    lib.XDefaultRootWindow.restype = Window
    lib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    lib.XGetGeometry.restype = ctypes.c_int
    lib.XGetGeometry.argtypes = [
        ctypes.c_void_p, Window, ctypes.POINTER(Window),
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint),
        ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint),
    ]
    lib.XTranslateCoordinates.restype = ctypes.c_int
    lib.XTranslateCoordinates.argtypes = [
        ctypes.c_void_p, Window, Window,
        ctypes.c_int, ctypes.c_int,
        ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(Window),
    ]
    lib.XFetchName.restype = ctypes.c_int
    lib.XFetchName.argtypes = [ctypes.c_void_p, Window, ctypes.POINTER(ctypes.c_char_p)]
    lib.XQueryTree.restype = ctypes.c_int
    lib.XQueryTree.argtypes = [
        ctypes.c_void_p, Window, ctypes.POINTER(Window), ctypes.POINTER(Window),
        ctypes.POINTER(ctypes.POINTER(Window)), ctypes.POINTER(ctypes.c_uint),
    ]

    display = lib.XOpenDisplay(None)
    if not display:
        print("no X display", file=sys.stderr)
        return 2
    root = lib.XDefaultRootWindow(display)

    parent = {root: 0}
    stack = [root]
    while stack:
        window = stack.pop()
        if window != root:
            geo_root = Window()
            x, y = ctypes.c_int(), ctypes.c_int()
            width, height = ctypes.c_uint(), ctypes.c_uint()
            border, depth = ctypes.c_uint(), ctypes.c_uint()
            lib.XGetGeometry(
                display, window, ctypes.byref(geo_root), ctypes.byref(x),
                ctypes.byref(y), ctypes.byref(width), ctypes.byref(height),
                ctypes.byref(border), ctypes.byref(depth),
            )
            # This Xlib dereferences child_return unconditionally, so it gets
            # real storage even though only the coordinates are read.
            abs_x, abs_y, child = ctypes.c_int(), ctypes.c_int(), Window()
            lib.XTranslateCoordinates(
                display, window, root, 0, 0,
                ctypes.byref(abs_x), ctypes.byref(abs_y), ctypes.byref(child),
            )
            name = ctypes.c_char_p()
            lib.XFetchName(display, window, ctypes.byref(name))
            title = name.value.decode("utf-8", "replace") if name.value else ""
            print(f"{window}\t{abs_x.value}\t{abs_y.value}\t"
                  f"{width.value}x{height.value}\t{parent.get(window, 0)}\t{title}")
        # This Xlib dereferences root_return and parent_return unconditionally,
        # so both out-parameters get real storage even though only children
        # and count are read.
        out_root, out_parent = Window(), Window()
        children = ctypes.POINTER(Window)()
        count = ctypes.c_uint()
        if lib.XQueryTree(display, window, ctypes.byref(out_root),
                          ctypes.byref(out_parent), ctypes.pointer(children),
                          ctypes.byref(count)):
            for i in range(count.value):
                parent[children[i]] = window
            stack.extend(children[i] for i in range(count.value))
    return 0


if __name__ == "__main__":
    sys.exit(main())