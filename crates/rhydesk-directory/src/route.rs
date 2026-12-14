//! Route strings (design section 04, "Find a route"): the shape a stored
//! reachable address may have. A manual route is one of three forms, and its
//! shape is validated when it is stored, never later:
//!
//! - an IPv4 address and a port: `192.168.1.10:21001`,
//! - an IPv6 address in brackets and a port: `[fd00::1]:21001`,
//! - a DNS name and a port: `studio.example:21001`.
//!
//! A bare IPv6 address (`fd00::1:21001`) is ambiguous and refused: brackets
//! make the address and the port unambiguous. Wildcards (`0.0.0.0`, `::`) and
//! port 0 are not routes: a peer cannot answer on them. Loopback (`127.0.0.1`,
//! `::1`) is allowed — it is a concrete address a peer answers on. A DNS name
//! is never resolved here: design 04 requires "User-entered hostnames require
//! explicit DNS resolution", so the name is resolved only when a session
//! dials the route.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

use thiserror::Error;

/// Longest accepted route string, in characters.
pub const MAX_ROUTE_LEN: usize = 255;

/// Why a route string was refused.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum RouteError {
    /// The route is empty or only whitespace.
    #[error("route must not be empty")]
    Empty,
    /// The route is longer than [`MAX_ROUTE_LEN`] characters.
    #[error("route is too long")]
    TooLong,
    /// The route contains a control character.
    #[error("route contains a control character")]
    ControlCharacter,
    /// The route carries no `:port` part.
    #[error("a route needs an address and a port: host:port")]
    MissingPort,
    /// The port is not a number in 1..=65535.
    #[error("invalid port: {0}")]
    BadPort(String),
    /// The address part is not a valid IPv4 address, IPv6 address or DNS name.
    #[error("invalid address: {0}")]
    BadAddress(String),
    /// A bare IPv6 address is ambiguous without brackets: `[addr]:port`.
    #[error("wrap an IPv6 address in brackets: [addr]:port")]
    AmbiguousIpv6,
    /// An unspecified address (0.0.0.0 or ::) is not a route.
    #[error("a wildcard address is not a route")]
    Wildcard,
}

/// One stored reachable address, split into its parts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManualRoute {
    /// An IPv4 address and a port.
    Ipv4(Ipv4Addr, u16),
    /// An IPv6 address and a port.
    Ipv6(Ipv6Addr, u16),
    /// A DNS name and a port; the name is resolved only when dialled.
    Name(String, u16),
}

impl ManualRoute {
    /// The normalized string this route is stored as: `ip:port`, with an IPv6
    /// address in brackets, or `name:port`.
    pub fn as_stored(&self) -> String {
        match self {
            Self::Ipv4(addr, port) => format!("{addr}:{port}"),
            Self::Ipv6(addr, port) => format!("[{addr}]:{port}"),
            Self::Name(name, port) => format!("{name}:{port}"),
        }
    }

    /// The dialable [`SocketAddr`] of the literal forms; `None` for a DNS
    /// name, which resolves only when a session dials it.
    pub fn literal(&self) -> Option<SocketAddr> {
        match *self {
            Self::Ipv4(addr, port) => Some(SocketAddr::from((addr, port))),
            Self::Ipv6(addr, port) => Some(SocketAddr::from((addr, port))),
            Self::Name(..) => None,
        }
    }

    /// The port every form carries.
    pub fn port(&self) -> u16 {
        match *self {
            Self::Ipv4(_, port) => port,
            Self::Ipv6(_, port) => port,
            Self::Name(_, port) => port,
        }
    }
}

/// Parse and validate one route string. The shape is checked here, when the
/// route is stored or read back; a DNS name is never resolved here.
pub fn parse_route(text: &str) -> Result<ManualRoute, RouteError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(RouteError::Empty);
    }
    if trimmed.chars().count() > MAX_ROUTE_LEN {
        return Err(RouteError::TooLong);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(RouteError::ControlCharacter);
    }

    let (address, port_text) = split_address_port(trimmed)?;
    let port = parse_port(port_text)?;

    if let Some(inner) = address
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let addr =
            Ipv6Addr::from_str(inner).map_err(|_| RouteError::BadAddress(address.to_string()))?;
        if addr.is_unspecified() {
            return Err(RouteError::Wildcard);
        }
        return Ok(ManualRoute::Ipv6(addr, port));
    }
    if address.contains(':') {
        // A bare IPv6 address: the colons make it ambiguous without brackets.
        return Err(RouteError::AmbiguousIpv6);
    }
    if address.contains('[') || address.contains(']') {
        return Err(RouteError::BadAddress(address.to_string()));
    }
    if !address.is_empty() && address.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let addr =
            parse_ipv4(address).ok_or_else(|| RouteError::BadAddress(address.to_string()))?;
        if addr.is_unspecified() {
            return Err(RouteError::Wildcard);
        }
        return Ok(ManualRoute::Ipv4(addr, port));
    }
    let name = validate_name(address)?;
    Ok(ManualRoute::Name(name, port))
}

/// Split the address part from the port. A bracketed address keeps its
/// brackets; everything after `]:` must be the port alone.
fn split_address_port(text: &str) -> Result<(&str, &str), RouteError> {
    if let Some(rest) = text.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| RouteError::BadAddress(text.to_string()))?;
        let after = &rest[close + 1..];
        let port_text = after.strip_prefix(':').ok_or(RouteError::MissingPort)?;
        if port_text.is_empty() || port_text.contains(':') || port_text.contains(']') {
            return Err(RouteError::BadAddress(text.to_string()));
        }
        // `close` indexes into `rest` (the text without its leading '['), so
        // the bracket lands at `close + 1` in the full text.
        Ok((&text[..=close + 1], port_text))
    } else {
        let colon = text.rfind(':').ok_or(RouteError::MissingPort)?;
        Ok((&text[..colon], &text[colon + 1..]))
    }
}

/// The port: digits only, 1..=65535, no leading zeros.
fn parse_port(text: &str) -> Result<u16, RouteError> {
    if text.is_empty()
        || !text.bytes().all(|b| b.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return Err(RouteError::BadPort(text.to_string()));
    }
    let port: u16 = text
        .parse()
        .map_err(|_| RouteError::BadPort(text.to_string()))?;
    if port == 0 {
        return Err(RouteError::BadPort(text.to_string()));
    }
    Ok(port)
}

/// A dotted-quad IPv4 address, strictly: four octets, no leading zeros, so
/// `010.0.0.1` is refused rather than read as 10.
fn parse_ipv4(text: &str) -> Option<Ipv4Addr> {
    let mut octets = [0u8; 4];
    let mut index = 0;
    for part in text.split('.') {
        if index == 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        octets[index] = part.parse().ok()?;
        index += 1;
    }
    if index != 4 {
        return None;
    }
    Some(Ipv4Addr::from(octets))
}

/// A DNS name: dot-separated labels of letters, digits and hyphens, no label
/// starting or ending with a hyphen, no empty labels, no trailing dot.
fn validate_name(host: &str) -> Result<String, RouteError> {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return Err(RouteError::BadAddress(host.to_string()));
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(RouteError::BadAddress(host.to_string()));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(RouteError::BadAddress(host.to_string()));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(RouteError::BadAddress(host.to_string()));
        }
    }
    Ok(host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_accept_ipv4_ipv6_and_names_with_ports() {
        // "Try ... user-supplied reachable addresses": the three forms the
        // task allows, each stored in its normalized shape.
        assert_eq!(
            parse_route("192.168.1.10:21001").unwrap(),
            ManualRoute::Ipv4(Ipv4Addr::new(192, 168, 1, 10), 21001)
        );
        assert_eq!(
            parse_route("[fd00::1]:21001").unwrap(),
            ManualRoute::Ipv6(Ipv6Addr::from_str("fd00::1").unwrap(), 21001)
        );
        assert_eq!(
            parse_route("studio.example:21001").unwrap(),
            ManualRoute::Name("studio.example".to_string(), 21001)
        );
        // Whitespace is trimmed and hex case is normalized.
        assert_eq!(
            parse_route("  10.0.0.5:21001  ").unwrap().as_stored(),
            "10.0.0.5:21001"
        );
        assert_eq!(
            parse_route(" [FD00::1]:21001 ").unwrap().as_stored(),
            "[fd00::1]:21001"
        );
        assert_eq!(
            parse_route("Studio.Example:21001").unwrap().as_stored(),
            "Studio.Example:21001"
        );
    }

    #[test]
    fn loopback_routes_are_concrete_addresses_and_dialable() {
        // Design 04 loopback test: 127.0.0.1 and ::1 are routes.
        let v4 = parse_route("127.0.0.1:21001").unwrap();
        assert_eq!(
            v4.literal(),
            Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 21001)))
        );
        let v6 = parse_route("[::1]:21001").unwrap();
        assert_eq!(
            v6.literal(),
            Some(SocketAddr::from((Ipv6Addr::LOCALHOST, 21001)))
        );
    }

    #[test]
    fn bare_ipv6_needs_brackets() {
        // "fd00::1:21001" is ambiguous: the address and the port cannot be
        // told apart without brackets.
        assert!(matches!(
            parse_route("fd00::1:21001"),
            Err(RouteError::AmbiguousIpv6)
        ));
        assert!(matches!(
            parse_route("::1:21001"),
            Err(RouteError::AmbiguousIpv6)
        ));
    }

    #[test]
    fn wildcards_and_zero_ports_are_not_routes() {
        // A peer cannot answer on an unspecified address or on port 0.
        assert!(matches!(
            parse_route("0.0.0.0:21001"),
            Err(RouteError::Wildcard)
        ));
        assert!(matches!(
            parse_route("[::]:21001"),
            Err(RouteError::Wildcard)
        ));
        assert!(matches!(
            parse_route("10.0.0.5:0"),
            Err(RouteError::BadPort(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.5:"),
            Err(RouteError::BadPort(_))
        ));
    }

    #[test]
    fn control_characters_and_overlong_routes_are_refused() {
        assert!(matches!(
            parse_route("10.0.0.5:21001\u{7f}"),
            Err(RouteError::ControlCharacter)
        ));
        let long = format!("{}.example:21001", "a".repeat(250));
        assert!(matches!(parse_route(&long), Err(RouteError::TooLong)));
    }

    #[test]
    fn malformed_addresses_and_ports_are_refused() {
        assert!(matches!(parse_route(""), Err(RouteError::Empty)));
        assert!(matches!(parse_route("   "), Err(RouteError::Empty)));
        assert!(matches!(
            parse_route("studio"),
            Err(RouteError::MissingPort)
        ));
        // Leading zeros, out-of-range octets and wrong octet counts.
        assert!(matches!(
            parse_route("010.0.0.5:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.256:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("10.0.0:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.5.5:21001"),
            Err(RouteError::BadAddress(_))
        ));
        // Name rules: empty labels, leading hyphens, underscores, trailing dot.
        assert!(matches!(
            parse_route("studio..example:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("-studio:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("stu_dio:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("studio.example.:21001"),
            Err(RouteError::BadAddress(_))
        ));
        // A zone id has no scope inside a SocketAddr.
        assert!(matches!(
            parse_route("[fe80::1%eth0]:21001"),
            Err(RouteError::BadAddress(_))
        ));
        assert!(matches!(
            parse_route("[fd00::1:21001"),
            Err(RouteError::BadAddress(_))
        ));
        // Port forms: out of range, signed, non-numeric, leading zeros.
        assert!(matches!(
            parse_route("10.0.0.5:65536"),
            Err(RouteError::BadPort(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.5:+21001"),
            Err(RouteError::BadPort(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.5:2100x"),
            Err(RouteError::BadPort(_))
        ));
        assert!(matches!(
            parse_route("10.0.0.5:021001"),
            Err(RouteError::BadPort(_))
        ));
    }

    #[test]
    fn stored_forms_round_trip() {
        for text in [
            "10.0.0.5:21001",
            "[fd00::1]:21001",
            "studio.example:21001",
            "[::1]:1",
            "127.0.0.1:65535",
            "studio:65535",
        ] {
            let route = parse_route(text).unwrap();
            let again = parse_route(&route.as_stored())
                .unwrap_or_else(|error| panic!("{text} did not round trip: {error}"));
            assert_eq!(again, route);
        }
    }
}
