//! RustCast Host session server: authenticates incoming viewers, enforces explicit approval,
//! captures & encodes the desktop, adapts codecs dynamically, and injects priority input.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use rustcast_capture::{
    create_best_capturer, enumerate_monitors, monotonic_now_us, CaptureConfig, CaptureOutcome,
};
use rustcast_codec::{
    probe_system_codecs, AdaptiveCodecController, AdaptiveThresholds, CodecDecision,
    CodecSwitchCoordinator, EncoderConfig, RuntimeMetrics, VideoEncoder,
};
use rustcast_crypto::{
    AuditLogger, DeviceIdentity, EphemeralHandshake, RateLimiter, SecureChannel,
    UnattendedAccessPolicy,
};
use rustcast_input::{create_native_injector, ClipboardSyncManager, FileTransferManager};
use rustcast_protocol::{
    decode_control_payload, encode_control, packetize_video_frame, ControlMessage, StreamConfig,
    TransportKind, DEFAULT_MAX_DATAGRAM_PAYLOAD, MAX_CONTROL_MESSAGE_BYTES,
};
use rustcast_telemetry::{CodecSwitchEvent, PerformanceMonitor};
use rustcast_transport::congestion::{CongestionConfig, CongestionController};
use rustcast_transport::quic::{create_quic_server, send_video_datagram};
use rustcast_transport::tcp_fallback::{read_length_prefixed, write_length_prefixed};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{CoreError, PendingConnectionRequest, ReceivedFileNotice};

#[derive(Clone)]
pub struct HostConfig {
    pub bind_addr: SocketAddr,
    pub stream_config: StreamConfig,
    pub unattended_policy: UnattendedAccessPolicy,
    pub auto_approve_local_loopback: bool,
    pub download_dir: PathBuf,
    pub adaptive_thresholds: AdaptiveThresholds,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:21118".parse().unwrap(),
            stream_config: StreamConfig::default(),
            unattended_policy: UnattendedAccessPolicy::disabled(),
            auto_approve_local_loopback: false,
            download_dir: crate::default_downloads_dir(),
            adaptive_thresholds: AdaptiveThresholds::default(),
        }
    }
}

pub struct HostHandle {
    pub bound_addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    pub pending_rx: mpsc::Receiver<PendingConnectionRequest>,
    pub file_rx: mpsc::Receiver<ReceivedFileNotice>,
    pub telemetry: Arc<PerformanceMonitor>,
    pub audit: Arc<AuditLogger>,
}

impl HostHandle {
    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }
}

pub struct HostServer;

impl HostServer {
    /// Start the RustCast QUIC host listener in the background.
    pub async fn start(
        identity: Arc<DeviceIdentity>,
        config: HostConfig,
        telemetry: Arc<PerformanceMonitor>,
        audit: Arc<AuditLogger>,
    ) -> Result<HostHandle, CoreError> {
        let endpoint = create_quic_server(config.bind_addr)?;
        let bound_addr = endpoint
            .local_addr()
            .map_err(|e| rustcast_transport::TransportError::Io(e))?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (pending_tx, pending_rx) = mpsc::channel::<PendingConnectionRequest>(8);
        let (file_tx, file_rx) = mpsc::channel::<ReceivedFileNotice>(32);
        let rate_limiter = Arc::new(RateLimiter::new(5.0, 0.5));

        info!(
            device_id = %identity.device_id(),
            %bound_addr,
            "RustCast host listener started"
        );

        let stop_clone = stop_flag.clone();
        let tel_clone = telemetry.clone();
        let audit_clone = audit.clone();

        tokio::spawn(async move {
            while !stop_clone.load(Ordering::Relaxed) {
                let incoming = tokio::select! {
                    inc = endpoint.accept() => inc,
                    _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
                };
                let Some(connecting) = incoming else {
                    break;
                };
                let peer_addr = connecting.remote_address();
                if !rate_limiter.allow(&peer_addr.ip().to_string()) {
                    audit_clone.record(
                        "connection_rate_limited",
                        None,
                        Some(peer_addr.to_string()),
                        None,
                        "denied",
                        "Exceeded connection rate limit",
                    );
                    continue;
                }

                let id = identity.clone();
                let cfg = config.clone();
                let ptx = pending_tx.clone();
                let ftx = file_tx.clone();
                let tel = tel_clone.clone();
                let aud = audit_clone.clone();
                let stop_session = stop_clone.clone();

                tokio::spawn(async move {
                    match connecting.await {
                        Ok(conn) => {
                            if let Err(e) = handle_host_session(
                                conn,
                                id,
                                cfg,
                                ptx,
                                ftx,
                                tel,
                                aud,
                                stop_session,
                            )
                            .await
                            {
                                warn!(%peer_addr, error = %e, "Host session ended");
                            }
                        }
                        Err(e) => warn!(%peer_addr, error = %e, "QUIC accept failed"),
                    }
                });
            }
            endpoint.close(0u32.into(), b"host stopped");
        });

        Ok(HostHandle {
            bound_addr,
            stop_flag,
            pending_rx,
            file_rx,
            telemetry,
            audit,
        })
    }
}

async fn handle_host_session(
    conn: quinn::Connection,
    identity: Arc<DeviceIdentity>,
    config: HostConfig,
    pending_tx: mpsc::Sender<PendingConnectionRequest>,
    file_tx: mpsc::Sender<ReceivedFileNotice>,
    telemetry: Arc<PerformanceMonitor>,
    audit: Arc<AuditLogger>,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), CoreError> {
    let peer_addr = conn.remote_address().to_string();

    // Stream #1 (first accepted bi-stream): reliable control plane & handshake.
    let (mut ctrl_send, mut ctrl_recv) = conn
        .accept_bi()
        .await
        .map_err(|e| rustcast_transport::TransportError::Quic(e.to_string()))?;

    let hello_raw = read_length_prefixed(&mut ctrl_recv, MAX_CONTROL_MESSAGE_BYTES).await?;
    let hello = decode_control_payload(&hello_raw)?;

    let ControlMessage::ClientHello {
        device_id: peer_device_id,
        device_name: peer_device_name,
        identity_pubkey: peer_id_pub,
        ephemeral_pubkey: peer_eph_pub,
        signature: peer_sig,
        nonce: peer_nonce,
        capabilities: peer_caps,
        unattended_token,
        ..
    } = hello
    else {
        return Err(CoreError::ConnectionRejected("Expected ClientHello".into()));
    };

    // Perform Ed25519-authenticated X25519 key agreement.
    let host_hs = EphemeralHandshake::new();
    let host_eph_pub = host_hs.public_bytes();
    let host_nonce = host_hs.nonce();
    let host_sig = identity.sign(&EphemeralHandshake::signing_transcript(
        b"HOST",
        &host_eph_pub,
        &host_nonce,
    ));

    let probe = probe_system_codecs();
    let unattended_ok = unattended_token
        .as_deref()
        .is_some_and(|tok| config.unattended_policy.verify(&peer_device_id, tok));
    let requires_approval =
        !unattended_ok && !(config.auto_approve_local_loopback && conn.remote_address().ip().is_loopback());

    let server_hello = ControlMessage::ServerHello {
        protocol_version: rustcast_protocol::PROTOCOL_VERSION,
        device_id: identity.device_id().to_string(),
        device_name: identity.device_name.clone(),
        identity_pubkey: identity.public_key_bytes(),
        ephemeral_pubkey: host_eph_pub,
        signature: host_sig,
        nonce: host_nonce,
        capabilities: probe.capabilities.clone(),
        requires_user_approval: requires_approval,
    };
    let sh_bytes = encode_control(&server_hello)?;
    write_length_prefixed(&mut ctrl_send, &sh_bytes[4..]).await?;

    let session_keys = host_hs.complete(
        false,
        &identity.public_key_bytes(),
        &peer_id_pub,
        &peer_eph_pub,
        &peer_nonce,
        &peer_sig,
    )?;
    let session_id = session_keys.session_id.clone();
    let media_keys = session_keys.derive_subchannel(b"media")?;
    let input_keys = session_keys.derive_subchannel(b"input")?;
    let channel = Arc::new(SecureChannel::new(&session_keys));
    let media_channel = Arc::new(SecureChannel::new(&media_keys));
    let input_channel = Arc::new(SecureChannel::new(&input_keys));

    // Enforce explicit authorization policy — NEVER allow unapproved remote access.
    let approved = if !requires_approval {
        true
    } else {
        audit.record(
            "connection_requested",
            Some(peer_device_id.clone()),
            Some(peer_addr.clone()),
            Some(session_id.clone()),
            "pending",
            format!("Incoming connection from {peer_device_name}"),
        );
        let (resp_tx, resp_rx) = oneshot::channel();
        let req = PendingConnectionRequest {
            request_id: Uuid::new_v4().to_string(),
            peer_device_id: peer_device_id.clone(),
            peer_device_name: peer_device_name.clone(),
            peer_addr: peer_addr.clone(),
            requested_at: Utc::now(),
            responder: resp_tx,
        };
        if pending_tx.send(req).await.is_err() {
            false
        } else {
            tokio::time::timeout(Duration::from_secs(45), resp_rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or(false)
        }
    };

    let monitors = enumerate_monitors();
    let mut initial_cfg = config.stream_config.clone();
    if let Some(m0) = monitors.first() {
        initial_cfg.width = m0.width;
        initial_cfg.height = m0.height;
    }

    let adaptive = AdaptiveCodecController::new(
        initial_cfg.mode,
        initial_cfg.codec,
        &probe.capabilities,
        &peer_caps,
        config.adaptive_thresholds.clone(),
    );
    initial_cfg.codec = adaptive.select_initial_codec(initial_cfg.codec);

    let decision = ControlMessage::AuthDecision {
        approved,
        reason: if approved {
            None
        } else {
            Some("Connection declined by host user".into())
        },
        session_id: if approved {
            Some(session_id.clone())
        } else {
            None
        },
        initial_config: if approved {
            Some(initial_cfg.clone())
        } else {
            None
        },
        monitors: monitors.clone(),
    };
    let dec_plain = encode_control(&decision)?;
    let dec_enc = channel.encrypt(&dec_plain[4..], b"ctrl")?;
    write_length_prefixed(&mut ctrl_send, &dec_enc).await?;

    if !approved {
        audit.record(
            "connection_denied",
            Some(peer_device_id),
            Some(peer_addr),
            Some(session_id),
            "denied",
            "Host user rejected session",
        );
        return Err(CoreError::ConnectionRejected("Declined by host".into()));
    }

    audit.record(
        "connection_approved",
        Some(peer_device_id.clone()),
        Some(peer_addr.clone()),
        Some(session_id.clone()),
        "approved",
        format!("Session authorized using {:?}", initial_cfg.codec),
    );

    // Shared runtime session state
    let active_monitor_id = Arc::new(AtomicU32::new(0));
    let session_alive = Arc::new(AtomicBool::new(true));
    let active_cfg = Arc::new(RwLock::new(initial_cfg.clone()));
    let adaptive_lock = Arc::new(Mutex::new(adaptive));
    let switch_coord = Arc::new(Mutex::new(CodecSwitchCoordinator::new(
        1,
        Duration::from_millis(config.adaptive_thresholds.renegotiation_timeout_ms),
    )));
    let congestion = Arc::new(Mutex::new(CongestionController::new(CongestionConfig {
        min_bitrate_kbps: initial_cfg.min_bitrate_kbps,
        max_bitrate_kbps: initial_cfg.max_bitrate_kbps,
        initial_bitrate_kbps: initial_cfg.target_bitrate_kbps,
        ..Default::default()
    })));
    let standby_request_tx_slot: Arc<Mutex<Option<rustcast_protocol::CodecSwitchProposal>>> =
        Arc::new(Mutex::new(None));

    // Outgoing encrypted control message channel (bounded to avoid unbounded memory growth).
    let (ctrl_out_tx, mut ctrl_out_rx) = mpsc::channel::<ControlMessage>(64);
    let ch_writer = channel.clone();
    let alive_writer = session_alive.clone();
    tokio::spawn(async move {
        while alive_writer.load(Ordering::Relaxed) {
            let Some(msg) = ctrl_out_rx.recv().await else {
                break;
            };
            if let Ok(raw) = encode_control(&msg) {
                if let Ok(enc) = ch_writer.encrypt(&raw[4..], b"ctrl") {
                    if write_length_prefixed(&mut ctrl_send, &enc).await.is_err() {
                        break;
                    }
                }
            }
        }
        alive_writer.store(false, Ordering::Relaxed);
    });

    // Dedicated Priority Input Stream (unidirectional Client -> Host, independent crypto & replay window).
    let conn_input = conn.clone();
    let ch_input = input_channel.clone();
    let mon_list_input = monitors.clone();
    let active_mon_input = active_monitor_id.clone();
    let alive_input = session_alive.clone();
    tokio::spawn(async move {
        let injector = create_native_injector();
        match conn_input.accept_uni().await {
            Ok(mut irecv) => {
                info!("Accepted dedicated priority input stream");
                while alive_input.load(Ordering::Relaxed) {
                    let Ok(enc) = read_length_prefixed(&mut irecv, 65_536).await else {
                        break;
                    };
                    let Ok(plain) = ch_input.decrypt(&enc, b"input") else {
                        warn!("Failed to decrypt priority input packet");
                        continue;
                    };
                    if let Ok(ControlMessage::Input(ev)) = decode_control_payload(&plain) {
                        let mid = active_mon_input.load(Ordering::Relaxed);
                        if let Some(mon) = mon_list_input
                            .iter()
                            .find(|m| m.id == mid)
                            .or_else(|| mon_list_input.first())
                        {
                            if let Err(e) = injector.inject(&ev, mon) {
                                warn!(error = %e, "Input injection failed");
                            }
                        }
                    }
                }
            }
            Err(e) => warn!(error = %e, "Failed to accept priority input stream"),
        }
    });

    // Control stream receiver task (pings, feedback, codec switch acks, monitor switch, clipboard, files).
    let ch_ctrl = channel.clone();
    let alive_ctrl = session_alive.clone();
    let ctrl_tx_clone = ctrl_out_tx.clone();
    let active_mon_ctrl = active_monitor_id.clone();
    let cfg_ctrl = active_cfg.clone();
    let adaptive_ctrl = adaptive_lock.clone();
    let coord_ctrl = switch_coord.clone();
    let cc_ctrl = congestion.clone();
    let tel_ctrl = telemetry.clone();
    let standby_slot_ctrl = standby_request_tx_slot.clone();
    let clipboard_mgr = Arc::new(ClipboardSyncManager::new());
    let dl_dir_ctrl = config.download_dir.clone();
    let file_mgr = Arc::new(FileTransferManager::new(dl_dir_ctrl.clone()));
    let file_tx_ctrl = file_tx.clone();

    tokio::spawn(async move {
        while alive_ctrl.load(Ordering::Relaxed) {
            let Ok(enc) = read_length_prefixed(&mut ctrl_recv, MAX_CONTROL_MESSAGE_BYTES).await else {
                break;
            };
            let Ok(plain) = ch_ctrl.decrypt(&enc, b"ctrl") else {
                continue;
            };
            let Ok(msg) = decode_control_payload(&plain) else {
                continue;
            };
            match msg {
                ControlMessage::Ping { seq, sent_at_us } => {
                    let _ = ctrl_tx_clone
                        .try_send(ControlMessage::Pong {
                            seq,
                            echo_sent_at_us: sent_at_us,
                            responder_time_us: monotonic_now_us(),
                        });
                }
                ControlMessage::SelectMonitor { monitor_id } => {
                    active_mon_ctrl.store(monitor_id, Ordering::Relaxed);
                }
                ControlMessage::UpdateStreamConfig(new_cfg) => {
                    adaptive_ctrl.lock().set_mode(new_cfg.mode);
                    *cfg_ctrl.write() = new_cfg;
                }
                ControlMessage::ReceiverFeedback(fb) => {
                    tel_ctrl.record_network(fb.rtt_ms, fb.jitter_ms, fb.packet_loss_pct);
                    tel_ctrl.record_decode_and_render(fb.decode_latency_ms, fb.render_latency_ms);
                    let target_br = cc_ctrl
                        .lock()
                        .on_feedback(fb.rtt_ms, fb.jitter_ms, fb.packet_loss_pct);

                    let snap = tel_ctrl.snapshot();
                    let metrics = RuntimeMetrics {
                        encode_ms: snap.latency.encode_ms,
                        decode_ms: fb.decode_latency_ms,
                        rtt_ms: fb.rtt_ms,
                        jitter_ms: fb.jitter_ms,
                        packet_loss_pct: fb.packet_loss_pct,
                        available_bandwidth_kbps: target_br,
                        sender_cpu_pct: snap.system.cpu_usage_pct,
                        sender_gpu_pct: snap.system.gpu_usage_pct,
                        receiver_cpu_pct: fb.receiver_cpu_pct,
                        receiver_gpu_pct: fb.receiver_gpu_pct,
                        effective_fps: fb.effective_fps,
                        target_fps: cfg_ctrl.read().target_fps,
                    };

                    // Check renegotiation timeout rollback.
                    if let Some(timed_out_id) = coord_ctrl.lock().check_timeout() {
                        let rev_epoch = coord_ctrl.lock().current_epoch();
                        adaptive_ctrl.lock().notify_switch_failed();
                        let _ = ctrl_tx_clone.try_send(ControlMessage::CodecSwitchAbort {
                            proposal_id: timed_out_id,
                            revert_epoch: rev_epoch,
                            reason: "Renegotiation timed out".into(),
                        });
                    }

                    if let CodecDecision::SwitchCodec {
                        target_codec,
                        target_bitrate_kbps,
                        target_fps,
                        reason,
                        ..
                    } = adaptive_ctrl.lock().evaluate(&metrics)
                    {
                        let cur = cfg_ctrl.read().clone();
                        if let Some(prop) = coord_ctrl.lock().begin_proposal(
                            target_codec,
                            target_bitrate_kbps,
                            target_fps,
                            cur.width,
                            cur.height,
                            reason,
                        ) {
                            let _ = ctrl_tx_clone.try_send(ControlMessage::CodecSwitchPropose(prop));
                        }
                    }
                }
                ControlMessage::CodecSwitchAck(ack) => {
                    match coord_ctrl.lock().on_ack(&ack) {
                        Ok(proposal) => {
                            *standby_slot_ctrl.lock() = Some(proposal);
                        }
                        Err(reason) => {
                            warn!(%reason, "Codec switch rejected; retaining working codec");
                            adaptive_ctrl.lock().notify_switch_failed();
                        }
                    }
                }
                ControlMessage::ClipboardSync { content, sha256, .. } => {
                    clipboard_mgr.apply_remote(&content, sha256);
                }
                ControlMessage::FileOffer(offer) => {
                    let accepted = file_mgr.accept_offer(&offer).is_ok();
                    let _ = ctrl_tx_clone.try_send(ControlMessage::FileResponse {
                        transfer_id: offer.transfer_id,
                        accepted,
                        reason: if accepted { None } else { Some("Unsafe file path".into()) },
                    });
                }
                ControlMessage::FileChunk(chunk) => {
                    let _ = file_mgr.write_chunk(&chunk);
                }
                ControlMessage::FileComplete { transfer_id, .. } => {
                    if let Ok(prog) = file_mgr.finalize(transfer_id) {
                        let saved_path = dl_dir_ctrl.join(&prog.file_name).display().to_string();
                        info!(
                            file = %prog.file_name,
                            bytes = prog.bytes_transferred,
                            path = %saved_path,
                            "Received SHA-256 verified file"
                        );
                        let _ = file_tx_ctrl.try_send(ReceivedFileNotice {
                            transfer_id: prog.transfer_id,
                            file_name: prog.file_name,
                            total_size: prog.total_size,
                            saved_path,
                            verified: prog.verified,
                        });
                    }
                }
                ControlMessage::Disconnect { .. } => {
                    alive_ctrl.store(false, Ordering::Relaxed);
                    break;
                }
                _ => {}
            }
        }
        alive_ctrl.store(false, Ordering::Relaxed);
    });

    // Dedicated blocking capture + encode + adaptive hot-swap worker thread.
    let conn_vid = conn.clone();
    let ch_vid = media_channel.clone();
    let alive_vid = session_alive.clone();
    let stop_vid = stop_flag.clone();
    let tel_vid = telemetry.clone();
    let cfg_vid = active_cfg.clone();
    let mon_vid = active_monitor_id.clone();
    let coord_vid = switch_coord.clone();
    let adaptive_vid = adaptive_lock.clone();
    let standby_vid = standby_request_tx_slot.clone();
    let ctrl_tx_vid = ctrl_out_tx.clone();

    tokio::task::spawn_blocking(move || {
        let mut cur_mon = mon_vid.load(Ordering::Relaxed);
        let cfg_snap = cfg_vid.read().clone();
        let Ok(mut capturer) = create_best_capturer(CaptureConfig {
            monitor_id: cur_mon,
            target_fps: cfg_snap.target_fps,
            skip_unchanged: true,
            max_unchanged_interval: Duration::from_millis(250),
            ..Default::default()
        }) else {
            return;
        };

        let mon_info = capturer.monitor_info();
        let mut encoder = match VideoEncoder::start(EncoderConfig {
            codec: cfg_snap.codec,
            prefer_hardware: cfg_snap.hardware_accel,
            width: mon_info.width,
            height: mon_info.height,
            fps: cfg_snap.target_fps,
            bitrate_kbps: cfg_snap.target_bitrate_kbps,
            gop_length: cfg_snap.gop_length,
            zero_bframes: cfg_snap.zero_bframes,
            quality_preset: cfg_snap.quality_preset,
            low_latency_tuning: cfg_snap.low_latency_tuning,
            forced_accel: None,
        }) {
            Ok(e) => e,
            Err(err) => {
                warn!(error = %err, "Failed to start initial video encoder");
                return;
            }
        };

        let mut standby_encoder: Option<(VideoEncoder, rustcast_protocol::CodecSwitchProposal)> = None;
        let frame_interval = Duration::from_secs_f64(1.0 / cfg_snap.target_fps.max(1) as f64);
        let mut last_sent_bgra: Option<Arc<Vec<u8>>> = None;
        let mut frames_submitted: u64 = 0;

        while alive_vid.load(Ordering::Relaxed) && !stop_vid.load(Ordering::Relaxed) {
            let loop_start = Instant::now();

            // Monitor switch check
            let desired_mon = mon_vid.load(Ordering::Relaxed);
            if desired_mon != cur_mon {
                if let Ok(new_cap) = create_best_capturer(CaptureConfig {
                    monitor_id: desired_mon,
                    target_fps: cfg_snap.target_fps,
                    skip_unchanged: true,
                    ..Default::default()
                }) {
                    capturer = new_cap;
                    cur_mon = desired_mon;
                }
            }

            // Safe codec hot-swap step 4: prepare standby encoder without disrupting active stream.
            if standby_encoder.is_none() {
                if let Some(proposal) = standby_vid.lock().take() {
                    let cur = cfg_vid.read().clone();
                    match VideoEncoder::start(EncoderConfig {
                        codec: proposal.target_codec,
                        prefer_hardware: cur.hardware_accel,
                        forced_accel: None,
                        width: mon_info.width,
                        height: mon_info.height,
                        fps: proposal.target_fps,
                        bitrate_kbps: proposal.target_bitrate_kbps,
                        gop_length: cur.gop_length,
                        zero_bframes: cur.zero_bframes,
                        quality_preset: cur.quality_preset,
                        low_latency_tuning: cur.low_latency_tuning,
                    }) {
                        Ok(new_enc) => {
                            coord_vid.lock().on_standby_ready();
                            standby_encoder = Some((new_enc, proposal));
                        }
                        Err(err) => {
                            warn!(error = %err, "Standby encoder init failed; rolling back safely");
                            let rev = coord_vid.lock().rollback();
                            adaptive_vid.lock().notify_switch_failed();
                            let _ = ctrl_tx_vid.try_send(ControlMessage::CodecSwitchAbort {
                                proposal_id: proposal.proposal_id,
                                revert_epoch: rev,
                                reason: err.to_string(),
                            });
                        }
                    }
                }
            }

            // Capture next desktop frame
            match capturer.capture_next(Duration::from_millis(16)) {
                Ok(CaptureOutcome::Unchanged { capture_duration }) => {
                    tel_vid.record_capture(capture_duration.as_secs_f32() * 1000.0);
                    tel_vid.inc_skipped_unchanged();
                    // During the first 8 frames, re-submit cached desktop frame to prime HW encoder/decoder in <200ms.
                    if frames_submitted < 8 {
                        if let Some(ref cached) = last_sent_bgra {
                            if encoder.submit_bgra_frame(cached, monotonic_now_us()).is_ok() {
                                frames_submitted += 1;
                            }
                        }
                    }
                    // Still drain any asynchronously completed packets from HW encoders (e.g., QSV/NVENC).
                    while let Ok(Some(pkt)) = encoder.recv_encoded(Duration::from_millis(1)) {
                        let epoch = coord_vid.lock().current_epoch();
                        send_encrypted_video_frame(&conn_vid, &ch_vid, &pkt, epoch, false);
                        tel_vid.record_encode(
                            pkt.encode_duration.as_secs_f32() * 1000.0,
                            pkt.data.len(),
                        );
                    }
                }
                Ok(CaptureOutcome::Frame(frame)) => {
                    tel_vid.record_capture(frame.capture_duration.as_secs_f32() * 1000.0);
                    last_sent_bgra = Some(frame.data.clone());
                    frames_submitted += 1;

                    // If standby encoder is warming up for a codec switch, feed it to obtain the sync IDR keyframe.
                    let mut switched_packet = None;
                    if let Some((ref mut stby, ref prop)) = standby_encoder {
                        if stby.submit_bgra_frame(&frame.data, frame.capture_timestamp_us).is_ok() {
                            if let Ok(Some(pkt)) = stby.recv_encoded(Duration::from_millis(25)) {
                                if pkt.is_keyframe {
                                    switched_packet = Some((pkt, prop.clone()));
                                }
                            }
                        }
                    }

                    if let Some((sync_pkt, prop)) = switched_packet {
                        let old_codec = encoder.config().codec;
                        if let Some((new_enc, _)) = standby_encoder.take() {
                            // Atomic cutover: replace active encoder and drop old encoder resources safely!
                            encoder = new_enc;
                        }
                        if let Some((committed, dur)) = coord_vid.lock().on_sync_keyframe_emitted() {
                            adaptive_vid.lock().notify_switch_committed(committed.target_codec);
                            let _ = ctrl_tx_vid.try_send(ControlMessage::CodecSwitchCommit {
                                proposal_id: committed.proposal_id,
                                epoch: committed.target_epoch,
                                sync_frame_id: sync_pkt.frame_id,
                            });
                            tel_vid.record_codec_switch(CodecSwitchEvent {
                                timestamp: Utc::now(),
                                from_codec: old_codec,
                                to_codec: committed.target_codec,
                                epoch: committed.target_epoch,
                                succeeded: true,
                                switch_duration_ms: dur.as_secs_f32() * 1000.0,
                                reason: prop.reason,
                            });
                            send_encrypted_video_frame(
                                &conn_vid,
                                &ch_vid,
                                &sync_pkt,
                                committed.target_epoch,
                                true,
                            );
                            tel_vid.record_encode(
                                sync_pkt.encode_duration.as_secs_f32() * 1000.0,
                                sync_pkt.data.len(),
                            );
                        }
                    } else if encoder
                        .submit_bgra_frame(&frame.data, frame.capture_timestamp_us)
                        .is_ok()
                    {
                        // Drain all ready encoded access units so encoder pipeline never builds backlog.
                        let mut first_wait = Duration::from_millis(20);
                        while let Ok(Some(pkt)) = encoder.recv_encoded(first_wait) {
                            first_wait = Duration::from_millis(1);
                            let epoch = coord_vid.lock().current_epoch();
                            send_encrypted_video_frame(&conn_vid, &ch_vid, &pkt, epoch, false);
                            tel_vid.record_encode(
                                pkt.encode_duration.as_secs_f32() * 1000.0,
                                pkt.data.len(),
                            );
                            let cur_cfg = cfg_vid.read();
                            tel_vid.set_stream_metadata(
                                pkt.codec,
                                pkt.accel,
                                pkt.accel,
                                cur_cfg.mode,
                                TransportKind::QuicDirect,
                                epoch,
                                (mon_info.width, mon_info.height),
                                cur_cfg.target_fps,
                                cur_cfg.target_bitrate_kbps as f32 / 1000.0,
                            );
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "Capture error");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }

            if let Some(rem) = frame_interval.checked_sub(loop_start.elapsed()) {
                std::thread::sleep(rem);
            }
        }
    })
    .await
    .ok();

    audit.record(
        "session_ended",
        Some(peer_device_id),
        Some(peer_addr),
        Some(session_id),
        "closed",
        "Host session terminated cleanly",
    );
    Ok(())
}

fn send_encrypted_video_frame(
    conn: &quinn::Connection,
    channel: &SecureChannel,
    pkt: &rustcast_codec::EncodedPacket,
    epoch: u16,
    is_switch_sync: bool,
) {
    // Respect the live QUIC path MTU minus MediaPacketHeader (24B) + AEAD seq/tag (24B) + headroom.
    let max_payload = conn
        .max_datagram_size()
        .unwrap_or(DEFAULT_MAX_DATAGRAM_PAYLOAD)
        .saturating_sub(64)
        .clamp(400, 1080);

    let datagrams = packetize_video_frame(
        pkt.codec,
        epoch,
        pkt.frame_id,
        pkt.capture_timestamp_us,
        pkt.is_keyframe,
        is_switch_sync,
        &pkt.data,
        max_payload,
    );
    for dg in datagrams {
        let raw = dg.to_bytes();
        if let Ok(enc) = channel.encrypt(&raw, b"vid") {
            if let Err(e) = send_video_datagram(conn, bytes::Bytes::from(enc)) {
                warn!(error = %e, "Failed to send QUIC video datagram");
                break;
            }
        }
    }
}
