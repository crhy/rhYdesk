# Installing and testing the rk4 build (0.1.0, commit 8e7674f)

This is the test build for task rk4-rhydesk-test-build: the five features
verified, plus `rhydeskd --version` and the app showing its version and commit.
Built from commit `8e7674f` ("The host names its build"). Artefacts and their
SHA256 are in `build/rk4/` (`SHA256SUMS.rk4`).

## Artefacts

| File | Platform | What it is |
|---|---|---|
| `rhydesk_0.1.0-2_amd64.deb` | Linux x86_64 | the Debian package (app + CLI + daemon + bundled libvpx) |
| `rhydesk-0.1.0-linux-x86_64.tar.gz` | Linux x86_64 | the same tree, unpacked (see `INSTALL` inside) |
| `rhydesk-0.1.0-android.apk` | Android (arm64, universal) | the Flutter app, release-signed with the debug test key |
| `rhydesk-0.1.0-windows-x86_64-setup.exe` | Windows x64 | Inno Setup installer (daemon + CLI + bridge) |
| `rhydesk-0.1.0-windows-x86_64.zip` | Windows x64 | the payload tree the installer reproduces |

Verify with `sha256sum -c build/rk4/SHA256SUMS.rk4` from the repo root.

## Linux

Prefer the package:

    sudo apt install ./build/rk4/rhydesk_0.1.0-2_amd64.deb

Or unpack the tarball and run from the tree (`build/rk4/INSTALL` has the full
steps). The daemon reports its build:

    rhydeskd --version      # rhydeskd 0.1.0 (8e7674f)

## Android

    adb install -r build/rk4/rhydesk-0.1.0-android.apk

The APK is signed with the debug test key (release keystore not wired for the
test build); install over a previous debug install, not a store one.

## Windows

Run the installer (it needs admin; it adds the Private/Domain firewall rule for
`rhydeskd.exe` and sets `RHYDESK_BIN_DIR`):

    rhydesk-0.1.0-windows-x86_64-setup.exe

The zip is the same payload unpacked: `app\` (the app slot + `rhydesk_ffi.dll`)
and `bin\` (`rhydesk.exe` CLI, `rhydeskd.exe` daemon). The daemon reports its
build:

    bin\rhydeskd.exe --version    # rhydeskd 0.1.0 (8e7674f)

### Known limitation (Windows)

The fleet has no Windows machine, so the build was cross-compiled on Linux:
the daemon, CLI and `rhydesk_ffi.dll` are MSVC-target (`x86_64-pc-windows-msvc`)
binaries built with `cargo-xwin` against a downloaded MSVC/SDK, with libvpx
1.17.0 built as a Windows static lib. The **Flutter GUI bundle was not built**
(no MSVC/CMake on a Windows host here), so the installer's app slot carries the
CLI binary; on a real Windows machine with Visual Studio, run
`scripts\package-windows.ps1` to produce the GUI bundle and the installer the
same way. The VC++ runtime DLLs (`VCRUNTIME140.dll`, `VCRUNTIME140_1.dll`,
`MSVCP140.dll`) are not bundled in the zip; a clean PC needs the VC++ 2015-2022
redistributable, or copy them beside the exes (issue #4, `docs\WINDOWS.md`).

## Two-display test (host + viewer, private Xvfb)

The daemon captures the host display and streams to a viewer; the viewer
approves the connection through a consent prompt. On a headless Xvfb there is no
visible consent UI, so the daemon falls back to its stdio prompt (it logs
"this desktop session has no visible consent UI"). Feed it `y` on stdin.

Host (display `:91`), viewer (display `:92`), ports 21101/21102 (21001/21002 are
taken by an invisible-namespace listener):

    # host daemon; PATH without zenity forces the stdio consent UI
    env -i HOME=$HOME XDG_DATA_HOME=$PWD/host-data DISPLAY=:91 \
      PATH=/tmp/nogen:/usr/bin rhydeskd --port 21101 --ui-port 21102 \
      < <(printf 'y\n'; cat)

    # viewer connects and saves a frame
    XDG_DATA_HOME=$PWD/viewer-data DISPLAY=:92 \
      rhydesk connect hostbox --host 127.0.0.1:21101 --save-frame frame.ppm

Expected: the viewer prints `connected to hostbox (...), scope: view, control`,
the daemon logs `approved viewerbox (...) from 127.0.0.1:... scope: view,
control` and `NVENC unavailable ... streaming software video`, and `frame.ppm`
is a 1280x800 RGB frame of the host desktop. Evidence from the run is in
`build/rk4/evidence/` (`frame.ppm`, `frame.png`, `host-screen.png`,
`viewer-session.png`, `da.log`, `ca.log`).

## Version and commit display (task rk4)

- `rhydeskd --version` prints `rhydeskd <version> (<commit>)`; the commit comes
  from `RHYDESK_COMMIT` at build time (here `8e7674f`).
- The app shows the same version and commit on its home page, passed via
  `--dart-define` from the packaging scripts (`package-linux.sh`,
  `package-windows.ps1`).