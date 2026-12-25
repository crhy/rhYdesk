# rz2 — Hole punching over UDP (QUIC), the biggest lever

**One evening.** Most people are behind a home NAT with no global IPv6 and no
UPnP. Today rhYdesk is TCP-only, which hole-punches on ~64% of NATs
(Ford/Srisuresh/Kegel, USENIX ATC 2005). UDP hole punching reaches ~82%. This
closes that gap for the majority.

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
Add a `holepunch` scenario to `scripts/netlab.sh`: two **symmetric** NATs (the
hardest case), no IPv6, no UPnP. The phone carries each side's observed external
address. The session must establish over UDP hole punching.

```
bash scripts/netlab.sh --selftest   # holepunch PASS
bash scripts/netlab.sh --table      # holepunch row: paired AND connected
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`