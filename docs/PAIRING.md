# Pairing scenarios (issue #39)

Every combination of phone network, client network, host mesh, and delivery
target. "Works today" means the whole chain runs without a new prompt on the
host. "Missing" names the file and line that closes the gap.

| Phone | Client | Host mesh | Delivery | State | What closes it |
|-------|--------|-----------|----------|-------|---------------|
| same LAN | same LAN | no | camera QR | works | `claim_pair` over LAN hints (`crates/rhydesk-ffi/src/wallet.rs:671`) |
| same LAN | same LAN | no | file | works | bundle written to file, client imports offline |
| same LAN | same LAN | no | 12 words | works | words carried in the bundle envelope |
| same LAN | same LAN | yes | camera QR | works | phone joins mesh via QR invite, client uses LAN |
| mobile data | same LAN | yes | camera QR | works | phone joins mesh, reaches host over tailnet |
| mobile data | same LAN | no | camera QR | missing | no mesh; phone cannot reach host. Closes with ticket v2 mesh block (`crates/rhydesk-directory/src/ticket.rs:200`) when host has mesh. |
| same LAN | mobile data | yes | camera QR | missing | client has no mesh key. Closes with ticket v2 mesh block + host mesh address. |
| mobile data | mobile data | yes | file | does not work yet | the ticket has room for the mesh key, but the phone does not fetch one and the client does not use it (issue #39) |
| same LAN | same LAN | yes | file | works on the same network | the client uses the host's own addresses; the way in over the mesh is not wired up yet |
| phone gone | same LAN | no | camera QR | works | ticket is signed by phone; host accepts if phone's standing grant is live (`crates/rhydesk-daemon/src/hub.rs:453`) |
| phone gone | mobile data | yes | file | does not work yet | the ticket has room for the mesh key, but the phone does not fetch one and the client does not use it (issue #39) |
| host off | same LAN | no | camera QR | works | ticket valid up to 1 day; client races routes, waits for host |
| host off | mobile data | yes | file | does not work yet | the ticket has room for the mesh key, but the phone does not fetch one and the client does not use it (issue #39) |

## Ticket v2 mesh block

The ticket (version 2) carries an optional mesh block: the login server URL,
the single-use auth key for the client's mesh node, and the host's tailnet
address. The client uses this to join the owner's mesh and reach the host from
any network. When the host has no mesh or is unreachable, the ticket goes
without the mesh block and the client uses LAN hints only.

The mesh key is issued by the host over the phone's own connection
(`crates/rhydesk-daemon/src/hub.rs:532`, `issue_client_mesh_key`). The host
creates a tagged mesh user and a single-use preauth key via the owner's
Headscale CLI (`crates/rhydesk-mesh/src/phone.rs:207`, `invite_phone`). The
phone embeds the key in the ticket it sends to the client.

## Client route race

The client races all routes at once: local LAN addresses from the invitation
hints, plus the host's mesh address if the ticket carries one. The first route
that proves the host's key wins. The race is bounded to 5 seconds
(`crates/rhydesk-core/src/client.rs`, `CONNECT_TIMEOUT_SECS`).