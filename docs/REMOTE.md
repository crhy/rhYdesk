# Reaching a computer remotely (plan 0.1, 2026-12-14)

How to connect to a computer that is not on the local network. rhYdesk is direct-only: no
server, no relay, no hosted directory ([DESIGN.md](DESIGN.md), "Find a route"). A remote
session works exactly when one machine can reach the other's daemon over TCP. This document
lists the routes a user can supply and what rhYdesk will never do to fake one.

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