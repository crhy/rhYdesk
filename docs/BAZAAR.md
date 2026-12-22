# Spaced Bazaar: the rhYdesk entry (proposal, task rd19)

## Where 0.1.0 stands

rhYdesk 0.1.0 cannot be listed in crhy/spacedbazaar today, and this proposal
says so plainly rather than forcing an entry that would fail verification:

- The curated catalog (`catalog/crhy-flatpaks.json`) publishes **Flatpaks
  only**. The repository builder verifies, in order, that each asset is a
  `.flatpak` bundle that imports cleanly on a patched OSTree and exports the
  catalogued app ID, architecture, branch, runtime and AppStream component
  (crhy/spacedbazaar, `docs/spaced-github.md`).
- The 0.1.0 release ships `rhydesk-0.1.0-linux-x86_64.tar.gz` and
  `rhydesk_0.1.0-2_amd64.deb` (`.github/workflows/release.yml`,
  `scripts/package-linux.sh`) - no `.flatpak`. That choice is deliberate:
  Spaced Linux is sysvinit-only, and the release gate
  (`scripts/vm/two-vm-gate.sh`) exercises the bare `rhydesk`/`rhydeskd`
  binaries on Spaced in VMs with no internet, so a sandboxed runtime download
  cannot be part of the release artefacts.

## Installing 0.1.0 without the Bazaar

Spaced users install the .deb straight from the GitHub release:

    sudo apt install ./rhydesk_0.1.0-2_amd64.deb

This is a manual install, consistent with the catalog policy
`unverified_github_assets: never-install-automatically`: nothing is fetched or
installed automatically from a GitHub release.

## What listing rhYdesk would require (a follow-up task)

1. **A Flatpak build of the same payload.** Proposal: id
   `io.github.crhy.rhYdesk`, runtime `org.freedesktop.Platform//25.08` (the
   app needs system GTK3 and X11 libraries; `libflutter_linux_gtk.so`,
   `libapp.so` and the Rust bridge are bundled), asset pattern
   `rhYdesk-<version>-x86_64.flatpak` - a versioned pattern avoids ambiguity
   when CI also attaches unversioned bundles. The runtime must provide
   `libvpx` (or the bundle carries it) and the X11 client libraries; verify
   both at build time.
   - **The daemon inside the sandbox needs proof.** `rhydeskd` injects input
     through XTEST and captures through X11; inside a Flatpak sandbox that
     works only with the X11 permission, and it needs its own gate run on Spaced
     before listing. The headless sysvinit daemon cannot be a Flatpak at all -
     `/etc/init.d/rhydeskd` stays in the .deb.
2. **AppStream metainfo** whose `<id>` is exactly `io.github.crhy.rhYdesk`, and
   a non-empty icon (catalog policy `require_appstream_metadata`,
   `require_appstream_icon`).
3. **Screenshots** hosted with crhy/spacedbazaar, pinned to an exact commit
   under `screenshots/`, with recorded sha256; the catalog's dark/light mix
   rule applies (crhy/spacedbazaar `docs/overview.md`).
4. **A release pin**: tag `v0.1.0` with the per-architecture asset sha256
   (catalog policy `require_github_sha256`), or follow the latest stable once
   releases are flowing.

## The entry to add once those exist

When the Flatpak exists and its digest is known, the entry below is added to
`catalog/crhy-flatpaks.json` (schema `crhy-flatpaks.schema.json`; unknown keys
are refused). Claude adds it to crhy/spacedbazaar after review:

```json
{
  "id": "io.github.crhy.rhYdesk",
  "name": "rhYdesk",
  "summary": "Remote desktop between your own computers, with no servers",
  "repository": "crhy/rhYdesk",
  "homepage": "https://github.com/crhy/rhYdesk",
  "branch": "main",
  "runtime": {
    "id": "org.freedesktop.Platform",
    "branch": "25.08",
    "repository": "https://flathub.org/repo/flathub.flatpakrepo"
  },
  "publish": true,
  "assets": [
    { "arch": "x86_64", "pattern": "rhYdesk-0.1.0-x86_64.flatpak" }
  ],
  "screenshots": [
    {
      "url": "https://raw.githubusercontent.com/crhy/spacedbazaar/<commit>/screenshots/rhydesk-pairing.png",
      "caption": "Pairing rhYdesk with a second computer",
      "sha256": "<digest of the committed PNG>"
    }
  ],
  "release_pin": {
    "tag": "v0.1.0",
    "asset_sha256": { "x86_64": "<digest of rhYdesk-0.1.0-x86_64.flatpak>" }
  }
}
```

Until the Flatpak and its digest exist, adding this entry would fail the
builder's guards (no `.flatpak` asset, no GitHub sha256), which is exactly
what the guards are for.