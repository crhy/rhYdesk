#!/usr/bin/env python3
"""rd45: prove the rhYdesk theme keeps WCAG AA contrast.

Parses app/lib/src/theme.dart (the palette lives there, nowhere else) and
checks every text/background pair the app actually renders:

  text / muted on surface and card   >= 4.5:1  (WCAG AA normal text)
  onAccent on accent                 >= 4.5:1  (button labels)
  accent on surface and card         >= 3.0:1  (WCAG AA UI components)

Exits non-zero with the failing pair if any ratio misses, so a palette drift
fails the gate.

Usage (repo root):  python3 scripts/check-theme-contrast.py
"""
import re
import sys

THEME = "app/lib/src/theme.dart"


def lum(rgb):
    def lin(c):
        c /= 255.0
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4

    r, g, b = (lin(x) for x in rgb)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def ratio(a, b):
    la, lb = lum(a), lum(b)
    if la < lb:
        la, lb = lb, la
    return (la + 0.05) / (lb + 0.05)


def parse(hex8):
    # 0xAARRGGBB: the RGB bytes are at offsets 4, 6, 8.
    return tuple(int(hex8[i:i + 2], 16) for i in (4, 6, 8))


def main():
    with open(THEME) as fh:
        source = fh.read()
    # final surface = Color(dark ? 0xFF...... : 0xFF......);
    pairs = {
        name: (parse(dark), parse(light))
        for name, dark, light in re.findall(
            r"final (\w+) =\s*Color\(dark \? (0x[0-9a-fA-F]{8}) : (0x[0-9a-fA-F]{8})\)",
            source,
        )
    }
    for needed in ("surface", "card", "text", "muted", "accent", "onAccent"):
        if needed not in pairs:
            sys.exit(f"theme.dart no longer defines '{needed}' - update this script")

    failures = []
    for side, index in (("dark", 0), ("light", 1)):
        surf = pairs["surface"][index]
        crd = pairs["card"][index]
        acc = pairs["accent"][index]
        on_acc = pairs["onAccent"][index]
        txt = pairs["text"][index]
        mut = pairs["muted"][index]
        checks = [
            ("text on surface", txt, surf, 4.5),
            ("text on card", txt, crd, 4.5),
            ("muted on surface", mut, surf, 4.5),
            ("muted on card", mut, crd, 4.5),
            ("onAccent on accent", on_acc, acc, 4.5),
            ("accent on surface", acc, surf, 3.0),
            ("accent on card", acc, crd, 3.0),
        ]
        for label, a, b, minimum in checks:
            got = ratio(a, b)
            if got < minimum:
                failures.append(f"{side}: {label} {got:.2f}:1 < {minimum}:1")

    if failures:
        print("WCAG AA contrast failures:")
        for line in failures:
            print("  " + line)
        sys.exit(1)
    print("theme contrast: all pairs pass WCAG AA")


if __name__ == "__main__":
    main()