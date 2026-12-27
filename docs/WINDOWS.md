# rhYdesk on Windows (task rd29, 2026-12-15)

What the Windows host is, what it needs, and which OS limits are honoured rather than bypassed.

**Status: compiled, unit-tested and packaged on GitHub's Windows runners, not yet run on a Windows machine.**
Task rd46 made the Windows host real and turned the Windows CI green: the desktop is captured through DXGI Desktop
Duplication with the GDI BitBlt path kept as the fallback, the host runs single-instance under a portable supervisor
(`--supervise` on Windows, a named mutex for the lock), and a first contact gets a native consent dialog. The MSVC
libvpx link is fixed (task rd32, issue #8): `.github/workflows/windows.yml` builds libvpx 1.17.0 with vcpkg (the
source tarball it compiles is checksum-pinned), links it statically through the session crate's build script, and
compiles, clippy-checks, unit-tests and packages the bundle on windows-latest. Every crate in the workspace except
the Flutter bridge clippy-checks clean for `x86_64-pc-windows-gnu` with `--all-targets`, and the whole suite passes
on the Linux gate. The bridge (`rhydesk-ffi`) can't be cross-checked here: its `dart-sys` dependency needs the Dart
SDK and a Windows C toolchain. The live acceptance list at the end is unrun; nothing below claims a Windows result
that was measured on a real machine - task rd47 does that on a Windows VM.

## What the host does

| Seam | Desktop Unix | Windows |
|---|---|---|
| Screen capture | X11 MIT-SHM (`rhydesk-session::Capturer`) | DXGI Desktop Duplication (`win::dxgi`), GDI BitBlt over the virtual screen (`win::capture::WindowsCapturer`) as the fallback when duplication is refused |
| Input injection | XTEST (`X11Backend`) | `SendInput` (`win::input::WinInputBackend`) |
| Identity vault | 0600 plain file | DPAPI-sealed file (`identity::win_sealer::DpapiSealer`) |
| Data directory | `$XDG_DATA_HOME/rhydesk` | `%LOCALAPPDATA%\rhydesk` |
| Consent | the app over the daemon control port, stdio fallback | the app over the daemon control port; a native `MessageBoxW` dialog (`rhydesk_daemon::win_ui`) is the visible fallback |
| Single instance | a flock file | a named mutex in the logon session's namespace (`supervisor::MutexLock`) |
| Clipboard | X11 selection owner (`clipboard_x11`) | the Win32 clipboard, CF_UNICODETEXT (`win::clipboard`), through the same portable seam |

Both capturers hand the encoder the same packed BGRA bytes, so the encode path, the queue and the
session loop are one piece of code on both hosts (`rhydesk-daemon::desktop`).

Capture details worth knowing:

- The primary path is **DXGI Desktop Duplication** (`win::dxgi`): a hand-written COM chain
  (`D3D11CreateDevice`, `EnumOutputs`, `IDXGIOutput1::DuplicateOutput`) that acquires the duplicated desktop,
  copies it through a staged `ID3D11Texture2D` mapped back to packed BGRA, and composites the real cursor from its
  AND/XOR masks (`win::cursor`). When a desktop refuses duplication - no GPU compositor, a remote or locked
  session - the capturer falls back to GDI `BitBlt` (`win::capture::WindowsCapturer`), so the host still streams.
- The process becomes **per-monitor DPI aware V2** before the first screen call, falling back to
  `SetProcessDPIAware` on Windows older than 1703. Without it, a scaled desktop would report virtual
  screen coordinates in 96 dpi units while BitBlt returns physical pixels.
- The capture covers the **whole virtual screen** (`SM_XVIRTUALSCREEN` … `SM_CYVIRTUALSCREEN`), so a
  multi-monitor desktop is one stream and the pointer mapping is absolute over that rectangle.
- Rows come back **top-down** from a `BITMAPINFOHEADER` with negative height and 32-bit `BI_BITFIELDS`
  masks (`R=0x00FF0000`, `G=0x0000FF00`, `B=0x000000FF`), which is exactly the byte order the X11
  capturer produces. Both paths hand the encoder the same packed BGRA bytes.

Input details:

- Pointer moves are absolute (`MOUSEEVENTF_MOVE | ABSOLUTE | VIRTUALDESK`), so a move lands on the same
  pixel of the virtual screen the controller asked for, at any DPI scale.
- Keys go through a virtual-key table with Shift wrapped around the punctuation that needs it, and text
  through `KEYEVENTF_UNICODE` with surrogate pairs high-then-low.
- Wheel sends notches on press only; releases are ignored, so a scroll is not doubled.
- A failed injection surfaces as an honest `SessionError::Backend` naming `SendInput`; it is never
  retried silently and never swallowed.

Clipboard details (the backend; sessions do not use it until 0.1.1 - no text moves in 0.1.0):

- Text moves both ways through one portable seam (`rhydesk_session::clipboard`) on both hosts. The grant and the
  size bound belong to the seam, so a session's text is refused unless the host granted clipboard for that
  session and is bounded by the same `CLIPBOARD_MAX_BYTES` on Windows as on Linux; the platform backend is
  only the platform's calls.
- Session-scoped on Windows means the release empties the clipboard **while it still holds this session's
  own text**. Text someone else put there while the session ran is left alone: it is not the session's to
  clear. A clipboard that will not open is reported honestly and retried by the next release.
- The payload is **CF_UNICODETEXT** (`win::clipboardmap`): a GMEM_MOVEABLE block of NUL-terminated UTF-16,
  the format Windows clipboard applications agree on. A peer holding only the legacy CF_TEXT/CF_OEMTEXT
  shapes is reported as no text rather than guessed at.
- The clipboard is **pulled when the peer asks, never pushed**, on either host. A Windows format listener
  (`AddClipboardFormatListener`, `WM_CLIPBOARDUPDATE`) needs a message pump and the session crate has no
  window; the X11 side pulls with `ConvertSelection` the same way.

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

No console windows (issue #18): `rhydeskd.exe` is a windows-subsystem program, so neither the sign-in Run
entry nor the app opens a terminal for it, and the app starts `rhydesk.exe` (Share, Add) and `reg.exe` with
`CREATE_NO_WINDOW`. `rhydesk.exe` stays a console program for use in a terminal. Run from a terminal,
`rhydeskd.exe` prints nothing on Windows: its stderr has no console to go to.
- **DPAPI scope.** The vault is sealed to *this user account on this machine*. Another account, another
  machine, or a copy of `identity.bin` elsewhere cannot open it. Any process running as the same user
  *can* open it: DPAPI guards the file, not the account. That is the honest limit of user-level DPAPI,
  and it is why unattended access stays a per-device approved grant rather than a global secret.
- **Plain vaults are refused.** A vault written before the sealer was installed fails to unseal and is
  never read as plain, so the install re-initializes instead of pairing on a key it cannot reproduce.

## Building

Requirements: Visual Studio Build Tools (MSVC), a Rust toolchain with the `x86_64-pc-windows-msvc` target,
**libvpx** for the encoder and the Flutter SDK for the app. The supported Windows build is MSVC, matching
vcpkg's x64-windows triplet; `x86_64-pc-windows-gnu` is clippy-checked from Linux, not built or linked.

libvpx is not preinstalled on Windows. With vcpkg (preinstalled on the GitHub Windows runners):

    vcpkg install libvpx:x64-windows

and point the session crate's build script at it — `rhydesk-session` links `vpx` statically through a
hand-written `extern "C"` block (vcpkg builds libvpx without a DLL behind it), so the linker must find
`vpx.lib`:

    $env:RHYDESK_VPX_DIR = "C:\vcpkg\installed\x64-windows\lib"

The CI pins that step: the workflow verifies the source tarball vcpkg compiles is the sha512-pinned
libvpx 1.17.0 — the version the bindings were written against — and fails loudly if the runner's vcpkg
registry has drifted (issue #8, task rd32).

Then, as on Linux:

    cargo build --release --bin rhydesk --bin rhydeskd
    cargo build --release -p rhydesk-ffi      # rhydesk_ffi.dll
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

Tests that need an interactive desktop (capture, injection) **skip** when the desktop cannot be opened,
the same rule as `RHYDESK_REQUIRE_XVFB` on Linux. `RHYDESK_REQUIRE_WINDOWS_DESKTOP=1` turns that skip into
a failure — use it on a real Windows desktop. GitHub's hosted runners have no interactive desktop, so the
workflow leaves it unset there and those tests skip with a message.

`scripts/check-platforms.sh` compiles the workspace for both cross targets from Linux; it excludes
`rhydesk-ffi` for the reason above.

## Install, start, stop, uninstall

The installer adds one Windows Firewall rule, **rhYdesk host**: inbound connections to `rhydeskd.exe` are allowed
on Private and Domain networks. Public networks stay blocked, so on a network Windows marks Public other computers
cannot reach the host until you set the network to Private (Settings > Network & internet > the network > Private).
Uninstalling removes the rule.

`scripts/package-windows.ps1` builds the release binaries and the Flutter Windows bundle, stages them and
produces a ZIP payload plus, when Inno Setup 6.3+ (`iscc.exe`) is installed, the installer
`packaging/windows/rhydesk.iss` reproduces the same tree. Layout after install:

- `%ProgramFiles%\rhydesk\rhydesk.exe` — the app, with `rhydesk_ffi.dll` beside it (the FRB loader opens the
  bridge by name and the Windows loader searches the executable's own directory first)
- `%ProgramFiles%\rhydesk\bin\rhydesk.exe` — the CLI
- `%ProgramFiles%\rhydesk\bin\rhydeskd.exe` — the host daemon
- `%ProgramFiles%\rhydesk\tailscale.dll` — the built-in mesh client (21,685,760
  bytes), beside the app and again in `bin\` beside the daemon, which imports it
  by name; no Tailscale install, driver or admin panel is needed
- The CLI lives in `bin\` because it and the app are both named `rhydesk.exe` and cannot share a directory;
  the app finds both programs without depending on the environment variable: `RHYDESK_BIN_DIR`
  first (which the installer sets and broadcasts), then the `bin` directory beside the app
  itself - `<app>\bin` and `<app>\..\bin`, which cover the installed layout and the zip
  layout - then `PATH`, and a candidate that is the running app itself is never the answer
  (task rd46d, issue #4)
- `%LOCALAPPDATA%\rhydesk\` — the identity vault and the machine record (never roaming, so the identity
  does not follow the account to another machine)

The VC++ runtime ships app-local. The MSVC-built binaries in the bundle - the Flutter
runner rhydesk.exe, the CLI, the daemon and the rhydesk_ffi.dll bridge - import
VCRUNTIME140.dll, VCRUNTIME140_1.dll and MSVCP140.dll; GitHub's hosted runners have the
runtime system-wide, which is why CI never saw the problem, and on a clean PC the
2026-12-18 test build died with "VCRUNTIME140.dll was not found" (issue #4).
`scripts/package-windows.ps1` therefore copies the three DLLs from the build machine's
Visual Studio redist next to every exe (the app's directory and `bin\` - Flutter's
documented app-local deployment), so the zip and the installer both carry them.
The mesh client's `tailscale.dll` is copied the same way, and the closure check
asserts it is present beside the app and the daemon and that both import it.
`scripts/windows/check-dll-closure.ps1` runs in the bundle job after packaging and is
the regression proof: on the extracted zip and on a silent install of the setup.exe it
lists every import of every .exe/.dll with `dumpbin /dependents`, and every imported DLL
must ship in the bundle itself or be on the script's explicit OS allowlist - the VC++
runtime files are never on it, and the script asserts that. A bundle that imports a DLL
nothing provides fails the job, listing the missing DLL and the importer.

Startup is a logon entry in the user's session, not a service: the daemon must be in the interactive desktop
to capture and inject. The app owns that entry — the sign-in startup setting (issue #7) writes the user's HKCU
Run value `rhYdesk` at first run, and the Details toggle rewrites it; the installer no longer writes a Run
entry. Stopping it is the app's Stop sharing / quit, which ends the daemon process; the uninstaller stops the
daemon, removes the program files, the Run entry the app wrote and `RHYDESK_BIN_DIR`, and **keeps**
`%LOCALAPPDATA%\rhydesk` unless the user deletes it, so a reinstall keeps its identity and its grants. The
installer sets `RHYDESK_BIN_DIR` with `ChangesEnvironment=yes`, so Explorer broadcasts the change and
programs started after installing inherit it without a sign-out; the app does not rely on the variable
anyway - it finds the CLI and the daemon in the `bin` directory beside itself (task rd46d, issue #4:
before this, an app started from the installer's checkbox or from Explorer had no `RHYDESK_BIN_DIR` and
"Share this computer" spun forever on "rhydesk not found").

## Host runtime: supervision and consent

The daemon runs under `--supervise` on Windows exactly as it does on desktop Unix (task rd37's restart loop, made
portable by task rd46): a restart loop keeps an unattended host alive after any exit, and the single-instance lock
is a **named mutex in the logon session's namespace** rather than a flock file, so a second `rhydeskd` in the same
session exits cleanly while the first runs. The HKCU Run entry the app writes carries `--supervise`, matching the
XDG autostart entry on Linux.

First contact always asks. On a Windows host with no desktop app connected, the visible fallback is a native
`MessageBoxW` consent dialog (`rhydesk_daemon::win_ui`): it names the device and its fingerprint and spells out the
button mapping in its own text - **Yes** allows viewing and control, **No** denies, **Cancel** allows viewing only.
The dialog runs on a worker thread, so a wedged dialog never blocks the hub, and **no answer within the consent
window denies** (task rd12's rule). The window is the shared `CONSENT_TIMEOUT_SECS` (60 s) that every host UI
uses: rhY asked for 60 s here, so the shared constant itself is 60 rather than one platform forking off the
value the others use. The connected indicator and its stop control are the Shell_NotifyIcon tray (task rd44's
behaviour, wired for Windows by rd46b's `rhydesk_daemon::win_tray`) - a tray icon with a "who is connected" and
"Stop sharing" menu plus the balloon announcement of each connection - so a session is never silent and the host
can end it from the tray.

## Not verified yet

Everything below needs a real Windows machine; none of it has been run — the CI runners compile, unit-test
and package, but have never run rhYdesk as a desktop app. The packaging script and the installer produced
the zip + installer + SHA256SUMS on the ci branch's green run (49702941006). The task rd46 additions - DXGI
capture, the native consent dialog and the portable supervisor - and the task rd46b additions - the Win32
clipboard and the connected toast + tray - are covered by unit tests that run on every platform's gate and
by the Windows CI, but their behaviour on a real interactive desktop (duplication actually streaming, the
dialog actually appearing, the clipboard actually moving text both ways, the mutex actually guarding a live
host) is what task rd47 proves on a Windows VM. The live acceptance list is:

1. Clean install, then first run: display name, incoming disabled, identity vault sealed, and the sign-in startup entry is registered (default on).
2. `rhydesk share` offers the QR; the Android companion pairs and the grant appears in `rhydesk access`.
3. A session streams the desktop; the pointer lands where asked and typing reaches the focused window.
4. Multi-monitor: the whole virtual screen is captured and the pointer maps across both.
5. Revocation closes a live session; restarting the daemon reloads the same identity.
6. Clipboard text moves both ways between the host and the controller while the grant is on, and stops
   moving when the session ends.
7. An elevated target window is refused honestly (UIPI) and the session stays alive.
8. The uninstaller removes the program files, the Run entry the app wrote and `RHYDESK_BIN_DIR`, and keeps the vault.
