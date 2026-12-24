# rhYdesk product design 0.1

Transcribed from rhY's design document (11 December 2026, priority 1): [docs/design/rhYdesk-design-0.1.pdf](design/rhYdesk-design-0.1.pdf),
issue [#1](https://github.com/crhy/rhYdesk/issues/1). Mockups: [computer list](design/computers-list.png),
[sharing and Android](design/share-and-android.png). rhY: "the QR code should be inverted in dark mode."

Task rd45 (18 December 2026) rebuilt the branding, the palette and the session top bar to match the live site:
[before / after](design/0.1.x/rd45-before-after.png) opens with close-ups of the new session bar — one continuous
full-width frosted-navy surface carrying the peer and its mode chip, the segmented control pill and a single red
disconnect at 75% of the width — and then every screen of the capture set. The same redesign on the
[desktop session](design/0.1.x/rd45-session-1920-light.png), the [phone session](design/0.1.x/rd45-phone-session-light.png)
and the [computer list](design/0.1.x/rd45-computers-1920-light.png); the bar's own goldens are committed under
[screens/rd45](screens/rd45).

rhY 2026-12-11: **build rhYdesk from scratch, borrowing as much code as needed from RustDesk and Headscale.** Where the
text below says "fork", read "new codebase that reuses RustDesk's capture/encode/input code and runs Headscale".

Product design 0.1 / 11 December 2026 / Priority 1 Open rhYdesk, recognize the machine you want and click Connect. A phone can carry an invitation from one computer to another. Once paired, the two computers work independently of the phone.

### The product promise

A RustDesk fork for people who want to manage their own computers. No sign-up, public directory, subscription, vendor relay or required always-on third machine. Each installation owns its identity, address book and access rules. Direct is the default. It works on a LAN and across networks when peers have a usable route. Managed mesh adds optional Headscale coordination on a designated owner PC. Both modes require a direct path for remote desktop traffic. The first release targets Spaced Linux on both ends and Android as the pairing companion. Windows and Mint in the mockup illustrate the intended cross-platform experience. This is a design proposal. All numbers below are acceptance targets pending testing.

## 01 The computer list

Computers answers “What can I connect to?” Access answers “Who can connect here?” Keep these lists independent. Sharing Studio with Road never grants Studio access to Road.

### Window and controls

Follow Spaced Monitor and Spaced RGB. Use the system window frame, compact tabs, raised controls and thin blue separators. Start at 1080 × 720 logical pixels. Two columns above 900, one below, three above 1360. At 640 × 480 switch to condensed rows, keep the actions visible and scroll only the list. Use system sans, 14 px body, 18 px semibold names and 22 px headings. Base spacing 8 px, panel padding 16 px, corner radius 8 px. Dark surfaces #0D1721 and #172632, text #EDF5FC. Light surfaces #EDF1F6 and white, text #142436. Primary blue #075DA6 with white text. Follow the system theme, with a persistent manual override. Cards show local alias, device artwork, platform, status in words, path or last contact, Connect and a menu. Use stock wallpaper art. Never collect screenshots for thumbnails. Pin favorites first, then sort alphabetically. Preserve order during status changes. Offer a compact list and filters for Online and All. Rename by pencil or F2. Select the existing name. Enter saves locally, Escape cancels. Trim whitespace, reject empty names and control characters, allow 64 visible characters. Keep duplicate names distinct with a short fingerprint. Details always shows the original host name and full identity. Renaming never changes trust. Search with Ctrl+F across alias and advertised name. Ctrl+N opens Add computer. Tab follows reading order. Enter on Connect starts one request. Show keyboard focus, accessible status labels, 4.5 to 1 text contrast and usable controls at 200% scale.

### First run

Create the identity locally. Ask for a display name. Incoming connections start disabled. The sign-in startup setting defaults to on: the daemon starts after signing in, inside the signed-in session. Access before anyone signs in is not included — that is the separate, optional boot service's job. Offer Add computer and Share this computer with one sentence explaining direction. Sharing asks the host to enable approval for this peer. Never open router ports automatically. The bottom strip always identifies this machine. Show its incoming policy and Show QR code. If individual exceptions exist, show “Custom access” with a count. The menu offers Details, Pin, Rename, Refresh route and Forget. Forget ends local sessions and removes this outgoing record. Explain where to revoke incoming access separately.

## 02 One scan, one destination

> Section 09 replaces the "Studio approves Road" prompt here: a proved invitation is approved at once.

Example Add Studio PC to Road laptop using Android. The image shows the quick invitation before transfer. The QR is illustrative.
1. On Road, choose Add computer → Link phone once. Scan its temporary code, compare the verification phrase on both devices and confirm. The phone may deliver invitations only. Repeat for any other destination.
2. On Studio, choose Show QR code. Scan inside rhYdesk. Android decodes in memory, shows the claimed name and lets you choose Road from linked computers. Tap Send invitation.
3. Road accepts the invitation over its authenticated phone link. If unreachable, Android offers Show transfer QR for Road’s camera. An unlinked Road can instead scan Studio’s original QR directly. A camera-free PC can import an invitation file.
4. Road contacts Studio, proves possession of its own key and asks to pair. Both PCs display the same verification phrase. Studio approves Road and chooses its permissions. Road saves Studio once the authenticated receipt arrives.
5. Road now shows Studio. The phone can go offline. For another destination, issue a fresh invitation. No machine inherits another machine’s permissions.

## 03 Invitation and identity design

### Two ways to share

Quick scan carries a fresh single-use invitation secret in the QR. Treat it like a temporary password. Host approval and identity comparison remain mandatory. “Show 12 words” renders that same secret for manual entry with the invitation’s public connection details. A photograph of the QR contains the secret. Protected transfer is the choice for sending a QR through another channel. The QR contains an encrypted invitation. The host reveals twelve words separately, never inside that QR. Android can carry the locked envelope without unlocking it. Enter the words on Road or use an explicit second live camera scan of the printed words with on-device recognition and correction. A locked envelope shows “Protected invitation” until verified. Never upload camera frames or save them to the photo roll. Generate 128 random bits with the OS random source. Use the BIP-39 English word list and four checksum bits for twelve words. This is an invitation key, unrelated to any wallet or device recovery seed. Never request an existing wallet phrase. Words alone cannot locate a remote machine. For typing without a QR, transfer the public descriptor separately or select the matching local invitation.

### Proposed security contract

- Each install generates its own long-lived signing identity. Use a pinned public key digest as the device ID. Keep private material in the OS key store or a locally encrypted vault. Disable persistent unattended access when secure storage is unavailable.
- Bound the versioned invitation to 1 KiB. Include format, random invitation ID, host public key, compact endpoint hints, expiration, permission ceiling and a fresh pairing secret. Sign the canonical contents. Validate sizes and versions before use. Never interpret scans as commands or open arbitrary URLs.
- In protected mode use a reviewed authenticated encryption library, a fresh salt, HKDF-SHA-256 with a dedicated context and XChaCha20-Poly1305 with a unique nonce. Authenticate the outer version and mode. Keep private endpoints inside the envelope. The encrypted secret is independent of the words.
- Use a reviewed mutually authenticated transport with pinned host identity, client key proof and a challenge bound to the session and invitation. Compare a short phrase derived from the handshake transcript on both endpoints. A self-signature alone cannot verify the human’s intended peer. Require independent security review before freezing the protocol.
- Expire after five minutes on the host’s monotonic clock. Cancel on restart or regeneration. Serialize approvals and atomically consume on approval. Retry a lost receipt only for the approved key. Limit failed claims and never grant a waiting claimant access automatically.

## 04 The direct network

### Find a route

Local network. On trusted interfaces, advertise only a rotating opaque invitation identifier while the share window is open. Use local multicast discovery with an explicit address fallback when multicast is blocked. Paired machines can discover one another with rotating pair-specific tokens. Restrict discovery to selected interfaces. Across networks. Try the last authenticated address, fresh invitation hints and user-supplied reachable addresses. Support IPv6 where inbound policy permits, manually mapped IPv4 and an existing private network. Exchange new endpoint hints over authenticated links. Race viable paths, cancel losers and verify the pinned identity before sending any desktop data. Restrict candidates to allowed address scopes and the rhYdesk service. Reject unrelated local services and untrusted redirects. When routes disappear. Offer Retry, Update address and Exchange fresh QR. If both peers change addresses while disconnected, there is no shared directory to locate them. Two restrictive NATs may have no viable direct route. A QR transfers information and cannot change a firewall. Never silently switch to a relay.

### What the status means

- Online requires an authenticated response within 45 seconds. Display Local network, Direct or Mesh direct. A reachable device can still require approval.
- Checking appears on launch, wake and network changes. Probe visible peers first, with up to eight concurrent checks. Refresh visible active peers every 15 seconds with jitter. Back off unreachable peers to five minutes. Refresh on demand.
- Offline follows authenticated graceful shutdown. Show last contact. Unreachable follows a timeout or stale evidence. Explain “No direct route from here.” Never infer power state from silence.
- Pending has no confirmed grant. Access revoked follows an authenticated denial. Identity changed blocks reconnection until a new physical or independently verified pairing. Count only verified online peers.

### No hidden dependencies

Direct mode must function with internet disconnected. Disable upstream ID registration, rendezvous, relay, public STUN, hosted address books, telemetry, automatic update checks and third-party assets. Use OS package updates. Test with process-level network capture at startup, idle, scanning, connection, disconnection and failure. Allow only selected peers and intended local discovery in the isolated test. User-entered hostnames require explicit DNS resolution.

## 05 Built-in Headscale

**Design decision.** Headscale coordinates a network. A literal zero-server deployment cannot depend on it. Bundle it as a separately enabled local service. Keep direct pairing fully functional if that component is absent or stopped.

### Managed mesh setup

1. In Settings → Network, choose Host a mesh on this computer. Explain uptime, public reachability, certificate and backup responsibilities before enabling anything. Show the owner PC and its verified HTTPS name.
2. Run a version-pinned Headscale process under a dedicated account, with local-only administrative access, persistent state and a SysVinit service on Spaced. Use a compatible Tailscale client on participating PCs. Detect an existing managed client and never replace its configuration silently.
3. Enroll each PC with a short-lived single-use grant, bound to the intended mesh and confirmed by its owner. Keep mesh enrollment distinct from desktop authorization. Apply default-deny policy allowing only approved peer pairs on the desktop service. Disable subnet routes, exit nodes and unrelated administration.
4. Supply a controlled discovery configuration. Exclude public DERP maps and vendor fallbacks. Test whether the selected client can establish and maintain direct paths without relay infrastructure. Do not assume that disabling relays preserves discovery. If this cannot be demonstrated, keep mesh mode experimental and unavailable in the strict release.
5. Show Coordinator unavailable separately from peer status. Existing routes may continue while valid. New enrollment and route updates can fail. Offer native direct mode for already pinned peers. Preserve all access checks. Export an encrypted coordinator backup and test restoration before upgrades.

### Fork boundaries

Retain RustDesk’s Rust session engine, capture, encoding, input and Flutter UI foundations where feasible. Audit direct-path encryption and every connection entry point before reuse. Place peer selection, authorization and authenticated transport between the UI and session engine. Disable alternate legacy login paths and prevent direct access to an unprotected upstream listener. Keep the directory, pairing and transport modules independent of Headscale. Pass only a verified peer identity, allowed capabilities and authenticated stream into the session. Mesh membership alone never authorizes control. Keep upstream patches small, track security updates, preserve notices and review RustDesk AGPL obligations, bundled dependencies and branding before distribution.

## 06 Access and session behavior

> Section 09 replaces "Ask every time is the default" and the consent prompt for proved invitations: a standing grant is served without the prompt.

### Host authority

The Access tab lists approved controllers, key fingerprints, permissions, last use and expiry. A separate section lists delivery-only phones. The host checks its current grant on every new session and every change in requested permissions. Ask every time is the default. Show the requesting computer’s locally verified name, identity suffix and requested actions. Offer Deny, View only and Allow control. Timeout after 60 seconds denies - rhY asked for 60 s, kept as one shared value across every host UI rather than forked per platform, so the host's deny window and the controller's wait stay on a single constant. Never accept a request using input originating from a remote session. Unattended control requires a separate local administrator confirmation per controller, an explicit expiry choice and a working protected key store. No global password. Start with screen viewing and optional pointer and keyboard input. Clipboard text is separately approved and session-scoped. File transfer, audio, terminal access, tunneling and remote privilege elevation stay disabled in the first release.

### During a session

Show a persistent host strip with the controller, elapsed time and Stop sharing. Show one desktop notification on every approved start — “<name> is connected”, the session’s mode in the body and a Stop sharing action — and one on every end, “<name> disconnected”, whatever ended it. While a session is live, re-show the connected notification every five minutes: the persistent indicator (this release has no tray, so the re-show is the indicator). The host user turns the notifications off in Settings (“Show when someone is connected”, default on); the indicator is the one thing that setting never turns off, and nothing about the host’s notification state travels to the controller. On the Linux desktop the notifications ride the session D-Bus; the Windows toast and tray wait for the Windows host work. Reserve a configurable local disconnect shortcut. On the viewer show path, display selector, fit or actual size, fullscreen, clipboard state and Disconnect. On Linux desktop and Android the session opens as an in-app screen — Connecting, Waiting for host approval, Viewing, one Disconnect, plain-language errors — instead of spawning the external viewer; the CLI viewer remains for the two-VM gate. Begin with one active controller. A second request cannot displace the first. Release held keys and buttons immediately on transport loss. Blank the viewer on lock. End attended sessions on lock, logout or identity change. Reconnection must reauthenticate and enforce the current policy. Require fresh consent after an attended session ends.

### Records and recovery

Store the peer key, local alias, verified platform, last good routes, last authenticated time and grant reference locally. Store inbound grants separately with issuer, subject, scope, expiry and revocation state. Keep a local seven-day event history with a clear button. Exclude phrases, QR payloads, clipboard contents, screen images and raw credentials. Revoke immediately closes sessions and invalidates outstanding authorization for that key. Lost phone means unlink it on each destination and cancel outstanding invitations. The phone holds no reusable PC login. Protect its delivery key with Android Keystore, require local unlock to send and exclude secrets from backup. Reinstalled PC creates a new identity. Keep the old record blocked until explicitly replaced. Re-pair and revoke the old key at each host. An address book export may restore names and public fingerprints only. It cannot restore access.

## 07 Delivery plan and release gates

Each milestone ends with a demonstration. The sequence prioritizes the direct desktop experience. No production schedule is assumed.

- **01 Prove** the fork boundary. Pin upstream versions. Inventory outbound connections, privileges and login paths. Trace one encrypted session on Spaced MATE with Compiz and SysVinit. Gate on two isolated PCs connecting with no public traffic and no bypass of host authorization.

- **02 Build** the desktop experience. Implement the two themes, first run, local directory, rename, status, access and consent screens. Validate keyboard-only operation, 200% scaling, duplicate names, suspend and resume, and a directory of 100 peers. Target a usable local directory in one second and LAN presence within three seconds for four responsive peers.

- **03 Pair** two PCs. Deliver direct QR, protected transfer and manual import. Verify expiry, clock changes, cancellation, replay, wrong words, altered endpoints, simultaneous claims and host restart. Exactly one destination can redeem an invitation. A copied QR alone cannot authorize a session.

- **04 Add** Android delivery. Link two destinations, choose one, deliver over LAN and repeat with the phone disconnected using a transfer QR. Verify camera denial, interrupted scans, expired delivery, lost receipt and unlinking. With the phone powered off, reconnect the approved PCs. Target first-time pairing in under a minute for four of five new testers.

- **05 Validate** remote use. Test routed IPv6, manual IPv4 mapping, blocked multicast, double NAT, changing addresses and disconnected internet. Target a first frame within three seconds of LAN approval at 1080p on reference hardware. Measure CPU, bandwidth and input delay. Verify immediate local stop and revocation. Review the protocol independently before enabling unattended use.

- **06 Validate** Headscale separately. Test owner-hosted enrollment, coordinator outage, upgrade rollback, backup restoration and direct-only enforcement. Capture network traffic during failed traversal. Reject any hidden relay or external service dependency. Publish a compatibility matrix before enabling mesh mode. Extend to Windows and Wayland after platform-specific capture and consent tests.

### Technical references

RustDesk source and license / Headscale project / Deployment requirements / Direct and relayed paths / BIP-39 word encoding

## 08 The Android wallet (rhY, 11 December 2026)

> Section 09 replaces "The host still asks" below: the host approves a proved invitation at once and the grant is standing.

This section changes section 02 and the phone rules in section 06, and wins where they disagree.

The Android app is a **wallet of remote desktops**. Add a desktop to the wallet by scanning its Show QR code (or a transfer QR,
or an invitation file). The wallet can send **one desktop, a few selected desktops, or all of them** to any rhYdesk client
instantly: pick the client (a linked computer, or the client's own QR shown on its screen), pick the desktops, tap Send.

**The host still asks.** The first time a client the wallet sent connects, the host shows its usual request: the client's
verified name and identity suffix, "Sent from <phone name>'s wallet" when the host knows that phone, and Deny / View only /
Allow control. The host chooses the permissions. After approval the client is an ordinary approved controller.

**The wallet holds no keys to your PCs.** A wallet entry is the desktop's public card: device ID, public key, name, platform
and endpoint hints. No invitation secrets, passwords or grants. A lost phone reveals names and addresses only; it cannot open
anything, because every new client still needs the host's approval. Protect the wallet with the Android Keystore and screen
lock anyway, exclude it from cloud backup, and let the user wipe it.

**Sending.** The phone signs a wallet bundle (its own identity key, the selected entries, an expiry of five minutes and a
random bundle ID) and delivers it over its authenticated link to a linked computer, or as a transfer QR / file. The client
verifies the signature and size limits, then adds each desktop as Pending, never as approved. Desktops already in the client's
list are left alone; a changed public key for a known device ID shows Identity changed and is not overwritten.

**The phone can also drive.** Through the portable session core the Android app is an actual controller: once the host approves,
the phone views the remote desktop and sends pointer, wheel and keyboard through the in-app session screen, with one Disconnect.
Wallet transfer stays separate from remote-control authorization: sending a desktop only adds it as Pending and never grants
control, and every controller still passes the host's approval.

### Instant revoke and new QR (rhY, 11 December 2026)

On every host, the Access tab and the bottom strip offer **Revoke** (one client, or all clients) and **New QR code**. Each asks
"Are you sure?" first, naming exactly what changes ("Road laptop will be disconnected and can no longer connect" /
"Every outstanding QR code and 12-word invitation stops working"). On Yes it happens at once: revoked clients' sessions close
immediately and their next connection is refused; a new QR cancels every outstanding invitation and shows a fresh one.
Cancel changes nothing. Wallets that still hold this desktop's public card keep it; they simply cannot get a revoked client in.

## 09 A valid QR code is the permission (rhY, 23 December 2026)

This section replaces "the host still asks" in section 08, the prompt rules in section 06 and the pairing steps in section
02. It wins where they disagree.

**The host shows who was paired; it does not ask.** When a client proves it holds the secret of a live invitation - the QR
the host showed, or one the phone passed on - the host approves it at once, with screen viewing, pointer and keyboard, and
clipboard. The host displays the name and identity suffix it just paired. Expired, used, cancelled or wrong secrets are
refused as before, one claimant only, the invitation consumed exactly once. Pairing by device ID or "connect" without an
invitation keeps the prompt: only a proved invitation is the permission.

**The grant is standing.** A QR-paired grant is marked standing and records the phone that passed it on, if any. The host
serves a standing device without the consent prompt, with the grant's own scope, until it is revoked or expires. Grants
written before this stay as they are.

**Online mode decides.** With incoming connections off, nobody gets in, standing or not; the client reads "This computer is
not accepting connections right now", and it works again the moment the switch is on, without pairing again.

**The phone can pass a grant on.** A phone that holds a standing grant from a QR can sign a short ticket - its own identity
key, the host it is for, a scope, an optional client device, an expiry of at most one day - and hand it to another device.
The host accepts the ticket when the signature is right, the phone still holds a live standing grant here that came from a
QR (not from another phone: no chains), the ticket is for this host, not expired, not used, and the scope is not larger than
the phone's. It then writes a standing grant with `via` = the phone and consumes the ticket ID in a durable replay list, so
the ticket opens the door exactly once. The ticket travels in the client's hello, a transfer QR or a file.

**Revoking.** Revoke one client, revoke a phone (the phone, every grant it passed on, and its unused tickets), or revoke
all. Running sessions end within a second. A revoked client cannot come back with an old ticket. "New QR code" ends open
invitations and unused tickets, not existing grants.

**What a lost, unlocked phone can do now.** A phone that holds a standing grant can pass it on: anyone who gets the
unlocked phone can sign tickets and walk into every desktop the phone's grant reaches, without the host asking. The phone
holds no keys to the PCs, but its standing grant is a key. Revoke the phone (Access tab → Revoke the phone) to kill its
grant, every grant it passed on and its unused tickets at once; running sessions close within a second. A new QR ends its
unused tickets too. Until then, the phone's screen lock and the Android Keystore are the only thing between a thief and the
desktops.

**One at a time, and a red warning about anybody else (issue #40).** Only one controller is served at a time: every other
attempt is refused before the handshake with "Somebody is already connected", and the same device arriving after its line
broke replaces its own dead session within five seconds and raises no warning. Each refusal is an event the host shows as
one red warning (#C62828, white text, large, on top, until dismissed) per address in sixty seconds, naming who tried, the
address, its offline place from the shipped DB-IP Country Lite database, the time and the reason, with Dismiss, "Revoke this
device" for a known one and "Block this address" for twenty-four hours for a stranger whose claimed name is cut to forty
characters and shown as "calls itself ...". The warning rides to the viewer as a bounded message kind an older viewer
ignores, and never covers the Stop sharing button.
