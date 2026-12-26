//! Signaling & Rendezvous client for resolving 9-digit RustCast Device IDs across
//! different Wi-Fi / Internet networks via `rustcast-server` + RFC 5389 STUN.

use std::net::SocketAddr;
use std::time::Duration;

use rustcast_protocol::{
    decode_signaling_payload, encode_signaling, SignalingMessage, MAX_CONTROL_MESSAGE_BYTES,
};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

use crate::stun::discover_public_addr;
use crate::tcp_fallback::{read_length_prefixed, write_length_prefixed};
use crate::TransportError;

#[derive(Debug, Clone)]
pub struct ResolvedPeer {
    pub device_id: String,
    pub online: bool,
    pub local_addrs: Vec<SocketAddr>,
    pub public_addr: Option<SocketAddr>,
}

/// Register this device with a `rustcast-server` signaling instance (including optional STUN public addr).
pub async fn register_device(
    signal_addr: &str,
    stun_addr: Option<SocketAddr>,
    device_id: String,
    device_name: String,
    identity_pubkey: [u8; 32],
    local_addrs: Vec<String>,
) -> Result<String, TransportError> {
    let public_addr = if let Some(stun) = stun_addr {
        if let Ok(udp) = UdpSocket::bind("0.0.0.0:0").await {
            discover_public_addr(&udp, stun, Duration::from_secs(2))
                .await
                .ok()
                .map(|r| r.public_addr.to_string())
        } else {
            None
        }
    } else {
        None
    };

    let mut stream = timeout(Duration::from_secs(4), TcpStream::connect(signal_addr))
        .await
        .map_err(|_| TransportError::Timeout)??;
    let _ = stream.set_nodelay(true);

    let msg = SignalingMessage::Register {
        device_id,
        device_name,
        identity_pubkey,
        local_addrs,
        public_addr,
    };
    let encoded = encode_signaling(&msg)?;
    write_length_prefixed(&mut stream, &encoded[4..]).await?;

    let reply_raw = timeout(
        Duration::from_secs(4),
        read_length_prefixed(&mut stream, MAX_CONTROL_MESSAGE_BYTES),
    )
    .await
    .map_err(|_| TransportError::Timeout)??;
    match decode_signaling_payload(&reply_raw)? {
        SignalingMessage::Registered { observed_addr, .. } => Ok(observed_addr),
        SignalingMessage::Error { message } => Err(TransportError::StunFailed(message)),
        _ => Err(TransportError::Closed),
    }
}

/// Look up a remote peer's local & public addresses by 9-digit Device ID on `rustcast-server`.
pub async fn lookup_peer(
    signal_addr: &str,
    target_device_id: &str,
) -> Result<ResolvedPeer, TransportError> {
    let mut stream = timeout(Duration::from_secs(4), TcpStream::connect(signal_addr))
        .await
        .map_err(|_| TransportError::Timeout)??;
    let _ = stream.set_nodelay(true);

    let msg = SignalingMessage::LookupPeer {
        target_device_id: target_device_id.to_string(),
    };
    let encoded = encode_signaling(&msg)?;
    write_length_prefixed(&mut stream, &encoded[4..]).await?;

    let reply_raw = timeout(
        Duration::from_secs(4),
        read_length_prefixed(&mut stream, MAX_CONTROL_MESSAGE_BYTES),
    )
    .await
    .map_err(|_| TransportError::Timeout)??;

    match decode_signaling_payload(&reply_raw)? {
        SignalingMessage::PeerInfo {
            target_device_id,
            online,
            local_addrs,
            public_addr,
            ..
        } => Ok(ResolvedPeer {
            device_id: target_device_id,
            online,
            local_addrs: local_addrs
                .into_iter()
                .filter_map(|s| s.parse().ok())
                .collect(),
            public_addr: public_addr.and_then(|s| s.parse().ok()),
        }),
        _ => Err(TransportError::Closed),
    }
}
