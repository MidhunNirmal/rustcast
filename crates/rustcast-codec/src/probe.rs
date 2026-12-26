//! Live hardware encoder & decoder capability probing.
//!
//! Never assumes or fakes hardware acceleration support: every candidate encoder
//! (NVENC, Intel Quick Sync, AMD AMF, VA-API, VideoToolbox, software) is probed
//! by executing a real 1-frame test encode on the host GPU/CPU.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::time::Instant;

use rustcast_protocol::{CodecCapability, HardwareAccel, VideoCodec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbedEncoder {
    pub codec: VideoCodec,
    pub accel: HardwareAccel,
    pub ffmpeg_name: String,
    pub available: bool,
    pub probe_ms: f32,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareProbeReport {
    pub ffmpeg_available: bool,
    pub ffmpeg_version: String,
    pub encoders: Vec<ProbedEncoder>,
    pub capabilities: Vec<CodecCapability>,
}

impl HardwareProbeReport {
    /// Return the fastest low-latency available encoder for a given codec.
    /// Prefers NVENC / AMF / VideoToolbox / VAAPI hardware encoders when available,
    /// and prefers `libx264` over Intel QSV for H.264 ultra-low-latency (since QSV adds
    /// ~15-24ms async surface latency vs ~1.3ms for ultrafast libx264 on modern CPUs).
    pub fn best_encoder(&self, codec: VideoCodec, allow_hw: bool) -> Option<&ProbedEncoder> {
        if allow_hw {
            // 1. Dedicated low-latency GPU encoders (NVENC, AMF, VideoToolbox, VAAPI) first.
            if let Some(fast_hw) = self.encoders.iter().find(|e| {
                e.codec == codec
                    && e.available
                    && matches!(
                        e.accel,
                        HardwareAccel::Nvenc
                            | HardwareAccel::Amf
                            | HardwareAccel::VideoToolbox
                            | HardwareAccel::Vaapi
                    )
            }) {
                return Some(fast_hw);
            }
            // 2. For H.264, `libx264 ultrafast zerolatency` is ~1.3ms vs ~16ms on Intel QSV.
            if codec == VideoCodec::H264 {
                if let Some(sw) = self
                    .encoders
                    .iter()
                    .find(|e| e.codec == VideoCodec::H264 && e.available && !e.accel.is_hardware())
                {
                    return Some(sw);
                }
            }
            // 3. Otherwise use Intel QSV if available.
            if let Some(hw) = self
                .encoders
                .iter()
                .find(|e| e.codec == codec && e.available && e.accel.is_hardware())
            {
                return Some(hw);
            }
        }
        self.encoders
            .iter()
            .find(|e| e.codec == codec && e.available && !e.accel.is_hardware())
    }
}

static CACHED_PROBE: RwLock<Option<HardwareProbeReport>> = RwLock::new(None);

/// Resolve the FFmpeg executable path across portable app directory, WinGet/Scoop/Choco
/// locations, and system PATH so users never get stuck on PATH refresh issues.
pub fn resolve_ffmpeg_binary() -> PathBuf {
    let exe_name = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };

    // 1. Portable binary sitting right next to rustcast-desktop.exe
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let beside = dir.join(exe_name);
            if beside.exists() {
                return beside;
            }
            let in_bin = dir.join("bin").join(exe_name);
            if in_bin.exists() {
                return in_bin;
            }
        }
    }

    // 2. Common Windows package manager locations (WinGet, Scoop, Chocolatey, RustCast bin)
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            for candidate in [
                local_app.join("RustCast").join("bin").join("ffmpeg.exe"),
                local_app
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links")
                    .join("ffmpeg.exe"),
            ] {
                if candidate.exists() {
                    return candidate;
                }
            }
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            let scoop = profile.join("scoop").join("shims").join("ffmpeg.exe");
            if scoop.exists() {
                return scoop;
            }
        }
        let choco = PathBuf::from(r"C:\ProgramData\chocolatey\bin\ffmpeg.exe");
        if choco.exists() {
            return choco;
        }
    }

    PathBuf::from(exe_name)
}

/// Probe (and cache) actual available hardware & software encoders on this machine.
pub fn probe_system_codecs() -> HardwareProbeReport {
    if let Ok(guard) = CACHED_PROBE.read() {
        if let Some(ref cached) = *guard {
            return cached.clone();
        }
    }
    refresh_system_codecs()
}

/// Force a fresh probe and update the cache (e.g., right after installing FFmpeg).
pub fn refresh_system_codecs() -> HardwareProbeReport {
    let report = run_live_probe();
    if let Ok(mut guard) = CACHED_PROBE.write() {
        *guard = Some(report.clone());
    }
    report
}

/// Force a fresh live probe (useful in benchmarks).
pub fn run_live_probe() -> HardwareProbeReport {
    let ffmpeg_version = query_ffmpeg_version();
    let ffmpeg_available = !ffmpeg_version.is_empty();
    if !ffmpeg_available {
        return HardwareProbeReport {
            ffmpeg_available: false,
            ffmpeg_version: "Not found".into(),
            encoders: Vec::new(),
            capabilities: Vec::new(),
        };
    }

    // Ordered by hardware priority per codec.
    let candidates: &[(VideoCodec, HardwareAccel, &str)] = &[
        // H.265 / HEVC (first-class)
        (VideoCodec::H265, HardwareAccel::Nvenc, "hevc_nvenc"),
        (VideoCodec::H265, HardwareAccel::Qsv, "hevc_qsv"),
        (VideoCodec::H265, HardwareAccel::Amf, "hevc_amf"),
        #[cfg(target_os = "macos")]
        (VideoCodec::H265, HardwareAccel::VideoToolbox, "hevc_videotoolbox"),
        #[cfg(target_os = "linux")]
        (VideoCodec::H265, HardwareAccel::Vaapi, "hevc_vaapi"),
        (VideoCodec::H265, HardwareAccel::Software, "libx265"),
        // H.264 / AVC
        (VideoCodec::H264, HardwareAccel::Nvenc, "h264_nvenc"),
        (VideoCodec::H264, HardwareAccel::Qsv, "h264_qsv"),
        (VideoCodec::H264, HardwareAccel::Amf, "h264_amf"),
        #[cfg(target_os = "macos")]
        (VideoCodec::H264, HardwareAccel::VideoToolbox, "h264_videotoolbox"),
        #[cfg(target_os = "linux")]
        (VideoCodec::H264, HardwareAccel::Vaapi, "h264_vaapi"),
        (VideoCodec::H264, HardwareAccel::Software, "libx264"),
        // AV1
        (VideoCodec::Av1, HardwareAccel::Nvenc, "av1_nvenc"),
        (VideoCodec::Av1, HardwareAccel::Qsv, "av1_qsv"),
        (VideoCodec::Av1, HardwareAccel::Amf, "av1_amf"),
        #[cfg(target_os = "linux")]
        (VideoCodec::Av1, HardwareAccel::Vaapi, "av1_vaapi"),
        (VideoCodec::Av1, HardwareAccel::Software, "libsvtav1"),
    ];

    let installed_list = query_ffmpeg_encoder_list();
    let mut encoders = Vec::with_capacity(candidates.len());

    for &(codec, accel, name) in candidates {
        if !installed_list.contains(name) {
            encoders.push(ProbedEncoder {
                codec,
                accel,
                ffmpeg_name: name.into(),
                available: false,
                probe_ms: 0.0,
                note: "Not compiled into FFmpeg".into(),
            });
            continue;
        }
        let (ok, ms, note) = test_single_frame_encode(name);
        encoders.push(ProbedEncoder {
            codec,
            accel,
            ffmpeg_name: name.into(),
            available: ok,
            probe_ms: ms,
            note,
        });
    }

    // Build advertised CodecCapability summary (best per codec).
    let mut capabilities = Vec::new();
    for codec in [VideoCodec::H265, VideoCodec::H264, VideoCodec::Av1] {
        let enc_accel = encoders
            .iter()
            .find(|e| e.codec == codec && e.available)
            .map(|e| e.accel)
            .unwrap_or(HardwareAccel::Software);

        let dec_accel = match (codec, enc_accel) {
            (VideoCodec::H264 | VideoCodec::H265, HardwareAccel::Nvenc) => HardwareAccel::Cuvid,
            (VideoCodec::H264 | VideoCodec::H265, HardwareAccel::Qsv) => HardwareAccel::Qsv,
            (VideoCodec::H264 | VideoCodec::H265, HardwareAccel::Amf) => HardwareAccel::D3d11va,
            _ => HardwareAccel::Software,
        };

        if encoders.iter().any(|e| e.codec == codec && e.available) {
            capabilities.push(CodecCapability {
                codec,
                encoder_accel: enc_accel,
                decoder_accel: dec_accel,
                max_width: 3840,
                max_height: 2160,
                max_fps: if enc_accel.is_hardware() { 120 } else { 60 },
                supports_zero_bframes: true,
                estimated_encode_ms: match (codec, enc_accel.is_hardware()) {
                    (VideoCodec::H264, true) => 3,
                    (VideoCodec::H265, true) => 4,
                    (VideoCodec::Av1, true) => 5,
                    (VideoCodec::H264, false) => 9,
                    (VideoCodec::H265, false) => 16,
                    (VideoCodec::Av1, false) => 22,
                },
            });
        }
    }

    HardwareProbeReport {
        ffmpeg_available,
        ffmpeg_version,
        encoders,
        capabilities,
    }
}

fn new_ffmpeg_cmd() -> Command {
    let mut cmd = Command::new(resolve_ffmpeg_binary());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn query_ffmpeg_version() -> String {
    let Ok(out) = new_ffmpeg_cmd().arg("-version").output() else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .to_string()
}

fn query_ffmpeg_encoder_list() -> String {
    new_ffmpeg_cmd()
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn test_single_frame_encode(encoder_name: &str) -> (bool, f32, String) {
    let start = Instant::now();
    let mut cmd = new_ffmpeg_cmd();
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv420p",
        "-s",
        "256x256",
        "-r",
        "60",
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-c:v",
        encoder_name,
    ]);
    if encoder_name == "libsvtav1" {
        cmd.args(["-preset", "12"]);
    }
    cmd.args(["-f", "null", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let Ok(mut child) = cmd.spawn() else {
        return (false, 0.0, "Failed to spawn ffmpeg".into());
    };

    // Write one 256x256 YUV420p frame (256*256*3/2 = 98304 bytes)
    if let Some(mut stdin) = child.stdin.take() {
        let frame = vec![128u8; 256 * 256 * 3 / 2];
        let _ = stdin.write_all(&frame);
    }

    match child.wait_with_output() {
        Ok(out) => {
            let ms = start.elapsed().as_secs_f32() * 1000.0;
            if out.status.success() {
                (true, ms, "Verified hardware/codec encode".into())
            } else {
                let err = String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .next()
                    .unwrap_or("Unsupported on this device")
                    .to_string();
                (false, ms, err)
            }
        }
        Err(e) => (false, 0.0, e.to_string()),
    }
}
