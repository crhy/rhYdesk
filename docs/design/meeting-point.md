# The meeting point

Status: built, **OFF** until rhY decides otherwise. The decided transport and
link design is [direct-p2p.md](direct-p2p.md); this document covers only the one
piece that lets two paired computers find each other again when both sit behind
closed routers and no helper is present.

## What it gives

Two computers which have already paired, each behind its own router, with no
phone and no third machine to hand over addresses, find each other again after an
address change — the case where nothing else works. One of them, or both, publish
a small sealed note in the public BitTorrent mainline DHT under a label only this
pair can compute. The other looks for that label, reads the addresses the note
carries, and the knock path of [direct-p2p.md](direct-p2p.md) §5 opens the way.
The DHT also tells each computer its own outside address, so a note can carry the
address a stranger on the internet would actually reach, not just the LAN one.

Without it, two computers behind symmetric or fully closed routers with no helper
cannot reconnect after an address change. With it, they do, in seconds.

## How it works

- **Crate.** `frostwire-dht` 0.2.0 (BSD-3-Clause), the libtorrent Kademlia port:
  BEPs 5, 32, 33, 42, 43, 44, 51, sans-IO. No hand-rolled DHT.
- **Label and keys.** Per owner and per hour. The signing key and the note salt
  come from HKDF-SHA256 over the pair's shared X25519 secret with infos
  `rhYdesk meeting sign v1|{owner}|{hour}`, `... note v1|...`, `... salt v1`. The
  label a stranger sees is `sha1(signing_public || salt)` — 20 random-looking
  bytes that change every hour and that only this pair can recompute.
- **The note.** One mutable item (BEP 44), 266 bytes sealed, 181 bytes in the
  clear: a 32-bit timestamp, a candidate count, and up to 8 candidates of 22 bytes
  each (address family, address, port). Plaintext holds addresses only, never
  session data. The sequence number moves with the clock, so a newer note from
  either end always replaces the one stored under the same key.
- **Cadence.** While a computer is still looking it refreshes every 2 s, so a peer
  that published a new address is picked up at once; once the candidate list has
  settled it drops to every 120 s, which only keeps the note fresh as the hourly
  label turns over. `connect` spends up to sixteen seconds: it warms the client,
  then runs two refreshes of eight seconds each.
- **Outside address.** The DHT nodes report a caller its outside address
  (`Event::ExternalAddress`). A note carries it only once at least three distinct
  networks (first two octets of the reporting source) agree on it and at least two
  thirds of the votes concur, so a single hostile node cannot steer a computer to
  publish a wrong outside address.
- **Knock.** Both sides knock, per direct-p2p.md §5. The daemon knocks every
  candidate it found from the one socket bound on the service port, so the knock
  that reaches the peer is the reply of the flow the peer's own opener left from,
  which its router takes as established.

## What a stranger sees

- Under the label: random bytes, recognisable only as "some address uses the
  BitTorrent DHT and stores a mutable item here". No name, no device id, no key,
  no session data. The label changes hourly, so a stranger cannot tie one note to
  a pair over time.
- In the traffic: a handful of small UDP queries to the public mainline routers
  and to whichever DHT nodes hold the label, only while the setting is on.
- The outside address a node reports is used only to publish a candidate, never
  sent to anyone but the pair.

## Measured cost

From the private-net bench (`scripts/netlab.sh --meeting`: two closed routers,
changed addresses, no phone, a private 20-node DHT on five networks):

- **Reconnect:** connected in **4 s**, against the 15 s budget.
- **Idle traffic:** **0 B** from each computer over a 130 s idle window — nothing
  is sent once the pair is connected and settled.
- **Idle CPU:** 32 scheduler ticks over 13 000, about **0 %** of one core.
- **Note size:** 266 bytes on the wire per publish.

## The setting

A boolean `meeting` in `router.json`, **off by default**. While off, a computer
sends no DHT traffic at all and looks for no note; pairing, sharing and the
session work exactly as before. Turning it on is rhY's decision, recorded here so
the choice is visible and reversible.

## Limits

- It needs the public mainline DHT to be reachable; a network that blocks UDP
  entirely blocks it too (the bench's `udp-blocked` scenario shows TCP survives
  there while the DHT is dead).
- It finds a paired computer, not a stranger: the label is derived from the pair's
  shared secret, so only the two paired computers can read the note.
- The hourly label means a note older than about two hours is not found; a pair
  that reconnects after a long offline gap republishes and re-finds on the first
  refresh.

rhY decides whether to turn the meeting point on.