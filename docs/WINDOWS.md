# rhYdesk on Windows (task rd29, 2026-12-15)

What the Windows host is, what it needs, and which OS limits are honoured rather than bypassed.

**Status: compiled and unit-tested, not yet run on a Windows machine.** Every crate in the workspace
except the Flutter bridge clippy-checks clean for `x86_64-pc-windows-gnu` with `--all-targets`, and the
whole suite passes on the Linux gate. The bridge (`rhydesk-ffi`) cannot be cross-checked here: its
`dart-sys` dependency needs the Dart SDK and a Windows C toolchain. The live acceptance list at the end
is unrun; nothing below claims a Windows result that was measured.

## What the host does

| Seam | Desktop Unix | Windows |
|---|---|---|
| Screen capture | X11 MIT-SHM (`rhydesk-session::Capturer`) | GDI BitBlt over the virtual screen (`win::capture::WindowsCapturer`) |
| Input injection | XTEST (`X11Backend`) | `SendInput` (`win::input::WinInputBackend`) |
| Identity vault | 0600 plain file | DPAPI-sealed file (`identity::win_sealer::DpapiSealer`) |
| Data directory | `$XDG_DATA_HOME/rhydesk` | `%LOCALAPPDATA%\rhydesk` |
| Consent | the app over the daemon control port, stdio fallback | the same, unchanged |
| Clipboard | X11 selection owner | not shipped (design section 06 keeps it session-scoped and off by default) |

Both capturers hand the encoder the same packed BGRA bytes, so the encode path, the queue and the
session loop are one piece of code on both hosts (`rhydesk-daemon::desktop`).

Capture details worth knowing:

- The process becomes **per-monitor DPI aware V2** before the first screen call, falling back to
  `SetProcessDPIAware` on Windows older than 1703. Without it, a scaled desktop would report virtual
  screen coordinates in 96 dpi units while BitBlt returns physical pixels.
- The capture covers the **whole virtual screen** (`SM_XVIRTUALSCREEN` … `SM_CYVIRTUALSCREEN`), so a
  multi-monitor desktop is one stream and the pointer mapping is absolute over that rectangle.
- Rows come back **top-down** from a `BITMAPINFOHEADER` with negative height and 32-bit `BI_BITFIELDS`
  masks (`R=0x00FF0000`, `G=0x0000FF00`, `B=0x000000FF`), which is exactly the byte order the X11
  capturer produces.

Input details:

- Pointer moves are absolute (`MOUSEEVENTF_MOVE | ABSOLUTE | VIRTUALDESK`), so a move lands on the same
  pixel of the virtual screen the controller asked for, at any DPI scale.
- Keys go through a virtual-key table with Shift wrapped around the punctuation that needs it, and text
  through `KEYEVENTF_UNICODE` with surrogate pairs high-then-low.
- Wheel sends notches on press only; releases are ignored, so a scroll is not doubled.
- A failed injection surfaces as an honest `SessionError::Backend` naming `SendInput`; it is never
  retried silently and never swallowed.

## OS limits that are honoured, not bypassed

- **Elevated windows (UIPI).** A daemon running as a normal user cannot inject input into a window of an
  elevated process, and cannot inject into the UAC secure desktop. Windows blocks that by design; rhYdesk
  reports the failure and keeps the session alive. There is no driver, no service trick and no attempt to
  disable UIPI. To control an elevated window, run the daemon elevated too — which then also loses the
  secure desktop, the same limit.
- **The secure desktop (UAC prompts, Ctrl+Alt+Del).** Not reachable from a normal session and not
  reachable from an elevated one either. Out of scope by design.
- **Session 0 / services.** A daemon installed as a Windows service runs in session 0 with no interactive
  desktop, so it would capture nothing and inject nowhere. The host is meant to run **in the logged-in
  user's session**, started at logon, exactly like the XDG autostart entry on Linux.
- **DPAPI scope.** The vault is sealed to *this user account on this machine*. Another account, another
  machine, or a copy of `identity.bin` elsewhere cannot open it. Any process running as the same user
  *can* open it: DPAPI guards the file, not the account. That is the honest limit of user-level DPAPI,
  and it is why unattended access stays a per-device approved grant rather than a global secret.
- **Plain vaults are refused.** A vault written before the sealer was installed fails to unseal and is
  never read as plain, so the install re-initializes instead of pairing on a key it cannot reproduce.

## Building

Requirements: Visual Studio Build Tools (MSVC) **or** mingw-w64, `nasm`, Perl and a Rust toolchain with
the `x86_64-pc-windows-msvc` (or `-gnu`) target, plus **libvpx** for the encoder and the Flutter SDK for
the app.

libvpx is not preinstalled on Windows. With vcpkg (preinstalled on the GitHub Windows runners):

    vcpkg install libvpx:x64-windows

and point the linker at it — `rhydesk-session` links `vpx` through a hand-written `extern "C"` block, so
the import library must be on the search path:

    $env:RUSTFLAGS = "-L native=C:\vcpkg\installed\x64-windows\lib"

Then, as on Linux:

    cargo build --release --bin rhydesk --bin rhydeskd
    cargo build --release -p rhydesk-ffi      # rhydesk_ffi.dll
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

Tests that need an interactive desktop (capture, injection) **skip** when the desktop cannot be opened,
the same rule as `RHYDESK_REQUIRE_XVFB` on Linux. `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1` turns that skip
into a failure. GitHub's hosted Windows runners have no interactive desktop, so the workflow leaves it unset
and those tests skip there; they run on a Windows machine with a desktop instead (below).

### Testing on a Windows desktop

On a Windows machine or VM with a signed-in desktop session (not a service or a disconnected session):

    set RHYDESK_REQUIRE_WINDOWS_DESKTOP=1
    cargo test -p rhydesk-session

Then install the `rhYdesk-windows` artifact from the latest workflow run and work through "Not verified
yet" below.

`scripts/check-platforms.sh` compiles the workspace for both cross targets from Linux; it excludes
`rhydesk-ffi` for the reason above.

## Install, start, stop, uninstall

`scripts/package-windows.ps1` builds the release binaries and the Flutter Windows bundle, stages them and
produces a ZIP payload plus, when Inno Setup 6.3+ (`iscc.exe`) is installed, the installer
`packaging/windows/rhydesk.iss` reproduces the same tree. Layout after install:

- `%ProgramFiles%\rhydesk\rhydesk.exe` — the app, with `rhydesk_ffi.dll` beside it (the FRB loader opens the
  bridge by name and the Windows loader searches the executable's own directory first)
- `%ProgramFiles%\rhydesk\bin\rhydesk.exe` — the CLI
- `%ProgramFiles%\rhydesk\bin\rhydeskd.exe` — the host daemon
- The CLI lives in `bin\` because it and the app are both named `rhydesk.exe` and cannot share a directory;
  the app finds both programs through `RHYDESK_BIN_DIR` (which the installer sets) or `PATH`
- `%LOCALAPPDATA%\rhydesk\` — the identity vault and the machine record (never roaming, so the identity
  does not follow the account to another machine)

Startup is a logon entry in the user's session (the installer writes the user's Run key), not a service: the
daemon must be in the interactive desktop to capture and inject. Stopping it is the app's Stop sharing / quit,
which ends the daemon process; the uninstaller stops the daemon, removes the program files, the Run entry and
`RHYDESK_BIN_DIR`, and **keeps** `%LOCALAPPDATA%\rhydesk` unless the user deletes it, so a reinstall keeps its
identity and its grants. One caveat: an environment variable only reaches processes after the shell refreshes,
so sign out and back in once after installing before the app is asked to spawn the programs.

## Not verified yet

Everything below needs a real Windows machine; none of it has been run. The packaging script, the installer
and `.github/workflows/windows.yml` have never been executed either — the workflow is written to be the first
Windows evidence, and its header says so.

1. Clean install, then first run: display name, incoming disabled, identity vault sealed.
2. `rhydesk share` offers the QR; the Android companion pairs and the grant appears in `rhydesk access`.
3. A session streams the desktop; the pointer lands where asked and typing reaches the focused window.
4. Multi-monitor: the whole virtual screen is captured and the pointer maps across both.
5. Revocation closes a live session; restarting the daemon reloads the same identity.
6. An elevated target window is refused honestly (UIPI) and the session stays alive.
7. The uninstaller removes the program files, the Run entry and `RHYDESK_BIN_DIR`, and keeps the vault.