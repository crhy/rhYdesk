# The mesh joins by itself (task rf11, issue #41)

What changed after the owner on bigboy (2026-12-31/2027-01-01) never joined its
own mesh, a spent invite retried forever, and the node was named "rhydesk-host".

## On the owner

The daemon's mesh supervisor, with no membership record and no pending invite,
checks the owner pointer (`mesh-owner.json` in the rhYdesk directory). When the
pointer exists, its config file exists, and the mesh is enabled in the owner
data directory's settings, the daemon mints its own single-use preauth key
through the owner's headscale CLI (`issue_member_key`: `users create`, falling
back to the user listing when the user already exists, then `preauthkeys
create`) and joins with it. No invite, no user step. When the membership is
lost (a leave, or the record dropped), the supervisor does the same self-join
again - the second join reuses the mesh user it already has.

The node takes the computer's own hostname, sanitized for a tailnet name
(lower case, digits, hyphens, runs collapsed, at most 63 characters); the
headscale username is `owner-<name>`. The plain "rhydesk-host" fallback stands
only when no name is known.

`rhydesk-meshd invite-member` now uses the server that is actually running: it
reads the config of the running headscale process (its command line is scanned
for `headscale serve -c <config>`) and refuses, naming both servers and both
paths, when the running one serves a different URL than the recorded config.
Keys are no longer minted for a server nobody uses.

## On a member

Join with an invite (server URL + single-use key): the key is spent on the
first join, the record holds public values only, and afterwards the node's own
key in its state directory is what the mesh recognises. The supervisor retries
failed attempts with growing pauses (5 s up to 5 min), so one boot-time failure
never means no mesh until a restart.

## A spent or expired invite

tsnet sits in NeedsLogin (StartLoginInteractive): the control server answered
and put the node at the login step. The bring-up timeout now reads the node's
status (`TsnetStatusJSON`, `"NeedLogin":true`) and classifies that as
InviteExpired - "the mesh invite was used or has expired; ask the owner for a
new one" - and clears the invite once. There is no retry loop on a dead
invite. Only a real connect failure or timeout before the server answers stays
ControlUnreachable, and that invite is kept for the retry.

## What "install, scan, connect from anywhere" still needs (#41)

Plainly: rhYdesk has no server that authorizes anything and no relay, by
design. "From anywhere" therefore means reachability of the owner, not a
substitute for it:

1. The owner machine must be always on and reachable from outside: public mode
   (TLS-ALPN-01 on the owner's own name, STUN on 0.0.0.0:3478) or a port
   forward to the owner's 443. With no owner server - or any always-on box
   running the pinned headscale - there is nothing to coordinate: no DERP
   region, no address book, no key issuer.
2. The owner's self-join needs the owner pointer and a running headscale on
   the owner machine, which is exactly the owner setup (`rhydesk-meshd owner`).
   When headscale runs from a different configuration than the pointer records,
   point the pointer at the running server's directory; the invite refusal
   names the mismatch.
3. The member side is done: install rhYdesk, scan the QR the owner's app
   draws, and the daemon joins with the ticket's key. No manual headscale
   commands on either side.

What is missing for zero owner infrastructure is a hosted coordination
service, and rhYdesk deliberately has none: no rendezvous, no public STUN, no
hosted address book. The owner PC is the server.