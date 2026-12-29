# EASE.md: from "nothing installed" to "I control my other computer"

Every step a new person takes, for rhYdesk and for TailRemote, on the same
network and across networks. Facts only, from each product's own current
documentation, with links. Where TailRemote is easier, it says so.

Machine-readable lines for the release gate (scripts/release-gate.sh) are the
`EASE-` lines near the end.

## rhYdesk on one network

Sources: [README](../README.md), [docs/TEST2.md](TEST2.md),
[test2 downloads](https://github.com/crhy/rhYdesk/releases/tag/test2).

1. Download `rhydesk_0.1.0-test2_amd64.deb` on both computers.
2. Double-click it. Spaced Linux's installer (GDebi) asks the administrator
   password once, and installs. (Terminal alternative:
   `sudo apt install ./rhydesk_0.1.0-test2_amd64.deb`.) Nothing asks for a
   password again after installation.
3. Open **rhYdesk** from the applications menu on both computers.
   Incoming connections are on by default; nothing else to decide.
4. On the host: **Access → Show QR code**. Turn on the protection switch and
   the same window shows twelve words instead of a scan-only code.
5. On the controller: **Wallet → add a desktop**, type the host's twelve
   words. (The phone route - Wallet → Link this computer, phone scans, phone
   sends - works too and adds three more decisions: scan the controller,
   approve the link on the phone, scan the host and send.)
6. On the host: approve the pairing when it asks (once per device).
7. On the controller: **Computers → Connect**. On the host choose **Allow
   control** (or View only / Deny).

Decisions on this path: password once, type the words, approve pairing,
connect, choose the scope. **Five.**

## rhYdesk across networks

Sources: [docs/REMOTE.md](REMOTE.md), [docs/MESH.md](MESH.md),
[docs/design/direct-p2p.md](design/direct-p2p.md).

Both computers need a route to each other; rhYdesk has no server that finds
them for you. Two ways today:

1. Type the host's reachable address once:
   `rhydesk route add <name> <address:21001>` on the controller (a public IP,
   a global IPv6 address, or a name you own). One decision, once.
2. Or run the owner's own Headscale on one of the computers
   ([MESH.md](MESH.md)): owner setup once, then both computers join. More
   steps, no typed address after that.

The phone route across networks needs the owner's mesh for delivery. The
direct way - both computers knock each other open through their routers
([design/direct-p2p.md](design/direct-p2p.md) §5) - is built in the code
(tasks dp2, dp3) but not yet wired end to end in the app, so today the typed
address (or the mesh) is still how a person gets across networks. When both
routers hand out a new port per destination and neither opens one, no program
can connect without a relay; rhYdesk then says so within ten seconds.

## TailRemote on one network

Sources: [tailremote.com](https://tailremote.com),
[linux/README.md](https://github.com/LewisOrton/tailremote/blob/master/linux/README.md),
[releases](https://github.com/LewisOrton/tailremote/releases/latest).

1. Install the host on the machine to control:
   `sudo apt install ./tailremote*amd64.deb`, then
   `systemctl --user enable --now tailremote-host.service`.
   **The Linux host is Wayland only.** Spaced Linux's MATE session is X11, so
   on Spaced Linux TailRemote does not run; an unofficial third-party X11 fork
   exists ([iamcheyan/tailremotex11](https://github.com/iamcheyan/tailremotex11),
   not maintained or endorsed by TailRemote). Its service command is systemd,
   which Spaced Linux does not have.
2. LAN/VPN mode needs no account. Open the Hub UI (`tailremote`) or the link
   it shows, and connect from any browser at the host's address - no viewer
   app on the controlling computer.
3. The documentation describes no host-side approval prompt: access belongs to
   whoever can reach the machine or holds its QR link.

Decisions: password once, install, open the link. **Fewer than rhYdesk** -
no pairing approval, no scope choice, no phone.

## TailRemote across networks

Sources: [README quick start](https://tailremote.com),
[Tailscale admin console](https://login.tailscale.com/admin/dns).

1. Create a Tailscale account. Install Tailscale on both computers and sign
   in (one account decision).
2. Enable **HTTPS Certificates** once in the Tailscale admin console.
3. Connect by opening `https://<machine>.ts.net:7443` in any browser. The
   viewing device needs tailnet access.

More setup than rhYdesk (account, two installs, a console switch), but the
connection itself is one URL, and the viewer is any browser.

## Where each is easier

| | rhYdesk | TailRemote |
|---|---|---|
| Account, ever | none | Tailscale account for remote use |
| Viewer app | rhYdesk app | any browser (easier) |
| Phone | needed for the QR handoff route (typed words skip it) | not needed (easier) |
| Per-device approval on the host | yes, once per device | none described |
| X11 / Spaced Linux MATE | works | Wayland only (rhYdesk wins) |
| sysvinit | supported | systemd service (rhYdesk wins) |
| Across networks with no account | typed address or own mesh | Tailscale account |
| Size | ~9 MB daemon with QUIC | 0.5 MB host (easier on small disks) |

## Release targets (task dp6 step 2)

- No account: **met** - rhYdesk has none.
- No terminal: **met for the double-click install**; the docs still offer the
  terminal line as an alternative.
- No router page: **met** - rhYdesk asks its own router (PCP/NAT-PMP/UPnP)
  when opening is on; nothing to visit.
- No typed address: **met on one network**; across networks the typed address
  (or the owner's mesh) is still today's way - see above.
- Scan or type one code, connected: **met** - the typed twelve words pair
  without a phone, proven by
  `typed_twelve_words_pair_a_protected_invitation_and_carry_a_ticket`
  (crates/rhydesk-ffi/src/wallet.rs).
- At most 5 decisions in total: **met on one network** (five, counted above);
  across networks adds one typed address or the owner setup.
- Later connections are one click: **met** - the host stays in Computers;
  Connect is one click and the host's per-device grant answers without a new
  prompt for a paired device.

EASE-DECISIONS-RHYDESK-SAME-NETWORK: 5
EASE-DECISIONS-RHYDESK-CROSS-NETWORK: 6
EASE-TARGETS: account=none terminal=none router-page=none typed-address=lan-only one-code=yes decisions=5 later-connections=one-click