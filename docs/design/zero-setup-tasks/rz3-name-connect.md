# rz3 — Fix name-based connect (the "several computers match" bug)

**One evening.** Wherever pairing succeeds today, `rhydesk connect hostpc` fails
with `invalid input: several computers match hostpc; use the device id`. The
client store resolves the name to more than one entry, so the core "scan and
connect" promise is broken even on a working network. This unblocks everyone who
can already pair.

## Scope
- In `crates/rhydesk-cli` connect resolution: when a name matches several
  computers, pick deterministically (most recently paired, or the only active
  one) instead of erroring; keep the device-id form as the escape hatch.
- Name collisions across the host and the phone/client records must not merge.
- No new dependency.

## Bench case that must turn green
The `cone` (and every paired) scenario's **connect** column must succeed by name:

```
bash scripts/netlab.sh --table
# cone row: connect = session established (no "several computers match")
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`