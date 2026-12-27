#!/usr/bin/env python3
"""Issue #5: render the system logos the computer list draws on its screens.

The sources are committed in branding/artwork/distro/: the Simple Icons SVGs
(CC0) for Debian, Ubuntu, Mint, Fedora, Arch, Manjaro, openSUSE, Gentoo,
Devuan, Windows (Font Awesome Free brands, icons CC BY 4.0), Android, Apple and
Tux, plus crhy/spaced's own spaced-icon-fancy.png. No art is drawn from scratch:
this script only rasterises and resizes what is already there (fleet rule 12).

Output (committed): app/assets/logos/<name>.png at 96 px, which is 2x the 48 px
the compact list draws and 4x the 24 px the wide list draws, so the logo stays
sharp at both. The monochrome sources are tinted by the app at draw time, one
colour per theme; the Spaced mark keeps its own colours.

Usage (repo root):  python3 app/scripts/render-distro-logos.py
Needs: rsvg-convert, ImageMagick (magick or convert).
"""
import os
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SRC = os.path.join(REPO, "branding", "artwork", "distro")
OUT = os.path.join(REPO, "app", "assets", "logos")

SIZE = 96

# The SVG sources, in the order the list's table names them.
SVGS = [
    "spaced",
    "debian",
    "ubuntu",
    "linuxmint",
    "fedora",
    "archlinux",
    "manjaro",
    "opensuse",
    "gentoo",
    "devuan",
    "windows",
    "apple",
    "android",
    "linux",
]


def main():
    os.makedirs(OUT, exist_ok=True)
    for name in SVGS:
        svg = os.path.join(SRC, f"{name}.svg")
        png = os.path.join(OUT, f"{name}.png")
        if name == "spaced":
            # crhy/spaced's own mark: resized, never redrawn.
            source = os.path.join(SRC, "spaced.png")
            if not os.path.exists(source):
                sys.exit(f"missing {source}")
            subprocess.run(
                ["magick", source, "-resize", f"{SIZE}x{SIZE}", png],
                check=True,
            )
            continue
        if not os.path.exists(svg):
            sys.exit(f"missing {svg}")
        subprocess.run(
            ["rsvg-convert", "-w", str(SIZE), "-h", str(SIZE), svg, "-o", png],
            check=True,
        )
    print(f"rendered {len(SVGS)} logos into app/assets/logos at {SIZE} px")


if __name__ == "__main__":
    main()