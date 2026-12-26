//! RFC 5389 STUN client & UDP NAT hole-punching utility for direct peer-to-peer connectivity.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::time::timeout;

use crate::TransportError;

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

#[derive(Debug, Clone)]
pub struct StunResult {
    pub public_addr: SocketAddr,
    pub server_addr: SocketAddr,
    pub rtt: Duration,
}

/// Build an RFC 5389 STUN Binding Request packet (20 bytes).
pub fn build_stun_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes()); // message length = 0
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(&tx_id);
    pkt
}

/// Build an RFC 5389 STUN Binding Success Response containing XOR-MAPPED-ADDRESS.
/// Used by `rustcast-server` when operating as a self-hosted STUN server.
pub fn build_stun_binding_response(tx_id: [u8; 12], peer: SocketAddr) -> Vec<u8> {
    let mut attr = Vec::new();
    match peer {
        SocketAddr::V4(v4) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&8u16.to_be_bytes());
            attr.push(0x00); // reserved
            attr.push(0x01); // IPv4
            let xport = v4.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            attr.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from(*v4.ip()) ^ STUN_MAGIC_COOKIE;
            attr.extend_from_slice(&xip.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&20u16.to_be_bytes());
            attr.push(0x00);
            attr.push(0x02); // IPv6
            let xport = v6.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            attr.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(&tx_id);
            let octets = v6.ip().octets();
            for i in 0..16 {
                attr.push(octets[i] ^ mask[i]);
            }
        }
    }

    let mut pkt = Vec::with_capacity(20 + attr.len());
    pkt.extend_from_slice(&STUN_BINDING_SUCCESS.to_be_bytes());
    pkt.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt.extend_from_slice(&tx_id);
    pkt.extend_from_slice(&attr);
    pkt
}

/// Parse an RFC 5389 STUN Binding Response and extract the public reflexive address.
pub fn parse_stun_binding_response(data: &[u8], expected_tx_id: [u8; 12]) -> Option<SocketAddr> {
    if data.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([data[0], data[1]]);
    let msg_len = u16::from_be_bytes([data[2], data[3]]) as usize;
    let cookie = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    if msg_type != STUN_BINDING_SUCCESS || cookie != STUN_MAGIC_COOKIE {
        return None;
    }
    if data[8..20] != expected_tx_id || data.len() < 20 + msg_len {
        return None;
    }

    let mut pos = 20;
    let end = 20 + msg_len;
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let attr_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &data[pos..pos + attr_len];
        if attr_type == ATTR_XOR_MAPPED_ADDRESS && val.len() >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && val.len() >= 8 {
                let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport));
            } else if family == 0x02 && val.len() >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(&expected_tx_id);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ mask[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == ATTR_MAPPED_ADDRESS && val.len() >= 8 && val[1] == 0x01 {
            let port = u16::from_be_bytes([val[2], val[3]]);
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            return Some(SocketAddr::new(IpAddr::V4(ip), port));
        }
        // Attributes are 4-byte padded.
        pos += (attr_len + 3) & !3;
    }
    None
}

/// Query a STUN server over an existing UDP socket to discover the NAT-mapped public address.
pub async fn discover_public_addr(
    socket: &UdpSocket,
    stun_server: SocketAddr,
    wait: Duration,
) -> Result<StunResult, TransportError> {
    let mut tx_id = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut tx_id);
    let req = build_stun_binding_request(tx_id);
    let start = Instant::now();
    socket.send_to(&req, stun_server).await?;

    let mut buf = [0u8; 512];
    let (n, from) = timeout(wait, socket.recv_from(&mut buf))
        .await
        .map_err(|_| TransportError::Timeout)??;

    let public_addr = parse_stun_binding_response(&buf[..n], tx_id)
        .ok_or_else(|| TransportError::StunFailed("Invalid STUN response".into()))?;

    Ok(StunResult {
        public_addr,
        server_addr: from,
        rtt: start.elapsed(),
    })
}

const PUNCH_PROBE: &[u8] = b"RCPUNCH1";
const PUNCH_ACK: &[u8] = b"RCPUNCHA";

/// Simultaneous UDP hole-punching against a peer's candidate addresses.
/// Returns the first candidate address that responds directly.
pub async fn punch_udp_hole(
    socket: &UdpSocket,
    candidates: &[SocketAddr],
    attempts: usize,
    interval: Duration,
) -> Result<SocketAddr, TransportError> {
    let mut buf = [0u8; 64];
    for _ in 0..attempts {
        for &cand in candidates {
            let _ = socket.send_to(PUNCH_PROBE, cand).await;
        }
        if let Ok(Ok((n, from))) = timeout(interval, socket.recv_from(&mut buf)).await {
            if &buf[..n] == PUNCH_PROBE {
                let _ = socket.send_to(PUNCH_ACK, from).await;
                return Ok(from);
            }
            if &buf[..n] == PUNCH_ACK {
                return Ok(from);
            }
        }
    }
    Err(TransportError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_binding_response_roundtrip_v4_and_v6() {
        let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let v4: SocketAddr = "203.0.113.42:51820".parse().unwrap();
        let resp = build_stun_binding_response(tx_id, v4);
        assert_eq!(parse_stun_binding_response(&resp, tx_id), Some(v4));

        let v6: SocketAddr = "[2001:db8::1]:4433".parse().unwrap();
        let resp6 = build_stun_binding_response(tx_id, v6);
        assert_eq!(parse_stun_binding_response(&resp6, tx_id), Some(v6));
    }
}
