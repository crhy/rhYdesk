//! The portable rhYdesk core (task rd26): the wire protocol, the plaintext
//! preface, the in-session messages, the route resolver and the host's
//! interface hints — everything the daemon, the CLI and the Flutter FFI bridge
//! share before a session is established.
//!
//! This crate carries no platform backends. It is pure protocol and routing,
//! so the FFI bridge can drive a session in-process without spawning the Unix
//! CLI or the X11 viewer. Platform adapters (capture, input, consent, secure
//! identity storage) live behind [`crate::platform`] and fail explicitly where
//! a backend is unsupported.

pub mod client;
pub mod dualstack;
pub mod iface;
pub mod messages;
pub mod platform;
pub mod preface;
pub mod protocol;
pub mod router;
pub mod routes;
pub use rhydesk_directory::system;

use thiserror::Error;

/// The daemon's default service port (design section 04).
pub const DEFAULT_PORT: u16 = 21001;

/// The concrete address a peer arrived from. The dual-stack `::` listener
/// (task rz2 step 3) delivers an IPv4 client as an IPv4-mapped IPv6 address;
/// logs, warnings and routes carry the plain IPv4 form, which is the address
/// the peer actually has.
pub fn unmapped(addr: std::net::SocketAddr) -> std::net::SocketAddr {
    match addr.ip() {
        std::net::IpAddr::V6(v6) => {
            // ::ffff:a.b.c.d: six zero segments, then 0xffff, then the v4 half.
            let seg = v6.segments();
            if seg[0] == 0
                && seg[1] == 0
                && seg[2] == 0
                && seg[3] == 0
                && seg[4] == 0
                && seg[5] == 0xffff
            {
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                );
                return std::net::SocketAddr::from((v4, addr.port()));
            }
            addr
        }
        _ => addr,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_ipv4_peer_on_the_dual_stack_listener_is_reported_as_plain_ipv4() {
        // "the address the peer actually has": a mapped IPv6 peer carries the
        // plain IPv4 form; a real IPv6 peer is untouched.
        let mapped = std::net::SocketAddr::from((
            std::net::Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001),
            54088,
        ));
        assert_eq!(
            super::unmapped(mapped).ip(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1))
        );
        let native = std::net::SocketAddr::from((
            std::net::Ipv6Addr::new(0xfd10, 0, 0, 0, 0, 0, 0, 5),
            21001,
        ));
        assert_eq!(super::unmapped(native), native);
    }
}

/// Failures of the portable core. The daemon and the CLI each map this onto
/// their own error type (the `From` impls live in those crates), so a moved
/// module keeps its original error surface for its callers.
#[derive(Debug, Error)]
pub enum CoreError {
    /// The underlying stream or file failed at the IO layer.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The authenticated transport failed.
    #[error("transport failed: {0}")]
    Transport(#[from] rhydesk_transport::TransportError),
    /// The outgoing computer list refused or could not be written.
    #[error(transparent)]
    Computers(#[from] rhydesk_directory::ComputersError),
    /// A wire message or preface was malformed or unexpected.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// An input value was out of range or malformed.
    #[error("invalid input: {0}")]
    Argument(String),
    /// A JSON message could not be parsed or written.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub use protocol::{hex_decode, hex_encode};
