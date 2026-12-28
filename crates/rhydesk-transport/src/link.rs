//! One connected session's link (design [direct-p2p.md](../../../docs/design/direct-p2p.md) §1):
//! the byte path a [`crate::Session`] reads and writes, whatever carries it.
//!
//! A link offers exactly what the session code needs and nothing more: a read
//! half and a write half, a read and a write timeout, a shutdown that ends the
//! peer's reads at once, a duplicate for the handles that watch and cut a
//! session, and the peer's address. A link is a TCP stream, or one QUIC stream
//! of a connection behind [`QuicLink`] (task dp1), so the session code never
//! names a socket type of its own.

use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

/// The exporter label and context both ends of a QUIC link use, so they derive
/// the same prologue bytes (design direct-p2p.md §2).
const EXPORTER_LABEL: &[u8] = b"rhYdesk session";
const EXPORTER_CONTEXT: &[u8] = b"rhYdesk session v1";

/// What a QUIC stream behind a [`Link`] must offer, so the session code and the
/// TCP link share one interface. The crate that carries QUIC (rhydesk-quic)
/// implements it; this crate stays free of that dependency.
pub trait QuicLink: Read + Write + Send + Debug {
    /// The address the peer is at.
    fn peer_addr(&self) -> std::io::Result<SocketAddr>;

    /// Shorten or clear the read timeout.
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()>;

    /// The write timeout.
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()>;

    /// End the stream both ways.
    fn shutdown(&self) -> std::io::Result<()>;

    /// Another stream of the same connection, for the watchers and the cut.
    fn duplicate(&self) -> std::io::Result<Box<dyn QuicLink>>;

    /// Open a new stream of the same connection with a send priority (task dp4,
    /// design direct-p2p.md §8): higher priority streams transmit before lower
    /// ones, so input rides above video and clipboard rides below.
    fn side(&self, priority: i32) -> std::io::Result<Box<dyn QuicLink>>;

    /// Accept the next incoming stream of the same connection (task dp4): the
    /// peer's side streams arrive here, tagged by their first byte.
    fn accept_side(&self) -> std::io::Result<Box<dyn QuicLink>>;

    /// The connection's exporter value for this stream's label and context
    /// (design direct-p2p.md §2). Both ends derive the same one, so a man in
    /// the middle who ends QUIC on both sides gets two different ones.
    fn exporter(&self, label: &[u8], context: &[u8]) -> Vec<u8>;
}

/// The byte path of one connected session.
#[derive(Debug)]
pub enum Link {
    /// An ordinary TCP connection.
    Tcp(TcpStream),
    /// One stream of a QUIC connection.
    Quic(Box<dyn QuicLink>),
}

impl Link {
    /// Wrap an established TCP stream as a link.
    pub fn tcp(stream: TcpStream) -> Self {
        Self::Tcp(stream)
    }

    /// Wrap a QUIC stream as a link.
    pub fn quic(stream: impl QuicLink + 'static) -> Self {
        Self::Quic(Box::new(stream))
    }

    /// The TCP stream behind this link, when it is one.
    pub fn as_tcp(&self) -> Option<&TcpStream> {
        match self {
            Self::Tcp(stream) => Some(stream),
            Self::Quic(_) => None,
        }
    }

    /// The QUIC stream behind this link, when it is one.
    pub fn as_quic(&self) -> Option<&dyn QuicLink> {
        match self {
            Self::Quic(stream) => Some(stream.as_ref()),
            Self::Tcp(_) => None,
        }
    }

    /// Bytes the handshake mixes into its prologue (design direct-p2p.md §2):
    /// the QUIC exporter value on a QUIC link, nothing on TCP.
    pub fn prologue_extra(&self) -> Vec<u8> {
        match self {
            Self::Tcp(_) => Vec::new(),
            Self::Quic(stream) => stream.exporter(EXPORTER_LABEL, EXPORTER_CONTEXT),
        }
    }

    /// The address the peer is at.
    pub fn peer_addr(&self) -> SocketAddr {
        match self {
            Self::Tcp(stream) => stream.peer_addr(),
            Self::Quic(stream) => stream.peer_addr(),
        }
        .unwrap_or(SocketAddr::from(([127, 0, 0, 1], 0)))
    }

    /// Shorten or clear the read timeout (task rd26): a short budget wakes a
    /// quiet session often enough to deliver input while the peer is idle.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_read_timeout(timeout),
            Self::Quic(stream) => stream.set_read_timeout(timeout),
        }
    }

    /// The write timeout, for a peer that stops reading.
    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_write_timeout(timeout),
            Self::Quic(stream) => stream.set_write_timeout(timeout),
        }
    }

    /// End the connection both ways: the peer's reads finish at once, so a stop,
    /// a revoke or an expiry lands while the pump is blocked on a send (task
    /// rd22).
    pub fn shutdown(&self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.shutdown(Shutdown::Both),
            Self::Quic(stream) => stream.shutdown(),
        }
    }

    /// Another handle on the same connection, for the watchers and the cut.
    pub fn duplicate(&self) -> std::io::Result<Link> {
        match self {
            Self::Tcp(stream) => Ok(Self::Tcp(stream.try_clone()?)),
            Self::Quic(stream) => Ok(Self::Quic(stream.duplicate()?)),
        }
    }

    /// Open a side stream of the same QUIC connection with a send priority
    /// (task dp4). A TCP connection has one stream and no priorities, so it
    /// answers with the one stream it has: the session never asks for sides on
    /// TCP, and an old viewer never does either.
    pub fn side(&self, priority: i32) -> std::io::Result<Link> {
        match self {
            Self::Tcp(stream) => Ok(Self::Tcp(stream.try_clone()?)),
            Self::Quic(stream) => Ok(Self::Quic(stream.side(priority)?)),
        }
    }

    /// Accept the next incoming side stream of the same QUIC connection
    /// (task dp4). On TCP this is the one stream again.
    pub fn accept_side(&self) -> std::io::Result<Link> {
        match self {
            Self::Tcp(stream) => Ok(Self::Tcp(stream.try_clone()?)),
            Self::Quic(stream) => Ok(Self::Quic(stream.accept_side()?)),
        }
    }

    /// Blocking mode: the session reads and writes without a poll.
    pub fn set_blocking(&self, blocking: bool) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_nonblocking(!blocking),
            Self::Quic(_) => Ok(()),
        }
    }

    /// Never let Nagle hold a frame tail or an input event back.
    pub fn set_nodelay(&self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_nodelay(true),
            Self::Quic(_) => Ok(()),
        }
    }
}

impl Read for Link {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            Self::Quic(stream) => stream.read(buf),
        }
    }
}

impl Write for Link {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            Self::Quic(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.flush(),
            Self::Quic(stream) => stream.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Link;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    fn tcp_pair() -> (Link, Link) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            tx.send(Link::tcp(stream)).unwrap();
        });
        let client = Link::tcp(std::net::TcpStream::connect(addr).unwrap());
        let server = rx.recv().unwrap();
        handle.join().unwrap();
        (client, server)
    }

    #[test]
    fn a_link_reads_and_writes_its_peer() {
        let (mut client, mut server) = tcp_pair();
        client.write_all(b"hello").unwrap();
        client.shutdown().unwrap();
        let mut got = Vec::new();
        server.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"hello");
    }

    #[test]
    fn a_link_reports_the_peer_address_and_a_duplicate() {
        let (client, _server) = tcp_pair();
        assert_eq!(client.peer_addr().ip().to_string(), "127.0.0.1");
        let duplicate = client.duplicate().unwrap();
        assert_eq!(duplicate.peer_addr(), client.peer_addr());
    }

    #[test]
    fn a_short_read_timeout_wakes_a_quiet_link() {
        let (mut client, _server) = tcp_pair();
        client
            .set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();
        let mut buf = [0u8; 8];
        let error = client.read(&mut buf).unwrap_err();
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "a quiet link must wake with a timeout, got {error}"
        );
    }

    #[test]
    fn a_shutdown_ends_the_peer_reads_at_once() {
        let (client, mut server) = tcp_pair();
        client.shutdown().unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(
            server.read(&mut buf).unwrap(),
            0,
            "the peer's read must end"
        );
    }
}
