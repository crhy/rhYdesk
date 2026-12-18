# Installed-package acceptance

This records acceptance of the packages that the build actually produced, on the
machines the fleet can reach. It is distinct from the copied-binary regression
(`scripts/vm/two-vm-gate.sh`): here the release payloads — the `.deb`, the
`.tar.gz` and the `.apk` — are the thing under test, and every claim below comes
from running the installed app, not from a rebuilt or patched copy.

Nothing here is a relay, a rendezvous or a fallback. Network access is only to the
peers the test chose; a refused route stays refused.

## Tested revision

`f1fbe71f3d9c83303de3e2ac55f48442b195e42a`

`scripts/installed-app-acceptance --verify` re-checks that this revision is an
ancestor of `HEAD` and that every artifact below still hashes to its recorded value.

## Artifacts

| Artifact | Path | sha256 | Size (bytes) |
| --- | --- | --- | --- |
| `rhydesk_0.1.0_amd64.deb` | `build/release/rhydesk_0.1.0_amd64.deb` | `7542e4bf8d9b35c74e198a3f1b7021171a572f4cdae47236712e519105988228` | 9372392 |
| `rhydesk-0.1.0-linux-x86_64.tar.gz` | `build/release/rhydesk-0.1.0-linux-x86_64.tar.gz` | `845c6a8717cc073edccf6e49702a196b7a7783eb2fdd29e20ae7ff467b9f9564` | 13078209 |
| `rhydesk-x86_64-release.apk` | `app/build/app/outputs/flutter-apk/app-release.apk` | `590dc394c9ea6c72d9dcc4f8f39f8a4d7023762d633b544dcc627bb3b0c6645b` | 42472710 |

The packages were not rebuilt during acceptance; rebuilding would change these
hashes and invalidate the recorded Linux results.

## Platforms

### linux-package — pass

Install the exact release payloads in two clean Spaced Linux 12.26.1 guests and
drive the installed packaged UI through one full session with the installed
binaries. A takes the `.tar.gz`, installed by hand the way its INSTALL note
says; B takes the `.deb`, installed with `dpkg -i`.

```
bash scripts/installed-app-acceptance smoke
```

Result (evidence in `build/installed-acceptance/smoke-2026-12-15/`):

- Both payloads installed from the exact artifacts above; the installed binaries
  match the build outputs on both guests (`placement-a.log`, `placement-b.log`,
  seven files hashed).
- The sysvinit service (`/etc/init.d/rhydeskd`) starts the daemon on 21001 and
  its stop closes the port and removes the pidfile — proven on both guests
  (`setup-A.log`, `setup-B.log`).
- Session autostart via the XDG entry (`/etc/xdg/autostart/rhydeskd.desktop`):
  after a lightdm restart the daemon runs as the user on 21001 and the X display
  is reachable — proven on both guests.
- Both guests isolated: no default route, internet unreachable (`isolation-A.log`,
  `isolation-B.log`); the direct LAN route A<->B works (`lan-a-to-b.log`).
- Menu launch (`gio launch /usr/share/applications/rhydesk.desktop`) opened the
  rhYdesk window (1080x720, `gui-app.ppm`) on A; closing it removed the window
  before the session started.
- First run: with a clean data dir the packaged app showed its first-run page;
  naming the machine wrote the identity (`machine.json`) into that dir
  (`first-run.ppm`), proving the packaged FFI and not a copied binary.
- B shared a protected invitation (QR + twelve words, `share-b.log`); A paired by
  it (`pair-a.log`). The verification phrase matched on both sides
  (`enrich cook coil motion attend`), and the host's consent prompt was approved
  (`share-b-after-pair.log`: "approved rd30-a"). Every QR and twelve-word payload
  is redacted before the evidence is written.
- Connected with scope view+control over the direct LAN route
  (192.168.77.11:21001).
- Pointer at (640,399) matched the requested move; B received mouse and typing
  from A's installed viewer (`mouse-on-b.log`).
- Disconnect ended cleanly: 163 frames streamed, 0 input events dropped. Frame
  fidelity SSIM 0.996260 (`ssim-frame.log`); viewer SSIM 0.995707
  (`ssim-viewer.log`).
- A revoked device was refused on the next connect (`revoke.log`,
  `reconnect-after-revoke.log`).

The runner also captures the host's connected/disconnected announcements
(task rd44). The capture rides the session bus the guest daemon itself has: the
runner reads that bus address from the daemon's own environment, records the
freedesktop Notifications method calls on it with `dbus-monitor` into
`notify-b.log`, and screendumps B's desktop while each notification is up
(`desktop-b-notify.ppm`, `desktop-b-disconnected.ppm`). On the Spaced sysvinit
image the daemon has no session bus to announce on, so the capture is recorded
as pending and the rest of the acceptance runs unchanged — see Limitations.

### linux-two-vm — pass

The copied-binary regression, run unmodified, kept distinct from installed-package
acceptance so the two are never conflated.

```
bash scripts/installed-app-acceptance two-vm   # runs scripts/vm/two-vm-gate.sh
```

Result (`build/installed-acceptance/run-two-vm.log`): two-VM regression PASS in 132s.

### android-spaced — pass

The emulator phone (Android 16, SDK 36, 1080x2340) drives the installed
release-signed APK (task rd42, sha256 `0d03c6db1673d4f3...`) against one Spaced
Linux VM host running the installed .deb. Manual-paste pairing is used because
a real camera QR scan is device-only; the camera path is recorded as pending
below.

```
bash scripts/installed-app-acceptance android
```

Result (`build/installed-acceptance/rd42-run-android3.log`, the rd42 run
against the release APK; the day's first attempt failed at the session's consent
step — the guest daemon had picked the zenity consent UI since rd36, which logs
no prompt line and never reads the runner's FIFO; fixed in 8b53ef3 by starting
the guest daemon with a restricted PATH, the same fix 79dfe0d made to the
gate's guest setup. The failed attempt is kept in
`android-2026-12-16-fail-consent/` and `rd42-run-android2.log`):

- Fresh first run: the app was cleared, then the phone name was entered and
  `Continue` tapped; first run completed in 13s.
- Pairing: the protected invitation was pasted and linked in 44s (dialog to
  linked: 31s).
- Session: opened in 52s total; pointer fit residual 0.22px; a centre tap at
  (540,1293) landed at (640,400) against a target of (640.0,400.0); the phone
  typed into the VM's terminal.
- Disconnect ended: 535 frames streamed, 0 input events dropped.
- Reconnect on the saved row streamed again (2 sessions ended so far).
- Denial: answering `n` at the consent prompt refused the connection in plain
  words.
- Malformed invitation: refused in plain words, no link and no dead end. The
  refusal names the reason on screen (evidence
  `android-2026-12-16/ocr-malformed-refusal.txt`).
- Expired invitation: genuinely expired. The step runs before the revoke step,
  so the paired-but-unrevoked phone's claim reaches the host's expiry check;
  the host refused it with the expiry reason — its own log carries
  `claim refused: invitation expired`
  (`android-2026-12-16/share-expired-claim.log`) and the phone panel shows the
  same reason (`android-2026-12-16/ocr-expired-panel.txt`,
  `android-2026-12-16/08-expired-failed.png`). The runner fails the step unless
  the evidence names the expiry and never a revocation, so this claim can no
  longer be a revoked refusal in disguise.
- Revocation: a revoked device was refused before any consent prompt
  (`android-2026-12-16/revoked-daemon.log` shows no consent prompt for it).
- Unreachable direct route: refused plainly with no fallback; the build has none
  (`android-2026-12-16/09-unreachable.png`). The card offers "Update address".

Screenshots for every state are in
`build/installed-acceptance/android-2026-12-16/`. The runner redacts every QR and
twelve-word payload before writing evidence; `--verify` re-checks that no
`qr:`/`words:` line or `RHYD1` payload survives in any evidence text file.

### android-windows — blocked (honest pending, never a PASS)

No Windows host exists in the fleet. Recorded by
`bash scripts/installed-app-acceptance windows`.

- Reason: no Windows host exists in the fleet.
- Hardware needed: a Windows 10/11 x64 machine with network access to the test LAN.
- Steps: build on the Windows host (`scripts/package-windows.ps1`, vcpkg libvpx;
  `iscc.exe` stages the Inno Setup installer into `packaging/windows`), run the
  installer (installs to `%ProgramFiles%\rhydesk`; the daemon starts at logon from
  the user Run entry, never as a service), follow `docs/WINDOWS.md` with the
  installed app, pair the phone with the Windows host and repeat the android
  checks, then record the result on this runner so `--verify` sees it.

`docs/WINDOWS.md` and `docs/RELEASE.md` record every limit of the Windows path.

## User-friendliness

Measured from the passing android run (`rd42-run-android3.log`). Every error
shown during acceptance names the next action rather than a code.

| Step | Time | What the user sees |
| --- | --- | --- |
| First run (name + Continue) | 13s | A plain "Continue" button; no jargon |
| Paste invitation, link | 44s (31s dialog→linked) | "Enter 12 words" dialog with a Cancel and a Connect |
| Session opens | 52s total | A connected card naming the machine |
| Pointer | 0.22px residual | The remote cursor follows the finger |
| Disconnect | clean | "Disconnect" ends the session; frames counted, none dropped |
| Reconnect | streamed again | The saved row reconnects without re-pairing |
| Consent denial | refused | Plain words at the consent prompt |
| Malformed invitation | refused, no dead end | The reason is named on screen; Cancel is offered |
| Expired invitation | refused by the host | The refusal names the 300s expiry, in the host log and on the panel |
| Revocation | refused before consent | The device is told it is no longer allowed |
| Unreachable route | refused, no fallback | "Update address" is offered; nothing is retried silently |

Errors are kept in plain words throughout. The malformed-refusal evidence text is
kept verbatim (`ocr-malformed-refusal.txt`) so the wording can be read back.

## Limitations

- **Windows is blocked, not passed.** No Windows host exists in the fleet, so the
  Windows path is recorded as honest pending with the hardware and steps needed.
  It is never reported as a PASS.
- **Real-camera QR scan is device-only.** The emulator has no usable camera path
  for scanning a live QR, so pairing was proven by manual paste. Scanning a real
  QR with a physical device remains pending and is not claimed here.
- **Guest network setup is load-bearing.** The guest must never own the slirp
  gateway address, or it answers its own replies and the host port-forward stops
  reaching sshd. The hint address lives on a dummy interface so it is advertised
  but never routed. This is why the guest installer configures `rhy0` explicitly.
- **The rd44 host notifications are pending on the Spaced image.** The step has
  now run (rd45 acceptance, on the 12.26 image): Spaced is sysvinit-only, so
  there is no systemd-logind and no per-user session bus
  (`/run/user/1000/bus` does not exist), and the guest setup runs the daemon as
  root, which the dbus-launch session bus of the desktop session refuses. The
  daemon therefore has no bus to announce on, and the runner records the
  announcement as a pending limitation rather than failing the acceptance; the
  rest of the run is unchanged. The behaviour itself is proven by the daemon's
  own tests: unit tests with a fake notification service, and a loopback
  integration test on a private dbus-daemon running the real zbus backend. On an
  image whose daemon has a session bus the capture runs in full.