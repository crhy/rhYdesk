#!/usr/bin/env python3
"""Structural similarity (SSIM) between two P6 PPM images.

    ssim.py LEFT.ppm RIGHT.ppm [--min 0.9] [--selftest]

This is the two-VM gate's frame-fidelity check: the frame a controller decodes
from the peer must look like the peer's own QMP screendump. Grayscale SSIM with
an 11-tap Gaussian window (sigma 1.5), the Wang et al. formulation, with
C1 = (0.01*255)^2 and C2 = (0.03*255)^2. The Gaussian is a separable
reflect-padded sliding filter, so no scipy is needed. Prints the mean SSIM.
Exit 0 when the value is >= --min, 1 when it is below, 2 on a usage or parse
error. --selftest verifies the filter against brute force and the identity case.
"""
import sys

import numpy as np

L = 255.0
C1 = (0.01 * L) ** 2
C2 = (0.03 * L) ** 2
SIGMA = 1.5


def _kernel(sigma):
    radius = int(3.0 * sigma + 0.5)
    x = np.arange(-radius, radius + 1, dtype=np.float64)
    k = np.exp(-(x * x) / (2.0 * sigma * sigma))
    return k / k.sum()


def gaussian_filter(img, sigma=SIGMA):
    """Separable reflect-padded Gaussian blur, same shape as the input.

    out[Y, X] = sum_ij k[i] k[j] pad[Y+i, X+j], centered on img[Y, X] because
    the kernel is symmetric (its weighted center is index r, and pad[Y+r, X+r]
    is img[Y, X]). No crop is needed.
    """
    k = _kernel(sigma)
    r = (len(k) - 1) // 2
    pad = np.pad(img, r, mode="reflect")
    h, w = img.shape
    vert = np.zeros((h, w + 2 * r), dtype=np.float64)
    for i in range(len(k)):
        vert += k[i] * pad[i:i + h, :]
    out = np.zeros((h, w), dtype=np.float64)
    for j in range(len(k)):
        out += k[j] * vert[:, j:j + w]
    return out


def read_ppm(path):
    """Read a P6 PPM (maxval 255) and return a float64 RGB array (H, W, 3)."""
    with open(path, "rb") as f:
        data = f.read()
    pos = 0
    tokens = []
    while len(tokens) < 4:
        while pos < len(data):
            c = data[pos]
            if c in (32, 9, 10, 13):
                pos += 1
            elif c == 35:  # '#' comment runs to end of line
                while pos < len(data) and data[pos] not in (10, 13):
                    pos += 1
            else:
                break
        if pos >= len(data):
            raise ValueError("truncated header")
        start = pos
        while pos < len(data) and data[pos] not in (32, 9, 10, 13, 35):
            pos += 1
        tokens.append(data[start:pos])
    if tokens[0] != b"P6":
        raise ValueError(f"not a P6 PPM (magic {tokens[0]!r})")
    width = int(tokens[1])
    height = int(tokens[2])
    maxval = int(tokens[3])
    if maxval != 255:
        raise ValueError(f"unsupported maxval {maxval}")
    pos += 1  # the single whitespace character after the header
    rgb = np.frombuffer(data[pos:pos + width * height * 3], dtype=np.uint8)
    if rgb.size != width * height * 3:
        raise ValueError("truncated pixel data")
    return rgb.reshape(height, width, 3).astype(np.float64)


def to_grayscale(rgb):
    return 0.299 * rgb[..., 0] + 0.587 * rgb[..., 1] + 0.114 * rgb[..., 2]


def ssim(left, right):
    x = to_grayscale(left)
    y = to_grayscale(right)
    mu_x = gaussian_filter(x)
    mu_y = gaussian_filter(y)
    # The variance terms already are the sigma^2 of the standard formula, so the
    # denominator adds them directly rather than squaring them again.
    var_x = gaussian_filter(x * x) - mu_x * mu_x
    var_y = gaussian_filter(y * y) - mu_y * mu_y
    cov_xy = gaussian_filter(x * y) - mu_x * mu_y
    num = (2 * mu_x * mu_y + C1) * (2 * cov_xy + C2)
    den = (mu_x ** 2 + mu_y ** 2 + C1) * (var_x + var_y + C2)
    return float((num / den).mean())


def _selftest():
    const = np.full((32, 32), 128.0)
    if not np.allclose(gaussian_filter(const), 128.0, atol=1e-9):
        print("selftest fail: a constant image must blur to itself", file=sys.stderr)
        return 1
    rng = np.random.default_rng(7)
    small = rng.random((20, 20)) * 255
    k = _kernel(SIGMA)
    r = (len(k) - 1) // 2
    pad = np.pad(small, r, mode="reflect")
    ref = np.zeros_like(small)
    for i in range(len(k)):
        for j in range(len(k)):
            ref += k[i] * k[j] * pad[i:i + 20, j:j + 20]
    if not np.allclose(gaussian_filter(small), ref, atol=1e-9):
        print("selftest fail: gaussian_filter differs from brute force", file=sys.stderr)
        return 1
    img = np.stack([small, small, small], axis=-1)
    identity = ssim(img, img)
    if abs(identity - 1.0) >= 1e-9:
        print(f"selftest fail: ssim(x, x) must be 1 (got {identity})", file=sys.stderr)
        return 1
    other = rng.random((20, 20, 3)) * 255
    if ssim(img, other) >= 0.999:
        print("selftest fail: ssim of different images must be below 1", file=sys.stderr)
        return 1
    print("ssim selftest ok")
    return 0


def main():
    args = sys.argv[1:]
    if "--selftest" in args:
        return _selftest()
    min_ssim = 0.9
    positional = []
    i = 0
    while i < len(args):
        if args[i] == "--min" and i + 1 < len(args):
            min_ssim = float(args[i + 1])
            i += 2
        else:
            positional.append(args[i])
            i += 1
    if len(positional) != 2:
        print(f"usage: {sys.argv[0]} LEFT.ppm RIGHT.ppm [--min 0.9]", file=sys.stderr)
        return 2
    try:
        left = read_ppm(positional[0])
        right = read_ppm(positional[1])
    except (OSError, ValueError) as error:
        print(f"cannot read PPM: {error}", file=sys.stderr)
        return 2
    if left.shape != right.shape:
        print(f"dimension mismatch: {left.shape} vs {right.shape}", file=sys.stderr)
        return 2
    value = ssim(left, right)
    print(f"SSIM {value:.6f}")
    return 0 if value >= min_ssim else 1


if __name__ == "__main__":
    sys.exit(main())