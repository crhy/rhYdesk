# rhYdesk performance plan and TailRemote comparison

22 December 2026 · [Benchmark tracker #31](https://github.com/crhy/rhYdesk/issues/31) · [Test2 validation](TEST2-VALIDATION.md)

**A head-to-head result now exists for the Spaced Linux loopback pairing** ([Task tr4](#task-tr4-head-to-head-on-spaced-linux) below); the matched-hardware and WAN comparisons are still pending. Our primary goal is to make a remote desktop respond to input faster than TailRemote while preserving image quality and smooth motion. All six issues below are open. The targets are proposed acceptance criteria for future builds.

## What we measured

At [rhYdesk revision 1392759](https://github.com/crhy/rhYdesk/tree/1392759ae7c3da17f9a0d8fb302e8bd7ff9d03d4), a Ryzen 5 5600H running Linux with libvpx12 passed the [release-mode VP9 test](../crates/rhydesk-session/src/encode.rs#L916-L943) three times.

| Run | Frames | Elapsed, rounded | Encoder throughput |
| --- | ---: | ---: | ---: |
| 1 | 45 | 0.60 s | 75.6 fps |
| 2 | 45 | 0.62 s | 72.9 fps |
| 3 | 45 | 0.67 s | 66.9 fps |

Median throughput was **72.9 fps**. The fixture copies a 1920×1080 gradient, repaints a moving block, encodes at 4,000 kbps and flushes the encoder. It checks packet count and a 20 fps minimum. The loop runs as fast as possible with synthetic timestamps. Its short duration cannot establish thermal stability. Capture, network transfer, decoding and display are outside the timed loop.

To repeat from the repository root with the [build dependencies](RELEASE.md) installed, record the commit, compiler, libvpx version, CPU, power profile and each result.

```sh
git rev-parse HEAD
rustc --version
for run in 1 2 3; do
  cargo test --release -p rhydesk-session \
    encode_1080p_reaches_20_frames_per_second -- --nocapture || exit 1
done
```

### Loopback harness

[crates/rhydesk-cli/tests/perf_input_to_display.rs](../crates/rhydesk-cli/tests/perf_input_to_display.rs) measures the whole chain on one machine: a real daemon hub on a private host Xvfb, a raw X11 viewer window on a private viewer Xvfb and one loopback session between them. A keystroke is timestamped where the controller hands it to the session; the run waits until the marker that keystroke painted is the red pixel the viewer blitted, then repeats for 24 keystrokes and 3 seconds of moving block. It reports input p50/p95/p99, delivered frames per second, gap p95/p99, the age of the frame on the window when it was shown, freezes over 250 ms, wire bytes and host queue drops, and prints one [CSV](performance-results.csv) row.

```sh
RHYDESK_REQUIRE_XVFB=1 cargo test -p rhydesk-cli \
  typed_input_reaches_a_displayed_pixel_and_motion_keeps_up_under_xvfb -- --nocapture
```

At cb1f7c9 on a Ryzen 7 7800X3D with rustc 1.99.1 and libvpx12, four runs under a load average of 7-9 gave input p50 44-50 ms, p95 77-88 ms and p99 81-95 ms, 30.2 delivered fps over 91 frames, gap p95 42-43 ms, no freeze and 85-90 kB of wire bytes. Capture is VP8 at 33 ms and 2,000 kbps, the display is 1024x768 and the route is 127.0.0.1, so these numbers bound what the application adds; they are not comparable with the vendor's 53.22 fps at 2560x1440 over 240 ms.

### Task tr4: head-to-head on Spaced Linux

[Task tr4](https://github.com/crhy/rhYdesk/issues/31) pairs rhYdesk at f66ee05 against TailRemote 2.0.0 at aeb64bb on one Ryzen 7 7800X3D (16 threads), Spaced Linux, both over the 127.0.0.1 loopback, both at 1024x768, both software-encoded (NVENC is unavailable on this machine: `cuCtxCreate failed` for both products, so rhYdesk streams VP8 and TailRemote falls back to its software H.264). The same marker grid — 24 red cells painted one per keystroke from (400, 300), step 60, size 40, eight columns — feeds both: rhYdesk through its Xvfb host and raw X11 viewer, TailRemote through a headless sway output captured with `wlr-screencopy` and delivered to a headless Chrome viewer over WebRTC. [scripts/head2head/head2head.sh](../scripts/head2head/head2head.sh) alternates the two five times; [scripts/head2head/restart_stack.sh](../scripts/head2head/restart_stack.sh) and [tr_run.py](../scripts/head2head/tr_run.py) drive the TailRemote side.

Medians of the five paired runs:

| Product | Input p50 | p95 | p99 | Unique fps | Freezes > 250 ms | Wire bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| rhYdesk | 24 ms | 56 ms | 83 ms | 59.8 | 0 | 165 kB |
| TailRemote | 3000 ms | 3000 ms | 3000 ms | 2.0 | 1 | 9.9 kB |

Every rhYdesk keystroke reached a displayed pixel; the viewer blitted the marker the key painted and the run measured the delay. TailRemote delivered nothing: no keystroke's marker ever appeared in the viewer within the 3 s deadline, so every sample times out at 3000 ms, motion runs at 2.0 fps, and the viewer frame stays black. The marker's own buffer (dumped with `SIGUSR2`) is correct — all 24 cells are painted — so the loss is in TailRemote's headless capture/encode path, not the input. Both the generic `wlr-screencopy` path and the sway-owned-output path were tried; both produce black frames on this headless sway. This is a real TailRemote weakness on a headless Wayland host, recorded here as a loss for TailRemote and a win for rhYdesk on input latency, smoothness and freezes. The wire-byte gap (165 kB vs 9.9 kB) is the same story: rhYdesk actually streams the desktop, TailRemote streams almost nothing.

### Task dp4: input, video and clipboard on their own streams

[Task dp4](https://github.com/crhy/rhYdesk/issues/34) runs the session's classes on separate streams of one QUIC connection: input on the highest priority, one stream per video frame, clipboard on the lowest ([design §8](design/direct-p2p.md), [session.rs](../crates/rhydesk-daemon/src/session.rs)). A controller that never announced `mux`, and TCP, keep the single stream task dp1 shipped. The [mux test](../crates/rhydesk-daemon/tests/mux_streams.rs) runs the same backlog of eight 400 kB frames and the same keystroke on all three routes: the key waited for 0 frames muxed and 1 on the other two, and landed in 2.1 ms while a 20 MB clipboard copy was still going.

The numbers below are medians of five runs of the [harness](../crates/rhydesk-cli/tests/perf_input_to_display.rs) on loopback at 1024x768, VP8 at 20 Mbps, 24 keystrokes then 3 s of motion. Without root the namespace qdisc is out of reach, so the harness shapes the link itself: `RHYDESK_DELAY_MS`, `RHYDESK_JITTER_MS` and `RHYDESK_LOSS_PERMILLE` delay, spread and drop frames after they leave the host, which is what a constrained link does to the viewer's read pace.

| Link | Transport | Input p50 | p95 | p99 | Unique fps | Shown frame age p95 | Wire bytes | Recovery after the narrow step |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| none | TCP, one stream | 22 ms | 31 ms | 37 ms | 61.6 | 0 ms | 1.15 MB | 18.0 s |
| none | QUIC, muxed | 21 ms | 33 ms | 45 ms | 61.1 | 0 ms | 3.37 MB | 0 ms |
| 60 ms, 10 ms jitter, 1% loss | TCP | 87 ms | 108 ms | 110 ms | 61.6 | 9 ms | 1.14 MB | 17.8 s |
| 60 ms, 10 ms jitter, 1% loss | QUIC | 82 ms | 97 ms | 104 ms | 59.9 | 4 ms | 3.32 MB | 0 ms |
| 100 ms, 0.5% loss | TCP | 123 ms | 138 ms | 141 ms | 61.1 | 4 ms | 1.16 MB | 18.1 s |
| 100 ms, 0.5% loss | QUIC | 123 ms | 133 ms | 137 ms | 60.4 | 0 ms | 3.32 MB | 0 ms |
| 240 ms | TCP | 266 ms | 278 ms | 282 ms | 61.8 | 3 ms | 1.15 MB | 17.8 s |
| 240 ms | QUIC | 264 ms | 272 ms | 277 ms | 60.9 | 0 ms | 3.29 MB | 0 ms |

Input p95 is 2-10% lower on the muxed link once the link is delayed, and the frame on the window is never older than the link itself. On a clean loopback the two are a wash, within run-to-run noise. The cost is wire bytes: the muxed host keeps its 20 Mbps bitrate because its queue never ages - stale frames are dropped instead of queued - so it sends about three times what the single stream sends while the viewer reads at 2 Mbit/s. The single stream's host narrows to the 250 kbps floor and then takes about 18 s to climb back, which misses the one second target in [#34](https://github.com/crhy/rhYdesk/issues/34); the muxed host never narrows, so it recovers immediately and pays in bytes.

The sender's congestion controller makes no measurable difference here. Three runs each, medians:

| Link | Cubic | BBR | New Reno |
| --- | ---: | ---: | ---: |
| none, input p95 | 34 ms | 32 ms | 34 ms |
| 60 ms, 1% loss, input p95 | 98 ms | 95 ms | 94 ms |
| 240 ms, input p95 | 276 ms | 272 ms | 274 ms |

The spread is inside the run-to-run noise, and the harness drops frames after quinn has already sent them, so the controller only ever sees a lossless path. A real loss response needs a qdisc, which needs root, or a socket small enough to overflow.

### Competitor reference

[TailRemote's own WAN report](https://tailremote.com/blog/fastest-remote-desktop-benchmark) gives **53.22 displayed fps** at 2560×1440 over a 240 ms round trip, with zero reported freezes. Its [TailRTC comparison](https://github.com/LewisOrton/tailremote/tree/b75aa6816339f813523d1e7cfd919dca2cec2ce3) measures a different part of the pipeline. Comparing either number directly with our encoder throughput would give a misleading result. Use the vendor report to choose workloads and rerun both products on the same equipment.

## What qualifies as a win

Apply these proposed criteria separately to each matched hardware, workload and route combination. Record losses and inconclusive results alongside wins.

| Measure | Target |
| --- | --- |
| Input to visible host response | rhYdesk p95 at least 10% lower than the paired TailRemote p95 |
| Smoothness | At least as many unique frames displayed per second as TailRemote. Aim for 56 or more at 1440p60 and 240 ms RTT. |
| Freezes | Zero during motion and no additional freezes versus TailRemote |
| Quality | Settled-text SSIM no more than 0.005 below TailRemote, with comparable motion quality at the same resolution |
| Network cost | At most 5% more wire bytes over the same workload and duration |
| Efficiency | Report CPU, GPU, memory and power on both ends. Evaluate the idle and GPU targets below against the original rhYdesk build. |

Latency improvement is `100 × (TailRemote p95 − rhYdesk p95) / TailRemote p95`. Compute p95 for each run before pairing it with its counterpart. Publish the individual results and a paired confidence interval. If uncertainty crosses the target, label the result inconclusive. Do not combine relayed and direct runs or hide a platform regression in an overall average.

## Run the comparison

1. **Pin the builds.** Start with [TailRemote v2.4.0](https://github.com/LewisOrton/tailremote/releases/tag/v2.4.0) and the [optical benchmark source](https://github.com/LewisOrton/remote-desktop-benchmark/tree/b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd). Record exact binaries and hashes, OS, browser, drivers, codecs, power settings and hardware acceleration. Measure the current rhYdesk build before modifying it.
2. **Match the equipment.** Use the same Windows host and viewer hardware for both products. Report Windows and Android viewers separately. Record Spaced Linux X11 as a separate baseline where host support differs. Use AC power, identical refresh rate, resolution and scaling. Test defaults first and quality-matched configurations separately.
3. **Verify the route.** Confirm direct connectivity for each run. Record actual RTT, loss, jitter, capacity and route type. A successful Headscale connection alone does not prove a direct path. Keep relay results separate. Use isolated test networks and synthetic desktops.
4. **Exercise the same content.** Warm up for 30 seconds. Alternate product order across at least five paired trials per condition. Replay identical typing, scrolling code, dragging windows, 3D animation and detailed motion. Include static text for quality and separate idle runs for power.
5. **Measure what reaches the display.** Read visible frame IDs, count unique frames and report drops and p95/p99 gaps. Count gaps over 250 ms during motion as freezes. Also record the optical suite's own definition separately. Verify the recorder can keep up with the display.
6. **Measure input independently.** Use a high-speed camera or equivalent external timing for at least 100 input events per trial. Measure from physical input to the first corresponding change rendered by the host and visible at the viewer. Exclude local cursor prediction. Include browser processes in resource totals.
7. **Publish evidence.** Attach anonymized raw samples, workload and measurement scripts, network settings, per-run results and failure notes to [#31](https://github.com/crhy/rhYdesk/issues/31). Keep credentials, screen contents from real sessions, invitations and identifying network details out of artifacts.

| Test | Conditions | Main question |
| --- | --- | --- |
| LAN | 1080p60 on a direct local route | How much latency comes from the application? |
| High RTT | 1440p60, 240 ms RTT | Can the viewer sustain motion without freezing? |
| Impaired connection | 1080p60, 60 ms RTT, 1% loss, 10 ms jitter | Does input remain responsive while the link struggles? |
| Variable capacity | 20 → 2 → 20 Mbps, repeat at 60 and 240 ms RTT | How old are queued frames and how quickly does quality return? |
| High refresh | 1440p120 on capable hardware | Which stage limits unique frames? |
| Idle and sustained use | Five minutes idle, ten minutes motion, 15-minute GPU soak | Does the advantage survive power and thermal limits? |

## Engineering priorities

The sequence follows [#31](https://github.com/crhy/rhYdesk/issues/31). Run the same trials after each change and on the final combined build. Earlier work in [#2](https://github.com/crhy/rhYdesk/issues/2), [#6](https://github.com/crhy/rhYdesk/issues/6), [#17](https://github.com/crhy/rhYdesk/issues/17) and [#21](https://github.com/crhy/rhYdesk/issues/21) provides context. The current viewer already handles raw BGRA and the host already has an NVENC path.

### 1. [#32 · Present frames on display refresh](https://github.com/crhy/rhYdesk/issues/32)

The [Flutter controller](../app/lib/src/controller.dart#L786-L799) checks every 16 ms while viewing, about 62.5 checks per second at best. Signal readiness once, present the newest completed frame at vsync and bound outstanding uploads. Keep consent and session updates independent of video.

Test generated 60, 90 and 120 fps feeds. Target at least 95% unique presentations, p95 under two display periods from frame readiness to presentation, and zero repeated uploads on a static desktop. Exercise rotation, refresh changes, backgrounding, stale callbacks and disconnect during upload.

### 2. [#34 · Control video age under congestion](https://github.com/crhy/rhYdesk/issues/34)

The [host queue](../crates/rhydesk-daemon/src/desktop.rs#L75-L156) holds eight encoded frames. Eight production intervals span 264 ms at 33 ms cadence or 128 ms at 16 ms. Actual waiting time depends on the consumer and socket buffers. Measure queue age, blocked writes, keyframes and receiver progress separately.

Adjust bitrate and cadence before overflow. Recover at a decodable reference boundary, preserve ordered input and avoid repeated keyframe bursts. Target p95 unsent age ≤50 ms, visible recovery within one second of bandwidth returning and ≥20% lower impaired-link p95 input latency than baseline rhYdesk. Test a stopped reader, reconnect and revocation. Preserve authenticated transport.

### 3. [#33 · Sustain 60 and 120 Hz capture](https://github.com/crhy/rhYdesk/issues/33)

The [desktop worker](../crates/rhydesk-daemon/src/desktop.rs#L81-L95) uses 33 ms and 2,000 kbps for software, or 16 ms and 4,000 kbps for NVENC H.264. Negotiate capabilities with backward-compatible defaults. Pace against monotonic deadlines, skip missed periods and reduce cadence under sustained overload. Retain software fallback.

Target ≥57 unique host frames/s at 1080p60 and ≥114 at 1440p120 for ten minutes without growing queues. Test slow encoders, display changes and constrained viewers with an injected clock. Report host output and viewer delivery separately.

### 4. [#35 · Stop compressing unchanged desktops](https://github.com/crhy/rhYdesk/issues/35)

[Viewer duplicate suppression](../crates/rhydesk-ffi/src/session.rs#L623-L651) occurs after decoding. Measure how much work can be skipped earlier using [DXGI timeouts](../crates/rhydesk-session/src/win/dxgi.rs#L710-L723), XDamage or bounded tile comparisons. Keep a fallback when change detection is unreliable.

Where repeated work exists, target ≥50% less idle host CPU and ≥80% fewer encoded frames than baseline. Verify the first update after idle takes at most one extra refresh. Check caret blink, cursor changes, tiny edits, monitor edges, wake, resize, initial attach and resync. Keep approval and revocation responsive.

### 5. [#36 · Reduce GPU transfers and viewer copies](https://github.com/crhy/rhYdesk/issues/36)

The [NVENC path](../crates/rhydesk-session/src/nvenc.rs#L492-L550) copies BGRA rows and waits for output. A 2560×1440 BGRA surface occupies about 14 MiB. Profile transferred bytes and synchronization before changing the pipeline. Evaluate compatible Windows GPU surfaces, Android and Windows hardware decode into textures, and Linux VA-API on Intel and AMD.

At matched 1440p60 quality and delivered rate, target ≥25% lower p95 combined conversion and upload time or ≥20% less viewer power than baseline. Check text color, stride, device loss, hybrid GPUs, resize and teardown. Bound surfaces in flight and retain safe software fallback.

## Results record

Use one row per product, trial and condition in the [CSV template](performance-results.csv). Record missing values as empty cells. Keep a separate configuration file keyed by run ID with hardware, software, codec, route verification, measurement tools and raw sample paths. A zero means the metric was measured and its value was zero. Link the files from the tracker with a short verdict for each condition.
