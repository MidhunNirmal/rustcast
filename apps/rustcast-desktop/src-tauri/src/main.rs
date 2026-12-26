#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use rustcast_capture::enumerate_monitors;
use rustcast_codec::{probe_system_codecs, AdaptiveThresholds, HardwareProbeReport};
use rustcast_core::{
    default_data_dir, HostConfig, HostHandle, HostServer, SavedDevice, SessionStatus,
    ViewerClient, ViewerConfig, ViewerHandle,
};
use rustcast_crypto::{AuditEvent, AuditLogger, DeviceIdentity, UnattendedAccessPolicy};
use rustcast_protocol::{ControlMessage, InputEvent, MonitorInfo, StreamConfig};
use rustcast_telemetry::{PerformanceMonitor, TelemetrySample, TelemetrySnapshot};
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
    viewer: Mutex<Option<ViewerHandle>>,
    pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    saved_devices_path: PathBuf,
}

#[derive(Serialize)]
struct DeviceInfoPayload {
    device_id: String,
    device_name: String,
    monitors: Vec<MonitorInfo>,
    hardware_probe: HardwareProbeReport,
    host_running: bool,
    host_addr: Option<String>,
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
        monitors: enumerate_monitors(),
        hardware_probe: probe_system_codecs(),
        host_running: host_guard.is_some(),
        host_addr: host_guard.as_ref().map(|h| h.bound_addr.to_string()),
        stream_config: state.stream_config.lock().clone(),
        thresholds: state.thresholds.lock().clone(),
        unattended_enabled: state.unattended.lock().enabled,
    }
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
        download_dir: default_data_dir().join("Downloads"),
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
    *state.host.lock() = Some(handle);

    // Forward incoming connection approval requests to the Tauri UI.
    let st = state.inner().clone();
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

    Ok(bound)
}

#[tauri::command]
fn stop_host(state: State<'_, Arc<AppState>>) {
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
    let addr: SocketAddr = remote_addr
        .parse()
        .map_err(|e: std::net::AddrParseError| format!("Invalid address '{remote_addr}': {e}"))?;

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
            // Convert BGRA -> compact fast JPEG (~35-60 KB vs ~2.7 MB raw RGBA) for ultra-smooth 60 FPS UI rendering.
            if let Some((out_w, out_h, jpeg_bytes)) =
                bgra_to_jpeg_scaled(&frame.bgra, frame.width, frame.height, 1280, 82)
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
    let scale = if w > max_w {
        max_w as f32 / w as f32
    } else {
        1.0
    };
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
        viewer: Mutex::new(None),
        pending_approvals: Mutex::new(HashMap::new()),
        saved_devices_path: data_dir.join("saved_devices.json"),
    });

    tauri::Builder::default()
        .manage(app_state)
        .setup(move |app| {
            let handle = app.handle().clone();
            let tel = telemetry.clone();
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(500));
                loop {
                    ticker.tick().await;
                    let snap = tel.snapshot();
                    let _ = handle.emit("telemetry-update", snap);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_device_info,
            start_host,
            stop_host,
            respond_connection_request,
            connect_remote,
            disconnect_remote,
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
