# rz6 — Install without sudo, a terminal, or a password

**One evening.** The docs hand the user `sudo apt install ./rhydesk_*.deb`
(`package-linux.sh:256`, `BAZAAR.md:25`, `RELEASE.md:172`, `TEST2.md:31`) and
`sudo tailscale up ...` (`REMOTE.md:169`). A non-technical user should not meet
either. The mesh stays optional and out of the default path.

## Scope
- Ship a double-click installer (and a portable binary) that needs no sudo and no
  terminal; the Windows Firewall rule ("rhYdesk host", `WINDOWS.md:135`) is
  answered once at install, not a repeated password.
- Remove `sudo` from the default install and mesh path in the docs; the mesh
  (Headscale) is an optional extra, never a condition.
- Drop the word "mesh" from the first-run user path; keep it behind an "extra".
- Keep "no global password" (`DESIGN.md:100`): the QR / twelve words are the only
  secret, entered once.

## Bench case that must turn green
The installed-app acceptance runs with no sudo and no terminal:

```
bash scripts/installed-app-acceptance   # passes without sudo
```

## Gate
`bash scripts/netlab.sh --selftest && /usr/bin/cargo fmt --all --check && /usr/bin/cargo clippy --workspace --all-targets -- -D warnings && RHYDESK_REQUIRE_XVFB=1 /usr/bin/cargo test --workspace`