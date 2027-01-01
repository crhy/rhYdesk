# rhYdesk vs TailRemote: a security comparison from the code

Task tr3 (issue #2). Both programs read at what the code shows, not at what the
READMEs claim: rhYdesk at this branch (main 3377615 plus the dp1-dp4 and tr1-tr2
merges), TailRemote at v2.5.1 `aeb64bb`
(`target/ref/tailremote`). [research/tailremote.md](research/tailremote.md)
reviewed the older `8a7defa`; the security-relevant changes since
(`2adf9ad` SDP/DTLS/SRTCP hardening, `6c41c38` rate limiting, settings ACLs,
tailscale path checks, `00ef4b1`/`6091f09` PAM unlock, `ba8b52f` token persisted
to disk) are folded in below.

The two trust models are different in kind: rhYdesk pins per-install device keys
and asks the host user per session; TailRemote delegates identity to a Tailscale
tailnet (default) or shares one bearer token (Direct Mode), and never asks.

## 1. Pairing

**rhYdesk.** An invitation is a versioned, signed bundle (format 2/3/4,
`crates/rhydesk-invite/src/invitation.rs:12-27`) carrying a fresh 128-bit secret
as 12 BIP-39 words; the words are never compared, the AEAD tag verifies them
(`words.rs:10-26`). The QR payload is capped at 1 KiB (`envelope.rs:21,32`),
the sealed preface is a fixed length (`sealed.rs:23,32`), and redemption is
single-use with an explicit replay log (`book.rs:36-44`), expiring after five
minutes on the host clock and consumed atomically on approval
(`docs/DESIGN.md:53-59`). A phone-passed grant intersects the ticket's scope
with the phone's (`crates/rhydesk-daemon/src/hub.rs:789-795`).

**TailRemote.** No pairing at all. Tailscale mode delegates identity to the
tailnet (`SECURITY.md:7`, `linux/src/tr_tailscale.c:197-306` shells out to
`tailscale status --json`); Direct Mode shares one host-generated token. The
token is 6 Crockford-base32 characters (~30 bits) from `getrandom()`
(`linux/src/host/tr_host.c:65-114`), presented by `GET /t/<code>`, `?token=`, or
`POST /api/auth` and then by an HttpOnly cookie (`tr_host_http.c:387-509`).

**Verdict:** rhYdesk is stronger: a per-pair 128-bit secret with replay
protection versus a shared ~30-bit bearer code. TailRemote's token is also
written to disk in clear (`tr_settings.c:394-417`) and printed on stdout at
startup (`linux/src/main.c:581-583`); rhYdesk's invitation secret exists only
in the QR and the wallet.

## 2. Identity

**rhYdesk.** Every install generates an Ed25519 identity, zeroized on drop
(`crates/rhydesk-identity/src/identity.rs:8-18`); the device ID is a SHA-256
digest of the key (`device_id.rs:9,26-41`). A separate X25519 static key is
pinned through Ed25519 attestation inside the Noise handshake
(`crates/rhydesk-transport/src/keys.rs:10-20`), and the handshake pins the
claimed remote key or fails (`transport/src/session.rs:409-414`).

**TailRemote.** Identity is the Tailscale node (WireGuard key, delegated) or
nothing in Direct Mode: any cookie holder is "the host's viewer". The tailscale
binary itself is path-validated (root-owned, not group/world-writable,
`tr_tailscale.c:93-142`); a per-boot random `local.key` guards loopback local
API calls (`tr_host_http.c:41-54`, `tr_settings.c:457-506`).

**Verdict:** rhYdesk is stronger: cryptographic per-device identity everywhere.
TailRemote's Direct Mode has no per-device identity at all - one shared secret
for everyone.

## 3. Encryption

**rhYdesk.** Noise XK with pinned statics, `Noise_XK_25519_ChaChaPoly_SHA256`
(`transport/src/session.rs:25`), prologue `rhYdesk transport v1`
(`session.rs:15`); on QUIC the exporter value joins the prologue so a MITM with
two exporter values fails (`crates/rhydesk-quic/src/lib.rs:12-15`, tested in
dp1 step 7). Frames are capped at 65535 bytes with the length checked before
any allocation (`session.rs:28,162-167`), keys rekey after 1 MiB (`session.rs:31`).
The plaintext preface is bounded to 512 bytes and carries no secret
(`crates/rhydesk-core/src/preface.rs:16,21-38`). Everything, including the
hello, is either bounded plaintext (512 B, `protocol.rs:50`) or inside Noise.

**TailRemote.** Tailscale mode: TLS via Tailscale Serve plus WebRTC DTLS 1.2
(MbedTLS, `tailrtc/src/dtls.c:452-454`), one SRTP profile
`AES128_CM_HMAC_SHA1_80` (`dtls.c:89-90`), RFC 3711 KDF (`srtp_wrap.c:115-151`),
auth verified before decrypt (`srtp_wrap.c:711-719`), per-SSRC replay windows
(`srtp_wrap.c:693-708`), and the DTLS cert fingerprint must match the SDP
fail-closed (`dtls.c:507-521`). Direct Mode: **plain HTTP** for signaling and
auth - SECURITY.md:8 admits token/cookie interception and SDP MITM on an
untrusted LAN.

**Verdict:** comparable engine quality (both pin the peer and verify before
acting), rhYdesk stronger in deployment: encrypted by default on every path,
including LAN, where TailRemote is plaintext by design. TailRemote's SRTP
replay window has no rhYdesk analogue because Noise is a stream and QUIC
carries its own replay protection; that is a wash, not a gap.

## 4. Consent

**rhYdesk.** The host user decides per session: Deny / View only / Allow
control, 60 s timeout denies (`crates/rhydesk-core/src/protocol.rs:61`,
`crates/rhydesk-daemon/src/consent.rs:1-14,31-38`, `docs/DESIGN.md:98-104`).
Rights are grant ∩ request ∩ decision, re-evaluated every pump pass, and losing
control mid-session releases every held key (`session.rs:799-805,1043-1057`).
A revoke during the prompt denies (`hub.rs:592-595`, tested
`hub.rs:3850`). The standing-grant rule (DESIGN §09, `docs/DESIGN.md:167+`)
removes the prompt only for a device that proved a live invitation's secret.

**TailRemote.** None. SECURITY.md:15: "intentionally does not add per-session
approval prompts". Any tailnet peer or LAN token holder gets full control the
moment `POST /api/offer` lands (`tr_host_offer.c:101`).

**Verdict:** rhYdesk is stronger; this is the largest difference between the
two programs.

## 5. View-only

**rhYdesk.** Scope bits View=1, Control=2, Clipboard=4
(`crates/rhydesk-directory/src/grant.rs:20-26`); clipboard is separately
approved and session-scoped, and its worker is dropped when the scope narrows
(`session.rs:1059-1083`).

**TailRemote.** No view-only tier. `viewing` only means "a session is attached"
(`tr_host_status.c:462-484`); a token holder gets input injection
unconditionally (`tr_host_offer.c:366-368`).

**Verdict:** rhYdesk is stronger.

## 6. Unattended access

**rhYdesk.** Allowed per controller with an explicit expiry; the window ends at
`unattended_until` or grant expiry, never outlasts the grant
(`grant.rs:186-194`), is served without a prompt (`session.rs:867-878`), and
requires a working protected key store - the plain-file backend disables it
(`crates/rhydesk-identity/src/vault.rs:74-77,106-108`, DESIGN.md:98-104).

**TailRemote.** Unattended is the whole design: no prompt, no expiry, no store
requirement (SECURITY.md:15). The only interactive gate is the GNOME lock:
logind `LockedHint` kills sessions and PAM unlock restores them
(`tr_host_lock.c:30-53,347-411`), rate-limited to 5 failures/minute
(`tr_host_lock.c:379-390`).

**Verdict:** rhYdesk is stronger on the access model (expiry, store gate);
TailRemote has a feature rhYdesk lacks - remote unlock of a locked screen -
which is a feature gap, not a security weakness.

## 7. Revoking a device

**rhYdesk.** Per device: the `revoked` flag fails `authorize`
(`crates/rhydesk-directory/src/access.rs:101-116`); revoking a phone kills the
phone and every grant it passed on (`grant_store.rs:379`); running sessions end
within a second via the stop channel and stream cut (`session.rs:312-316`,
`hub.rs:496-498`); a revoked device cannot return with an old ticket
(`hub.rs:777-781`); addresses can be blocked for 24 h (`block.rs:28`); attempts
are logged, 500 entries over 7 days (`attempts.rs:32-39`).

**TailRemote.** No per-device revocation. The kill switch is rotating the
shared Direct token (`tr_host_http.c:547-554`), which bumps a generation that
invalidates in-flight offers (`tr_host_http.c:273-287`) and force-closes every
direct session; sessions can be kicked one by one by the owner IP
(`tr_host_sessions.c:140-156`). The cookie *is* the token with a 1-year
Max-Age and no expiry (`tr_host_http.c:408`); in tailnet mode revocation is
whatever the Tailscale ACL says.

**Verdict:** rhYdesk is stronger: individual devices, phones, tickets and
addresses, with an audit log. TailRemote's only individual lever is the session
kick; its credential itself never expires.

## 8. Secrets on disk

**rhYdesk.** The identity vault is an atomic 0600 file in a 0700 directory with
a format version byte, plaintext zeroized before drop, and never regenerated on
corruption (`vault.rs:128-129,137-150,162-208,216`). Windows seals with DPAPI
(`identity/src/win_sealer.rs:63-66`), Android with the OS Keystore
(`ffi/src/keystore.rs:63-66`); the Linux daemon keeps a plain 0600 file and
disables unattended access without a sealer (`vault.rs:74-77`). Grants and the
computer list are 0600 JSON (`directory/src/store.rs:43-62`). The control token
is 32 OS-random bytes, 0600 (Windows: owner-only ACL), compared in constant
time (`daemon/src/control.rs:305-340,381-390`).

**TailRemote.** The Direct token sits in clear JSON in
`~/.config/tailremote/settings.json` (`tr_settings.c:394-417`), written atomically
0600 after `verify_or_repair_parent_dir` checks and repairs the parent
directory: owner-only, chmodded to 0700, refused when owned by someone else
(`tr_settings.c:17-46`). `local.key` is 0600 with owner check, size cap and
`O_NOFOLLOW` (`tr_settings.c:457-506`). macOS mirrors the 0600 model
(`macos/Sources/TailRemote/DirectNetwork.swift:354,434`). The token is also
printed on stdout (`main.c:581-583`).

**Verdict:** comparable hygiene (0600 atomic writes, zeroize, platform sealers
on both sides where they exist). **TailRemote does one thing better**: it
verifies and repairs the secret store's parent directory on every write.
rhYdesk's vault and directory store set the mode only when they create the
directory (`vault.rs:118-129`, `store.rs:43-52`) and never check an existing
one - a pre-existing 0755 data directory stays 0755. The secret files are still
0600, so this is directory exposure and a swap vector on a foreign-owned
directory, not plaintext secrets; it is fixed in this task (see the notes).

## 9. Input from the network before approval

**rhYdesk.** The pre-handshake surface is small and bounded: a 512-byte hello
with a 5 s absolute deadline against trickled bytes (`protocol.rs:50`,
`session.rs:64,125-126`), version and key checks before the handshake
(`session.rs:163-211`), a per-IP connection limiter of 6/min with a 30/min total
and a 1000-address cap (`protocol.rs:1164-1230`, `hub.rs:1225-1230`), silent
close for strangers (`session.rs:250-264`). On QUIC a knock filter sits below
the stack: 57-byte knock, MAC under a pair-derived key, 60 s window, 256 knocked
sources, 1024 replay entries, 64 MAC checks per 10 s per source, answer never
larger than the knock (`crates/rhydesk-quic/src/knock.rs:36-52`). Candidate
lists from outside are capped at 16 entries with 256 sends per list
(`candidates.rs:15,20`). The ticket is read inside Noise and capped
(`session.rs:419-421`, `TICKET_MESSAGE_MAX_BYTES`). The pre-approval fuzz suite
(`crates/rhydesk-daemon/tests/preapproval_fuzz.rs`) feeds malformed, cut-off,
oversized and replayed bytes to every one of these parsers.

**TailRemote.** tailhttp caps headers at 64 KiB, body at 4 MiB, 64 connections
(`tailhttp/tailhttp_request_internal.h:23-25`); the tailnet proxy, Host,
CGNAT-range and Origin checks run before any API work
(`tr_host_http.c:325-380`); the offer's `clientId` is capped at 64 bytes and
fps/bitrate validated (`tr_host_offer.c:131-162`); the unlock endpoint parses
JSON by hand with strict UTF-8 validation and wipes the password
(`tr_host_lock.c:196-293`); ICE/STUN is fingerprint-checked
(`ice_stun.c:169-213`). Direct Mode auth is rate-limited per IP with
Retry-After backoff (`tr_host_http.c:72-104`).

**Verdict:** both bounded and both check before acting. rhYdesk's knock filter
means strangers get silence before the stack even sees them - TailRemote's
Direct Mode port answers everyone on the LAN. TailRemote's per-failure
backoff with Retry-After is slightly more precise than rhYdesk's
connection-window limiter (6/min per IP regardless of outcome), but both cap a
flood; rhYdesk additionally keeps the 7-day attempt log TailRemote lacks.

## 10. Privileges

**rhYdesk.** The daemon runs as the desktop user; input injection is XTEST into
the logged-in display (`daemon/src/main.rs:8`, `desktop.rs:1439`,
`session/src/input/x11.rs:55-118`) - no setuid, no pkexec, no sudo. The mesh
owner runs one explicit `sudo tailscale up` (`mesh/src/invite.rs:70`); the
headscale binary is sha256-pinned before execution (`mesh/src/pin.rs:15-31`)
and the ACL is default-deny with one rule per live grant on the desk port only
(`mesh/policy.rs:1-16,31`).

**TailRemote.** Also user-level: `systemctl --user` (`main.c:307`), PAM unlock
requires `getuid() != 0` (`tr_host_lock.c:182-183`), input via Wayland virtual
keyboard/pointer (`tr_input_wayland.c:252-255,335-340,643-662`) with a
portal RemoteDesktop fallback (`tr_input_keyboard.c:448-449,529-530`) and an
optional `/dev/uinput` stylus that degrades gracefully (`tr_stylus_uinput.c:95-101`).
macOS uses a local-only LaunchDaemon and Windows a LocalSystem service
(SECURITY.md:9).

**Verdict:** a wash - both inject at user level. rhYdesk's sha256 binary pin
is stronger than TailRemote's path-ownership check; TailRemote's Windows
LocalSystem service is a bigger standing privilege than anything rhYdesk runs,
but it is their Windows host, not the Linux one compared here.

## Summary

| Area | Stronger |
|---|---|
| Pairing | rhYdesk (128-bit per-pair secret vs ~30-bit shared token) |
| Identity | rhYdesk (pinned device keys vs tailnet/shared token) |
| Encryption | rhYdesk (encrypted on every path vs plaintext LAN) |
| Consent | rhYdesk (per-session prompt vs none) |
| View-only | rhYdesk (scope bits vs none) |
| Unattended | rhYdesk (expiry + store gate vs forever) |
| Revocation | rhYdesk (per device/phone/ticket + audit log vs token rotation) |
| Secrets on disk | TailRemote slightly (parent-dir verify/repair; rhYdesk fixed in tr3) |
| Pre-approval input | wash (both bounded; rhYdesk's knock gives strangers silence) |
| Privileges | wash (user-level injection on both) |

Where TailRemote does better: the secret store's parent directory is verified
and repaired on every write (`tr_settings.c:17-46`) - rhYdesk did not do this
until tr3. Its per-failure auth backoff with Retry-After
(`tr_host_http.c:72-104`) is marginally more precise than rhYdesk's
connection limiter. Its remote screen-unlock (PAM, `tr_host_lock.c`) is a
feature rhYdesk does not have. Everything else above favours rhYdesk on the
code's own showing.