//! The local commands: `init`, `list`, `access`, `revoke` and `route`. These
//! never touch the network; they read and write the directory files under the
//! data dir.

use std::io::Write;
use std::path::Path;

use rhydesk_directory::{parse_route, Access, Computers, GrantStore, TicketEpoch};
use rhydesk_identity::{DeviceId, Identity, Vault, VaultError};
use rhydesk_transport::StaticKeys;

use crate::CliError;

/// Run `rhydesk init`: create the install identity if there is none, else note
/// the one that already exists.
pub fn run_init(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    let vault = Vault::new(data_dir);
    match vault.load() {
        Ok((identity, _static_secret)) => {
            writeln!(out, "identity exists: {}", identity.device_id())?;
            writeln!(
                out,
                "fingerprint: {}",
                identity.device_id().short_fingerprint()
            )?;
        }
        Err(VaultError::Missing) => {
            let identity = Identity::generate();
            let keys = StaticKeys::generate();
            vault.save(&identity, keys.secret())?;
            writeln!(out, "initialized {}", identity.device_id())?;
            writeln!(
                out,
                "fingerprint: {}",
                identity.device_id().short_fingerprint()
            )?;
        }
        Err(error) => return Err(error.into()),
    }
    out.flush()?;
    Ok(())
}

/// Run `rhydesk list`: show the outgoing computer list.
pub fn run_list(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    let computers = Computers::open(data_dir)?;
    let records = computers.list();
    if records.is_empty() {
        writeln!(out, "no computers paired yet")?;
    } else {
        for record in &records {
            let display = computers.display_name(record);
            let routes = if record.routes().is_empty() {
                "-".to_string()
            } else {
                record.routes().join(", ")
            };
            let last = match record.last_authenticated() {
                Some(secs) => secs.to_string(),
                None => "never".to_string(),
            };
            writeln!(
                out,
                "{display} | {} | {} | routes: {routes} | last authenticated: {last}",
                record.device_id(),
                record.platform()
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Run `rhydesk access`: show the inbound grants.
pub fn run_access(data_dir: &Path, out: &mut impl Write) -> Result<(), CliError> {
    let access = Access::open(data_dir)?;
    let grants = access.list();
    if grants.is_empty() {
        writeln!(out, "no inbound grants")?;
    } else {
        for grant in &grants {
            let now = unix_now();
            let state = if grant.is_revoked() {
                "revoked".to_string()
            } else if grant.is_unattended_at(now) {
                let days = grant.unattended_until().unwrap_or(now).saturating_sub(now) / 86_400;
                format!("active, unattended for {days} more days")
            } else {
                "active".to_string()
            };
            writeln!(
                out,
                "{} | {} | {state} | scope: {}",
                grant.subject_name(),
                grant.subject(),
                crate::scope_names(grant.scope()).join(", ")
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Run `rhydesk revoke <device-id>`: revoke a device's inbound grant now, after
/// describing exactly what changes. The write goes through [`GrantStore`], the
/// single writer: a list that changed under this command is refused, never
/// overwritten. A phone that passed grants on is offered "this phone and
/// everything it passed on" (issue #39): accepting revokes the phone, every
/// grant it passed on, and raises its ticket epoch so its unused tickets stay
/// void. `confirm` is the owner's answer to the printed question.
pub fn run_revoke(
    data_dir: &Path,
    device_id: &DeviceId,
    confirm: &mut dyn FnMut(&str) -> std::io::Result<String>,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let access = Access::open(data_dir)?;
    let plan = access.revoke_plan(device_id);
    if plan.is_empty() {
        writeln!(out, "no active grant for {device_id}")?;
        out.flush()?;
        return Ok(());
    }
    writeln!(out, "{}", plan.describe())?;

    // Issue #39: a phone that passed grants on can be revoked together with
    // everything it passed on. Its unused tickets go stale with it, so a phone
    // paired again cannot reuse them.
    let passed: Vec<_> = access
        .list()
        .into_iter()
        .filter(|grant| grant.via() == Some(*device_id) && !grant.is_revoked())
        .collect();
    if !passed.is_empty() {
        let question = format!(
            "Revoke {} and everything it passed on ({} devices)?\nNobody else is touched. Type yes: ",
            access
                .get(device_id)
                .map(|grant| grant.subject_name())
                .unwrap_or("this phone"),
            passed.len()
        );
        if confirm(&question)?.trim() == "yes" {
            let store = GrantStore::open(data_dir)?;
            let (closed, _) = store.revoke_phone(device_id)?;
            TicketEpoch::open(data_dir)
                .map_err(|error| CliError::Protocol(error.to_string()))?
                .set(device_id, unix_now())
                .map_err(|error| CliError::Protocol(error.to_string()))?;
            writeln!(
                out,
                "revoked {device_id} and everything it passed on ({} devices)",
                closed.len()
            )?;
            out.flush()?;
            return Ok(());
        }
    }

    let store = GrantStore::open(data_dir)?;
    let (closed, _) = store.revoke(device_id)?;
    if closed.is_empty() {
        writeln!(out, "already revoked")?;
    } else {
        writeln!(out, "revoked {device_id}")?;
    }
    out.flush()?;
    Ok(())
}

/// What `rhydesk unattended` should do for one device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnattendedChange {
    /// Serve the device without the consent prompt for this many days.
    AllowForDays(u64),
    /// Ask again for every session.
    Off,
}

/// Longest unattended window the CLI accepts, in days. The window is the
/// explicit expiry choice of design 06; it is never open-ended.
pub const MAX_UNATTENDED_DAYS: u64 = 366;

/// Run `rhydesk unattended <device-id> --days N | --off` on the host: approve
/// or withdraw unattended access for one controller (design 06: a separate
/// local confirmation per controller with an explicit expiry). `confirm` is
/// the owner's answer to the printed question; anything but `yes` changes
/// nothing. An approval made while a remote session is live is withdrawn by
/// the daemon, so a remote controller can never approve itself.
pub fn run_unattended(
    data_dir: &Path,
    device_id: &DeviceId,
    change: UnattendedChange,
    confirm: &mut dyn FnMut(&str) -> std::io::Result<String>,
    now: u64,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let access = Access::open(data_dir)?;
    let Some(grant) = access.get(device_id).cloned() else {
        return Err(CliError::Argument(format!("no grant for {device_id}")));
    };
    let store = GrantStore::open(data_dir)?;
    match change {
        UnattendedChange::Off => {
            store.set_unattended(device_id, None, now)?;
            writeln!(
                out,
                "{} ({device_id}) will be asked for every session again",
                grant.subject_name()
            )?;
        }
        UnattendedChange::AllowForDays(days) => {
            if days == 0 || days > MAX_UNATTENDED_DAYS {
                return Err(CliError::Argument(format!(
                    "--days must be between 1 and {MAX_UNATTENDED_DAYS}"
                )));
            }
            let question = format!(
                "Allow {} ({}, fingerprint {}) to view and control this computer WITHOUT asking, for {days} days?\nNobody here will be asked. Type yes to allow: ",
                grant.subject_name(),
                device_id,
                device_id.short_fingerprint()
            );
            let answer = confirm(&question)?;
            if answer.trim() != "yes" {
                writeln!(out, "not changed")?;
                out.flush()?;
                return Ok(());
            }
            store.set_unattended(device_id, Some(now + days * 86_400), now)?;
            writeln!(
                out,
                "{} may connect unattended for {days} days; `rhydesk unattended {device_id} --off` or `rhydesk revoke {device_id}` ends it",
                grant.subject_name()
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Run `rhydesk route add <name> <endpoint>`: store a manual route for a
/// paired computer (design 04: "user-supplied reachable addresses", task rd17).
/// The route is validated and stored as its normalized form; the next connect
/// tries it after the remembered routes. Adding one the computer already holds
/// is idempotent: the stored form is reported, nothing changes.
pub fn run_route_add(
    data_dir: &Path,
    name: &str,
    endpoint: &str,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let mut computers = Computers::open(data_dir)?;
    let record = crate::connect::select_peer(&computers, name)?;
    let stored = computers.add_manual_route(&record.device_id(), endpoint)?;
    writeln!(
        out,
        "route added for {}: {stored}",
        computers.display_name(&record)
    )?;
    out.flush()?;
    Ok(())
}

/// Run `rhydesk route remove <name> <endpoint>`: forget a manual route. The
/// endpoint is validated, so a typo is refused; a route the computer does not
/// hold is an error naming it, never a silent success.
pub fn run_route_remove(
    data_dir: &Path,
    name: &str,
    endpoint: &str,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let stored = parse_route(endpoint)
        .map_err(|error| CliError::Argument(error.to_string()))?
        .as_stored();
    let mut computers = Computers::open(data_dir)?;
    let record = crate::connect::select_peer(&computers, name)?;
    if !computers.remove_manual_route(&record.device_id(), endpoint)? {
        return Err(CliError::Argument(format!(
            "no such route for {}: {stored}",
            computers.display_name(&record)
        )));
    }
    writeln!(
        out,
        "route removed for {}: {stored}",
        computers.display_name(&record)
    )?;
    out.flush()?;
    Ok(())
}

/// Run `rhydesk route list <name>`: show the computer's manual routes, in the
/// order they are tried.
pub fn run_route_list(data_dir: &Path, name: &str, out: &mut impl Write) -> Result<(), CliError> {
    let computers = Computers::open(data_dir)?;
    let record = crate::connect::select_peer(&computers, name)?;
    let display = computers.display_name(&record);
    let routes = record.manual_routes();
    if routes.is_empty() {
        writeln!(out, "no manual routes for {display}")?;
    } else {
        for route in routes {
            writeln!(out, "{display}: {route}")?;
        }
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_identity;
    use rhydesk_directory::{PeerRecord, Platform};

    #[test]
    fn init_creates_then_recognises_the_identity() {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-cli-init-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut first = Vec::new();
        run_init(&dir, &mut first).unwrap();
        let text = String::from_utf8(first).unwrap();
        assert!(text.contains("initialized"), "{text}");

        let mut second = Vec::new();
        run_init(&dir, &mut second).unwrap();
        let again = String::from_utf8(second).unwrap();
        assert!(again.contains("identity exists"), "{again}");

        // The identity is persisted and loadable.
        let (identity, _static_secret) = load_identity(&dir).unwrap();
        assert!(!identity.device_id().to_string().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_and_access_start_empty() {
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-cli-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut list = Vec::new();
        run_list(&dir, &mut list).unwrap();
        assert!(String::from_utf8(list)
            .unwrap()
            .contains("no computers paired yet"));

        let mut access = Vec::new();
        run_access(&dir, &mut access).unwrap();
        assert!(String::from_utf8(access)
            .unwrap()
            .contains("no inbound grants"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn route_add_list_and_remove_work_on_a_paired_computer() {
        // task rd17: manual routes are stored normalized, listed in order and
        // removed; removing one the computer does not hold is an error.
        let dir = std::env::temp_dir().join(format!(
            "rhydesk-cli-route-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let key = [6u8; 32];
        let mut computers = Computers::open(&dir).unwrap();
        computers
            .add(PeerRecord::new(
                DeviceId::from_public_key(&key),
                key,
                [8u8; 32],
                "Road",
                "Road",
                Platform::Linux,
            ))
            .unwrap();

        let mut out = Vec::new();
        run_route_add(&dir, "Road", "10.5.0.1:21001", &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("route added for Road: 10.5.0.1:21001"));

        // An IPv6 route stores in brackets, normalized to lower case.
        let mut out = Vec::new();
        run_route_add(&dir, "Road", "[FD00::1]:21001", &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("[fd00::1]:21001"));

        let mut out = Vec::new();
        run_route_list(&dir, "Road", &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Road: 10.5.0.1:21001"), "{text}");
        assert!(text.contains("Road: [fd00::1]:21001"), "{text}");

        let mut out = Vec::new();
        run_route_remove(&dir, "Road", "10.5.0.1:21001", &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("route removed for Road: 10.5.0.1:21001"));

        // Removing a route the computer does not hold is an error.
        assert!(matches!(
            run_route_remove(&dir, "Road", "10.5.0.9:21001", &mut Vec::new()),
            Err(CliError::Argument(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revoke_offers_the_phone_and_everything_it_passed_on() {
        // Issue #39 step 3: revoking a phone that passed grants on offers
        // "this phone and everything it passed on". Yes revokes the phone and
        // everything it passed on and raises its ticket epoch; no revokes the
        // phone alone and leaves what it passed on.
        use rhydesk_directory::ScopeFlags;

        let dir = std::env::temp_dir().join(format!(
            "rhydesk-cli-revoke-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let host = DeviceId::from_public_key(&[1u8; 32]);
        let phone = DeviceId::from_public_key(&[2u8; 32]);
        let passed = DeviceId::from_public_key(&[3u8; 32]);

        let seed = |dir: &std::path::Path| {
            let store = GrantStore::open(dir).unwrap();
            store
                .issue_standing(host, phone, "Phone", ScopeFlags::VIEW, None, None)
                .unwrap();
            store
                .issue_standing(
                    host,
                    passed,
                    "Passed laptop",
                    ScopeFlags::VIEW,
                    None,
                    Some(phone),
                )
                .unwrap();
        };
        seed(&dir);

        // Yes: the phone and everything it passed on go, and the epoch rises.
        let mut out = Vec::new();
        let mut answers = vec!["yes".to_string()];
        run_revoke(&dir, &phone, &mut |_: &str| Ok(answers.remove(0)), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("everything it passed on"), "{text}");
        let access = Access::open(&dir).unwrap();
        assert!(access.get(&phone).unwrap().is_revoked());
        assert!(access.get(&passed).unwrap().is_revoked());
        let epoch = TicketEpoch::open(&dir).unwrap();
        assert!(epoch.cutoff(&phone) > 0, "the epoch was raised");

        // No: the phone alone goes, what it passed on stays.
        let dir_no = std::env::temp_dir().join(format!(
            "rhydesk-cli-revoke-no-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        seed(&dir_no);
        let mut out = Vec::new();
        let mut answers = vec!["no".to_string()];
        run_revoke(
            &dir_no,
            &phone,
            &mut |_: &str| Ok(answers.remove(0)),
            &mut out,
        )
        .unwrap();
        let access = Access::open(&dir_no).unwrap();
        assert!(access.get(&phone).unwrap().is_revoked());
        assert!(!access.get(&passed).unwrap().is_revoked());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir_no);
    }
}
