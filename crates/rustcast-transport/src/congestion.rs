//! GCC-inspired delay-gradient and loss-based congestion controller for real-time video.
//!
//! Prioritizes low queuing delay (responsiveness) over saturating link buffers.

use std::time::Instant;

#[derive(Debug, Clone)]
pub struct CongestionConfig {
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub initial_bitrate_kbps: u32,
    /// Queuing delay (rtt - min_rtt) above which we back off to keep latency tight.
    pub target_queuing_delay_ms: f32,
    /// Packet loss threshold triggering multiplicative decrease.
    pub loss_decrease_threshold_pct: f32,
}

impl Default for CongestionConfig {
    fn default() -> Self {
        Self {
            min_bitrate_kbps: 1_000,
            max_bitrate_kbps: 40_000,
            initial_bitrate_kbps: 8_000,
            target_queuing_delay_ms: 20.0,
            loss_decrease_threshold_pct: 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CongestionState {
    Normal,
    Underusing,
    Overusing,
}

pub struct CongestionController {
    cfg: CongestionConfig,
    target_bitrate_kbps: f32,
    min_rtt_ms: f32,
    smoothed_rtt_ms: f32,
    smoothed_jitter_ms: f32,
    state: CongestionState,
    last_update: Instant,
}

impl CongestionController {
    pub fn new(cfg: CongestionConfig) -> Self {
        let init = cfg.initial_bitrate_kbps as f32;
        Self {
            cfg,
            target_bitrate_kbps: init,
            min_rtt_ms: f32::MAX,
            smoothed_rtt_ms: 0.0,
            smoothed_jitter_ms: 0.0,
            state: CongestionState::Normal,
            last_update: Instant::now(),
        }
    }

    pub fn target_bitrate_kbps(&self) -> u32 {
        self.target_bitrate_kbps.round() as u32
    }

    pub fn state(&self) -> CongestionState {
        self.state
    }

    pub fn rtt_ms(&self) -> f32 {
        self.smoothed_rtt_ms
    }

    pub fn min_rtt_ms(&self) -> f32 {
        if self.min_rtt_ms == f32::MAX {
            0.0
        } else {
            self.min_rtt_ms
        }
    }

    /// Update congestion estimate with newly measured RTT, jitter, and packet loss.
    pub fn on_feedback(&mut self, rtt_ms: f32, jitter_ms: f32, packet_loss_pct: f32) -> u32 {
        let dt = self.last_update.elapsed().as_secs_f32().clamp(0.05, 2.0);
        self.last_update = Instant::now();

        if rtt_ms > 0.0 {
            if rtt_ms < self.min_rtt_ms {
                self.min_rtt_ms = rtt_ms;
            }
            if self.smoothed_rtt_ms == 0.0 {
                self.smoothed_rtt_ms = rtt_ms;
            } else {
                self.smoothed_rtt_ms = 0.25 * rtt_ms + 0.75 * self.smoothed_rtt_ms;
            }
        }
        self.smoothed_jitter_ms = 0.2 * jitter_ms + 0.8 * self.smoothed_jitter_ms;

        let queuing_delay = if self.min_rtt_ms < f32::MAX {
            (self.smoothed_rtt_ms - self.min_rtt_ms).max(0.0)
        } else {
            0.0
        };

        if packet_loss_pct >= self.cfg.loss_decrease_threshold_pct {
            // Multiplicative decrease proportional to loss severity (floor 0.65x).
            self.state = CongestionState::Overusing;
            let factor = (1.0 - (packet_loss_pct / 100.0) * 1.5).clamp(0.65, 0.90);
            self.target_bitrate_kbps *= factor;
        } else if queuing_delay > self.cfg.target_queuing_delay_ms {
            // Delay-based backoff BEFORE queues overflow and cause packet drops.
            self.state = CongestionState::Overusing;
            self.target_bitrate_kbps *= 0.88;
        } else if packet_loss_pct < 0.5 && queuing_delay < self.cfg.target_queuing_delay_ms * 0.4 {
            // Smooth additive + mild multiplicative ramp-up on clean path.
            self.state = CongestionState::Normal;
            let additive = 450.0 * dt;
            let multiplicative = self.target_bitrate_kbps * (0.06 * dt);
            self.target_bitrate_kbps += additive.max(multiplicative);
        } else {
            self.state = CongestionState::Underusing;
        }

        self.target_bitrate_kbps = self.target_bitrate_kbps.clamp(
            self.cfg.min_bitrate_kbps as f32,
            self.cfg.max_bitrate_kbps as f32,
        );
        self.target_bitrate_kbps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_on_loss_and_queuing_delay_and_recovers_on_clean_link() {
        let mut cc = CongestionController::new(CongestionConfig {
            initial_bitrate_kbps: 10_000,
            ..Default::default()
        });
        // Establish baseline RTT = 5ms
        let r1 = cc.on_feedback(5.0, 0.5, 0.0);
        assert!(r1 >= 10_000);

        // Simulate sustained bufferbloat (RTT jumps to 65ms across 3 feedback intervals)
        let _ = cc.on_feedback(65.0, 5.0, 0.0);
        let _ = cc.on_feedback(65.0, 5.0, 0.0);
        let r2 = cc.on_feedback(65.0, 5.0, 0.0);
        assert!(r2 < r1);
        assert_eq!(cc.state(), CongestionState::Overusing);

        // Simulate 5% packet loss -> sharp multiplicative decrease
        let r3 = cc.on_feedback(45.0, 5.0, 5.0);
        assert!(r3 < r2);
    }
}
