//! Self-hostable RustCast Signaling, STUN, NAT-Traversal & Relay Server.
//!
//! Provides:
//! 1. TCP Signaling & Device Rendezvous (`--signal-addr`, default `0.0.0.0:21115`)
//! 2. Authenticated Relay pairing when direct P2P hole-punching fails
//! 3. Built-in RFC 5389 STUN Binding responder (`--stun-addr`, default `0.0.0.0:3478`)
//! 4. Per-IP rate limiting and structured audit logs.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use parking_lot::RwLock;
use rustcast_crypto::RateLimiter;
use rustcast_protocol::{
    decode_signaling_payload, encode_signaling, SignalingMessage, MAX_CONTROL_MESSAGE_BYTES,
};
use rustcast_transport::stun::build_stun_binding_response;
use rustcast_transport::tcp_fallback::{read_length_prefixed, write_length_prefixed};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(name = "rustcast-server", about = "Self-hostable RustCast signaling, STUN & relay server")]
struct Args {
    /// TCP listen address for signaling, peer discovery, and relay fallback.
    #[arg(long, default_value = "0.0.0.0:21115")]
    signal_addr: SocketAddr,

    /// UDP listen address for the built-in RFC 5389 STUN server.
    #[arg(long, default_value = "0.0.0.0:3478")]
    stun_addr: SocketAddr,
}

#[derive(Clone)]
#[allow(dead_code)]
struct RegisteredPeer {
    device_id: String,
    device_name: String,
    identity_pubkey: [u8; 32],
    local_addrs: Vec<String>,
    public_addr: String,
    last_seen: Instant,
    tx: mpsc::Sender<SignalingMessage>,
}

struct RelayRoom {
    peers: Vec<(String, mpsc::Sender<SignalingMessage>)>,
}

struct ServerState {
    peers: RwLock<HashMap<String, RegisteredPeer>>,
    relays: RwLock<HashMap<String, RelayRoom>>,
    rate_limiter: RateLimiter,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustcast_server=info".into()),
        )
        .init();

    let args = Args::parse();
    let state = Arc::new(ServerState {
        peers: RwLock::new(HashMap::new()),
        relays: RwLock::new(HashMap::new()),
        rate_limiter: RateLimiter::new(30.0, 5.0),
    });

    // Spawn built-in RFC 5389 STUN UDP responder.
    let stun_addr = args.stun_addr;
    tokio::spawn(async move {
        if let Err(e) = run_stun_server(stun_addr).await {
            warn!(error = %e, "STUN responder exited");
        }
    });

    // Spawn stale-peer reaper.
    let reaper_state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        loop {
            ticker.tick().await;
            let mut peers = reaper_state.peers.write();
            let before = peers.len();
            peers.retain(|_, p| p.last_seen.elapsed() < Duration::from_secs(90));
            let removed = before.saturating_sub(peers.len());
            if removed > 0 {
                info!(removed, active = peers.len(), "Pruned expired peer registrations");
            }
        }
    });

    let listener = TcpListener::bind(args.signal_addr).await?;
    info!(
        signal_addr = %args.signal_addr,
        stun_addr = %args.stun_addr,
        "RustCast signaling & relay server listening"
    );

    loop {
        let (socket, peer_addr) = listener.accept().await?;
        let ip_key = peer_addr.ip().to_string();
        if !state.rate_limiter.allow(&ip_key) {
            warn!(%peer_addr, "Rate-limited connection attempt");
            continue;
        }
        let _ = socket.set_nodelay(true);
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(socket, peer_addr, st).await {
                warn!(%peer_addr, error = %e, "Client session ended");
            }
        });
    }
}

async fn run_stun_server(bind_addr: SocketAddr) -> anyhow::Result<()> {
    let sock = UdpSocket::bind(bind_addr).await?;
    info!(%bind_addr, "Built-in RFC 5389 STUN server listening");
    let mut buf = [0u8; 512];
    loop {
        let (n, peer) = sock.recv_from(&mut buf).await?;
        if n >= 20 && buf[0] == 0x00 && buf[1] == 0x01 {
            let mut tx_id = [0u8; 12];
            tx_id.copy_from_slice(&buf[8..20]);
            let resp = build_stun_binding_response(tx_id, peer);
            let _ = sock.send_to(&resp, peer).await;
        }
    }
}

async fn handle_client(
    stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<ServerState>,
) -> anyhow::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<SignalingMessage>(64);

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Ok(encoded) = encode_signaling(&msg) {
                if write_length_prefixed(&mut writer, &encoded[4..]).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut my_device_id: Option<String> = None;

    while let Ok(payload) = read_length_prefixed(&mut reader, MAX_CONTROL_MESSAGE_BYTES).await {
        let Ok(msg) = decode_signaling_payload(&payload) else {
            break;
        };

        match msg {
            SignalingMessage::Register {
                device_id,
                device_name,
                identity_pubkey,
                local_addrs,
                public_addr,
            } => {
                let observed = public_addr.unwrap_or_else(|| peer_addr.to_string());
                my_device_id = Some(device_id.clone());
                state.peers.write().insert(
                    device_id.clone(),
                    RegisteredPeer {
                        device_id: device_id.clone(),
                        device_name: device_name.clone(),
                        identity_pubkey,
                        local_addrs,
                        public_addr: observed.clone(),
                        last_seen: Instant::now(),
                        tx: tx.clone(),
                    },
                );
                info!(%device_id, %device_name, %observed, "Device registered");
                let _ = tx
                    .send(SignalingMessage::Registered {
                        device_id,
                        observed_addr: observed,
                        relay_available: true,
                    })
                    .await;
            }
            SignalingMessage::Heartbeat { device_id } => {
                if let Some(p) = state.peers.write().get_mut(&device_id) {
                    p.last_seen = Instant::now();
                }
            }
            SignalingMessage::LookupPeer { target_device_id } => {
                let found = state.peers.read().get(&target_device_id).cloned();
                let resp = match found {
                    Some(p) => SignalingMessage::PeerInfo {
                        target_device_id,
                        online: true,
                        local_addrs: p.local_addrs,
                        public_addr: Some(p.public_addr),
                        identity_pubkey: Some(p.identity_pubkey),
                    },
                    None => SignalingMessage::PeerInfo {
                        target_device_id,
                        online: false,
                        local_addrs: Vec::new(),
                        public_addr: None,
                        identity_pubkey: None,
                    },
                };
                let _ = tx.send(resp).await;
            }
            SignalingMessage::PunchRequest {
                from_device_id,
                to_device_id,
                candidates,
            } => {
                let target_tx = state.peers.read().get(&to_device_id).map(|p| p.tx.clone());
                if let Some(target_tx) = target_tx {
                    let _ = target_tx
                        .send(SignalingMessage::PunchRequest {
                            from_device_id,
                            to_device_id,
                            candidates,
                        })
                        .await;
                }
            }
            SignalingMessage::RelayOpen {
                session_token,
                from_device_id,
                to_device_id: _,
            } => {
                let peer_connected = {
                    let mut relays = state.relays.write();
                    let room = relays.entry(session_token.clone()).or_insert_with(|| RelayRoom {
                        peers: Vec::new(),
                    });
                    if !room.peers.iter().any(|(id, _)| id == &from_device_id) {
                        room.peers.push((from_device_id.clone(), tx.clone()));
                    }
                    room.peers.len() >= 2
                };
                let _ = tx
                    .send(SignalingMessage::RelayReady {
                        session_token,
                        peer_connected,
                    })
                    .await;
            }
            SignalingMessage::RelayFrame {
                session_token,
                payload,
            } => {
                let recipients: Vec<mpsc::Sender<SignalingMessage>> = {
                    let relays = state.relays.read();
                    relays
                        .get(&session_token)
                        .map(|room| {
                            room.peers
                                .iter()
                                .filter(|(id, _)| Some(id) != my_device_id.as_ref())
                                .map(|(_, ptx)| ptx.clone())
                                .collect()
                        })
                        .unwrap_or_default()
                };
                for rtx in recipients {
                    let _ = rtx
                        .try_send(SignalingMessage::RelayFrame {
                            session_token: session_token.clone(),
                            payload: payload.clone(),
                        });
                }
            }
            _ => {}
        }
    }

    if let Some(id) = my_device_id {
        state.peers.write().remove(&id);
    }
    writer_task.abort();
    Ok(())
}
