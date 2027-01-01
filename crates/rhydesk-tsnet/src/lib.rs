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
//!
//! Windows is served by the same pinned library (task rk3m): libtailscale's
//! fd hand-off is a Unix socketpair, so `crates/rhydesk-tsnet/windows/` adds
//! three exports that hand rhYdesk a real Winsock socket over a loopback pair
//! inside the process, and this crate wraps those instead.

#[cfg(all(has_libtailscale, windows))]
use std::ffi::c_longlong;
#[cfg(has_libtailscale)]
use std::ffi::{c_int, CStr, CString};
use std::net::{Ipv4Addr, TcpStream};
#[cfg(all(has_libtailscale, unix))]
use std::os::fd::FromRawFd;
#[cfg(all(has_libtailscale, windows))]
use std::os::windows::io::FromRawSocket;
use std::path::Path;

use thiserror::Error;

/// The libtailscale C API. The pinned source
/// (github.com/tailscale/libtailscale, commit in `libtailscale.pin`) exports
/// these `Tsnet*` symbols from its c-shared build; `tailscale.h` in the same
/// source documents the same surface under `tailscale_*` names, but the
/// compiled library exports the `Tsnet*` ones.
///
/// The `Rhydesk*` ones come from `crates/rhydesk-tsnet/windows/`, copied into
/// the pinned tree by scripts/build-tsnet.sh for GOOS=windows: the Unix
/// socketpair hand-off does not exist there, so those three return a real
/// Winsock socket over a loopback pair instead (task rk3m).
#[cfg(has_libtailscale)]
mod ffi {
    #[cfg(windows)]
    use std::ffi::c_longlong;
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
        /// The node's status as one JSON line (libtailscale's own export): the
        /// `NeedLogin` field is what tells a spent or expired invite from a
        /// server that never answered (task rf11 step 1).
        pub fn TsnetStatusJSON(sd: c_int, json_out: *mut *mut c_char) -> c_int;
        #[cfg(unix)]
        pub fn close(fd: c_int) -> c_int;
        pub fn free(ptr: *mut std::ffi::c_void);
        // The Winsock handles cross as 64-bit integers: a Windows SOCKET is
        // wider than a C int, so a c_int would truncate it (task rk3n step 1).
        // -1 (INVALID_SOCKET) means failure and is never handed over.
        #[cfg(windows)]
        pub fn RhydeskTsnetDialSocket(
            sd: c_int,
            network: *const c_char,
            addr: *const c_char,
        ) -> c_longlong;
        #[cfg(windows)]
        pub fn RhydeskTsnetListenSocket(sd: c_int, port: c_int) -> c_longlong;
        #[cfg(windows)]
        pub fn RhydeskTsnetAcceptSocket(listener: c_longlong, conn_out: *mut c_longlong) -> c_int;
        #[cfg(windows)]
        pub fn RhydeskTsnetCloseListener(listener: c_longlong) -> c_int;
    }
}

/// The one network dialect this crate speaks: tsnet's dial and listen take
/// the network name as a C string.
#[cfg(has_libtailscale)]
const TCP: &CStr = c"tcp";

/// Whether this build carries the embedded mesh client.
pub const AVAILABLE: bool = cfg!(has_libtailscale);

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

/// A joined tsnet node: the handle libtailscale's C API works on. `closed` is
/// atomic so [`Node::shutdown`] and [`Drop`] agree on who closes the handle
/// (task rk3o step 2): the handle exists before the blocking [`up`], and a
/// timeout closes it exactly once.
#[cfg(has_libtailscale)]
pub struct Node {
    sd: c_int,
    closed: std::sync::atomic::AtomicBool,
}

/// How many tsnet handles are open right now (task rk3o step 2): the counter
/// proves the supervisor never holds two handles on one state directory at
/// once. Incremented by [`node`], decremented by [`Node::shutdown`].
#[cfg(has_libtailscale)]
static OPEN_HANDLES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The number of open tsnet handles, for the one-node-per-state test.
#[cfg(has_libtailscale)]
pub fn open_handles() -> usize {
    OPEN_HANDLES.load(std::sync::atomic::Ordering::SeqCst)
}

/// A joined tsnet node (task rd58b): on a platform without libtailscale built
/// for it [`start`] never succeeds, so the stub carries no handle - it only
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
    let node = node(state_dir, hostname, control_url, auth_key)?;
    up(&node)?;
    Ok(node)
}

/// Create the node handle and point it at its state directory, the owner's
/// control plane and the member's key - without the blocking [`up`] (task
/// rk3o step 2). The handle exists before Up, so a caller that gives up on a
/// hung bring-up can close it (cancelling Up) and retry with one handle.
#[cfg(has_libtailscale)]
pub fn node(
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
    OPEN_HANDLES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let node = Node {
        sd,
        closed: std::sync::atomic::AtomicBool::new(false),
    };
    if let Err(error) = node.configure(&dir, &hostname, &control_url, &auth_key) {
        node.shutdown();
        return Err(error);
    }
    Ok(node)
}

/// Bring the node up: blocks until it is registered and has its tailnet
/// address (task rk3o step 2). Cancellation is via [`Node::shutdown`] (which
/// closes the handle, cancelling Up); a caller that gives up on a hung bring-up
/// shuts the node down and retries.
#[cfg(has_libtailscale)]
pub fn up(node: &Node) -> Result<(), TsnetError> {
    // SAFETY: node.sd is this node's live handle; Up does not borrow anything
    // the caller holds.
    let rc = unsafe { ffi::TsnetUp(node.sd) };
    if rc != 0 {
        return Err(TsnetError(errmsg(node.sd)));
    }
    Ok(())
}

/// Start an embedded tailnet node (task rd58b, Windows in task rk3m): on a
/// platform with no libtailscale built for it there is no embedded mesh to
/// join, so this reports the gap plainly rather than faking a node.
#[cfg(not(has_libtailscale))]
pub fn start(
    _state_dir: &Path,
    _hostname: &str,
    _control_url: &str,
    _auth_key: &str,
) -> Result<Node, TsnetError> {
    Err(TsnetError(
        "this build has no embedded mesh client; build libtailscale for this platform".to_string(),
    ))
}

/// As [`start`]: no embedded mesh in this build, so there is no handle.
#[cfg(not(has_libtailscale))]
pub fn node(
    state_dir: &Path,
    hostname: &str,
    control_url: &str,
    auth_key: &str,
) -> Result<Node, TsnetError> {
    start(state_dir, hostname, control_url, auth_key)
}

/// As [`start`]: nothing to bring up in this build.
#[cfg(not(has_libtailscale))]
pub fn up(_node: &Node) -> Result<(), TsnetError> {
    Err(TsnetError(
        "this build has no embedded mesh client".to_string(),
    ))
}

/// No handle is ever open in this build.
#[cfg(not(has_libtailscale))]
pub fn open_handles() -> usize {
    0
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
        // SAFETY: self.sd is this node's live handle and dir outlives the call;
        // TsnetSetDir only copies the string into the server.
        let dir_rc = unsafe { ffi::TsnetSetDir(self.sd, dir.as_ptr()) };
        // SAFETY: self.sd is live and hostname outlives the call; the setter only
        // copies the string into the server.
        let hostname_rc = unsafe { ffi::TsnetSetHostname(self.sd, hostname.as_ptr()) };
        // SAFETY: self.sd is live and control_url outlives the call; the setter
        // only copies the string into the server.
        let control_rc = unsafe { ffi::TsnetSetControlURL(self.sd, control_url.as_ptr()) };
        // SAFETY: self.sd is live and auth_key outlives the call; the setter only
        // copies the string into the server and no log carries it (fd -1 above).
        let auth_rc = unsafe { ffi::TsnetSetAuthKey(self.sd, auth_key.as_ptr()) };
        for rc in [dir_rc, hostname_rc, control_rc, auth_rc] {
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

    /// Whether the node is in the NeedsLogin state (task rf11 step 1): the
    /// control server answered and put the node at the login step - a spent or
    /// expired invite - which is different from a server that never answered.
    /// Read from libtailscale's own status JSON (`"NeedLogin":true`); a status
    /// that cannot be read is `false`, so a caller falls back to its own
    /// unreachable reading.
    pub fn needs_login(&self) -> Result<bool, TsnetError> {
        let mut raw: *mut std::ffi::c_char = std::ptr::null_mut();
        // SAFETY: self.sd is this node's live handle; TsnetStatusJSON writes a
        // NUL-terminated JSON string into raw, allocated by the Go side.
        let rc = unsafe { ffi::TsnetStatusJSON(self.sd, &mut raw) };
        if rc != 0 || raw.is_null() {
            return Err(TsnetError(errmsg(self.sd)));
        }
        // SAFETY: raw points at the NUL-terminated string the Go side wrote.
        let status = unsafe { std::ffi::CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: raw is the C.CString the Go side allocated for this call.
        unsafe { ffi::free(raw.cast()) };
        Ok(status.contains("\"NeedLogin\":true"))
    }

    /// Connect to a tailnet address, `ip:port` on the owner's mesh. The
    /// connection is an ordinary `TcpStream`: on Unix over a socketpair fd, on
    /// Windows over the loopback pair the Go side hands back (task rk3m). No
    /// TUN, no VPN permission.
    pub fn dial_tcp(&self, addr: &str) -> Result<TcpStream, TsnetError> {
        let addr = cstring(addr, "address")?;
        #[cfg(unix)]
        {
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
        #[cfg(windows)]
        {
            // SAFETY: self.sd is this node's live handle and TCP and addr outlive
            // the call; the Go side returns a Winsock SOCKET the tailnet end of the
            // connection owns, and negatives are errors.
            let fd = unsafe { ffi::RhydeskTsnetDialSocket(self.sd, TCP.as_ptr(), addr.as_ptr()) };
            if fd < 0 {
                return Err(TsnetError(errmsg(self.sd)));
            }
            // SAFETY: the Go side keeps the tailnet end alive and forgets the
            // handle when the copy ends; fd is a full 64-bit Winsock SOCKET
            // (INVALID_SOCKET already rejected above), so TcpStream takes the
            // socket over and closes it on drop.
            Ok(unsafe { TcpStream::from_raw_socket(fd as u64) })
        }
    }

    /// Listen for tailnet connections on `port` (the port-only form tsnet's
    /// listen takes, like the echo server in libtailscale's examples).
    pub fn listen_tcp(&self, port: u16) -> Result<Listener, TsnetError> {
        #[cfg(unix)]
        {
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
        #[cfg(windows)]
        {
            // SAFETY: self.sd is this node's live handle and the port is a u16 that
            // i32::from cannot overflow; the Go side returns a Winsock SOCKET this
            // Listener owns until accept or close, and negatives are errors.
            let fd = unsafe { ffi::RhydeskTsnetListenSocket(self.sd, i32::from(port)) };
            if fd < 0 {
                return Err(TsnetError(errmsg(self.sd)));
            }
            Ok(Listener { fd })
        }
    }

    /// Shut the node down through a shared reference (task rk3o step 2): closes
    /// the handle exactly once (the atomic `closed` flag guards it, so [`Drop`]
    /// does not close it again) and decrements the open-handle counter. Closing
    /// a hung node cancels its blocking [`up`].
    pub fn shutdown(&self) {
        if !self.closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // SAFETY: sd is this node's handle; TsnetClose removes it from
            // libtailscale's table and shuts the node down, cancelling a hung Up.
            let _ = unsafe { ffi::TsnetClose(self.sd) };
            OPEN_HANDLES.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Shut the node down, consuming it. Closing twice is harmless: the second
    /// close sees the closed flag and does nothing, and [`Drop`] only closes
    /// when [`shutdown`] has not run.
    pub fn close(self) -> Result<(), TsnetError> {
        self.shutdown();
        Ok(())
    }
}

#[cfg(not(has_libtailscale))]
impl Node {
    /// The node's login state: never, on a build with no embedded mesh.
    pub fn needs_login(&self) -> Result<bool, TsnetError> {
        Err(TsnetError(
            "this build has no embedded mesh client".to_string(),
        ))
    }

    /// The node's tailnet IPv4 address: never, on a build with no embedded
    /// mesh ([`start`] fails before a node exists).
    pub fn ip4(&self) -> Result<Ipv4Addr, TsnetError> {
        Err(TsnetError(
            "this build has no embedded mesh client".to_string(),
        ))
    }

    /// Connect to a tailnet address: no libtailscale is linked here, so this
    /// reports the gap plainly (task rd58b).
    pub fn dial_tcp(&self, _addr: &str) -> Result<TcpStream, TsnetError> {
        Err(TsnetError(
            "this build has no embedded mesh client".to_string(),
        ))
    }

    /// Listen for tailnet connections: as above, no node here.
    pub fn listen_tcp(&self, _port: u16) -> Result<Listener, TsnetError> {
        Err(TsnetError(
            "this build has no embedded mesh client".to_string(),
        ))
    }

    /// Shut the node down: there is nothing to shut on this platform.
    pub fn shutdown(&self) {}

    /// Shut the node down: as above, nothing to shut here.
    pub fn close(self) -> Result<(), TsnetError> {
        Ok(())
    }
}

#[cfg(has_libtailscale)]
impl Drop for Node {
    fn drop(&mut self) {
        // shutdown() guards the atomic flag, so a node already closed by
        // shutdown() or close() is not closed twice here.
        self.shutdown();
    }
}

/// A tailnet listener: on Unix one side of libtailscale's socketpair, closed
/// by closing the fd (which tells libtailscale to tear the listener down); on
/// Windows the handle of the loopback listener the Go side pairs with the
/// tailnet one (task rk3m). The handle is a full Winsock SOCKET on Windows -
/// wider than a C int, so it is kept as a 64-bit integer there (task rk3n).
#[cfg(has_libtailscale)]
pub struct Listener {
    #[cfg(unix)]
    fd: c_int,
    #[cfg(windows)]
    fd: c_longlong,
}

/// A tailnet listener (task rd58b): on a platform with no libtailscale the
/// listener never comes up ([`Node::listen_tcp`] fails) and the stub only
/// exists so the app's embedded-mesh client compiles everywhere.
#[cfg(not(has_libtailscale))]
pub struct Listener;

#[cfg(not(has_libtailscale))]
impl Listener {
    /// Accept the next tailnet connection: never, in this build.
    pub fn accept(&self) -> Result<TcpStream, TsnetError> {
        Err(TsnetError(
            "this build has no embedded mesh client".to_string(),
        ))
    }
}

#[cfg(has_libtailscale)]
impl Listener {
    /// Accept the next tailnet connection as an ordinary `TcpStream`. The
    /// call blocks until one arrives.
    pub fn accept(&self) -> Result<TcpStream, TsnetError> {
        #[cfg(unix)]
        {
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
        #[cfg(windows)]
        {
            let mut fd: c_longlong = 0;
            // SAFETY: self.fd is this listener's handle and fd receives the
            // connection the Go side paired with the next tailnet one.
            let rc = unsafe { ffi::RhydeskTsnetAcceptSocket(self.fd, &mut fd) };
            if rc != 0 {
                return Err(TsnetError(
                    "the listener is gone (no tailnet connection arrived)".to_string(),
                ));
            }
            // SAFETY: the socket belongs to this call; it is a full 64-bit
            // Winsock SOCKET (the Go side rejects INVALID_SOCKET), so TcpStream
            // takes it over and closes it on drop.
            Ok(unsafe { TcpStream::from_raw_socket(fd as u64) })
        }
    }
}

#[cfg(has_libtailscale)]
impl Drop for Listener {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: self.fd is this listener's socketpair fd, owned by the
        // struct; close(2) on it is libtailscale's teardown signal.
        unsafe {
            let _ = ffi::close(self.fd);
        }
        #[cfg(windows)]
        // SAFETY: self.fd is this listener's handle; the Go side closes the
        // tailnet and loopback listeners it owns.
        unsafe {
            let _ = ffi::RhydeskTsnetCloseListener(self.fd);
        }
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
