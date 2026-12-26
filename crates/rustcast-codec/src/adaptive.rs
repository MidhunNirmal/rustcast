//! Intelligent Adaptive Codec Controller & Safe Hot-Swap Coordinator.
//!
//! Modes:
//! - AUTO: selects optimal codec from measured HW support, latency, bandwidth, loss, CPU/GPU.
//! - LOW_LATENCY: prioritizes minimum encode+decode latency & frame queue depth.
//! - BALANCED: balances visual fidelity, latency, and bitrate efficiency.
//! - HIGH_QUALITY: maximizes sharpness and bitrate headroom (prefers HW H.265/AV1).
//! - LOW_BANDWIDTH: aggressively optimizes bits-per-pixel, scales FPS/resolution cleanly.
//! - MANUAL: respects explicit user codec/bitrate/FPS selection without unsolicited switches.
//!
//! Guarantees:
//! - Hysteresis (requires N consecutive samples before switching).
//! - Cooldown window (prevents oscillation on transient jitter).
//! - Minimum measurable benefit threshold.
//! - Safe 7-step renegotiation with IDR keyframe epoch sync and automatic rollback on failure.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rustcast_protocol::{
    AdaptiveMode, CodecCapability, CodecSwitchAck, CodecSwitchProposal, VideoCodec,
};
use serde::{Deserialize, Serialize};

/// Tunable thresholds for hysteresis, cooldown, and switching triggers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdaptiveThresholds {
    /// Minimum time between two codec switches.
    pub cooldown_secs: u64,
    /// Number of consecutive telemetry windows supporting the same candidate before switching.
    pub hysteresis_windows: usize,
    /// Minimum relative score gain (0.0..1.0) required to trigger a switch.
    pub min_benefit_margin: f32,
    /// Max acceptable encode latency in LOW_LATENCY mode before downgrading codec complexity.
    pub max_encode_latency_ms: f32,
    /// Max acceptable decode latency on the receiver.
    pub max_decode_latency_ms: f32,
    /// Bandwidth threshold (kbps) below which higher-compression codecs (H.265/AV1) are favored.
    pub low_bandwidth_kbps: u32,
    /// High packet loss percentage threshold.
    pub high_packet_loss_pct: f32,
    /// Handshake timeout when negotiating a codec switch with the peer.
    pub renegotiation_timeout_ms: u64,
}

impl Default for AdaptiveThresholds {
    fn default() -> Self {
        Self {
            cooldown_secs: 15,
            hysteresis_windows: 5,
            min_benefit_margin: 0.15,
            max_encode_latency_ms: 14.0,
            max_decode_latency_ms: 12.0,
            low_bandwidth_kbps: 4_500,
            high_packet_loss_pct: 2.5,
            renegotiation_timeout_ms: 2_500,
        }
    }
}

/// Real-time telemetry window fed into the adaptive controller.
#[derive(Debug, Clone, Default)]
pub struct RuntimeMetrics {
    pub encode_ms: f32,
    pub decode_ms: f32,
    pub rtt_ms: f32,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub available_bandwidth_kbps: u32,
    pub sender_cpu_pct: f32,
    pub sender_gpu_pct: f32,
    pub receiver_cpu_pct: f32,
    pub receiver_gpu_pct: f32,
    pub effective_fps: f32,
    pub target_fps: u32,
}

/// Action recommended by `AdaptiveCodecController::evaluate`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodecDecision {
    KeepCurrent {
        target_bitrate_kbps: u32,
        target_fps: u32,
    },
    SwitchCodec {
        target_codec: VideoCodec,
        target_bitrate_kbps: u32,
        target_fps: u32,
        reason: String,
        score_gain: f32,
    },
}

#[derive(Debug, Clone)]
struct PairCapability {
    codec: VideoCodec,
    hw_encode: bool,
    hw_decode: bool,
    est_encode_ms: f32,
}

/// Adaptive codec decision engine with hysteresis and cooldown protection.
pub struct AdaptiveCodecController {
    mode: AdaptiveMode,
    current_codec: VideoCodec,
    thresholds: AdaptiveThresholds,
    common_codecs: Vec<PairCapability>,
    last_switch_at: Instant,
    candidate_streak: VecDeque<VideoCodec>,
    measured_encode_ms: [(VideoCodec, f32); 3],
}

impl AdaptiveCodecController {
    pub fn new(
        mode: AdaptiveMode,
        initial_codec: VideoCodec,
        sender_caps: &[CodecCapability],
        receiver_caps: &[CodecCapability],
        thresholds: AdaptiveThresholds,
    ) -> Self {
        let common_codecs = intersect_capabilities(sender_caps, receiver_caps);
        Self {
            mode,
            current_codec: initial_codec,
            thresholds,
            common_codecs,
            // Allow an initial switch after a short warmup if needed.
            last_switch_at: Instant::now() - Duration::from_secs(30),
            candidate_streak: VecDeque::with_capacity(16),
            measured_encode_ms: [
                (VideoCodec::H264, 5.0),
                (VideoCodec::H265, 6.0),
                (VideoCodec::Av1, 16.0),
            ],
        }
    }

    pub fn set_mode(&mut self, mode: AdaptiveMode) {
        self.mode = mode;
        self.candidate_streak.clear();
    }

    pub fn mode(&self) -> AdaptiveMode {
        self.mode
    }

    pub fn current_codec(&self) -> VideoCodec {
        self.current_codec
    }

    pub fn notify_switch_committed(&mut self, new_codec: VideoCodec) {
        self.current_codec = new_codec;
        self.last_switch_at = Instant::now();
        self.candidate_streak.clear();
    }

    pub fn notify_switch_failed(&mut self) {
        // Apply cooldown even after a failed renegotiation so we don't thrash.
        self.last_switch_at = Instant::now();
        self.candidate_streak.clear();
    }

    /// Select the best initial codec before streaming starts based on negotiated hardware support.
    pub fn select_initial_codec(&self, manual_preference: VideoCodec) -> VideoCodec {
        if self.mode == AdaptiveMode::Manual {
            return manual_preference;
        }
        let baseline = RuntimeMetrics {
            available_bandwidth_kbps: 12_000,
            rtt_ms: 5.0,
            target_fps: 60,
            ..Default::default()
        };
        self.rank_codecs(&baseline)
            .first()
            .map(|(c, _)| *c)
            .unwrap_or(manual_preference)
    }

    /// Evaluate live session metrics and decide whether to adjust bitrate/FPS or switch codec.
    pub fn evaluate(&mut self, m: &RuntimeMetrics) -> CodecDecision {
        // Update EWMA measured encode cost for the active codec.
        if m.encode_ms > 0.0 {
            for (c, val) in &mut self.measured_encode_ms {
                if *c == self.current_codec {
                    *val = 0.25 * m.encode_ms + 0.75 * *val;
                }
            }
        }

        let (target_bitrate, target_fps) = self.compute_rate_adaptation(m);

        // MANUAL mode never initiates automatic codec switches.
        if self.mode == AdaptiveMode::Manual || self.common_codecs.len() <= 1 {
            return CodecDecision::KeepCurrent {
                target_bitrate_kbps: target_bitrate,
                target_fps,
            };
        }

        // Enforce cooldown between switches.
        if self.last_switch_at.elapsed() < Duration::from_secs(self.thresholds.cooldown_secs) {
            return CodecDecision::KeepCurrent {
                target_bitrate_kbps: target_bitrate,
                target_fps,
            };
        }

        let ranked = self.rank_codecs(m);
        let Some(&(best_codec, best_score)) = ranked.first() else {
            return CodecDecision::KeepCurrent {
                target_bitrate_kbps: target_bitrate,
                target_fps,
            };
        };

        let current_score = ranked
            .iter()
            .find(|(c, _)| *c == self.current_codec)
            .map(|(_, s)| *s)
            .unwrap_or(0.0);

        let relative_gain = if current_score > 0.01 {
            (best_score - current_score) / current_score
        } else {
            best_score
        };

        // Emergency latency escape hatch: if current codec blows past encode/decode latency budget.
        let latency_stressed = m.encode_ms > self.thresholds.max_encode_latency_ms
            || m.decode_ms > self.thresholds.max_decode_latency_ms;

        if best_codec != self.current_codec
            && (relative_gain >= self.thresholds.min_benefit_margin || latency_stressed)
        {
            self.candidate_streak.push_back(best_codec);
            while self.candidate_streak.len() > self.thresholds.hysteresis_windows {
                self.candidate_streak.pop_front();
            }

            let sustained = self.candidate_streak.len() >= self.thresholds.hysteresis_windows
                && self.candidate_streak.iter().all(|c| *c == best_codec);

            if sustained {
                let reason = format!(
                    "Mode={:?}: {} outperformed {} by {:.0}% (bw={}kbps, enc={:.1}ms, dec={:.1}ms, loss={:.1}%)",
                    self.mode,
                    best_codec.display_name(),
                    self.current_codec.display_name(),
                    relative_gain * 100.0,
                    m.available_bandwidth_kbps,
                    m.encode_ms,
                    m.decode_ms,
                    m.packet_loss_pct
                );
                return CodecDecision::SwitchCodec {
                    target_codec: best_codec,
                    target_bitrate_kbps: target_bitrate,
                    target_fps,
                    reason,
                    score_gain: relative_gain,
                };
            }
        } else {
            // Reset hysteresis streak on stability so transient glitches never accumulate.
            self.candidate_streak.clear();
        }

        CodecDecision::KeepCurrent {
            target_bitrate_kbps: target_bitrate,
            target_fps,
        }
    }

    fn compute_rate_adaptation(&self, m: &RuntimeMetrics) -> (u32, u32) {
        let bw = m.available_bandwidth_kbps.max(800);
        let loss_factor = if m.packet_loss_pct > self.thresholds.high_packet_loss_pct {
            0.78
        } else if m.packet_loss_pct > 1.0 {
            0.90
        } else {
            1.0
        };

        match self.mode {
            AdaptiveMode::LowLatency => {
                let br = ((bw as f32 * 0.80 * loss_factor) as u32).clamp(2_000, 25_000);
                (br, m.target_fps.max(60))
            }
            AdaptiveMode::HighQuality => {
                let br = ((bw as f32 * 0.90 * loss_factor) as u32).clamp(6_000, 45_000);
                (br, m.target_fps.max(60))
            }
            AdaptiveMode::LowBandwidth => {
                let br = ((bw as f32 * 0.65 * loss_factor) as u32).clamp(800, 5_000);
                let fps = if bw < 2_000 { 30 } else { 45 };
                (br, fps)
            }
            AdaptiveMode::Balanced | AdaptiveMode::Auto | AdaptiveMode::Manual => {
                let br = ((bw as f32 * 0.82 * loss_factor) as u32).clamp(1_500, 30_000);
                let fps = if bw < 1_800 { 30 } else { m.target_fps.max(60) };
                (br, fps)
            }
        }
    }

    fn rank_codecs(&self, m: &RuntimeMetrics) -> Vec<(VideoCodec, f32)> {
        let mut scores: Vec<(VideoCodec, f32)> = self
            .common_codecs
            .iter()
            .map(|cap| {
                let measured_enc = self
                    .measured_encode_ms
                    .iter()
                    .find(|(c, _)| *c == cap.codec)
                    .map(|(_, v)| *v)
                    .unwrap_or(cap.est_encode_ms);

                // Compression efficiency score (bits-per-pixel fidelity)
                let compression = match cap.codec {
                    VideoCodec::H264 => 0.68,
                    VideoCodec::H265 => 0.90,
                    VideoCodec::Av1 => 1.00,
                };

                // Hardware acceleration bonus (massive impact on latency + CPU overhead)
                let hw_score = match (cap.hw_encode, cap.hw_decode) {
                    (true, true) => 1.00,
                    (true, false) => 0.72,
                    (false, true) => 0.48,
                    (false, false) => 0.25,
                };

                // Latency score inversely proportional to encode latency
                let latency_score = (1.0 - (measured_enc / 30.0).min(0.95)).max(0.05);

                // CPU headroom penalty for software codecs when CPU is already busy
                let cpu_penalty = if !cap.hw_encode && m.sender_cpu_pct > 65.0 {
                    0.55
                } else {
                    1.0
                };

                // Weighting by selected AdaptiveMode
                let (w_lat, w_hw, w_comp) = match self.mode {
                    AdaptiveMode::LowLatency => (0.50, 0.38, 0.12),
                    AdaptiveMode::HighQuality => (0.18, 0.32, 0.50),
                    AdaptiveMode::LowBandwidth => (0.15, 0.25, 0.60),
                    AdaptiveMode::Balanced => (0.35, 0.35, 0.30),
                    AdaptiveMode::Auto | AdaptiveMode::Manual => {
                        if m.available_bandwidth_kbps < self.thresholds.low_bandwidth_kbps {
                            (0.22, 0.30, 0.48)
                        } else if m.rtt_ms < 15.0 {
                            // LAN / ultra-fast link: prioritize responsiveness + HW H.265/H.264
                            (0.45, 0.35, 0.20)
                        } else {
                            (0.32, 0.33, 0.35)
                        }
                    }
                };

                let total = (latency_score * w_lat + hw_score * w_hw + compression * w_comp)
                    * cpu_penalty;
                (cap.codec, total)
            })
            .collect();

        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        scores
    }
}

fn intersect_capabilities(
    sender: &[CodecCapability],
    receiver: &[CodecCapability],
) -> Vec<PairCapability> {
    let mut out = Vec::new();
    for s in sender {
        if let Some(r) = receiver.iter().find(|r| r.codec == s.codec) {
            out.push(PairCapability {
                codec: s.codec,
                hw_encode: s.encoder_accel.is_hardware(),
                hw_decode: r.decoder_accel.is_hardware(),
                est_encode_ms: s.estimated_encode_ms as f32,
            });
        }
    }
    if out.is_empty() {
        out.push(PairCapability {
            codec: VideoCodec::H264,
            hw_encode: false,
            hw_decode: false,
            est_encode_ms: 8.0,
        });
    }
    out
}

/// Explicit state machine for zero-disconnect, keyframe-synchronized codec hot-swapping.
#[derive(Debug, Clone, PartialEq)]
pub enum CodecSwitchState {
    Idle,
    Negotiating {
        proposal: CodecSwitchProposal,
        started_at: Instant,
    },
    PreparingStandby {
        proposal: CodecSwitchProposal,
        started_at: Instant,
    },
    AwaitingSyncKeyframe {
        proposal: CodecSwitchProposal,
        started_at: Instant,
    },
}

pub struct CodecSwitchCoordinator {
    current_epoch: u16,
    next_proposal_id: u64,
    state: CodecSwitchState,
    timeout: Duration,
}

impl CodecSwitchCoordinator {
    pub fn new(initial_epoch: u16, timeout: Duration) -> Self {
        Self {
            current_epoch: initial_epoch,
            next_proposal_id: 1,
            state: CodecSwitchState::Idle,
            timeout,
        }
    }

    pub fn current_epoch(&self) -> u16 {
        self.current_epoch
    }

    pub fn state(&self) -> &CodecSwitchState {
        &self.state
    }

    /// Step 1-3: Begin renegotiation and emit a `CodecSwitchProposal` for the peer.
    pub fn begin_proposal(
        &mut self,
        target_codec: VideoCodec,
        target_bitrate_kbps: u32,
        target_fps: u32,
        target_width: u32,
        target_height: u32,
        reason: String,
    ) -> Option<CodecSwitchProposal> {
        if !matches!(self.state, CodecSwitchState::Idle) {
            return None;
        }
        let proposal = CodecSwitchProposal {
            proposal_id: self.next_proposal_id,
            target_epoch: self.current_epoch.wrapping_add(1).max(1),
            target_codec,
            target_bitrate_kbps,
            target_fps,
            target_width,
            target_height,
            reason,
        };
        self.next_proposal_id += 1;
        self.state = CodecSwitchState::Negotiating {
            proposal: proposal.clone(),
            started_at: Instant::now(),
        };
        Some(proposal)
    }

    /// Step 4: Handle receiver's `CodecSwitchAck`. Returns `Ok(proposal)` to start standby encoder,
    /// or `Err(reason)` if receiver rejected (automatically rolling back to Idle).
    pub fn on_ack(&mut self, ack: &CodecSwitchAck) -> Result<CodecSwitchProposal, String> {
        let CodecSwitchState::Negotiating {
            proposal,
            started_at,
        } = self.state.clone()
        else {
            return Err("Not awaiting codec switch ack".into());
        };
        if ack.proposal_id != proposal.proposal_id {
            return Err("Mismatched proposal id".into());
        }
        if !ack.accepted || !ack.decoder_ready {
            self.state = CodecSwitchState::Idle;
            return Err(ack
                .reject_reason
                .clone()
                .unwrap_or_else(|| "Peer rejected codec switch".into()));
        }
        self.state = CodecSwitchState::PreparingStandby {
            proposal: proposal.clone(),
            started_at,
        };
        Ok(proposal)
    }

    /// Step 5: Standby encoder initialized; wait for its first IDR keyframe to synchronize cutover.
    pub fn on_standby_ready(&mut self) -> bool {
        if let CodecSwitchState::PreparingStandby {
            proposal,
            started_at,
        } = self.state.clone()
        {
            self.state = CodecSwitchState::AwaitingSyncKeyframe {
                proposal,
                started_at,
            };
            true
        } else {
            false
        }
    }

    /// Step 6-7: Keyframe emitted on the new encoder — commit epoch and return switch duration.
    pub fn on_sync_keyframe_emitted(&mut self) -> Option<(CodecSwitchProposal, Duration)> {
        if let CodecSwitchState::AwaitingSyncKeyframe {
            proposal,
            started_at,
        } = self.state.clone()
        {
            self.current_epoch = proposal.target_epoch;
            self.state = CodecSwitchState::Idle;
            Some((proposal, started_at.elapsed()))
        } else {
            None
        }
    }

    /// Abort/rollback if timeout expired or standby encoder init failed.
    pub fn rollback(&mut self) -> u16 {
        self.state = CodecSwitchState::Idle;
        self.current_epoch
    }

    /// Check if an in-flight renegotiation timed out and requires safe rollback.
    pub fn check_timeout(&mut self) -> Option<u64> {
        let timed_out = match &self.state {
            CodecSwitchState::Idle => None,
            CodecSwitchState::Negotiating {
                proposal,
                started_at,
            }
            | CodecSwitchState::PreparingStandby {
                proposal,
                started_at,
            }
            | CodecSwitchState::AwaitingSyncKeyframe {
                proposal,
                started_at,
            } => {
                if started_at.elapsed() >= self.timeout {
                    Some(proposal.proposal_id)
                } else {
                    None
                }
            }
        };
        if timed_out.is_some() {
            self.state = CodecSwitchState::Idle;
        }
        timed_out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcast_protocol::HardwareAccel;

    fn sample_caps() -> Vec<CodecCapability> {
        vec![
            CodecCapability {
                codec: VideoCodec::H264,
                encoder_accel: HardwareAccel::Nvenc,
                decoder_accel: HardwareAccel::Cuvid,
                max_width: 3840,
                max_height: 2160,
                max_fps: 120,
                supports_zero_bframes: true,
                estimated_encode_ms: 3,
            },
            CodecCapability {
                codec: VideoCodec::H265,
                encoder_accel: HardwareAccel::Nvenc,
                decoder_accel: HardwareAccel::Cuvid,
                max_width: 3840,
                max_height: 2160,
                max_fps: 120,
                supports_zero_bframes: true,
                estimated_encode_ms: 4,
            },
            CodecCapability {
                codec: VideoCodec::Av1,
                encoder_accel: HardwareAccel::Software,
                decoder_accel: HardwareAccel::Software,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                supports_zero_bframes: true,
                estimated_encode_ms: 22,
            },
        ]
    }

    #[test]
    fn hysteresis_prevents_flapping_and_switches_on_sustained_benefit() {
        let caps = sample_caps();
        let thresholds = AdaptiveThresholds {
            cooldown_secs: 10,
            hysteresis_windows: 3,
            min_benefit_margin: 0.05,
            ..Default::default()
        };
        let mut ctrl = AdaptiveCodecController::new(
            AdaptiveMode::LowLatency,
            VideoCodec::Av1,
            &caps,
            &caps,
            thresholds,
        );

        let stressed = RuntimeMetrics {
            encode_ms: 24.0,
            decode_ms: 14.0,
            rtt_ms: 3.0,
            available_bandwidth_kbps: 15_000,
            sender_cpu_pct: 80.0,
            target_fps: 60,
            ..Default::default()
        };

        // First 2 windows must NOT switch yet (hysteresis = 3)
        assert!(matches!(ctrl.evaluate(&stressed), CodecDecision::KeepCurrent { .. }));
        assert!(matches!(ctrl.evaluate(&stressed), CodecDecision::KeepCurrent { .. }));

        // 3rd consecutive window triggers switch away from SW AV1 to HW H.264/H.265
        let decision = ctrl.evaluate(&stressed);
        match decision {
            CodecDecision::SwitchCodec { target_codec, .. } => {
                assert!(matches!(target_codec, VideoCodec::H264 | VideoCodec::H265));
                ctrl.notify_switch_committed(target_codec);
            }
            other => panic!("Expected SwitchCodec, got {other:?}"),
        }

        // Immediate follow-up must respect cooldown
        assert!(matches!(ctrl.evaluate(&stressed), CodecDecision::KeepCurrent { .. }));
    }

    #[test]
    fn safe_renegotiation_commit_and_rollback() {
        let mut coord = CodecSwitchCoordinator::new(1, Duration::from_secs(2));
        let prop = coord
            .begin_proposal(VideoCodec::H265, 8000, 60, 1920, 1080, "test".into())
            .unwrap();
        assert_eq!(prop.target_epoch, 2);

        // Reject rolls back to epoch 1
        let rej = CodecSwitchAck {
            proposal_id: prop.proposal_id,
            target_epoch: 2,
            accepted: false,
            decoder_ready: false,
            decoder_accel: HardwareAccel::Software,
            reject_reason: Some("no decoder".into()),
        };
        assert!(coord.on_ack(&rej).is_err());
        assert_eq!(coord.current_epoch(), 1);
        assert_eq!(*coord.state(), CodecSwitchState::Idle);

        // Accepted flow commits atomically on sync keyframe
        let prop2 = coord
            .begin_proposal(VideoCodec::H265, 8000, 60, 1920, 1080, "retry".into())
            .unwrap();
        let ack = CodecSwitchAck {
            proposal_id: prop2.proposal_id,
            target_epoch: 2,
            accepted: true,
            decoder_ready: true,
            decoder_accel: HardwareAccel::Cuvid,
            reject_reason: None,
        };
        coord.on_ack(&ack).unwrap();
        assert!(coord.on_standby_ready());
        let (committed, _) = coord.on_sync_keyframe_emitted().unwrap();
        assert_eq!(committed.target_codec, VideoCodec::H265);
        assert_eq!(coord.current_epoch(), 2);
    }
}
