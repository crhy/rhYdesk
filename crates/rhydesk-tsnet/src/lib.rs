//! The embedded mesh client (task rd58a, issue #26): Tailscale's tsnet,
//! embedded in the rhYdesk process through libtailscale's C API.
//!
//! The owner rule (rhY 2026-12-21): the Android app has Headscale built in -
//! no Tailscale app, no VPN permission, no third-party coordination server.
//! tsnet gives the app a userspace tailnet node inside its own process: no
//! TUN device, no system VPN, and the control URL is whatever the owner's
//! directory says (the owner PC's own Headscale). Everything is pinned: the
//! libtailscale commit and its sha256 in `libtailscale.pin`, the Go toolchain
//! and the NDK clang in `scripts/build-tsnet.sh`, the results in
//! `docs/design/embedded-mesh.md`.
//!
//! Two rules shape this API:
//!
//! - **No keys in logs.** libtailscale's logger can print node information,
//!   so [`start`] points it at fd -1 (discard) before the node comes up;
//!   nothing this crate prints or returns contains the auth key, and the
//!   error messages libtailscale produces never echo it either.
//! - **Userspace only.** [`Node::dial_tcp`] and [`Node::listen_tcp`] hand
//!   back ordinary `std::net` types over socketpair fds, so the app needs no
//!   permission the system VPN would demand.

#[cfg(has_libtailscale)]
use std::ffi::{c_int, CStr, CString};
use std::net::{Ipv4Addr, TcpStream};
#[cfg(has_libtailscale)]
use std::os::fd::FromRawFd;
use std::path::Path;

use thiserror::Error;

/// The libtailscale C API. The pinned source
/// (github.com/tailscale/libtailscale, commit in `libtailscale.pin`) exports
/// these `Tsnet*` symbols from its c-shared build; `tailscale.h` in the same
/// source documents the same surface under `tailscale_*` names, but the
/// compiled library exports the `Tsnet*` ones.
///
/// The whole module is unix-only (task rd58b): libtailscale's socketpair fds
/// are a `std::os::fd` concept, which does not exist on windows, and no
/// libtailscale ABI is built for it yet (`scripts/build-tsnet.sh` maps the
/// four unix ABIs). On every other platform the crate compiles against
/// honest stubs that report the gap plainly - the owner rule's home is the
/// Android app, and a desktop build never phones a mesh it does not have.
#[cfg(has_libtailscale)]
mod ffi {
    use std::ffi::{c_char, c_int};

    extern "C" {
        pub fn TsnetNewServer() -> c_int;
        pub fn TsnetUp(sd: c_int) -> c_int;
        pub fn TsnetClose(sd: c_int) -> c_int;
        pub fn TsnetGetIps(sd: c_int, buf: *mut c_char, buflen: usize) -> c_int;
        pub fn TsnetErrmsg(sd: c_int, buf: *mut c_char, buflen: usize) -> c_int;
        pub fn TsnetListen(
            sd: c_int,
            network: *const c_char,
            addr: *const c_char,
            listener_out: *mut c_int,
        ) -> c_int;
        pub fn TsnetAccept(listener: c_int, conn_out: *mut c_int) -> c_int;
        pub fn TsnetDial(
            sd: c_int,
            network: *const c_char,
            addr: *const c_char,
            conn_out: *mut c_int,
        ) -> c_int;
        pub fn TsnetSetDir(sd: c_int, dir: *const c_char) -> c_int;
        pub fn TsnetSetHostname(sd: c_int, hostname: *const c_char) -> c_int;
        pub fn TsnetSetAuthKey(sd: c_int, authkey: *const c_char) -> c_int;
        pub fn TsnetSetControlURL(sd: c_int, url: *const c_char) -> c_int;
        pub fn TsnetSetLogFD(sd: c_int, fd: c_int) -> c_int;
        pub fn close(fd: c_int) -> c_int;
    }
}

/// The one network dialect this crate speaks: tsnet's dial and listen take
/// the network name as a C string.
#[cfg(has_libtailscale)]
const TCP: &CStr = c"tcp";

/// A libtailscale failure. The message comes from libtailscale's own error
/// record (`TsnetErrmsg`), which never contains the auth key.
#[derive(Debug, Error)]
#[error("libtailscale: {0}")]
pub struct TsnetError(pub String);

/// libtailscale's last error for `sd`, NUL-terminated into a fixed buffer.
#[cfg(has_libtailscale)]
fn errmsg(sd: c_int) -> String {
    let mut buf = [0u8; 1024];
    // SAFETY: buf outlives the call and buflen is its length; libtailscale
    // always NUL-terminates what it writes.
    let rc = unsafe { ffi::TsnetErrmsg(sd, buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return format!("libtailscale error (errmsg returned {rc})");
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// A NUL-containing argument is rejected before any FFI call: CString would
/// truncate silently, and a truncated control URL is worse than an error.
#[cfg(has_libtailscale)]
fn cstring(value: &str, what: &str) -> Result<CString, TsnetError> {
    CString::new(value).map_err(|_| TsnetError(format!("the {what} contains a NUL byte")))
}

/// A joined tsnet node: the handle libtailscale's C API works on.
#[cfg(has_libtailscale)]
pub struct Node {
    sd: c_int,
    closed: bool,
}

/// A joined tsnet node (task rd58b): on a platform without a unix socket
/// hand-off [`start`] never succeeds, so the stub carries no handle - it only
/// exists so the app's embedded-mesh client compiles everywhere.
#[cfg(not(has_libtailscale))]
pub struct Node;

/// Start an embedded tailnet node and wait until it is connected.
///
/// `state_dir` is the node's private state directory (its node key lives
/// there); `hostname` is the name the node shows on the owner's mesh;
/// `control_url` is the owner's own Headscale - never a third-party server;
/// `auth_key` is the owner's single-use preauth key for this member. The key
/// is never logged: libtailscale's logger is pointed at fd -1 (discard)
/// before the node starts.
#[cfg(has_libtailscale)]
pub fn start(
    state_dir: &Path,
    hostname: &str,
    control_url: &str,
    auth_key: &str,
) -> Result<Node, TsnetError> {
    let dir = cstring(&state_dir.to_string_lossy(), "state directory")?;
    let hostname = cstring(hostname, "hostname")?;
    let control_url = cstring(control_url, "control URL")?;
    let auth_key = cstring(auth_key, "auth key")?;

    // SAFETY: TsnetNewServer takes no arguments and returns a fresh handle
    // (positive) or an error code; there is no precondition to violate.
    let sd = unsafe { ffi::TsnetNewServer() };
    if sd <= 0 {
        return Err(TsnetError(format!("tsnet_new_server returned {sd}")));
    }
    let node = Node { sd, closed: false };
    if let Err(error) = node.configure(&dir, &hostname, &control_url, &auth_key) {
        let _ = node.close();
        return Err(error);
    }
    // Up blocks until the node is registered and has its tailnet address;
    // cancellation is via close (libtailscale's TODO in TsnetUp).
    // SAFETY: sd is this node's live handle; Up does not borrow anything the
    // caller holds.
    let rc = unsafe { ffi::TsnetUp(sd) };
    if rc != 0 {
        let error = TsnetError(errmsg(sd));
        let _ = node.close();
        return Err(error);
    }
    Ok(node)
}

/// Start an embedded tailnet node (task rd58b): on a platform without a unix
/// socket hand-off there is no embedded mesh to join - libtailscale's fds are
/// a `std::os::fd` concept - so this reports the gap plainly rather than
/// faking a node. The owner rule's home is the Android app; a desktop build
/// still compiles, it just has no mesh here.
#[cfg(not(has_libtailscale))]
pub fn start(
    _state_dir: &Path,
    _hostname: &str,
    _control_url: &str,
    _auth_key: &str,
) -> Result<Node, TsnetError> {
    Err(TsnetError(
        "this platform has no embedded mesh; the app joins the owner's mesh on Android".to_string(),
    ))
}

#[cfg(has_libtailscale)]
impl Node {
    /// Point the handle at its state directory, the owner's control plane and
    /// the member's key, and silence libtailscale's logger (the no-keys-in-
    /// logs rule: fd -1 discards every log line).
    fn configure(
        &self,
        dir: &CStr,
        hostname: &CStr,
        control_url: &CStr,
        auth_key: &CStr,
    ) -> Result<(), TsnetError> {
        // SAFETY: sd is this node's live handle and each CStr outlives its
        // call; the setters only copy the strings into the server.
        for rc in [
            unsafe { ffi::TsnetSetDir(self.sd, dir.as_ptr()) },
            unsafe { ffi::TsnetSetHostname(self.sd, hostname.as_ptr()) },
            unsafe { ffi::TsnetSetControlURL(self.sd, control_url.as_ptr()) },
            unsafe { ffi::TsnetSetAuthKey(self.sd, auth_key.as_ptr()) },
        ] {
            if rc != 0 {
                return Err(TsnetError(errmsg(self.sd)));
            }
        }
        // SAFETY: fd -1 is libtailscale's documented "discard all logging";
        // it must be set before the first start, which Up below performs.
        let rc = unsafe { ffi::TsnetSetLogFD(self.sd, -1) };
        if rc != 0 {
            return Err(TsnetError(errmsg(self.sd)));
        }
        Ok(())
    }

    /// The node's tailnet IPv4 address (the 100.64.0.0/10 range the owner's
    /// mesh serves). Fails while the node has no address yet.
    pub fn ip4(&self) -> Result<Ipv4Addr, TsnetError> {
        let mut buf = [0u8; 128];
        // SAFETY: buf outlives the call and buflen is its length; the address
        // list libtailscale writes is far shorter than 128 bytes and always
        // NUL-terminated.
        let rc = unsafe { ffi::TsnetGetIps(self.sd, buf.as_mut_ptr().cast(), buf.len()) };
        if rc != 0 {
            return Err(TsnetError(errmsg(self.sd)));
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        parse_ipv4(&buf[..end])
            .ok_or_else(|| TsnetError("the node has no tailnet IPv4 address yet".into()))
    }

    /// Connect to a tailnet address, `ip:port` on the owner's mesh. The
    /// connection is an ordinary `TcpStream` over a socketpair fd: no TUN, no
    /// VPN permission.
    pub fn dial_tcp(&self, addr: &str) -> Result<TcpStream, TsnetError> {
        let addr = cstring(addr, "address")?;
        let mut fd: c_int = 0;
        // SAFETY: self.sd is a live handle, TCP and addr outlive the call and
        // fd receives the connection libtailscale allocates.
        let rc = unsafe { ffi::TsnetDial(self.sd, TCP.as_ptr(), addr.as_ptr(), &mut fd) };
        if rc != 0 {
            return Err(TsnetError(errmsg(self.sd)));
        }
        // SAFETY: TsnetDial transfers ownership of fd to the caller; it is a
        // socket fd (a socketpair end), so TcpStream takes it over and closes
        // it on drop.
        Ok(unsafe { TcpStream::from_raw_fd(fd) })
    }

    /// Listen for tailnet connections on `port` (the port-only form tsnet's
    /// listen takes, like the echo server in libtailscale's examples).
    pub fn listen_tcp(&self, port: u16) -> Result<Listener, TsnetError> {
        let addr = cstring(&format!(":{port}"), "listen address")?;
        let mut fd: c_int = 0;
        // SAFETY: self.sd is a live handle, TCP and addr outlive the call and
        // fd receives the listener libtailscale allocates.
        let rc = unsafe { ffi::TsnetListen(self.sd, TCP.as_ptr(), addr.as_ptr(), &mut fd) };
        if rc != 0 {
            return Err(TsnetError(errmsg(self.sd)));
        }
        Ok(Listener { fd })
    }

    /// Shut the node down. Closing twice is harmless: the second close sees
    /// an invalid handle and reports it as an error, and [`Drop`] only closes
    /// when this has not run.
    pub fn close(mut self) -> Result<(), TsnetError> {
        self.closed = true;
        // SAFETY: sd is this node's handle; TsnetClose removes it from
        // libtailscale's table and shuts the node down.
        let rc = unsafe { ffi::TsnetClose(self.sd) };
        if rc == 0 {
            Ok(())
        } else {
            Err(TsnetError(format!("tsnet_close returned {rc}")))
        }
    }
}

#[cfg(not(has_libtailscale))]
impl Node {
    /// The node's tailnet IPv4 address: never, on a platform with no embedded
    /// mesh ([`start`] fails before a node exists).
    pub fn ip4(&self) -> Result<Ipv4Addr, TsnetError> {
        Err(TsnetError("this platform has no embedded mesh".to_string()))
    }

    /// Connect to a tailnet address: the socketpair fd hand-off is a unix
    /// concept, so this platform reports the gap plainly (task rd58b).
    pub fn dial_tcp(&self, _addr: &str) -> Result<TcpStream, TsnetError> {
        Err(TsnetError("this platform has no embedded mesh".to_string()))
    }

    /// Listen for tailnet connections: as above, no fd hand-off here.
    pub fn listen_tcp(&self, _port: u16) -> Result<Listener, TsnetError> {
        Err(TsnetError("this platform has no embedded mesh".to_string()))
    }

    /// Shut the node down: there is nothing to shut on this platform.
    pub fn close(self) -> Result<(), TsnetError> {
        Ok(())
    }
}

#[cfg(has_libtailscale)]
impl Drop for Node {
    fn drop(&mut self) {
        if !self.closed {
            // SAFETY: sd is still this node's handle; closing an already-
            // removed handle is a no-op error, never a double free.
            let _ = unsafe { ffi::TsnetClose(self.sd) };
        }
    }
}

/// A tailnet listener: one side of libtailscale's socketpair, closed by
/// closing the fd (which tells libtailscale to tear the listener down).
#[cfg(has_libtailscale)]
pub struct Listener {
    fd: c_int,
}

/// A tailnet listener (task rd58b): the socketpair fd hand-off is a unix
/// concept, so on every other platform the listener never comes up
/// ([`Node::listen_tcp`] fails) and the stub only exists so the app's
/// embedded-mesh client compiles everywhere.
#[cfg(not(has_libtailscale))]
pub struct Listener;

#[cfg(has_libtailscale)]
impl Listener {
    /// Accept the next tailnet connection as an ordinary `TcpStream`. The
    /// call blocks until one arrives.
    pub fn accept(&self) -> Result<TcpStream, TsnetError> {
        let mut fd: c_int = 0;
        // SAFETY: self.fd is this listener's socketpair fd and fd receives
        // the connection libtailscale allocates.
        let rc = unsafe { ffi::TsnetAccept(self.fd, &mut fd) };
        if rc != 0 {
            return Err(TsnetError(format!(
                "tsnet_accept returned {rc} (the listener is gone)"
            )));
        }
        // SAFETY: TsnetAccept transfers ownership of fd to the caller; it is
        // a socket fd, so TcpStream takes it over and closes it on drop.
        Ok(unsafe { TcpStream::from_raw_fd(fd) })
    }
}

#[cfg(has_libtailscale)]
impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: self.fd is this listener's socketpair fd, owned by the
        // struct; close(2) on it is libtailscale's teardown signal.
        let _ = unsafe { ffi::close(self.fd) };
    }
}

/// The node's tailnet IPv4 address is the first entry of libtailscale's
/// comma-separated address list (`ip4,ip6`, well-formed by contract). An
/// empty or malformed entry yields `None` rather than a panic.
///
/// Unix-only with [`Node::ip4`], the one caller: on a platform without an
/// embedded mesh there is no address list to parse, and the parser is not
/// dead code kept alive by its tests alone.
#[cfg(any(has_libtailscale, test))]
fn parse_ipv4(list: &[u8]) -> Option<Ipv4Addr> {
    let text = std::str::from_utf8(list).ok()?;
    let first = text.split(',').next()?;
    if first.is_empty() {
        return None;
    }
    first.parse().ok()
}

// The parser's tests live with the parser: unix-only, where the code that
// uses it is (task rd58b).
#[cfg(test)]
mod tests {
    use super::*;

    // The design rule (docs/design/embedded-mesh.md): the node reports its
    // tailnet address as the first entry of libtailscale's comma-separated
    // address list, and parsing it never panics on unexpected input.
    #[test]
    fn the_tailnet_ipv4_is_the_first_address_of_the_comma_separated_list() {
        assert_eq!(
            parse_ipv4(b"100.64.0.7,fd7a:115c:a1e0::7"),
            Some(Ipv4Addr::new(100, 64, 0, 7))
        );
    }

    #[test]
    fn an_unjoined_node_reports_the_unspecified_address() {
        assert_eq!(parse_ipv4(b"0.0.0.0,::"), Some(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn a_malformed_address_list_never_panics() {
        assert_eq!(parse_ipv4(b""), None);
        assert_eq!(parse_ipv4(b"not-an-ip,::"), None);
        assert_eq!(parse_ipv4(b","), None);
    }
}
