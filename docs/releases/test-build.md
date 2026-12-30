# rhYdesk test build 0.1.0-12 (2026-12-29)

A test build on the rf2 merge line, carrying the two fixes that landed after the
last test build (test-2026-12-25): **Shift reaches the host** (#42, rk8) and
**copy on the remote computer pastes back locally** (#20, rk9). It is not a
release: no tag, no GitHub release - Claude publishes it.

Licence: the rhY License 1.0 ([LICENSE](../../LICENSE)), a modified GPL 3 whose
point 7 also offers GPL-3.0-or-later; package metadata names it
`LicenseRef-rhY-1.0 OR GPL-3.0-or-later`.

## What it carries, and the sums

    rhydesk_0.1.0-12_amd64.deb          Linux: CLI, daemon, app, autostart, sysvinit
    rhydesk-0.1.0-linux-x86_64.tar.gz   Linux: the same tree, unpacked by hand
    app-release.apk                     Android: the phone controller, all three ABIs

SHA256:

    ded38132cb0c9334449397ebd6c46dbae0a5144a6aeed0a015ef0c6310e0548c  rhydesk_0.1.0-12_amd64.deb
    c50b727c19d7f2c0560eb68a6c97f6c3b8475852a21a8f3fa21e021491ad6174  rhydesk-0.1.0-linux-x86_64.tar.gz
    f902f7fca44a816f62f8b823cd7daebb8e36a766c61784fa2ee0caff4db8e852  app-release.apk

Verify before installing:

    sha256sum -c SHA256SUMS

The Linux files are built here by `scripts/package-linux.sh` (the .deb is checked
by `scripts/test-linux-package.sh`, which installs it into a fresh Xvfb host); the
APK by `app/scripts/build-android-libs.sh` plus `flutter build apk --release`,
checked by `scripts/check-apk-abis.sh` for arm64-v8a, armeabi-v7a and x86_64.
Windows is not built here: run the **`windows`** workflow
(`.github/workflows/windows.yml`) on the pushed branch - it runs on a push to
`main` or `strata/**` and on `workflow_dispatch` - and take its artefacts.

## What changed since the last test build

- **Shift reaches the host, and held Shift types text exactly** (#42). Shift,
  Shift+Tab and capitals arrive on the host; a key held across a focus change no
  longer leaves a stuck modifier.
- **Copy on the remote computer pastes back locally** (#20). The peer's copy no
  longer dies on the host, a program that answers the paste hint with its own
  text is no longer mistaken for a password manager, and programs are told there
  is text to paste.

## What to test

1. **Shift in a password field.** Type a password with capitals and symbols on
   the controller; check it arrives on the host unchanged, and that the field
   still masks it.
2. **Shift+Tab.** Move focus backwards through a form or dialog on the host;
   then Shift+Tab across a window boundary and back.
3. **Copy and paste both ways.** Copy text on the remote computer and paste it
   locally, then copy locally and paste on the remote. Check a password manager's
   window is still skipped (nothing leaks) while ordinary text works.
4. **Phone QR pairing.** Scan the host's share QR from the phone, carry the
   invitation to the other computer, then view that computer from the phone and
   move its pointer.
5. **The 0.1.0 basics** on the same pair: pair once, the consent prompt (compare
   the five-word phrase), revoke ends the live session, and the two computers
   reconnect after a reboot without re-pairing.

## How to install

Linux (Spaced Linux, Devuan; Mint/Ubuntu work the same):

    sudo apt install ./rhydesk_0.1.0-12_amd64.deb

The revision is higher than the installed 0.1.0-11, so APT upgrades through it.
The .deb carries the CLI (`/usr/bin/rhydesk`), the daemon (`/usr/bin/rhydeskd`),
the app (`/usr/lib/rhydesk/rhydesk`), the XDG autostart entry and a sysvinit
script - no systemd anywhere. The portable form is the tar.gz: unpack and follow
its INSTALL.

Android: install `app-release.apk`. It installs alongside the earlier wallet app
and starts with a new identity.

Windows: nothing here. Build it from the `windows` workflow's artefacts and run
the acceptance list in [docs/WINDOWS.md](../WINDOWS.md) first.

## What was proven on this tree

The two-VM gate passed on it (`build/rf4-two-vm22.log`, evidence in
`build/two-vm-gate/2026-12-29/`, recorded in [docs/GATE.md](../GATE.md)): Spaced
Linux 12.26.4 guests, both rounds with frame SSIM 0.995431 and 0.995083 and the
viewer's own pixels at 0.997659 and 0.997658, view-only dropping every input
event, the manual route carrying the session, revoke ending the live session and
refusing the next connect (no session, a non-zero exit, no further consent
prompt), no stuck modifier after a viewer died mid-press, a revoke during consent
refused, and a LAN capture of 18644 IPv4 packets that saw only A<->B traffic.

Two defects were found and fixed to get there:

- The viewer never noticed a session the host had ended when the session ran over
  QUIC: its reader thread finished without signalling, and the poll loop watched
  no socket, so the window sat there as if still connected.
- `scripts/test-linux-package.sh` could not install the old-era conffile, so the
  package check failed before it ever tested anything.

## Known limits

The 0.1.0 limits still stand ([docs/RELEASE.md](../RELEASE.md)): Windows is built
and checked in CI but no Windows machine has run the acceptance list (#4); the
phone is proven in the emulator, not on a real device; Mint/Ubuntu is untested;
the gdebi double-click handoff on Spaced Linux is rough (#28) - use
`apt install ./...deb`.