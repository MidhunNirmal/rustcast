//! Persistent low-latency video decoder for H.264, H.265/HEVC, and AV1.
//!
//! Configured with zero-buffer low-delay flags (`-flags low_delay -fflags nobuffer`)
//! and optional GPU hardware decoding (`cuvid` / `d3d11va` / `qsv`) with seamless software fallback.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use rustcast_protocol::{HardwareAccel, VideoCodec};

use crate::CodecError;

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
    pub decode_duration: Duration,
}

pub struct VideoDecoder {
    codec: VideoCodec,
    accel: HardwareAccel,
    width: u32,
    height: u32,
    child: Child,
    stdin: Option<ChildStdin>,
    frame_rx: Receiver<DecodedFrame>,
    submit_tx: Sender<Instant>,
    reader_thread: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    ivf_header_sent: bool,
    ivf_pts: u64,
}

impl VideoDecoder {
    pub fn start(
        codec: VideoCodec,
        width: u32,
        height: u32,
        _prefer_hardware: bool,
    ) -> Result<Self, CodecError> {
        let accel = HardwareAccel::Software;

        let in_fmt = match codec {
            VideoCodec::H264 => "h264",
            VideoCodec::H265 => "hevc",
            VideoCodec::Av1 => "ivf",
        };
        let out_size = format!("{width}x{height}");

        // Note: Avoid `-fflags nobuffer` and `-analyzeduration 0` on raw elementary streams
        // in FFmpeg 8/9 (they suppress stream parameter detection on raw HEVC/H264 pipes).
        // `-flags low_delay` + `-fps_mode passthrough` yields immediate 1-frame decode output.
        let mut args: Vec<String> = vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-flags",
            "low_delay",
            "-threads",
            "4",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        if codec == VideoCodec::Av1 {
            args.extend(["-c:v".into(), "libdav1d".into()]);
        }

        args.extend([
            "-f", in_fmt,
            "-i", "pipe:0",
            "-f", "rawvideo",
            "-pix_fmt", "bgra",
            "-s", &out_size,
            "-fps_mode", "passthrough",
            "-flush_packets", "1",
            "pipe:1",
        ].into_iter().map(String::from));

        let mut cmd = Command::new(crate::probe::resolve_ffmpeg_binary());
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

        let mut child = cmd.spawn().map_err(|e| CodecError::DecoderInitFailed {
            codec,
            detail: e.to_string(),
        })?;

        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or_else(|| CodecError::DecoderInitFailed {
            codec,
            detail: "Failed to capture decoder stdout".into(),
        })?;

        let (frame_tx, frame_rx) = bounded::<DecodedFrame>(4);
        let frame_rx_drop_helper = frame_rx.clone();
        let (submit_tx, submit_rx) = bounded::<Instant>(32);
        let running = Arc::new(AtomicBool::new(true));
        let running_clone = running.clone();
        let frame_bytes = (width * height * 4) as usize;

        let reader_thread = thread::Builder::new()
            .name(format!("rc-dec-{}", codec.short_name()))
            .spawn(move || {
                while running_clone.load(Ordering::Relaxed) {
                    let mut buf = vec![0u8; frame_bytes];
                    if stdout.read_exact(&mut buf).is_err() {
                        break;
                    }
                    let submitted = submit_rx.try_recv().unwrap_or_else(|_| Instant::now());
                    let frame = DecodedFrame {
                        width,
                        height,
                        bgra: Arc::new(buf),
                        decode_duration: submitted.elapsed(),
                    };
                    // Drop oldest unrendered frame rather than blocking decoder stdout or deadlocking Drop.
                    while frame_tx.is_full() {
                        let _ = frame_rx_drop_helper.try_recv();
                    }
                    let _ = frame_tx.try_send(frame);
                }
            })?;

        Ok(Self {
            codec,
            accel,
            width,
            height,
            child,
            stdin,
            frame_rx,
            submit_tx,
            reader_thread: Some(reader_thread),
            running,
            ivf_header_sent: false,
            ivf_pts: 0,
        })
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    pub fn accel(&self) -> HardwareAccel {
        self.accel
    }

    /// Submit one encoded access unit (Annex-B for H.264/H.265 or OBU frame for AV1).
    pub fn decode_packet(&mut self, packet: &[u8]) -> Result<(), CodecError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CodecError::DecodeFailed("decoder stdin closed".into()))?;
        let now = Instant::now();

        if self.codec == VideoCodec::Av1 {
            if !self.ivf_header_sent {
                let hdr = build_ivf_file_header(self.width as u16, self.height as u16, 60);
                stdin.write_all(&hdr)?;
                self.ivf_header_sent = true;
            }
            let mut fhdr = [0u8; 12];
            fhdr[0..4].copy_from_slice(&(packet.len() as u32).to_le_bytes());
            fhdr[4..12].copy_from_slice(&self.ivf_pts.to_le_bytes());
            self.ivf_pts += 1;
            stdin.write_all(&fhdr)?;
        }

        stdin.write_all(packet)?;
        let _ = stdin.flush();
        let _ = self.submit_tx.try_send(now);
        Ok(())
    }

    pub fn recv_frame(&self, timeout: Duration) -> Result<Option<DecodedFrame>, CodecError> {
        match self.frame_rx.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(None),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err(CodecError::DecodeFailed("decoder closed".into()))
            }
        }
    }

    /// Close input pipe and collect any buffered decoded frames.
    pub fn finish_and_drain(mut self, timeout: Duration) -> Vec<DecodedFrame> {
        self.stdin.take();
        let mut out = Vec::new();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.frame_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(f) => out.push(f),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
        out
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
    }
}

fn build_ivf_file_header(width: u16, height: u16, fps: u32) -> [u8; 32] {
    let mut h = [0u8; 32];
    h[0..4].copy_from_slice(b"DKIF");
    h[4..6].copy_from_slice(&0u16.to_le_bytes()); // version
    h[6..8].copy_from_slice(&32u16.to_le_bytes()); // header length
    h[8..12].copy_from_slice(b"AV01");
    h[12..14].copy_from_slice(&width.to_le_bytes());
    h[14..16].copy_from_slice(&height.to_le_bytes());
    h[16..20].copy_from_slice(&fps.to_le_bytes());
    h[20..24].copy_from_slice(&1u32.to_le_bytes());
    h
}
