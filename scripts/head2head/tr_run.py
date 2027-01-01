#!/usr/bin/env python3
"""TailRemote side of the head-to-head harness (issue #31).

Drives a headless Chrome running the TailRemote web viewer against a
TailRemote host, times keystrokes from CDP dispatch to the marker pixel
the viewer decodes, runs the motion phase with getStats, and writes the
metrics as JSON plus one performance-results.csv row. The rhYdesk side is
crates/rhydesk-cli/tests/perf_input_to_display.rs; scripts/head2head.sh
pairs them on the same displays and the same netem link.
"""
import argparse
import asyncio
import base64
import json
import os
import signal
import subprocess
import sys
import time

import websockets

MARKER_X, MARKER_Y, MARKER_STEP, MARKER_SIZE, MARKER_COLUMNS = 400, 300, 60, 40, 8
FREEZE_GAP_MS = 250


async def cdp_call(ws, mid, method, params=None):
    await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
    while True:
        msg = json.loads(await ws.recv())
        if msg.get("id") == mid:
            if "error" in msg:
                raise RuntimeError(f"{method}: {msg['error']}")
            return msg.get("result", {})


async def evaluate(ws, mid, expression, await_promise=True):
    r = await cdp_call(ws, mid, "Runtime.evaluate", {
        "expression": expression, "returnByValue": True, "awaitPromise": await_promise})
    return r.get("result", {}).get("value")


PIXEL_JS = """(async () => {
  const v = document.getElementById('screen');
  if (!v || !v.videoWidth) return null;
  const c = document.createElement('canvas');
  c.width = v.videoWidth; c.height = v.videoHeight;
  const ctx = c.getContext('2d');
  ctx.drawImage(v, 0, 0);
  const sx = v.videoWidth / 1024, sy = v.videoHeight / 768;
  const d = ctx.getImageData(Math.round(%d * sx), Math.round(%d * sy), 1, 1).data;
  return [d[0], d[1], d[2]];
})()"""

FRAME_JS = """(async () => {
  const v = document.getElementById('screen');
  if (!v || !v.videoWidth) return null;
  const c = document.createElement('canvas');
  c.width = v.videoWidth; c.height = v.videoHeight;
  c.getContext('2d').drawImage(v, 0, 0);
  return c.toDataURL('image/png');
})()"""

STATS_JS = """(async () => {
  const pc = window.__pcs && window.__pcs[0];
  if (!pc) return null;
  const stats = await pc.getStats();
  let frames = null, bytes = null, dropped = null;
  stats.forEach(r => {
    if (r.type === 'inbound-rtp' && (r.kind === 'video' || r.mediaType === 'video')) {
      frames = r.framesDecoded; bytes = r.bytesReceived; dropped = r.framesDropped;
    }
  });
  return { frames, bytes, dropped, ice: pc.iceConnectionState };
})()"""

PATCH_JS = """window.__pcs = [];
const Orig = window.RTCPeerConnection;
window.RTCPeerConnection = class extends Orig {
  constructor(...a) { super(...a); window.__pcs.push(this); }
};"""


def dataurl_to_ppm(dataurl, path):
    raw = base64.b64decode(dataurl.split(",", 1)[1])
    # PNG -> PPM without PIL: decode via chrome itself is overkill; use numpy+png?
    # Keep it simple: write PNG bytes, convert with a tiny pure-python PNG decoder.
    import zlib
    import struct

    def paeth(a, b, c):
        p = a + b - c
        pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
        return a if pa <= pb and pa <= pc else (b if pb <= pc else c)

    pos = 8
    width = height = None
    idat = b""
    while pos < len(raw):
        length, ctype = struct.unpack(">I4s", raw[pos:pos + 8])
        chunk = raw[pos + 8:pos + 8 + length]
        if ctype == b"IHDR":
            width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", chunk)
            assert depth == 8 and color == 6 and interlace == 0, (depth, color, interlace)
        elif ctype == b"IDAT":
            idat += chunk
        elif ctype == b"IEND":
            break
        pos += 12 + length
    data = zlib.decompress(idat)
    stride = width * 4
    out = bytearray()
    prev = bytearray(stride)
    i = 0
    for y in range(height):
        f = data[i]; i += 1
        line = bytearray(data[i:i + stride]); i += stride
        if f == 1:
            for x in range(4, stride):
                line[x] = (line[x] + line[x - 4]) & 0xFF
        elif f == 2:
            for x in range(stride):
                line[x] = (line[x] + prev[x]) & 0xFF
        elif f == 3:
            for x in range(stride):
                left = line[x - 4] if x >= 4 else 0
                line[x] = (line[x] + ((left + prev[x]) >> 1)) & 0xFF
        elif f == 4:
            for x in range(stride):
                left = line[x - 4] if x >= 4 else 0
                upleft = prev[x - 4] if x >= 4 else 0
                line[x] = (line[x] + paeth(left, prev[x], upleft)) & 0xFF
        out += line
        prev = line
    with open(path, "wb") as fh:
        fh.write(b"P6\n%d %d\n255\n" % (width, height))
        fh.write(bytes(out))


async def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--chrome-port", type=int, default=0)
    ap.add_argument("--samples", type=int, default=24)
    ap.add_argument("--motion-ms", type=int, default=3000)
    ap.add_argument("--marker-pid", type=int, default=0)
    ap.add_argument("--host-ppm", default="")
    ap.add_argument("--viewer-ppm", default="")
    ap.add_argument("--out", required=True)
    ap.add_argument("--csv", default="")
    args = ap.parse_args()

    user_data = f"/tmp/tr-chrome-{os.getpid()}"
    os.makedirs(user_data, exist_ok=True)
    port = args.chrome_port or 9333
    chrome = subprocess.Popen(
        ["google-chrome", "--headless=new", "--no-sandbox", "--disable-dev-shm-usage",
         f"--remote-debugging-port={port}", f"--user-data-dir={user_data}",
         "--window-size=1024,768", "--force-device-scale-factor=1", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    import urllib.request
    for _ in range(50):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=1) as r:
                version = json.load(r)
            break
        except Exception:
            time.sleep(0.2)
    else:
        sys.exit("chrome did not start")

    req = urllib.request.Request(f"http://127.0.0.1:{port}/json/new?{args.url}", method="PUT")
    with urllib.request.urlopen(req) as r:
        target = json.load(r)
    ws_url = target["webSocketDebuggerUrl"]

    async with websockets.connect(ws_url, max_size=64 * 1024 * 1024) as ws:
        mid = 0

        async def call(method, params=None):
            nonlocal mid
            mid += 1
            return await cdp_call(ws, mid, method, params)

        async def ev(expression):
            nonlocal mid
            mid += 1
            return await evaluate(ws, mid, expression)

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Page.addScriptToEvaluateOnNewDocument", {"source": PATCH_JS})
        await call("Emulation.setDeviceMetricsOverride",
                   {"width": 1024, "height": 768, "deviceScaleFactor": 1, "mobile": False})
        await call("Page.navigate", {"url": args.url})
        await asyncio.sleep(2)

        # Wait for the peer connection and ICE.
        ice = None
        for _ in range(100):
            ice = await ev("window.__pcs && window.__pcs[0] ? window.__pcs[0].iceConnectionState : 'none'")
            if ice == "connected":
                break
            await asyncio.sleep(0.3)
        if ice != "connected":
            sys.exit(f"ice never connected: {ice}")
        print(f"ice connected: {ice}", flush=True)

        # Typing phase: one keystroke every 30 ms, timestamped at dispatch.
        latencies = []
        for i in range(args.samples):
            col, row = i % MARKER_COLUMNS, i // MARKER_COLUMNS
            px = MARKER_X + col * MARKER_STEP + MARKER_SIZE // 2
            py = MARKER_Y + row * MARKER_STEP + MARKER_SIZE // 2
            t0 = time.monotonic()
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "a", "text": "a",
                                                 "windowsVirtualKeyCode": 65, "nativeVirtualKeyCode": 65,
                                                 "code": "KeyA"})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "a",
                                                 "windowsVirtualKeyCode": 65, "nativeVirtualKeyCode": 65,
                                                 "code": "KeyA"})
            deadline = time.monotonic() + 3
            seen = False
            while time.monotonic() < deadline:
                pix = await ev(PIXEL_JS % (px, py))
                if pix and pix[0] > 150 and pix[1] < 100 and pix[2] < 100:
                    seen = True
                    break
                await asyncio.sleep(0.005)
            lat = (time.monotonic() - t0) * 1000 if seen else 3000.0
            latencies.append(lat)
            print(f"key {i}: {lat:.1f}ms{' TIMEOUT' if not seen else ''}", flush=True)
            await asyncio.sleep(0.06)

        if len(latencies) < args.samples:
            sys.exit(f"only {len(latencies)} of {args.samples} keystrokes reached the viewer")

        # Motion phase.
        if args.marker_pid:
            os.kill(args.marker_pid, signal.SIGUSR1)
        t_start = time.monotonic()
        frame_marks = []
        last_bytes = 0
        last_t = t_start
        freezes = 0
        bytes_total = 0
        while time.monotonic() - t_start < args.motion_ms / 1000:
            st = await ev(STATS_JS)
            now = time.monotonic()
            if st and st.get("frames") is not None:
                if st["frames"] > (frame_marks[-1][1] if frame_marks else -1):
                    frame_marks.append((now, st["frames"]))
                if st.get("bytes") is not None:
                    bytes_total += st["bytes"] - last_bytes
                    last_bytes = st["bytes"]
            last_t = now
            await asyncio.sleep(0.1)
        # Freeze detection: gaps between decoded-frame updates over 250 ms.
        for a, b in zip(frame_marks, frame_marks[1:]):
            if (b[0] - a[0]) * 1000 > FREEZE_GAP_MS:
                freezes += 1
        elapsed = time.monotonic() - t_start
        fps = (frame_marks[-1][1] - frame_marks[0][1]) / elapsed if len(frame_marks) > 1 else 0

        # Settled frames for SSIM: viewer canvas and host marker dump.
        dataurl = await ev(FRAME_JS)
        if dataurl and args.viewer_ppm:
            dataurl_to_ppm(dataurl, args.viewer_ppm)
        if args.marker_pid and args.host_ppm:
            os.kill(args.marker_pid, signal.SIGUSR2)
            for _ in range(50):
                if os.path.exists(args.host_ppm):
                    break
                await asyncio.sleep(0.1)

        latencies.sort()

        def pct(sorted_list, p):
            if not sorted_list:
                return 0
            idx = min(len(sorted_list) - 1, int(round(p / 100 * len(sorted_list))) - 1)
            return sorted_list[max(0, idx)]

        result = {
            "program": "tailremote",
            "samples": args.samples,
            "input_p50_ms": round(pct(latencies, 50), 1),
            "input_p95_ms": round(pct(latencies, 95), 1),
            "input_p99_ms": round(pct(latencies, 99), 1),
            "motion_fps": round(fps, 1),
            "freezes": freezes,
            "wire_bytes": bytes_total,
            "bitrate_kbps": round(bytes_total * 8 / 1000 / max(elapsed, 0.001)),
            "ice": ice,
            "chrome_pid": chrome.pid,
        }
        with open(args.out, "w") as fh:
            json.dump(result, fh, indent=1)
        if args.csv:
            row = [result["program"], str(result["input_p50_ms"]), str(result["input_p95_ms"]),
                   str(result["input_p99_ms"]), str(result["motion_fps"]), str(result["freezes"]),
                   str(result["wire_bytes"]), str(result["bitrate_kbps"])]
            with open(args.csv, "a") as fh:
                fh.write(",".join(row) + "\n")
        print(json.dumps(result))

    chrome.terminate()


if __name__ == "__main__":
    asyncio.run(main())