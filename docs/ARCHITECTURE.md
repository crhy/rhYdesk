# rhYdesk architecture (plan 0.1, 2026-12-11)

How the design in [DESIGN.md](DESIGN.md) is built. rhY's direction: a new codebase, reusing as much RustDesk and
Headscale code as needed. Everything here is a plan until a milestone's demonstration passes.

## Shape

One Rust workspace (`crates/*`), one Flutter app later (Linux desktop + Android, bridged to Rust like RustDesk does).
The security and networking core is plain Rust libraries with tests and no UI, so it can be built and checked first.

| Crate | Job | Reuse |
|---|---|---|
| `rhydesk-identity` | Per-install Ed25519 signing identity, device ID = pinned public key digest, short fingerprint, protected key storage | new |
| `rhydesk-invite` | Versioned signed invitation (<= 1 KiB), QR text encoding, 12-word secret (BIP-39), protected envelope (HKDF-SHA-256 + XChaCha20-Poly1305) | new |
| `rhydesk-directory` | Outgoing computer list (aliases, pins, routes) and the separate inbound access grants; local persistence | new |
| `rhydesk-status` | Online / Checking / Offline / Unreachable / Pending / Access revoked / Identity changed, probe scheduling | new |
| `rhydesk-transport` | Mutually authenticated encrypted stream with pinned keys and a verification phrase from the handshake transcript | Noise (`snow`) |
| `rhydesk-discovery` | LAN discovery with rotating opaque tokens, explicit address fallback | mDNS crate |
| `rhydesk-session` | Screen capture, video encoding, input injection, clipboard | RustDesk `scrap`, `enigo`, codec code (AGPL) |
| `rhydesk-daemon` | Host service: identity, access checks, consent prompts, sessions; SysVinit script on Spaced | new |
| `rhydesk-cli` | Developer tool used by the gates: generate identities, issue/redeem invitations, pair two processes | new |
| `rhydesk-ffi` | Flutter bridge: runs the session lifecycle, frames and input in-process so the app connects, views and controls without spawning the Unix CLI or X11 viewer | new |
| `rhydesk-mesh` | Optional managed mesh: runs a version-pinned Headscale and a Tailscale client, default-deny policy, no public DERP | Headscale binary (BSD) |

Boundary rule from the design: the session engine only ever receives a verified peer identity, the allowed capabilities and an
authenticated stream. Mesh membership never authorizes control. Directory, pairing and transport never depend on the mesh.

The session core is portable (task rd26). `rhydesk-session` and `rhydesk-ffi` run capture, frames, input and the session
lifecycle in-process, so the Flutter app connects, views and controls on Linux desktop and Android without spawning the Unix
CLI or the X11 viewer — Android becomes an actual controller, not only a pairing companion. Platform adapters for capture,
input, consent and protected identity storage fail explicitly on unsupported backends; Unix-only imports are target-gated, and
`scripts/check-platforms.sh` compiles the workspace for Android arm64 and Windows. Linux desktop keeps an in-app session
screen, and the CLI viewer remains only for the two-VM gate below.

The sign-in startup setting (issue #7) lives in the machine record and drives the platform registration — the
XDG autostart entry `rhydeskd.desktop` on Spaced Linux, the HKCU Run value `rhYdesk` on Windows — read back
after writing before success is reported. It never spawns or stops the daemon and never touches the sysvinit
boot service. Sign-in start and pre-login start are distinct: the setting covers the logged-in session only;
the boot service is a separate opt-in, and on Spaced it is named `update-rc.d`, never systemd.

The [Tailremote assessment](research/tailremote.md) (2026-12-13) records possible encoder and latency-test references for the
session milestone. No code is adopted; the X11 target, authentication boundary and direct-only networking requirements remain
the criteria for any reuse.

## Licensing

rhYdesk is under the rhY License 1.0 (see LICENSE), a modified GPL 3. Code copied from RustDesk is AGPL-3.0 and keeps
its own terms; point 7 of the rhY License offers the program as a whole under the GNU GPL version 3 or later, which
satisfies the AGPL for a program that contains those files (the AGPL text ships in `LICENSES/AGPL-3.0.txt`). Every
copied file keeps its original copyright notice and gets a header naming the RustDesk file and commit it came from;
the list is in [LICENSING.md](LICENSING.md). Headscale (BSD-3-Clause) is run as a separate,
pinned program, not linked; its licence ships alongside it.

## Order of work

1. **Core (now):** identity, invite, directory, status, transport, plus the CLI. Gate: `cargo test`, `cargo clippy -D warnings`,
   `cargo fmt --check`; two CLI processes pair over loopback and show the same verification phrase.
2. **Session:** borrow RustDesk capture/encode/input; first frame between two processes on Spaced MATE (X11, Compiz).
3. **Desktop app:** Flutter UI per the mockups (themes, list, rename, access, consent).
4. **Android companion:** scan, link phone, deliver invitation, transfer QR.
5. **Remote use:** IPv6, manual IPv4, double NAT, changing addresses, no internet.
6. **Managed mesh:** Headscale on an owner PC, direct paths only, outage and backup tests.

## Done means two VMs control each other (rhY, 11 December 2026)

rhYdesk is not finished until this passes, and every release re-runs it:

- Two fresh Spaced Linux VMs (KVM, the live ISO or an install), on one private virtual network with **no internet access**, built
  like the Spaced repo's two-machine `network-services-gate` (two guests, socket networking, headless with VNC for screenshots).
- rhYdesk installed on both. A pairs with B through the real flow (QR text or 12 words, B approves), and B pairs with A.
- **A controls B:** A sees B's desktop (a screenshot of A's viewer matches B's screen), moves B's pointer and types into a B window,
  and B's screen shows the result. Then **B controls A** the same way.
- The host strip shows the controller; Stop sharing and Revoke end the session at once; a revoked peer cannot reconnect.
- A network capture on the private network shows only traffic between A and B (no rendezvous, relay, STUN or DNS lookups).
- The gate script lives in `scripts/vm/` and runs headless; it saves the screenshots and the capture as evidence.

Independent security review is required before the invitation and transport formats are frozen (design section 03).
