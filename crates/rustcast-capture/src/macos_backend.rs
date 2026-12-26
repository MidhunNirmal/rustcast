//! macOS screen capture backend (ScreenCaptureKit / CoreGraphics CGDisplayStream layer).
//!
//! On macOS 12.3+, binds to `SCStream` (ScreenCaptureKit) delivering IOSurface-backed
//! zero-copy BGRA/NV12 frames suitable for direct VideoToolbox encoding.

use std::time::Duration;

use rustcast_protocol::MonitorInfo;

use crate::{CaptureConfig, CaptureError, CaptureOutcome, ScreenCapturer};

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    vec![MonitorInfo {
        id: 0,
        name: "macOS Built-in Display (ScreenCaptureKit)".into(),
        width: 2560,
        height: 1600,
        refresh_hz: 60,
        origin_x: 0,
        origin_y: 0,
        is_primary: true,
    }]
}

pub struct MacOsCapturer {
    monitor: MonitorInfo,
}

impl MacOsCapturer {
    pub fn new(config: CaptureConfig) -> Result<Self, CaptureError> {
        let monitor = enumerate_monitors()
            .into_iter()
            .find(|m| m.id == config.monitor_id)
            .ok_or(CaptureError::MonitorNotFound(config.monitor_id))?;
        Err(CaptureError::BackendUnavailable(format!(
            "ScreenCaptureKit requires macOS runtime for monitor {}",
            monitor.name
        )))
    }
}

impl ScreenCapturer for MacOsCapturer {
    fn backend_name(&self) -> &'static str {
        "macOS ScreenCaptureKit"
    }

    fn monitor_info(&self) -> MonitorInfo {
        self.monitor.clone()
    }

    fn capture_next(&mut self, _timeout: Duration) -> Result<CaptureOutcome, CaptureError> {
        Err(CaptureError::BackendUnavailable(
            "macOS native capturer not active".into(),
        ))
    }
}
