//! The local commands: `init`, `list`, `access` and `revoke`. These never touch
//! the network; they read and write the directory files under the data dir.

use std::io::Write;
use std::path::Path;

use rhydesk_directory::{Access, Computers, GrantStore};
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_identity;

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
}
