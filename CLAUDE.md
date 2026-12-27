# rhYdesk: rules for every change

Read [docs/DESIGN.md](docs/DESIGN.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first. Issue #1 is the spec.

- **No servers, no phoning home.** Never add a rendezvous, relay, public STUN, hosted address book, telemetry, update check,
  crash reporter or third-party asset/font download. Never fall back to a relay silently. Network access only to peers the
  user chose, and LAN discovery the user enabled.
- **Security code:** only reviewed libraries (`ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`, `hkdf`, `sha2`, `snow`,
  `bip39`, `rand_core`/`getrandom`), never hand-rolled crypto. Secrets come from the OS random source. Compare secrets in
  constant time. Zeroize secret material. Never log or store words, QR payloads, invitation secrets or private keys.
  Parse untrusted input (QR, network, files) with explicit size and version limits before anything else.
- **Tests:** every rule in the design that a crate implements gets a test named after it. Use an injected clock for
  anything time-based (never sleep in tests). Never weaken or delete a test to get green.
- **Licence:** the project is the rhY License 1.0 ([LICENSE](LICENSE)), a modified GPL 3; its point 7 offers
  GPL-3.0-or-later, which satisfies the AGPL for the borrowed files. Package metadata names it
  `LicenseRef-rhY-1.0 OR GPL-3.0-or-later`.
- **Code borrowed from RustDesk** keeps its copyright notice plus a header: `Adapted from RustDesk <path> @ <commit> (AGPL-3.0)`.
- **Spaced Linux** is sysvinit-only: never add or name systemd. Follow the desktop theme; dark and light from the design.
- **Gate for every crate change:** `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
- Rust is Devuan's 1.99 (`/usr/bin/cargo`); keep dependencies to what that compiles. Build output stays in `target/` (ignored).
