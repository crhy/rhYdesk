# Building rhYdesk (plan 0.1, 2026-12-13)

What it takes to build and test the workspace on Spaced Linux (Devuan, X11, sysvinit). Rust 1.99 from
`/usr/bin/cargo`; no other toolchain components.

## System packages

One apt line (all seven are already installed on the dev machine):

    apt install libvpx-dev libx11-dev libxext-dev libxtst-dev libxrandr-dev libxdamage-dev xvfb

| Package | Needed for |
|---|---|
| `libvpx-dev` (1.17.0) | VP8/VP9 encode/decode: `rhydesk-session` links `libvpx` through hand-written `extern "C"` declarations |
| `libx11-dev` (1.8.14) | Xlib display, window and input injection (`libX11`) |
| `libxext-dev` (1.3.4) | MIT-SHM screen capture (`libXext`, `X11/extensions/XShm.h`) |
| `libxtst-dev` | XTest input injection (`libXtst`) |
| `libxrandr-dev` | XRandr refresh-rate probe that caps the host's capture rate (issue #33, `libXrandr`) |
| `libxdamage-dev` | DAMAGE change tracking that lets an idle host skip the grab (issue #35, `libXdamage`) |
| `xvfb` | Test-only X server (also provides `xvfb-run`); tests that need it skip when it is absent |

`RHYDESK_REQUIRE_XVFB=1` turns the skip into a failure: with it set, every X11
test fails when Xvfb is missing or never announces a display, so CI can never
go green by silently skipping them. The gate runs the suite with it set.
`RHYDESK_REQUIRE_NVENC=1` does the same for the NVENC H.264 encoder tests:
with it set they fail when NVENC is unavailable (no NVIDIA GPU or driver), so
a gate run can never hide a broken encoder behind skips. The gate runs the
suite with it set.

Runtime note (issue #13): the host daemon's visible consent prompt uses the
GTK4 window when built with the feature, else a `zenity` dialog inside a
desktop session; the .deb recommends `zenity`. Neither is needed to build or
test the workspace.

No `libxcb*` packages are needed: the session crate talks to X11 through its own `extern "C"` block
(like RustDesk's `libs/scrap/src/x11/ffi.rs`, but Xlib instead of XCB), so there is no bindgen, no
pkg-config and no build script.

## Build and test

    cargo build --workspace
    cargo test --workspace          # no DISPLAY needed; Xvfb tests start their own server
    cargo clippy --workspace --all-targets -- -D warnings
    cargo fmt --all --check

Build output stays in `target/` (ignored). If the root filesystem is tight, point cargo somewhere
else with `CARGO_TARGET_DIR=/path/on/a/big/disk cargo test --workspace`.

Two things worth knowing:

- The throughput test (`encode_1080p_reaches_20_frames_per_second`) measures the real pipeline end to
  end (BGRA conversion + libvpx). The workspace test profile runs at `opt-level = 2`
  (root `Cargo.toml`, `[profile.test]`) so unoptimized harness arithmetic does not dominate the
  measurement; production builds use release.
- The project is under the rhY License 1.0 (see LICENSE); code adapted from RustDesk is AGPL-3.0 (see
  LICENSES/AGPL-3.0.txt) and every adapted file keeps its copyright notice
  and an `Adapted from RustDesk <path> @ <commit>` header. The borrowed files are listed in
  [LICENSING.md](LICENSING.md).