#!/usr/bin/env python3
"""rd45: render every rhYdesk icon from the committed SVG sources.

The sources are branding/artwork/rhYdesk-Logo.svg (the mark: two titanium
loops joined by a blue connection on a navy tile) and the two wordmarks. No
art is drawn from scratch: this script only restrokes and recrops the
existing path data (fleet rule 12).

Outputs (all committed):
  packaging/icons/hicolor/<size>/apps/rhydesk.png    Linux set, 16-512
  packaging/icons/hicolor/scalable/apps/rhYdesk.svg  the source mark
  app/windows/runner/resources/app_icon.ico          multi-size 16-256
  app/android/app/src/main/res/mipmap-*/ic_launcher.png            legacy
  app/android/app/src/main/res/mipmap-*/ic_launcher_foreground.png adaptive
  app/android/app/src/main/res/mipmap-*/ic_launcher_monochrome.png themed
  fastlane/metadata/android/en-US/images/icon.png    512 store icon
  app/assets/brand/wordmark-{dark,light}.png         in-app wordmarks
  app/assets/brand/mark.png                          the bare mark, 96 px
  app/assets/brand/connection.webp                   first-run/empty-state art

Small sizes (<= 48 px) use the small-size variant: the same mark with
thicker strokes and the blue connection emphasised, because at 16-48 px the
original 18/256 stroke renders under 3.4 px and the two loops read as a
paperclip (rhY's warn). The variant is derived, never a redesign: same path
data, strokes 24->34 (shadow), 18->26 (metal), 7->12 (connection, solid
brighter blue), 3->5 (highlight). The wider strokes push the mark bbox to
x[34,223] y[19,236], which still clears the tile's 68 px rounded corners.

Usage (repo root):  python3 app/scripts/render-brand-icons.py
Needs: rsvg-convert, ImageMagick (magick or convert).
"""
import os
import re
import shutil
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SRC = os.path.join(REPO, "branding", "artwork", "rhYdesk-Logo.svg")

HICOLOR = os.path.join(REPO, "packaging", "icons", "hicolor")
ANDROID_RES = os.path.join(REPO, "app", "android", "app", "src", "main", "res")
FASTLANE_ICON = os.path.join(
    REPO, "fastlane", "metadata", "android", "en-US", "images", "icon.png"
)
WINDOWS_ICO = os.path.join(REPO, "app", "windows", "runner", "resources", "app_icon.ico")
BRAND_ASSETS = os.path.join(REPO, "app", "assets", "brand")
WORDMARK_DARK = os.path.join(REPO, "branding", "artwork", "rhYdesk-Wordmark-Dark.svg")
WORDMARK_LIGHT = os.path.join(REPO, "branding", "artwork", "rhYdesk-Wordmark-Light.svg")
CONNECTION_SRC = os.path.join(REPO, "branding", "artwork", "rhYdesk-Connection.png")

# The four loop <path> tags of the mark, in draw order: dark shadow halo
# (stroke 24), metal gradient (18), the blue connection (7), the bright
# highlight (3). The tile is a <rect>, so it never matches. The halo carries
# its own transform, which the restroking below keeps verbatim.
PATH_RE = re.compile(r'<path d="[^"]+"[^>]*/>')

TILE = (
    '<rect x="5" y="5" width="246" height="246" rx="68" fill="url(#tile)" '
    'stroke="#55718d" stroke-width="2"/>'
    '<rect x="11" y="11" width="234" height="234" rx="63" fill="none" '
    'stroke="#c5e6ff" stroke-opacity=".08"/>'
)

DEFS = (
    '<defs>'
    '<linearGradient id="metal" x1="20%" y1="0%" x2="80%" y2="100%">'
    '<stop stop-color="#f4fbff"/><stop offset=".24" stop-color="#8ca5bd"/>'
    '<stop offset=".47" stop-color="#e3effb"/><stop offset=".7" stop-color="#58718c"/>'
    '<stop offset="1" stop-color="#b8d4eb"/></linearGradient>'
    '<linearGradient id="light" x1="0%" y1="100%" x2="100%" y2="0%">'
    '<stop stop-color="#5284f2"/><stop offset=".48" stop-color="#72d9ff"/>'
    '<stop offset=".7" stop-color="#dcfaff"/><stop offset="1" stop-color="#88acff"/>'
    '</linearGradient>'
    '<linearGradient id="tile" x2=".8" y2="1">'
    '<stop stop-color="#192d49"/><stop offset="1" stop-color="#080f1d"/>'
    '</linearGradient></defs>'
)

# The mark bbox with the full strokes is x[39,218] y[24,231], centre
# (128.5, 127.5); the tile is centred on (128, 128), so every group
# transform below scales about the loop centre.
LOOP_CX, LOOP_CY = 128.5, 127.5

# Stroke widths: (shadow halo, metal, connection, highlight).
FULL = (24, 18, 7, 3)
SMALL = (34, 26, 12, 5)


def restroke(tag, width, stroke):
    tag = re.sub(r'stroke-width="\d+"', f'stroke-width="{width}"', tag)
    return re.sub(r'stroke="[^"]+"', f'stroke="{stroke}"', tag)


def loops(tags, widths, *, connection_color=None, mono=False):
    """The four loop tags, restroked as asked (transforms preserved)."""
    out = []
    for i, tag in enumerate(tags):
        if mono:
            stroke = "#ffffff"
        elif i == 0:
            stroke = "#020814"
        elif i == 1:
            stroke = "url(#metal)"
        elif i == 2:
            stroke = connection_color or "url(#light)"
        else:
            stroke = "#dbf8ff"
        out.append(restroke(tag, widths[i], stroke))
    return "".join(out)


def tile_icon(tags, widths, *, connection_color=None):
    """The full tile icon: navy tile + the mark centred in it."""
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256">'
        + DEFS + TILE + "<g>"
        + loops(tags, widths, connection_color=connection_color)
        + "</g></svg>"
    )


def bare_mark(tags, widths, *, scale, connection_color=None, mono=False):
    """The mark alone (no tile), centred in a 108x108 canvas."""
    transform = (
        f'translate(54 54) scale({scale}) '
        f'translate({-LOOP_CX} {-LOOP_CY})'
    )
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108">'
        + DEFS + f'<g transform="{transform}">'
        + loops(tags, widths, connection_color=connection_color, mono=mono)
        + "</g></svg>"
    )


def render_svg(svg_body, out_png, width, height=None):
    tmp = out_png + ".tmp.svg"
    with open(tmp, "w") as fh:
        fh.write(svg_body)
    subprocess.run(
        [
            "rsvg-convert",
            "-w",
            str(width),
            "-h",
            str(height or width),
            tmp,
            "-o",
            out_png,
        ],
        check=True,
    )
    os.remove(tmp)


def main():
    with open(SRC) as fh:
        source = fh.read()
    tags = PATH_RE.findall(source)
    if len(tags) != 4:
        sys.exit(f"expected 4 loop paths in the logo, found {len(tags)}")

    magick = shutil.which("magick") or shutil.which("convert")
    if not magick:
        sys.exit("ImageMagick (magick/convert) is required")

    small_svg = tile_icon(tags, SMALL, connection_color="#86dcff")
    full_svg = tile_icon(tags, FULL)

    # The adaptive foreground and the themed-icon monochrome layer: the mark
    # alone, restroked with the small-size widths, scaled so the shadow halo
    # bbox (189x217 with the 34 px stroke) fills the 66 dp safe zone:
    # 66/217 = 0.3042.
    fg_scale = 66.0 / 217.0
    foreground = bare_mark(tags, SMALL, scale=fg_scale, connection_color="#86dcff")
    monochrome = bare_mark(tags, SMALL, scale=fg_scale, mono=True)

    scratch = os.path.join(REPO, "build", "rd45", "icons")
    os.makedirs(scratch, exist_ok=True)

    # ---- Linux hicolor: the small variant at <= 48 px, the mark above.
    for size in (16, 22, 24, 32, 48):
        out = os.path.join(HICOLOR, f"{size}x{size}", "apps")
        os.makedirs(out, exist_ok=True)
        render_svg(small_svg, os.path.join(out, "rhydesk.png"), size)
    for size in (64, 96, 128, 192, 256, 512):
        out = os.path.join(HICOLOR, f"{size}x{size}", "apps")
        os.makedirs(out, exist_ok=True)
        render_svg(full_svg, os.path.join(out, "rhydesk.png"), size)
    scalable = os.path.join(HICOLOR, "scalable", "apps")
    os.makedirs(scalable, exist_ok=True)
    shutil.copyfile(SRC, os.path.join(scalable, "rhYdesk.svg"))

    # ---- Windows: one multi-size .ico, small variant for the small sizes.
    ico_parts = []
    for size in (16, 24, 32, 48, 64, 128, 256):
        png = os.path.join(scratch, f"win-{size}.png")
        render_svg(small_svg if size <= 48 else full_svg, png, size)
        ico_parts.append(png)
    subprocess.run([magick, *ico_parts, WINDOWS_ICO], check=True)

    # ---- Android: legacy launcher PNGs (pre-API 26) from the tile icon.
    for density, size in {"mdpi": 48, "hdpi": 72, "xhdpi": 96, "xxhdpi": 144,
                          "xxxhdpi": 192}.items():
        out = os.path.join(ANDROID_RES, f"mipmap-{density}")
        os.makedirs(out, exist_ok=True)
        render_svg(small_svg if size <= 48 else full_svg,
                   os.path.join(out, "ic_launcher.png"), size)

    # ---- Android: adaptive foreground + monochrome at every density
    # (108 dp base: 108, 162, 216, 324, 432 px).
    for density, size in {"mdpi": 108, "hdpi": 162, "xhdpi": 216,
                          "xxhdpi": 324, "xxxhdpi": 432}.items():
        out = os.path.join(ANDROID_RES, f"mipmap-{density}")
        os.makedirs(out, exist_ok=True)
        render_svg(foreground, os.path.join(out, "ic_launcher_foreground.png"), size)
        render_svg(monochrome, os.path.join(out, "ic_launcher_monochrome.png"), size)

    # ---- fastlane store icon.
    render_svg(full_svg, FASTLANE_ICON, 512)

    # ---- In-app brand assets (rd45 step 3): the wordmarks for the two
    # themes (Dark lettering on the dark theme, Light on the light theme),
    # the bare mark for the session bar and sidebar, and the connection art
    # for the first-run/empty state, downscaled from the 1.7 MB source.
    os.makedirs(BRAND_ASSETS, exist_ok=True)
    render_svg(open(WORDMARK_DARK).read(),
               os.path.join(BRAND_ASSETS, "wordmark-dark.png"), 1800, 512)
    render_svg(open(WORDMARK_LIGHT).read(),
               os.path.join(BRAND_ASSETS, "wordmark-light.png"), 1800, 512)
    render_svg(bare_mark(tags, SMALL, scale=96.0 / 217.0, connection_color="#86dcff"),
               os.path.join(BRAND_ASSETS, "mark.png"), 96)
    subprocess.run(
        [
            magick,
            CONNECTION_SRC,
            "-resize",
            "836x471",
            "-quality",
            "88",
            os.path.join(BRAND_ASSETS, "connection.webp"),
        ],
        check=True,
    )

    print("rendered: hicolor 16-512 + scalable, app_icon.ico, "
          "mipmap ic_launcher/foreground/monochrome, fastlane icon, "
          "app brand assets")


if __name__ == "__main__":
    main()