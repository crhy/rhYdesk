# Tailremote reuse assessment

Reviewed 2026-12-13 at
[`8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20`](https://github.com/LewisOrton/tailremote/tree/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20).
Static source review only: no build, installation or performance measurements.

**Recommendation:** use selected encoder techniques and latency-test scenarios
as references for the session milestone. Tailremote does not provide a shortcut
to the first Spaced MATE/X11 desktop session. Keep the existing architecture and
the requirements in [DESIGN.md](../DESIGN.md), including the section 08 wallet
update. No Tailremote code or dependency is adopted by this note.

## Useful pieces

| Piece | Possible use in rhYdesk | Limits |
|---|---|---|
| Hardware encoder interface | A small capture-to-encoder boundary with H.264/HEVC, timestamped Annex-B packets, keyframe requests and bitrate updates | C ownership, buffer lifetime, threading, pixel formats and errors need review before Rust FFI |
| NVENC settings | Compare ultra-low-latency tuning, no B frames, disabled lookahead and bounded rate-control buffering with our chosen codec path | Lower latency can cost compression efficiency or text quality; requires NVIDIA hardware |
| VA-API backend | Reference for Intel/AMD hardware encoding and driver behavior | Validate on Spaced drivers; it does not supply X11 capture |
| Bounded queues and network impairment tests | Test stale-frame buildup, bitrate drops, loss, jitter and keyframe recovery | Adapt scenarios to our transport; use an injected clock for time-based unit tests |

Sources: [encoder interface](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/include/tr_encoder.h),
[NVENC](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_encoder_nvenc.c),
[VA-API](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_encoder_vaapi.c),
[queue implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/src/slab.c),
[simulated bandwidth tests](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/tests/test_bwe_chaos.c),
[impairment proxy](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/macos/Tests/MediaTransportTests/UDPImpairmentProxy.swift).

## Where the designs differ

**Desktop support.** The reviewed Linux capture path uses Wayland protocols and
Hyprland commands, with Wayland input injection. Our first target is Spaced's
MATE/X11 desktop with Compiz. Reusing the hardware encoder still leaves capture,
input, display changes and lock handling to implement and validate. The existing
RustDesk capture/input plan remains the starting point.
[Capture source](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_capture_hypr.c),
[input source](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_input_wayland.c).

**Authorization.** Tailremote's documented modes use Tailscale access and Serve,
or a host-generated bearer token for direct LAN/VPN access. Its Linux host
implements token/cookie checks. These are a different trust model from our
pinned device keys, signed invitations, per-controller grants and local consent.
The session engine must still receive only a verified identity, allowed
capabilities and an authenticated stream. Mesh membership or possession of a
shared host token cannot replace that boundary. Preserve Stop/Revoke, view-only
permissions, local-only consent, key release on disconnect and lock behavior.
[Security model](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/SECURITY.md),
[host implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_host.c).

**Direct connections.** The browser sets `iceServers: []`, but that does not prove
the underlying Tailscale path is direct. Linux explicitly reports `relay:<region>`
paths and displays relay diagnostics. That is not rhYdesk's required enforcement
of direct paths only. Keep direct LAN/manual IPv4/routed IPv6 independent of
mesh, and validate any optional owner-hosted mesh separately. Do not import
hosted coordination, relays, public STUN, update checks or downloaded assets.
[Browser session](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/web/session.js),
[path detection](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_tailscale.c),
[relay diagnostics](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/main.c).

**Cryptography and transport.** TailRTC implements SRTP/SRTCP protocol logic,
including key derivation and replay handling, using MbedTLS primitives. Its DTLS
and SRTP stack is outside our approved library set. This is not a finding that
Tailremote is insecure; importing it would add a separate protocol and security
maintenance burden. Keep our Noise transport through `snow`; study encoder and
queue behavior without adopting TailRTC's networking stack.
[SRTP implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/src/srtp_wrap.c).

**Product scope.** A browser remote-control client is not the first-release
Android wallet. Our phone holds public desktop cards, sends selected signed
bundles and grants no PC access; a new client still needs host approval. File
transfer, audio, terminal access and remote elevation remain disabled. Any
future Linux packaging must use Spaced's SysVinit service conventions.

## Evidence needed before reuse

TailRTC's published measurements use an Apple M3 Pro and a local impairment
proxy, not Spaced or our transport. Even its 4K60 comparison has different
achieved throughput: 42.0 fps for TailRTC versus 60.2 for the baseline. Lower
latency there is not proof of equivalent quality or throughput on our hardware.
The small host-binary headline also does not predict the size of our Flutter
application and its dependencies.
[Benchmark context](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/README.md).

At the session milestone, first establish the X11 capture/input path and a
software encoder usable in ordinary VMs. Then compare hardware encoder settings
on the same desktop workload, resolution, frame rate, bitrate and decoder.
Measure text readability, input-to-display delay, p50/p95/p99 latency, dropped
frames, CPU/GPU use and recovery after loss or bandwidth changes. Bound queues
and prioritize current frames without defeating keyframe recovery.

The [two-VM gate](../ARCHITECTURE.md#done-means-two-vms-control-each-other-rhy-11-december-2026)
still requires real desktop control in both directions without internet,
immediate Stop/Revoke and packet-capture evidence of peer-only traffic. Codec
benchmarks cannot substitute for that demonstration.

Tailremote is [AGPL-3.0](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/LICENSE);
rhYdesk is under the rhY License 1.0 (LICENSE), whose point 7 offers GPL-3.0-or-later, which satisfies the AGPL for a
program containing TailRemote-derived code. Before copying anything, retain copyright and license notices,
record the source path and pinned commit, and inspect the selected code's
transitive dependencies and licenses. Keep any reuse small enough to maintain
locally.

Implementation follow-up, including the full assessment and acceptance checks:
[rhYdesk issue #2](https://github.com/crhy/rhYdesk/issues/2).
