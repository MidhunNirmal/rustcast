//! Persistent low-latency video encoder supporting H.264, H.265/HEVC (first-class), and AV1
//! across NVIDIA NVENC, Intel QSV, AMD AMF, VA-API, VideoToolbox, and software fallbacks.
//!
//! Keeps the hardware encoder session resident across frames (zero per-frame spawn cost)
//! and streams discrete access units out over a bounded channel.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use rustcast_protocol::{HardwareAccel, QualityPreset, VideoCodec};

use crate::access_unit::{AccessUnit, AnnexBAccessUnitSplitter, IvfFrameSplitter};
use crate::probe::{probe_system_codecs, resolve_ffmpeg_binary};
use crate::{CodecError, EncodedPacket};

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec: VideoCodec,
    pub prefer_hardware: bool,
    pub forced_accel: Option<HardwareAccel>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop_length: u32,
    pub zero_bframes: bool,
    pub quality_preset: QualityPreset,
    pub low_latency_tuning: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::H265,
            prefer_hardware: true,
            forced_accel: None,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8_000,
            gop_length: 60,
            zero_bframes: true,
            quality_preset: QualityPreset::UltraLowLatency,
            low_latency_tuning: true,
        }
    }
}

/// Persistent real-time video encoder pipeline.
pub struct VideoEncoder {
    config: EncoderConfig,
    active_accel: HardwareAccel,
    ffmpeg_encoder_name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    au_rx: Receiver<AccessUnit>,
    frame_meta_tx: Sender<(u32, u64, Instant)>,
    frame_meta_rx: Receiver<(u32, u64, Instant)>,
    reader_thread: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    next_frame_id: u32,
}

impl VideoEncoder {
    /// Start a persistent low-latency hardware or software encoder matching `config`.
    pub fn start(config: EncoderConfig) -> Result<Self, CodecError> {
        let probe = probe_system_codecs();
        if !probe.ffmpeg_available {
            return Err(CodecError::FfmpegNotFound);
        }

        let chosen = if let Some(forced) = config.forced_accel {
            probe
                .encoders
                .iter()
                .find(|e| e.codec == config.codec && e.accel == forced && e.available)
                .cloned()
        } else {
            probe
                .best_encoder(config.codec, config.prefer_hardware)
                .cloned()
        };

        let chosen = chosen.ok_or_else(|| CodecError::EncoderInitFailed {
            codec: config.codec,
            accel: config.forced_accel.unwrap_or(HardwareAccel::Software),
            detail: "No available encoder found on this system for requested codec".into(),
        })?;

        let args = build_encoder_args(&config, &chosen.ffmpeg_name, chosen.accel);
        let mut cmd = Command::new(resolve_ffmpeg_binary());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| CodecError::EncoderInitFailed {
            codec: config.codec,
            accel: chosen.accel,
            detail: e.to_string(),
        })?;

        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or_else(|| CodecError::EncoderInitFailed {
            codec: config.codec,
            accel: chosen.accel,
            detail: "Failed to capture encoder stdout".into(),
        })?;

        let (au_tx, au_rx) = bounded::<AccessUnit>(16);
        let au_rx_drop_helper = au_rx.clone();
        let (frame_meta_tx, frame_meta_rx) = bounded::<(u32, u64, Instant)>(32);
        let running = Arc::new(AtomicBool::new(true));
        let running_clone = running.clone();
        let codec = config.codec;

        let reader_thread = thread::Builder::new()
            .name(format!("rc-enc-{}", chosen.ffmpeg_name))
            .spawn(move || {
                let push_au = |au: AccessUnit| {
                    // Bounded low-latency ring: if consumer lags, drop oldest packet rather than
                    // blocking ffmpeg stdout (which would stall stdin and inflate latency).
                    while au_tx.is_full() {
                        let _ = au_rx_drop_helper.try_recv();
                    }
                    let _ = au_tx.try_send(au);
                };
                let mut read_buf = vec![0u8; 64 * 1024];
                match codec {
                    VideoCodec::H264 | VideoCodec::H265 => {
                        let mut splitter = AnnexBAccessUnitSplitter::new(codec);
                        while running_clone.load(Ordering::Relaxed) {
                            match stdout.read(&mut read_buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    for au in splitter.push(&read_buf[..n]) {
                                        push_au(au);
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        if let Some(last) = splitter.flush() {
                            push_au(last);
                        }
                    }
                    VideoCodec::Av1 => {
                        let mut splitter = IvfFrameSplitter::new();
                        while running_clone.load(Ordering::Relaxed) {
                            match stdout.read(&mut read_buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    for au in splitter.push(&read_buf[..n]) {
                                        push_au(au);
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
            })?;

        tracing::info!(
            codec = ?config.codec,
            encoder = %chosen.ffmpeg_name,
            accel = ?chosen.accel,
            resolution = format!("{}x{}", config.width, config.height),
            fps = config.fps,
            bitrate_kbps = config.bitrate_kbps,
            "Started persistent low-latency video encoder"
        );

        Ok(Self {
            config,
            active_accel: chosen.accel,
            ffmpeg_encoder_name: chosen.ffmpeg_name,
            child,
            stdin,
            au_rx,
            frame_meta_tx,
            frame_meta_rx,
            reader_thread: Some(reader_thread),
            running,
            next_frame_id: 1,
        })
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    pub fn active_accel(&self) -> HardwareAccel {
        self.active_accel
    }

    pub fn encoder_name(&self) -> &str {
        &self.ffmpeg_encoder_name
    }

    /// Submit one raw BGRA32 frame to the persistent encoder pipeline.
    pub fn submit_bgra_frame(
        &mut self,
        bgra: &[u8],
        capture_timestamp_us: u64,
    ) -> Result<u32, CodecError> {
        let expected = (self.config.width * self.config.height * 4) as usize;
        if bgra.len() < expected {
            return Err(CodecError::EncodeFailed(format!(
                "BGRA buffer too small: got {}, expected {}",
                bgra.len(),
                expected
            )));
        }

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let submit_time = Instant::now();

        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CodecError::EncodeFailed("encoder stdin closed".into()))?;
        stdin
            .write_all(&bgra[..expected])
            .map_err(|e| CodecError::EncodeFailed(format!("write frame to encoder: {e}")))?;
        let _ = stdin.flush();
        let _ = self.frame_meta_tx.try_send((frame_id, capture_timestamp_us, submit_time));

        Ok(frame_id)
    }

    /// Non-blocking or timed poll for the next completed encoded packet.
    pub fn recv_encoded(&self, timeout: Duration) -> Result<Option<EncodedPacket>, CodecError> {
        match self.au_rx.recv_timeout(timeout) {
            Ok(au) => {
                let (frame_id, capture_ts, submit_time) = self
                    .frame_meta_rx
                    .try_recv()
                    .unwrap_or((self.next_frame_id, 0, Instant::now()));
                Ok(Some(EncodedPacket {
                    codec: self.config.codec,
                    accel: self.active_accel,
                    frame_id,
                    is_keyframe: au.is_keyframe,
                    data: au.data,
                    capture_timestamp_us: capture_ts,
                    encode_duration: submit_time.elapsed(),
                }))
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(None),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err(CodecError::EncodeFailed("encoder stream closed".into()))
            }
        }
    }

    /// Close stdin and flush all buffered encoded packets cleanly.
    pub fn finish_and_drain(mut self, timeout: Duration) -> Vec<EncodedPacket> {
        self.stdin.take(); // Signals EOF to ffmpeg so it flushes trailing frames.
        let mut out = Vec::new();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.au_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(au) => {
                    let (frame_id, capture_ts, submit_time) = self
                        .frame_meta_rx
                        .try_recv()
                        .unwrap_or((0, 0, Instant::now()));
                    out.push(EncodedPacket {
                        codec: self.config.codec,
                        accel: self.active_accel,
                        frame_id,
                        is_keyframe: au.is_keyframe,
                        data: au.data,
                        capture_timestamp_us: capture_ts,
                        encode_duration: submit_time.elapsed(),
                    });
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
        out
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Build carefully tuned low-latency FFmpeg arguments for H.265 (first-class), H.264, and AV1.
pub fn build_encoder_args(
    cfg: &EncoderConfig,
    encoder_name: &str,
    accel: HardwareAccel,
) -> Vec<String> {
    let size = format!("{}x{}", cfg.width, cfg.height);
    let fps = cfg.fps.max(1).to_string();
    let gop = cfg.gop_length.max(1).to_string();
    let bitrate = format!("{}k", cfg.bitrate_kbps.max(300));
    // Tight 1-frame VBV buffer for low-latency rate control (prevents multi-frame burst spikes).
    let bufsize_kbps = ((cfg.bitrate_kbps as f32 / cfg.fps.max(1) as f32) * 2.0)
        .max(250.0) as u32;
    let bufsize = format!("{bufsize_kbps}k");
    let maxrate = format!("{}k", (cfg.bitrate_kbps as f32 * 1.15) as u32);

    let mut args: Vec<String> = vec![
        "-hide_banner",
        "-loglevel",
        "error",
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgra",
        "-s",
        &size,
        "-r",
        &fps,
        "-i",
        "pipe:0",
        "-an",
        "-pix_fmt",
        if accel == HardwareAccel::Qsv {
            "nv12"
        } else {
            "yuv420p"
        },
        "-c:v",
        encoder_name,
        "-b:v",
        &bitrate,
        "-g",
        &gop,
    ]
    .into_iter()
    .map(String::from)
    .collect();

    if encoder_name != "libsvtav1" {
        args.extend([
            "-maxrate".into(),
            maxrate,
            "-bufsize".into(),
            bufsize,
        ]);
        if cfg.zero_bframes {
            args.extend(["-bf".into(), "0".into()]);
        }
    }

    match (cfg.codec, accel) {
        // --- H.265 / HEVC First-Class Optimization ---
        (VideoCodec::H265, HardwareAccel::Nvenc) => {
            let preset = match cfg.quality_preset {
                QualityPreset::UltraLowLatency => "p1",
                QualityPreset::Balanced => "p2",
                QualityPreset::BandwidthSaver => "p3",
                QualityPreset::HighQuality | QualityPreset::LosslessLike => "p4",
            };
            args.extend([
                "-preset", preset,
                "-tune", "ull",
                "-rc", "cbr",
                "-zerolatency", "1",
                "-delay", "0",
                "-no-scenecut", "1",
                "-forced-idr", "1",
                "-repeat-headers", "1",
                "-spatial_aq", "0",
                "-temporal_aq", "0",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H265, HardwareAccel::Qsv) => {
            args.extend([
                "-preset", "veryfast",
                "-look_ahead", "0",
                "-async_depth", "1",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H265, HardwareAccel::Amf) => {
            args.extend([
                "-usage", "ultralowlatency",
                "-quality", "speed",
                "-rc", "cbr",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H265, HardwareAccel::Software) => {
            let x265_params = format!(
                "bframes=0:rc-lookahead=0:repeat-headers=1:keyint={}:min-keyint={}:scenecut=0:annexb=1:log-level=error",
                cfg.gop_length, cfg.gop_length
            );
            args.extend([
                "-preset", "ultrafast",
                "-tune", "zerolatency",
                "-x265-params", &x265_params,
            ].into_iter().map(String::from));
        }

        // --- H.264 / AVC ---
        (VideoCodec::H264, HardwareAccel::Nvenc) => {
            let preset = match cfg.quality_preset {
                QualityPreset::UltraLowLatency => "p1",
                QualityPreset::Balanced => "p2",
                _ => "p3",
            };
            args.extend([
                "-preset", preset,
                "-tune", "ull",
                "-rc", "cbr",
                "-zerolatency", "1",
                "-delay", "0",
                "-no-scenecut", "1",
                "-forced-idr", "1",
                "-repeat-headers", "1",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H264, HardwareAccel::Qsv) => {
            args.extend([
                "-preset", "veryfast",
                "-look_ahead", "0",
                "-async_depth", "1",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H264, HardwareAccel::Amf) => {
            args.extend([
                "-usage", "ultralowlatency",
                "-quality", "speed",
                "-rc", "cbr",
            ].into_iter().map(String::from));
        }
        (VideoCodec::H264, HardwareAccel::Software) => {
            args.extend([
                "-preset", "ultrafast",
                "-tune", "zerolatency",
                "-threads", "6",
                "-x264-params", "repeat-headers=1:sliced-threads=1:rc-lookahead=0:sync-lookahead=0:bframes=0",
            ].into_iter().map(String::from));
        }

        // --- AV1 ---
        (VideoCodec::Av1, HardwareAccel::Nvenc) => {
            args.extend([
                "-preset", "p1",
                "-tune", "ull",
                "-rc", "cbr",
                "-zerolatency", "1",
                "-delay", "0",
            ].into_iter().map(String::from));
        }
        (VideoCodec::Av1, HardwareAccel::Software) => {
            // SVT-AV1 real-time low-delay configuration: preset 11, pred-struct=1 (low-delay P), rc=2 (CBR), zero lookahead.
            let preset = match cfg.quality_preset {
                QualityPreset::UltraLowLatency => "11",
                QualityPreset::Balanced => "10",
                _ => "8",
            };
            args.extend([
                "-preset", preset,
                "-svtav1-params", "pred-struct=1:rc=2:lookahead=0:fast-decode=1",
            ].into_iter().map(String::from));
        }
        _ => {}
    }

    // Output container format: raw Annex-B for H.264/H.265, IVF for AV1.
    let fmt = match cfg.codec {
        VideoCodec::H264 => "h264",
        VideoCodec::H265 => "hevc",
        VideoCodec::Av1 => "ivf",
    };
    args.extend([
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        fmt.into(),
        "pipe:1".into(),
    ]);

    args
}
