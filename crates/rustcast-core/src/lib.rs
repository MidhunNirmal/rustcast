//! RustCast Core Session Orchestrator.
//!
//! Coordinates Host and Viewer pipelines with:
//! - Mutual Ed25519 + X25519 authenticated handshake & ChaCha20-Poly1305 AEAD.
//! - Mandatory explicit connection authorization (or salted unattended access policy).
//! - Dedicated priority input stream (never queued behind video).
//! - Bounded channels preventing memory leaks and latency buildup.
//! - Real-time adaptive codec switching with keyframe epoch synchronization.

pub mod host;
pub mod viewer;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rustcast_protocol::{MonitorInfo, StreamConfig, VideoCodec};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::oneshot;

pub use host::{HostConfig, HostHandle, HostServer};
pub use viewer::{ViewerClient, ViewerConfig, ViewerHandle};

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("transport error: {0}")]
    Transport(#[from] rustcast_transport::TransportError),
    #[error("crypto error: {0}")]
    Crypto(#[from] rustcast_crypto::CryptoError),
    #[error("protocol error: {0}")]
    Protocol(#[from] rustcast_protocol::ProtocolError),
    #[error("codec error: {0}")]
    Codec(#[from] rustcast_codec::CodecError),
    #[error("capture error: {0}")]
    Capture(#[from] rustcast_capture::CaptureError),
    #[error("connection rejected by remote host: {0}")]
    ConnectionRejected(String),
    #[error("session closed")]
    SessionClosed,
}

/// Incoming connection request surfaced to the desktop UI for explicit user approval.
pub struct PendingConnectionRequest {
    pub request_id: String,
    pub peer_device_id: String,
    pub peer_device_name: String,
    pub peer_addr: String,
    pub requested_at: DateTime<Utc>,
    pub responder: oneshot::Sender<bool>,
}

/// Decoded display frame ready for rendering in the UI canvas.
#[derive(Debug, Clone)]
pub struct RenderedFrame {
    pub frame_id: u32,
    pub epoch: u16,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
    pub decode_ms: f32,
    pub e2e_ms: f32,
}

/// Saved remote device entry persisted locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDevice {
    pub device_id: String,
    pub name: String,
    pub address: String,
    pub last_connected: Option<DateTime<Utc>>,
    pub favorite: bool,
    pub preferred_codec: Option<VideoCodec>,
}

/// Active session status summary for UI binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub active: bool,
    pub role: String,
    pub session_id: Option<String>,
    pub peer_device_id: Option<String>,
    pub peer_device_name: Option<String>,
    pub peer_addr: Option<String>,
    pub monitors: Vec<MonitorInfo>,
    pub active_monitor_id: u32,
    pub config: StreamConfig,
}

/// Notification emitted when the host finishes receiving and SHA-256 verifying a file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceivedFileNotice {
    pub transfer_id: u64,
    pub file_name: String,
    pub total_size: u64,
    pub saved_path: String,
    pub verified: bool,
}

/// Helper for default application data directory.
pub fn default_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RustCast")
}

/// Default visible Downloads folder for received remote files (`Downloads/RustCast`).
pub fn default_downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir)
        .join("Downloads")
        .join("RustCast")
}
