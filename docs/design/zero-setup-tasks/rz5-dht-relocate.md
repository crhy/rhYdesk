# rz5 — Re-find a device after its address changed, phone away (DHT record)

**One evening.** When the phone is not there and an address changed, today there
is no way to re-find the host unless a port stayed mapped and an address held
(option a) or another paired device is still online (option b). Option (c) — a
signed, encrypted record in the public BitTorrent DHT — closes the gap with no
server and no account. **This is rhY's decision**, marked as such.

## Scope
- Publish `{device ID (Ed25519 public-key digest), endpoints, timestamp}`, signed
  by the device key, into the public BitTorrent DHT. Strangers' DHT nodes store
  and forward the signed blob; they see the device ID, endpoints and timestamp —
  never the desktop, never the invitation words, never the session.
- Fetch the record on reconnect; verify the signature against the pinned identity
  before dialing. No relay, no company STUN, no account.
- Keep (a) and (b) as the cheaper first attempts; (c) is the fallback.

## Bench case that must turn green
Add a `relocate` scenario: pair host+client, change the host's address, drop the
phone, then the client re-finds the host via the DHT record and reconnects.

```
bash scripts/netlab.sh --selftest   # relocate PASS
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`