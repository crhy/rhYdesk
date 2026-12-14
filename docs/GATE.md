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
  the revoked device was refused on the next connect (access revoked).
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
