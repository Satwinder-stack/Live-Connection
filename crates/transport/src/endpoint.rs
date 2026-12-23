//! QUIC endpoint and TLS configuration.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use opendesk_proto::{ALPN, DEFAULT_SESSION_PORT};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, IdleTimeout, ServerConfig, TransportConfig, VarInt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::{Result, TransportError};

/// `ring` is used instead of rustls' default aws-lc-rs because it builds with plain MSVC (no
/// CMake/NASM). Its only drawback is no post-quantum key exchange; revisit before release.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Outgoing (controller-side) connections. Keep-alives keep NAT mappings open; the idle
/// timeout only detects a dead network path. Neither limits how long a healthy session may last.
fn transport_config() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(4)));
    t.max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(20_000))));
    t.max_concurrent_bidi_streams(VarInt::from_u32(8));
    t.max_concurrent_uni_streams(VarInt::from_u32(8));
    // Audio datagrams from the host: ~0.5 s of sound at most, so a stalled reader drops
    // the oldest packets instead of growing without bound.
    t.datagram_receive_buffer_size(Some(64 * 1024));
    // Room for a few large keyframes in flight on fast LANs.
    t.stream_receive_window(VarInt::from_u32(16 * 1024 * 1024));
    t.receive_window(VarInt::from_u32(32 * 1024 * 1024));
    t.send_window(32 * 1024 * 1024);
    use_bbr(&mut t);
    Arc::new(t)
}

/// Incoming (host-side) connections: anyone on the network can open one before being
/// authenticated, so what they can make us buffer is kept small. The host only *receives*
/// control messages and input; video flows the other way, so large windows aren't needed.
fn server_transport_config() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(4)));
    t.max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(20_000))));
    // The control stream, plus room for later per-feature streams (Phase 4).
    t.max_concurrent_bidi_streams(VarInt::from_u32(4));
    t.max_concurrent_uni_streams(VarInt::from_u32(0));
    // The host never receives datagrams (audio only flows host to controller).
    t.datagram_receive_buffer_size(None);
    t.stream_receive_window(VarInt::from_u32(1024 * 1024));
    t.receive_window(VarInt::from_u32(2 * 1024 * 1024));
    t.send_window(32 * 1024 * 1024);
    use_bbr(&mut t);
    Arc::new(t)
}

/// BBR instead of the default NewReno: random loss (Wi-Fi, mobile) is not taken as
/// congestion, so throughput doesn't collapse at 1–2 % loss, and it keeps queues short.
fn use_bbr(t: &mut TransportConfig) {
    t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
}

/// Server configuration with a fresh throwaway certificate. Pass to
/// `Endpoint::set_server_config` to (re-)enable incoming connections.
pub fn server_config() -> Result<ServerConfig> {
    let cert = rcgen::generate_simple_self_signed(vec!["opendesk".into()])
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));

    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| TransportError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.max_early_data_size = 0; // no 0-RTT: it would allow replay

    let quic = QuicServerConfig::try_from(tls).map_err(|e| TransportError::Tls(e.to_string()))?;
    let mut cfg = ServerConfig::with_crypto(Arc::new(quic));
    cfg.transport_config(server_transport_config());
    Ok(cfg)
}

/// Certificates are throwaway, so chain validation is skipped; the TLS handshake signature is
/// still verified (proving the server holds the certificate's key). Peer identity is
/// established afterwards by the device-key handshake bound to this TLS session.
#[derive(Debug)]
struct DeviceKeyAuthenticatedLater(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for DeviceKeyAuthenticatedLater {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not allowed".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

fn client_config() -> Result<ClientConfig> {
    let p = provider();
    let verifier = Arc::new(DeviceKeyAuthenticatedLater(p.signature_verification_algorithms));
    let mut tls = rustls::ClientConfig::builder_with_provider(p)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| TransportError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.enable_early_data = false;
    let quic = QuicClientConfig::try_from(tls).map_err(|e| TransportError::Tls(e.to_string()))?;
    let mut cfg = ClientConfig::new(Arc::new(quic));
    cfg.transport_config(transport_config());
    Ok(cfg)
}

/// Creates the app's endpoint, preferring the default port so peers can reach it by IP.
/// Falls back to a random port if the default is taken. Must be called inside a Tokio runtime.
pub fn bind(port: Option<u16>) -> Result<Endpoint> {
    let server = server_config()?;
    let preferred = port.unwrap_or(DEFAULT_SESSION_PORT);
    let addr = |p| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p));
    let mut endpoint = match Endpoint::server(server.clone(), addr(preferred)) {
        Ok(e) => e,
        Err(e) if preferred != 0 => {
            tracing::warn!("port {preferred} unavailable ({e}); using a random port");
            Endpoint::server(server, addr(0))?
        }
        Err(e) => return Err(e.into()),
    };
    endpoint.set_default_client_config(client_config()?);
    Ok(endpoint)
}

/// Client-only endpoint on a random port (used by tests and tools).
pub fn client_only() -> Result<Endpoint> {
    let mut e = Endpoint::client(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))?;
    e.set_default_client_config(client_config()?);
    Ok(e)
}

/// Like [`bind`], but on exactly `addr` (no fallback). Binding loopback (`127.0.0.1:0`) keeps
/// tools and tests off the network and away from Windows Firewall prompts.
pub fn bind_exact(addr: SocketAddr) -> Result<Endpoint> {
    let mut endpoint = Endpoint::server(server_config()?, addr)?;
    endpoint.set_default_client_config(client_config()?);
    Ok(endpoint)
}

/// Like [`client_only`], but on `addr` (e.g. `127.0.0.1:0`).
pub fn client_on(addr: SocketAddr) -> Result<Endpoint> {
    let mut e = Endpoint::client(addr)?;
    e.set_default_client_config(client_config()?);
    Ok(e)
}

pub async fn connect(endpoint: &Endpoint, addr: SocketAddr, timeout: Duration) -> Result<quinn::Connection> {
    let connecting = endpoint.connect(addr, "opendesk").map_err(|e| TransportError::Connect(e.to_string()))?;
    match tokio::time::timeout(timeout, connecting).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => Err(TransportError::Connect(e.to_string())),
        Err(_) => Err(TransportError::Connect(format!("no answer from {addr}"))),
    }
}
