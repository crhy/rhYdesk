# rhYdesk 0.1.0 - the first public release

Remote desktop between your own computers, with no servers. Open rhYdesk, pick the computer you want, click
Connect. A phone can carry an invitation from one computer to another; after that the two computers work
without it. Direct by default: it works on your LAN and across networks when there is a usable route. No
sign-up, no relay, no cloud, no telemetry.

This document states what 0.1.0 works, what it does not yet do, the security contract every pairing runs
through, how to install it, how to pair two machines, how to reach one from anywhere, and the licences that
ship with it.

## What works

Everything below was proven by the gates in this tree, not by intention. The full release gate is two fresh
Spaced Linux VMs on an isolated LAN with no internet that pair and control each other in both directions
([docs/GATE.md](GATE.md), `scripts/vm/two-vm-gate.sh`); the last run is recorded there with its evidence.

- **Pairing.** A host issues a single-use invitation as a QR code or as twelve BIP-39 words; the invitation
  expires after five minutes, is consumed exactly once at claim, and the host always approves. Both machines
  show the same five-word verification phrase derived from the handshake, and a copied QR alone cannot
  authorize a session. Proven in both directions (protected invitation with words, and plain QR), over the
  real Noise transport.
- **Sessions.** The controller sees the host's desktop (frames match the real screen, SSIM >= 0.9), moves the
  pointer (within 4 px of where asked) and types into windows. View-only sessions stream frames but drop
  every input event. One controller at a time; a second request cannot displace the first.
- **Host authority.** Consent offers Deny / View only / Allow control and denies after 60 seconds. Revoking a
  grant ends the live session at once and the revoked device is refused on the next connect; a revoke landing
  during the consent prompt is re-checked and refused; a viewer killed mid-keypress leaves no stuck modifier
  on the host.
- **The host always shows a connection.** Every approved session start on the host - consent, an existing
  grant or unattended access - shows a desktop notification: "<name> is connected", the session's mode in the
  body and a "Stop sharing" action that ends the session through the same path as the host strip. Every end,
  whatever ended it, shows "<name> disconnected". While a session is live the connected notification is
  re-shown every five minutes - the persistent indicator, and the one thing the host user can never turn
  off. The host user silences the notifications in the app's settings ("Show when someone is connected",
  default on); nothing about that state travels to the controller. The notifications ride the session D-Bus
  on the Linux desktop, with no sound (task rd44).
- **The computer list and access list.** Computers (outgoing) and Access (inbound) stay independent: sharing
  one computer with another never grants it access here. Rename, pin, search, forget, revoke, and an
  address-book export that carries names and public fingerprints only (it cannot restore access).
- **Status.** The seven status words with their exact display strings; Online requires an authenticated
  response within 45 seconds, silence is never Offline, Unreachable explains "No direct route from here",
  IdentityChanged blocks until a new verified pairing.
- **Remote reach.** Manual IPv4/IPv6/DNS routes (`rhydesk route add ...`), remembered authenticated addresses,
  endpoint hints learned only after a verified session, and port-forwarded hosts behind NAT
  ([docs/REMOTE.md](REMOTE.md)). rhYdesk never opens router ports automatically and never falls back to a
  relay silently.
- **The desktop app.** The Flutter app on Spaced Linux (X11): first run, Computers and Access tabs, share,
  pairing and consent screens, the in-app session screen (fit / actual-size zoom, real OS full screen, touch
  gestures and wheel scroll), the wallet tab, dark and light themes, driven through the Rust FFI bridge that
  spawns the same `rhydesk`/`rhydeskd` binaries the gate uses. 84 app tests plus the workspace suite run in
  CI and in the release workflow.
- **The wallet.** Public desktop cards (device ID, public key, name, platform, endpoint hints - no secrets),
  signed one/some/all bundles with a five-minute expiry, client import as Pending, the one-time phone link,
  and a hard 257-entry limit on sends and imports. The wallet holds no keys to your PCs.
- **The optional managed mesh** (off by default, opt-in). A version-pinned Headscale (v0.29.8, sha256 checked
  at fetch and at runtime) on one owner PC you own, a default-deny ACL generated from your directory, the
  owner's own embedded DERP and no public DERP. The mesh gate proves a direct WireGuard path between members,
  no third-party traffic, and that a mesh peer without an rhYdesk grant is refused at hello
  ([docs/MESH.md](docs/MESH.md), `scripts/vm/mesh-gate.sh`). Mesh membership never authorizes control. The
  owner can also serve the mesh publicly (issue #15): `rhydesk-meshd owner --public-host <name>` certifies
  with Let's Encrypt (TLS-ALPN-01) on the owner's own DDNS name - embedded DERP only, no public DERP - and
  `rhydesk-meshd invite-member` prints the single-use `tailscale up` command for a new member; sysvinit
  scripts for `headscale` and `tailscaled` ship in `packaging/sysvinit` and
  [docs/REMOTE.md](docs/REMOTE.md) walks through it in five steps.
- **The daemon on Spaced.** `rhydeskd` runs from the XDG autostart entry inside your desktop session or from
  the sysvinit script for a headless boot. Both run `rhydeskd --supervise` (issue #14): the supervisor holds
  a single-instance lock (`$XDG_RUNTIME_DIR/rhydeskd-supervise.lock`, so a second login or manual start
  exits quietly) and restarts the daemon after every exit with a 3 s pause - an xrandr change that once
  ended the daemon (X BadMatch on ShmGetImage) no longer locks out an unattended host until the next login.
  More than 10 exits within 60 s wait 60 s before the next start; SIGTERM is forwarded to the daemon and
  ends both. Spaced Linux is sysvinit-only: nothing in rhYdesk adds or names systemd. The sign-in startup
  setting (issue #7) defaults to on at first run and drives the XDG entry: with
  the package installed, disabling writes a `Hidden=true` override in `~/.config/autostart/` and enabling
  deletes it again (deleting the override would re-enable the global entry); a portable install has no global
  entry, so enabling writes the user entry pointing at its resolved daemon and disabling removes it. The
  override lives in the user's config and survives package removal. The toggle never spawns or stops the
  daemon, and the sysvinit boot service is separate and never touched by it.

## What does not yet work

- **Android on real hardware.** The Android app is called **rhYdesk Wallet** (applicationId
  `dev.rhydesk.wallet`; the desktop app stays rhYdesk). The 0.1.0 APK is release-signed (the release
  keystore was generated locally into `app/android/release-keys/` and is never committed) and carries
  the Rust bridge (`librhydesk_ffi.so`) for arm64-v8a and x86_64, so the companion app is no longer a
  bare build preview:
  the installed release-signed APK was driven on the Android emulator against a Spaced Linux host - first
  run, protected pairing, a full session, pointer and typing, and the denial, malformed, expired and
  revoked paths ([docs/INSTALLED-ACCEPTANCE.md](INSTALLED-ACCEPTANCE.md)). What is still unproven is a real
  phone, and rhY will test it: a live camera QR scan is device-only (the emulator's virtual camera could
  not present the share QR in a decodable form, so the strict decode path is proven by a unit test on the
  exact QR the host share prints), pairing on the emulator was proven by manual paste, and no
  physical-device run has happened yet.
- **No copy and paste between computers yet.** The clipboard library (X11 and Win32) exists, but 0.1.0
  sessions do not use it: no clipboard text moves in either direction. 0.1.1 connects it on Linux and
  Windows, shared whenever the host chooses Allow control.
- **Unattended access is not independently reviewed.** `rhydesk unattended <device-id> --days N` (run on
  the host, the owner types `yes`) lets one paired controller connect without the consent prompt for a
  bounded window of 1-366 days; `--off`, `rhydesk revoke` or re-pairing end it, and an approval written while
  a remote session is live is withdrawn by the daemon. **Deliberate exception to design section 03:** on
  Linux the identity stays in the owner-only 0600 vault file, not an OS key store, because the host this was
  built for reboots itself and logs in automatically, and a keyring that stays locked after autologin would
  keep the daemon from starting at all. The 0600 file protects the identity the way OpenSSH protects its host
  keys: anyone who can read the owner's files can take it. The design's security review must cover this
  before unattended access is called finished. The Access tab's per-grant Unattended
  toggle (issue #16) configures the same window with a confirmation dialog; the CLI is
  the other way to set it.
- **File transfer, audio, terminal access, tunneling, remote privilege elevation.** Disabled in the first
  release by design (design section 06).
- **LAN discovery over live multicast.** mDNS discovery with rotating opaque tokens is implemented and unit
  tested, with an explicit address fallback; the two-VM gate blocks discovery on purpose, so live-multicast
  pairing on real hardware is unproven. Pair by QR, words or a manual route.
- **The standalone GTK4 consent prompt.** Feature-gated off (it needs `libgtk-4-dev`). Consent without it
  is never invisible (issue #13): the daemon falls back to a visible `zenity` dialog on a desktop session
  (the .deb recommends `zenity`), and warns loudly at startup naming the missing package when no visual
  prompt is possible. The Flutter app over the daemon control channel remains the attended path.
- **Windows is built and packaged in CI, but unrun on a real machine and out of the 0.1.0 artefacts.** The
  host is implemented - DXGI Desktop Duplication screen capture with a GDI BitBlt fallback, SendInput input,
  a DPAPI-sealed identity vault, a portable single-instance supervisor and a native consent dialog (task rd46) -
  and the MSVC libvpx link is fixed (task rd32, issue #8): `.github/workflows/windows.yml` builds libvpx 1.17.0
  with vcpkg (the source tarball it compiles is checksum-pinned), links it statically through the session crate's
  build script, and compiles, unit-tests and packages the bundle on windows-latest. That mechanism ran green
  end-to-end on the ci/rd30b-windows-link-and-lints branch (run 49702941006: zip + installer + SHA256SUMS). 0.1.0 ships the Windows installer
  and zip. Both carry the Visual C++ runtime DLLs next to the programs, and the bundle job fails when any program
  imports a DLL that is neither shipped nor part of Windows (task rd46c). The toast and tray (task rd46b) and the
  60 s consent window are in. Hand tests of the 0.1.0 test builds on Windows PCs found two bugs, both fixed
  (missing runtime DLLs; Share waiting forever for its helper, task rd46d); the full live acceptance list on a clean
  Windows VM is task rd47b. See [docs/WINDOWS.md](WINDOWS.md) for what is and is not verified. macOS, iOS and Wayland remain unshipped;
  the mockups' Mint screens illustrate the intended experience, not shipped code - the .deb itself does install
  on Mint 22 / Ubuntu 24.04 (see Install above).
- **The invitation and transport formats are not frozen.** An independent security review is required before
  freezing them (design section 03); expect possible breaking changes after 0.1.0.
- **Measured limits.** The 1080p encode test reaches the 20 fps target in CI, but first-frame latency, CPU,
  bandwidth and input-delay measurements, a 100-peer directory, and 200 % scaling validation are acceptance
  targets that are not yet measured (design sections 02, 05, 07).

## The security contract

Every pairing runs through the same contract (design section 03, implemented and tested crate by crate):

- **Identity.** Each install generates its own long-lived Ed25519 signing identity; the device ID is the
  pinned public-key digest. Private material lives in a local 0600 vault and is zeroized when no longer
  needed. Unattended access is a bounded, per-controller window set on the host (see "What does not yet
work" for its key-storage exception).
- **Invitations.** Versioned, signed, bounded to 1 KiB, parsed with explicit size and version limits before
  anything else. 128 random bits from the OS source; the twelve words are a BIP-39 invitation key - never a
  wallet or recovery seed, and words alone cannot locate a machine. Single-use: consumed atomically at claim,
  expired after five minutes on the host's monotonic clock, cancelled on restart or regeneration; failed
  claims are limited and a waiting claimant is never granted access automatically.
- **Protected transfer.** The protected envelope uses HKDF-SHA-256 with a fresh salt and a dedicated context,
  XChaCha20-Poly1305 with a unique nonce, and authenticated version and mode; private endpoints stay inside
  the envelope.
- **Transport.** A reviewed mutually authenticated Noise stream (XK) with the pinned host identity, a client
  key proof and a challenge bound to the session and invitation. The five-word verification phrase comes from
  the handshake transcript and is compared on both ends - a self-signature alone cannot verify the human's
  intended peer. Secrets are compared in constant time and are never logged, stored in the clear, or shown by
  Debug output.
- **Host authority.** The host approves each device once (Deny / View only / Allow control, 60 s timeout
  denies); the current grant is re-checked on every session and every permission change; input originating
  from a remote session is never accepted as an approval. Revoke closes sessions immediately.
- **No servers, no phoning home.** No rendezvous, relay, public STUN, hosted address book, telemetry, update
  check, crash reporter or third-party asset download, and never a silent relay fallback. Network access goes
  only to peers the user chose and to LAN discovery the user enabled. The isolated two-VM gate proves it with
  in-guest packet captures: only A<->B traffic on the wire.

## Install

Set `RHYDESK_DEB_REVISION` to a higher positive integer when shipping a new package of the same workspace version. Check the embedded version with `dpkg-deb -f package.deb Version`.

Both Linux releases install from the same package:

    sudo apt install ./rhydesk_0.1.0-2_amd64.deb

The .deb puts `/usr/bin/rhydesk` (CLI) and `/usr/bin/rhydeskd` (daemon) on PATH, the app under
`/usr/lib/rhydesk/`, the XDG autostart entry for the daemon and the sysvinit script in
`/etc/init.d/rhydeskd`. Its libvpx dependency is the package that provides the soname the daemon
links - libvpx12 on Spaced Linux, libvpx9 on Linux Mint 22 / Ubuntu 24.04 - chosen at build time, so
`scripts/package-linux.sh` produces an installable package on both; it also recommends `zenity`, so
the consent dialog stays visible when the GTK4 prompt is feature-gated off. The service is **not**
started automatically: attended desktop use goes through the autostart entry, and the sysvinit
script is for a headless boot (`update-rc.d rhydeskd defaults` to enable it). Nothing here needs
systemd. The installed .deb was driven through a full session on clean Spaced Linux 12.26.1
guests ([docs/INSTALLED-ACCEPTANCE.md](INSTALLED-ACCEPTANCE.md)); no Mint/Ubuntu machine has run
the acceptance list yet.

The portable form is the tar.gz: unpack `rhydesk-0.1.0-linux-x86_64.tar.gz` and run the app from
its tree, or copy it onto the system. The Windows installer is built in CI but not yet proven on a
real machine ([docs/WINDOWS.md](WINDOWS.md)).

## How to pair two machines

Both machines run rhYdesk on Spaced Linux. Install the .deb (or unpack the tar.gz), then either use the app
or the CLI; the CLI names are the ones the gate uses.

1. **Create identities** (first run does this in the app): `rhydesk init` on each machine.
2. **The host shares.** On Studio: `rhydesk share` prints a QR invitation (add `--words` for the twelve
   words, `--advertise` to announce on the LAN while the window is open). In the app: the bottom strip's
   "Show QR code". The invitation is single-use and expires in five minutes.
3. **The client claims.** On Road: `rhydesk add "<qr-text>"` (or `--words "..."` for a protected envelope,
   `--discover` to find the host on the LAN, `--host ip:port` when neither works; `--name` labels the claimant —
   Road itself — as the host will see it, while `share --name` is the host's own name, and without `--name` the
   claimant is labelled with the display name its first run chose). In the app: Add computer,
   then scan or paste.
4. **Verify and approve.** Road contacts Studio and proves possession of its key; both machines print the
   same five-word phrase - compare them in person. Studio approves (View only or Allow control) and picks the
   permissions; Road saves Studio once the authenticated receipt arrives. The phone, if one carried the
   invitation, can now go offline.
5. **Connect.** `rhydesk connect studio`, or pick Studio in the app and click Connect. The success line names
   the route it used.

**Across networks.** Store a reachable address as a manual route - `rhydesk route add studio
203.0.113.10:21001` (IPv4 with a forwarded port), `rhydesk route add studio [2001:db8::10]:21001` (IPv6), or
`rhydesk route add studio studio.example:21001` (a DNS name, resolved when dialled). rhYdesk never opens
router ports for you. Two restrictive NATs may have no direct route; rhYdesk will not relay - see
[docs/REMOTE.md](REMOTE.md). **Optional mesh.** When you want one coordinator, run the pinned Headscale on a
PC you own and enroll members ([docs/MESH.md](docs/MESH.md)); it is coordination over a direct path and never
authorizes control.

**Stop or revoke.** Access tab -> Revoke ends that client's live session at once and refuses its next
connect; Revoke all and New QR code cancel every outstanding invitation. Each asks "Are you sure?" naming
exactly what changes first.

## Remote access from anywhere

rhYdesk reaches a host across networks whenever there is a direct route - no relay, no rendezvous, no
silent fallback. Three ways, all written up in [docs/REMOTE.md](REMOTE.md):

- **A manual route.** Store a reachable address the host listens on - `rhydesk route add studio
  203.0.113.10:21001` (IPv4, IPv6 or a DNS name) - with the router's port forward to the host already
  in place. rhYdesk never opens router ports for you.
- **A learned address.** After any verified session the host's current endpoint is remembered; address
  changes are learned only from a verified session, never from an unauthenticated hello.
- **The owner's own mesh, served publicly** (issue #15). Run the pinned Headscale on a PC you own with
  `rhydesk-meshd owner --public-host <your-ddns-name>` (forward 443/tcp, 3478/udp and 41641/udp to it),
  enroll the home machines, then `rhydesk-meshd invite-member` prints the single-use `tailscale up`
  command for a laptop on the road. The path stays direct WireGuard between members - embedded DERP on
  the owner only, no public DERP. [docs/REMOTE.md](REMOTE.md) walks through it in five steps;
  [docs/MESH.md](MESH.md) covers the mesh itself.

Two restrictive NATs with no forward may have no direct route; rhYdesk will not relay and reports
"Unreachable" rather than reaching out to a server you did not choose.

## What ships, and how it is built

The release workflow (`.github/workflows/release.yml`) runs on `v*` tags and produces, with a sha256 for each
artefact attached to the GitHub release:

- `rhydesk-0.1.0-linux-x86_64.tar.gz` - the desktop bundle: the Flutter app with its Rust bridge beside it,
  plus the `rhydesk` CLI and the `rhydeskd` daemon. Unpack and run, or copy the tree onto the system.
- `rhydesk_0.1.0-2_amd64.deb` - the same payload installed system-wide: `/usr/bin/rhydesk` (CLI) and
  `/usr/bin/rhydeskd` (daemon) on PATH, the app under `/usr/lib/rhydesk/`, the XDG autostart entry for the
  daemon, and the sysvinit script in `/etc/init.d/rhydeskd`. The service is **not** started automatically:
  attended desktop use goes through the autostart entry, and the sysvinit script is for a headless boot
  (`update-rc.d rhydeskd defaults` to enable it). It runs on Spaced Linux, Linux Mint and Ubuntu -
  nothing here needs systemd.
- `rhydesk-wallet-0.1.0.apk` - **release-signed** (the local release keystore, gitignored; the same
  `app/android/key.properties` the build reads), carrying the Rust bridge for arm64-v8a and x86_64. The
  companion app is proven on the emulator (see above) but not on real hardware yet. One honest limit: the
  CI workflow builds this APK without the key (no CI secret exists), so a tag-triggered build produces a
  debug-signed APK under the same name; the release-signed 0.1.0 APK is the locally built `dist/` artefact.
  Until the keystore is added as a CI secret, attach this artefact to the release by hand.
- `SHA256SUMS` - one line per artefact.

The workflow also runs the honest gates before building anything: `cargo fmt --check`, `cargo clippy
--workspace --all-targets -- -D warnings`, `cargo test --workspace` (with `RHYDESK_REQUIRE_XVFB=1` so the X11
tests cannot silently skip) and `flutter test`. The two-VM gate (`scripts/vm/two-vm-gate.sh`) is re-run
against the packaged artefacts for every release; its result and evidence live in [docs/GATE.md](GATE.md) and
`build/two-vm-gate/<date>/`.

Reproduce the artefacts locally with `scripts/package-linux.sh` (the same script CI runs): it builds the Rust
release binaries and the Flutter bundle, assembles the tar.gz and the .deb, and writes SHA256SUMS.

The Windows equivalents have run: `scripts/package-windows.ps1` plus `packaging/windows/rhydesk.iss`
produced the ZIP and the installer on the ci/rd30b branch's green run (49702941006), and
`.github/workflows/windows.yml` - now with a checksum-pinned libvpx 1.17.0 (task rd32) - compiled, unit-tested
and packaged the task rd46 Windows host on the ci/rd46-windows-host branch. The tag release still carries no
Windows artefacts and no Windows machine has run the acceptance list, so treat anything Windows as unproven on
real hardware ([docs/WINDOWS.md](WINDOWS.md)).

## Licences

- **rhYdesk is under the rhY License 1.0** ([LICENSE](../LICENSE)), a modified GPL 3. Code adapted from
  [RustDesk](https://github.com/rustdesk/rustdesk) (AGPL-3.0) keeps its copyright notice and an
  `Adapted from RustDesk <path> @ <commit>` header; the adapted files in 0.1.0 are
  `crates/rhydesk-session/src/capture.rs`, `encode.rs`, `input/keysym.rs` and `vpx.rs`. Point 7 of the rhY
  License offers the same work under the GNU GPL version 3 or later, which satisfies the AGPL for a program
  that contains those files; the AGPL text ships in `LICENSES/AGPL-3.0.txt`. Distributing rhYdesk
  binaries (the .deb, the tar.gz, the APK) carries the AGPL obligation to offer the corresponding source -
  this repository is that source. The borrowed files are listed in [LICENSING.md](LICENSING.md).
- **Headscale is BSD-3-Clause** (Copyright (c) 2020, Juan Font). It is run as a separate, version-pinned
  program (v0.29.8, sha256 recorded in `crates/rhydesk-mesh/headscale.pin`), never linked into rhYdesk; its
  licence ships beside it in `crates/rhydesk-mesh/LICENSE.headscale`, and `scripts/fetch-headscale.sh` plus
  the runtime verifier refuse any binary that is not the pinned release.
- Third-party crates keep their own licences; the workspace depends only on reviewed libraries
  (`ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`, `hkdf`, `sha2`, `snow`, `bip39`, `rand_core`,
  `subtle`, `zeroize`, `mdns-sd`, `serde`, `serde_json`, `base64ct`, `unicode-segmentation`, `thiserror`,
  `libc`) - no hand-rolled crypto.
- **The Windows bundle ships the VC++ runtime app-local**: VCRUNTIME140.dll, VCRUNTIME140_1.dll and
  MSVCP140.dll, copied from the build machine's Visual Studio redist next to the programs, because the
  MSVC-built binaries import them and a clean PC has none of them installed (issue #4). Microsoft's
  Visual Studio redistribution terms permit shipping these runtime files app-local with the
  application; the bundle's DLL closure is proven in CI on the zip and on the installed tree
  (`scripts/windows/check-dll-closure.ps1`).
