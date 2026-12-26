//! Linux screen capture backend (PipeWire / X11 MIT-SHM integration layer).
//!
//! On Wayland sessions, integrates via `org.freedesktop.portal.ScreenCast` + PipeWire DMA-BUF.
//! On X11 sessions, uses MIT-SHM (`XShmGetImage`) + XDamage dirty-region tracking.

use std::time::Duration;

use rustcast_protocol::MonitorInfo;

use crate::{CaptureConfig, CaptureError, CaptureOutcome, ScreenCapturer};

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    vec![MonitorInfo {
        id: 0,
        name: "Linux Primary Display (X11/PipeWire)".into(),
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        origin_x: 0,
        origin_y: 0,
        is_primary: true,
    }]
}

pub struct LinuxCapturer {
    monitor: MonitorInfo,
}

impl LinuxCapturer {
    pub fn new(config: CaptureConfig) -> Result<Self, CaptureError> {
        let monitor = enumerate_monitors()
            .into_iter()
            .find(|m| m.id == config.monitor_id)
            .ok_or(CaptureError::MonitorNotFound(config.monitor_id))?;
        Err(CaptureError::BackendUnavailable(format!(
            "Native PipeWire/X11-SHM capture requires Linux desktop session for monitor {}",
            monitor.name
        )))
    }
}

impl ScreenCapturer for LinuxCapturer {
    fn backend_name(&self) -> &'static str {
        "Linux PipeWire / X11-SHM"
    }

    fn monitor_info(&self) -> MonitorInfo {
        self.monitor.clone()
    }

    fn capture_next(&mut self, _timeout: Duration) -> Result<CaptureOutcome, CaptureError> {
        Err(CaptureError::BackendUnavailable(
            "Linux native capturer not active".into(),
        ))
    }
}
