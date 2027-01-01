# Zero-setup: "install, scan, connect" from anywhere

rhY, 25 December 2026 (issue #41). Anyone, three devices — a host computer, a
client computer, a phone — each on its own network, and the client controls the
host. No middleman, no extra networking, no passwords, no special permissions.
The Headscale mesh stays an optional extra and is never a condition for any of
this.

Everything below that says "works" comes from a run of `scripts/netlab.sh` on
this machine (logs in `build/netlab/logs/`), not from reading code. Library
versions and router-support figures are looked up and named.

## 1. The promise, in plain words

You install the app on the host and on the client. The host shows a QR code (or
twelve words). The client scans it. The client is now paired and can control the
host. Nothing to configure, no account, no password, no server of anyone's.

The hard part is the network in between: the two computers are usually behind
different home routers, neither has a public address, and neither company wants
to be the middleman. The rest of this document is the ladder of ways to close
that gap, what rhYdesk does today, and what is left.

## 2. The ladder to the host — best case first

Each rung is proved by its own bench scenario (`scripts/netlab.sh --selftest`).
The NAT type of each router is measured, not assumed: the probe sends from two
different external ports and classifies the mapping (`build/netlab/logs/`).

| Rung | How the client reaches the host | Bench scenario | Today (measured) |
|---|---|---|---|
| 1. Same network | mDNS + direct LAN IP | `same_lan` | **Pairs and connects.** Claim from `10.10.1.6`, approved (`same_lan-share.log`); the session runs over the daemon. |
| 2. IPv6 | Dial the host's global IPv6 directly | `ipv6_one`, `ipv6_both` | **Works when both sides have IPv6** (`ipv6_both` pairs and connects). `ipv6_one` still fails — the client side has no IPv6 at all. |
| 3. Router opens the port | PCP / NAT-PMP / UPnP IGD mapping | `upnp_on` | **Built** (task rz2 step 4): `rhydesk-core/src/router.rs` speaks PCP, then NAT-PMP, then UPnP IGD; with `router.json {"opening": true}` the app asks its own router — `share` opens the pairing port, the daemon opens the session port on its tick. The bench's `upnp_on` proves the app's own PCP request lands (`PCP MAPPING ext=21000`, `ext=21001` in the stand-in log). Off by default; `router.json {"opening": true}` turns it on. The daemon runs the open off its accept loop so a silent router never delays a connection, and with the meeting off the DHT-router lookup no longer delays that first tick (task rf10, issue #41). |
| 4. No mapping at all | Port stays closed | `upnp_off` | **Fails.** No claim arrives; the WAN port is closed (`upnp-off (no mapping, port closed)`). |
| 5. Both sides open at once | UDP hole punching, phone carries the addresses | `symmetric`, `double_nat` | **Not yet.** rhYdesk is TCP-only today; see §5 and [direct-p2p.md](direct-p2p.md). |

Rung 1 works today. Rung 2 works when both sides have IPv6 (task rz2 step 3).
Rung 3 is built (task rz2 step 4): rhYdesk asks its own router — PCP, then
NAT-PMP, then UPnP IGD — when the opening setting is on, which is off by default
and turned on by `router.json {"opening": true}`; the bench's `upnp_on` turns the
setting on and the stand-in log shows the app's request. Rung 4 is
exactly the case hole punching exists for. Rung 5 is the general case and is
the next real step (§5, task rz3), built as the link in
[direct-p2p.md](direct-p2p.md).

**What rung 5 can and cannot do** ([direct-p2p.md](direct-p2p.md) §5, decided by
rhY): hole punching needs one side whose router keeps a single outside port for
all destinations. Two routers that allocate a **new port per destination** on
both sides cannot be opened, by any program, without a relay — the two mappings
never meet. What does work between them: one side with an opened port (rung 3)
or global IPv6 (rung 2) against the other's symmetric router, and any pair where
one side is cone or port-restricted. The bench's `symmetric` row is therefore a
one-sided case, not two symmetric routers.

## 3. What happens today, per router type — the table

From real `rhydesk` runs (`scripts/netlab.sh --table`, RC=0), measured again
after the task rz2b repairs on 2026-12-26 — the results are unchanged. "Pairing"
is the claim/approve on the host's share listener; "connect" is the full session.

The honest case: **no home router forwards anything.** No port mapping, no UPnP,
nothing set up. This is what a stranger meets on a real home network.

| scenario | NAT (measured) | dial address | pairing | connect |
|---|---|---|---|---|
| same_lan | — | `10.10.1.5:21000` | **paired** | **connected** |
| cone | cone | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| restricted | restricted | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| port_restricted | port-restricted | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| symmetric | symmetric | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| double_nat | cone (two hops) | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| udp_blocked | no-reply (UDP dead) | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |
| ipv6_one | IPv6 host only | `[fd10::5]:21000` | **fails** (client has no IPv6) | — |
| ipv6_both | IPv6 both sides | `[fd10::5]:21000` | **paired** | **connected** |
| upnp_on | app asks the stand-in router (PCP) | `10.77.0.2:21000` | **paired** | **connected** |
| upnp_off | no mapping | `10.77.0.2:21000` | **fails** (WAN port closed — refused; LAN hint unreachable) | — |

Except for the same network and a router that actually opens the port, everything
fails. That is the starting point, and it is the honest answer to "what happens
on a normal home network with nothing set up". The `upnp_on` row is the proof of
rung 3's worth: the moment the router opens the ports — here the app asks the
stand-in router over PCP (21000 for pairing, 21001 for the daemon that serves
sessions), and the stand-in's log shows both mappings landing — the dial from
the internet reaches the host, pairing succeeds behind NAT, and the full
session connects, with no forwarding configured by hand.

The earlier table's "paired" rows for cone/restricted/port_restricted/symmetric/
double_nat were real runs, but only because the bench forwarded the ports at
each router by hand (`nat_base_rules` adds DNAT rules for 21000 and 21001 when
`NETLAB_FORWARD=1`). No home router does that. Those rows answered a question
nobody asked. The forwarded case is kept as a separate table (`--table` prints
both): **when the router does forward the ports** — what rung 3 builds towards —
pairing and connect succeed behind every NAT kind, because the dials reach the
host's listener and its daemon.

Two real bugs surfaced in the forwarded runs, independent of the network:

- **Name-based connect is ambiguous** in the bench: `several computers match
  hostpc; use the device id`. Cause: the bench never cleaned the client's data
  directory between runs, so its store kept one `hostpc` record per run (each
  run's host is a fresh identity with the same display name). It is a bench
  artifact, not an app fault — the app connects by device ID after a scan,
  never by name. Fixed in the bench (task rz2 step 2): both sides' data dirs
  are cleaned per run, and the table connects by the device id the pairing
  produced. The bench now also runs `rhydeskd` next to `share`, because
  `connect` speaks the daemon protocol on 21001 while `share` is the one-use
  pairing listener on 21000.
- **IPv6 was dead end to end** (fixed, task rz2 step 3): the share listener and
  daemon bound `0.0.0.0` (IPv4 wildcard), so an IPv6 dial never reached them.
  Both now bind `::` — the dual-stack wildcard on Linux — and `ipv6_both` pairs
  and connects. What remains is honest and not a bug: `ipv6_one` fails because
  the client side has no IPv6 address at all; there is nothing to dial.

### What `connect` tries, in order, and how long it takes

When a person runs `rhydesk connect <name>` the client races the peer's known
addresses concurrently and takes the first that authenticates (task rz2 step 6):

1. **Remembered routes** — the last address that worked, first.
2. **The manual `--host` endpoint**, if one was given.
3. **The peer's manual/user routes** — a DNS name with a bounded DNS wait.

The race window is **3 s** (`client.rs`, `race_deadline`); each individual dial is
bounded by `CONNECT_TIMEOUT_SECS` = **5 s** (`routes.rs`). A plain `connect` carries
no ticket, so there is no mesh join and the answer — a session, or the plain
"Could not reach …" sentence — arrives within about **3 s**, well inside the
**8 s** budget. The one documented exception is a ticket that carries a mesh block:
if no candidate answered within the race, the client joins the owner's mesh, which
is bounded by `MESH_JOIN_LIMIT_SECS` (60 s), not cut short. On failure the person
gets the plain sentence on stdout and the technical error on stderr.

## 4. Learning your own outside address without a company's server

A side needs to know its public endpoint to be reachable. Four ways, no server:

1. **From the router.** PCP / NAT-PMP return the external address and the mapped
   port; UPnP IGD `GetExternalIPAddress` does the same. The bench's PCP stand-in
   exercises this (`upnp_on`).
2. **From IPv6.** A global IPv6 address is itself routable — there is no NAT to
   discover. If the host has one and its firewall allows inbound, the client
   dials it directly (§2 rung 2).
3. **From an already-paired device.** A peer that receives your packet sees the
   source address it came from and can echo it back: "you come from `X:Y`." The
   daemon already learns its outbound address this way with a UDP connect
   (`hub.rs:5807`, `iface.rs:123`); the same trick over an authenticated link
   gives the inbound endpoint.
4. **The phone carries it.** At pairing, the phone is online on its own network
   and can relay both sides' observed addresses between them — this is the
   hole-punching signal path (§5).

**Where none of these work:** no PCP/UPnP on the router, no global IPv6, not yet
paired with any device that can see you, and behind a symmetric NAT. Then the
side cannot learn its outside address locally. The only ways out are the phone
(rung 5) or a manually entered address. Name this plainly in the UI: "We can't
see your address from here; let the phone help."

## 5. Finding each other again after an address changed, with the phone away

Home connections change (reboot, new lease, CGNAT rotation). When the phone is
not there, three options, cheapest first:

- **(a) Stable port + last known addresses.** Keep the listening port fixed
  through the router, and remember the last addresses of every paired device.
  Works if the mapping held and an address did not change. Free, no strangers.
- **(b) Paired devices tell each other.** Over any existing authenticated link,
  a peer reports a new address it observed. Works while at least one pair is
  still connected. No strangers.
- **(c) A signed, encrypted record in the public BitTorrent DHT.** Not a
  readable phone book. Each paired device publishes one record per time window:
  the label is `HKDF(pairing secret, window)` — an opaque 20-byte name that
  changes with the pairing secret and the window, so it rotates and cannot be
  guessed or enumerated; the value is the record sealed with
  X25519+ChaCha20Poly1305 to the pair's shared secret, carrying the device ID,
  the endpoints and the timestamp. Only a device that holds the pairing secret
  can derive the label, find the record and open it. **What a stranger running
  a DHT node sees:** an opaque blob under a rotating label that changes with
  time — no device ID, no address, no readable timestamp, nothing linking it
  to a person; plus the DHT's own metadata (which node queried it, when). They
  store and forward it and can decrypt nothing. **This is rhY's decision**
  (option c), not a default: it trades a little privacy for finding each other
  with no phone and no server. No relay, no company STUN, no account.

## 6. The transport

- **Today: Noise over TCP.** `snow = "0.10"` (crates.io max stable `0.10.3`,
  checked 2026-12-25), over `TcpListener` (`host.rs:102`, `hub.rs:233`). TCP
  hole punching works through cone and restricted NATs and fails outright
  through symmetric NATs. (The old 64%/82% figures were Ford 2005; dropped —
  no current source replaces them, and the bench measures this network's own
  NAT kinds instead.) Cost: the TCP handshake through a NAT is slower and fails
  on symmetric NATs.
- **UDP is what full hole punching needs.** UDP hole punching reaches symmetric
  NATs too, a higher ceiling than TCP. The repository has no QUIC dependency
  today; `quinn` (crates.io `0.11.12`, checked 2026-12-25) is the reviewed
  choice to add. Risk: a new dependency, and UDP is blocked on some networks —
  the bench's `udp_blocked` scenario proves TCP survives there while UDP is
  dead, so UDP must be an addition, never a replacement. Speed: QUIC removes
  TCP head-of-line blocking; for a desktop session the difference is small
  either way.
- **Finding each other when both sides are closed.** Hole punching needs at least
  one side to have a reachable address. When both computers sit behind closed
  routers and no helper is present, the meeting point — a sealed note in the
  public BitTorrent DHT under a label only the pair can compute — is what lets
  them find each other again after an address change. It is built and **OFF** by
  default; see [meeting-point.md](meeting-point.md).
- **Decision:** keep Noise-over-TCP for pairing and claims (it works everywhere
  TCP works), add QUIC/UDP for the session transport where a path exists. Hole
  punching over UDP raises the reachable share beyond what TCP alone reaches.
  The link, identity and the router table are in
  [direct-p2p.md](direct-p2p.md); that document is the decided design.

## 7. Safety of a port reachable from the internet

A mapped port is reachable from anywhere. The rules:

- **Unpaired senders get no answer at all.** No banner, no version, no hint that
  rhYdesk is there. The first packet must already prove a paired key or carry a
  fresh invitation code; anything else is dropped silently. **Built** (task rz2
  step 5): a refused claimant — unknown invitation, revoked device, incoming
  off, a stranger on the daemon port — gets the connection closed with no byte
  back on both the share listener (`host.rs`) and the daemon (`session.rs`); the
  owner still sees the attempt in the log and the red warning.
- **Nothing secret before proof.** The invitation secret is revealed only after
  the key or code checks out; the QR/words are the only secret and are entered
  once (`DESIGN.md:51`).
- **The first message seals the claimant's key** (task rz2b step 5). The old
  plaintext preface began `{` and named the claimant's public key in the clear,
  so anyone who had seen the key once could tell rhYdesk was running at the
  address. The sealed frame is `[3][id:16][nonce:24][ciphertext+tag:48]`
  (`sealed.rs`): the invitation ID stays in the clear because it already was, and
  the key is sealed under the pairing secret — HKDF-SHA-256 (salt = the ID, info
  = `rhYdesk sealed preface v3`) derives the key and nonce, XChaCha20-Poly1305
  authenticates the version and ID as extra data. A stranger without the secret
  sees one opaque blob; the claimant proves the key and the secret in the first
  message. **Old versions keep working:** the version byte `3` and the old `{`
  first byte never collide, so the host tells the two apart (`sealed_preface_id`)
  and still answers a plaintext preface. The daemon's own plaintext `Hello`
  (`session.rs`) still names its key in the clear — sealing it would need a
  per-device shared secret the daemon does not hold at hello time, so it stays.
- **Limits per source address.** Rate-limit per IP so a stranger cannot spray.
  **Built** (task rz2 step 5): `ConnectionLimiter` (`protocol.rs`) admits at most
  6 connections per address and 30 in total per 60 s window; over the limit the
  connection is dropped silently and the claim is never handled. A slow sender is
  cut off by an absolute deadline on the whole hello/preface read, not a
  per-read timeout a trickle resets.
- **The router port is opened only while incoming connections are on, with an
  expiry, and closed when they are switched off.** The bench maps with a TTL
  (`upnp_on`, 3600 s) and `upnp_off` leaves it closed — matching this rule. The
  open runs off the daemon's accept loop, so a router that does not answer never
  delays a waiting connection.

## 8. Every place today that asks for sudo, a terminal, a network setting or a password

| Today | Where | How it goes away |
|---|---|---|
| `sudo apt install ./rhydesk_*.deb` | `scripts/package-linux.sh:256`, `BAZAAR.md:25`, `RELEASE.md:172`, `TEST2.md:31` | A double-click installer or a portable binary; no terminal, no sudo. |
| `sudo tailscale up --login-server ...` | `REMOTE.md:169` | The mesh is optional; drop sudo from the default path entirely. |
| Sign-in startup setting | `ARCHITECTURE.md:35`, `RELEASE.md:72`, `WINDOWS.md:178` | Not a password prompt; the daemon starts inside the signed-in session. Pre-login access stays the separate, optional boot service. |
| Windows Firewall rule "rhYdesk host" | `WINDOWS.md:135`; app/CLI also listen during pairing (`TEST2.md:45`) | One firewall prompt, answered once at install; not a repeated password. |
| "No global password"; invitation secret as a temporary password | `DESIGN.md:100`, `DESIGN.md:51` | The QR / twelve words are the only secret, entered once. Already the design. |
| The word "mesh" throughout | `REMOTE.md`, `MESH.md`, `TEST2.md` | Mesh is an optional extra; user docs should not require it. Hide it behind an "extra" so a non-technical user never meets the word. |

## 9. What remains impossible, said plainly

Two symmetric NATs, no global IPv6 on either side, no UPnP/PCP, no manual
mapping, and the phone is gone: there is no direct route, and rhYdesk says so in
one sentence — "These two networks can't reach each other directly; bring the
phone back, or open a port on one router." No silent relay, ever
(`DESIGN.md:65`).

## 10. Task files

The evening-sized follow-ups live in `docs/design/zero-setup-tasks/`, each with
the bench case that must turn green. Order is by how many people each helps.