//! Deterministic animated desktop test-pattern capturer for reproducible benchmarks & headless tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rustcast_protocol::MonitorInfo;

use crate::{
    monotonic_now_us, CaptureError, CaptureOutcome, CapturedFrame, DirtyRect, PixelFormat,
    ScreenCapturer,
};

pub struct SyntheticCapturer {
    width: u32,
    height: u32,
    fps: u32,
    frame_index: u64,
    buffer: Vec<u8>,
}

impl SyntheticCapturer {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        let mut buffer = vec![0u8; (width * height * 4) as usize];
        // Initialize a realistic dark IDE/desktop background gradient + grid.
        for y in 0..height {
            for x in 0..width {
                let off = ((y * width + x) * 4) as usize;
                let grid = ((x % 64 == 0) || (y % 64 == 0)) as u8 * 18;
                buffer[off] = 28u8.wrapping_add(grid); // B
                buffer[off + 1] = 22u8.wrapping_add(((y * 20) / height.max(1)) as u8); // G
                buffer[off + 2] = 18u8.wrapping_add(((x * 16) / width.max(1)) as u8); // R
                buffer[off + 3] = 255; // A
            }
        }
        Self {
            width,
            height,
            fps,
            frame_index: 0,
            buffer,
        }
    }
}

impl ScreenCapturer for SyntheticCapturer {
    fn backend_name(&self) -> &'static str {
        "SyntheticPattern"
    }

    fn monitor_info(&self) -> MonitorInfo {
        MonitorInfo {
            id: 0,
            name: "Synthetic Benchmark Display".into(),
            width: self.width,
            height: self.height,
            refresh_hz: self.fps,
            origin_x: 0,
            origin_y: 0,
            is_primary: true,
        }
    }

    fn capture_next(&mut self, _timeout: Duration) -> Result<CaptureOutcome, CaptureError> {
        let start = Instant::now();
        let w = self.width;
        let h = self.height;
        let f = self.frame_index;
        self.frame_index += 1;

        // Animate a moving high-contrast window + scrolling ticker bar (realistic desktop motion).
        let box_w = (w / 6).max(64);
        let box_h = (h / 6).max(64);
        let bx = ((f * 13) as u32) % (w - box_w).max(1);
        let by = ((f * 7) as u32) % (h - box_h).max(1);

        // Erase small band & paint moving rectangle
        for y in by..(by + box_h).min(h) {
            let row = (y * w) as usize;
            for x in bx..(bx + box_w).min(w) {
                let off = (row + x as usize) * 4;
                self.buffer[off] = ((x + f as u32 * 3) & 0xFF) as u8;
                self.buffer[off + 1] = ((y + f as u32 * 5) & 0xFF) as u8;
                self.buffer[off + 2] = (180u32.wrapping_add(f as u32 * 7) & 0xFF) as u8;
                self.buffer[off + 3] = 255;
            }
        }

        let data = Arc::new(self.buffer.clone());
        let elapsed = start.elapsed();
        Ok(CaptureOutcome::Frame(CapturedFrame {
            monitor_id: 0,
            width: w,
            height: h,
            stride: (w * 4) as usize,
            format: PixelFormat::Bgra8,
            data,
            dirty_rects: vec![DirtyRect {
                x: bx,
                y: by,
                width: box_w,
                height: box_h,
            }],
            dirty_ratio: (box_w * box_h) as f32 / (w * h) as f32,
            capture_timestamp_us: monotonic_now_us(),
            capture_duration: elapsed,
            backend_name: self.backend_name(),
        }))
    }
}
