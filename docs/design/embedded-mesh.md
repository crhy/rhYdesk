# The embedded mesh client (task rd58a, issue #26)

How the rhYdesk app joins the owner's mesh without a Tailscale app, a VPN
permission, or a third-party coordination server - the owner rule of
2026-12-21: *"Android app has to have headscale built in. That's the whole
point."* The answer is Tailscale's tsnet, embedded in the app's own process
through libtailscale's C API, talking only to the owner's own Headscale
(`crates/rhydesk-tsnet`, design note for [MESH.md](../MESH.md)).

tsnet gives the process a userspace tailnet node: an ordinary WireGuard peer
with a 100.64.x.x address, no TUN device, no system VPN, and no permission
the OS asks for beyond what the app already has. The control plane is whatever
URL the owner's directory names - never a Tailscale-hosted server. The mesh is
opt-in and off like everything else in rhYdesk; nothing here starts by itself.

## The library choice

**libtailscale** (github.com/tailscale/libtailscale), Tailscale's own C
library over tsnet. It is the closest maintained option and it is current:

- **Userspace, in-process.** tsnet runs the WireGuard engine inside the host
  process; no TUN, no `VPN_SERVICE`, no system permission prompt on Android.
  This is the whole reason the owner rule is satisfiable on a phone.
- **Custom control URL.** `tailscale_set_control_url` points the node at the
  owner's Headscale. Verified against the pinned source: the control client
  builds its transport from the system root pool, so a self-signed owner CA is
  trusted through `SSL_CERT_FILE` (tsnet exposes no public root-CA field).
- **Licence.** BSD-3-Clause (Tailscale Inc & AUTHORS). The tarball ships the
  LICENSE; it is recorded in `crates/rhydesk-tsnet/libtailscale.pin`. Dynamic
  linking keeps it compatible with rhYdesk's rhY License 1.0, whose point 7 offers GPL-3.0-or-later.
- **A C API that maps onto Rust.** The surface is small and fd-based:
  `tailscale_dial`/`tailscale_listen`/`tailscale_accept` hand back socketpair
  fds that wrap cleanly as `std::net::TcpStream`, so the app gets ordinary
  sockets over the mesh.

The alternatives were rejected for the same reason the owner rule exists: a
full `tailscaled` needs a TUN and a VPN permission; a hand-rolled WireGuard
peer would be hand-rolled crypto (forbidden by AGENTS.md); and any hosted
rendezvous is a third-party coordinator.

## The pins

Everything is pinned with sha256, recorded before a single object is compiled.

| Piece | Pin | Where recorded |
| --- | --- | --- |
| libtailscale source | commit `6e39932dde8ba75d13a79281cb0792d78e74e79f`, sha256 `ee54d7092a359d473e4b325a3fb1a58e426e0cde636d8daa6644b1afcd957ae9`, tailscale `v1.106.3` | `crates/rhydesk-tsnet/libtailscale.pin` |
| Go toolchain | go1.27.5 linux/amd64, sha256 `174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91` (installed under `/media/rhy/data/go-1.27.5`, never system-wide) | `scripts/build-tsnet.sh` header + this table |
| NDK clang | NDK 28.2.13676358, API level 24 (the Flutter app's `minSdkVersion`) | `scripts/build-tsnet.sh` |
| Headscale (owner) | v0.29.8, sha256 `4f55dc066924bdc234a4b300c7330df4fbd89d42ba180176b6335d4a3c19759b` | `crates/rhydesk-mesh/headscale.pin` |

`scripts/build-tsnet.sh` downloads exactly the pinned libtailscale tarball,
refuses any tarball whose sha256 differs, and cross-compiles a `c-shared`
`libtailscale.so` for x86_64-linux and the three Android ABIs the phone ships.
The Go caches live outside the repo and outside `/tmp` (which is RAM here).

## What the build produces

One `.so` per target, in `build/tsnet/<abi>/` (gitignored; the gate checks the
aarch64 one exists). Sizes from the 2026-12-21 build on bigboy:

| Target | `libtailscale.so` |
| --- | --- |
| x86_64-linux | 25,696,080 bytes |
| x86_64-linux-android | 23,965,872 bytes |
| aarch64-linux-android | 22,296,272 bytes |
| armv7-linux-androideabi | 21,487,384 bytes |

The Android ABIs build with the NDK's API-24 clang wrappers, so the library
loads on every phone the app ships to. The host `.so` links only `libc.so.6`.

## Startup and memory

Measured on 2026-12-21 by the loopback integration test
(`crates/rhydesk-tsnet/tests/embedded_mesh.rs`, feature `integration`), which
stands up the owner's Headscale on the loopback interface and joins two real
embedded nodes to it:

- **Node startup:** about 2 s from `rhydesk_tsnet::start` to a connected,
  addressed node against a loopback owner (registration + first netmap).
- **Memory:** the test process hosting *two* embedded nodes peaked at about
  73 MB resident. A single phone node is the Go runtime plus one WireGuard
  peer, a fraction of that.

The full gate (two nodes, byte exchange, expiry) runs in about 12 s.

## The two rules this keeps

- **No keys in logs.** libtailscale's logger can print node information, so
  `start` points it at fd -1 (discard) before the node comes up. The auth key,
  node key and preauth keys never reach a log or an error message.
- **Userspace only, owner only.** `Node::dial_tcp`/`listen_tcp` hand back
  ordinary `std::net` types over socketpair fds. The control URL is the
  owner's own Headscale; the embedded DERP region is the owner's machine only.
  No public DERP map, no third-party region, no relay fallback.

## Running it

    bash scripts/build-tsnet.sh                      # build the four .so files
    cargo test -p rhydesk-tsnet --features integration   # the loopback gate

The integration test re-execs itself once: the Go runtime inside libtailscale
snapshots the process environment at startup, and tsnet has no public root-CA
field, so the owner CA has to be in `SSL_CERT_FILE` before the process starts.
The first run generates the throwaway TLS material and re-execs with it set.