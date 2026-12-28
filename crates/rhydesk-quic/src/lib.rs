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

use std::io::{Read, Write};
use std::net::UdpSocket;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use quinn::crypto::rustls::QuicClientConfig;
use quinn::{
    ClientConfig, Connection, Endpoint, RecvStream, SendStream, ServerConfig, TokioRuntime,
    TransportConfig,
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

/// The runtime handle quinn drives its sockets and timers with.
fn quinn_runtime() -> Arc<TokioRuntime> {
    Arc::new(TokioRuntime)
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
    config.transport = Arc::new(transport);
    config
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
pub struct QuicStream {
    read: mpsc::Receiver<Vec<u8>>,
    write: tokio::sync::mpsc::Sender<Command>,
    finish: tokio::sync::mpsc::Sender<()>,
    read_timeout: Option<Duration>,
    /// Bytes of a record larger than the last read buffer, kept for the next.
    pending: Vec<u8>,
    closed: bool,
}

impl QuicStream {
    /// Set the read timeout: a wait past it is [`WouldBlock`], the wake the
    /// session pump already handles.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// End the stream both ways: the writer task closes it and the peer's reads
    /// finish at once.
    pub fn shutdown(&self) -> std::io::Result<()> {
        let _ = self.finish.blocking_send(());
        Ok(())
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
        let waited = self.read_timeout.unwrap_or(Duration::from_secs(30));
        match self.read.recv_timeout(waited) {
            Ok(mut record) => {
                let take = record.len().min(buf.len());
                buf[..take].copy_from_slice(&record[..take]);
                if take < record.len() {
                    self.pending = record.split_off(take);
                }
                Ok(take)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "read timeout",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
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

/// What the writer task of a bridged stream is asked to do, in order.
enum Command {
    Write(Vec<u8>),
}

/// Bridge one quinn bidi stream into a blocking [`QuicStream`] on the runtime.
fn bridge(send: SendStream, mut recv: RecvStream) -> QuicStream {
    let (read_tx, read_rx) = mpsc::channel();
    let (write_tx, mut write_rx) = tokio::sync::mpsc::channel::<Command>(64);
    let (finish_tx, mut finish_rx) = tokio::sync::mpsc::channel::<()>(1);

    tokio::spawn(async move {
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

    tokio::spawn(async move {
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
    });

    QuicStream {
        read: read_rx,
        write: write_tx,
        finish: finish_tx,
        read_timeout: None,
        pending: Vec::new(),
        closed: false,
    }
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
        Ok(bridge(send, recv))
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
        Ok(bridge(send, recv))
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
}
