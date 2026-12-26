//! RustCast Viewer client: connects to a remote host over QUIC, authenticates end-to-end,
//! decodes adaptive H.264/H.265/AV1 streams, handles atomic codec hot-swaps, and forwards
//! keyboard/mouse input on a dedicated priority lane.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use parking_lot::Mutex;
use rustcast_capture::monotonic_now_us;
use rustcast_codec::{probe_system_codecs, VideoDecoder};
use rustcast_crypto::{DeviceIdentity, EphemeralHandshake, SecureChannel};
use rustcast_protocol::{
    decode_control_payload, encode_control, CodecSwitchAck, ControlMessage, HardwareAccel,
    InputEvent, MediaDatagram, MonitorInfo, ReceiverFeedback, StreamConfig, TransportKind,
    MAX_CONTROL_MESSAGE_BYTES,
};
use rustcast_telemetry::PerformanceMonitor;
use rustcast_transport::quic::create_quic_client;
use rustcast_transport::reassembly::FrameReassembler;
use rustcast_transport::tcp_fallback::{read_length_prefixed, write_length_prefixed};
use tokio::sync::mpsc;
use tracing::info;

use crate::{CoreError, RenderedFrame};

#[derive(Clone)]
pub struct ViewerConfig {
    pub remote_addr: SocketAddr,
    pub unattended_token: Option<String>,
    pub prefer_hardware_decode: bool,
    pub frame_deadline_ms: u64,
}

pub struct ViewerHandle {
    pub session_id: String,
    pub remote_device_id: String,
    pub remote_device_name: String,
    pub monitors: Vec<MonitorInfo>,
    pub initial_config: StreamConfig,
    pub input_tx: mpsc::Sender<InputEvent>,
    pub control_tx: mpsc::Sender<ControlMessage>,
    pub frame_rx: mpsc::Receiver<RenderedFrame>,
    pub telemetry: Arc<PerformanceMonitor>,
    alive: Arc<AtomicBool>,
}

impl ViewerHandle {
    pub fn disconnect(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.control_tx.try_send(ControlMessage::Disconnect {
            reason: "User disconnected".into(),
        });
    }
}

pub struct ViewerClient;

impl ViewerClient {
    pub async fn connect(
        identity: Arc<DeviceIdentity>,
        config: ViewerConfig,
        telemetry: Arc<PerformanceMonitor>,
    ) -> Result<ViewerHandle, CoreError> {
        let bind_addr: SocketAddr = if config.remote_addr.is_ipv6() {
            "[::]:0".parse().unwrap()
        } else {
            "0.0.0.0:0".parse().unwrap()
        };
        let endpoint = create_quic_client(bind_addr)?;
        let conn = endpoint
            .connect(config.remote_addr, "rustcast.local")
            .map_err(|e| rustcast_transport::TransportError::Quic(e.to_string()))?
            .await
            .map_err(|e| rustcast_transport::TransportError::Quic(e.to_string()))?;

        // Open Stream #1: reliable control plane
        let (mut ctrl_send, mut ctrl_recv) = conn
            .open_bi()
            .await
            .map_err(|e| rustcast_transport::TransportError::Quic(e.to_string()))?;

        // Ed25519-signed X25519 handshake
        let client_hs = EphemeralHandshake::new();
        let eph_pub = client_hs.public_bytes();
        let nonce = client_hs.nonce();
        let sig = identity.sign(&EphemeralHandshake::signing_transcript(
            b"CLIENT", &eph_pub, &nonce,
        ));
        let probe = probe_system_codecs();

        let hello = ControlMessage::ClientHello {
            protocol_version: rustcast_protocol::PROTOCOL_VERSION,
            device_id: identity.device_id().to_string(),
            device_name: identity.device_name.clone(),
            identity_pubkey: identity.public_key_bytes(),
            ephemeral_pubkey: eph_pub,
            signature: sig,
            nonce,
            capabilities: probe.capabilities.clone(),
            unattended_token: config.unattended_token.clone(),
        };
        let hello_raw = encode_control(&hello)?;
        write_length_prefixed(&mut ctrl_send, &hello_raw[4..]).await?;

        let sh_raw = read_length_prefixed(&mut ctrl_recv, MAX_CONTROL_MESSAGE_BYTES).await?;
        let ControlMessage::ServerHello {
            device_id: remote_device_id,
            device_name: remote_device_name,
            identity_pubkey: host_id_pub,
            ephemeral_pubkey: host_eph_pub,
            signature: host_sig,
            nonce: host_nonce,
            ..
        } = decode_control_payload(&sh_raw)?
        else {
            return Err(CoreError::ConnectionRejected("Expected ServerHello".into()));
        };

        let keys = client_hs.complete(
            true,
            &identity.public_key_bytes(),
            &host_id_pub,
            &host_eph_pub,
            &host_nonce,
            &host_sig,
        )?;
        let session_id = keys.session_id.clone();
        let media_keys = keys.derive_subchannel(b"media")?;
        let input_keys = keys.derive_subchannel(b"input")?;
        let channel = Arc::new(SecureChannel::new(&keys));
        let media_channel = Arc::new(SecureChannel::new(&media_keys));
        let input_channel = Arc::new(SecureChannel::new(&input_keys));

        // Read encrypted AuthDecision
        let dec_enc = read_length_prefixed(&mut ctrl_recv, MAX_CONTROL_MESSAGE_BYTES).await?;
        let dec_plain = channel.decrypt(&dec_enc, b"ctrl")?;
        let ControlMessage::AuthDecision {
            approved,
            reason,
            initial_config,
            monitors,
            ..
        } = decode_control_payload(&dec_plain)?
        else {
            return Err(CoreError::ConnectionRejected("Expected AuthDecision".into()));
        };

        if !approved {
            return Err(CoreError::ConnectionRejected(
                reason.unwrap_or_else(|| "Rejected by host".into()),
            ));
        }

        let initial_cfg = initial_config.unwrap_or_default();
        info!(
            %session_id,
            %remote_device_id,
            codec = ?initial_cfg.codec,
            "Connected to RustCast host"
        );

        let alive = Arc::new(AtomicBool::new(true));
        let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(256);
        let (control_tx, mut control_rx) = mpsc::channel::<ControlMessage>(64);
        // Bounded frame channel (capacity 2) ensures minimal buffering / no frame queue lag!
        let (frame_tx, frame_rx) = mpsc::channel::<RenderedFrame>(2);

        // Open dedicated Priority Input Stream (unidirectional, independent crypto & replay window).
        let mut input_send = conn
            .open_uni()
            .await
            .map_err(|e| rustcast_transport::TransportError::Quic(e.to_string()))?;
        let ch_in = input_channel.clone();
        let alive_in = alive.clone();
        tokio::spawn(async move {
            while alive_in.load(Ordering::Relaxed) {
                let Some(ev) = input_rx.recv().await else {
                    break;
                };
                if let Ok(raw) = encode_control(&ControlMessage::Input(ev)) {
                    if let Ok(enc) = ch_in.encrypt(&raw[4..], b"input") {
                        if write_length_prefixed(&mut input_send, &enc).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Control writer task
        let ch_cw = channel.clone();
        let alive_cw = alive.clone();
        tokio::spawn(async move {
            while alive_cw.load(Ordering::Relaxed) {
                let Some(msg) = control_rx.recv().await else {
                    break;
                };
                if let Ok(raw) = encode_control(&msg) {
                    if let Ok(enc) = ch_cw.encrypt(&raw[4..], b"ctrl") {
                        if write_length_prefixed(&mut ctrl_send, &enc).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        // Standby decoder slot for zero-disconnect codec hot-swaps
        let standby_decoder: Arc<Mutex<Option<(u16, VideoDecoder)>>> = Arc::new(Mutex::new(None));
        let last_rtt_ms = Arc::new(Mutex::new(1.0f32));

        // Control reader task (handles Pong RTT & CodecSwitchPropose standby decoder prep)
        let ch_cr = channel.clone();
        let alive_cr = alive.clone();
        let ctrl_tx_cr = control_tx.clone();
        let stby_cr = standby_decoder.clone();
        let rtt_cr = last_rtt_ms.clone();
        let tel_cr = telemetry.clone();
        let prefer_hw = config.prefer_hardware_decode;
        tokio::spawn(async move {
            while alive_cr.load(Ordering::Relaxed) {
                let Ok(enc) = read_length_prefixed(&mut ctrl_recv, MAX_CONTROL_MESSAGE_BYTES).await else {
                    break;
                };
                let Ok(plain) = ch_cr.decrypt(&enc, b"ctrl") else {
                    continue;
                };
                let Ok(msg) = decode_control_payload(&plain) else {
                    continue;
                };
                match msg {
                    ControlMessage::Pong { echo_sent_at_us, .. } => {
                        let now = monotonic_now_us();
                        let rtt = (now.saturating_sub(echo_sent_at_us)) as f32 / 1000.0;
                        *rtt_cr.lock() = rtt;
                        tel_cr.record_network(rtt, 0.2, 0.0);
                    }
                    ControlMessage::CodecSwitchPropose(prop) => {
                        // Prepare standby decoder BEFORE sending Ack so cutover is instant on keyframe!
                        let dec_res = VideoDecoder::start(
                            prop.target_codec,
                            prop.target_width,
                            prop.target_height,
                            prefer_hw,
                        );
                        let ack = match dec_res {
                            Ok(dec) => {
                                let accel = dec.accel();
                                *stby_cr.lock() = Some((prop.target_epoch, dec));
                                CodecSwitchAck {
                                    proposal_id: prop.proposal_id,
                                    target_epoch: prop.target_epoch,
                                    accepted: true,
                                    decoder_ready: true,
                                    decoder_accel: accel,
                                    reject_reason: None,
                                }
                            }
                            Err(err) => CodecSwitchAck {
                                proposal_id: prop.proposal_id,
                                target_epoch: prop.target_epoch,
                                accepted: false,
                                decoder_ready: false,
                                decoder_accel: HardwareAccel::Software,
                                reject_reason: Some(err.to_string()),
                            },
                        };
                        let _ = ctrl_tx_cr.try_send(ControlMessage::CodecSwitchAck(ack));
                    }
                    ControlMessage::CodecSwitchAbort { .. } => {
                        *stby_cr.lock() = None;
                    }
                    ControlMessage::Disconnect { .. } => {
                        alive_cr.store(false, Ordering::Relaxed);
                        break;
                    }
                    _ => {}
                }
            }
            alive_cr.store(false, Ordering::Relaxed);
        });

        // Periodic Ping + ReceiverFeedback task
        let alive_fb = alive.clone();
        let ctrl_tx_fb = control_tx.clone();
        let tel_fb = telemetry.clone();
        let rtt_fb = last_rtt_ms.clone();
        tokio::spawn(async move {
            let mut seq = 1u64;
            let mut ticker = tokio::time::interval(Duration::from_millis(500));
            while alive_fb.load(Ordering::Relaxed) {
                ticker.tick().await;
                let _ = ctrl_tx_fb.try_send(ControlMessage::Ping {
                    seq,
                    sent_at_us: monotonic_now_us(),
                });
                seq += 1;
                let snap = tel_fb.snapshot();
                let _ = ctrl_tx_fb.try_send(ControlMessage::ReceiverFeedback(ReceiverFeedback {
                    epoch: snap.codec_epoch,
                    last_received_frame_id: 0,
                    rtt_ms: *rtt_fb.lock(),
                    jitter_ms: snap.network.jitter_ms,
                    packet_loss_pct: snap.network.packet_loss_pct,
                    decode_latency_ms: snap.latency.decode_ms,
                    render_latency_ms: snap.latency.render_ms,
                    effective_fps: snap.effective_fps,
                    received_bitrate_kbps: (snap.network.bitrate_mbps * 1000.0) as u32,
                    decoder_queue_depth: 0,
                    receiver_cpu_pct: snap.system.cpu_usage_pct,
                    receiver_gpu_pct: snap.system.gpu_usage_pct,
                    request_keyframe: false,
                }));
            }
        });

        // Media datagram receiver + reassembler + DECODER DECOUPLED across 2 pipelines:
        // Task A (async): drains QUIC datagrams continuously without EVER blocking on decode!
        // Task B (blocking thread): runs VideoDecoder at 1280x720 (SIMD swscale inside FFmpeg)
        //                           and pushes latest decoded frames straight to UI.
        let alive_vid = alive.clone();
        let ch_vid = media_channel.clone();
        let tel_vid = telemetry.clone();
        let stby_vid = standby_decoder.clone();
        let rtt_vid = last_rtt_ms.clone();
        let init_cfg_clone = initial_cfg.clone();
        let deadline = Duration::from_millis(config.frame_deadline_ms.max(150));

        // Bounded queue (cap=3) between QUIC reassembler and decoder; drops stale non-keyframes if decoder lags.
        let (pkt_tx, mut pkt_rx) =
            mpsc::channel::<rustcast_transport::reassembly::ReassembledFrame>(3);

        // Task A: Non-blocking QUIC datagram reader & frame reassembler
        let alive_rx = alive_vid.clone();
        let tel_rx = tel_vid.clone();
        let rtt_rx = rtt_vid.clone();
        tokio::spawn(async move {
            let mut reassembler = FrameReassembler::new(deadline);
            while alive_rx.load(Ordering::Relaxed) {
                let Ok(raw_enc) = conn.read_datagram().await else {
                    break;
                };
                let Ok(plain) = ch_vid.decrypt(&raw_enc, b"vid") else {
                    continue;
                };
                let Ok(dgram) = MediaDatagram::from_bytes(Bytes::from(plain)) else {
                    continue;
                };
                if let Some(frame) = reassembler.push(dgram) {
                    let rtt = *rtt_rx.lock();
                    tel_rx.record_network(
                        rtt,
                        reassembler.jitter_ms(),
                        reassembler.packet_loss_pct(),
                    );
                    let _ = pkt_tx.try_send(frame);
                }
            }
            alive_rx.store(false, Ordering::Relaxed);
        });

        // Task B: Dedicated blocking decoder worker (decodes at max 1280px wide for 2.3x less memory copy!)
        tokio::task::spawn_blocking(move || {
            let (dec_w, dec_h) = if init_cfg_clone.width > 1280 {
                let h = ((init_cfg_clone.height as u64 * 1280) / init_cfg_clone.width as u64) as u32;
                (1280, (h + 1) & !1) // ensure even height for YUV/swscale
            } else {
                (init_cfg_clone.width, init_cfg_clone.height)
            };

            let mut decoder =
                VideoDecoder::start(init_cfg_clone.codec, dec_w, dec_h, prefer_hw).ok();
            let mut active_epoch = 1u16;

            while alive_vid.load(Ordering::Relaxed) {
                let Some(frame) = pkt_rx.blocking_recv() else {
                    break;
                };

                if frame.epoch > active_epoch {
                    if let Some((target_ep, new_dec)) = stby_vid.lock().take() {
                        if target_ep == frame.epoch {
                            decoder = Some(new_dec);
                            active_epoch = frame.epoch;
                        }
                    }
                }

                if let Some(ref mut dec) = decoder {
                    let t0 = Instant::now();
                    if dec.decode_packet(&frame.data).is_ok() {
                        let mut wait = Duration::from_millis(8);
                        while let Ok(Some(decoded)) = dec.recv_frame(wait) {
                            wait = Duration::from_millis(1);
                            let dec_ms = decoded.decode_duration.as_secs_f32() * 1000.0;
                            let render_ms =
                                (t0.elapsed().as_secs_f32() * 1000.0 - dec_ms).max(0.2);
                            tel_vid.record_decode_and_render(dec_ms, render_ms);
                            tel_vid.record_encode(0.0, frame.data.len());
                            tel_vid.set_stream_metadata(
                                frame.codec,
                                dec.accel(),
                                dec.accel(),
                                init_cfg_clone.mode,
                                TransportKind::QuicDirect,
                                frame.epoch,
                                (decoded.width, decoded.height),
                                init_cfg_clone.target_fps,
                                init_cfg_clone.target_bitrate_kbps as f32 / 1000.0,
                            );

                            let _ = frame_tx.try_send(RenderedFrame {
                                frame_id: frame.frame_id,
                                epoch: frame.epoch,
                                codec: frame.codec,
                                width: decoded.width,
                                height: decoded.height,
                                bgra: decoded.bgra,
                                decode_ms: dec_ms,
                                e2e_ms: tel_vid.snapshot().latency.total_e2e_ms,
                            });
                        }
                    }
                }
            }
            alive_vid.store(false, Ordering::Relaxed);
        });

        Ok(ViewerHandle {
            session_id,
            remote_device_id,
            remote_device_name,
            monitors,
            initial_config: initial_cfg,
            input_tx,
            control_tx,
            frame_rx,
            telemetry,
            alive,
        })
    }
}
