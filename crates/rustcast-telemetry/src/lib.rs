//! Real-time performance controller & end-to-end latency breakdown telemetry.
//!
//! Tracks every stage independently rather than reporting network ping as total latency:
//!   End-to-End Latency = Capture + Encode + Network(one-way) + Decode + Render.

use std::collections::VecDeque;
use std::process::Command;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rustcast_protocol::{AdaptiveMode, HardwareAccel, TransportKind, VideoCodec};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, System};

/// Complete end-to-end latency breakdown in milliseconds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LatencyBreakdown {
    pub capture_ms: f32,
    pub encode_ms: f32,
    pub network_rtt_ms: f32,
    pub network_one_way_ms: f32,
    pub decode_ms: f32,
    pub render_ms: f32,
    pub total_e2e_ms: f32,
    pub p95_e2e_ms: f32,
}

/// Network transport health metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkMetrics {
    pub rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub bitrate_mbps: f32,
    pub target_bitrate_mbps: f32,
    pub frames_dropped_late: u64,
    pub frames_skipped_unchanged: u64,
}

/// System resource utilization metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub cpu_usage_pct: f32,
    pub gpu_usage_pct: f32,
    pub gpu_encoder_pct: f32,
    pub memory_mb: f32,
    pub process_memory_mb: f32,
}

/// Codec switch event recorded for the diagnostics timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecSwitchEvent {
    pub timestamp: DateTime<Utc>,
    pub from_codec: VideoCodec,
    pub to_codec: VideoCodec,
    pub epoch: u16,
    pub succeeded: bool,
    pub switch_duration_ms: f32,
    pub reason: String,
}

/// Full point-in-time diagnostic snapshot exposed to the Desktop UI & benchmarks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub timestamp: DateTime<Utc>,
    pub active_codec: VideoCodec,
    pub encoder_accel: HardwareAccel,
    pub decoder_accel: HardwareAccel,
    pub adaptive_mode: AdaptiveMode,
    pub transport: TransportKind,
    pub codec_epoch: u16,
    pub resolution: (u32, u32),
    pub target_fps: u32,
    pub effective_fps: f32,
    pub latency: LatencyBreakdown,
    pub network: NetworkMetrics,
    pub system: SystemMetrics,
    pub recent_switches: Vec<CodecSwitchEvent>,
}

/// Compact time-series point for sparklines and diagnostic charts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySample {
    pub ts_ms: i64,
    pub e2e_ms: f32,
    pub capture_ms: f32,
    pub encode_ms: f32,
    pub net_ms: f32,
    pub decode_ms: f32,
    pub render_ms: f32,
    pub fps: f32,
    pub bitrate_mbps: f32,
    pub rtt_ms: f32,
    pub loss_pct: f32,
}

struct WindowStats {
    samples: VecDeque<f32>,
    cap: usize,
    ewma: f32,
}

impl WindowStats {
    fn new(cap: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
            ewma: 0.0,
        }
    }

    fn push(&mut self, value: f32) {
        if self.samples.is_empty() {
            self.ewma = value;
        } else {
            self.ewma = 0.2 * value + 0.8 * self.ewma;
        }
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    #[allow(dead_code)]
    fn avg(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        self.samples.iter().sum::<f32>() / self.samples.len() as f32
    }

    fn percentile(&self, p: f32) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut sorted: Vec<f32> = self.samples.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = ((sorted.len() as f32 - 1.0) * p.clamp(0.0, 1.0)).round() as usize;
        sorted[idx]
    }
}

struct InnerState {
    active_codec: VideoCodec,
    encoder_accel: HardwareAccel,
    decoder_accel: HardwareAccel,
    adaptive_mode: AdaptiveMode,
    transport: TransportKind,
    codec_epoch: u16,
    resolution: (u32, u32),
    target_fps: u32,

    capture_ms: WindowStats,
    encode_ms: WindowStats,
    decode_ms: WindowStats,
    render_ms: WindowStats,
    e2e_ms: WindowStats,

    rtt_ms: f32,
    min_rtt_ms: f32,
    jitter_ms: f32,
    packet_loss_pct: f32,
    target_bitrate_mbps: f32,

    frame_times: VecDeque<Instant>,
    byte_samples: VecDeque<(Instant, usize)>,
    frames_dropped_late: u64,
    frames_skipped_unchanged: u64,

    system: SystemMetrics,
    history: VecDeque<TelemetrySample>,
    switches: VecDeque<CodecSwitchEvent>,
}

/// Thread-safe real-time performance telemetry collector.
pub struct PerformanceMonitor {
    state: Mutex<InnerState>,
    sys: Mutex<System>,
    last_sys_poll: Mutex<Instant>,
}

impl PerformanceMonitor {
    pub fn new() -> Self {
        let mut sys = System::new_all();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        Self {
            state: Mutex::new(InnerState {
                active_codec: VideoCodec::H265,
                encoder_accel: HardwareAccel::Software,
                decoder_accel: HardwareAccel::Software,
                adaptive_mode: AdaptiveMode::Auto,
                transport: TransportKind::UdpDirect,
                codec_epoch: 1,
                resolution: (1920, 1080),
                target_fps: 60,
                capture_ms: WindowStats::new(120),
                encode_ms: WindowStats::new(120),
                decode_ms: WindowStats::new(120),
                render_ms: WindowStats::new(120),
                e2e_ms: WindowStats::new(120),
                rtt_ms: 0.0,
                min_rtt_ms: f32::MAX,
                jitter_ms: 0.0,
                packet_loss_pct: 0.0,
                target_bitrate_mbps: 8.0,
                frame_times: VecDeque::with_capacity(240),
                byte_samples: VecDeque::with_capacity(240),
                frames_dropped_late: 0,
                frames_skipped_unchanged: 0,
                system: SystemMetrics::default(),
                history: VecDeque::with_capacity(300),
                switches: VecDeque::with_capacity(32),
            }),
            sys: Mutex::new(sys),
            last_sys_poll: Mutex::new(Instant::now() - Duration::from_secs(5)),
        }
    }

    pub fn set_stream_metadata(
        &self,
        codec: VideoCodec,
        encoder_accel: HardwareAccel,
        decoder_accel: HardwareAccel,
        mode: AdaptiveMode,
        transport: TransportKind,
        epoch: u16,
        resolution: (u32, u32),
        target_fps: u32,
        target_bitrate_mbps: f32,
    ) {
        let mut s = self.state.lock();
        s.active_codec = codec;
        s.encoder_accel = encoder_accel;
        s.decoder_accel = decoder_accel;
        s.adaptive_mode = mode;
        s.transport = transport;
        s.codec_epoch = epoch;
        s.resolution = resolution;
        s.target_fps = target_fps;
        s.target_bitrate_mbps = target_bitrate_mbps;
    }

    pub fn record_capture(&self, ms: f32) {
        self.state.lock().capture_ms.push(ms);
    }

    pub fn record_encode(&self, ms: f32, encoded_bytes: usize) {
        let now = Instant::now();
        let mut s = self.state.lock();
        s.encode_ms.push(ms);
        s.frame_times.push_back(now);
        s.byte_samples.push_back((now, encoded_bytes));
        let cutoff = now - Duration::from_secs(2);
        while s.frame_times.front().is_some_and(|t| *t < cutoff) {
            s.frame_times.pop_front();
        }
        while s.byte_samples.front().is_some_and(|(t, _)| *t < cutoff) {
            s.byte_samples.pop_front();
        }
        let e2e = s.capture_ms.ewma
            + s.encode_ms.ewma
            + (s.rtt_ms * 0.5)
            + s.decode_ms.ewma
            + s.render_ms.ewma;
        s.e2e_ms.push(e2e);
    }

    pub fn record_decode_and_render(&self, decode_ms: f32, render_ms: f32) {
        let mut s = self.state.lock();
        s.decode_ms.push(decode_ms);
        s.render_ms.push(render_ms);
    }

    pub fn record_network(&self, rtt_ms: f32, jitter_ms: f32, packet_loss_pct: f32) {
        let mut s = self.state.lock();
        s.rtt_ms = rtt_ms;
        if rtt_ms > 0.0 && rtt_ms < s.min_rtt_ms {
            s.min_rtt_ms = rtt_ms;
        }
        s.jitter_ms = jitter_ms;
        s.packet_loss_pct = packet_loss_pct;
    }

    pub fn inc_dropped_late(&self) {
        self.state.lock().frames_dropped_late += 1;
    }

    pub fn inc_skipped_unchanged(&self) {
        self.state.lock().frames_skipped_unchanged += 1;
    }

    pub fn record_codec_switch(&self, ev: CodecSwitchEvent) {
        let mut s = self.state.lock();
        if s.switches.len() >= 32 {
            s.switches.pop_front();
        }
        s.switches.push_back(ev);
    }

    /// Refresh CPU/RAM/GPU metrics (throttled to >=1s intervals to avoid syscall overhead).
    pub fn poll_system_metrics(&self) {
        let should_poll = {
            let mut last = self.last_sys_poll.lock();
            if last.elapsed() >= Duration::from_secs(1) {
                *last = Instant::now();
                true
            } else {
                false
            }
        };
        if !should_poll {
            return;
        }

        let mut sys = self.sys.lock();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let pid = Pid::from_u32(std::process::id());
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);

        let cpu_usage_pct = sys.global_cpu_usage();
        let memory_mb = sys.used_memory() as f32 / (1024.0 * 1024.0);
        let process_memory_mb = sys
            .process(pid)
            .map(|p| p.memory() as f32 / (1024.0 * 1024.0))
            .unwrap_or(0.0);
        drop(sys);

        let (gpu_usage_pct, gpu_encoder_pct) = query_nvidia_gpu_util().unwrap_or((0.0, 0.0));

        let mut s = self.state.lock();
        s.system = SystemMetrics {
            cpu_usage_pct,
            gpu_usage_pct,
            gpu_encoder_pct,
            memory_mb,
            process_memory_mb,
        };
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.poll_system_metrics();
        let mut s = self.state.lock();

        let effective_fps = if s.frame_times.len() >= 2 {
            let span = s
                .frame_times
                .back()
                .unwrap()
                .duration_since(*s.frame_times.front().unwrap())
                .as_secs_f32()
                .max(0.001);
            (s.frame_times.len() - 1) as f32 / span
        } else {
            0.0
        };

        let bitrate_mbps = if s.byte_samples.len() >= 2 {
            let span = s
                .byte_samples
                .back()
                .unwrap()
                .0
                .duration_since(s.byte_samples.front().unwrap().0)
                .as_secs_f32()
                .max(0.001);
            let total_bytes: usize = s.byte_samples.iter().map(|(_, b)| *b).sum();
            (total_bytes as f32 * 8.0) / (span * 1_000_000.0)
        } else {
            0.0
        };

        let cap = s.capture_ms.ewma;
        let enc = s.encode_ms.ewma;
        let net_ow = s.rtt_ms * 0.5;
        let dec = s.decode_ms.ewma;
        let ren = s.render_ms.ewma;
        let total = cap + enc + net_ow + dec + ren;

        let now = Utc::now();
        let sample = TelemetrySample {
            ts_ms: now.timestamp_millis(),
            e2e_ms: total,
            capture_ms: cap,
            encode_ms: enc,
            net_ms: net_ow,
            decode_ms: dec,
            render_ms: ren,
            fps: effective_fps,
            bitrate_mbps,
            rtt_ms: s.rtt_ms,
            loss_pct: s.packet_loss_pct,
        };
        if s.history.len() >= 180 {
            s.history.pop_front();
        }
        s.history.push_back(sample);

        TelemetrySnapshot {
            timestamp: now,
            active_codec: s.active_codec,
            encoder_accel: s.encoder_accel,
            decoder_accel: s.decoder_accel,
            adaptive_mode: s.adaptive_mode,
            transport: s.transport,
            codec_epoch: s.codec_epoch,
            resolution: s.resolution,
            target_fps: s.target_fps,
            effective_fps,
            latency: LatencyBreakdown {
                capture_ms: cap,
                encode_ms: enc,
                network_rtt_ms: s.rtt_ms,
                network_one_way_ms: net_ow,
                decode_ms: dec,
                render_ms: ren,
                total_e2e_ms: total,
                p95_e2e_ms: s.e2e_ms.percentile(0.95).max(total),
            },
            network: NetworkMetrics {
                rtt_ms: s.rtt_ms,
                min_rtt_ms: if s.min_rtt_ms == f32::MAX {
                    0.0
                } else {
                    s.min_rtt_ms
                },
                jitter_ms: s.jitter_ms,
                packet_loss_pct: s.packet_loss_pct,
                bitrate_mbps,
                target_bitrate_mbps: s.target_bitrate_mbps,
                frames_dropped_late: s.frames_dropped_late,
                frames_skipped_unchanged: s.frames_skipped_unchanged,
            },
            system: s.system.clone(),
            recent_switches: s.switches.iter().cloned().collect(),
        }
    }

    pub fn history(&self) -> Vec<TelemetrySample> {
        self.state.lock().history.iter().cloned().collect()
    }
}

impl Default for PerformanceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// Non-intrusive NVIDIA GPU + NVENC utilization sampler via `nvidia-smi`.
pub fn query_nvidia_gpu_util() -> Option<(f32, f32)> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=utilization.gpu,utilization.encoder",
        "--format=csv,noheader,nounits",
    ]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let first = line.lines().next()?;
    let mut parts = first.split(',').map(|p| p.trim().parse::<f32>().ok());
    let gpu = parts.next()?.unwrap_or(0.0);
    let enc = parts.next().flatten().unwrap_or(0.0);
    Some((gpu, enc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_breakdown_sums_all_stages() {
        let mon = PerformanceMonitor::new();
        mon.record_capture(1.5);
        mon.record_encode(3.0, 24_000);
        mon.record_network(4.0, 0.4, 0.1);
        mon.record_decode_and_render(2.2, 0.8);
        let snap = mon.snapshot();
        // 1.5 + 3.0 + (4.0 / 2) + 2.2 + 0.8 = 9.5 ms
        assert!((snap.latency.total_e2e_ms - 9.5).abs() < 0.05);
        assert_eq!(snap.latency.network_rtt_ms, 4.0);
        assert_eq!(snap.latency.network_one_way_ms, 2.0);
    }
}
