# Tailremote reuse assessment

Reviewed 2026-12-13 at
[`8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20`](https://github.com/LewisOrton/tailremote/tree/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20).
Static source review only; no build, installation or performance measurements.

**Recommendation:** use selected encoder techniques and latency-test scenarios
as references during the session milestone. Retain rhYdesk's architecture and
the requirements in [DESIGN.md](../DESIGN.md). No code or dependency is adopted
by this assessment.

## What can help

**Hardware encoding.** Tailremote exposes a small C interface for H.264/HEVC
encoding, timestamped packets, keyframe requests and bitrate changes. It selects
NVENC on NVIDIA and VA-API on Intel/AMD. Its NVENC configuration provides concrete
low-latency settings to compare: no B frames, disabled lookahead and constrained
rate-control buffering. Those techniques could improve responsiveness on
supported hardware. Lower latency can cost compression efficiency or text
quality, so compare at the same resolution, bitrate and delivered frame rate.
Copying the implementation would require a review of buffer ownership,
threading, pixel formats, errors and driver compatibility across the Rust/C
boundary.
[Encoder interface](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/include/tr_encoder.h),
[NVENC implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_encoder_nvenc.c),
[VA-API implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_encoder_vaapi.c).

**Queues and latency tests.** TailRTC's bounded packet queues and tests for loss,
jitter, bandwidth drops and keyframe recovery are useful references. They help
test whether old frames accumulate and make control feel delayed. Adapt those
scenarios to our transport, using an injected clock for time-based unit tests.
The simulated bandwidth tests are especially relevant; the macOS impairment
harness itself is not a portable rhYdesk test suite.
[Queue implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/src/slab.c),
[simulated bandwidth tests](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/tests/test_bwe_chaos.c),
[impairment proxy](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/macos/Tests/MediaTransportTests/UDPImpairmentProxy.swift).

## What does not fit directly

**Our desktop target.** The reviewed Linux capture path uses Wayland protocols
and Hyprland commands, with Wayland input injection. Our first target is Spaced
MATE/X11 with Compiz. Tailremote therefore does not supply the capture/input
path we need for the first desktop demonstration. Keep the planned RustDesk
capture/input work. A software encoder remains necessary for ordinary test VMs
without supported hardware encoding.
[Capture source](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_capture_hypr.c),
[input source](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_input_wayland.c).

**Our authorization model.** Tailremote documents Tailscale access and Serve,
or a host-generated bearer token for direct LAN/VPN access. The Linux host
implements token/cookie checks. rhYdesk instead requires pinned device keys,
signed invitations, per-controller grants and local consent. Mesh membership
or possession of a shared host token cannot replace those checks. Our session
engine must receive only a verified identity, allowed capabilities and an
authenticated stream. Preserve view-only permissions, local-only consent,
immediate Stop/Revoke, key release on disconnect and lock behavior.
[Security model](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/SECURITY.md),
[host implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_host.c).

**Direct-only networking.** The browser sets `iceServers: []`, but that does not
prove the underlying Tailscale connection is direct. Linux explicitly reports
`relay:<region>` paths and displays relay diagnostics. Reporting a relay does
not enforce rhYdesk's prohibition on relayed desktop traffic. Keep direct
LAN/manual IPv4/routed IPv6 independent of mesh and test any optional
owner-hosted mesh separately. Do not import hosted coordination, relays,
public STUN, update checks or downloaded assets.
[Browser session](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/web/session.js),
[path detection](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/tr_tailscale.c),
[relay diagnostics](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/linux/src/main.c).

**Cryptography and transport.** TailRTC implements SRTP/SRTCP protocol logic,
including key derivation and replay handling, using MbedTLS primitives. Its
DTLS/SRTP stack is outside our approved library set. This is not a finding that
Tailremote is insecure; importing it would add a separate protocol and security
maintenance burden. Keep our Noise transport through `snow` and study the
encoder and queue behavior independently.
[SRTP implementation](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/src/srtp_wrap.c).

**Product scope.** A browser remote-control client does not implement our Android
wallet. The phone holds public desktop cards and sends selected signed bundles;
it grants no PC access, and a new client still needs host approval. File
transfer, audio, terminal access and remote elevation remain disabled in the
first release. Future Linux packaging must follow Spaced's SysVinit conventions.

## Limits of the performance claims

TailRTC's published measurements use an Apple M3 Pro and a local impairment
proxy, not Spaced or our transport. Its 4K60 comparison reports 42.0 fps for
TailRTC versus 60.2 for the baseline. Lower latency there is not evidence of
equivalent throughput or quality on our hardware. The small host-binary
headline also does not predict the size of our Flutter application and its
dependencies.
[Benchmark context](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/tailrtc/README.md).

## Recommended work and acceptance criteria

First establish X11 capture/input and software encoding. Then compare selected
hardware settings using the same desktop workload, resolution, frame rate,
bitrate and decoder. Measure text readability, input-to-display delay,
p50/p95/p99 latency, delivered and dropped frames, CPU/GPU use, and recovery
after loss or bandwidth changes. Bound queues without defeating keyframe
recovery.

The [two-VM gate](../ARCHITECTURE.md#done-means-two-vms-control-each-other-rhy-11-december-2026)
still requires real control in both directions without internet, immediate
Stop/Revoke and packet-capture evidence of peer-only traffic. Codec benchmarks
cannot substitute for that demonstration.

Tailremote is [AGPL-3.0](https://github.com/LewisOrton/tailremote/blob/8a7defaa922f4c1b45e6cd5b68b4409a4d3c4b20/LICENSE),
as is rhYdesk. Before copying code, preserve copyright/license notices, record
the source path and pinned commit, and inspect selected dependencies and their
licenses. Keep reuse small enough to maintain locally.
