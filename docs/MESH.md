# The optional managed mesh (task rd18)

How to reach a computer that has no direct route today, without giving up the
two rules rhYdesk never breaks: no server that authorizes anything, and no
relay fallback ([DESIGN.md](DESIGN.md), [REMOTE.md](REMOTE.md)). The mesh is a
coordination layer over a direct path — it helps two machines find each other
and hold a WireGuard session between them. It is never a substitute for a
direct path, and it never authorizes control.

Off by default. Nothing in rhYdesk starts a mesh process by itself; the mesh
exists only when a user runs the owner setup or enrolls a member
(`crates/rhydesk-mesh`, settings record `mesh.json` with `enabled: false`
until the owner is started). To reach the owner from anywhere, see
[REMOTE.md](REMOTE.md), "Away from home in five steps".

## The pieces

- **Owner PC**: one machine runs a version-pinned Headscale binary
  (`crates/rhydesk-mesh/headscale.pin`: v0.29.8, sha256 recorded in the repo;
  BSD-3-Clause, licence shipped beside it in `LICENSE.headscale`).
  `scripts/fetch-headscale.sh` downloads exactly that release and refuses any
  binary whose sha256 differs; `rhydesk-meshd verify <binary>` re-checks the
  hash at runtime, and the owner refuses to start a binary that is not the
  pinned release (`service.rs`: a tampered binary is refused before the
  process spawns).
- **Members**: each runs a Tailscale client that enrolls against the owner PC.
  The rhYdesk package carries the client built in (`libtailscale`, 25,696,080
  bytes for x86_64-linux; `tailscale.dll`, 21,685,760 bytes for Windows): the
  host daemon joins in-process with `rhydesk mesh join <server> <key>`, and a
  machine without rhYdesk can still run `tailscale up` by hand.
- **Policy**: a default-deny ACL generated from the rhYdesk directory, and
  **no public DERP**: the generated configuration enables the embedded DERP
  server on the owner PC only (loopback STUN, its key inside the data
  directory, one local region) and lists no external DERP map, so the only
  region a client ever sees is the owner's own.

## Owner setup

    bash scripts/fetch-headscale.sh            # download + verify the pinned binary
    rhydesk-meshd verify target/headscale/headscale_0.29.8_linux_amd64
    rhydesk-meshd check --binary target/headscale/headscale_0.29.8_linux_amd64 \
        --data-dir /var/lib/rhydesk-mesh \
        --server-url https://owner.example:8443 \
        --directory ~/.local/share/rhydesk
    rhydesk-meshd owner \
        --binary target/headscale/headscale_0.29.8_linux_amd64 \
        --data-dir /var/lib/rhydesk-mesh \
        --server-url https://owner.example:8443 \
        --directory ~/.local/share/rhydesk

`check` lists every missing prerequisite with its fix - the pinned binary, the
loopback owner's TLS material, the enroll URL, the rhYdesk directory - and
`owner` runs the same checks before it writes anything, so a fresh install
fails with the command that resolves it instead of a raw headscale error
(issue #30). The data directory is not one of them: the owner setup creates the
directory it writes its configuration into, so a fresh install names nothing
there. The Linux package ships `rhydesk-meshd` and the
boot script `/usr/share/rhydesk/init.d/headscale` (copy it to `/etc/init.d` to use it); the owner stays off until you run it.

**Creating a new mesh** is the owner setup above on your own PC. **Joining an
existing mesh** needs no setup on the joining machine: take the owner's server
URL and a single-use preauth key (`rhydesk-meshd invite-member` on the owner, or
the phone share QR) and run `tailscale up --login-server <url> --authkey <key>`
on it, then add the desk-port route ([Enrollment](#enrollment) below).

`owner` verifies the binary, writes `config.yaml` (loopback listen, SQLite,
policy and TLS paths inside the data directory, embedded DERP on the owner only
with loopback STUN), `policy.hujson` (below) and `mesh.json`, then runs
`headscale serve` and stays beside it. The owner needs TLS
material in the data directory (`cert.pem`, `key.pem`, `noise.key`) — a
certificate whose names cover the `server_url` — and members must trust its
CA.

The owner process works the policy out again every second and has Headscale
reload it when it changed, so grants, revocations and pairing windows need no
command. SIGTERM, SIGINT and SIGHUP are passed on to the server, and on Linux
the server stops when the owner process dies. On Windows the policy is written
only when the owner starts.

## The policy: default-deny, generated from the directory

Every **live** grant in `access.json` (not revoked, not expired — judged with
the same check the daemon runs) becomes exactly one ACL rule: the granted
controller may reach the granting host on the daemon's desk port, TCP only:

    {"action": "accept", "proto": "tcp",
     "src": ["dev-<subject device id>@"],
     "dst": ["dev-<issuer device id>@:21001"]}

A directory without live grants yields an empty rule set — the `"acls"`
section is always present, and Headscale reads an empty one as deny-all. The
policy can never fall back to allow-all through a missing section
(`policy.rs`: default-deny by construction). Mesh usernames are
`dev-` plus the device ID in lower-case base32, which always passes
Headscale's username rules.

Two records beside the grants add rules (`pairing.rs`, issue #29):

- **A pairing window** (`mesh-pairing/<random>.json`). A first pairing happens
  before any grant exists and on a temporary port, so joining the mesh alone
  would only lead to a timeout. While a share with a phone invite runs, that
  one phone may reach that one listener; while a phone link runs, the phones
  already on the mesh may. A window ends when it is closed or used, when its
  process ends (on Linux) and at the latest 15 minutes after its last renewal.
  It authorizes no control: the invitation, the phrase and the approval on the
  host still decide.
- **A phone binding** (`mesh-phones/<phone user>.json`). A phone joins as
  `phone-<random>`, not under its device ID. When the approved claim came from
  that phone's own mesh address, the binding gives it the rule its grant earns,
  for as long as the grant lives.

`crates/rhydesk-tsnet/tests/pairing_policy.rs` proves this with the pinned
Headscale, three mesh nodes and the policy above, without a test rule. It does
not cover a real phone on another network.

## Enrollment

The owner creates one user and one preauth key per member (the headscale CLI
talks to the running server over its unix socket):

    headscale -c /var/lib/rhydesk-mesh/config.yaml users create dev-<device-id>
    headscale -c /var/lib/rhydesk-mesh/config.yaml preauthkeys create \
        --user <user id> --expiration 24h

On each member with rhYdesk installed, the built-in client joins in-process:

    rhydesk mesh join https://owner.example:8443 <key>

The daemon comes up on its stored server after that first join, and sessions
the member dials arrive on the same hub as the LAN ones. On a machine without
rhYdesk, the system client does the same job:

    tailscale up --login-server https://owner.example:8443 --authkey <key>

The member's mesh address is then its tailnet IP; the rhYdesk route to the
peer's desk port is a manual route like any other:

    rhydesk route add studio 100.64.0.5:21001

`connect` tries the remembered and manual routes in order, so the session runs
over the mesh exactly when the mesh route is first and works — the connect
line names the route it used.

## A phone joins from the host's share QR (task rd58c)

The host's "Share this computer" window can let a phone join the owner's mesh
without typing anything: the owner flips **"Let a phone join my mesh"** and
the QR then carries the owner's Headscale login server and a single-use
preauth key. Only the mesh owner can honour the consent — on any other
machine the share window fails with the CLI's plain reason and nothing is
sent anywhere (`rhydesk share --mesh-invite`; the owner pointer
`mesh-owner.json` in the rhYdesk directory names the pinned binary and its
configuration, written by the owner setup).

The invite is a tagged mesh user and a key that expires on its own, both made
through the pinned headscale CLI, never the database:

    headscale ... users create phone-<random>
    headscale ... preauthkeys create --user <id> --expiration 15m

Single-use and fifteen minutes long, so an abandoned QR never stays open
(`crates/rhydesk-mesh/src/phone.rs`: `PHONE_INVITE_KEY_EXPIRY`). The QR is
the invite envelope at version 3: the mesh section — the login server URL and
the key — follows the invitation bytes and the whole payload stays within the
QR's limit even at its worst size (`crates/rhydesk-invite`). The phone joins
like any member:

    tailscale up --login-server <the owner's URL> --authkey <the key from the QR>

The share window also manages what it issued: the pending invite shows with a
**Cancel** that expires its key now, closing the fifteen-minute window early,
and every phone already on the mesh shows with a **Revoke** that expires its
node. The preauth key itself never appears in the share state, the logs or
the bridge — only its id — and the joined list is read back through the CLI
(`crates/rhydesk-ffi`: `list_mesh_phones`, `cancel_mesh_invite`,
`revoke_mesh_phone`).

## The mesh never authorizes control

Mesh membership is transport only. A device that joined the owner's Headscale
and passes the policy still gets **refused at hello** by the host daemon
without an rhYdesk grant — the WireGuard path proves nothing about
authorization (`rhydesk-daemon` hub test `a_mesh_peer_without_a_grant_is_refused_at_hello`).
Consent, grant, revocation and expiry behave exactly as on any network:
revoking a grant ends the live session even though the mesh path stays up.

## No public DERP: the owner's DERP helps, the path stays direct

The only DERP region is the owner PC's own embedded server (loopback STUN, the
owner's TLS and key) — never a third party. It exists to help two members
negotiate a direct path, not to relay for them: rhYdesk never falls back to a
relay silently ([DESIGN.md](DESIGN.md); [REMOTE.md](REMOTE.md), "Double
NAT"). So the mesh needs a connectivity proof, not just a config assertion:
`scripts/vm/mesh-gate.sh` boots two member VMs against the owner Headscale and
proves

- `tailscale ping` between the members reports a **direct** path (the peer's
  LAN endpoint, no DERP),
- the packet capture shows WireGuard UDP between the members and **no traffic
  to any public DERP or third-party host** (no DNS, no IPv6, no non-peer IPs),
- a rhYdesk session runs over the mesh route and streams frames,
- the default-deny policy holds: the members' SSH port over the mesh is
  refused while the desk port is allowed.

Evidence lands in `build/mesh-gate/<date>/`.