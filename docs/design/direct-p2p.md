# rhYdesk: direct peer-to-peer connections

Decided by rhY, 27 December 2026:
- No relay, ever. Two computers talk directly or rhYdesk says plainly that they cannot.
- No release until rhYdesk performs on par with TailRemote AND is far easier to use.

## What we know
- A test between two home networks in different places, both behind ordinary routers, opened a direct UDP path in 0.2 s. 179 of 181 probes were answered. No port was forwarded for it. Both routers kept one outside port for all destinations.
- Today's session is Noise over one TCP connection. In scripts/netlab.sh it reaches the other side only on the same network, over IPv6, or when a router opens a port.
- One TCP connection makes everything wait for one lost packet: keys wait behind video.

## Shape
```
 app / daemon      frames, input, clipboard (messages unchanged)
 link              one interface; QUIC over UDP, or today's TCP
 identity          existing device keys and Noise handshake, bound to the QUIC connection
 path              knock, candidates, opening from both sides, keep-alive, moving
 UDP socket        ONE socket and ONE port for all of it, IPv4 and IPv6
```

### 1. Link
QUIC through `quinn`, with the `ring` provider (one that builds for Linux, Windows and Android). We do not write our own loss recovery, congestion control or cryptography. TCP stays: old versions need it and some networks block UDP. Both are raced and the losing one is closed. UDP gets a head start of 250 ms.

### 2. Identity
The QUIC certificate proves nothing by itself. On the first stream the two sides run the existing Noise handshake with the pinned device keys, and mix the QUIC exporter value (`export_keying_material`) into its prologue. A man in the middle has two different exporter values, so the handshake fails. No desktop data, name or version is sent before it succeeds. Afterwards QUIC's own encryption protects all streams.

### 3. Knock: strangers get silence
QUIC answers anybody, which would reveal rhYdesk. So a filter sits below it. A packet from an unknown address reaches QUIC only after a valid knock: a small packet with a random nonce, a time window and a MAC under a key which only this pair can derive (from the pinned X25519 keys; during pairing, from the invitation secret). A replay, a wrong MAC or anything else gets no answer. A knock answer is never larger than the knock. Checking has a fixed cost and a rate limit.

### 4. Candidates
Each side collects the addresses at which it might be reached:
1. addresses on its own network, and mDNS
2. global IPv6
3. an address the router opened (PCP, NAT-PMP, UPnP), only while the person has that switched on
4. an address or name the person typed in
5. its outside address as a paired device sees it. Every session tells the other side "you come from X:Y" for this same UDP port
6. the last addresses that worked

### 5. Opening from both sides
Both send knocks to all candidates of the other at the same time, every 50 ms at first, then slower, for at most 8 s. The first pair of addresses which works in both directions wins. A better one (own network, then IPv6, then IPv4) may replace it later without interrupting the session.

What is possible, by router kind:

| | one outside port, open | one outside port, strict | new port per destination |
|---|---|---|---|
| one outside port, open | yes | yes | yes |
| one outside port, strict | yes | yes | no |
| new port per destination | yes | no | no |

"Open" lets in any port of an address already contacted, "strict" only the exact address and port. IPv6 on both sides or an opened port on either side turns every "no" into a yes. The earlier plan expected two routers of the last kind to work. They do not, and no program changes that without a relay.

### 6. How the two find each other
Opening from both sides needs both to know, at about the same moment, where the other one is. In this order:
1. One side has a reachable address (own network, IPv6, opened port). The other knocks there. No help needed.
2. During pairing, the phone has a link to both and hands over the candidates.
3. Any paired device which both sides can reach passes on the candidates: addresses only, sealed for the receiver, never session data. It is not a relay.
4. Meeting point (`meeting`): a small sealed note in the public BitTorrent DHT, under a label only this pair can compute and which changes with time. DHT nodes also tell a caller its outside address. Strangers see random bytes, and that some address uses the DHT. **OFF until rhY decides otherwise.** Without it, two computers which both sit behind closed routers, with no helper, cannot find each other again after an address change.

### 7. Staying connected
Keep-alive every 15 s while idle, so routers keep the path. When Wi-Fi changes, the address changes or the computer wakes up: move the same QUIC connection to the new address, and at the same time open a new path. Target: picture back within 2 s after the network is back, without a new approval.

### 8. Low delay
- Input: its own stream with the highest priority. Mouse movement may be dropped when a newer one exists. Keys and buttons never.
- Video: one stream per frame. A frame which is too old to be shown is cancelled, and the encoder is told what the viewer still has.
- Clipboard and files: lowest priority. They never delay input or video.
- Congestion control must not fill the router's queue. The encoder's bit rate follows it.

## Rules
- Nothing talks to a server of ours or of any company. No STUN server, no relay fallback, not even as an option.
- Old versions still connect over TCP.
- When no direct path exists, say so within 10 s, in one sentence, with what helps.
- No real addresses, names or keys in the repository. Tests use private network namespaces.

## Order
dp1 link · dp2 knock and opening · dp3 finding each other and staying connected · dp4 low delay · dp5 meeting point (built, OFF) · tr1 to tr4 TailRemote · dp6 easy to use, and the release gate
