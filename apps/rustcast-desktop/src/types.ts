export type VideoCodec = "H264" | "H265" | "Av1";
export type AdaptiveMode =
  | "Auto"
  | "LowLatency"
  | "Balanced"
  | "HighQuality"
  | "LowBandwidth"
  | "Manual";
export type QualityPreset =
  | "UltraLowLatency"
  | "Balanced"
  | "HighQuality"
  | "LosslessLike"
  | "BandwidthSaver";

export interface MonitorInfo {
  id: number;
  name: string;
  width: number;
  height: number;
  refresh_hz: number;
  origin_x: number;
  origin_y: number;
  is_primary: boolean;
}

export interface ProbedEncoder {
  codec: VideoCodec;
  accel: string;
  ffmpeg_name: string;
  available: boolean;
  probe_ms: number;
  note: string;
}

export interface HardwareProbeReport {
  ffmpeg_available: boolean;
  ffmpeg_version: string;
  encoders: ProbedEncoder[];
}

export interface StreamConfig {
  codec: VideoCodec;
  mode: AdaptiveMode;
  quality_preset: QualityPreset;
  width: number;
  height: number;
  target_fps: number;
  target_bitrate_kbps: number;
  min_bitrate_kbps: number;
  max_bitrate_kbps: number;
  gop_length: number;
  zero_bframes: boolean;
  hardware_accel: boolean;
  low_latency_tuning: boolean;
  audio_enabled: boolean;
  clipboard_enabled: boolean;
}

export interface AdaptiveThresholds {
  cooldown_secs: number;
  hysteresis_windows: number;
  min_benefit_margin: number;
  max_encode_latency_ms: number;
  max_decode_latency_ms: number;
  low_bandwidth_kbps: number;
  high_packet_loss_pct: number;
  renegotiation_timeout_ms: number;
}

export interface DiscoveredPeer {
  device_id: string;
  device_name: string;
  address: string;
  ip: string;
  quic_port: number;
  last_seen_secs_ago: number;
}

export interface DeviceInfoPayload {
  device_id: string;
  device_name: string;
  lan_ip: string | null;
  monitors: MonitorInfo[];
  hardware_probe: HardwareProbeReport;
  host_running: boolean;
  host_addr: string | null;
  signaling_server: string | null;
  stream_config: StreamConfig;
  thresholds: AdaptiveThresholds;
  unattended_enabled: boolean;
}

export interface LatencyBreakdown {
  capture_ms: number;
  encode_ms: number;
  network_rtt_ms: number;
  network_one_way_ms: number;
  decode_ms: number;
  render_ms: number;
  total_e2e_ms: number;
  p95_e2e_ms: number;
}

export interface NetworkMetrics {
  rtt_ms: number;
  min_rtt_ms: number;
  jitter_ms: number;
  packet_loss_pct: number;
  bitrate_mbps: number;
  target_bitrate_mbps: number;
  frames_dropped_late: number;
  frames_skipped_unchanged: number;
}

export interface SystemMetrics {
  cpu_usage_pct: number;
  gpu_usage_pct: number;
  gpu_encoder_pct: number;
  memory_mb: number;
  process_memory_mb: number;
}

export interface CodecSwitchEvent {
  timestamp: string;
  from_codec: VideoCodec;
  to_codec: VideoCodec;
  epoch: number;
  succeeded: boolean;
  switch_duration_ms: number;
  reason: string;
}

export interface TelemetrySnapshot {
  timestamp: string;
  active_codec: VideoCodec;
  encoder_accel: string;
  decoder_accel: string;
  adaptive_mode: AdaptiveMode;
  transport: string;
  codec_epoch: number;
  resolution: [number, number];
  target_fps: number;
  effective_fps: number;
  latency: LatencyBreakdown;
  network: NetworkMetrics;
  system: SystemMetrics;
  recent_switches: CodecSwitchEvent[];
}

export interface TelemetrySample {
  ts_ms: number;
  e2e_ms: number;
  capture_ms: number;
  encode_ms: number;
  net_ms: number;
  decode_ms: number;
  render_ms: number;
  fps: number;
  bitrate_mbps: number;
  rtt_ms: number;
  loss_pct: number;
}

export interface SavedDevice {
  device_id: string;
  name: string;
  address: string;
  last_connected: string | null;
  favorite: boolean;
  preferred_codec: VideoCodec | null;
}

export interface SessionStatus {
  active: boolean;
  role: string;
  session_id: string | null;
  peer_device_id: string | null;
  peer_device_name: string | null;
  peer_addr: string | null;
  monitors: MonitorInfo[];
  active_monitor_id: number;
  config: StreamConfig;
}

export interface IncomingApprovalEvent {
  request_id: string;
  peer_device_id: string;
  peer_device_name: string;
  peer_addr: string;
}

export interface FrameEventPayload {
  frame_id: number;
  epoch: number;
  codec: string;
  width: number;
  height: number;
  decode_ms: number;
  e2e_ms: number;
  jpeg_b64: string;
}

export interface AuditEvent {
  timestamp: string;
  event_type: string;
  peer_device_id: string | null;
  peer_addr: string | null;
  session_id: string | null;
  outcome: string;
  detail: string;
}
