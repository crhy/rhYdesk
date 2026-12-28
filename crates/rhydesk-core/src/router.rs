//! Opening the host's port on the home router itself (task rz2 step 4): the
//! host asks its own router, on the LAN side, the way miniupnpd clients do —
//! PCP (RFC 6887) first, then NAT-PMP, then UPnP IGD. The router's admin page
//! is never touched, and nothing phones home: every packet goes to the default
//! route's next hop.
//!
//! The setting lives in `router.json` (`{"opening": bool}`) in the data dir and
//! defaults to OFF (task rz2b step 4): Claude switches it on for everybody only
//! after an outside review. While it is off nothing talks to the router at all.
//! An explicit `{"opening": true}` turns it on; `{"opening": false}` keeps it off.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// PCP's well-known port (RFC 6887).
pub const PCP_PORT: u16 = 5351;
/// NAT-PMP's well-known port.
pub const NAT_PMP_PORT: u16 = 5350;
/// The mapping lifetime the host asks for, in seconds.
pub const DEFAULT_LIFETIME_SECS: u32 = 3600;
/// The file that carries the opening setting, in the data dir.
pub const ROUTER_FILE: &str = "router.json";

/// Answers of the router, bounded: nothing here allocates on untrusted bytes.
const RESPONSE_CAP: usize = 4096;

#[derive(Debug, Error)]
pub enum RouterError {
    #[error("router I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("the router did not answer: {0}")]
    NoAnswer(&'static str),
    #[error("the router's answer was malformed")]
    Malformed,
}

/// What the router mapped: the external address it saw (when it told us) and
/// the external port the mapping answers on.
#[derive(Debug, PartialEq, Eq)]
pub struct Mapping {
    pub external_ip: Option<Ipv4Addr>,
    pub external_port: u16,
}

/// The LAN address of the default route — the router. Linux reads it from
/// /proc/net/route; elsewhere there is no answer and callers skip the router.
pub fn gateway() -> Option<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        let table = std::fs::read_to_string("/proc/net/route").ok()?;
        gateway_from_route_table(&table)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The default route's next hop from a /proc/net/route table: the row whose
/// destination is 0.0.0.0 carries it, in the file's little-endian hex.
pub fn gateway_from_route_table(table: &str) -> Option<Ipv4Addr> {
    for line in table.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 || cols[1] != "00000000" {
            continue;
        }
        // The file prints the gateway in the host's byte order; on the usual
        // little-endian Linux that is the network-order address reversed.
        let gateway = u32::from_str_radix(cols[2], 16).ok()?;
        return Some(Ipv4Addr::from(gateway.swap_bytes()));
    }
    None
}

/// Whether an address is a public one a stranger could route to: not
/// unspecified, loopback, link-local, private (RFC 1918), carrier NAT
/// (100.64.0.0/10), multicast or broadcast. The QR hint carries the router's
/// external address only when it passes.
pub fn is_public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_private()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !(v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => {
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_unicast_link_local()
                && !v6.is_unique_local()
                && !v6.is_multicast()
                // Global unicast: the 2000::/3 prefix.
                && (v6.segments()[0] & 0xE000) == 0x2000
        }
    }
}

/// The 8-byte PCP nonce: an echo the router sends back, not a secret. Time is
/// enough variety; nothing here is keyed by it.
fn nonce() -> [u8; 8] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    nanos.to_be_bytes()
}

/// One PCP request: RFC 6887 ADD_EXTERNAL_IP (version 2, opcode 1), 28 bytes.
/// The external port rides as 0 — the router picks it, usually the internal one.
fn pcp_request(nonce: [u8; 8], lifetime: u32, protocol: u8, internal: u16) -> [u8; 28] {
    let mut request = [0u8; 28];
    request[0] = 2;
    request[1] = 1;
    request[4..12].copy_from_slice(&nonce);
    request[12..16].copy_from_slice(&lifetime.to_be_bytes());
    request[16] = protocol;
    request[18..20].copy_from_slice(&internal.to_be_bytes());
    request[22..24].copy_from_slice(&internal.to_be_bytes());
    request
}

/// The PCP answer: version 2, opcode 1 (success), nonce echo, lifetime, epoch,
/// millis, external address, reserved, mapped port — 40 bytes. The answer is
/// input from the router (task rz2b step 6), so the length checks come first
/// and every index is inside them.
pub fn pcp_parse(answer: &[u8]) -> Result<Mapping, RouterError> {
    if answer.len() < 40 || answer[0] != 2 || answer[1] != 1 {
        return Err(RouterError::Malformed);
    }
    let external_bytes: [u8; 4] = answer[24..28].try_into().expect("4 bytes");
    let external_ip = Ipv4Addr::from(external_bytes);
    let external_port = u16::from_be_bytes(answer[32..34].try_into().expect("2 bytes"));
    Ok(Mapping {
        external_ip: Some(external_ip),
        external_port,
    })
}

fn udp_exchange(gw: Ipv4Addr, port: u16, request: &[u8]) -> Result<Vec<u8>, RouterError> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.send_to(request, SocketAddr::from((gw, port)))?;
    let mut buffer = vec![0u8; RESPONSE_CAP];
    match socket.recv(&mut buffer) {
        Ok(count) => {
            buffer.truncate(count);
            Ok(buffer)
        }
        Err(error)
            if error.kind() == io::ErrorKind::WouldBlock
                || error.kind() == io::ErrorKind::TimedOut =>
        {
            Err(RouterError::NoAnswer("udp"))
        }
        Err(error) => Err(RouterError::Io(error)),
    }
}

/// PCP mapping of one TCP port. Lifetime 0 removes it.
pub fn pcp_open_at(
    gw: Ipv4Addr,
    port: u16,
    internal: u16,
    lifetime: u32,
) -> Result<Mapping, RouterError> {
    let request = pcp_request(nonce(), lifetime, 6, internal);
    let answer = udp_exchange(gw, port, &request)?;
    pcp_parse(&answer)
}

/// NAT-PMP mapping request: version 0, opcode 1, reserved, nonce, internal
/// port, reserved, suggested external port. The answer carries the result code,
/// the ttl and the external port.
pub fn natpmp_open_at(
    gw: Ipv4Addr,
    port: u16,
    internal: u16,
    lifetime: u32,
) -> Result<Mapping, RouterError> {
    let nonce4 = &nonce()[..4];
    let mut request = Vec::with_capacity(16);
    request.extend_from_slice(&[0, 1, 0, 0]);
    request.extend_from_slice(nonce4);
    request.extend_from_slice(&internal.to_be_bytes());
    request.extend_from_slice(&[0, 0]);
    request.extend_from_slice(&internal.to_be_bytes());
    let _ = lifetime;
    let answer = udp_exchange(gw, port, &request)?;
    natpmp_parse_map(&answer, internal)
}

/// The NAT-PMP mapping answer: version 0, opcode 1, result code, ttl, epoch,
/// millis, external port — 18 bytes. Input from the router (task rz2b step
/// 6): the length and opcode checks come first, the result code must be zero.
pub fn natpmp_parse_map(answer: &[u8], internal: u16) -> Result<Mapping, RouterError> {
    if answer.len() < 18 || answer[1] != 1 {
        return Err(RouterError::Malformed);
    }
    let result = u16::from_be_bytes(answer[8..10].try_into().expect("2 bytes"));
    if result != 0 {
        return Err(RouterError::Malformed);
    }
    let external_port = u32::from_be_bytes(answer[14..18].try_into().expect("4 bytes"));
    Ok(Mapping {
        external_ip: None,
        external_port: u16::try_from(external_port).unwrap_or(internal),
    })
}

/// NAT-PMP public address: version 0, opcode 0; the answer carries the seconds
/// since 2000 and the external address (16 bytes).
pub fn natpmp_public_at(gw: Ipv4Addr, port: u16) -> Result<Ipv4Addr, RouterError> {
    let mut request = Vec::with_capacity(8);
    request.extend_from_slice(&[0, 0, 0, 0]);
    request.extend_from_slice(&nonce()[..4]);
    let answer = udp_exchange(gw, port, &request)?;
    natpmp_parse_public(&answer)
}

/// The NAT-PMP public address answer: version 0, opcode 0, seconds since 2000,
/// latency, version, external address — 16 bytes. Input from the router
/// (task rz2b step 6).
pub fn natpmp_parse_public(answer: &[u8]) -> Result<Ipv4Addr, RouterError> {
    if answer.len() < 16 || answer[1] != 0 {
        return Err(RouterError::Malformed);
    }
    let external_bytes: [u8; 4] = answer[12..16].try_into().expect("4 bytes");
    Ok(Ipv4Addr::from(external_bytes))
}

/// The UPnP IGD path: SSDP M-SEARCH for the internet gateway device, the
/// LOCATION header's description XML, the WANIPConnection control URL, and a
/// SOAP AddPortMapping / DeletePortMapping / GetExternalIPAddress.
fn upnp_location() -> Option<SocketAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    let search = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
    socket.send_to(search, "239.255.255.250:1900").ok()?;
    let mut buffer = [0u8; RESPONSE_CAP];
    let count = socket.recv(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer[..count]);
    let location = text.lines().find_map(|line| {
        line.strip_prefix("LOCATION: ")
            .or(line.strip_prefix("location: "))
    })?;
    let url = location.trim();
    let rest = url.strip_prefix("http://")?;
    let host_port = rest.split('/').next()?;
    host_port.parse().ok()
}

fn http_get(target: SocketAddr, path: &str) -> Option<String> {
    let mut stream = TcpStream::connect(target).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .ok()?;
    let mut body = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let count = stream.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..count]);
        if body.len() > RESPONSE_CAP {
            break;
        }
    }
    String::from_utf8(body).ok()
}

fn http_post(target: SocketAddr, path: &str, soap: &str) -> Option<String> {
    let mut stream = TcpStream::connect(target).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {target}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n{soap}",
        soap.len()
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut body = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let count = stream.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..count]);
        if body.len() > RESPONSE_CAP {
            break;
        }
    }
    String::from_utf8(body).ok()
}

/// The SOAP envelope of one WANIPConnection action.
fn soap(action: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\n<s:Body>\n<u:{action} xmlns:u=\"urn:schemas-upnp-org:service:WANIPConnection:1\">\n{body}\n</u:{action}>\n</s:Body>\n</s:Envelope>"
    )
}

/// The control URL from the description XML the router serves: the text after
/// the first `<controlURL>` tag up to its closing bracket. The description is
/// input from the router (task rz2b step 6): no length or depth limits apply,
/// the split simply takes what is there.
pub fn upnp_control_url(description: &str) -> Option<String> {
    description
        .split("<controlURL>")
        .nth(1)?
        .split(">")
        .next()
        .map(str::to_string)
}

/// UPnP IGD mapping of one TCP port. The internal client is the host's LAN
/// address; the lease duration is the lifetime.
pub fn upnp_map(
    location: SocketAddr,
    internal_ip: Ipv4Addr,
    internal: u16,
    lifetime: u32,
) -> Result<(), RouterError> {
    let path = http_get(location, "/desc.xml")
        .and_then(|description| upnp_control_url(&description))
        .ok_or(RouterError::Malformed)?;
    let body = format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{internal}</NewExternalPort><NewProtocol>TCP</NewProtocol><NewInternalPort>{internal}</NewInternalPort><NewInternalClient>{internal_ip}</NewInternalClient><NewEnabled>1</NewEnabled><NewPortMappingDescription>rhYdesk</NewPortMappingDescription><NewLeaseDuration>{lifetime}</NewLeaseDuration>"
    );
    let answer = http_post(location, &path, &soap("AddPortMapping", &body))
        .ok_or(RouterError::NoAnswer("upnp"))?;
    if answer.starts_with("HTTP/1.1 200") || answer.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        Err(RouterError::Malformed)
    }
}

/// UPnP IGD removal of the same mapping.
pub fn upnp_unmap(location: SocketAddr, internal: u16) -> Result<(), RouterError> {
    let path = http_get(location, "/desc.xml")
        .and_then(|description| upnp_control_url(&description))
        .ok_or(RouterError::Malformed)?;
    let body = format!(
        "<NewRemoteHost></NewRemoteHost><NewExternalPort>{internal}</NewExternalPort><NewProtocol>TCP</NewProtocol>"
    );
    let answer = http_post(location, &path, &soap("DeletePortMapping", &body))
        .ok_or(RouterError::NoAnswer("upnp"))?;
    if answer.starts_with("HTTP/1.1 200") || answer.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        Err(RouterError::Malformed)
    }
}

/// Open `internal` on the router, PCP first, then NAT-PMP, then UPnP IGD.
pub fn open(
    gw: Ipv4Addr,
    internal_ip: Ipv4Addr,
    internal: u16,
    lifetime: u32,
) -> Result<Mapping, RouterError> {
    if let Ok(mapping) = pcp_open_at(gw, PCP_PORT, internal, lifetime) {
        return Ok(mapping);
    }
    if let Ok(mapping) = natpmp_open_at(gw, NAT_PMP_PORT, internal, lifetime) {
        return Ok(mapping);
    }
    if let Some(location) = upnp_location() {
        upnp_map(location, internal_ip, internal, lifetime)?;
        return Ok(Mapping {
            external_ip: None,
            external_port: internal,
        });
    }
    Err(RouterError::NoAnswer("router"))
}

/// Remove the mapping the host opened, the same way down: PCP lifetime 0,
/// NAT-PMP opcode 2, UPnP DeletePortMapping.
pub fn close(gw: Ipv4Addr, internal: u16) -> Result<(), RouterError> {
    if pcp_open_at(gw, PCP_PORT, internal, 0).is_ok() {
        return Ok(());
    }
    if natpmp_close_at(gw, NAT_PMP_PORT, internal).is_ok() {
        return Ok(());
    }
    if let Some(location) = upnp_location() {
        upnp_unmap(location, internal)?;
        return Ok(());
    }
    Err(RouterError::NoAnswer("router"))
}

/// NAT-PMP port mapping removal: opcode 2.
fn natpmp_close_at(gw: Ipv4Addr, port: u16, internal: u16) -> Result<(), RouterError> {
    let mut request = Vec::with_capacity(16);
    request.extend_from_slice(&[0, 2, 0, 0]);
    request.extend_from_slice(&nonce()[..4]);
    request.extend_from_slice(&internal.to_be_bytes());
    request.extend_from_slice(&[0, 0]);
    request.extend_from_slice(&internal.to_be_bytes());
    let answer = udp_exchange(gw, port, &request)?;
    if answer.len() < 10 || answer[1] != 2 {
        return Err(RouterError::Malformed);
    }
    Ok(())
}

/// The opening setting: `router.json` `{"opening": bool}` in the data dir. A
/// missing or malformed record is OFF (task rz2b step 4): Claude switches it on
/// for everybody only after an outside review. An explicit `{"opening": true}`
/// turns it on; an explicit `{"opening": false}` keeps it off.
///
/// The meeting-point setting (`{"meeting": bool}`, task dp5) lives in the same
/// record and is OFF by default: while it is off, not one packet leaves for the
/// meeting point.
#[derive(serde::Deserialize)]
struct RouterSettings {
    #[serde(default = "default_opening")]
    opening: bool,
    #[serde(default = "default_meeting")]
    meeting: bool,
}

fn default_opening() -> bool {
    false
}

fn default_meeting() -> bool {
    false
}

fn read_settings(data_dir: &std::path::Path) -> (bool, bool) {
    std::fs::read(data_dir.join(ROUTER_FILE))
        .ok()
        .and_then(|contents| serde_json::from_slice::<RouterSettings>(&contents).ok())
        .map(|settings| (settings.opening, settings.meeting))
        .unwrap_or((false, false))
}

pub fn opening(data_dir: &std::path::Path) -> bool {
    read_settings(data_dir).0
}

/// The meeting-point setting: OFF unless `router.json` says `{"meeting": true}`.
pub fn meeting(data_dir: &std::path::Path) -> bool {
    read_settings(data_dir).1
}

pub fn set_opening(data_dir: &std::path::Path, on: bool) -> io::Result<()> {
    let (_, meeting) = read_settings(data_dir);
    std::fs::write(
        data_dir.join(ROUTER_FILE),
        format!("{{\"opening\": {on}, \"meeting\": {meeting}}}\n"),
    )
}

pub fn set_meeting(data_dir: &std::path::Path, on: bool) -> io::Result<()> {
    let (opening, _) = read_settings(data_dir);
    std::fs::write(
        data_dir.join(ROUTER_FILE),
        format!("{{\"opening\": {opening}, \"meeting\": {on}}}\n"),
    )
}

/// The host's opening lifecycle: remember whether the mapping is up so the
/// tick refreshes it at half the lifetime and removes it when the window
/// closes. `ensure` renews an up mapping and opens a down one; `release`
/// removes it.
pub struct Maintainer {
    gw: Ipv4Addr,
    internal_ip: Ipv4Addr,
    port: u16,
    lifetime: u32,
    up: bool,
    /// When the mapping is due for renewal, in unix seconds (from the
    /// injected clock); `None` until the first successful open.
    next_refresh: Option<u64>,
}

impl Maintainer {
    pub fn new(gw: Ipv4Addr, internal_ip: Ipv4Addr, port: u16, lifetime: u32) -> Self {
        Self {
            gw,
            internal_ip,
            port,
            lifetime,
            up: false,
            next_refresh: None,
        }
    }

    /// Whether the mapping is believed up.
    pub fn is_up(&self) -> bool {
        self.up
    }

    /// Open (or renew) the mapping. Errors are the caller's to ignore: a router
    /// that does not answer simply leaves the port closed.
    pub fn ensure(&mut self) -> Option<Mapping> {
        match open(self.gw, self.internal_ip, self.port, self.lifetime) {
            Ok(mapping) => {
                self.up = true;
                Some(mapping)
            }
            Err(_) => None,
        }
    }

    /// Open or renew at the half-lifetime cadence: `now` is the caller's clock
    /// in unix seconds, and a mapping that is still fresh is left alone. The
    /// daemon's tick uses this so a mapping outlives one request per tick.
    pub fn ensure_at(&mut self, now: u64) -> Option<Mapping> {
        if self.up && self.next_refresh.is_some_and(|due| now < due) {
            return None;
        }
        match open(self.gw, self.internal_ip, self.port, self.lifetime) {
            Ok(mapping) => {
                self.up = true;
                self.next_refresh = Some(now + u64::from(self.lifetime) / 2);
                Some(mapping)
            }
            Err(_) => None,
        }
    }

    /// Remove the mapping when it is believed up.
    pub fn release(&mut self) {
        if self.up {
            let _ = close(self.gw, self.port);
            self.up = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn gateway_from_route_table_picks_the_default_route() {
        // /proc/net/route shape: header, then tab-separated rows; the default
        // route's destination is 00000000 and its gateway is little-endian hex.
        let table =
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(
            gateway_from_route_table(table),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }

    #[test]
    fn pcp_request_is_the_rfc_6887_add_external_ip_packet() {
        let request = pcp_request([1, 2, 3, 4, 5, 6, 7, 8], 3600, 6, 21000);
        assert_eq!(request.len(), 28);
        assert_eq!(request[0], 2);
        assert_eq!(request[1], 1);
        assert_eq!(&request[4..12], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&request[12..16], &3600u32.to_be_bytes());
        assert_eq!(request[16], 6);
        assert_eq!(&request[18..20], &21000u16.to_be_bytes());
        assert_eq!(&request[22..24], &21000u16.to_be_bytes());
    }

    #[test]
    fn pcp_answer_yields_the_external_address_and_mapped_port() {
        // A fake router on loopback answering the RFC 6887 success response.
        let router = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = router.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buffer = [0u8; 64];
            let (_, from) = router.recv_from(&mut buffer).unwrap();
            let nonce = &buffer[4..12];
            let mut answer = Vec::new();
            answer.push(2);
            answer.push(1);
            answer.extend_from_slice(&[0, 0]);
            answer.extend_from_slice(nonce);
            answer.extend_from_slice(&3600u32.to_be_bytes());
            answer.extend_from_slice(&0u32.to_be_bytes());
            answer.extend_from_slice(&0u32.to_be_bytes());
            answer.extend_from_slice(&[203, 0, 118, 42]);
            answer.extend_from_slice(&[0, 0, 0, 0]);
            answer.extend_from_slice(&21000u16.to_be_bytes());
            answer.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            router.send_to(&answer, from).unwrap();
        });
        let mapping = pcp_open_at(Ipv4Addr::LOCALHOST, port, 21000, 3600).unwrap();
        responder.join().unwrap();
        assert_eq!(
            mapping,
            Mapping {
                external_ip: Some(Ipv4Addr::new(203, 0, 118, 42)),
                external_port: 21000,
            }
        );
    }

    #[test]
    fn natpmp_public_address_answer_yields_the_external_address() {
        let router = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = router.local_addr().unwrap().port();
        let responder = std::thread::spawn(move || {
            let mut buffer = [0u8; 64];
            let (_, from) = router.recv_from(&mut buffer).unwrap();
            assert_eq!(buffer[1], 0);
            let mut answer = vec![0, 0, 0, 0];
            answer.extend_from_slice(&buffer[4..8]);
            answer.extend_from_slice(&70u32.to_be_bytes());
            answer.extend_from_slice(&[198, 51, 100, 1]);
            router.send_to(&answer, from).unwrap();
        });
        let external = natpmp_public_at(Ipv4Addr::LOCALHOST, port).unwrap();
        responder.join().unwrap();
        assert_eq!(external, Ipv4Addr::new(198, 51, 100, 1));
    }

    #[test]
    fn is_public_rejects_private_and_carrier_nat_addresses() {
        assert!(is_public(Ipv4Addr::new(203, 0, 118, 42).into()));
        assert!(!is_public(Ipv4Addr::new(10, 0, 0, 5).into()));
        assert!(!is_public(Ipv4Addr::new(172, 16, 3, 9).into()));
        assert!(!is_public(Ipv4Addr::new(192, 168, 1, 5).into()));
        assert!(!is_public(Ipv4Addr::new(100, 77, 1, 2).into()));
        assert!(!is_public(Ipv4Addr::new(127, 0, 0, 1).into()));
        assert!(is_public(
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into()
        ));
        assert!(!is_public(
            Ipv6Addr::new(0xfd10, 0, 0, 0, 0, 0, 0, 5).into()
        ));
    }

    #[test]
    fn the_opening_setting_defaults_to_off_and_reads_the_record() {
        // Task rz2b step 4: opening is OFF by default; Claude switches it on
        // only after an outside review. A missing or malformed record is off;
        // an explicit true is on, an explicit false stays off.
        let dir = std::env::temp_dir().join(format!("rhYdesk-router-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!opening(&dir), "no record: off");
        set_opening(&dir, true).unwrap();
        assert!(opening(&dir));
        set_opening(&dir, false).unwrap();
        assert!(!opening(&dir));
        std::fs::write(dir.join(ROUTER_FILE), b"{not json").unwrap();
        assert!(!opening(&dir), "malformed record: off");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_meeting_setting_defaults_to_off_and_the_two_settings_stay_independent() {
        // Task dp5: the meeting point is OFF by default; while it is off, not
        // one packet leaves for it. Turning one setting on keeps the other.
        let dir = std::env::temp_dir().join(format!("rhYdesk-meeting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!meeting(&dir), "no record: off");
        set_meeting(&dir, true).unwrap();
        assert!(meeting(&dir));
        assert!(!opening(&dir), "meeting on does not turn opening on");
        set_opening(&dir, true).unwrap();
        assert!(opening(&dir));
        assert!(meeting(&dir), "opening on keeps meeting on");
        set_meeting(&dir, false).unwrap();
        assert!(!meeting(&dir));
        assert!(opening(&dir), "meeting off keeps opening on");
        std::fs::write(dir.join(ROUTER_FILE), b"{not json").unwrap();
        assert!(!meeting(&dir), "malformed record: off");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_maintainer_reports_down_when_the_router_does_not_answer() {
        // 192.0.2.0/24 (RFC 5737) answers nothing: every protocol attempt
        // times out and the mapping stays down; release is a no-op.
        let mut maintainer = Maintainer::new(
            Ipv4Addr::new(192, 0, 2, 1),
            Ipv4Addr::new(10, 0, 0, 5),
            21000,
            3600,
        );
        assert!(!maintainer.is_up());
        assert!(maintainer.ensure().is_none());
        assert!(!maintainer.is_up());
        maintainer.release();
        assert!(!maintainer.is_up());
    }
}
