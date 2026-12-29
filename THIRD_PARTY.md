# Code and ideas from other projects

| Project | Licence | What we took | Where |
|---|---|---|---|
| [TailRemote](https://github.com/LewisOrton/tailremote) by Lewis Orton, commits f35f252 and aeb64bb | AGPL-3.0 | The idea of changing the bitrate on a running NVENC session (`nvEncReconfigureEncoder` without a reset or an IDR) and of starting a session at a high bitrate, and (task tr2, from `linux/src/encoder/tr_encoder_nvenc.c` at aeb64bb) of registering a CUDA device buffer with the encoder and uploading frames by one async host-to-device DMA instead of copying rows into a locked host buffer. The Rust code is our own. | `crates/rhydesk-session/src/nvenc.rs`, `crates/rhydesk-daemon/src/desktop.rs` |

Looked at and not taken: a rate-control buffer of a quarter second instead of one frame. In
`crates/rhydesk-daemon/tests/sharp_on_a_link.rs` it was no sharper and made frames later on a slow link.
Still open: HEVC, and H.264 High profile with CABAC, for viewers with a hardware decoder.

## Data

| Data | Licence | What it is | Where |
|---|---|---|---|
| [DB-IP Country Lite](https://db-ip.com/db/download/ip-to-country-lite) | CC BY 4.0 | The monthly country database the package build fetches, verifies and installs as `/usr/share/rhydesk/dbip-country-lite.mmdb`; it answers the red warning's place offline, never from a request at run time. The repository carries no database file. | `crates/rhydesk-daemon/src/place.rs`, `scripts/fetch-geolite.sh`, `scripts/package-linux.sh`, `scripts/package-windows.ps1` |

DB-IP Country Lite © DB-IP.com, licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

## Artwork

| Artwork | Licence | What we took | Where |
|---|---|---|---|
| [Simple Icons](https://simpleicons.org/) | CC0 1.0 | The Debian, Ubuntu, Linux Mint, Fedora, Arch Linux, Manjaro, openSUSE, Gentoo, Devuan, Android, Apple and Tux marks the computer list draws on a computer's screen (issue #5), rasterised to 96 px. No art is drawn from scratch. | `branding/artwork/distro/*.svg`, `app/assets/logos/*.png` |
| [Font Awesome Free](https://fontawesome.com/license/free) by Fonticons, Inc. | Icons CC BY 4.0 | The Windows mark, from the 5.15.4 brands set. | `branding/artwork/distro/windows.svg`, `app/assets/logos/windows.png` |
| [crhy/spaced](https://github.com/crhy/spaced) branding | The Spaced project's own mark | `spaced-icon-fancy.png`, resized to 96 px; the only mark that keeps its own colours in the app. | `branding/artwork/distro/spaced.png`, `app/assets/logos/spaced.png` |

Font Awesome Free icons © Fonticons, Inc., licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
Simple Icons is [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
