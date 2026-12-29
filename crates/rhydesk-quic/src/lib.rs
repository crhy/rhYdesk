//! The QUIC link (design [direct-p2p.md](../../../docs/design/direct-p2p.md) §1):
//! one `quinn` connection over UDP, behind the same interface the TCP session
//! already uses.
//!
//! `quinn` is async and the rest of rhYdesk is not, so this crate owns one
//! tokio runtime on one thread of its own and hands out blocking streams: a
//! reader task pushes records into a channel, a writer task drains one, and the
//! caller never touches the runtime. A read that waits past its timeout is
//! [`std::io::ErrorKind::WouldBlock`], the same wake the TCP link gives, so the
//! session pump works unchanged on both.
//!
//! The certificate proves nothing by itself (design §2): the session runs the
//! existing Noise handshake over the first stream and mixes the QUIC exporter
//! value into its prologue, so a man in the middle with two different exporter
//! values fails the handshake.

use std::future::Future;
use std::io::{IoSliceMut, Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

pub mod candidates;
pub mod knock;
pub mod opening;
pub use candidates::{sanitize, SendBudget, MAX_CANDIDATES, MAX_SENDS_PER_LIST};
pub use knock::{KnockFilter, KnockKey, SystemClock};
pub use opening::{Opener, FIRST_PHASE_MS, OPEN_INTERVAL_MS, OPEN_MAX_MS, SLOW_PHASE_MS};

use quinn::crypto::rustls::QuicClientConfig;
use quinn::{
    AsyncTimer, AsyncUdpSocket, ClientConfig, Connection, Endpoint, RecvStream, Runtime,
    SendStream, ServerConfig, TransportConfig, UdpPoller,
};

/// The runtime every QUIC operation runs on: one thread of its own, built once
/// for the process. The rest of the program never sees it.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the QUIC runtime builds")
    })
}

/// The runtime handle quinn drives its sockets and timers with: this crate's
/// own runtime, so the endpoint drivers, timers and socket polls live on the
/// one thread of its own and never compete with the process's global tokio
/// runtime. On quinn's `TokioRuntime` every endpoint driver task lands on the
/// global runtime, and under a saturated machine - a full workspace test run,
/// a busy daemon - those workers thrash: a handshake waits past the idle
/// timeout and dies with `TimedOut` (task rf1). Spawning on `runtime()` keeps
/// QUIC self-contained, as the crate doc says it is.
fn quinn_runtime() -> Arc<dyn Runtime> {
    Arc::new(OwnRuntime)
}

#[derive(Debug)]
struct OwnRuntime;

impl Runtime for OwnRuntime {
    fn new_timer(&self, t: std::time::Instant) -> Pin<Box<dyn AsyncTimer>> {
        Box::pin(OwnTimer(tokio::time::sleep_until(t.into())))
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        runtime().spawn(future);
    }

    fn wrap_udp_socket(&self, sock: UdpSocket) -> std::io::Result<Arc<dyn AsyncUdpSocket>> {
        Ok(Arc::new(OwnSocket {
            inner: quinn::udp::UdpSocketState::new((&sock).into())?,
            io: tokio::net::UdpSocket::from_std(sock)?,
        }))
    }

    fn now(&self) -> std::time::Instant {
        tokio::time::Instant::now().into_std()
    }
}

/// A sleep as quinn's timer: `Sleep` is `!Unpin`, so the projection is the
/// field itself - a single-field newtype with no `Drop` and no self-reference.
#[derive(Debug)]
struct OwnTimer(tokio::time::Sleep);

impl AsyncTimer for OwnTimer {
    fn reset(self: Pin<&mut Self>, t: std::time::Instant) {
        // A single-field newtype with no `Drop`: the pin projects straight
        // through to the `Sleep` field, which is `!Unpin`.
        let pinned: Pin<&mut tokio::time::Sleep> =
            unsafe { Pin::new_unchecked(&mut self.get_unchecked_mut().0) };
        pinned.reset(t.into());
    }

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        let pinned: Pin<&mut tokio::time::Sleep> =
            unsafe { Pin::new_unchecked(&mut self.get_unchecked_mut().0) };
        Future::poll(pinned, cx)
    }
}

#[derive(Debug)]
struct OwnSocket {
    inner: quinn::udp::UdpSocketState,
    io: tokio::net::UdpSocket,
}

impl AsyncUdpSocket for OwnSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(OwnPoller { sock: self })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> std::io::Result<()> {
        self.io.try_io(tokio::io::Interest::WRITABLE, || {
            self.inner.send((&self.io).into(), transmit)
        })
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<std::io::Result<usize>> {
        loop {
            match self.io.poll_recv_ready(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
            if let Ok(count) = self.io.try_io(tokio::io::Interest::READABLE, || {
                self.inner.recv((&self.io).into(), bufs, meta)
            }) {
                return Poll::Ready(Ok(count));
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.io.local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_gso_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.gro_segments()
    }
}

#[derive(Debug)]
struct OwnPoller {
    sock: Arc<OwnSocket>,
}

impl UdpPoller for OwnPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        this.sock.io.poll_send_ready(cx)
    }
}

/// A self-signed certificate for one endpoint: QUIC needs one, and the Noise
/// handshake over the first stream is what authenticates the peer (design §2).
fn self_signed() -> (
    quinn::rustls::pki_types::CertificateDer<'static>,
    quinn::rustls::pki_types::PrivateKeyDer<'static>,
) {
    let key = rcgen::KeyPair::generate().expect("the QUIC signing key generates");
    let params = rcgen::CertificateParams::new(vec!["rhYdesk".to_string()])
        .expect("the certificate parameters build");
    let cert = params.self_signed(&key).expect("the certificate signs");
    (
        quinn::rustls::pki_types::CertificateDer::from(cert.der().to_vec()),
        quinn::rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der())
            .expect("the signing key encodes"),
    )
}

/// The server configuration: one certificate, the ring provider, and a transport
/// that keeps the path alive (design §7: keep-alive every 15 s while idle).
fn server_config() -> ServerConfig {
    let (cert, key) = self_signed();
    let mut config = ServerConfig::with_single_cert(vec![cert], key)
        .expect("the QUIC server config accepts the certificate");
    let mut transport = TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(15)));
    transport.congestion_controller_factory(congestion_factory());
    config.transport = Arc::new(transport);
    config
}

/// The sender's congestion controller, so the harness can compare the three
/// quinn ships by the numbers the design §8 asks for. Cubic is the default.
fn congestion_factory() -> Arc<dyn quinn::congestion::ControllerFactory + Send + Sync + 'static> {
    match std::env::var("RHYDESK_CONGESTION").as_deref() {
        Ok("newreno") => Arc::new(quinn::congestion::NewRenoConfig::default()),
        Ok("bbr") => Arc::new(quinn::congestion::BbrConfig::default()),
        _ => Arc::new(quinn::congestion::CubicConfig::default()),
    }
}

/// The client trusts the peer's certificate because the Noise handshake over
/// the first stream authenticates it, not the certificate (design §2).
fn client_config() -> ClientConfig {
    let crypto = quinn::rustls::ClientConfig::builder_with_provider(Arc::new(
        #[allow(deprecated)]
        {
            quinn::rustls::crypto::ring::default_provider()
        },
    ))
    .with_safe_default_protocol_versions()
    .expect("the ring provider supports the default versions")
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(AcceptPeerCertificate))
    .with_no_client_auth();
    ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(crypto).expect("the QUIC client config builds"),
    ))
}

/// Accept whatever certificate the peer presents: the Noise handshake that
/// follows on the first stream is the authentication (design §2).
#[derive(Debug)]
struct AcceptPeerCertificate;

impl quinn::rustls::client::danger::ServerCertVerifier for AcceptPeerCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &quinn::rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[quinn::rustls::pki_types::CertificateDer<'_>],
        _server_name: &quinn::rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: quinn::rustls::pki_types::UnixTime,
    ) -> Result<quinn::rustls::client::danger::ServerCertVerified, quinn::rustls::Error> {
        Ok(quinn::rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &quinn::rustls::pki_types::CertificateDer<'_>,
        _dss: &quinn::rustls::DigitallySignedStruct,
    ) -> Result<quinn::rustls::client::danger::HandshakeSignatureValid, quinn::rustls::Error> {
        Ok(quinn::rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &quinn::rustls::pki_types::CertificateDer<'_>,
        _dss: &quinn::rustls::DigitallySignedStruct,
    ) -> Result<quinn::rustls::client::danger::HandshakeSignatureValid, quinn::rustls::Error> {
        Ok(quinn::rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<quinn::rustls::SignatureScheme> {
        #[allow(deprecated)]
        quinn::rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// One QUIC stream, blocking, for the session's reads and writes.
#[derive(Debug)]
pub struct QuicStream {
    connection: Connection,
    /// Shared by every duplicate of this stream: a duplicate is another handle
    /// on the same stream, as a TCP duplicate's clone is on the same socket, so
    /// the session's watcher and the session itself read and write one stream.
    read: std::sync::Arc<std::sync::Mutex<mpsc::Receiver<Vec<u8>>>>,
    write: tokio::sync::mpsc::Sender<Command>,
    finish: tokio::sync::mpsc::Sender<()>,
    /// Signalled when the writer task ends, so a shutdown waits for the queued
    /// writes to reach the wire before the connection closes.
    done: std::sync::Arc<std::sync::Mutex<mpsc::Receiver<()>>>,
    read_timeout: Option<Duration>,
    /// Bytes of a record larger than the last read buffer, kept for the next.
    pending: Vec<u8>,
    closed: bool,
}

impl QuicStream {
    /// Set the read timeout: a wait past it is [`WouldBlock`], the wake the
    /// session pump already handles. `None` means the read waits as long as the
    /// stream lasts - what the session's socket watcher wants, since a quiet
    /// session stream carries nothing and must not end the session.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// End the stream both ways: the connection closes, so the peer's reads
    /// finish at once. A duplicate's shutdown ends the whole connection, as a
    /// TCP duplicate's shutdown does (task rd22), so the hub's cut reaches the
    /// session's own stream, not just the duplicate it shuts down.
    pub fn shutdown(&self) -> std::io::Result<()> {
        let _ = self.finish.blocking_send(());
        // Wait for the writer task to drain the queued writes and finish the
        // stream, so the connection close does not drop them (quinn sends no
        // more data once closed).
        let _ = self
            .done
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        self.connection
            .close(quinn::VarInt::from_u32(0), b"rhYdesk session closed");
        Ok(())
    }

    /// The address the peer is at.
    pub fn peer_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        Ok(self.connection.remote_address())
    }

    /// Another handle on this stream, for the watchers and the cut (task dp4):
    /// the same stream, so the session's watcher reads the records the session
    /// itself wrote, as a TCP duplicate's clone does on the same socket.
    pub fn duplicate(&self) -> std::io::Result<QuicStream> {
        Ok(QuicStream {
            connection: self.connection.clone(),
            read: std::sync::Arc::clone(&self.read),
            write: self.write.clone(),
            finish: self.finish.clone(),
            done: std::sync::Arc::clone(&self.done),
            read_timeout: self.read_timeout,
            pending: Vec::new(),
            closed: false,
        })
    }

    /// A new stream of the same connection with a send priority (task dp4,
    /// design direct-p2p.md §8): higher priority streams transmit their buffered
    /// data before lower ones, so input rides above video and clipboard below.
    pub fn side(&self, priority: i32) -> std::io::Result<QuicStream> {
        let connection = self.connection.clone();
        let (send, recv) = runtime()
            .block_on(async { connection.open_bi().await })
            .map_err(std::io::Error::other)?;
        // The priority is set before any write: quinn schedules locally buffered
        // data by priority, and a stream with pending data only changes once
        // that data has gone.
        let _ = send.set_priority(priority);
        Ok(bridge(connection, send, recv))
    }

    /// Accept the next incoming stream of the same connection (task dp4): the
    /// peer's side streams (input, clipboard) arrive here.
    pub fn accept_side(&self) -> std::io::Result<QuicStream> {
        let connection = self.connection.clone();
        let (send, recv) = runtime()
            .block_on(async { connection.accept_bi().await })
            .map_err(std::io::Error::other)?;
        Ok(bridge(connection, send, recv))
    }

    /// The connection's exporter value for this label and context.
    pub fn exporter(&self, label: &[u8], context: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 32];
        let connection = self.connection.clone();
        if connection
            .export_keying_material(&mut out, label, context)
            .is_err()
        {
            out.clear();
        }
        out
    }
}

impl rhydesk_transport::QuicLink for QuicStream {
    fn peer_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        QuicStream::peer_addr(self)
    }

    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        QuicStream::set_read_timeout(self, timeout);
        Ok(())
    }

    fn set_write_timeout(&mut self, _timeout: Option<Duration>) -> std::io::Result<()> {
        Ok(())
    }

    fn shutdown(&self) -> std::io::Result<()> {
        QuicStream::shutdown(self)
    }

    fn duplicate(&self) -> std::io::Result<Box<dyn rhydesk_transport::QuicLink>> {
        Ok(Box::new(QuicStream::duplicate(self)?))
    }

    fn side(&self, priority: i32) -> std::io::Result<Box<dyn rhydesk_transport::QuicLink>> {
        Ok(Box::new(QuicStream::side(self, priority)?))
    }

    fn accept_side(&self) -> std::io::Result<Box<dyn rhydesk_transport::QuicLink>> {
        Ok(Box::new(QuicStream::accept_side(self)?))
    }

    fn exporter(&self, label: &[u8], context: &[u8]) -> Vec<u8> {
        QuicStream::exporter(self, label, context)
    }
}

impl Read for QuicStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.pending.is_empty() {
            let take = self.pending.len().min(buf.len());
            buf[..take].copy_from_slice(&self.pending[..take]);
            self.pending.drain(..take);
            return Ok(take);
        }
        if self.closed {
            return Ok(0);
        }
        // A stream that never set a timeout keeps the bridge's default; `None`
        // from `set_read_timeout` waits as long as the stream lasts, which is
        // what a session's socket watcher wants on a quiet session stream.
        enum Waited {
            Data(Vec<u8>),
            Timeout,
            End,
        }
        let waited = match self.read_timeout {
            Some(timeout) => match self.read.lock().unwrap().recv_timeout(timeout) {
                Ok(record) => Waited::Data(record),
                Err(mpsc::RecvTimeoutError::Timeout) => Waited::Timeout,
                Err(mpsc::RecvTimeoutError::Disconnected) => Waited::End,
            },
            None => match self.read.lock().unwrap().recv() {
                Ok(record) => Waited::Data(record),
                Err(_) => Waited::End,
            },
        };
        match waited {
            Waited::Data(mut record) => {
                let take = record.len().min(buf.len());
                buf[..take].copy_from_slice(&record[..take]);
                if take < record.len() {
                    self.pending = record.split_off(take);
                }
                Ok(take)
            }
            Waited::Timeout => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "read timeout",
            )),
            Waited::End => {
                self.closed = true;
                Ok(0)
            }
        }
    }
}

impl Write for QuicStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the stream is closed",
            ));
        }
        self.write
            .blocking_send(Command::Write(buf.to_vec()))
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the stream is closed")
            })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// How long a bridged stream waits when nothing set a timeout of its own.
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// What the writer task of a bridged stream is asked to do, in order.
enum Command {
    Write(Vec<u8>),
}

/// Bridge one quinn bidi stream into a blocking [`QuicStream`] on the runtime.
fn bridge(connection: Connection, send: SendStream, mut recv: RecvStream) -> QuicStream {
    let (read_tx, read_rx) = mpsc::channel();
    let (write_tx, mut write_rx) = tokio::sync::mpsc::channel::<Command>(64);
    let (finish_tx, mut finish_rx) = tokio::sync::mpsc::channel::<()>(1);
    let (done_tx, done_rx) = mpsc::channel();

    runtime().spawn(async move {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match recv.read(&mut buffer).await {
                Ok(Some(count)) => {
                    if read_tx.send(buffer[..count].to_vec()).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
    });

    runtime().spawn(async move {
        let mut send = send;
        loop {
            let command = tokio::select! {
                biased;
                command = write_rx.recv() => command,
                _ = finish_rx.recv() => None,
            };
            match command {
                Some(Command::Write(bytes)) => {
                    if send.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                _ => {
                    let _ = send.finish();
                    break;
                }
            }
        }
        let _ = done_tx.send(());
    });

    QuicStream {
        connection,
        read: std::sync::Arc::new(std::sync::Mutex::new(read_rx)),
        write: write_tx,
        finish: finish_tx,
        done: std::sync::Arc::new(std::sync::Mutex::new(done_rx)),
        read_timeout: Some(DEFAULT_READ_TIMEOUT),
        pending: Vec::new(),
        closed: false,
    }
}

/// A UDP listener on one port, answering both stacks: incoming QUIC streams
/// arrive as [`QuicStream`]s through [`UdpListener::next`].
#[derive(Debug)]
pub struct UdpListener {
    rx: mpsc::Receiver<QuicStream>,
}

impl UdpListener {
    /// The next incoming stream, if one has arrived.
    pub fn next(&self) -> Option<QuicStream> {
        self.rx.try_recv().ok()
    }
}

/// Listen on UDP at `port` for both stacks, as the TCP listeners do (task
/// rz2b step 1): one IPv6 socket with `IPV6_V6ONLY` off, or two when that
/// cannot be bound.
pub fn listen_udp(port: u16) -> std::io::Result<UdpListener> {
    let sockets = udp_sockets(port)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for socket in sockets {
            let tx = tx.clone();
            runtime().spawn(async move {
                let endpoint = Endpoint::new(
                    quinn::EndpointConfig::default(),
                    Some(server_config()),
                    socket,
                    quinn_runtime(),
                )
                .expect("the endpoint binds");
                loop {
                    let Some(incoming) = endpoint.accept().await else {
                        break;
                    };
                    let tx = tx.clone();
                    runtime().spawn(async move {
                        if let Ok(connection) = incoming.await {
                            if let Ok((send, recv)) = connection.accept_bi().await {
                                let _ = tx.send(bridge(connection, send, recv));
                            }
                        }
                    });
                }
            });
        }
    });
    Ok(UdpListener { rx })
}

/// Listen on UDP at `port` behind the knock filter (design §3): a stranger
/// gets silence and QUIC sees nothing until a valid knock from the pair whose
/// `keys` are given. `clock` sets the knock's time window. Returns the listener
/// and the shared key list, so the daemon can add a key when a pairing lands
/// after the listener started: every filter built here reads that one list.
pub fn listen_udp_knocked(
    port: u16,
    keys: Vec<KnockKey>,
    clock: Arc<dyn knock::Clock>,
) -> std::io::Result<(UdpListener, Arc<std::sync::Mutex<Vec<KnockKey>>>)> {
    let sockets = udp_sockets(port)?;
    listen_udp_knocked_on(sockets, keys, clock)
}

/// The same listener on sockets already bound, so the daemon can keep a second
/// handle on one of them and open from the very port it answers on.
pub fn listen_udp_knocked_on(
    sockets: Vec<UdpSocket>,
    keys: Vec<KnockKey>,
    clock: Arc<dyn knock::Clock>,
) -> std::io::Result<(UdpListener, Arc<std::sync::Mutex<Vec<KnockKey>>>)> {
    let (tx, rx) = mpsc::channel();
    let keys_shared: Arc<std::sync::Mutex<Vec<KnockKey>>> = Arc::new(std::sync::Mutex::new(keys));
    let returned = Arc::clone(&keys_shared);
    std::thread::spawn(move || {
        for socket in sockets {
            let tx = tx.clone();
            let shared = Arc::clone(&keys_shared);
            let clock = Arc::clone(&clock);
            runtime().spawn(async move {
                let (inner, answer) = match knock::knock_socket(socket, quinn_runtime()) {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                let filter = Arc::new(KnockFilter::with_keys(inner, answer, shared, clock));
                let endpoint = Endpoint::new_with_abstract_socket(
                    quinn::EndpointConfig::default(),
                    Some(server_config()),
                    filter,
                    quinn_runtime(),
                )
                .expect("the endpoint binds");
                loop {
                    let Some(incoming) = endpoint.accept().await else {
                        break;
                    };
                    let tx = tx.clone();
                    runtime().spawn(async move {
                        if let Ok(connection) = incoming.await {
                            if let Ok((send, recv)) = connection.accept_bi().await {
                                let _ = tx.send(bridge(connection, send, recv));
                            }
                        }
                    });
                }
            });
        }
    });
    Ok((UdpListener { rx }, returned))
}

/// A second handle on one bound UDP socket (design direct-p2p.md §5): the
/// daemon opens from the very port its listener answers on, so the peer's router
/// sees our knocks and the session on one outside port. The two handles are
/// duplicates of one file descriptor, not two binds.
pub fn dup_udp(socket: UdpSocket) -> std::io::Result<(UdpSocket, UdpSocket)> {
    let raw = socket2::Socket::from(socket);
    let clone = raw.try_clone()?;
    Ok((raw.into(), clone.into()))
}

/// One dual-stack UDP socket, or an IPv4 and an IPv6 one when the single
/// socket cannot be bound.
pub fn udp_sockets(port: u16) -> std::io::Result<Vec<UdpSocket>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(false)?;
    socket.bind(&std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)).into())?;
    let mut sockets = vec![socket.into()];
    if let Ok(v4) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) {
        if v4
            .bind(&std::net::SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, port)).into())
            .is_ok()
        {
            sockets.push(v4.into());
        }
    }
    Ok(sockets)
}

/// Listen on UDP at `addr`; the first connection answers with one stream.
pub fn listen(addr: std::net::SocketAddr) -> std::io::Result<QuicStream> {
    runtime().block_on(async move {
        let socket = UdpSocket::bind(addr)?;
        let endpoint = Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server_config()),
            socket,
            quinn_runtime(),
        )?;
        let incoming = endpoint.accept().await.expect("an incoming connection");
        let connection = incoming.await.expect("the handshake completes");
        let (send, recv) = connection
            .accept_bi()
            .await
            .expect("one stream is accepted");
        Ok(bridge(connection, send, recv))
    })
}

/// Dial `addr` over UDP on a caller-chosen socket (the opener's), so the QUIC
/// Initial leaves from the same source the knocks did and the host's knock
/// filter has already marked it.
pub fn dial_on_socket(
    addr: std::net::SocketAddr,
    socket: UdpSocket,
) -> std::io::Result<QuicStream> {
    runtime().block_on(async move {
        let mut endpoint = Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            socket,
            quinn_runtime(),
        )?;
        endpoint.set_default_client_config(client_config());
        let connecting = endpoint
            .connect(addr, "rhYdesk")
            .expect("the connect starts");
        let connection = connecting.await.expect("the handshake completes");
        let (send, recv) = connection.open_bi().await.expect("one stream opens");
        Ok(bridge(connection, send, recv))
    })
}

/// Dial `addr` over UDP and hand back one stream of the connection.
pub fn dial(addr: std::net::SocketAddr) -> std::io::Result<QuicStream> {
    runtime().block_on(async move {
        let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
        let mut endpoint = Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            socket,
            quinn_runtime(),
        )?;
        endpoint.set_default_client_config(client_config());
        let connecting = endpoint
            .connect(addr, "rhYdesk")
            .expect("the connect starts");
        let connection = connecting.await.expect("the handshake completes");
        let (send, recv) = connection.open_bi().await.expect("one stream opens");
        Ok(bridge(connection, send, recv))
    })
}

/// The peer's address, as QUIC reports it.
pub fn peer_address(connection: &Connection) -> std::net::SocketAddr {
    connection.remote_address()
}

/// The exporter value the Noise prologue mixes in (design §2): both ends derive
/// the same value from the same QUIC connection, and a man in the middle ends
/// up with two different ones, so the handshake fails.
pub fn exporter(connection: &mut Connection, label: &[u8], context: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 32];
    connection
        .export_keying_material(&mut out, label, context)
        .expect("QUIC exports keying material on an established connection");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_identity::{Identity, VerifyingKey};
    use rhydesk_transport::{accept, connect, Link, SessionConfig, StaticKeys};
    use std::net::SocketAddr;

    fn free_addr() -> SocketAddr {
        UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    #[test]
    fn a_quic_stream_reads_and_writes_its_peer() {
        let addr = free_addr();
        let server = std::thread::spawn(move || listen(addr).unwrap());
        let mut client = dial(addr).unwrap();
        client.write_all(b"hello").unwrap();
        client.shutdown().unwrap();
        let mut server_stream = server.join().unwrap();
        let mut got = Vec::new();
        server_stream.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"hello");
    }

    /// Design direct-p2p.md §2: the Noise handshake runs on the first QUIC
    /// stream, with the exporter value in its prologue. Both ends derive the
    /// same one from the same connection, so the handshake succeeds.
    #[test]
    fn a_noise_session_runs_over_one_quic_stream() {
        let addr = free_addr();
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let a_public: VerifyingKey = a_id.public_key();
        let b_public: VerifyingKey = b_id.public_key();
        let b_static = *b_keys.public();

        let host = std::thread::spawn(move || {
            let link = Link::quic(listen(addr).unwrap());
            let config = SessionConfig::new(a_public).with_prologue_extra(link.prologue_extra());
            let mut session = accept(&b_id, &b_keys, &config, link).unwrap();
            let mut received = Vec::new();
            session.recv(&mut received).unwrap();
            session.send(b"pong").unwrap();
            received
        });

        let link = Link::quic(dial(addr).unwrap());
        let config = SessionConfig::new(b_public)
            .with_remote_static_key(&b_static)
            .with_prologue_extra(link.prologue_extra());
        let mut controller = connect(&a_id, &a_keys, &config, link).unwrap();
        controller.send(b"ping").unwrap();
        let mut got = Vec::new();
        controller.recv(&mut got).unwrap();
        assert_eq!(got, b"pong");
        assert_eq!(host.join().unwrap(), b"ping");
    }

    /// A man in the middle ends QUIC on both sides, so the two exporter values
    /// differ and the prologues differ: the handshake fails (design §2).
    #[test]
    fn a_man_in_the_middle_with_two_exporter_values_is_refused() {
        let addr = free_addr();
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let a_public: VerifyingKey = a_id.public_key();
        let b_public: VerifyingKey = b_id.public_key();
        let b_static = *b_keys.public();

        let host = std::thread::spawn(move || {
            let link = Link::quic(listen(addr).unwrap());
            // The middle's own QUIC connection, so a different exporter value.
            let config = SessionConfig::new(a_public).with_prologue_extra(vec![9u8; 32]);
            accept(&b_id, &b_keys, &config, link)
        });

        let link = Link::quic(dial(addr).unwrap());
        let config = SessionConfig::new(b_public)
            .with_remote_static_key(&b_static)
            .with_prologue_extra(link.prologue_extra());
        assert!(connect(&a_id, &a_keys, &config, link).is_err());
        let _ = host.join();
    }

    #[test]
    fn a_quic_stream_wakes_on_its_read_timeout() {
        let addr = free_addr();
        let _server = std::thread::spawn(move || listen(addr).unwrap());
        let mut client = dial(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_millis(1)));
        let mut buf = [0u8; 8];
        let error = client.read(&mut buf).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }

    /// Task dp1 step 7: 1200-byte packets - the smallest QUIC datagram - are
    /// enough to connect and run a session, with the Noise handshake and the
    /// exporter value as always.
    #[test]
    fn packets_of_1200_bytes_are_enough_to_connect() {
        let addr = free_addr();
        let a_id = Identity::generate();
        let b_id = Identity::generate();
        let a_keys = StaticKeys::generate();
        let b_keys = StaticKeys::generate();
        let a_public: VerifyingKey = a_id.public_key();
        let b_public: VerifyingKey = b_id.public_key();
        let b_static = *b_keys.public();

        let host = std::thread::spawn(move || {
            let link = runtime().block_on(async move {
                let socket = UdpSocket::bind(addr).unwrap();
                let mut endpoint_config = quinn::EndpointConfig::default();
                endpoint_config.max_udp_payload_size(1200).unwrap();
                let endpoint = Endpoint::new(
                    endpoint_config,
                    Some(server_config()),
                    socket,
                    quinn_runtime(),
                )
                .unwrap();
                let incoming = endpoint.accept().await.expect("an incoming connection");
                let connection = incoming.await.expect("the handshake completes");
                let (send, recv) = connection
                    .accept_bi()
                    .await
                    .expect("one stream is accepted");
                bridge(connection, send, recv)
            });
            let link = Link::quic(link);
            let config = SessionConfig::new(a_public).with_prologue_extra(link.prologue_extra());
            let mut session = accept(&b_id, &b_keys, &config, link).unwrap();
            let mut received = Vec::new();
            session.recv(&mut received).unwrap();
            session.send(b"pong").unwrap();
            received
        });

        let stream = runtime().block_on(async move {
            let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
            let mut endpoint_config = quinn::EndpointConfig::default();
            endpoint_config.max_udp_payload_size(1200).unwrap();
            let mut endpoint =
                Endpoint::new(endpoint_config, None, socket, quinn_runtime()).unwrap();
            endpoint.set_default_client_config(client_config());
            let connecting = endpoint
                .connect(addr, "rhYdesk")
                .expect("the connect starts");
            let connection = connecting.await.expect("the handshake completes");
            let (send, recv) = connection.open_bi().await.expect("one stream opens");
            bridge(connection, send, recv)
        });
        let link = Link::quic(stream);
        let config = SessionConfig::new(b_public)
            .with_remote_static_key(&b_static)
            .with_prologue_extra(link.prologue_extra());
        let mut controller = connect(&a_id, &a_keys, &config, link).unwrap();
        controller.send(b"ping").unwrap();
        let mut got = Vec::new();
        controller.recv(&mut got).unwrap();
        assert_eq!(got, b"pong");
        assert_eq!(host.join().unwrap(), b"ping");
    }

    /// Task dp1 step 7: a controller whose device key the host does not hold is
    /// refused by the Noise handshake over the QUIC link, as on TCP.
    #[test]
    fn a_wrong_device_key_is_refused_over_quic() {
        let addr = free_addr();
        let a_id = Identity::generate();
        let a_keys = StaticKeys::generate();
        let b_id = Identity::generate();
        let b_keys = StaticKeys::generate();
        let b_public: VerifyingKey = b_id.public_key();
        let b_static = *b_keys.public();
        // The host pins a key the controller does not hold.
        let wrong_public: VerifyingKey = Identity::generate().public_key();

        let host = std::thread::spawn(move || {
            let link = Link::quic(listen(addr).unwrap());
            let config =
                SessionConfig::new(wrong_public).with_prologue_extra(link.prologue_extra());
            accept(&b_id, &b_keys, &config, link)
        });

        let link = Link::quic(dial(addr).unwrap());
        let config = SessionConfig::new(b_public)
            .with_remote_static_key(&b_static)
            .with_prologue_extra(link.prologue_extra());
        // The controller's side completes; the host, pinning a device key the
        // controller does not hold, refuses the handshake (as on TCP).
        let controller = connect(&a_id, &a_keys, &config, link).unwrap();
        let host_result = host.join().unwrap();
        assert!(
            matches!(
                host_result,
                Err(rhydesk_transport::TransportError::IdentityMismatch)
            ),
            "the host pinning the wrong device key must refuse with an identity mismatch"
        );
        drop(controller);
    }
}
