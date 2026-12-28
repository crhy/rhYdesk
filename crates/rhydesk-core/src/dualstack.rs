//! One port, both stacks, whatever the OS defaults to (task rz2b step 1).
//!
//! A socket bound to `"::"` answers IPv4 dials only when `IPV6_V6ONLY` is off.
//! On Windows it is on by default, and on Linux it follows `bindv6only`, so a
//! plain `TcpListener::bind("::")` silently accepts IPv6 only on some machines -
//! the nine Windows pairing failures. The IPv6 listener therefore sets
//! `IPV6_V6ONLY` explicitly off through `socket2`, and when that single socket
//! cannot be bound the host falls back to two listeners: IPv4 on `0.0.0.0` and
//! IPv6 on `::`.

use std::io;
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};

use socket2::{Domain, Protocol, Socket, Type};

/// The listening backlog, generous enough for a burst of reconnects.
const BACKLOG: i32 = 1024;

/// One or two listeners covering IPv4 and IPv6 on a single port.
#[derive(Debug)]
pub struct Listeners {
    listeners: Vec<TcpListener>,
}

impl Listeners {
    /// Bind `port` for both stacks. `0` asks the OS for an ephemeral port. The
    /// listeners are non-blocking, so an accept loop can poll them; every one
    /// answers IPv4 and IPv6 (the IPv6 socket carries `IPV6_V6ONLY` off, or the
    /// fallback runs two separate-stack listeners).
    pub fn bind(port: u16) -> io::Result<Listeners> {
        let listeners = match dual_stack(port) {
            Ok(listener) => vec![listener],
            Err(_) => fallback_pair(port)?,
        };
        for listener in &listeners {
            listener.set_nonblocking(true)?;
        }
        Ok(Listeners { listeners })
    }

    /// One already-bound listener wrapped the way [`Listeners::bind`] yields
    /// them (non-blocking): the FFI entry that receives a single `TcpListener`
    /// from Dart and the tests that bind their own loopback listener use it.
    pub fn from(listener: TcpListener) -> io::Result<Listeners> {
        listener.set_nonblocking(true)?;
        Ok(Listeners {
            listeners: vec![listener],
        })
    }

    /// The address of the first listener; both carry the same port.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listeners
            .first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no listener"))?
            .local_addr()
    }

    /// Accept from whichever listener has a connection. `WouldBlock` is
    /// returned only when every listener is idle, so a polling loop keeps its
    /// single sleep; a real error from any listener is returned at once.
    pub fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let mut idle = None;
        for listener in &self.listeners {
            match listener.accept() {
                Ok(pair) => return Ok(pair),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    idle = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(idle.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::WouldBlock, "no listener holds a connection")
        }))
    }
}

/// One IPv6 socket answering both stacks: `IPV6_V6ONLY` off explicitly, so an
/// IPv4 dial arrives as a mapped address on Linux and Windows alike.
fn dual_stack(port: u16) -> io::Result<TcpListener> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    socket.listen(BACKLOG)?;
    Ok(socket.into())
}

/// The fallback when one dual-stack socket cannot be bound: an IPv4 listener on
/// `0.0.0.0` and, when the machine has IPv6 at all, a separate IPv6 listener on
/// `::` with `IPV6_V6ONLY` on so the two never collide.
fn fallback_pair(port: u16) -> io::Result<Vec<TcpListener>> {
    let mut listeners = vec![TcpListener::bind(("0.0.0.0", port))?];
    if let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)) {
        if socket.set_only_v6(true).is_ok()
            && socket
                .bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())
                .is_ok()
            && socket.listen(BACKLOG).is_ok()
        {
            listeners.push(socket.into());
        }
    }
    Ok(listeners)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task rz2b step 1: a dual-stack listener answers an IPv4 dial on the same
    /// port, which is what the Windows pairing tests exercise. The dial uses
    /// `127.0.0.1` explicitly, so it is an IPv4 connection even on a machine
    /// whose stack prefers IPv6.
    #[test]
    fn a_dual_stack_listener_answers_an_ipv4_dial_on_the_same_port() {
        use std::io::{ErrorKind, Read, Write};
        use std::time::Duration;
        let listeners = Listeners::bind(0).unwrap();
        let addr = listeners.local_addr().unwrap();
        let dialer =
            std::thread::spawn(move || TcpStream::connect(("127.0.0.1", addr.port())).unwrap());
        // The listener is non-blocking, so wait for the dial to land.
        let (mut stream, peer) = loop {
            match listeners.accept() {
                Ok(pair) => break pair,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("the listener failed: {error}"),
            }
        };
        stream.write_all(b"ping").unwrap();
        let mut buffer = [0u8; 4];
        dialer.join().unwrap().read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"ping");
        // The IPv4 dial was delivered and carried as the plain IPv4 form.
        assert_eq!(
            crate::unmapped(peer).ip(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        );
    }
}
