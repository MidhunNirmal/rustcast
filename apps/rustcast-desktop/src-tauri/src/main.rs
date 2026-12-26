#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use rustcast_capture::enumerate_monitors;
use rustcast_codec::{
    probe_system_codecs, refresh_system_codecs, AdaptiveThresholds, HardwareProbeReport,
};
use rustcast_core::{
    default_data_dir, default_downloads_dir, HostConfig, HostHandle, HostServer, SavedDevice,
    SessionStatus, ViewerClient, ViewerConfig, ViewerHandle,
};
use rustcast_crypto::{AuditEvent, AuditLogger, DeviceIdentity, UnattendedAccessPolicy};
use rustcast_protocol::{
    ControlMessage, FileChunk, FileOffer, InputEvent, MonitorInfo, StreamConfig,
};
use sha2::{Digest, Sha256};
use rustcast_telemetry::{PerformanceMonitor, TelemetrySample, TelemetrySnapshot};
use rustcast_transport::discovery::{
    local_lan_ipv4, normalize_device_id, DiscoveredPeer, LanDiscovery,
};
use rustcast_transport::signaling_client;
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tokio::sync::oneshot;

struct AppState {
    identity: Arc<DeviceIdentity>,
    telemetry: Arc<PerformanceMonitor>,
    audit: Arc<AuditLogger>,
    stream_config: Mutex<StreamConfig>,
    thresholds: Mutex<AdaptiveThresholds>,
    unattended: Mutex<UnattendedAccessPolicy>,
    host: Mutex<Option<HostHandle>>,
    host_announcing: Arc<AtomicBool>,
    discovery: Mutex<Option<LanDiscovery>>,
    signaling_server: Mutex<Option<String>>,
    viewer: Mutex<Option<ViewerHandle>>,
    pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    saved_devices_path: PathBuf,
}

#[derive(Serialize)]
struct DeviceInfoPayload {
    device_id: String,
    device_name: String,
    lan_ip: Option<String>,
    monitors: Vec<MonitorInfo>,
    hardware_probe: HardwareProbeReport,
    host_running: bool,
    host_addr: Option<String>,
    signaling_server: Option<String>,
    stream_config: StreamConfig,
    thresholds: AdaptiveThresholds,
    unattended_enabled: bool,
}

#[derive(Clone, Serialize)]
struct IncomingApprovalEvent {
    request_id: String,
    peer_device_id: String,
    peer_device_name: String,
    peer_addr: String,
}

#[derive(Clone, Serialize)]
struct FrameEventPayload {
    frame_id: u32,
    epoch: u16,
    codec: String,
    width: u32,
    height: u32,
    decode_ms: f32,
    e2e_ms: f32,
    jpeg_b64: String,
}

#[tauri::command]
fn get_device_info(state: State<'_, Arc<AppState>>) -> DeviceInfoPayload {
    let host_guard = state.host.lock();
    DeviceInfoPayload {
        device_id: state.identity.device_id().to_string(),
        device_name: state.identity.device_name.clone(),
        lan_ip: local_lan_ipv4().map(|ip| ip.to_string()),
        monitors: enumerate_monitors(),
        hardware_probe: probe_system_codecs(),
        host_running: host_guard.is_some(),
        host_addr: host_guard.as_ref().map(|h| h.bound_addr.to_string()),
        signaling_server: state.signaling_server.lock().clone(),
        stream_config: state.stream_config.lock().clone(),
        thresholds: state.thresholds.lock().clone(),
        unattended_enabled: state.unattended.lock().enabled,
    }
}

#[tauri::command]
fn get_discovered_peers(state: State<'_, Arc<AppState>>) -> Vec<DiscoveredPeer> {
    state
        .discovery
        .lock()
        .as_ref()
        .map(|d| d.peers())
        .unwrap_or_default()
}

#[tauri::command]
async fn install_ffmpeg_winget() -> Result<HardwareProbeReport, String> {
    #[cfg(target_os = "windows")]
    {
        let status = tokio::task::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new("winget")
                .args([
                    "install",
                    "--id",
                    "Gyan.FFmpeg",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                    "--silent",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Failed to invoke winget: {e}"))?;

        if !status.success() {
            return Err("winget installation did not complete cleanly. You can also place ffmpeg.exe next to rustcast-desktop.exe.".into());
        }
        let report = tokio::task::spawn_blocking(refresh_system_codecs)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(report);
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err("Automatic installer is supported on Windows; please install ffmpeg via your package manager.".into())
    }
}

#[tauri::command]
fn reprobe_codecs() -> HardwareProbeReport {
    refresh_system_codecs()
}

#[tauri::command]
async fn configure_signaling_server(
    signal_addr: String,
    stun_addr: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let trimmed = signal_addr.trim().to_string();
    if trimmed.is_empty() {
        *state.signaling_server.lock() = None;
        return Ok("Cleared signaling server (LAN Wi-Fi mode only).".into());
    }

    let local_addrs = local_lan_ipv4()
        .map(|ip| vec![format!("{ip}:21118")])
        .unwrap_or_default();
    let stun_sock = stun_addr.and_then(|s| s.parse::<SocketAddr>().ok());

    let observed = signaling_client::register_device(
        &trimmed,
        stun_sock,
        state.identity.device_id().to_string(),
        state.identity.device_name.clone(),
        state.identity.public_key_bytes(),
        local_addrs,
    )
    .await
    .map_err(|e| format!("Could not reach signaling server '{trimmed}': {e}"))?;

    *state.signaling_server.lock() = Some(trimmed.clone());
    Ok(format!("Connected to {trimmed} (observed: {observed})"))
}

#[tauri::command]
async fn start_host(
    bind_port: u16,
    auto_approve_loopback: Option<bool>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    if state.host.lock().is_some() {
        return Ok(state
            .host
            .lock()
            .as_ref()
            .unwrap()
            .bound_addr
            .to_string());
    }
    let bind_addr: SocketAddr = format!("0.0.0.0:{bind_port}")
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    let cfg = HostConfig {
        bind_addr,
        stream_config: state.stream_config.lock().clone(),
        unattended_policy: state.unattended.lock().clone(),
        auto_approve_local_loopback: auto_approve_loopback.unwrap_or(false),
        download_dir: default_downloads_dir(),
        adaptive_thresholds: state.thresholds.lock().clone(),
    };

    let mut handle = HostServer::start(
        state.identity.clone(),
        cfg,
        state.telemetry.clone(),
        state.audit.clone(),
    )
    .await
    .map_err(|e| e.to_string())?;

    let bound = handle.bound_addr.to_string();
    let mut pending_rx = std::mem::replace(&mut handle.pending_rx, tokio::sync::mpsc::channel(1).1);
    let mut file_rx = std::mem::replace(&mut handle.file_rx, tokio::sync::mpsc::channel(1).1);
    *state.host.lock() = Some(handle);
    state.host_announcing.store(true, Ordering::SeqCst);

    // Forward incoming connection approval requests to the Tauri UI.
    let st = state.inner().clone();
    let app_file = app.clone();
    tokio::spawn(async move {
        while let Some(req) = pending_rx.recv().await {
            let ev = IncomingApprovalEvent {
                request_id: req.request_id.clone(),
                peer_device_id: req.peer_device_id,
                peer_device_name: req.peer_device_name,
                peer_addr: req.peer_addr,
            };
            st.pending_approvals
                .lock()
                .insert(req.request_id, req.responder);
            let _ = app.emit("incoming-connection", ev);
        }
    });
    tokio::spawn(async move {
        while let Some(notice) = file_rx.recv().await {
            let _ = app_file.emit("file-received", notice);
        }
    });

    Ok(bound)
}

#[tauri::command]
fn stop_host(state: State<'_, Arc<AppState>>) {
    state.host_announcing.store(false, Ordering::SeqCst);
    if let Some(h) = state.host.lock().take() {
        h.stop();
    }
}

#[tauri::command]
fn respond_connection_request(
    request_id: String,
    approved: bool,
    state: State<'_, Arc<AppState>>,
) -> bool {
    if let Some(tx) = state.pending_approvals.lock().remove(&request_id) {
        let _ = tx.send(approved);
        true
    } else {
        false
    }
}

#[tauri::command]
async fn connect_remote(
    remote_addr: String,
    unattended_token: Option<String>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<SessionStatus, String> {
    let raw_target = remote_addr.trim().to_string();
    let addr: SocketAddr = resolve_target_address(&raw_target, &state).await?;

    let prefer_hardware_decode = state.stream_config.lock().hardware_accel;
    let mut handle = ViewerClient::connect(
        state.identity.clone(),
        ViewerConfig {
            remote_addr: addr,
            unattended_token,
            prefer_hardware_decode,
            frame_deadline_ms: 150,
        },
        state.telemetry.clone(),
    )
    .await
    .map_err(|e| e.to_string())?;

    let status = SessionStatus {
        active: true,
        role: "viewer".into(),
        session_id: Some(handle.session_id.clone()),
        peer_device_id: Some(handle.remote_device_id.clone()),
        peer_device_name: Some(handle.remote_device_name.clone()),
        peer_addr: Some(remote_addr),
        monitors: handle.monitors.clone(),
        active_monitor_id: 0,
        config: handle.initial_config.clone(),
    };

    // Take frame receiver and emit downscaled/packed RGBA frames to UI canvas.
    let mut frame_rx = std::mem::replace(&mut handle.frame_rx, tokio::sync::mpsc::channel(1).1);
    *state.viewer.lock() = Some(handle);

    tokio::spawn(async move {
        while let Some(frame) = frame_rx.recv().await {
            // Viewer already decodes at <=1280px wide via FFmpeg SIMD; encode crisp quality-74 JPEG (~22 KB).
            if let Some((out_w, out_h, jpeg_bytes)) =
                bgra_to_jpeg_scaled(&frame.bgra, frame.width, frame.height, 1280, 74)
            {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes);
                let _ = app.emit(
                    "remote-frame",
                    FrameEventPayload {
                        frame_id: frame.frame_id,
                        epoch: frame.epoch,
                        codec: frame.codec.display_name().into(),
                        width: out_w,
                        height: out_h,
                        decode_ms: frame.decode_ms,
                        e2e_ms: frame.e2e_ms,
                        jpeg_b64: b64,
                    },
                );
            }
        }
    });

    Ok(status)
}

#[tauri::command]
async fn send_file_to_peer(
    file_name: String,
    data_b64: String,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let ctrl_tx = {
        let guard = state.viewer.lock();
        let Some(ref v) = *guard else {
            return Err("Connect to a remote laptop first before sending files.".into());
        };
        v.control_tx.clone()
    };

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64.as_bytes())
        .map_err(|e| format!("Invalid file encoding: {e}"))?;
    let total_size = bytes.len() as u64;
    let sha256_hex = hex::encode(Sha256::digest(&bytes));
    let transfer_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1);

    ctrl_tx
        .send(ControlMessage::FileOffer(FileOffer {
            transfer_id,
            file_name: file_name.clone(),
            total_size,
            sha256_hex: sha256_hex.clone(),
        }))
        .await
        .map_err(|_| "Session closed while sending file offer".to_string())?;

    const CHUNK: usize = 64 * 1024;
    let mut offset = 0u64;
    for chunk in bytes.chunks(CHUNK) {
        ctrl_tx
            .send(ControlMessage::FileChunk(FileChunk {
                transfer_id,
                offset,
                data: chunk.to_vec(),
            }))
            .await
            .map_err(|_| "Session closed while streaming file chunks".to_string())?;
        offset += chunk.len() as u64;
    }

    ctrl_tx
        .send(ControlMessage::FileComplete {
            transfer_id,
            verified: true,
        })
        .await
        .map_err(|_| "Session closed while finalizing file".to_string())?;

    Ok(format!(
        "Sent {file_name} ({:.1} KB, SHA-256 {}) -> saved in remote Downloads\\RustCast",
        total_size as f64 / 1024.0,
        &sha256_hex[..10]
    ))
}

#[tauri::command]
fn open_downloads_folder() -> Result<String, String> {
    let dir = default_downloads_dir();
    let _ = fs::create_dir_all(&dir);
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    }
    Ok(dir.display().to_string())
}

#[tauri::command]
fn disconnect_remote(state: State<'_, Arc<AppState>>) {
    if let Some(v) = state.viewer.lock().take() {
        v.disconnect();
    }
}

#[tauri::command]
fn send_input_event(event: InputEvent, state: State<'_, Arc<AppState>>) -> bool {
    if let Some(ref v) = *state.viewer.lock() {
        v.input_tx.try_send(event).is_ok()
    } else {
        false
    }
}

#[tauri::command]
fn select_monitor(monitor_id: u32, state: State<'_, Arc<AppState>>) -> bool {
    if let Some(ref v) = *state.viewer.lock() {
        v.control_tx
            .try_send(ControlMessage::SelectMonitor { monitor_id })
            .is_ok()
    } else {
        false
    }
}

#[tauri::command]
fn update_stream_config(
    config: StreamConfig,
    thresholds: Option<AdaptiveThresholds>,
    state: State<'_, Arc<AppState>>,
) -> StreamConfig {
    *state.stream_config.lock() = config.clone();
    if let Some(th) = thresholds {
        *state.thresholds.lock() = th;
    }
    if let Some(ref v) = *state.viewer.lock() {
        let _ = v
            .control_tx
            .try_send(ControlMessage::UpdateStreamConfig(config.clone()));
    }
    config
}

#[tauri::command]
fn set_unattended_access(
    enabled: bool,
    passphrase: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> bool {
    if !enabled {
        *state.unattended.lock() = UnattendedAccessPolicy::disabled();
        return false;
    }
    if let Some(pass) = passphrase.filter(|p| p.len() >= 6) {
        *state.unattended.lock() = UnattendedAccessPolicy::from_passphrase(&pass, Vec::new());
        state.audit.record(
            "unattended_policy_updated",
            None,
            None,
            None,
            "enabled",
            "Unattended access passphrase configured with salted hash",
        );
        return true;
    }
    state.unattended.lock().enabled
}

#[tauri::command]
fn get_telemetry_snapshot(state: State<'_, Arc<AppState>>) -> TelemetrySnapshot {
    state.telemetry.snapshot()
}

#[tauri::command]
fn get_telemetry_history(state: State<'_, Arc<AppState>>) -> Vec<TelemetrySample> {
    state.telemetry.history()
}

#[tauri::command]
fn get_audit_log(state: State<'_, Arc<AppState>>) -> Vec<AuditEvent> {
    state.audit.recent_events()
}

#[tauri::command]
fn get_saved_devices(state: State<'_, Arc<AppState>>) -> Vec<SavedDevice> {
    fs::read_to_string(&state.saved_devices_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[tauri::command]
fn save_device(device: SavedDevice, state: State<'_, Arc<AppState>>) -> Vec<SavedDevice> {
    let mut list = get_saved_devices(state.clone());
    if let Some(existing) = list.iter_mut().find(|d| d.device_id == device.device_id) {
        *existing = device;
    } else {
        list.insert(0, device);
    }
    if let Some(parent) = state.saved_devices_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        &state.saved_devices_path,
        serde_json::to_string_pretty(&list).unwrap_or_default(),
    );
    list
}

#[tauri::command]
fn delete_saved_device(device_id: String, state: State<'_, Arc<AppState>>) -> Vec<SavedDevice> {
    let mut list = get_saved_devices(state.clone());
    list.retain(|d| d.device_id != device_id);
    let _ = fs::write(
        &state.saved_devices_path,
        serde_json::to_string_pretty(&list).unwrap_or_default(),
    );
    list
}

async fn resolve_target_address(
    target: &str,
    state: &Arc<AppState>,
) -> Result<SocketAddr, String> {
    // 1. Direct IP:Port (e.g. "192.168.18.203:21118")
    if let Ok(sock) = target.parse::<SocketAddr>() {
        return Ok(sock);
    }
    // 2. Bare IPv4 address (e.g. "192.168.18.203" -> append default QUIC port 21118)
    if let Ok(ip) = target.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, 21118));
    }
    // 3. Local 9-digit Device ID match (loopback test with own ID)
    let norm = normalize_device_id(target);
    if norm == normalize_device_id(state.identity.device_id()) {
        return Ok("127.0.0.1:21118".parse().unwrap());
    }
    // 4. Wi-Fi LAN Auto-Discovery resolution (instant AnyDesk-style ID lookup on same Wi-Fi!)
    if let Some(found) = state
        .discovery
        .lock()
        .as_ref()
        .and_then(|d| d.resolve_device_id(target))
    {
        return Ok(found);
    }
    // 5. Signaling Server lookup (for connecting across different Wi-Fi / internet networks!)
    let sig_opt = state.signaling_server.lock().clone();
    if let Some(sig_addr) = sig_opt {
        if let Ok(peer) = signaling_client::lookup_peer(&sig_addr, target).await {
            if peer.online {
                if let Some(a) = peer.local_addrs.first().copied().or(peer.public_addr) {
                    return Ok(a);
                }
            } else {
                return Err(format!("Device '{target}' is currently offline on signaling server."));
            }
        }
    }

    Err(format!(
        "Could not find device '{target}'. Make sure RustCast is open on the other laptop on the same Wi-Fi (or enter its IP like 192.168.x.x:21118, or configure a Signaling Server in Settings)."
    ))
}

fn bgra_to_jpeg_scaled(
    bgra: &[u8],
    w: u32,
    h: u32,
    max_w: u32,
    quality: u8,
) -> Option<(u32, u32, Vec<u8>)> {
    if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
        return None;
    }
    // Fast-path when already <= max_w (zero resize arithmetic, tight sequential BGRA -> RGB pass)
    if w <= max_w {
        let px_count = (w * h) as usize;
        let mut rgb = Vec::with_capacity(px_count * 3);
        for chunk in bgra[..px_count * 4].chunks_exact(4) {
            rgb.push(chunk[2]);
            rgb.push(chunk[1]);
            rgb.push(chunk[0]);
        }
        let mut jpeg = Vec::with_capacity(40 * 1024);
        let encoder = jpeg_encoder::Encoder::new(&mut jpeg, quality);
        encoder
            .encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .ok()?;
        return Some((w, h, jpeg));
    }

    let scale = max_w as f32 / w as f32;
    let out_w = ((w as f32 * scale).round() as u32).max(1);
    let out_h = ((h as f32 * scale).round() as u32).max(1);
    let mut rgb = vec![0u8; (out_w * out_h * 3) as usize];

    for oy in 0..out_h {
        let sy = ((oy as f32 / scale) as u32).min(h - 1);
        for ox in 0..out_w {
            let sx = ((ox as f32 / scale) as u32).min(w - 1);
            let s_off = ((sy * w + sx) * 4) as usize;
            let d_off = ((oy * out_w + ox) * 3) as usize;
            rgb[d_off] = bgra[s_off + 2];
            rgb[d_off + 1] = bgra[s_off + 1];
            rgb[d_off + 2] = bgra[s_off];
        }
    }

    let mut jpeg = Vec::with_capacity(64 * 1024);
    let encoder = jpeg_encoder::Encoder::new(&mut jpeg, quality);
    encoder
        .encode(&rgb, out_w as u16, out_h as u16, jpeg_encoder::ColorType::Rgb)
        .ok()?;
    Some((out_w, out_h, jpeg))
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let data_dir = default_data_dir();
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "RustCast-Workstation".into());
    let identity = Arc::new(
        DeviceIdentity::load_or_create(&data_dir.join("identity.json"), hostname)
            .unwrap_or_else(|_| DeviceIdentity::generate("RustCast-Workstation")),
    );
    let telemetry = Arc::new(PerformanceMonitor::new());
    let audit = Arc::new(AuditLogger::new(Some(data_dir.join("audit.jsonl"))));

    let app_state = Arc::new(AppState {
        identity,
        telemetry: telemetry.clone(),
        audit,
        stream_config: Mutex::new(StreamConfig::default()),
        thresholds: Mutex::new(AdaptiveThresholds::default()),
        unattended: Mutex::new(UnattendedAccessPolicy::disabled()),
        host: Mutex::new(None),
        host_announcing: Arc::new(AtomicBool::new(false)),
        discovery: Mutex::new(None),
        signaling_server: Mutex::new(None),
        viewer: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        saved_devices_path: data_dir.join("saved_devices.json"),
    });

    let state_setup = app_state.clone();
    tauri::Builder::default()
        .manage(app_state)
        .setup(move |app| {
            let handle = app.handle().clone();
            let tel = telemetry.clone();
            let st = state_setup.clone();

            // 1. Auto-start Host Server (with mandatory explicit user approval popup) & Wi-Fi Discovery
            //    just like AnyDesk so this laptop is immediately discoverable & reachable by 9-digit ID!
            let handle_host = handle.clone();
            let st_host = st.clone();
            tauri::async_runtime::spawn(async move {
                let disc = LanDiscovery::start(
                    st_host.identity.device_id().to_string(),
                    st_host.identity.device_name.clone(),
                    21118,
                    st_host.host_announcing.clone(),
                );
                *st_host.discovery.lock() = Some(disc);

                let cfg = HostConfig {
                    bind_addr: "0.0.0.0:21118".parse().unwrap(),
                    stream_config: st_host.stream_config.lock().clone(),
                    unattended_policy: st_host.unattended.lock().clone(),
                    auto_approve_local_loopback: false,
                    download_dir: default_downloads_dir(),
                    adaptive_thresholds: st_host.thresholds.lock().clone(),
                };
                if let Ok(mut host_handle) = HostServer::start(
                    st_host.identity.clone(),
                    cfg,
                    st_host.telemetry.clone(),
                    st_host.audit.clone(),
                )
                .await
                {
                    let mut pending_rx = std::mem::replace(
                        &mut host_handle.pending_rx,
                        tokio::sync::mpsc::channel(1).1,
                    );
                    let mut file_rx = std::mem::replace(
                        &mut host_handle.file_rx,
                        tokio::sync::mpsc::channel(1).1,
                    );
                    *st_host.host.lock() = Some(host_handle);
                    st_host.host_announcing.store(true, Ordering::SeqCst);

                    let handle_file = handle_host.clone();
                    tokio::spawn(async move {
                        while let Some(notice) = file_rx.recv().await {
                            let _ = handle_file.emit("file-received", notice);
                        }
                    });

                    while let Some(req) = pending_rx.recv().await {
                        let ev = IncomingApprovalEvent {
                            request_id: req.request_id.clone(),
                            peer_device_id: req.peer_device_id,
                            peer_device_name: req.peer_device_name,
                            peer_addr: req.peer_addr,
                        };
                        st_host
                            .pending_approvals
                            .lock()
                            .insert(req.request_id, req.responder);
                        let _ = handle_host.emit("incoming-connection", ev);
                    }
                }
            });

            // 2. Periodic telemetry + Wi-Fi discovered peers stream to UI.
            let st_poll = st.clone();
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(500));
                let mut tick_count = 0u64;
                loop {
                    ticker.tick().await;
                    let snap = tel.snapshot();
                    let _ = handle.emit("telemetry-update", snap);
                    tick_count += 1;
                    if tick_count % 3 == 0 {
                        let peers = st_poll
                            .discovery
                            .lock()
                            .as_ref()
                            .map(|d| d.peers())
                            .unwrap_or_default();
                        let _ = handle.emit("discovered-peers", peers);
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_device_info,
            get_discovered_peers,
            configure_signaling_server,
            install_ffmpeg_winget,
            reprobe_codecs,
            start_host,
            stop_host,
            respond_connection_request,
            connect_remote,
            disconnect_remote,
            send_file_to_peer,
            open_downloads_folder,
            send_input_event,
            select_monitor,
            update_stream_config,
            set_unattended_access,
            get_telemetry_snapshot,
            get_telemetry_history,
            get_audit_log,
            get_saved_devices,
            save_device,
            delete_saved_device,
        ])
        .run(tauri::generate_context!())
        .expect("error while running RustCast desktop application");
}
