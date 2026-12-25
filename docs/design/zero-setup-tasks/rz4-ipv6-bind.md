# rz4 — Bind the share listener and daemon on IPv6

**One evening.** IPv6 is dead end to end today: the share listener and daemon
bind `0.0.0.0` (IPv4 wildcard, `host.rs:102`, `hub.rs:233`), so an IPv6 dial
never reaches them (`ipv6_one-share.log`: listener up, no claim). Anyone with a
global IPv6 and an inbound-allowing firewall should connect directly, no NAT
discovery needed.

## Scope
- Bind the share listener and the daemon hub on a dual-stack wildcard (IPv4 +
  IPv6), or on `::` with `v6only=off`.
- Advertise the global IPv6 address in the QR / pairing descriptor when present
  (`REMOTE.md:72` already describes storing it).
- Keep the IPv4 path unchanged.

## Bench case that must turn green
`ipv6_one` and `ipv6_both` must pair **and** connect:

```
bash scripts/netlab.sh --selftest   # ipv6-one, ipv6-both PASS
bash scripts/netlab.sh --table      # ipv6_one / ipv6_both rows: paired AND connected
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`