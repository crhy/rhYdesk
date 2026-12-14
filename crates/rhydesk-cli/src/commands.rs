//! The local commands: `init`, `list`, `access`, `revoke` and `route`. These
//! never touch the network; they read and write the directory files under the
//! data dir.

use std::io::Write;
use std::path::Path;

use rhydesk_directory::{parse_route, Access, Computers, GrantStore};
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
            let state = if grant.is_revoked() {
                "revoked"
            } else {
                "active"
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
/// overwritten.
pub fn run_revoke(
    data_dir: &Path,
    device_id: &DeviceId,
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
}
