# Code and ideas from other projects

| Project | Licence | What we took | Where |
|---|---|---|---|
| [TailRemote](https://github.com/LewisOrton/tailremote) by Lewis Orton, commit f35f252 | AGPL-3.0 | The idea of changing the bitrate on a running NVENC session (`nvEncReconfigureEncoder` without a reset or an IDR) and of starting a session at a high bitrate. The Rust code is our own. | `crates/rhydesk-session/src/nvenc.rs`, `crates/rhydesk-daemon/src/desktop.rs` |

Looked at and not taken: a rate-control buffer of a quarter second instead of one frame. In
`crates/rhydesk-daemon/tests/sharp_on_a_link.rs` it was no sharper and made frames later on a slow link.
Still open: HEVC, and H.264 High profile with CABAC, for viewers with a hardware decoder.

## Data

| Data | Licence | What it is | Where |
|---|---|---|---|
| [DB-IP Country Lite](https://db-ip.com/db/download/ip-to-country-lite) | CC BY 4.0 | The monthly country database the package build fetches, verifies and installs as `/usr/share/rhydesk/dbip-country-lite.mmdb`; it answers the red warning's place offline, never from a request at run time. The repository carries no database file. | `crates/rhydesk-daemon/src/place.rs`, `scripts/fetch-geolite.sh`, `scripts/package-linux.sh`, `scripts/package-windows.ps1` |

DB-IP Country Lite © DB-IP.com, licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
