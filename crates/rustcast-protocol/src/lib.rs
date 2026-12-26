//! Compact binary wire protocol for RustCast.
//!
//! Design goals:
//! - Zero-allocation fixed 24-byte header for real-time video/audio media datagrams.
//! - Compact `bincode` serialization for control, input, clipboard, file, and signaling traffic.
//! - Explicit codec epoch versioning so codec hot-swaps synchronize cleanly on IDR keyframes.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MEDIA_MAGIC: [u8; 2] = *b"RC";
pub const MEDIA_HEADER_LEN: usize = 24;
/// Safe MTU-aware payload chunk size (avoids IPv4/IPv6 fragmentation on 1500B Ethernet / PPPoE / VPNs).
pub const DEFAULT_MAX_DATAGRAM_PAYLOAD: usize = 1200;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("packet too short: expected at least {expected} bytes, got {actual}")]
    PacketTooShort { expected: usize, actual: usize },
    #[error("invalid protocol magic bytes")]
    InvalidMagic,
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown packet type: {0}")]
    UnknownPacketType(u8),
    #[error("unknown codec id: {0}")]
    UnknownCodec(u8),
    #[error("bincode serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("payload exceeds maximum frame size ({0} bytes)")]
    PayloadTooLarge(usize),
}

/// Supported video codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoCodec {
    H264 = 1,
    H265 = 2,
    Av1 = 3,
}

impl VideoCodec {
    pub fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            1 => Ok(Self::H264),
            2 => Ok(Self::H265),
            3 => Ok(Self::Av1),
            other => Err(ProtocolError::UnknownCodec(other)),
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::H264 => "H.264 / AVC",
            Self::H265 => "H.265 / HEVC",
            Self::Av1 => "AV1",
        }
    }

    pub fn short_name(&self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
        }
    }
}

/// Hardware acceleration backend type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HardwareAccel {
    Software,
    Nvenc,
    Qsv,
    Amf,
    Vaapi,
    VideoToolbox,
    D3d11va,
    Cuvid,
}

impl HardwareAccel {
    pub fn is_hardware(&self) -> bool {
        !matches!(self, Self::Software)
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Software => "Software (CPU)",
            Self::Nvenc => "NVIDIA NVENC",
            Self::Qsv => "Intel Quick Sync",
            Self::Amf => "AMD AMF",
            Self::Vaapi => "Linux VA-API",
            Self::VideoToolbox => "Apple VideoToolbox",
            Self::D3d11va => "Direct3D 11 VA",
            Self::Cuvid => "NVIDIA NVDEC/CUVID",
        }
    }
}

/// Adaptive codec & streaming controller modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdaptiveMode {
    Auto,
    LowLatency,
    Balanced,
    HighQuality,
    LowBandwidth,
    Manual,
}

/// Quality preset levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QualityPreset {
    UltraLowLatency,
    Balanced,
    HighQuality,
    LosslessLike,
    BandwidthSaver,
}

/// Active transport path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransportKind {
    UdpDirect,
    QuicDirect,
    TcpFallback,
    RelayServer,
}

/// Packet type discriminator inside the 24-byte media datagram header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaPacketType {
    VideoChunk = 1,
    AudioChunk = 2,
    FecParity = 3,
    FastInput = 4,
    Ping = 5,
    Pong = 6,
}

impl MediaPacketType {
    pub fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            1 => Ok(Self::VideoChunk),
            2 => Ok(Self::AudioChunk),
            3 => Ok(Self::FecParity),
            4 => Ok(Self::FastInput),
            5 => Ok(Self::Ping),
            6 => Ok(Self::Pong),
            other => Err(ProtocolError::UnknownPacketType(other)),
        }
    }
}

pub mod media_flags {
    pub const KEYFRAME: u8 = 0b0000_0001;
    pub const END_OF_FRAME: u8 = 0b0000_0010;
    pub const ENCRYPTED: u8 = 0b0000_0100;
    pub const PARTIAL_DIRTY: u8 = 0b0000_1000;
    pub const CODEC_SWITCH_SYNC: u8 = 0b0001_0000;
}

/// Fixed 24-byte real-time media datagram header.
///
/// Layout (big-endian):
/// - [0..2]   magic ("RC")
/// - [2]      version
/// - [3]      packet_type
/// - [4]      codec (VideoCodec as u8)
/// - [5]      flags (media_flags::*)
/// - [6..8]   epoch (u16) — incremented atomically on every codec switch
/// - [8..12]  frame_id (u32)
/// - [12..14] chunk_index (u16)
/// - [14..16] chunk_count (u16)
/// - [16..24] capture_timestamp_us (u64) — monotonic host capture timestamp for E2E latency
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaPacketHeader {
    pub version: u8,
    pub packet_type: MediaPacketType,
    pub codec: VideoCodec,
    pub flags: u8,
    pub epoch: u16,
    pub frame_id: u32,
    pub chunk_index: u16,
    pub chunk_count: u16,
    pub capture_timestamp_us: u64,
}

impl MediaPacketHeader {
    pub fn encode_into(&self, dst: &mut BytesMut) {
        dst.reserve(MEDIA_HEADER_LEN);
        dst.put_slice(&MEDIA_MAGIC);
        dst.put_u8(self.version);
        dst.put_u8(self.packet_type as u8);
        dst.put_u8(self.codec as u8);
        dst.put_u8(self.flags);
        dst.put_u16(self.epoch);
        dst.put_u32(self.frame_id);
        dst.put_u16(self.chunk_index);
        dst.put_u16(self.chunk_count);
        dst.put_u64(self.capture_timestamp_us);
    }

    pub fn decode(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < MEDIA_HEADER_LEN {
            return Err(ProtocolError::PacketTooShort {
                expected: MEDIA_HEADER_LEN,
                actual: src.len(),
            });
        }
        if src[0] != MEDIA_MAGIC[0] || src[1] != MEDIA_MAGIC[1] {
            return Err(ProtocolError::InvalidMagic);
        }
        src.advance(2);
        let version = src.get_u8();
        if version != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(version));
        }
        let packet_type = MediaPacketType::from_u8(src.get_u8())?;
        let codec = VideoCodec::from_u8(src.get_u8())?;
        let flags = src.get_u8();
        let epoch = src.get_u16();
        let frame_id = src.get_u32();
        let chunk_index = src.get_u16();
        let chunk_count = src.get_u16();
        let capture_timestamp_us = src.get_u64();

        Ok(Self {
            version,
            packet_type,
            codec,
            flags,
            epoch,
            frame_id,
            chunk_index,
            chunk_count,
            capture_timestamp_us,
        })
    }

    pub fn is_keyframe(&self) -> bool {
        (self.flags & media_flags::KEYFRAME) != 0
    }

    pub fn is_codec_switch_sync(&self) -> bool {
        (self.flags & media_flags::CODEC_SWITCH_SYNC) != 0
    }
}

/// Complete media datagram (header + zero-copy payload slice).
#[derive(Debug, Clone)]
pub struct MediaDatagram {
    pub header: MediaPacketHeader,
    pub payload: Bytes,
}

impl MediaDatagram {
    pub fn to_bytes(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(MEDIA_HEADER_LEN + self.payload.len());
        self.header.encode_into(&mut buf);
        buf.put_slice(&self.payload);
        buf.freeze()
    }

    pub fn from_bytes(raw: Bytes) -> Result<Self, ProtocolError> {
        let header = MediaPacketHeader::decode(&raw)?;
        let payload = raw.slice(MEDIA_HEADER_LEN..);
        Ok(Self { header, payload })
    }
}

/// Split an encoded video frame into MTU-safe media datagrams.
pub fn packetize_video_frame(
    codec: VideoCodec,
    epoch: u16,
    frame_id: u32,
    capture_timestamp_us: u64,
    is_keyframe: bool,
    is_codec_switch_sync: bool,
    encoded_data: &Bytes,
    max_payload: usize,
) -> Vec<MediaDatagram> {
    let chunk_size = max_payload.max(256);
    let total_chunks = encoded_data.len().div_ceil(chunk_size).max(1) as u16;
    let mut base_flags = 0u8;
    if is_keyframe {
        base_flags |= media_flags::KEYFRAME;
    }
    if is_codec_switch_sync {
        base_flags |= media_flags::CODEC_SWITCH_SYNC;
    }

    let mut out = Vec::with_capacity(total_chunks as usize);
    if encoded_data.is_empty() {
        out.push(MediaDatagram {
            header: MediaPacketHeader {
                version: PROTOCOL_VERSION,
                packet_type: MediaPacketType::VideoChunk,
                codec,
                flags: base_flags | media_flags::END_OF_FRAME,
                epoch,
                frame_id,
                chunk_index: 0,
                chunk_count: 1,
                capture_timestamp_us,
            },
            payload: Bytes::new(),
        });
        return out;
    }

    for idx in 0..total_chunks {
        let start = (idx as usize) * chunk_size;
        let end = (start + chunk_size).min(encoded_data.len());
        let mut flags = base_flags;
        if idx + 1 == total_chunks {
            flags |= media_flags::END_OF_FRAME;
        }
        out.push(MediaDatagram {
            header: MediaPacketHeader {
                version: PROTOCOL_VERSION,
                packet_type: MediaPacketType::VideoChunk,
                codec,
                flags,
                epoch,
                frame_id,
                chunk_index: idx,
                chunk_count: total_chunks,
                capture_timestamp_us,
            },
            payload: encoded_data.slice(start..end),
        });
    }
    out
}

/// Monitor descriptor advertised by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub is_primary: bool,
}

/// Codec capability entry exchanged during handshake and renegotiation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecCapability {
    pub codec: VideoCodec,
    pub encoder_accel: HardwareAccel,
    pub decoder_accel: HardwareAccel,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub supports_zero_bframes: bool,
    pub estimated_encode_ms: u32,
}

/// Streaming configuration negotiated between host and viewer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub codec: VideoCodec,
    pub mode: AdaptiveMode,
    pub quality_preset: QualityPreset,
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub gop_length: u32,
    pub zero_bframes: bool,
    pub hardware_accel: bool,
    pub low_latency_tuning: bool,
    pub audio_enabled: bool,
    pub clipboard_enabled: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H264,
            mode: AdaptiveMode::LowLatency,
            quality_preset: QualityPreset::UltraLowLatency,
            width: 1920,
            height: 1080,
            target_fps: 60,
            target_bitrate_kbps: 8_000,
            min_bitrate_kbps: 1_000,
            max_bitrate_kbps: 40_000,
            gop_length: 60,
            zero_bframes: true,
            hardware_accel: true,
            low_latency_tuning: true,
            audio_enabled: true,
            clipboard_enabled: true,
        }
    }
}

/// Mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Compact remote input event (always sent on the high-priority lane).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Normalized coordinates [0.0..=1.0] within the selected monitor.
    MouseMoveAbs { x_norm: f32, y_norm: f32 },
    MouseMoveRel { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseWheel { delta_x: i16, delta_y: i16 },
    /// Virtual keycode + hardware scancode for cross-platform fidelity.
    Key { key_code: u32, scan_code: u32, pressed: bool },
}

/// Receiver-to-sender real-time feedback for adaptive bitrate & codec switching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceiverFeedback {
    pub epoch: u16,
    pub last_received_frame_id: u32,
    pub rtt_ms: f32,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub decode_latency_ms: f32,
    pub render_latency_ms: f32,
    pub effective_fps: f32,
    pub received_bitrate_kbps: u32,
    pub decoder_queue_depth: u16,
    pub receiver_cpu_pct: f32,
    pub receiver_gpu_pct: f32,
    pub request_keyframe: bool,
}

/// Safe codec renegotiation messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodecSwitchProposal {
    pub proposal_id: u64,
    pub target_epoch: u16,
    pub target_codec: VideoCodec,
    pub target_bitrate_kbps: u32,
    pub target_fps: u32,
    pub target_width: u32,
    pub target_height: u32,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodecSwitchAck {
    pub proposal_id: u64,
    pub target_epoch: u16,
    pub accepted: bool,
    pub decoder_ready: bool,
    pub decoder_accel: HardwareAccel,
    pub reject_reason: Option<String>,
}

/// File transfer messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileOffer {
    pub transfer_id: u64,
    pub file_name: String,
    pub total_size: u64,
    pub sha256_hex: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileChunk {
    pub transfer_id: u64,
    pub offset: u64,
    pub data: Vec<u8>,
}

/// Audio packet payload (Opus or raw PCM frames).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioPacket {
    pub seq: u32,
    pub timestamp_us: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub is_opus: bool,
    pub data: Vec<u8>,
}

/// Reliable control-plane messages serialized with `bincode`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    // --- Handshake & Security ---
    ClientHello {
        protocol_version: u8,
        device_id: String,
        device_name: String,
        identity_pubkey: [u8; 32],
        ephemeral_pubkey: [u8; 32],
        signature: Vec<u8>,
        nonce: [u8; 16],
        capabilities: Vec<CodecCapability>,
        unattended_token: Option<String>,
    },
    ServerHello {
        protocol_version: u8,
        device_id: String,
        device_name: String,
        identity_pubkey: [u8; 32],
        ephemeral_pubkey: [u8; 32],
        signature: Vec<u8>,
        nonce: [u8; 16],
        capabilities: Vec<CodecCapability>,
        requires_user_approval: bool,
    },
    AuthDecision {
        approved: bool,
        reason: Option<String>,
        session_id: Option<String>,
        initial_config: Option<StreamConfig>,
        monitors: Vec<MonitorInfo>,
    },

    // --- High-priority Remote Input ---
    Input(InputEvent),

    // --- Video & Codec Control ---
    RequestKeyframe {
        epoch: u16,
        reason: String,
    },
    UpdateStreamConfig(StreamConfig),
    CodecSwitchPropose(CodecSwitchProposal),
    CodecSwitchAck(CodecSwitchAck),
    CodecSwitchCommit {
        proposal_id: u64,
        epoch: u16,
        sync_frame_id: u32,
    },
    CodecSwitchAbort {
        proposal_id: u64,
        revert_epoch: u16,
        reason: String,
    },

    // --- Display & Multi-monitor ---
    MonitorList(Vec<MonitorInfo>),
    SelectMonitor {
        monitor_id: u32,
    },

    // --- Telemetry & Timing ---
    Ping {
        seq: u64,
        sent_at_us: u64,
    },
    Pong {
        seq: u64,
        echo_sent_at_us: u64,
        responder_time_us: u64,
    },
    ReceiverFeedback(ReceiverFeedback),

    // --- Clipboard ---
    ClipboardSync {
        mime_type: String,
        content: Vec<u8>,
        sha256: [u8; 32],
    },

    // --- File Transfer ---
    FileOffer(FileOffer),
    FileResponse {
        transfer_id: u64,
        accepted: bool,
        reason: Option<String>,
    },
    FileChunk(FileChunk),
    FileComplete {
        transfer_id: u64,
        verified: bool,
    },
    FileAbort {
        transfer_id: u64,
        reason: String,
    },

    // --- Audio ---
    Audio(AudioPacket),

    // --- Session Lifecycle ---
    Disconnect {
        reason: String,
    },
}

/// Signaling & rendezvous server messages (between peers and `rustcast-server`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SignalingMessage {
    Register {
        device_id: String,
        device_name: String,
        identity_pubkey: [u8; 32],
        local_addrs: Vec<String>,
        public_addr: Option<String>,
    },
    Registered {
        device_id: String,
        observed_addr: String,
        relay_available: bool,
    },
    Heartbeat {
        device_id: String,
    },
    LookupPeer {
        target_device_id: String,
    },
    PeerInfo {
        target_device_id: String,
        online: bool,
        local_addrs: Vec<String>,
        public_addr: Option<String>,
        identity_pubkey: Option<[u8; 32]>,
    },
    PunchRequest {
        from_device_id: String,
        to_device_id: String,
        candidates: Vec<String>,
    },
    RelayOpen {
        session_token: String,
        from_device_id: String,
        to_device_id: String,
    },
    RelayReady {
        session_token: String,
        peer_connected: bool,
    },
    RelayFrame {
        session_token: String,
        payload: Vec<u8>,
    },
    Error {
        message: String,
    },
}

pub const MAX_CONTROL_MESSAGE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB (supports file chunks)

/// Length-prefixed binary encoding for ControlMessage (`[u32 len][bincode payload]`).
pub fn encode_control(msg: &ControlMessage) -> Result<Bytes, ProtocolError> {
    let payload = bincode::serialize(msg)?;
    if payload.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ProtocolError::PayloadTooLarge(payload.len()));
    }
    let mut buf = BytesMut::with_capacity(4 + payload.len());
    buf.put_u32(payload.len() as u32);
    buf.put_slice(&payload);
    Ok(buf.freeze())
}

pub fn decode_control_payload(payload: &[u8]) -> Result<ControlMessage, ProtocolError> {
    if payload.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ProtocolError::PayloadTooLarge(payload.len()));
    }
    Ok(bincode::deserialize(payload)?)
}

pub fn encode_signaling(msg: &SignalingMessage) -> Result<Bytes, ProtocolError> {
    let payload = bincode::serialize(msg)?;
    let mut buf = BytesMut::with_capacity(4 + payload.len());
    buf.put_u32(payload.len() as u32);
    buf.put_slice(&payload);
    Ok(buf.freeze())
}

pub fn decode_signaling_payload(payload: &[u8]) -> Result<SignalingMessage, ProtocolError> {
    Ok(bincode::deserialize(payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_header_roundtrip() {
        let header = MediaPacketHeader {
            version: PROTOCOL_VERSION,
            packet_type: MediaPacketType::VideoChunk,
            codec: VideoCodec::H265,
            flags: media_flags::KEYFRAME | media_flags::CODEC_SWITCH_SYNC,
            epoch: 7,
            frame_id: 42_001,
            chunk_index: 2,
            chunk_count: 5,
            capture_timestamp_us: 1_735_000_123_456,
        };
        let mut buf = BytesMut::new();
        header.encode_into(&mut buf);
        assert_eq!(buf.len(), MEDIA_HEADER_LEN);
        let decoded = MediaPacketHeader::decode(&buf).unwrap();
        assert_eq!(header, decoded);
        assert!(decoded.is_keyframe());
        assert!(decoded.is_codec_switch_sync());
    }

    #[test]
    fn packetize_and_parse_video_frame() {
        let frame = Bytes::from(vec![0xABu8; 3000]);
        let packets = packetize_video_frame(
            VideoCodec::H265,
            3,
            99,
            123_456,
            true,
            false,
            &frame,
            1200,
        );
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].payload.len(), 1200);
        assert_eq!(packets[1].payload.len(), 1200);
        assert_eq!(packets[2].payload.len(), 600);
        assert_eq!(packets[2].header.flags & media_flags::END_OF_FRAME, media_flags::END_OF_FRAME);

        let wire = packets[1].to_bytes();
        let parsed = MediaDatagram::from_bytes(wire).unwrap();
        assert_eq!(parsed.header.frame_id, 99);
        assert_eq!(parsed.header.chunk_index, 1);
        assert_eq!(parsed.payload.len(), 1200);
    }

    #[test]
    fn control_message_roundtrip() {
        let msg = ControlMessage::CodecSwitchPropose(CodecSwitchProposal {
            proposal_id: 10,
            target_epoch: 2,
            target_codec: VideoCodec::H265,
            target_bitrate_kbps: 10_000,
            target_fps: 60,
            target_width: 1920,
            target_height: 1080,
            reason: "NVENC HEVC lower latency".into(),
        });
        let encoded = encode_control(&msg).unwrap();
        let decoded = decode_control_payload(&encoded[4..]).unwrap();
        assert_eq!(msg, decoded);
    }
}
