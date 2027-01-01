#!/usr/bin/env python3
"""Check whether the TailRemote viewer's video frames advance over time."""
import asyncio, json, os, signal, subprocess, sys, time, urllib.request
import websockets

URL = "http://127.0.0.1:7442/t/hhtok1"
MARKER_PID = int(sys.argv[1]) if len(sys.argv) > 1 else 0

async def main():
    port = 9351
    ud = f"/tmp/tr-fp-{os.getpid()}"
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
        STATS = """(async () => {
          const pc = window.__pcs[0]; if (!pc) return null;
          const s = await pc.getStats(); let f=null,b=null;
          s.forEach(r => { if (r.type==='inbound-rtp' && (r.kind==='video'||r.mediaType==='video')) { f=r.framesDecoded; b=r.bytesReceived; } });
          return {f,b};
        })()"""
        for i in range(6):
            st = await ev(STATS)
            print(f"t={i*2}s frames={st['f']} bytes={st['b']}", flush=True)
            if MARKER_PID and i == 2:
                os.kill(MARKER_PID, signal.SIGUSR1)  # motion
            await asyncio.sleep(2)
        chrome.terminate()

asyncio.run(main())