# GATE: two VMs control each other

Task rd23 (issue crhy/rhYdesk#1): the architecture's line that work is
done only when two VMs control each other, proven end to end on real
virtual machines. Run: `bash scripts/vm/two-vm-gate.sh` (this file is
written on PASS; evidence lands in build/two-vm-gate/<date>/).

## What was proven

- Round 1: VM B issued a protected invitation (QR plus the twelve
  words), VM A unlocked it, and A controlled B: the
  pointer landed where A asked (within 4px), typed text
  reached B's terminal, and the frame A received matched B's real screen
  (SSIM >= 0.9), as did the viewer window's pixels cropped from a
  screenshot of A.
- Round 2: mirrored - A shared by a plain QR, B paired with it, and
  B controlled A.
- View only: a terminal viewer received frames, but every input event
  was dropped (the session log counts them).
- Manual routes (rd17): with mDNS blocked and the remembered routes
  cleared, a stored manual route was the only candidate and carried
  the session; the connect named it, and route add/list/remove worked.
- Stop sharing: revoking the grant ended the live session at once, and
  the revoked device was refused on the next connect: no session, a
  non-zero exit, and no second consent prompt (the zero-setup rule gives
  a refused claimant no byte back, so the controller sees an unreachable
  host, not the reason).
- No stuck key: a viewer killed mid-keypress left no modifier held on
  the host; the server key state was down before and up after.
- Revoke during consent: a revoke landing while the prompt was open was
  re-checked after the prompt and refused (host denied: access revoked).
- Isolation: neither VM had a default route and neither reached the
  internet; the packet capture on B's LAN interface saw only A<->B
  traffic.

## Deviations from the task wording

- The host has no tcpdump: the capture runs inside the guest (AF_PACKET,
  scripts/vm/guest-pcap.py) and scripts/vm/pcap-check.py enforces the
  rules.
- The stuck-key check reads the X server key state
  (scripts/vm/key-state.py, XQueryKeymap) instead of xdotool's view;
  key names are X keysym names (Shift_L), not xdotool aliases.
- The viewer window is located by diffing scripts/vm/xwin-list.py
  listings; its pixels are cropped with scripts/vm/crop-ppm.py.
- The manual-route pass stages a lost remembered address by clearing
  the routes array of A's store; the successful connect re-remembers
  the working address, so the later rounds keep their routes.
- VM disks live under /media/rhy/data because the root filesystem is
  full.

## Evidence

build/two-vm-gate/<date>/ holds gate.log, the pairing and control logs,
the daemon logs, the QMP screendumps (PPM), the saved frames, the
viewer crops, the SSIM results, the key-state logs, the pcap and the
pcap-check output, and the PASS marker.
viewer crops, the SSIM results, the key-state logs, the pcap and the
pcap-check output, and the PASS marker.

# GATE: mesh over the owner's Headscale

Task rd18 (issue crhy/rhYdesk#1): the optional managed mesh - a
version-pinned Headscale on one owner PC, Tailscale clients on the members,
a default-deny ACL generated from the rhYdesk directory, and NO public DERP.
Run: `bash scripts/vm/mesh-gate.sh` (evidence lands in
build/mesh-gate/<date>/). Opt-in only, off by default.

## What was proven

- Two Spaced VMs joined the owner PC's pinned Headscale (0.29.8,
  sha256-verified) through the slirp gateway with public DERP disabled: the
  only DERP region is the owner's own embedded one (loopback STUN, its key
  inside the data directory).
- Direct WireGuard path: `tailscale ping` from A to B reported
  `pong ... via 192.168.77.11:<port> in 1ms` - B's LAN endpoint, never a DERP
  relay. The embedded DERP negotiates that direct path; it does not carry the
  session.
- A rhYdesk session ran over the mesh route (100.64.0.x:21001): 56 frames
  streamed, 0 input events dropped, and the connect log named the mesh route.
- Default-deny ACL from B's grant: SSH over the mesh was refused and only the
  desk port connected. A mesh peer without a grant is refused at hello (the
  daemon boundary test).
- No third-party traffic: both members' WAN captures stayed inside the slirp
  subnet with no DNS port, no IPv6 and no public DERP - the members have no
  internet path (no default route, no DNS resolver, IPv6 off).
- The LAN capture on B saw only the WireGuard UDP flow between the two
  members; the desk session is encapsulated, so no plaintext session is on the
  LAN.

## Deviations from the task wording

- The owner Headscale runs on the host (loopback TLS), reachable from the
  guests through the slirp gateway 10.0.2.2; the guests trust its CA via
  SSL_CERT_FILE.
- The Tailscale client binary is fetched at setup time (pinned 1.106.5); the
  crate's own tests never touch the network (they use a fake headscale binary).
- Tailscale picks its WireGuard UDP endpoint port at random, so the LAN capture
  rule reads the port from the pong instead of assuming 41641.
- Tailscale's log upload is off (TS_NO_LOGS_NO_REPORT) and the guests have no
  DNS resolver and no IPv6, so nothing can phone home or resolve a name.
- VM disks live under /media/rhy/data because the root filesystem is full.

## Evidence

build/mesh-gate/<date>/ holds gate.log, the pairing and control logs, the
daemon logs, the QMP screendump (PPM), the ping log, the LAN and WAN pcaps and
their pcap-check output, the default-deny probe logs, and the PASS marker.

## Run log

### 2026-12-16 - task rd40 (release 0.1.0 prep)

- Two-VM gate: `bash scripts/vm/two-vm-gate.sh` - PASS at 04:24:17
  (build/two-vm-gate/2026-12-16/PASS). The day's first attempt failed at S1
  ("no consent prompt on B"): rd36's zenity fallback took the prompts away
  from the gate's stdio FIFO; fixed in 79dfe0d (the guest daemon now starts
  with PATH restricted to /usr/local/bin, so consent falls through to stdio).
  The passing run: pointer moves exact in both rounds (640,399), session SSIM
  0.999239/0.999316 (S1) and 0.999240/0.998931 (S2), view-only S3 (171
  frames, 1 input event dropped), the manual route S7 carried the session,
  revoke ended the live session and refused the next connect (S4), a revoke
  during consent was refused (S6), and the LAN pcap saw 3332 IPv4 packets,
  A<->B only.
- Mesh gate: `bash scripts/vm/mesh-gate.sh` - PASS at 04:42:07
  (build/mesh-gate/2026-12-16/PASS), after two owner port collisions with the
  Headscale already running on this host (started from boot, as root). The
  first attempt (build/mesh-gate/2026-12-16-fail-stun/) died with
  `listen udp 127.0.0.1:3478: bind: address already in use`; the second
  (2026-12-16-fail-grpc/) with `listen tcp 127.0.0.1:50443: bind: address
  already in use`. The loopback owner's STUN moved to 127.0.0.1:13478
  (9722f05) and its gRPC to 127.0.0.1:15043 (081c290); public mode keeps
  0.0.0.0:3478 and 127.0.0.1:50443. The passing run: the owner was ready in
  1s, its users and preauth keys were created, both VMs enrolled (100.64.0.1
  and 100.64.0.2), the direct WireGuard path answered `pong ... via
  192.168.77.11:60901 in 1ms`, the mesh session over 100.64.0.2:21001
  streamed 112 frames with 0 dropped, default-deny held (SSH refused, the
  desk port allowed), the LAN pcap saw 425 IPv4 packets (WireGuard only) and
  the WAN pcaps 10009/8120 IPv4 packets, all inside the slirp subnet.
- Soak: `bash build/soak-2026-12-16/soak.sh` - PASS at 04:59:53
  (build/soak-2026-12-16/soak.log). No second physical machine is reachable
  from this host, so the soak ran against two local daemons from the release
  build on loopback with isolated stores (claimant 21101, host 21102, both
  with their own XDG_DATA_HOME), paired over the claim port 21000 with a
  protected invitation and a manual route to 127.0.0.1:21102 - the same
  pairing path the two-VM gate uses. The session ran 630s with no disconnect
  and no dead controller: 14949 frames streamed (the pass bar was 460, the
  rate at which 4c4e33e used to fail), 0 input events dropped. The final
  `Connection reset by peer (os error 104)` is the normal teardown when the
  soak script killed the controller. rhY's own daemon (21001/21002) and its
  store were untouched; the script's cleanup trap stopped the soak daemons
  and controller, and the stores remain under build/soak-2026-12-16/ as
  evidence (gitignored).

### 2026-12-16 - task rd38b (bring-in of the rd38 mesh public mode)

- The five rd38 commits (846a753 0a21e13 707b182 baa7d6d d628f0f) cherry-picked
  onto the release line (origin/parked/rd40-rhydesk-release-010-prep-050156)
  all resolved to the base: the base already carried the rd38 work (merge
  7a0eebe) plus the rd40 port fixes, so the tree is unchanged by this task and
  the run below proves the same code the rd40 entry recorded.
- Mesh gate: `bash scripts/vm/mesh-gate.sh` - PASS at 08:00:53
  (build/mesh-gate/2026-12-16/PASS). The owner was ready in 1s, its users and
  preauth keys were created, both VMs enrolled (100.64.0.1 and 100.64.0.2),
  the direct WireGuard path answered `pong ... via 192.168.77.11:34992 in
  1ms`, the mesh session over 100.64.0.2:21001 streamed 110 frames with 0
  dropped, default-deny held (SSH refused, the desk port allowed), the LAN
  pcap saw 444 IPv4 packets (WireGuard only) and the WAN pcaps 9944/7856
  IPv4 packets, all inside the slirp subnet. The same-date evidence directory
  now holds this re-run's output; the rd40 run's numbers above stay as
  recorded.

### 2026-12-16 - task rd41 (release 0.1.0 draft build)

- Two-VM gate: `bash scripts/vm/two-vm-gate.sh` - PASS at 10:23:06
  (build/two-vm-gate/2026-12-16/PASS), run against the release tree
  (origin/strata/rd42-rhydesk-android-release, c5d4a31) whose artefacts are
  the dist/ ones of this task. Pointer moves exact in both rounds (640,399),
  session SSIM 0.999239 (S1) and 0.999541 (S2), viewer SSIM 0.998931/0.999142,
  view-only S3 (171 frames, 1 input event dropped), the manual route S7
  carried the session, revoke ended the live session and refused the next
  connect (S4), a revoke during consent was refused (S6), no stuck modifier
  after the viewer died mid-press (S5), and the LAN pcap saw 3258 IPv4
  packets, A<->B only.
- The mesh section and the rd40/rd38b run-log entries above were re-appended
  after this run: two-vm-gate.sh rewrites this file wholesale on PASS.

## Run 2026-12-18: release/0.1.0 (b46ac22)

The two-VM gate above re-run on the 0.1.0 release tree, Spaced Linux 12.26.2 live guests: ALL CHECKS PASSED (rounds 1 and 2, frame SSIM 0.994, view-only 24 frames and input dropped, manual route, revoke, no stuck modifier, revoke during consent, 5525 captured packets all A<->B). Evidence: build/two-vm-gate/2026-12-18/.

### 2026-12-29 - task rf4-rhydesk-test-build (test build 0.1.0-12)

- Two-VM gate: `bash scripts/vm/two-vm-gate.sh` - PASS (build/rf4-two-vm22.log,
  evidence build/two-vm-gate/2026-12-29/), on the test-build tree
  (strata/rf4-rhydesk-test-build, deb 0.1.0-12) with Spaced Linux 12.26.4
  guests. Round 1 SSIM 0.995431 and the viewer's own pixels 0.997659, round 2
  0.995083 / 0.997658, view-only S3 streamed frames and dropped every input
  event, the manual route S7 carried the session, revoke ended the live session
  (65 frames) and refused the next connect (no session, a non-zero exit, no new
  consent prompt, B still lists the device revoked), S5 left no stuck modifier,
  S6 refused a revoke during consent, and the LAN pcap saw 18644 IPv4 packets,
  A<->B only.
- Two product defects were fixed to get there: the viewer never noticed a
  session the host ended on a QUIC link (its reader thread finished without
  signalling, and the poll loop watched no socket, so the window sat there as if
  still connected - crates/rhydesk-cli/src/viewer.rs), and
  scripts/test-linux-package.sh could not install the old-era conffile, so the
  package check failed before it tested anything.
- The gate's S4 check was stale: it demanded the controller be told "access
  revoked", but the zero-setup rule (b2d688b) gives a refused claimant no byte
  back, so the controller sees an unreachable host. It now proves the refusal by
  the missing session, the non-zero exit, the unchanged access list and the
  absence of a further consent prompt.
- The mesh section and the rd40/rd38b/rd41 run-log entries were re-appended
  after this run: two-vm-gate.sh rewrites this file wholesale on PASS.






# GATE: Windows host

Task rd47b (issue crhy/rhYdesk#4): the rhYdesk Windows host proven
in a real Windows 11 Enterprise Evaluation VM on bigboy. Run:
`bash scripts/vm/windows/windows-host-gate.sh` (evidence lands in
build/windows-host-gate/<date>/).

## Clean install

WINDOWS CLEAN-INSTALL: FAIL - see build/windows-host-gate/2026-12-22/checks.log
  PASS clean-install-ssh answer file brought OpenSSH up hands-off on RD47WIN
  PASS clean-install-novcredist no VC++ redistributable at HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64 on the clean guest
  PASS app-installed silent installer placed rhYdesk under C:\Program Files\rhydesk
  FAIL qr-installer the installer click script never reached the share button (failed: 22:07:53.180 FAIL create identity did not switch the view; log: /home/rhy/strata-fleet/repos/rhYdesk/build/windows-host-gate/2026-12-22/click_installer.log)
  PASS startmenu-shortcut the installer ships no Start menu shortcut (.iss has no [Icons]); the gate created one pointing at C:\Program Files\rhydesk\rhydesk.exe
  PASS qr-startmenu startmenu showed a QR within 10 s of the share click (launch-to-QR: 11 s; text in /home/rhy/strata-fleet/repos/rhYdesk/build/windows-host-gate/2026-12-22/qr-startmenu.txt)
  PASS qr-zip zip showed a QR within 10 s of the share click (launch-to-QR: 8 s; text in /home/rhy/strata-fleet/repos/rhYdesk/build/windows-host-gate/2026-12-22/qr-zip.txt)
  FAIL clean-install-qr one or more QR routes failed (see checks.log)

## Host gate

WINDOWS HOST GATE: FAIL - see build/windows-host-gate/2026-12-22/checks.log
  PASS startmenu-shortcut the installer ships no Start menu shortcut (.iss has no [Icons]); the gate created one pointing at C:\Program Files\rhydesk\rhydesk.exe
  PASS host-gate-lan S (192.168.77.10) and the Windows guest (192.168.77.20, Ethernet 2) reach each other; both isolated (no default route, 8.8.8.8 unreachable)
  PASS host-gate-pair S paired with the Windows host by the protected invitation (QR + 12 words); the host approved it
  FAIL host-gate the consent could not be answered on the console
