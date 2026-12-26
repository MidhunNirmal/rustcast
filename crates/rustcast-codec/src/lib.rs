//! Adaptive multi-codec video engine for RustCast (H.264, H.265/HEVC, AV1).
//!
//! Features:
//! - Live hardware encoder/decoder capability probing (NVENC, Intel QSV, AMD AMF, VA-API, VideoToolbox).
//! - First-class H.265/HEVC ultra-low-latency tuning (zero B-frames, ULL presets, repeat headers, short GOP).
//! - Persistent streaming encoder and decoder pipelines with accurate NAL/IVF access-unit framing.
//! - Intelligent Adaptive Codec Controller (AUTO, LOW_LATENCY, BALANCED, HIGH_QUALITY, LOW_BANDWIDTH, MANUAL)
//!   with hysteresis, cooldown, safe keyframe-synchronized renegotiation, and automatic rollback.

pub mod access_unit;
pub mod adaptive;
pub mod decoder;
pub mod encoder;
pub mod probe;

use bytes::Bytes;
use rustcast_protocol::{HardwareAccel, VideoCodec};
use std::time::Duration;
use thiserror::Error;

pub use adaptive::{
    AdaptiveCodecController, AdaptiveThresholds, CodecDecision, CodecSwitchCoordinator,
    CodecSwitchState, RuntimeMetrics,
};
pub use decoder::{DecodedFrame, VideoDecoder};
pub use encoder::{EncoderConfig, VideoEncoder};
pub use probe::{
    HardwareProbeReport, probe_system_codecs, refresh_system_codecs, resolve_ffmpeg_binary,
};

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("ffmpeg binary not found in PATH")]
    FfmpegNotFound,
    #[error("encoder initialization failed for {codec:?} ({accel:?}): {detail}")]
    EncoderInitFailed {
        codec: VideoCodec,
        accel: HardwareAccel,
        detail: String,
    },
    #[error("decoder initialization failed for {codec:?}: {detail}")]
    DecoderInitFailed { codec: VideoCodec, detail: String },
    #[error("encode error: {0}")]
    EncodeFailed(String),
    #[error("decode error: {0}")]
    DecodeFailed(String),
    #[error("codec operation timed out after {0:?}")]
    Timeout(Duration),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Output of encoding a single captured frame.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub codec: VideoCodec,
    pub accel: HardwareAccel,
    pub frame_id: u32,
    pub is_keyframe: bool,
    pub data: Bytes,
    pub capture_timestamp_us: u64,
    pub encode_duration: Duration,
}
