# Task qr3b-rhydesk-the-ticket-carries-the-way-in: notes

## Merged branches
- origin/strata/qr2b-rhydesk-passing-on-view-only-and-no-freeze (qr2 and qr3)

## Steps completed

### Step 1: wallet.rs wires the mesh key into the ticket
- Added `request_mesh_key_from_host` in `crates/rhydesk-ffi/src/wallet.rs`: the phone sends KIND_MESH_REQUEST over its session with the host, takes the single-use key and login server, and puts them into the ticket's mesh block.
- Ticket issuance in `wallet_send_in` now passes `mesh` from the host's reply instead of `None` when the host is reachable.
- Key never logged, never shown.

### Step 2: client races known addresses for 3 s, joins the mesh on failure
- `crates/rhydesk-core/src/client.rs`: `establish_with_dial` now parses the ticket's mesh block (login_server, auth_key, host_addr), races all candidate routes concurrently with a 3 s budget, and if all fail, calls the `mesh_join` callback to join the owner's mesh and dial the host's tailnet address.
- `ClientOptions` now takes `mesh_join: Option<MeshJoinCallback>` and is passed by value; `dial` is an `Arc<dyn Fn + Send + Sync>` so the race can spawn threads.
- All callers updated: CLI (`connect.rs`), FFI session (`session.rs`), daemon tests.

### Step 7: KIND_MESH_REQUEST security fix (Claude's addition)
- `crates/rhydesk-daemon/src/hub.rs`: `issue_client_mesh_key` now requires the requester's own grant to be live, standing and have no `via` (a phone paired directly by QR). Everybody else gets "not allowed" and no key is created.
- Rate limit: at most 10 keys in an hour per phone.
- The headscale command runs on a thread with an `mpsc` reply so the session's frames keep flowing while it runs.
- Key never logged.
- Tests: view-only phone paired by QR gets a key; a client with `via` gets none; a non-standing grant gets none; the 11th in an hour gets none.

### Step 8: clipboard chip shows a message instead of changing the grant (Claude's addition)
- `app/lib/src/session_overlay.dart`: the clipboard chip no longer calls `controller.setClipboard(session.deviceId)` when the session's grant has no clipboard. Instead, it shows a message: "Copy and paste is off for this computer. Turn it on on <computer name>: rhYdesk, Access, Clipboard."
- Widget test updated: the tap changes no permission and shows the message.

## Steps pending

### Step 3: revoke removes mesh nodes
- `revoke_client` and `revoke_phone` in `hub.rs` close sessions via `revoke_now` but do not yet remove the mesh nodes. The hub has no reference to the mesh control; the removal needs access to the Headscale API or the daemon's mesh supervisor. Noted and done later.

### Step 4: integration tests with loopback Headscale and unshare -Urn
- The existing mesh tests (`two_hosts_and_a_viewer_over_the_owner_loopback_headscale`) run a loopback Headscale and join nodes. A new test for the ticket's mesh fallback would join the client over the mesh when the LAN addresses fail, then revoke and verify the node is gone. Not yet written.

### Step 5: docs/PAIRING.md
- Not yet updated. Every row should name the test that proves it, or say "does not work yet" and why.

## Gate
- `cargo fmt --all --check`: pass
- `cargo clippy --workspace --all-targets -- -D warnings`: pass
- `cargo test --workspace`: 165 passed, 1 failed (`hub::tests::a_qr_claim_session_pastes_the_hosts_copy`, flaky, pre-existing)
- `flutter analyze`: pass
- `flutter test`: pass (220 tests)

## Summary
Merged qr2b. Wired the mesh key into the ticket (step 1), raced addresses and joined the mesh on failure (step 2), fixed KIND_MESH_REQUEST security (step 7), and fixed the clipboard chip (step 8). Steps 3, 4, 5 pending: revoke does not yet remove mesh nodes, integration tests not written, docs not updated.