#!/usr/bin/env python3
"""Assert a PPM screenshot is not a blank screen.

    screen-check.py FILE.ppm [--min-mean N] [--min-nonblack N]

A VM that boots with its display blanked captures a black desktop, and a
fidelity check against another black image would pass for the wrong reason.
This exits 0 only when the image is bright enough and has enough non-black
pixels to be a real desktop; 1 when it is blank, 2 on a usage or parse error.
"""
import sys

MIN_MEAN = 4.0
MIN_NONBLACK = 50_000


def main() -> int:
    args = sys.argv[1:]
    min_mean, min_nonblack = MIN_MEAN, MIN_NONBLACK
    path = None
    i = 0
    while i < len(args):
        if args[i] == "--min-mean" and i + 1 < len(args):
            try:
                min_mean = float(args[i + 1])
            except ValueError:
                print("invalid --min-mean", file=sys.stderr)
                return 2
            i += 2
        elif args[i] == "--min-nonblack" and i + 1 < len(args):
            try:
                min_nonblack = int(args[i + 1])
            except ValueError:
                print("invalid --min-nonblack", file=sys.stderr)
                return 2
            i += 2
        elif not args[i].startswith("-"):
            path = args[i]
            i += 1
        else:
            print(f"unknown option {args[i]}", file=sys.stderr)
            return 2
    if path is None:
        print("usage: screen-check.py FILE.ppm [--min-mean N] [--min-nonblack N]", file=sys.stderr)
        return 2

    try:
        from PIL import Image
        import numpy as np
    except ImportError as error:
        print(f"PIL is required: {error}", file=sys.stderr)
        return 2

    try:
        pixels = np.array(Image.open(path).convert("L"))
    except Exception as error:
        print(f"cannot read {path}: {error}", file=sys.stderr)
        return 2
    if pixels.size == 0:
        print(f"{path} has no pixels", file=sys.stderr)
        return 1

    mean = float(pixels.mean())
    nonblack = int((pixels > 8).sum())
    print(f"mean {mean:.2f} (min {min_mean}), non-black {nonblack} (min {min_nonblack})")
    if mean < min_mean or nonblack < min_nonblack:
        print(f"{path} is a blank screen", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())