//! Zero-configuration LAN / Wi-Fi peer discovery using UDP broadcast beacons.
//!
//! Works just like AnyDesk's "Discovered" panel: any RustCast host on the same Wi-Fi
//! network advertises its 9-digit Device ID, hostname, and QUIC port so other laptops
//! can connect with 1 click or by typing the 9-digit Device ID (no IP address needed).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tracing::{info, warn};

pub const LAN_DISCOVERY_PORT: u16 = 21119;
pub const LAN_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
const BEACON_MAGIC: &[u8] = b"RCLAN1:";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub device_name: String,
    pub address: String,
    pub ip: String,
    pub quic_port: u16,
    pub last_seen_secs_ago: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct BeaconPayload {
    device_id: String,
    device_name: String,
    quic_port: u16,
}

struct PeerEntry {
    device_id: String,
    device_name: String,
    addr: SocketAddr,
    last_seen: Instant,
}

pub struct LanDiscovery {
    local_device_id: String,
    peers: Arc<RwLock<HashMap<String, PeerEntry>>>,
    stop_flag: Arc<AtomicBool>,
}

impl LanDiscovery {
    /// Start LAN/Wi-Fi beacon broadcaster + listener on UDP port 21119.
    pub fn start(
        local_device_id: String,
        local_device_name: String,
        host_quic_port: u16,
        announce_host: Arc<AtomicBool>,
    ) -> Self {
        let peers: Arc<RwLock<HashMap<String, PeerEntry>>> = Arc::new(RwLock::new(HashMap::new()));
        let stop_flag = Arc::new(AtomicBool::new(false));

        // 1. Listener task (SO_REUSEADDR so multiple apps / instances on same machine can listen).
        let peers_rx = peers.clone();
        let my_id_rx = local_device_id.clone();
        let stop_rx = stop_flag.clone();
        tokio::spawn(async move {
            let Ok(sock) = bind_reusable_udp(LAN_DISCOVERY_PORT) else {
                warn!("LAN discovery listener could not bind UDP port {LAN_DISCOVERY_PORT}");
                return;
            };
            info!(port = LAN_DISCOVERY_PORT, "Wi-Fi LAN discovery listener active");
            let mut buf = [0u8; 1024];
            while !stop_rx.load(Ordering::Relaxed) {
                let recv = tokio::time::timeout(
                    Duration::from_millis(500),
                    sock.recv_from(&mut buf),
                )
                .await;
                if let Ok(Ok((n, from))) = recv {
                    if n > BEACON_MAGIC.len() && &buf[..BEACON_MAGIC.len()] == BEACON_MAGIC {
                        if let Ok(payload) =
                            serde_json::from_slice::<BeaconPayload>(&buf[BEACON_MAGIC.len()..n])
                        {
                            if payload.device_id == my_id_rx {
                                continue;
                            }
                            let peer_addr = SocketAddr::new(from.ip(), payload.quic_port);
                            peers_rx.write().insert(
                                normalize_device_id(&payload.device_id),
                                PeerEntry {
                                    device_id: payload.device_id,
                                    device_name: payload.device_name,
                                    addr: peer_addr,
                                    last_seen: Instant::now(),
                                },
                            );
                        }
                    }
                }
                // Prune peers unseen for > 8 seconds.
                peers_rx
                    .write()
                    .retain(|_, entry| entry.last_seen.elapsed() < Duration::from_secs(8));
            }
        });

        // 2. Broadcaster task (announces this laptop every 1.5s while host is accepting connections).
        let my_id_tx = local_device_id.clone();
        let stop_tx = stop_flag.clone();
        tokio::spawn(async move {
            let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
                return;
            };
            let _ = sock.set_broadcast(true);
            let payload = BeaconPayload {
                device_id: my_id_tx,
                device_name: local_device_name,
                quic_port: host_quic_port,
            };
            let Ok(json) = serde_json::to_vec(&payload) else {
                return;
            };
            let mut packet = Vec::with_capacity(BEACON_MAGIC.len() + json.len());
            packet.extend_from_slice(BEACON_MAGIC);
            packet.extend_from_slice(&json);

            let bcast_targets = collect_broadcast_targets(LAN_DISCOVERY_PORT);
            let mut ticker = tokio::time::interval(Duration::from_millis(1500));
            while !stop_tx.load(Ordering::Relaxed) {
                ticker.tick().await;
                if !announce_host.load(Ordering::Relaxed) {
                    continue;
                }
                for &target in &bcast_targets {
                    let _ = sock.send_to(&packet, target).await;
                }
            }
        });

        Self {
            local_device_id,
            peers,
            stop_flag,
        }
    }

    pub fn local_device_id(&self) -> &str {
        &self.local_device_id
    }

    /// Return all currently active RustCast hosts discovered on the local Wi-Fi/LAN.
    pub fn peers(&self) -> Vec<DiscoveredPeer> {
        let map = self.peers.read();
        let mut out: Vec<DiscoveredPeer> = map
            .values()
            .filter(|e| e.last_seen.elapsed() < Duration::from_secs(8))
            .map(|e| DiscoveredPeer {
                device_id: e.device_id.clone(),
                device_name: e.device_name.clone(),
                address: e.addr.to_string(),
                ip: e.addr.ip().to_string(),
                quic_port: e.addr.port(),
                last_seen_secs_ago: e.last_seen.elapsed().as_secs(),
            })
            .collect();
        out.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        out
    }

    /// Resolve a 9-digit Device ID (with or without dashes/spaces) to its discovered LAN SocketAddr.
    pub fn resolve_device_id(&self, query: &str) -> Option<SocketAddr> {
        let key = normalize_device_id(query);
        self.peers
            .read()
            .get(&key)
            .filter(|e| e.last_seen.elapsed() < Duration::from_secs(10))
            .map(|e| e.addr)
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }
}

/// Normalize `"728-680-946"`, `"728 680 946"`, or `"728680946"` to `"728680946"`.
pub fn normalize_device_id(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Detect this machine's primary non-loopback LAN IPv4 address using a non-transmitting UDP route probe.
pub fn local_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

fn collect_broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut targets = vec![
        // Multicast group (works on Wi-Fi routers that filter limited 255.255.255.255 broadcasts)
        SocketAddr::new(IpAddr::V4(LAN_MULTICAST_ADDR), port),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), port),
    ];
    // Also send directed /24 subnet broadcast (reliable across Windows Wi-Fi adapters).
    if let Some(local_ip) = local_lan_ipv4() {
        let octets = local_ip.octets();
        let subnet_bcast = Ipv4Addr::new(octets[0], octets[1], octets[2], 255);
        targets.push(SocketAddr::new(IpAddr::V4(subnet_bcast), port));
    }
    targets
}

fn bind_reusable_udp(port: u16) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    socket.bind(&addr.into())?;
    // Join Wi-Fi multicast discovery group on both default interface and active LAN IP.
    let _ = socket.join_multicast_v4(&LAN_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
    if let Some(lan_ip) = local_lan_ipv4() {
        let _ = socket.join_multicast_v4(&LAN_MULTICAST_ADDR, &lan_ip);
    }
    socket.set_nonblocking(true)?;
    let std_sock: StdUdpSocket = socket.into();
    UdpSocket::from_std(std_sock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_device_ids() {
        assert_eq!(normalize_device_id("728-680-946"), "728680946");
        assert_eq!(normalize_device_id("728 680 946"), "728680946");
        assert_eq!(normalize_device_id("728680946"), "728680946");
    }
}
