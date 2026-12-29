#!/usr/bin/env python3
"""Connect a TailRemote viewer, send N keys, wait, decode the viewer frame, report which marker cells are red."""
import asyncio, base64, json, os, signal, subprocess, sys, time, urllib.request, zlib, struct
import websockets

URL = "http://127.0.0.1:7442/t/hhtok1"
MARKER_PID = int(sys.argv[1])
NKEYS = int(sys.argv[2]) if len(sys.argv) > 2 else 16
MARKER_X, MARKER_Y, MARKER_STEP, MARKER_SIZE, MARKER_COLUMNS = 400, 300, 60, 40, 8

def png_to_rgb(raw):
    pos = 8; width = height = None; idat = b""
    while pos < len(raw):
        length, ctype = struct.unpack(">I4s", raw[pos:pos + 8])
        chunk = raw[pos + 8:pos + 8 + length]
        if ctype == b"IHDR":
            width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", chunk)
        elif ctype == b"IDAT": idat += chunk
        elif ctype == b"IEND": break
        pos += 12 + length
    data = zlib.decompress(idat)
    stride = width * 4
    out = bytearray(); prev = bytearray(stride); i = 0
    def paeth(a, b, c):
        p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
        return a if pa <= pb and pa <= pc else (b if pb <= pc else c)
    for y in range(height):
        f = data[i]; i += 1
        line = bytearray(data[i:i + stride]); i += stride
        if f == 1:
            for x in range(4, stride): line[x] = (line[x] + line[x - 4]) & 0xFF
        elif f == 2:
            for x in range(stride): line[x] = (line[x] + prev[x]) & 0xFF
        elif f == 3:
            for x in range(stride):
                l = line[x - 4] if x >= 4 else 0
                line[x] = (line[x] + ((l + prev[x]) >> 1)) & 0xFF
        elif f == 4:
            for x in range(stride):
                left = line[x - 4] if x >= 4 else 0
                upleft = prev[x - 4] if x >= 4 else 0
                line[x] = (line[x] + paeth(left, prev[x], upleft)) & 0xFF
        out += line; prev = line
    return width, height, out

async def main():
    port = 9391
    ud = f"/tmp/tr-cells-{os.getpid()}"
    os.makedirs(ud, exist_ok=True)
    chrome = subprocess.Popen(
        ["google-chrome", "--headless=new", "--no-sandbox", "--disable-dev-shm-usage",
         f"--remote-debugging-port={port}", f"--user-data-dir={ud}",
         "--window-size=1024,768", "--force-device-scale-factor=1", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(50):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=1).read(); break
        except Exception: time.sleep(0.2)
    req = urllib.request.Request(f"http://127.0.0.1:{port}/json/new?{URL}", method="PUT")
    target = json.load(urllib.request.urlopen(req))
    async with websockets.connect(target["webSocketDebuggerUrl"], max_size=64*1024*1024) as ws:
        mid = 0
        async def call(m, p=None):
            nonlocal mid; mid += 1
            await ws.send(json.dumps({"id": mid, "method": m, "params": p or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("id") == mid: return msg.get("result", {})
        async def ev(e):
            r = await call("Runtime.evaluate", {"expression": e, "returnByValue": True, "awaitPromise": True})
            return r.get("result", {}).get("value")
        await call("Page.enable"); await call("Runtime.enable")
        await call("Page.addScriptToEvaluateOnNewDocument", {"source": "window.__pcs=[];const O=window.RTCPeerConnection;window.RTCPeerConnection=class extends O{constructor(...a){super(...a);window.__pcs.push(this);}};"})
        await call("Page.navigate", {"url": URL})
        await asyncio.sleep(3)
        for i in range(NKEYS):
            await call("Input.dispatchKeyEvent", {"type":"keyDown","key":"a","text":"a","windowsVirtualKeyCode":65,"nativeVirtualKeyCode":65,"code":"KeyA"})
            await call("Input.dispatchKeyEvent", {"type":"keyUp","key":"a","windowsVirtualKeyCode":65,"nativeVirtualKeyCode":65,"code":"KeyA"})
            await asyncio.sleep(0.05)
        await asyncio.sleep(3)
        frame = await ev("""(async () => {
          const v = document.getElementById('screen');
          if (!v || !v.videoWidth) return null;
          const c = document.createElement('canvas');
          c.width = v.videoWidth; c.height = v.videoHeight;
          c.getContext('2d').drawImage(v, 0, 0);
          return c.toDataURL('image/png');
        })()""")
        w, h, px = png_to_rgb(base64.b64decode(frame.split(",", 1)[1]))
        print(f"viewer {w}x{h}")
        sx, sy = w / 1024, h / 768
        red_cells = []
        for i in range(NKEYS):
            col, row = i % MARKER_COLUMNS, i // MARKER_COLUMNS
            cx = MARKER_X + col * MARKER_STEP + MARKER_SIZE // 2
            cy = MARKER_Y + row * MARKER_STEP + MARKER_SIZE // 2
            vx, vy = int(cx * sx), int(cy * sy)
            idx = (vy * w + vx) * 4
            if px[idx] > 150 and px[idx+1] < 100 and px[idx+2] < 100:
                red_cells.append((col, row))
        print("red cells (col,row):", red_cells)
        chrome.terminate()

asyncio.run(main())