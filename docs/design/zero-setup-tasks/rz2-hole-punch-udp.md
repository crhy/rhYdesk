# rz2 — Hole punching over UDP (QUIC), the biggest lever

**One evening.** Most people are behind a home NAT with no global IPv6 and no
UPnP. Today rhYdesk is TCP-only. UDP hole punching reaches symmetric routers
TCP cannot, so it closes that gap for the majority (zero-setup.md §6 dropped the
old Ford 2005 percentages; the bench measures this network's own NAT kinds).

## Scope
- Add `quinn` (crates.io `0.11.12`, checked 2026-12-25) as a workspace dependency;
  it is a reviewed QUIC/UDP stack, no hand-rolled crypto.
- Keep Noise-over-TCP for pairing and claims (it works wherever TCP works).
- Add a UDP session transport: both sides send a punch packet to the observed
  endpoint of the other (the phone relays the two addresses at pairing), then a
  QUIC connection establishes once the mapping opens.
- Race TCP and UDP paths, cancel the loser, verify the pinned identity before any
  desktop data (`DESIGN.md:65`). Never fall back to a relay silently.

## Bench case that must turn green
Add a `holepunch` scenario to `scripts/netlab.sh`: a **cone** router on one side
and a **symmetric** (new port per destination) router on the other, no IPv6, no
UPnP. The phone carries each side's observed external address. The session must
establish over UDP hole punching.

Two symmetric routers on both sides cannot be opened at all — their mappings
never meet, and no program changes that without a relay
([../direct-p2p.md](../direct-p2p.md) §5). A `symmetric_symmetric` bench row
stays red and says so in one sentence.

```
bash scripts/netlab.sh --selftest   # holepunch PASS
bash scripts/netlab.sh --table      # holepunch row: paired AND connected
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`