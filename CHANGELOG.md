# Changelog

All notable changes to rhYdesk. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow semantic versioning. The first release targets Spaced Linux on both ends, with Android as the
pairing companion ([docs/RELEASE.md](docs/RELEASE.md) lists what works and what does not yet).

## 0.1.0 - 2026-12-14

First public release: remote desktop between your own computers, with no servers. Open rhYdesk, pick the
computer, click Connect. A phone can carry an invitation from one computer to another; after that the two
computers work without it. Direct by default: it works on a LAN and across networks when there is a usable
route. No sign-up, no relay, no cloud, no telemetry.

### Added

- **Identity** (`rhydesk-identity`): per-install Ed25519 signing identity, device ID as a pinned public-key
  digest, short fingerprint, protected local key vault; persistent unattended access is disabled when secure
  storage is unavailable.
- **Invitations** (`rhydesk-invite`): versioned signed invitation (<= 1 KiB) with QR text encoding, a
  twelve-word BIP-39 secret and a sealed protected envelope (HKDF-SHA-256 + XChaCha20-Poly1305); single-use,
  five-minute expiry, consumed atomically at claim.
- **Directory** (`rhydesk-directory`): the Computers list (outgoing peers) and the Access list (inbound
  grants) kept independent; rename, pin, search, forget, revoke; atomic 0600 persistence; address-book export
  carries names and public fingerprints only and cannot restore access.
- **Status** (`rhydesk-status`): the seven status words with exact display strings, an event-driven per-peer
  state machine (Online needs an authenticated response within 45 s; silence is never Offline; IdentityChanged
  is sticky until re-pair) and a probe scheduler (8 concurrent, 15 s +/-20 % jitter, backoff to 5 min).
- **Transport** (`rhydesk-transport`): mutually authenticated Noise stream with pinned host identity, client
  key proof, a challenge bound to the session and invitation, and a five-word verification phrase derived from
  the handshake transcript.
- **Discovery** (`rhydesk-discovery`): LAN discovery with rotating opaque tokens over mDNS and an explicit
  address fallback; never plaintext identity.
- **Session** (`rhydesk-session`): X11 MIT-SHM screen capture, VP8/VP9 encode/decode through libvpx, XTest
  input injection and a session-scoped text clipboard (off unless granted). Code adapted from RustDesk
  (AGPL-3.0); adapted files keep their copyright notices.
- **Daemon** (`rhydesk-daemon`, `rhydeskd`): host service with consent (Deny / View only / Allow control,
  30 s timeout denies), per-session grant checks, one controller at a time, frames streamed and input applied
  only with Control; revoke and New QR close live sessions at once through an `access.json` watch. Ships with
  the Spaced sysvinit script (`packaging/sysvinit`) and the XDG autostart entry (`packaging/xdg-autostart`);
  no systemd anywhere.
- **CLI** (`rhydesk-cli`, `rhydesk`): `init`, `share`/`new-qr` (QR or twelve words), `add` (QR, words, file,
  `--discover`), `list`, `access`, `revoke`, `connect`, `receipt`, `status` and `route add|remove|list`
  (manual IPv4/IPv6/DNS routes).
- **Remote routes** (rd17, rd24): remembered authenticated addresses, post-handshake address hints that are
  only learned from a verified session, one route resolver for pairing, status and Connect, and the
  Unreachable ("No direct route from here") vs Offline distinction.
- **Flutter desktop app** (`app/`): Computers and Access tabs, first run, share, pairing and consent screens,
  the wallet tab, dark and light themes from the design, driven through the `rhydesk-ffi` bridge that spawns
  the same `rhydesk`/`rhydeskd` binaries the gate uses; 45 widget/unit tests.
- **Wallet** (`rhydesk-wallet`): public wallet cards (device ID, public key, name, platform, endpoint hints -
  no secrets), signed one/some/all desktop bundles with a five-minute expiry, client import as Pending,
  the one-time phone link, and a 257-entry send/import limit.
- **Managed mesh** (`rhydesk-mesh`, optional, off by default): version-pinned Headscale (v0.29.8, sha256
  recorded and verified at fetch and at runtime) on one owner PC, a default-deny ACL generated from the
  directory, embedded DERP on the owner only and no public DERP; mesh membership never authorizes control.
- **Packaging and release** (rd19): the Linux desktop bundle as tar.gz plus a .deb carrying the sysvinit
  script and the XDG autostart entry, the Android APK (debug-signed for 0.1.0), sha256 for every artefact,
  and `.github/workflows/release.yml` on `v*` tags (Rust fmt/clippy/test, `flutter test`, both bundles,
  checksums attached to the GitHub release).
- **Gates**: two fresh Spaced Linux VMs on an isolated LAN with no internet pair and control each other in
  both directions - pointer landing, typing, frame match (SSIM >= 0.9), view-only input dropped, revoke
  ending live sessions, no stuck modifier, isolation proven by in-guest packet capture
  (`scripts/vm/two-vm-gate.sh`, `docs/GATE.md`); the mesh gate proves a direct WireGuard path with no public
  DERP and default-deny over the mesh (`scripts/vm/mesh-gate.sh`).

### Notes

- The invitation and transport formats are not frozen: an independent security review is required before
  freezing them (design section 03).
- The Android APK is debug-signed and the Rust bridge is not yet packaged into it; the on-device companion
  flow is unverified (design milestone 04). See [docs/RELEASE.md](docs/RELEASE.md).