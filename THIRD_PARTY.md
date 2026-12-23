# Code and ideas from other projects

| Project | Licence | What we took | Where |
|---|---|---|---|
| [TailRemote](https://github.com/LewisOrton/tailremote) by Lewis Orton, commit f35f252 | AGPL-3.0 | The idea of changing the bitrate on a running NVENC session (`nvEncReconfigureEncoder` without a reset or an IDR) and of starting a session at a high bitrate. The Rust code is our own. | `crates/rhydesk-session/src/nvenc.rs`, `crates/rhydesk-daemon/src/desktop.rs` |

Looked at and not taken: a rate-control buffer of a quarter second instead of one frame. In
`crates/rhydesk-daemon/tests/sharp_on_a_link.rs` it was no sharper and made frames later on a slow link.
Still open: HEVC, and H.264 High profile with CABAC, for viewers with a hardware decoder.
