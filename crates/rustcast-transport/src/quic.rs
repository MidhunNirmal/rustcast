//! QUIC low-latency transport using `quinn`.
//!
//! Architecture:
//! - Uses QUIC datagrams (RFC 9221) for real-time replaceable video frames (zero head-of-line blocking).
//! - Uses dedicated bidirectional stream #0 for ultra-high-priority keyboard/mouse input events.
//! - Uses bidirectional stream #1 for reliable control, codec switching, clipboard, and file transfer.
//! - Application-layer Ed25519 + X25519 + ChaCha20-Poly1305 mutual auth protects end-to-end trust.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use quinn::{ClientConfig, Connection, Endpoint, ServerConfig, TransportConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::TransportError;

/// Create a QUIC server endpoint bound to `bind_addr` with low-latency datagram support.
pub fn create_quic_server(bind_addr: SocketAddr) -> Result<Endpoint, TransportError> {
    let cert = rcgen::generate_simple_self_signed(vec!["rustcast.local".into()])
        .map_err(|e| TransportError::Quic(e.to_string()))?;
    let cert_der = CertificateDer::from(cert.cert);
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));

    let mut server_config = ServerConfig::with_single_cert(vec![cert_der], key_der)
        .map_err(|e| TransportError::Quic(e.to_string()))?;
    server_config.transport_config(Arc::new(low_latency_transport_config()));

    Endpoint::server(server_config, bind_addr).map_err(|e| TransportError::Quic(e.to_string()))
}

/// Create a QUIC client endpoint configured for low-latency P2P sessions.
/// Note: Peer cryptographic identity is verified by `rustcast-crypto` Ed25519+X25519 handshake.
pub fn create_quic_client(bind_addr: SocketAddr) -> Result<Endpoint, TransportError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let crypto = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| TransportError::Quic(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(SkipServerVerification))
        .with_no_client_auth();

    let mut client_cfg = ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
            .map_err(|e| TransportError::Quic(e.to_string()))?,
    ));
    client_cfg.transport_config(Arc::new(low_latency_transport_config()));

    let mut endpoint =
        Endpoint::client(bind_addr).map_err(|e| TransportError::Quic(e.to_string()))?;
    endpoint.set_default_client_config(client_cfg);
    Ok(endpoint)
}

fn low_latency_transport_config() -> TransportConfig {
    let mut cfg = TransportConfig::default();
    cfg.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    // Enable QUIC unreliable datagrams for zero-HOL-blocking video delivery.
    cfg.datagram_receive_buffer_size(Some(2 * 1024 * 1024));
    cfg.datagram_send_buffer_size(2 * 1024 * 1024);
    cfg
}

/// Send an unreliable video datagram over QUIC (drops cleanly if congestion window is full).
pub fn send_video_datagram(conn: &Connection, data: Bytes) -> Result<(), TransportError> {
    conn.send_datagram(data)
        .map_err(|e| TransportError::Quic(e.to_string()))
}

#[derive(Debug)]
struct SkipServerVerification;

impl rustls::client::danger::ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::ED25519,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
        ]
    }
}
