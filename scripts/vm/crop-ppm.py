#!/usr/bin/env python3
"""Crop a rectangle out of a P6 PPM image.

    crop-ppm.py IN.ppm X Y W H OUT.ppm

Reads a binary P6 PPM (header comments allowed), writes the rectangle
[X, X+W) x [Y, Y+H) as a new P6 PPM. A rectangle outside the image, a
negative size or a maxval other than 255 is an error. Exit 0 on success,
2 on a usage or parse error.
"""
import sys


def read_ppm(path):
    with open(path, "rb") as handle:
        data = handle.read()
    if not data.startswith(b"P6"):
        raise ValueError("not a P6 PPM")
    pos = 2
    fields = []
    while len(fields) < 3:
        while pos < len(data):
            char = data[pos:pos + 1]
            if char in (b" ", b"\t", b"\r", b"\n"):
                pos += 1
            elif char == b"#":
                while pos < len(data) and data[pos:pos + 1] not in (b"\r", b"\n"):
                    pos += 1
            else:
                break
        start = pos
        while pos < len(data) and data[pos:pos + 1] not in (b" ", b"\t", b"\r", b"\n", b"#"):
            pos += 1
        if pos == start:
            raise ValueError("truncated header")
        fields.append(data[start:pos])
    width, height, maxval = (int(field) for field in fields)
    if maxval != 255:
        raise ValueError(f"maxval is {maxval}, expected 255")
    # Exactly one whitespace byte separates the header from the raster.
    if pos < len(data) and data[pos:pos + 1] in (b" ", b"\t", b"\r", b"\n"):
        pos += 1
    pixels = data[pos:pos + width * height * 3]
    if len(pixels) != width * height * 3:
        raise ValueError("truncated pixel data")
    return width, height, pixels


def main():
    args = sys.argv[1:]
    if len(args) != 6:
        print(f"usage: {sys.argv[0]} IN.ppm X Y W H OUT.ppm", file=sys.stderr)
        return 2
    try:
        x, y, width, height = (int(value) for value in args[1:5])
    except ValueError:
        print("X Y W H must be integers", file=sys.stderr)
        return 2
    if width <= 0 or height <= 0:
        print("W and H must be positive", file=sys.stderr)
        return 2
    try:
        img_width, img_height, pixels = read_ppm(args[0])
    except (OSError, ValueError) as error:
        print(f"cannot read {args[0]}: {error}", file=sys.stderr)
        return 2
    if x < 0 or y < 0 or x + width > img_width or y + height > img_height:
        print(f"rectangle {x} {y} {width} {height} is outside "
              f"{img_width}x{img_height}", file=sys.stderr)
        return 2
    stride = img_width * 3
    rows = bytearray()
    for row in range(y, y + height):
        start = row * stride + x * 3
        rows += pixels[start:start + width * 3]
    with open(args[5], "wb") as handle:
        handle.write(f"P6\n{width} {height}\n255\n".encode())
        handle.write(rows)
    return 0


if __name__ == "__main__":
    sys.exit(main())