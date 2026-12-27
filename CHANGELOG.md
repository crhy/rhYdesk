# Changelog

All notable changes to rhYdesk. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow semantic versioning. The first release runs on Spaced Linux and Windows and ships an
Android controller ([docs/RELEASE.md](docs/RELEASE.md) lists what works and what does not yet).

## Unreleased

- A phone that joined the mesh can now reach the pairing it was invited to: the mesh owner opens that one listener
  to that one phone while the pairing runs, and keeps the route only while the phone's grant lives (#29).
- The mesh owner applies new grants, revocations and expiries within about a second, without a manual reload.
- A still screen is no longer encoded 30 times a second: once the picture is sharp, one frame a second keeps the
  connection checked, and any change is sent at once (#35).
- Input that arrives right after control was taken away is judged by the new rights, however quiet the session was.
- A still screen is no longer grabbed at all: the X DAMAGE extension on X11 and DXGI Desktop Duplication on Windows
  report that nothing moved, so an idle host reads no pixels; the pixel comparison stays as the fallback when change
  tracking is unavailable (#35).

## test2 refresh - 2026-12-22

- Start the host when Incoming is enabled and recognize a running sign-in host.
- Show Android embedded enrollment status and explain which owner QR to scan.
- Ship Debian version 0.1.0-2 so earlier test packages upgrade through APT.
- Retain the test2 Android signer and application ID with version code 3.
- See the [setup guide](docs/TEST2.md) and [test record](docs/TEST2-VALIDATION.md) for verified downloads, hardware checks and the Headscale pairing limitation.

## 0.1.0 - 2026-12-18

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
  input injection, and the clipboard library (not yet connected to sessions: copy and paste between
  computers arrives in 0.1.1). Code adapted from RustDesk
  (AGPL-3.0); adapted files keep their copyright notices.
- **Daemon** (`rhydesk-daemon`, `rhydeskd`): host service with consent (Deny / View only / Allow control,
  60 s timeout denies), per-session grant checks, one controller at a time, frames streamed and input applied
  only with Control; revoke and New QR close live sessions at once through an `access.json` watch. Ships with
  the Spaced sysvinit script (`packaging/sysvinit`) and the XDG autostart entry (`packaging/xdg-autostart`);
  no systemd anywhere.
- **Unattended access** (a21b8cf): a per-controller window (1-366 days) approved on the host -
  `rhydesk unattended <device-id> --days N` with the owner typing `yes`, or the Access tab's Unattended
  toggle (issue #16) - served without the consent prompt; `--off`, `revoke` or re-pairing end it, and an
  approval written while a remote session is live is withdrawn, so a remote controller can never approve
  itself. The identity stays in the owner-only 0600 vault file, a deliberate exception to design section 03
  recorded in [docs/RELEASE.md](docs/RELEASE.md).
- **Supervise** (`rhydeskd --supervise`, issue #14): a flock-guarded restart loop with a 10-exits/60 s
  backoff cap and SIGTERM forwarding; the sysvinit script and the XDG autostart entry both run it, so an
  xrandr change that once ended the daemon no longer locks out an unattended host until the next login.
- **Visible consent** (issue #13): with the GTK4 consent prompt feature-gated off, the daemon falls back to
  a visible `zenity` dialog on a desktop session (the .deb recommends `zenity`) and warns loudly at startup
  when no visual prompt is possible.
- **CLI** (`rhydesk-cli`, `rhydesk`): `init`, `share`/`new-qr` (QR or twelve words), `add` (QR, words, file,
  `--discover`), `list`, `access`, `revoke`, `connect`, `receipt`, `status` and `route add|remove|list`
  (manual IPv4/IPv6/DNS routes).
- **Remote routes** (rd17, rd24): remembered authenticated addresses, post-handshake address hints that are
  only learned from a verified session, one route resolver for pairing, status and Connect, and the
  Unreachable ("No direct route from here") vs Offline distinction.
- **Flutter desktop app** (`app/`): Computers and Access tabs, first run, share, pairing and consent screens,
  the in-app session screen (fit / actual-size zoom, real OS full screen, touch gestures - drag moves the
  pointer, tap clicks, long-press right-clicks - and wheel scroll), the wallet tab, dark and light themes from
  the design, driven through the `rhydesk-ffi` bridge that spawns the same `rhydesk`/`rhydeskd` binaries the
  gate uses; 84 widget/unit tests.
- **Wallet** (`rhydesk-wallet`): public wallet cards (device ID, public key, name, platform, endpoint hints -
  no secrets), signed one/some/all desktop bundles with a five-minute expiry, client import as Pending,
  the one-time phone link, and a 257-entry send/import limit.
- **Managed mesh** (`rhydesk-mesh`, optional, off by default): version-pinned Headscale (v0.29.8, sha256
  recorded and verified at fetch and at runtime) on one owner PC, a default-deny ACL generated from the
  directory, embedded DERP on the owner only and no public DERP; mesh membership never authorizes control.
  The owner can serve the mesh publicly (issue #15): `rhydesk-meshd owner --public-host <name>` certifies
  with Let's Encrypt (TLS-ALPN-01) on the owner's own DDNS name, embedded DERP only and no public DERP, and
  `rhydesk-meshd invite-member` prints the single-use `tailscale up` command for a new member - sysvinit
  scripts for `headscale` and `tailscaled` ship in `packaging/sysvinit`, and
  [docs/REMOTE.md](docs/REMOTE.md) walks through it in five steps.
- **Windows host and app** (issue #4, rd46-rd46d): DXGI Desktop Duplication capture with a GDI fallback,
  SendInput keyboard and mouse by hardware scan code, a native
  consent dialog, a tray icon with Stop sharing and connected/disconnected balloons, a single-instance
  supervisor and sign-in autostart. Installer (Inno Setup) and portable zip; both carry the Visual C++
  runtime next to the programs, and CI fails if any program in the bundle needs a DLL that is neither shipped
  nor part of Windows. The app finds its own `rhydesk`/`rhydeskd` right after install, no sign-out needed.
- **Connected notification** (rd44): the host always shows who is connected - a desktop notification with
  Stop sharing when a session starts, another when it ends, repeated every five minutes while it lasts.
- **rhYdesk Wallet for Android** (rd42, rd43): release-signed APK for arm64-v8a, armeabi-v7a and x86_64,
  application ID `dev.rhydesk.wallet`, a fully free QR scanner (no Google libraries) and an F-Droid-ready
  build recipe (`packaging/fdroid`).
- **New look** (rd45): the rhYdesk logo, wordmarks and colours from rhydesk.com across the desktop and
  Android apps, the session top bar redesign and small-size icons.
- **Packaging and release** (rd19): the Linux desktop bundle as tar.gz plus a .deb carrying the sysvinit
  script and the XDG autostart entry, the Android APK (release-signed for 0.1.0), the Windows installer and zip, sha256 for every artefact,
  and `.github/workflows/release.yml` on `v*` tags (Rust fmt/clippy/test, `flutter test`, both bundles,
  checksums attached to the GitHub release). The .deb's libvpx dependency is the package that provides the
  soname the daemon links - libvpx12 on Spaced, libvpx9 on Linux Mint 22 / Ubuntu 24.04 - so one script
  builds an installable package on both (424f36f).
- **Gates**: two fresh Spaced Linux VMs on an isolated LAN with no internet pair and control each other in
  both directions - pointer landing, typing, frame match (SSIM >= 0.9), view-only input dropped, revoke
  ending live sessions, no stuck modifier, isolation proven by in-guest packet capture
  (`scripts/vm/two-vm-gate.sh`, `docs/GATE.md`); the mesh gate proves a direct WireGuard path with no public
  DERP and default-deny over the mesh (`scripts/vm/mesh-gate.sh`).

### Fixed

- **The host survives resolution changes** (346b567): Xlib's default error handler used to exit the daemon
  on the BadMatch a resolution change caused; a counting handler replaces it, the capturer checks the root
  size before each grab and reports GeometryChanged, and the capture thread reopens the screen at the new
  size. The viewer also keeps the previous frame painted while the next decodes (no more flicker) and
  forwards named keys and shortcuts (Backspace, Delete, Home/End, Page Up/Down, Insert, F1-F12,
  Ctrl/Alt/Super) as keysyms.

### Notes

- The invitation and transport formats are not frozen: an independent security review is required before
  freezing them (design section 03).
- The Android APK is release-signed (the local release keystore, never committed) and carries the Flutter
  engine and the Rust bridge (`librhydesk_ffi.so`) for arm64-v8a, armeabi-v7a and x86_64, so the phone is a real controller and not only a
  pairing companion; the full controller flow was driven on the emulator against a Spaced Linux host
  ([docs/INSTALLED-ACCEPTANCE.md](docs/INSTALLED-ACCEPTANCE.md)), but no real-phone run has happened
  yet - live camera QR scan is device-only (design milestone 04). The tag-triggered CI build is
  debug-signed until the keystore becomes a CI secret. See [docs/RELEASE.md](docs/RELEASE.md).
- Windows: the installer and zip are tested by CI on every change and were run by hand on Windows PCs during
  the 0.1.0 test builds, where they found two bugs that are fixed in 0.1.0 (missing Visual C++ runtime;
  Share waiting forever for its command-line helper). The administrator prompt (UAC) and the lock screen
  cannot be seen or controlled, and programs running as administrator ignore remote input
  ([docs/WINDOWS.md](docs/WINDOWS.md)).
- The .deb is built installable on Linux Mint 22 / Ubuntu 24.04 as well (its libvpx dependency follows
  the soname the daemon links), but no Mint/Ubuntu machine has run the installed acceptance list yet -
  only clean Spaced Linux 12.26.1 guests are proven.