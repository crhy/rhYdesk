#!/usr/bin/env python3
"""Decode the QR a console screendump carries and print its text.

The Windows host gate pairs a peer from the QR the rhYdesk share window shows
on the console. The QMP screendump is a PPM; this reads it with OpenCV's QR
detector and prints the decoded text on stdout, exiting 1 when no QR is
readable. Several preprocessing variants are tried (raw, upscaled,
thresholded) because a QR seen through a virtual VGA at console scale is not
always crisp enough for the detector on the first pass.

Runs on the system python when OpenCV is importable there; otherwise point
RHYDESK_QR_PYTHON at an interpreter that has it (the gate keeps one under
/media/rhy/data) and this script re-executes itself with it.
"""
import os
import sys

def _load_cv2():
    try:
        import cv2  # noqa: F401
        return cv2
    except ImportError:
        pass
    # A sibling venv the gate provisions for exactly this: re-execute once
    # (the marker stops a loop when the other interpreter lacks cv2 too; a
    # venv's python often resolves to the same system binary).
    venv_py = os.environ.get("RHYDESK_QR_PYTHON", "")
    if venv_py and os.path.exists(venv_py) and os.environ.get("RHYDESK_QR_REEXEC") != "1":
        import subprocess
        env = dict(os.environ, RHYDESK_QR_REEXEC="1")
        raise SystemExit(subprocess.call([venv_py, *sys.argv], env=env))
    sys.stderr.write("no OpenCV: run with an interpreter that has cv2 "
                     "(or set RHYDESK_QR_PYTHON)\n")
    raise SystemExit(2)


def main(argv):
    if len(argv) != 1:
        sys.stderr.write("usage: qr-decode.py SCREEN.ppm\n")
        return 2
    cv2 = _load_cv2()
    path = argv[0]
    img = cv2.imread(path, cv2.IMREAD_GRAYSCALE)
    if img is None:
        sys.stderr.write(f"cannot read {path}\n")
        return 2
    detector = cv2.QRCodeDetector()
    variants = [img]
    # Upscaled: the detector is fiddly at small module sizes.
    h, w = img.shape[:2]
    if max(h, w) < 1600:
        variants.append(cv2.resize(img, None, fx=2, fy=2, interpolation=cv2.INTER_CUBIC))
    # Thresholded: kills the VGA's soft edges.
    _, thresh = cv2.threshold(img, 0, 255, cv2.THRESH_BINARY + cv2.THRESH_OTSU)
    variants.append(thresh)
    if max(h, w) < 1600:
        variants.append(cv2.resize(thresh, None, fx=2, fy=2, interpolation=cv2.INTER_NEAREST))
    for variant in variants:
        try:
            text, points, _ = detector.detectAndDecode(variant)
        except cv2.error:
            continue
        if text:
            print(text)
            return 0
    sys.stderr.write("no QR decoded from the frame\n")
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))