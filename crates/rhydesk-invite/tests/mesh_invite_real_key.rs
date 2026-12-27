//! Issue #26 (blocked by #27): the owner's Headscale hands out 88-byte
//! `tskey-auth-` preauth keys, and the phone needs one inside a version-3
//! mesh invite to join the owner's Headscale - the headscale address the
//! Android app was missing. A real-size key must issue, round-trip and stay
//! within the bounded envelope, so the ceiling cannot regress below what
//! Headscale actually issues.

use rhydesk_identity::Identity;
use rhydesk_invite::{
    canonical_bytes, parse_signed, signed_bytes, InvitationBook, IssueSpec, MeshInvite, Mode,
    MonotonicClock, Permissions, BINARY_INVITE_VERSION, MAX_INPUT_BYTES, STATIC_KEY_LEN,
};

#[test]
fn a_real_size_headscale_auth_key_rides_in_a_mesh_invite() {
    // `tskey-auth-` (11 bytes) plus 77 characters: the 88-byte key Headscale
    // v0.29 issues, which broke the join until the ceiling was raised (#27).
    let key = format!("tskey-auth-{}", "k3hj4xr".repeat(11));
    assert_eq!(key.len(), 88, "the test key must be a real Headscale size");

    let identity = Identity::generate();
    let book = InvitationBook::new();
    let invitation = book
        .issue(
            &identity,
            &[0x44; STATIC_KEY_LEN],
            &MonotonicClock::new(),
            &IssueSpec {
                mode: Mode::Quick,
                display_name: "Studio PC".to_string(),
                hints: Vec::new(),
                expires_in_secs: 300,
                permissions: Permissions::VIEW,
                mesh_invite: Some(MeshInvite::new(
                    "https://mesh.example.org:443".to_string(),
                    key.clone(),
                )),
            },
        )
        .expect("an 88-byte Headscale key must issue inside a version-4 invite");

    assert_eq!(invitation.version(), BINARY_INVITE_VERSION);

    // The signed envelope a phone scans parses back with the key intact.
    let parsed = parse_signed(&signed_bytes(&invitation, &identity))
        .expect("the signed mesh invite must parse");
    assert_eq!(parsed.mesh_invite().unwrap().auth_key(), key);
    assert_eq!(
        parsed.mesh_invite().unwrap().login_server(),
        "https://mesh.example.org:443"
    );

    // Both the canonical form and the signed envelope stay within the bound.
    assert!(canonical_bytes(&invitation).len() + 64 <= MAX_INPUT_BYTES);
    assert!(signed_bytes(&invitation, &identity).len() <= MAX_INPUT_BYTES);
}
