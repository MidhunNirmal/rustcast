//! High-performance cross-platform screen capture with hardware dirty-region detection,
//! change-based frame gating, multi-monitor enumeration, and zero-allocation buffer reuse.

pub mod dirty;
pub mod synthetic;

#[cfg(target_os = "windows")]
pub mod windows_backend;
#[cfg(target_os = "linux")]
pub mod linux_backend;
#[cfg(target_os = "macos")]
pub mod macos_backend;

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustcast_protocol::MonitorInfo;
use thiserror::Error;

pub use dirty::{DirtyRect, DirtyRegionDetector};

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("monitor id {0} not found")]
    MonitorNotFound(u32),
    #[error("capture backend unavailable: {0}")]
    BackendUnavailable(String),
    #[error("capture failed: {0}")]
    CaptureFailed(String),
    #[error("output geometry changed ({width}x{height})")]
    GeometryChanged { width: u32, height: u32 },
}

/// Pixel format produced by capture backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
}

/// Captured raw frame stored in an immutable shared buffer for zero-copy fanout.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub monitor_id: u32,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    /// Shared BGRA/RGBA pixel buffer (zero-copy Arc cloning across encoder/preview/diff).
    pub data: Arc<Vec<u8>>,
    pub dirty_rects: Vec<DirtyRect>,
    pub dirty_ratio: f32,
    pub capture_timestamp_us: u64,
    pub capture_duration: Duration,
    pub backend_name: &'static str,
}

/// Result of polling the capture backend.
#[derive(Debug)]
pub enum CaptureOutcome {
    /// New or modified frame ready to encode.
    Frame(CapturedFrame),
    /// Screen is visually identical to the previous frame — skip encoding to save CPU/GPU/bandwidth.
    Unchanged { capture_duration: Duration },
}

/// Configuration for a capture session.
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub monitor_id: u32,
    pub target_fps: u32,
    pub skip_unchanged: bool,
    /// Minimum dirty area fraction (0.0..1.0) required to emit a frame when `skip_unchanged` is true.
    pub min_dirty_ratio: f32,
    /// Force periodic refresh even if unchanged (e.g., for IDR/receiver sync).
    pub max_unchanged_interval: Duration,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            monitor_id: 0,
            target_fps: 60,
            skip_unchanged: true,
            min_dirty_ratio: 0.0001,
            max_unchanged_interval: Duration::from_secs(2),
        }
    }
}

/// Cross-platform capture backend trait.
pub trait ScreenCapturer: Send {
    fn backend_name(&self) -> &'static str;
    fn monitor_info(&self) -> MonitorInfo;
    fn capture_next(&mut self, timeout: Duration) -> Result<CaptureOutcome, CaptureError>;
}

/// Enumerate all active monitors on the current machine.
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    #[cfg(target_os = "windows")]
    {
        let list = windows_backend::enumerate_monitors();
        if !list.is_empty() {
            return list;
        }
    }
    #[cfg(target_os = "linux")]
    {
        let list = linux_backend::enumerate_monitors();
        if !list.is_empty() {
            return list;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let list = macos_backend::enumerate_monitors();
        if !list.is_empty() {
            return list;
        }
    }
    vec![MonitorInfo {
        id: 0,
        name: "Primary Display (Fallback)".into(),
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        origin_x: 0,
        origin_y: 0,
        is_primary: true,
    }]
}

/// Create the fastest native screen capturer available on this platform, with graceful fallbacks.
pub fn create_best_capturer(config: CaptureConfig) -> Result<Box<dyn ScreenCapturer>, CaptureError> {
    #[cfg(target_os = "windows")]
    {
        // Try hardware-accelerated DXGI Desktop Duplication first.
        match windows_backend::DxgiCapturer::new(config.clone()) {
            Ok(cap) => {
                tracing::info!(
                    monitor = config.monitor_id,
                    "Initialized Windows DXGI Desktop Duplication capturer"
                );
                return Ok(Box::new(cap));
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "DXGI Desktop Duplication unavailable; falling back to persistent zero-alloc GDI BitBlt"
                );
            }
        }
        match windows_backend::GdiCapturer::new(config.clone()) {
            Ok(cap) => {
                tracing::info!(
                    monitor = config.monitor_id,
                    "Initialized Windows GDI BitBlt capturer"
                );
                return Ok(Box::new(cap));
            }
            Err(err) => {
                tracing::warn!(error = %err, "GDI capturer failed; falling back to synthetic capturer");
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(cap) = linux_backend::LinuxCapturer::new(config.clone()) {
            return Ok(Box::new(cap));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(cap) = macos_backend::MacOsCapturer::new(config.clone()) {
            return Ok(Box::new(cap));
        }
    }

    Ok(Box::new(synthetic::SyntheticCapturer::new(1920, 1080, config.target_fps)))
}

/// Monotonic microsecond clock used across capture -> encode -> transport -> decode for E2E latency.
pub fn monotonic_now_us() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let origin = START.get_or_init(Instant::now);
    origin.elapsed().as_micros() as u64
}
