use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use thiserror::Error;

use crate::record::{discovered_from_record, Discovered, Record};

/// Failures of the discovery layer.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum DiscoveryError {
    #[error("mDNS failed: {0}")]
    Mdns(String),
    #[error("announcement record is invalid: {0}")]
    Record(#[from] crate::record::RecordError),
    #[error("pair tokens need the shared secret")]
    MissingSecret,
    #[error("pair tokens need this machine's public key")]
    MissingOwnKey,
}

/// The wire a discovery session runs on: announce records, stop announcing
/// them, and browse what others announce.
///
/// Two implementations exist: [`crate::MdnsWire`] over real mDNS multicast on
/// chosen interfaces, and [`LoopbackBus`], an in-process bus with the same
/// semantics as multicast loopback, so tests run two responders without a
/// network and without sleeps.
pub trait Bus: Send + Sync {
    /// Start announcing `record`; announcing it again replaces the previous
    /// announcement under the same instance name.
    fn register(&self, record: &Record) -> Result<(), DiscoveryError>;

    /// Stop announcing `record`.
    fn unregister(&self, record: &Record) -> Result<(), DiscoveryError>;

    /// Collect what is announced for `service_type` within `within`. An
    /// in-process bus answers immediately and ignores `within`.
    fn browse(
        &self,
        service_type: &str,
        within: Duration,
    ) -> Result<Vec<Discovered>, DiscoveryError>;
}

/// An in-process bus shared by responders and browsers in one process: every
/// registration is visible to every browser, exactly like multicast loopback.
/// Used by the tests (two in-process responders) and by tools.
#[derive(Debug, Default)]
pub struct LoopbackBus {
    inner: Mutex<HashMap<String, Record>>,
}

impl LoopbackBus {
    /// An empty bus.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many records the bus currently holds.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether the bus holds no records.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Record>> {
        self.inner.lock().expect("loopback bus lock poisoned")
    }
}

impl Bus for LoopbackBus {
    fn register(&self, record: &Record) -> Result<(), DiscoveryError> {
        record.validate()?;
        self.lock()
            .insert(record.instance_name().to_string(), record.clone());
        Ok(())
    }

    fn unregister(&self, record: &Record) -> Result<(), DiscoveryError> {
        self.lock().remove(record.instance_name());
        Ok(())
    }

    fn browse(
        &self,
        _service_type: &str,
        _within: Duration,
    ) -> Result<Vec<Discovered>, DiscoveryError> {
        Ok(self.lock().values().map(discovered_from_record).collect())
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::token::Token;

    #[test]
    fn register_then_browse_then_unregister() {
        let bus = LoopbackBus::new();
        let token = Token::from_bytes([0x42; crate::token::TOKEN_LEN]);
        let record = Record::new(21000)
            .unwrap()
            .with_invitation(token)
            .with_addresses(vec![IpAddr::from([127, 0, 0, 1])]);
        let instance = record.instance_name().to_string();
        bus.register(&record).unwrap();
        let found = bus
            .browse("_rhydesk._udp.local.", Duration::from_millis(0))
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].instance_name, instance);
        assert_eq!(found[0].invitation, Some(token));
        assert_eq!(found[0].addresses.len(), 1);
        bus.unregister(&record).unwrap();
        assert!(bus.is_empty());
    }
}
