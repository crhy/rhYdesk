# Reaching a computer remotely

For the [test2 handoff](TEST2.md), start on a trusted LAN. Across networks, the
phone needs a route to the controller during delivery and the controller needs
a route to the host. rhYdesk provides no hosted pairing broker. A mesh may
use the owner's DERP relay. See the [network test record](TEST2-VALIDATION.md#network-boundaries)
for the difference between enrollment, pairing and session reachability.

## What a remote session needs

The host runs `rhydeskd`, the daemon: the sysvinit script in `packaging/sysvinit` starts it
system-wide, the XDG autostart entry runs it inside the desktop session. The daemon listens
on TCP **21001** by default (`--port` changes it); pairing uses port 21000, sessions dial
21001. The host approves the device once — the consent prompt and the inbound grant are per
device — and revocation ends access immediately.

## Manual routes

A paired computer remembers the addresses it last authenticated with. When the host's address
changes — a new DHCP lease, a moved network, a router change — the remembered routes stop
working, and rhYdesk has no directory to look the new address up. A manual route is the way
back in:

    rhydesk route add <name> <endpoint>      # remember a reachable address
    rhydesk route list <name>                # show them, in the order they are tried
    rhydesk route remove <name> <endpoint>   # forget one

`<endpoint>` takes three forms, validated when stored:

| Form      | Example                | Notes                                            |
|-----------|------------------------|--------------------------------------------------|
| IPv4      | `203.0.113.10:21001`   | dotted quad; a wildcard (`0.0.0.0`) is refused   |
| IPv6      | `[fd00::1]:21001`      | brackets required; bare `fd00::1:21001` is refused as ambiguous |
| DNS name  | `studio.example:21001` | resolved only when dialled, with a bounded wait  |

Loopback (`127.0.0.1:21001`, `[::1]:21001`) is a valid route — it is how the tests and the
two-VM gate reach a daemon. Up to 8 manual routes per computer, stored normalized (trimmed,
lower-case hex IPv6), tried in stored order. Adding one the computer already holds is
idempotent; removing one it does not hold is an error, never a silent success.

`connect` tries candidates in this order: the remembered routes exactly as stored, then the
remembered and `--host` addresses at the connect port, then the manual routes as stored, then
their addresses at the connect port. The first candidate that completes the handshake wins,
and the success line names it:

    connected to Studio (ab12...), scope: view,control, route: 203.0.113.10:21001

A DNS name that does not resolve within 5 seconds contributes nothing; the race moves on.

## Address changes are learned only from a verified session

The host offers its current concrete addresses — its non-loopback interface addresses at the
daemon's port — as endpoint hints inside the encrypted session, after the handshake verified
the pinned identity, never in the clear hello and never from an unauthenticated peer
([DESIGN.md](DESIGN.md): "Exchange new endpoint hints over authenticated links"). A client
re-learns a changed address only after one successful authenticated session, and remembers it.
If both machines change address while disconnected, there is no shared directory to find them
([DESIGN.md](DESIGN.md)); at least one side needs a manual route or a reachable `--host`
endpoint to reconnect.

## Reaching a host behind NAT

**Port forwarding (IPv4).** Forward a TCP port on the host's router to the host's 21001, then
store the public address:

    rhydesk route add studio 203.0.113.10:21001

rhYdesk never opens router ports automatically and never guesses a mapping
([DESIGN.md](DESIGN.md): "Never open router ports automatically"). The forwarded port may
differ from 21001; the route stores whatever port the mapping uses.

**IPv6.** If the host has a global IPv6 address and its firewall allows inbound TCP, store it
in brackets:

    rhydesk route add studio [2001:db8::10]:21001

A unique-local address (`fd00::/8`) works only inside one site or private network; a
link-local address (`fe80::`) is not a route — zone ids have no scope in a socket address.

**DNS names.** With a dynamic address, a name beats a stale IP:

    rhydesk route add studio studio.example:21001

The name resolves when the session dials it, bounded at 5 seconds.

## The phone dials every address the QR carries (rd57)

A share QR carries every address the host answers on: the LAN address of the
default route first, then — when the host is on the owner's mesh — the
100.64.x.x mesh address. The phone's join does not stop at the first one:

- **The candidates are raced.** Every address is dialled on its own thread at
  the same time and the first to answer wins (its connect is bounded at 5
  seconds, as every dial here is), so an unreachable LAN address never blocks
  the mesh one: a phone away from home joins over the mesh while the LAN
  candidate times out in the background and is abandoned.
- **A dead end falls through.** If the winner answers but the pairing flow does
  not complete on it, the join tries the remaining candidates one by one before
  giving up.
- **The computer is remembered with every address.** The linked entry keeps all
  the routes the QR carried, the one that answered first, so later reconnects
  try what worked before anything else.

When all candidates fail, inspect the attempted addresses on the phone.
A Wallet link QR cannot enroll a phone. On the configured mesh owner, open
**Show QR code**, enable **Let a phone join my mesh** and scan a fresh
code on Android. Leave enrollment off when forwarding a host invitation.
An embedded membership can exist without a system VPN interface.

A LAN-only invitation cannot reach the host from another network without a
route. Even with a mesh address, the generated grant policy may block first
pairing ([#29](https://github.com/crhy/rhYdesk/issues/29)). The owner tool ships
with the Linux package, and the Tailscale client is built into the package (the
daemon joins in-process with `rhydesk mesh join`); the pinned Headscale binary is
a separate download. See [#30](https://github.com/crhy/rhYdesk/issues/30).

## Away from home in five steps

The optional managed mesh ([MESH.md](MESH.md)) turns one machine at home into the
base every member reaches: the owner PC runs a version-pinned Headscale, and
members anywhere enroll against it. The only server is the owner's own, and the
only DERP region is the owner's embedded one — no third party, no relay fallback
([MESH.md](MESH.md), "No public DERP").

1. **Run the owner in public mode.** The Linux package ships `rhydesk-meshd` and
   `/usr/share/rhydesk/init.d/headscale`, to copy to `/etc/init.d` (issue #30); the pinned Headscale binary
   (`scripts/fetch-headscale.sh`) is still a separate download, while the
   Tailscale client is built into the package. On the owner PC, first run the
   prerequisite check - it names each missing piece and its fix:

       rhydesk-meshd check --binary /usr/local/sbin/headscale \
           --data-dir /var/lib/rhydesk-mesh --public-host <name> \
           --directory ~/.local/share/rhydesk

   Then:

     rhydesk-meshd owner \
           --binary /usr/local/sbin/headscale \
           --data-dir /var/lib/rhydesk-mesh \
           --public-host <name> \
           --directory ~/.local/share/rhydesk

   The sysvinit script `packaging/sysvinit/headscale` runs the same command at
   boot (`update-rc.d headscale defaults`, with `RHYDESK_MESH_PUBLIC_HOST` set
   to the name). Public mode listens on 0.0.0.0:443 and STUN on 0.0.0.0:3478;
   the TLS certificate comes from Let's Encrypt with the TLS-ALPN-01 challenge,
   so the name must resolve and 443/tcp must be forwarded before the first
   start can finish certifying. Loopback mode stays the default — `--public-host`
   is the only thing that changes.

2. **Forward the ports at the router.** Forward to the owner PC: **443/tcp**
   (Headscale and its TLS-ALPN challenge), **3478/udp** (STUN) and **41641/udp**
   (WireGuard). rhYdesk never opens router ports itself.

3. **Give the owner a name that follows the address.** Home IP addresses change;
   a dynamic-DNS name does not. MikroTik's `/ip cloud` is one example; any DDNS
   provider works as long as the name resolves to the owner's current public
   address.

4. **Invite the laptop.** On the owner PC:

       rhydesk-meshd invite-member --name laptop \
           --binary /usr/local/sbin/headscale \
           --data-dir /var/lib/rhydesk-mesh

   It prints the one command to run on the member, carrying a single-use
   preauth key that expires after 12 hours:

       sudo tailscale up --login-server https://<name> --authkey <key> --hostname laptop --accept-dns=false

   The owner's own client stays enrolled across reboots with
   `packaging/sysvinit/tailscaled` (`update-rc.d tailscaled defaults`).

5. **Test from outside — and mind hairpin NAT.** Test from a phone hotspot, not
   from the LAN: many routers do not reflect a forwarded port back to a machine
   inside the network, so a test from inside can fail even when the setup is
   right. On the owner PC itself, if the name resolves to the owner's own public
   address and hairpin does not work, add an `/etc/hosts` line mapping the name
   to `127.0.0.1` so local tools reach the owner directly.

## Double NAT

Two restrictive NATs may have no viable direct route ([DESIGN.md](DESIGN.md)). rhYdesk will
not relay and will never fall back to one silently. The honest options: give the host a public
IPv6 address; port-forward on the outer NAT so the host is reachable from the internet; or run
both machines on an existing private network that spans the sites — the optional managed mesh
is a coordination layer over such a direct path, never a substitute for one. If none of these
exist, remote desktop between those two machines is not possible, and status says so.

## Status when a route stops working

`rhydesk status [name]` probes paired computers over the real routes, manual routes included.
Offline follows an authenticated graceful shutdown and shows the last contact; Unreachable
follows a timeout or stale evidence and explains "No direct route from here". rhYdesk never
infers power state from silence ([DESIGN.md](DESIGN.md)). A manual route that stops answering
simply makes the peer Unreachable; the stored routes are untouched until a session verifies
new ones.