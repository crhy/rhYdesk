# Licensing

rhYdesk is under the rhY License 1.0 ([../LICENSE](../LICENSE)), a modified GPL 3. Its point 7 also offers our
code under the GNU GPL version 3 or later, which may be combined with AGPL files (GPL 3, section 13). The
AGPL goes on applying to the files below, also when the program is used over a network; its text ships in
[../LICENSES/AGPL-3.0.txt](../LICENSES/AGPL-3.0.txt).

## Borrowed files

Files adapted from [RustDesk](https://github.com/rustdesk/rustdesk) at commit
`c8fcee54fa301850cbe22190e0c2dc38ba4f67bf`, AGPL-3.0. Each keeps its copyright notice and an
`Adapted from RustDesk <path> @ <commit>` header. "Replacement" is the work to write the file again from
scratch without looking at RustDesk: every one of them is ordinary Xlib/libvpx code whose behaviour is
documented, so all six together are a few days of work, not a rewrite.

| File | What it does | Replacement without looking at RustDesk |
|---|---|---|
| `crates/rhydesk-session/src/capture.rs` (690 lines) | X11 MIT-SHM screen capture: a private shared-memory segment, grab of the root window per frame, BGRA pixels. Adapted from RustDesk `libs/scrap/src/x11/capturer.rs` plus the geometry handling of `iter.rs`. | Moderate. The segment lifecycle and `XShmGetImage` call are straight from the Xlib docs; about 400 lines, a couple of days, the geometry quirks re-derived by testing. |
| `crates/rhydesk-session/src/encode.rs` (1212 lines) | VP8/VP9 encode and decode over libvpx: CBR, realtime deadline, dropped-frame threshold 25, undershoot 95, cpu-used 7 (VP9) / 12 (VP8). Adapted from RustDesk `libs/scrap/src/common/vpxcodec.rs`. | Moderate. The libvpx C API is thoroughly documented; about 600 lines, a few days. The tuning constants would have to be re-derived by measurement rather than taken from RustDesk's values. |
| `crates/rhydesk-session/src/ffi.rs` (428 lines) | Raw `extern "C"` X11/XTest bindings, direct calls into libX11/libXtst, event structs mirroring Xlib.h. Style follows RustDesk `libs/scrap/src/x11/ffi.rs`. | Small. Declarations follow the installed X11 headers; about 250 lines, a day. The raw-extern style is generic. |
| `crates/rhydesk-session/src/vpx.rs` (312 lines) | Raw libvpx bindings written by hand against the installed 1.17.0 headers, layouts checked with `offsetof`. Adapted from RustDesk `libs/scrap/src/common/vpx.rs`. | Small. bindgen against `/usr/include/vpx` or the same hand-written declarations; about 200 lines, under a day. |
| `crates/rhydesk-session/src/input/keysym.rs` (334 lines) | Key and mouse-button mapping to X11 keysyms and button numbers (Left=1..Forward=9), scroll click semantics. Adapted from RustDesk `libs/enigo/src/linux/xdo.rs`. | Small. A mapping table from the keysymdef.h constants; the button numbers and scroll semantics are trivial to rediscover; about 200 lines, under a day. |
| `crates/rhydesk-session/src/input/x11.rs` (419 lines) | XTEST injection and pointer query: XTestFakeKeyEvent/ButtonEvent/MotionEvent through libX11/libXtst. Approach follows RustDesk enigo. | Small. The XTest calls are documented; about 300 lines, a day. |

## Other borrowed material

| Material | Licence | Status |
|---|---|---|
| [TailRemote](https://github.com/LewisOrton/tailremote) (AGPL-3.0) | Idea only | The idea of reconfiguring a running NVENC session's bitrate without a reset and of starting at a high bitrate is used in `crates/rhydesk-session/src/nvenc.rs` and `crates/rhydesk-daemon/src/desktop.rs`; the Rust code is rhYdesk's own. An idea carries no licence obligation. |
| NVIDIA `nvEncodeAPI.h` (NVIDIA header notice) | Permissive, notice reproduced | `crates/rhydesk-session/src/nvenc_sys.rs` is generated from FFmpeg's nv-codec-headers and reproduces the header's copyright and permission notice in the file, as it requires. |
| [Headscale](https://github.com/juanfont/headscale) | BSD-3-Clause | Run as a separate version-pinned program, never linked; its licence ships beside it in `crates/rhydesk-mesh/LICENSE.headscale`. |
| [Tailscale tsnet](https://github.com/tailscale/tailscale) | BSD-3-Clause | Dynamically linked in `crates/rhydesk-tsnet`; compatible with the rhY License 1.0's point 7 (GPL-3.0-or-later). |
| [DB-IP Country Lite](https://db-ip.com/db/download/ip-to-country-lite) | CC BY 4.0 | Data fetched, verified and installed by the package build; the repository carries no database file. |
| Flutter material fonts | OFL | Ship inside the Android bundle per the Flutter SDK's terms. |

Third-party crates keep their own licences; see [THIRD_PARTY.md](../THIRD_PARTY.md) for the full list of
what was taken and what was only looked at.