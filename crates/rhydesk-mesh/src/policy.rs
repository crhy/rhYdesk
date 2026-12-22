//! The default-deny ACL policy, generated from the rhYdesk directory.
//!
//! Every live grant in `access.json` becomes exactly one Headscale ACL rule:
//! the granted controller (the grant's subject) may reach the granting host
//! (the grant's issuer) on the daemon's desk port, and nothing else. A
//! directory without live grants yields an empty rule set, which Headscale
//! reads as deny-all - the policy is default-deny by construction, never by
//! a missing section.
//!
//! Two records beside the grants add rules ([`crate::pairing`]): an open
//! pairing window admits its phone to one temporary listener port, and a phone
//! bound to a granted device gets that grant's rule under its own mesh name.
//!
//! The rule is transport permission only: joining the mesh and passing this
//! policy authorizes no rhYdesk control. The session still needs the grant
//! the host daemon checks at hello, and revoking the grant ends the session
//! even though the mesh path stays up.

use std::path::Path;
use std::sync::Arc;

use rhydesk_directory::{Access, Clock, Grant, SystemClock};
use rhydesk_identity::DeviceId;

use crate::pairing::{phone_bindings, window_rules, PhoneBinding};
use crate::MeshError;

/// The daemon's desk port: the only port a grant opens. Mirrors
/// `rhydesk_daemon::DEFAULT_PORT` (sessions dial 21001).
pub const DESK_PORT: u16 = 21001;

/// One allow rule: the mesh user `src_user` may reach `dst_user` on
/// `port`, TCP only. Usernames are headscale usernames (no "@").
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MeshRule {
    pub src_user: String,
    pub dst_user: String,
    pub port: u16,
}

/// The mesh username of a device: `dev-` plus the device ID in lower-case
/// base32. Headscale validates usernames (two characters or more, starting
/// with a letter, letters, digits, hyphens, dots and underscores, at most one
/// "@" in a policy alias), and this form always passes.
pub fn mesh_username(device_id: &DeviceId) -> String {
    format!("dev-{}", device_id.to_string().to_lowercase())
}

/// The policy file for one directory, judged on the system clock: every live
/// grant (not revoked, not expired) becomes one rule. Read with the same live
/// check the daemon runs, so the policy never admits a revoked or expired
/// grant.
pub fn policy_for_directory(directory: &Path) -> Result<String, MeshError> {
    policy_for_directory_with_clock(directory, Arc::new(SystemClock))
}

/// The policy file for one directory, judged on an injected clock (tests
/// never sleep).
pub fn policy_for_directory_with_clock(
    directory: &Path,
    clock: Arc<dyn Clock>,
) -> Result<String, MeshError> {
    let access = Access::open_with(directory, clock.clone())?;
    let phones = phone_bindings(directory)?;
    let mut rules = access
        .list()
        .iter()
        .filter(|grant| access.authorize(&grant.subject()).is_ok())
        .flat_map(|grant| rules_for_grant(grant, &phones))
        .collect::<Vec<_>>();
    rules.extend(window_rules(directory, clock.now_unix_secs())?);
    Ok(render_policy(&rules))
}

/// What one grant opens: its subject reaches the issuer on the desk port,
/// under its device name and under every phone name bound to that device.
fn rules_for_grant(grant: &Grant, phones: &[PhoneBinding]) -> Vec<MeshRule> {
    let subject = mesh_username(&grant.subject());
    let bound = phones
        .iter()
        .filter(|binding| binding.device == subject)
        .map(|binding| binding.phone.clone());
    std::iter::once(subject.clone())
        .chain(bound)
        .map(|src_user| MeshRule {
            src_user,
            dst_user: mesh_username(&grant.issuer()),
            port: DESK_PORT,
        })
        .collect()
}

/// Render the policy file. The `"acls"` section is always present - an empty
/// array is Headscale's deny-all - so the file can never fall back to the
/// allow-all default a missing section would produce.
pub fn render_policy(rules: &[MeshRule]) -> String {
    let entries = rules
        .iter()
        .map(|rule| {
            format!(
                "    {{\n      \"action\": \"accept\",\n      \"proto\": \"tcp\",\n      \"src\": [\"{}@\"],\n      \"dst\": [\"{}@:{}\"]\n    }}",
                rule.src_user, rule.dst_user, rule.port
            )
        })
        .collect::<Vec<_>>();
    format!("{{\n  \"acls\": [{}\n  ]\n}}\n", entries.join(",\n"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rhydesk_directory::{FixedClock, GrantStore, ScopeFlag, ScopeFlags};
    use rhydesk_identity::DeviceId;

    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mesh-policy-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn device(seed: u8) -> DeviceId {
        DeviceId::from_public_key(&[seed; 32])
    }

    fn view_and_control() -> ScopeFlags {
        ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control])
    }

    #[test]
    fn the_policy_is_default_deny_when_no_grant_exists() {
        let dir = temp_dir("empty");
        let policy = policy_for_directory(&dir).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&policy).unwrap();
        assert_eq!(
            parsed["acls"].as_array().map(|rules| rules.len()),
            Some(0),
            "an empty directory must yield deny-all, got {policy}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_live_grant_becomes_one_allow_rule_to_the_desk_port() {
        let dir = temp_dir("one-grant");
        GrantStore::open(&dir)
            .unwrap()
            .issue(device(2), device(1), "controller", view_and_control(), None)
            .unwrap();
        let policy = policy_for_directory(&dir).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&policy).unwrap();
        let rules = parsed["acls"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["action"], serde_json::json!("accept"));
        assert_eq!(rules[0]["proto"], serde_json::json!("tcp"));
        assert_eq!(
            rules[0]["src"],
            serde_json::json!([format!("{}@", mesh_username(&device(1)))]),
            "the granted controller is the source"
        );
        assert_eq!(
            rules[0]["dst"],
            serde_json::json!([format!("{}@:{}", mesh_username(&device(2)), DESK_PORT)]),
            "the granting host on the desk port is the only destination"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn revoked_and_expired_grants_produce_no_rule() {
        let dir = temp_dir("stale-grants");
        let store = GrantStore::open(&dir).unwrap();
        store
            .issue(device(2), device(1), "a", view_and_control(), None)
            .unwrap();
        store
            .issue(device(3), device(4), "b", view_and_control(), Some(1_000))
            .unwrap();
        store.revoke(&device(1)).unwrap();
        let policy =
            policy_for_directory_with_clock(&dir, Arc::new(FixedClock::new(2_000))).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&policy).unwrap();
        assert_eq!(
            parsed["acls"].as_array().map(|rules| rules.len()),
            Some(0),
            "a revoked or expired grant must not appear in the policy"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mesh_usernames_are_valid_headscale_usernames() {
        for seed in [0u8, 1, 7, 255] {
            let name = mesh_username(&device(seed));
            assert!(name.len() >= 2, "username too short: {name}");
            assert!(
                name.chars().next().unwrap().is_ascii_alphabetic(),
                "username must start with a letter: {name}"
            );
            assert!(
                name.chars().all(|c| c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || c == '-'
                    || c == '.'
                    || c == '_'),
                "username has a character headscale rejects: {name}"
            );
            assert_eq!(
                name.matches('@').count(),
                0,
                "the bare username carries no @"
            );
            assert_eq!(
                format!("{name}@").matches('@').count(),
                1,
                "the policy alias carries exactly one @"
            );
        }
    }

    #[test]
    fn the_policy_file_is_valid_json() {
        let policy = render_policy(&[MeshRule {
            src_user: mesh_username(&device(1)),
            dst_user: mesh_username(&device(2)),
            port: DESK_PORT,
        }]);
        assert!(serde_json::from_str::<serde_json::Value>(&policy).is_ok());
    }
}
