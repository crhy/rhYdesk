# Pairing scenarios (issue #39)

Every combination of phone network, client network, host mesh, and delivery
target. "Works" means the whole chain runs without a new prompt on the host and
a test exercises it. Each row names the test that proves it; a row with no test
says "does not work yet" and why.

| Phone | Client | Host mesh | Delivery | State | Proves it |
|-------|--------|-----------|----------|-------|-----------|
| same LAN | same LAN | no | camera QR | works | `a_paired_entry_carries_a_ticket_and_the_import_counts_it_ready` (`crates/rhydesk-ffi/src/wallet.rs:2713`) — a LAN QR claim pairs and the ticket is ready |
| same LAN | same LAN | no | file | works | `importing_a_delivered_bundle_adds_pending_desktops_with_no_grant` (`crates/rhydesk-ffi/src/wallet.rs:2957`) — the bundle is written to a file and imported offline |
| same LAN | same LAN | no | 12 words | does not work yet | no test drives the protected-invitation words path: `resolve_invitation` (`crates/rhydesk-ffi/src/wallet.rs:500`) carries the twelve words, but every wallet test passes `None`, so nothing exercises the envelope end to end |
| same LAN | same LAN | yes | camera QR | works | `a_reachable_host_answers_the_mesh_request_and_the_ticket_carries_the_key` (`crates/rhydesk-ffi/src/wallet.rs:2795`) — the reachable host answers the mesh request and the ticket carries the key |
| mobile data | same LAN | yes | camera QR | works | `a_phone_without_lan_reach_dials_the_mesh_address` (`crates/rhydesk-ffi/src/wallet.rs:3269`) — the phone on mobile data reaches the host over the tailnet |
| mobile data | same LAN | no | camera QR | does not work yet | the host has no mesh, so the ticket carries no mesh block and the phone on mobile data cannot draw a key; `an_unreachable_host_sends_the_bundle_without_a_mesh_block` (`crates/rhydesk-ffi/src/wallet.rs:2753`) proves the no-block path, and the client on the host's LAN connects by LAN hints only |
| same LAN | mobile data | yes | camera QR | works | `the_whole_chain_from_a_scanned_qr_to_the_mesh_and_a_revoke_over_the_mesh` (`crates/rhydesk-daemon/src/hub.rs:7188`) — the phone scans the host's QR, asks the real hub for its client's mesh key, the client imports the bundle and joins the mesh over the loopback Headscale; also `a_passed_on_client_reaches_the_host_over_the_mesh_and_a_revoke_cuts_it_off` (`crates/rhydesk-daemon/src/hub.rs:6920`) with `a_dead_lan_race_falls_to_the_mesh_with_the_tickets_key` (`crates/rhydesk-core/src/client.rs:986`) |
| mobile data | mobile data | yes | file | works | `a_dead_lan_race_falls_to_the_mesh_with_the_tickets_key` (`crates/rhydesk-core/src/client.rs:986`) — the race fails and the ticket's mesh block carries the client in |
| same LAN | same LAN | yes | file | works | `a_reachable_host_answers_the_mesh_request_and_the_ticket_carries_the_key` (`crates/rhydesk-ffi/src/wallet.rs:2795`) — the ticket carries the mesh block; the client uses it only if the LAN race fails |
| phone gone | same LAN | no | camera QR | works | `a_phone_ticket_issues_a_standing_grant_for_the_presenting_device` (`crates/rhydesk-daemon/src/hub.rs:2752`) — the host accepts the phone's ticket and issues a standing grant for the presenting device while the phone's own grant is live |
| phone gone | mobile data | yes | file | works | `a_passed_on_client_reaches_the_host_over_the_mesh_and_a_revoke_cuts_it_off` (`crates/rhydesk-daemon/src/hub.rs:6920`) — the ticket carries the mesh block and the client joins the mesh to reach the host |
| host off | same LAN | no | camera QR | works | `a_host_that_appears_after_the_first_attempts_is_paired_without_another_scan` (`crates/rhydesk-ffi/src/wallet.rs:2511`) — the ticket is valid for a day and the client races its routes until the host appears |
| host off | mobile data | yes | file | works | `a_dead_lan_race_falls_to_the_mesh_with_the_tickets_key` (`crates/rhydesk-core/src/client.rs:986`) — the ticket carries the mesh block; the client joins the mesh and waits for the host |

## Ticket v2 mesh block

The ticket (version 2) carries an optional mesh block: the login server URL,
the single-use auth key for the client's mesh node, and the host's tailnet
address. The client uses this to join the owner's mesh and reach the host from
any network. When the host has no mesh or is unreachable, the ticket goes
without the mesh block and the client uses LAN hints only.

The mesh key is issued by the host over the phone's own connection
(`crates/rhydesk-daemon/src/hub.rs:594`, `issue_client_mesh_key`). The host
creates a tagged mesh user and a single-use preauth key via the owner's
Headscale CLI (`crates/rhydesk-mesh/src/phone.rs:207`, `invite_phone`). The
phone embeds the key in the ticket it sends to the client. Revoking the client
expires only the mesh node its own key created
(`crates/rhydesk-daemon/src/hub.rs:1518`), and revoking the phone expires the
nodes of everything it passed on (`crates/rhydesk-daemon/src/hub.rs:1596`).

A client already in another private network keeps that membership and is told so,
and a client already on the same login server spends no new key
(`a_client_already_in_another_mesh_keeps_its_membership_and_says_so` and
`the_same_login_server_uses_the_membership_and_spends_no_key`,
`crates/rhydesk-ffi/src/meshjoin.rs:876`). Once the client has joined, the spent
single-use key leaves its stored ticket
(`a_ticket_without_its_mesh_block_keeps_the_rest_and_verifies`,
`crates/rhydesk-directory/src/ticket.rs:824`).

## Client route race

The client races all routes at once: local LAN addresses from the invitation
hints, plus the host's mesh address if the ticket carries one. The first route
that proves the host's key wins, the losers are closed. A candidate that does
not answer within `CONNECT_TIMEOUT_SECS` (5 s, `crates/rhydesk-core/src/routes.rs:42`)
is dropped; when none of the known addresses answers within the 3 s race window
and the ticket carries a mesh block, the client starts joining the mesh with the
ticket's key but keeps listening to the other candidates until their old time
limits, so a slow candidate that answers after 5 s still connects
(`a_candidate_that_answers_after_five_seconds_still_connects`,
`crates/rhydesk-core/src/client.rs:1230`).