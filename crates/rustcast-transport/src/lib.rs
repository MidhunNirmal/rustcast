//! Ultra-low-latency networking subsystem for RustCast.
//!
//! Transport hierarchy (automatic fallback):
//! 1. Direct QUIC (reliable priority input + control streams + unreliable video datagrams)
//! 2. Direct UDP media + TCP control (with STUN / UDP hole punching)
//! 3. TCP_NODELAY fallback / Self-hosted Relay server when P2P is blocked.

pub mod congestion;
pub mod discovery;
pub mod quic;
pub mod reassembly;
pub mod relay;
pub mod signaling_client;
pub mod simulator;
pub mod stun;
pub mod tcp_fallback;

pub use congestion::{CongestionConfig, CongestionController, CongestionState};
pub use discovery::{DiscoveredPeer, LanDiscovery, local_lan_ipv4, normalize_device_id};
pub use reassembly::{FrameReassembler, ReassembledFrame};
pub use relay::RelayTunnel;
pub use simulator::{NetworkProfile, SimulatedNetwork};
pub use stun::{StunResult, discover_public_addr, punch_udp_hole};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(#[from] rustcast_protocol::ProtocolError),
    #[error("crypto error: {0}")]
    Crypto(#[from] rustcast_crypto::CryptoError),
    #[error("QUIC error: {0}")]
    Quic(String),
    #[error("STUN discovery failed: {0}")]
    StunFailed(String),
    #[error("connection closed")]
    Closed,
    #[error("operation timed out")]
    Timeout,
}
