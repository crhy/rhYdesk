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
| 1. Same network | mDNS + direct LAN IP | `same_lan` | **Pairs.** Claim from `10.10.1.6`, approved (`same_lan-share.log`). |
| 2. IPv6 | Dial the host's global IPv6 directly | `ipv6_one`, `ipv6_both` | **Dead.** `Network is unreachable`; the share listener binds `0.0.0.0` (IPv4 only, `host.rs:102`). |
| 3. Router opens the port | PCP / NAT-PMP / UPnP IGD mapping | `upnp_on` | **Pairs when mapped.** PCP stand-in opens the WAN port (`upnp-on (host WAN port open)`). |
| 4. No mapping at all | Port stays closed | `upnp_off` | **Fails.** No claim arrives; the WAN port is closed (`upnp-off (no mapping, port closed)`). |
| 5. Both sides open at once | UDP hole punching, phone carries the addresses | `symmetric`, `double_nat` | **Not yet.** rhYdesk is TCP-only today; see §5. |

Rung 1 works today. Rung 2 is one bind away. Rung 3 works when the router honours
PCP/UPnP. Rung 4 is exactly the case hole punching exists for. Rung 5 is the
general case and is the next real step (§5, task rz3).

## 3. What happens today, per router type — the table

From real `rhydesk` runs (`scripts/netlab.sh --table`, RC=0). "Pairing" is the
claim/approve on the host's share listener; "connect" is the full session.

| scenario | NAT (measured) | dial address | pairing | connect |
|---|---|---|---|---|
| same_lan | — | `10.10.1.5:21000` | **paired** | name ambiguous |
| cone | cone | `10.77.0.2:21000` | **paired** | name ambiguous |
| restricted | restricted | `10.77.0.2:21000` | **paired** | name ambiguous |
| port_restricted | port-restricted | `10.77.0.2:21000` | **paired** | name ambiguous |
| symmetric | symmetric | `10.77.0.2:21000` | **paired** | name ambiguous |
| double_nat | cone (two hops) | `10.77.0.2:21000` | **paired** | name ambiguous |
| udp_blocked | no-reply (UDP dead) | `10.77.0.2:21000` | **paired** | name ambiguous |
| ipv6_one | IPv6 host only | `[fd10::5]:21000` | **fails** (unreachable) | — |
| ipv6_both | IPv6 both sides | `[fd10::5]:21000` | **fails** (unreachable) | — |
| upnp_on | PCP mapping | `10.77.0.2:21000` | **fails** (dial timed out) | — |
| upnp_off | no mapping | `10.77.0.2:21000` | **fails** (unreachable) | — |

Two real bugs surface here, independent of the network:

- **Name-based connect is ambiguous.** Wherever pairing succeeded, `connect`
  fails with `several computers match hostpc; use the device id`. The client
  store resolves "hostpc" to more than one entry. This blocks the whole
  "scan and connect" promise and is task rz2.
- **IPv6 is dead end to end.** The share listener and daemon bind `0.0.0.0`
  (IPv4 wildcard), so an IPv6 dial never reaches them (`ipv6_one-share.log`
  shows the listener up but no claim). Task rz4.

Pairing succeeding behind cone/restricted/port-restricted/symmetric/double-NAT
is real: the client dials the host's WAN address and the router forwards it to
the host's share listener. That is the "port is mapped" case. What is *not*
covered by any of these is the case where nothing maps the port and there is no
IPv6 — that is `upnp_off`, and it fails. That is the case hole punching fixes.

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
- **(c) A signed, encrypted record in the public BitTorrent DHT.** Publish
  `{device ID (public-key digest), endpoints, timestamp}`, signed by the device
  key; peers fetch it from the DHT. **This uses strangers' computers as a phone
  book.** What a stranger running a DHT node can see: your device ID, your
  endpoints, and the timestamp — never the desktop, never the invitation words,
  never the session. They cannot decrypt anything; they only store and forward
  the signed blob. **This is rhY's decision** (option c), not a default: it
  trades a little privacy for finding each other with no phone and no server.
  No relay, no company STUN, no account.

## 6. The transport

- **Today: Noise over TCP.** `snow = "0.10"` (crates.io max stable `0.10.3`,
  checked 2026-12-25), over `TcpListener` (`host.rs:102`, `hub.rs:233`). TCP hole
  punching works on about **64% of NATs** (Ford, Srisuresh, Kegel, "Peer-to-Peer
  Communication Across Network Address Translators", USENIX ATC 2005 — the paper
  behind `bford.info/pub/net/p2pnat-abs/`). Cost: the TCP handshake through a NAT
  is slower and fails outright on symmetric NATs.
- **UDP is what full hole punching needs.** The same paper measures about
  **82% of NATs supporting UDP hole punching** — a higher ceiling than TCP. The
  repository has no QUIC dependency today; `quinn` (crates.io `0.11.12`, checked
  2026-12-25) is the reviewed choice to add. Risk: a new dependency, and UDP is
  blocked on some networks — the bench's `udp_blocked` scenario proves TCP
  survives there while UDP is dead, so UDP must be an addition, never a
  replacement. Speed: QUIC removes TCP head-of-line blocking; for a desktop
  session the difference is small either way.
- **Decision:** keep Noise-over-TCP for pairing and claims (it works everywhere
  TCP works), add QUIC/UDP for the session transport where a path exists. Hole
  punching over UDP raises the reachable share from ~64% to ~82% of NATs.

## 7. Safety of a port reachable from the internet

A mapped port is reachable from anywhere. The rules:

- **Unpaired senders get no answer at all.** No banner, no version, no hint that
  rhYdesk is there. The first packet must already prove a paired key or carry a
  fresh invitation code; anything else is dropped silently.
- **Nothing secret before proof.** The invitation secret is revealed only after
  the key or code checks out; the QR/words are the only secret and are entered
  once (`DESIGN.md:51`).
- **Limits per source address.** Rate-limit per IP so a stranger cannot spray.
- **The router port is opened only while incoming connections are on, with an
  expiry, and closed when they are switched off.** The bench maps with a TTL
  (`upnp_on`, 3600 s) and `upnp_off` leaves it closed — matching this rule.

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