#!/usr/bin/env python3
"""Find text on the phone screen and optionally tap its centre.

Flutter exposes semantics to uiautomator (text and content-desc), so the
accessibility tree is the primary source: it is exact, needs no OCR, and finds
labels tesseract drops. Full-page OCR skips white-on-colour button labels
(a filled button's text is lost in a mixed-content page even when the same
crop reads cleanly), so the screen is then read in overlapping horizontal
strips (psm 6); the plain passes are the last resort.

Adapted for the installed-app acceptance runner (task rd30): the adb path and
the screenshot scratch come from the environment, and find takes --exact for a
whole-line match (a label sharing a sentence with the target text must not
move the tap off it).

Usage:
  tap-text.py find "Continue"               # print matching lines (bbox, centre)
  tap-text.py find "Invitation" --exact     # only a line whose text is exactly that
  tap-text.py tap "Continue"                # tap the best match
  tap-text.py tap "Connect" --rank 1        # tap the Nth match, top-to-bottom

Environment:
  RHYDESK_ADB          adb binary (default: the fleet Android SDK's platform-tools)
  RHYDESK_TAP_SCRATCH  directory for the scratch screenshots (created if absent)
"""
import os
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

ADB = os.environ.get(
    "RHYDESK_ADB", "/media/rhy/data/android-sdk/platform-tools/adb")
SCRATCH = os.environ.get("RHYDESK_TAP_SCRATCH",
                         "/media/rhy/data/rhYdesk-vms/tap-scratch")
SCR = os.path.join(SCRATCH, "screen.png")
STRIP = os.path.join(SCRATCH, "strip.png")
UI_DEV = "/sdcard/rhydesk-tap-ui.xml"
UI_XML = os.path.join(SCRATCH, "ui.xml")
STRIP_H = 520
STRIP_STEP = 400


def screencap():
    os.makedirs(SCRATCH, exist_ok=True)
    with open(SCR, "wb") as fh:
        subprocess.run([ADB, "exec-out", "screencap", "-p"], stdout=fh, check=True)


def uia_dump():
    """Dump the accessibility tree, retrying while the screen is still
    settling (uiautomator refuses to dump mid-animation). Returns the local
    path, or None when no dump is available."""
    for _ in range(2):
        subprocess.run([ADB, "shell", "uiautomator", "dump", UI_DEV],
                       capture_output=True, check=False)
        out = subprocess.run([ADB, "shell", "cat", UI_DEV],
                             capture_output=True, text=True)
        if out.returncode == 0 and "<hierarchy" in out.stdout:
            with open(UI_XML, "w") as fh:
                fh.write(out.stdout)
            return UI_XML
        time.sleep(0.5)
    return None


def uia_lines(path, width, height):
    """One line per node carrying text or a content description, on screen."""
    try:
        root = ET.parse(path).getroot()
    except ET.ParseError:
        return []
    out = []
    for node in root.iter("node"):
        label = (node.get("text") or "").strip() or \
            (node.get("content-desc") or "").strip()
        if not label:
            continue
        m = re.match(r"\[(-?\d+),(-?\d+)\]\[(-?\d+),(-?\d+)\]",
                     node.get("bounds") or "")
        if not m:
            continue
        l, t, r, b = (int(v) for v in m.groups())
        if r <= l or b <= t or l < 0 or t < 0 or r > width or b > height:
            continue
        out.append({"text": label, "bbox": (l, t, r, b),
                    "cx": (l + r) // 2, "cy": (t + b) // 2, "top": t,
                    "conf": 100.0})
    out.sort(key=lambda ln: ln["top"])
    return out


def image_size(path):
    out = subprocess.run(["identify", "-format", "%w %h", path],
                         capture_output=True, text=True, check=True).stdout
    w, h = out.split()
    return int(w), int(h)


def ocr_tsv(path, psm):
    out = subprocess.run(["tesseract", path, "stdout", "--psm", str(psm), "tsv"],
                         capture_output=True, text=True).stdout
    res = []
    for row in out.splitlines()[1:]:
        f = row.split("\t")
        if len(f) < 12:
            continue
        try:
            level = int(f[0])
            conf = float(f[10])
        except ValueError:
            continue
        if level == 5 and conf >= 40 and f[11].strip():
            res.append({
                "group": (int(f[1]), int(f[2]), int(f[3])),
                "left": int(f[6]), "top": int(f[7]),
                "w": int(f[8]), "h": int(f[9]),
                "conf": conf, "text": f[11].strip(),
            })
    return res


def ocr_strips(path):
    """OCR overlapping horizontal strips so no label is missed by page
    segmentation; coordinates are shifted back to the full screen."""
    width, height = image_size(path)
    words = []
    y = 0
    strip = 0
    while y < height:
        h = min(STRIP_H, height - y)
        subprocess.run(["convert", path, "-crop", f"{width}x{h}+0+{y}", "+repage",
                        STRIP], check=True)
        for w in ocr_tsv(STRIP, 6):
            w["top"] += y
            # Group keys are per-strip so two strips never merge lines.
            w["group"] = (strip,) + w["group"]
            words.append(w)
        y += STRIP_STEP
        strip += 1
    return words


def group_lines(ws):
    grouped = {}
    for w in ws:
        grouped.setdefault(w["group"], []).append(w)
    out = []
    for wds in grouped.values():
        text = " ".join(w["text"] for w in wds)
        l = min(w["left"] for w in wds)
        t = min(w["top"] for w in wds)
        r = max(w["left"] + w["w"] for w in wds)
        b = max(w["top"] + w["h"] for w in wds)
        out.append({"text": text, "bbox": (l, t, r, b),
                    "cx": (l + r) // 2, "cy": (t + b) // 2, "top": t,
                    "conf": sum(w["conf"] for w in wds)})
    out.sort(key=lambda ln: ln["top"])
    return out


def dedupe(lines):
    """Strip overlap can report the same line twice; keep the first."""
    seen = []
    out = []
    for ln in lines:
        key = (" ".join(ln["text"].lower().split()), ln["top"] // 30)
        if key in seen:
            continue
        seen.append(key)
        out.append(ln)
    return out


def norm(text):
    return " ".join(text.lower().split())


def find_matches(target, exact=False):
    target = norm(target)
    uia_path = uia_dump()
    if uia_path:
        width, height = image_size(SCR)
        uia = uia_lines(uia_path, width, height)
        if exact:
            hits = [ln for ln in uia if norm(ln["text"]) == target]
        else:
            hits = [ln for ln in uia if target in norm(ln["text"])]
        if hits:
            return hits, "uia"
    strip_words = ocr_strips(SCR)
    if " " not in target:
        # A single word: tap the word itself, not the merged line, so a label
        # sharing a line with a button cannot move the tap off it. With
        # --exact the word must be the whole token, not a fragment of a word.
        if exact:
            word_hits = [{"text": w["text"],
                          "bbox": (w["left"], w["top"], w["left"] + w["w"], w["top"] + w["h"]),
                          "cx": w["left"] + w["w"] // 2,
                          "cy": w["top"] + w["h"] // 2,
                          "top": w["top"], "conf": w["conf"]}
                         for w in strip_words if norm(w["text"]) == target]
        else:
            word_hits = [{"text": w["text"],
                          "bbox": (w["left"], w["top"], w["left"] + w["w"], w["top"] + w["h"]),
                          "cx": w["left"] + w["w"] // 2,
                          "cy": w["top"] + w["h"] // 2,
                          "top": w["top"], "conf": w["conf"]}
                         for w in strip_words if target in norm(w["text"])]
        if word_hits:
            word_hits.sort(key=lambda ln: ln["top"])
            return word_hits, "word"
    attempts = (
        ("strips", dedupe(group_lines(strip_words))),
        ("psm3", group_lines(ocr_tsv(SCR, 3))),
        ("psm11", group_lines(ocr_tsv(SCR, 11))),
    )
    for name, lines in attempts:
        if exact:
            hits = [ln for ln in lines if norm(ln["text"]) == target]
        else:
            hits = [ln for ln in lines if target in norm(ln["text"])]
        if hits:
            return hits, name
    return [], "none"


def main():
    mode = sys.argv[1]
    target = sys.argv[2]
    exact = "--exact" in sys.argv
    rank = 0
    if "--rank" in sys.argv:
        rank = int(sys.argv[sys.argv.index("--rank") + 1])
    screencap()
    hits, source = find_matches(target, exact)
    if not hits:
        print("NO MATCH")
        return 1
    for i, ln in enumerate(hits):
        print(f"[{i}] {ln['text']!r} bbox={ln['bbox']} centre=({ln['cx']},{ln['cy']}) src={source}")
    if mode == "tap":
        ln = hits[min(rank, len(hits) - 1)]
        subprocess.run([ADB, "shell", "input", "tap", str(ln["cx"]), str(ln["cy"])],
                       check=True)
        print(f"tapped ({ln['cx']},{ln['cy']}) on {ln['text']!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main())