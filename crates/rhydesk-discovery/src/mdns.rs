use std::net::SocketAddr;
use std::time::{Duration, Instant};

use mdns_sd::{IfKind, RecvTimeoutError, ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::bus::{Bus, DiscoveryError};
use crate::record::{parse_txt, Discovered, Record, Source, SERVICE_TYPE};

/// The real wire: mDNS/DNS-SD over multicast via the `mdns-sd` crate, on all
/// interfaces or on a chosen selection.
///
/// With a non-empty interface selection the daemon first excludes every
/// interface and then re-enables only the chosen names, so discovery is
/// restricted to the selected interfaces (design section 04).
pub struct MdnsWire {
    daemon: ServiceDaemon,
}

impl MdnsWire {
    /// A daemon on the standard mDNS port. An empty `interfaces` keeps the
    /// daemon default (every interface); a non-empty list restricts discovery
    /// to exactly those interface names.
    pub fn new(interfaces: &[String]) -> Result<Self, DiscoveryError> {
        let daemon =
            ServiceDaemon::new().map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
        if !interfaces.is_empty() {
            daemon
                .disable_interface(IfKind::All)
                .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
            for name in interfaces {
                daemon
                    .enable_interface(IfKind::Name(name.clone()))
                    .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
            }
        }
        Ok(Self { daemon })
    }

    /// The underlying daemon, for tools that need more of the mDNS API.
    pub fn daemon(&self) -> &ServiceDaemon {
        &self.daemon
    }
}

impl Drop for MdnsWire {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

impl Bus for MdnsWire {
    fn register(&self, record: &Record) -> Result<(), DiscoveryError> {
        record.validate()?;
        // Owned, wire-ordered properties; a slice implements IntoTxtProperties.
        let properties = record.txt();
        let mut info = ServiceInfo::new(
            SERVICE_TYPE,
            record.instance_name(),
            record.hostname(),
            record.addresses(),
            record.port(),
            properties.as_slice(),
        )
        .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
        if record.addresses().is_empty() {
            // The host fills its own addresses; a record with explicit
            // addresses announces exactly those.
            info = info.enable_addr_auto();
        }
        self.daemon
            .register(info)
            .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
        Ok(())
    }

    fn unregister(&self, record: &Record) -> Result<(), DiscoveryError> {
        let fullname = format!("{}.{}", record.instance_name(), SERVICE_TYPE);
        let receiver = self
            .daemon
            .unregister(&fullname)
            .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(mdns_sd::UnregisterStatus::OK) | Ok(mdns_sd::UnregisterStatus::NotFound) => Ok(()),
            Err(error) => Err(DiscoveryError::Mdns(error.to_string())),
        }
    }

    fn browse(
        &self,
        service_type: &str,
        within: Duration,
    ) -> Result<Vec<Discovered>, DiscoveryError> {
        let receiver = self
            .daemon
            .browse(service_type)
            .map_err(|error| DiscoveryError::Mdns(error.to_string()))?;
        let mut found = Vec::new();
        let deadline = Instant::now() + within;
        loop {
            let timeout = deadline.saturating_duration_since(Instant::now());
            if timeout.is_zero() {
                break;
            }
            match receiver.recv_timeout(timeout) {
                Ok(ServiceEvent::ServiceResolved(service)) => {
                    // A malformed or foreign record is skipped, never fatal.
                    if let Ok(discovered) = to_discovered(&service) {
                        found.push(discovered);
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = self.daemon.stop_browse(service_type);
        Ok(found)
    }
}

/// Convert a resolved mDNS service into the crate's discovered view. The TXT
/// is parsed with the same strict limits as every other record; addresses come
/// from the resolved service.
fn to_discovered(service: &mdns_sd::ResolvedService) -> Result<Discovered, DiscoveryError> {
    let properties: Vec<(String, Option<String>)> = service
        .get_properties()
        .iter()
        .map(|property| {
            (
                property.key().to_string(),
                property
                    .val()
                    .map(|value| String::from_utf8_lossy(value).into_owned()),
            )
        })
        .collect();
    let parsed = parse_txt(&properties)?;
    let addresses = service
        .get_addresses()
        .iter()
        .map(|scoped| SocketAddr::from((scoped.to_ip_addr(), service.get_port())))
        .collect();
    Ok(Discovered {
        instance_name: mdns_sd::instance_name_unescaped(&service.fullname),
        addresses,
        invitation: parsed.invitation,
        pair_tokens: parsed.pair_tokens,
        source: Source::Multicast,
    })
}
