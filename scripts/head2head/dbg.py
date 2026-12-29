#!/usr/bin/env python3
"""Isolate where a keystroke dies: viewer -> data channel -> host -> sway -> marker."""
import asyncio, json, os, signal, subprocess, sys, time, urllib.request
import websockets

URL = "http://127.0.0.1:7442/t/hhtok1"
MARKER_PID = int(sys.argv[1]) if len(sys.argv) > 1 else 0
PPM = "/home/rhy/strata-fleet/repos/rhydesk/target/ref/trtest/host.ppm"

async def main():
    port = 9333
    user_data = f"/tmp/tr-dbg-{os.getpid()}"
    os.makedirs(user_data, exist_ok=True)
    chrome = subprocess.Popen(
        ["google-chrome", "--headless=new", "--no-sandbox", "--disable-dev-shm-usage",
         f"--remote-debugging-port={port}", f"--user-data-dir={user_data}",
         "--window-size=1024,768", "--force-device-scale-factor=1", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(50):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=1).read()
            break
        except Exception:
            time.sleep(0.2)
    req = urllib.request.Request(f"http://127.0.0.1:{port}/json/new?{URL}", method="PUT")
    target = json.load(urllib.request.urlopen(req))
    async with websockets.connect(target["webSocketDebuggerUrl"], max_size=64*1024*1024) as ws:
        mid = 0
        async def call(method, params=None):
            nonlocal mid; mid += 1
            await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("id") == mid:
                    if "error" in msg: raise RuntimeError(msg["error"])
                    return msg.get("result", {})
        async def ev(expr):
            r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
            return r.get("result", {}).get("value")
        await call("Page.enable"); await call("Runtime.enable")
        await call("Page.addScriptToEvaluateOnNewDocument", {"source": """window.__pcs=[];
const O=window.RTCPeerConnection;
window.RTCPeerConnection=class extends O{constructor(...a){super(...a);window.__pcs.push(this);}};"""})
        await call("Emulation.setDeviceMetricsOverride", {"width":1024,"height":768,"deviceScaleFactor":1,"mobile":False})
        await call("Page.navigate", {"url": URL})
        await asyncio.sleep(2)
        for _ in range(100):
            ice = await ev("window.__pcs && window.__pcs[0] ? window.__pcs[0].iceConnectionState : 'none'")
            if ice == "connected": break
            await asyncio.sleep(0.3)
        print("ice:", ice)
        dc = await ev("""(() => {
          const pc = window.__pcs[0];
          return pc ? [...pc.getDataChannels ? [] : []].concat(
            Object.entries(pc).map(([k,v]) => k)) : null;
        })()""")
        # enumerate channels via internal: track createDataChannel
        chans = await ev("""(() => {
          const pc = window.__pcs[0];
          if (!pc) return null;
          const out = [];
          // Chrome exposes channels only via events; check via getStats instead
          return pc.connectionState;
        })()""")
        print("connState:", chans)
        st = await ev("""(async () => {
          const pc = window.__pcs[0];
          const s = await pc.getStats();
          const out = [];
          s.forEach(r => out.push({type: r.type, kind: r.kind, selected: r.selectedCandidatePairId !== undefined, state: r.state}));
          return out;
        })()""")
        print("stats:", json.dumps(st))
        t0 = time.monotonic()
        await call("Input.dispatchKeyEvent", {"type":"keyDown","key":"a","text":"a","windowsVirtualKeyCode":65,"nativeVirtualKeyCode":65,"code":"KeyA"})
        await call("Input.dispatchKeyEvent", {"type":"keyUp","key":"a","windowsVirtualKeyCode":65,"nativeVirtualKeyCode":65,"code":"KeyA"})
        await asyncio.sleep(2)
        if MARKER_PID:
            os.kill(MARKER_PID, signal.SIGUSR2)
            for _ in range(50):
                if os.path.exists(PPM) and os.path.getsize(PPM) >= 1024 * 768 * 3 + 16:
                    break
                await asyncio.sleep(0.1)
            data = open(PPM, "rb").read()
            hdr_end = data.index(b"255\n") + 4
            w, h = map(int, data[3:data.index(b"\n", 3)].split())
            px = data[hdr_end:]
            red = sum(1 for i in range(0, len(px), 3) if px[i] > 200 and px[i+1] < 80 and px[i+2] < 80)
            print("host ppm:", w, "x", h, "red pixels:", red)
        frame = await ev("""(async () => {
          const v = document.getElementById('screen');
          if (!v || !v.videoWidth) return null;
          const c = document.createElement('canvas');
          c.width = v.videoWidth; c.height = v.videoHeight;
          c.getContext('2d').drawImage(v, 0, 0);
          return c.toDataURL('image/png');
        })()""")
        if frame:
            import base64, zlib, struct
            raw = base64.b64decode(frame.split(",", 1)[1])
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
            red = sum(1 for k in range(0, len(out), 4) if out[k] > 150 and out[k+1] < 100 and out[k+2] < 100)
            print(f"viewer frame {width}x{height} red pixels: {red}")
        else:
            print("no viewer frame")
        chrome.terminate()

asyncio.run(main())