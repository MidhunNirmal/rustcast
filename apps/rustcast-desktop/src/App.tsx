import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { keyboardEventToVk } from "./keyMap";
import {
  IconActivity,
  IconArrowRight,
  IconCheck,
  IconCopy,
  IconDevices,
  IconFolder,
  IconMaximize,
  IconMonitor,
  IconMouse,
  IconPlug,
  IconPower,
  IconSettings,
  IconShield,
  IconTrash,
  IconWifi,
} from "./icons";
import type {
  AdaptiveMode,
  AdaptiveThresholds,
  AuditEvent,
  DeviceInfoPayload,
  DiscoveredPeer,
  FrameEventPayload,
  IncomingApprovalEvent,
  QualityPreset,
  SavedDevice,
  SessionStatus,
  StreamConfig,
  TelemetrySample,
  TelemetrySnapshot,
  VideoCodec,
} from "./types";

type Screen = "connect" | "devices" | "viewer" | "files" | "diagnostics" | "settings";
type SettingsTab = "streaming" | "network" | "security" | "advanced";

const DEFAULT_STREAM_CONFIG: StreamConfig = {
  codec: "H264",
  mode: "LowLatency",
  quality_preset: "UltraLowLatency",
  width: 1920,
  height: 1080,
  target_fps: 60,
  target_bitrate_kbps: 8000,
  min_bitrate_kbps: 1000,
  max_bitrate_kbps: 40000,
  gop_length: 60,
  zero_bframes: true,
  hardware_accel: true,
  low_latency_tuning: true,
  audio_enabled: true,
  clipboard_enabled: true,
};

const DEFAULT_THRESHOLDS: AdaptiveThresholds = {
  cooldown_secs: 15,
  hysteresis_windows: 5,
  min_benefit_margin: 0.15,
  max_encode_latency_ms: 14.0,
  max_decode_latency_ms: 12.0,
  low_bandwidth_kbps: 4500,
  high_packet_loss_pct: 2.5,
  renegotiation_timeout_ms: 2500,
};

const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export default function App() {
  const [screen, setScreen] = useState<Screen>("connect");
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("streaming");
  const [deviceInfo, setDeviceInfo] = useState<DeviceInfoPayload | null>(null);
  const [streamCfg, setStreamCfg] = useState<StreamConfig>(DEFAULT_STREAM_CONFIG);
  const [thresholds, setThresholds] = useState<AdaptiveThresholds>(DEFAULT_THRESHOLDS);

  const [hostPort, setHostPort] = useState(21118);
  const [hostRunning, setHostRunning] = useState(false);
  const [hostAddr, setHostAddr] = useState<string | null>(null);

  const [remoteAddr, setRemoteAddr] = useState("");
  const [showPassInput, setShowPassInput] = useState(false);
  const [unattendedToken, setUnattendedToken] = useState("");
  const [discoveredPeers, setDiscoveredPeers] = useState<DiscoveredPeer[]>([]);
  const [signalServerInput, setSignalServerInput] = useState("");
  const [showCodecsDetail, setShowCodecsDetail] = useState(false);

  const [session, setSession] = useState<SessionStatus | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState(false);

  const [telemetry, setTelemetry] = useState<TelemetrySnapshot | null>(null);
  const [history, setHistory] = useState<TelemetrySample[]>([]);
  const [savedDevices, setSavedDevices] = useState<SavedDevice[]>([]);
  const [auditEvents, setAuditEvents] = useState<AuditEvent[]>([]);
  const [incomingReq, setIncomingReq] = useState<IncomingApprovalEvent | null>(null);

  const [unattendedEnabled, setUnattendedEnabled] = useState(false);
  const [unattendedPass, setUnattendedPass] = useState("");
  const [transfers, setTransfers] = useState<
    { id: number; direction: "Sent" | "Received"; name: string; size: number; status: string }[]
  >([]);
  const [sendingFile, setSendingFile] = useState(false);

  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const viewerRootRef = useRef<HTMLDivElement | null>(null);
  const lastMoveSentRef = useRef<number>(0);
  const [remoteControlEnabled, setRemoteControlEnabled] = useState(true);
  const [inputCount, setInputCount] = useState(0);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [lastFrameInfo, setLastFrameInfo] = useState<{
    frame_id: number;
    codec: string;
    decode_ms: number;
    e2e_ms: number;
  } | null>(null);

  useEffect(() => {
    if (!isTauri()) return;
    const loadInfo = () =>
      invoke<DeviceInfoPayload>("get_device_info")
        .then((info) => {
          setDeviceInfo(info);
          setHostRunning(info.host_running);
          setHostAddr(info.host_addr);
          setStreamCfg(info.stream_config);
          setThresholds(info.thresholds);
          setUnattendedEnabled(info.unattended_enabled);
          if (info.signaling_server) setSignalServerInput(info.signaling_server);
        })
        .catch(console.error);

    loadInfo();
    const initTimer = window.setTimeout(loadInfo, 1200);

    invoke<DiscoveredPeer[]>("get_discovered_peers").then(setDiscoveredPeers).catch(() => {});
    invoke<SavedDevice[]>("get_saved_devices").then(setSavedDevices).catch(console.error);
    invoke<AuditEvent[]>("get_audit_log").then(setAuditEvents).catch(console.error);

    const unlistenPeers = listen<DiscoveredPeer[]>("discovered-peers", (ev) => {
      setDiscoveredPeers(ev.payload);
    });
    const unlistenTel = listen<TelemetrySnapshot>("telemetry-update", (ev) => {
      setTelemetry(ev.payload);
      invoke<TelemetrySample[]>("get_telemetry_history").then(setHistory).catch(() => {});
    });
    const unlistenInc = listen<IncomingApprovalEvent>("incoming-connection", (ev) => {
      setIncomingReq(ev.payload);
    });
    const unlistenFileRx = listen<{
      transfer_id: number;
      file_name: string;
      total_size: number;
      saved_path: string;
      verified: boolean;
    }>("file-received", (ev) => {
      const f = ev.payload;
      setTransfers((prev) => [
        {
          id: f.transfer_id,
          direction: "Received",
          name: f.file_name,
          size: f.total_size,
          status: f.verified ? "Saved to Downloads\\RustCast (SHA-256 OK)" : "Saved",
        },
        ...prev,
      ]);
      setToast(`Received file: ${f.file_name} (saved to Downloads\\RustCast)`);
    });

    const img = new Image();
    const unlistenFrame = listen<FrameEventPayload>("remote-frame", (ev) => {
      const f = ev.payload;
      setLastFrameInfo({
        frame_id: f.frame_id,
        codec: f.codec,
        decode_ms: f.decode_ms,
        e2e_ms: f.e2e_ms,
      });
      img.onload = () => {
        const canvas = canvasRef.current;
        if (!canvas) return;
        if (canvas.width !== f.width || canvas.height !== f.height) {
          canvas.width = f.width;
          canvas.height = f.height;
        }
        const ctx = canvas.getContext("2d");
        if (!ctx) return;
        ctx.drawImage(img, 0, 0, f.width, f.height);
      };
      img.src = `data:image/jpeg;base64,${f.jpeg_b64}`;
    });

    return () => {
      window.clearTimeout(initTimer);
      unlistenPeers.then((u) => u());
      unlistenTel.then((u) => u());
      unlistenInc.then((u) => u());
      unlistenFileRx.then((u) => u());
      unlistenFrame.then((u) => u());
    };
  }, []);

  function notify(msg: string) {
    setToast(msg);
  }

  function copyDeviceId() {
    if (!deviceInfo) return;
    navigator.clipboard?.writeText(deviceInfo.device_id);
    setCopiedId(true);
    window.setTimeout(() => setCopiedId(false), 1600);
  }

  async function toggleHost(autoApproveLoopback = false) {
    if (!isTauri()) return;
    try {
      if (hostRunning) {
        await invoke("stop_host");
        setHostRunning(false);
        setHostAddr(null);
        notify("Incoming connections paused.");
      } else {
        const bound = await invoke<string>("start_host", {
          bindPort: hostPort,
          autoApproveLoopback,
        });
        setHostRunning(true);
        setHostAddr(bound);
        notify(`Accepting incoming connections on ${bound}`);
      }
    } catch (e) {
      notify(`Host error: ${String(e)}`);
    }
  }

  async function handleConnect(addrOverride?: string) {
    if (!isTauri()) return;
    const target = (addrOverride ?? remoteAddr).trim();
    if (!target) return;
    notify(`Connecting to ${target}...`);
    try {
      const s = await invoke<SessionStatus>("connect_remote", {
        remoteAddr: target,
        unattendedToken: unattendedToken || null,
      });
      setSession(s);
      setInputCount(0);
      setScreen("viewer");
      setToast(null);
      const updated = await invoke<SavedDevice[]>("save_device", {
        device: {
          device_id: s.peer_device_id ?? target,
          name: s.peer_device_name ?? target,
          address: target,
          last_connected: new Date().toISOString(),
          favorite: false,
          preferred_codec: streamCfg.codec,
        },
      });
      setSavedDevices(updated);
    } catch (e) {
      notify(String(e));
    }
  }

  async function handleLoopbackTest() {
    if (!isTauri()) return;
    if (!hostRunning) {
      await toggleHost(true);
    }
    await handleConnect(`127.0.0.1:${hostPort}`);
  }

  async function handleDisconnect() {
    if (!isTauri()) return;
    await invoke("disconnect_remote");
    setSession(null);
    setScreen("connect");
    notify("Session disconnected.");
  }

  async function respondIncoming(approved: boolean) {
    if (!incomingReq || !isTauri()) return;
    await invoke("respond_connection_request", {
      requestId: incomingReq.request_id,
      approved,
    });
    setIncomingReq(null);
    invoke<AuditEvent[]>("get_audit_log").then(setAuditEvents).catch(() => {});
  }

  async function saveStreamSettings(nextCfg: StreamConfig, nextTh: AdaptiveThresholds) {
    setStreamCfg(nextCfg);
    setThresholds(nextTh);
    if (isTauri()) {
      await invoke("update_stream_config", { config: nextCfg, thresholds: nextTh });
    }
  }

  async function applyUnattended(enabled: boolean) {
    if (!isTauri()) return;
    const ok = await invoke<boolean>("set_unattended_access", {
      enabled,
      passphrase: unattendedPass || null,
    });
    setUnattendedEnabled(ok);
    notify(
      ok
        ? "Unattended access enabled."
        : "Unattended access disabled (live approval required).",
    );
  }

  // --- Priority Remote Input Forwarding ---
  function emitInput(event: Record<string, unknown>) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    setInputCount((c) => c + 1);
    invoke("send_input_event", { event }).catch(() => {});
  }

  function getCanvasNormalizedCoords(clientX: number, clientY: number) {
    const canvas = canvasRef.current;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;

    const cw = canvas.width || rect.width;
    const ch = canvas.height || rect.height;
    const boxAspect = rect.width / rect.height;
    const vidAspect = cw / ch;

    let drawW = rect.width;
    let drawH = rect.height;
    let offsetX = 0;
    let offsetY = 0;
    if (boxAspect > vidAspect) {
      drawW = rect.height * vidAspect;
      offsetX = (rect.width - drawW) / 2;
    } else {
      drawH = rect.width / vidAspect;
      offsetY = (rect.height - drawH) / 2;
    }

    return {
      x_norm: Math.min(1, Math.max(0, (clientX - rect.left - offsetX) / drawW)),
      y_norm: Math.min(1, Math.max(0, (clientY - rect.top - offsetY) / drawH)),
    };
  }

  function handleCanvasPointerMove(e: React.PointerEvent<HTMLCanvasElement>) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    const now = performance.now();
    if (now - lastMoveSentRef.current < 8) return;
    lastMoveSentRef.current = now;
    const coords = getCanvasNormalizedCoords(e.clientX, e.clientY);
    if (coords) emitInput({ MouseMoveAbs: coords });
  }

  function handleCanvasPointerDown(e: React.PointerEvent<HTMLCanvasElement>) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    e.preventDefault();
    canvasRef.current?.focus();
    try {
      canvasRef.current?.setPointerCapture(e.pointerId);
    } catch {
      // ignore
    }
    const coords = getCanvasNormalizedCoords(e.clientX, e.clientY);
    if (coords) emitInput({ MouseMoveAbs: coords });
    const map: Record<number, string> = {
      0: "Left",
      1: "Middle",
      2: "Right",
      3: "Back",
      4: "Forward",
    };
    emitInput({ MouseButton: { button: map[e.button] ?? "Left", pressed: true } });
  }

  function handleCanvasPointerUp(e: React.PointerEvent<HTMLCanvasElement>) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    e.preventDefault();
    try {
      canvasRef.current?.releasePointerCapture(e.pointerId);
    } catch {
      // ignore
    }
    const map: Record<number, string> = {
      0: "Left",
      1: "Middle",
      2: "Right",
      3: "Back",
      4: "Forward",
    };
    emitInput({ MouseButton: { button: map[e.button] ?? "Left", pressed: false } });
  }

  function handleCanvasWheel(e: React.WheelEvent<HTMLCanvasElement>) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    e.preventDefault();
    const delta_y = Math.round(
      -Math.sign(e.deltaY) * Math.min(360, Math.max(120, Math.abs(e.deltaY))),
    );
    const delta_x = e.deltaX !== 0 ? Math.round(Math.sign(e.deltaX) * 120) : 0;
    emitInput({ MouseWheel: { delta_x, delta_y } });
  }

  function sendShortcut(vks: number[]) {
    if (!session?.active || !remoteControlEnabled || !isTauri()) return;
    for (const vk of vks) emitInput({ Key: { key_code: vk, scan_code: 0, pressed: true } });
    for (const vk of [...vks].reverse())
      emitInput({ Key: { key_code: vk, scan_code: 0, pressed: false } });
  }

  function toggleFullscreen() {
    const el = viewerRootRef.current;
    if (!el) return;
    if (!document.fullscreenElement) {
      el.requestFullscreen?.().then(() => setIsFullscreen(true)).catch(() => {});
    } else {
      document.exitFullscreen?.().then(() => setIsFullscreen(false)).catch(() => {});
    }
  }

  useEffect(() => {
    if (screen !== "viewer" || !session?.active || !remoteControlEnabled || !isTauri()) return;
    const onKeyDown = (e: KeyboardEvent) => {
      const vk = keyboardEventToVk(e);
      if (vk === null) return;
      e.preventDefault();
      e.stopPropagation();
      emitInput({ Key: { key_code: vk, scan_code: 0, pressed: true } });
    };
    const onKeyUp = (e: KeyboardEvent) => {
      const vk = keyboardEventToVk(e);
      if (vk === null) return;
      e.preventDefault();
      e.stopPropagation();
      emitInput({ Key: { key_code: vk, scan_code: 0, pressed: false } });
    };
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
    };
  }, [screen, session?.active, remoteControlEnabled]);

  const lat = telemetry?.latency;
  const net = telemetry?.network;
  const sys = telemetry?.system;
  const availableEncoders = (deviceInfo?.hardware_probe.encoders ?? []).filter((e) => e.available);

  return (
    <div className="shell">
      {/* Compact Native Sidebar */}
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-icon">RC</div>
          <span className="brand-name">RustCast</span>
        </div>

        <div className="nav-section">Workspace</div>
        <button
          className={`nav-btn ${screen === "connect" ? "active" : ""}`}
          onClick={() => setScreen("connect")}
        >
          <span className="nav-btn-left">
            <IconPlug /> Connect
          </span>
        </button>
        <button
          className={`nav-btn ${screen === "devices" ? "active" : ""}`}
          onClick={() => setScreen("devices")}
        >
          <span className="nav-btn-left">
            <IconDevices /> Devices
          </span>
          {savedDevices.length > 0 && <span className="panel-meta">{savedDevices.length}</span>}
        </button>
        <button
          className={`nav-btn ${screen === "viewer" ? "active" : ""}`}
          onClick={() => setScreen("viewer")}
        >
          <span className="nav-btn-left">
            <IconMonitor /> Remote View
          </span>
          {session?.active && <span className="dot dot-ok" />}
        </button>
        <button
          className={`nav-btn ${screen === "files" ? "active" : ""}`}
          onClick={() => setScreen("files")}
        >
          <span className="nav-btn-left">
            <IconFolder /> File Transfer
          </span>
        </button>

        <div className="nav-section">System</div>
        <button
          className={`nav-btn ${screen === "diagnostics" ? "active" : ""}`}
          onClick={() => setScreen("diagnostics")}
        >
          <span className="nav-btn-left">
            <IconActivity /> Diagnostics
          </span>
        </button>
        <button
          className={`nav-btn ${screen === "settings" ? "active" : ""}`}
          onClick={() => setScreen("settings")}
        >
          <span className="nav-btn-left">
            <IconSettings /> Settings
          </span>
        </button>

        {/* Bottom This Desk Footer */}
        <div className="sidebar-desk">
          <div className="desk-status-row">
            <span className="row" style={{ gap: 6 }}>
              <span className={`dot ${hostRunning ? "dot-ok" : "dot-off"}`} />
              {hostRunning ? "Ready" : "Paused"}
            </span>
            <span className="mono" style={{ color: "var(--text-muted)" }}>
              {streamCfg.codec}
            </span>
          </div>
          <button
            className="desk-id-copy"
            onClick={copyDeviceId}
            title="Copy your 9-digit RustCast ID"
          >
            <span>{deviceInfo?.device_id ?? "--- --- ---"}</span>
            {copiedId ? <IconCheck /> : <IconCopy />}
          </button>
        </div>
      </aside>

      {/* Main Viewport */}
      <main className={`content ${screen === "viewer" ? "edge-to-edge" : ""}`}>
        {toast && screen !== "viewer" && (
          <div className="toast">
            <span>{toast}</span>
            <button className="btn btn-ghost btn-sm" onClick={() => setToast(null)}>
              Close
            </button>
          </div>
        )}

        {/* CONNECT (UNIFIED HOME & REMOTE DESK) */}
        {screen === "connect" && (
          <>
            <div className="header-row">
              <div>
                <h1 className="h1">Remote Desk</h1>
                <p className="subtitle">
                  Connect by 9-digit RustCast ID, Wi-Fi auto-discovery, or direct IP address
                </p>
              </div>
              <button className="btn btn-sm" onClick={handleLoopbackTest}>
                Local Loopback Test
              </button>
            </div>

            {deviceInfo && !deviceInfo.hardware_probe.ffmpeg_available && (
              <div className="toast toast-warn">
                <div>
                  <strong>FFmpeg codec runtime not detected.</strong>{" "}
                  <span style={{ color: "var(--text-secondary)" }}>
                    Install once or place <code>ffmpeg.exe</code> next to <code>rustcast-desktop.exe</code>.
                  </span>
                </div>
                <div className="row">
                  <button
                    className="btn btn-primary btn-sm"
                    onClick={async () => {
                      if (!isTauri()) return;
                      notify("Installing FFmpeg via WinGet...");
                      try {
                        const probe = await invoke<DeviceInfoPayload["hardware_probe"]>(
                          "install_ffmpeg_winget",
                        );
                        setDeviceInfo((p) => (p ? { ...p, hardware_probe: probe } : p));
                        notify(
                          probe.ffmpeg_available
                            ? "FFmpeg installed and verified."
                            : "Install finished; click Re-Scan.",
                        );
                      } catch (e) {
                        notify(String(e));
                      }
                    }}
                  >
                    Install FFmpeg
                  </button>
                  <button
                    className="btn btn-sm"
                    onClick={async () => {
                      if (!isTauri()) return;
                      const probe = await invoke<DeviceInfoPayload["hardware_probe"]>(
                        "reprobe_codecs",
                      );
                      setDeviceInfo((p) => (p ? { ...p, hardware_probe: probe } : p));
                    }}
                  >
                    Re-Scan
                  </button>
                </div>
              </div>
            )}

            {/* Primary Connect Bar */}
            <div>
              <div className="connect-bar">
                <input
                  className="connect-input"
                  value={remoteAddr}
                  onChange={(e) => setRemoteAddr(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && remoteAddr.trim()) handleConnect();
                  }}
                  placeholder="Enter 9-digit RustCast ID (e.g. 728-680-946) or IP address"
                />
                <button
                  className="btn btn-ghost btn-sm"
                  onClick={() => setShowPassInput((v) => !v)}
                >
                  {showPassInput ? "Hide Password" : "Password"}
                </button>
                <button
                  className="btn btn-primary"
                  disabled={!remoteAddr.trim()}
                  onClick={() => handleConnect()}
                >
                  Connect <IconArrowRight />
                </button>
              </div>
              {showPassInput && (
                <div style={{ marginTop: 8, maxWidth: 360 }}>
                  <input
                    className="input"
                    type="password"
                    value={unattendedToken}
                    onChange={(e) => setUnattendedToken(e.target.value)}
                    placeholder="Unattended access passphrase (optional)"
                  />
                </div>
              )}
            </div>

            {/* This Desk Identity Strip */}
            <div className="identity-strip">
              <div>
                <div className="row" style={{ gap: 8, marginBottom: 4 }}>
                  <span className="panel-meta">This Desk</span>
                  <span className="row" style={{ gap: 5, fontSize: 11.5, color: "var(--text-secondary)" }}>
                    <span className={`dot ${hostRunning ? "dot-ok" : "dot-off"}`} />
                    {hostRunning ? `Listening on ${hostAddr ?? `:${hostPort}`}` : "Not accepting connections"}
                  </span>
                </div>
                <div className="identity-id">{deviceInfo?.device_id ?? "--- --- ---"}</div>
                <div className="identity-sub">
                  Wi-Fi IP:{" "}
                  <span className="mono" style={{ color: "var(--text-primary)", userSelect: "text" }}>
                    {deviceInfo?.lan_ip ? `${deviceInfo.lan_ip}:${hostPort}` : "Detecting..."}
                  </span>
                </div>
              </div>
              <div className="row">
                <button className="btn btn-sm" onClick={copyDeviceId}>
                  {copiedId ? <IconCheck /> : <IconCopy />}
                  {copiedId ? "Copied" : "Copy ID"}
                </button>
                <button
                  className={`btn btn-sm ${hostRunning ? "" : "btn-primary"}`}
                  onClick={() => toggleHost(false)}
                >
                  <IconPower />
                  {hostRunning ? "Pause Host" : "Enable Host"}
                </button>
              </div>
            </div>

            {/* Discovered on Same Wi-Fi */}
            <div className="panel">
              <div className="panel-header">
                <span className="panel-title">
                  <IconWifi /> Discovered on Wi-Fi
                </span>
                <span className="panel-meta">{discoveredPeers.length} online</span>
              </div>
              {discoveredPeers.length === 0 ? (
                <div className="empty-box">
                  Open RustCast on another laptop on the same Wi-Fi network — it will appear here automatically.
                </div>
              ) : (
                <div className="grid-3">
                  {discoveredPeers.map((peer) => (
                    <div className="device-card" key={peer.device_id}>
                      <div>
                        <div className="row-between">
                          <span className="device-name">{peer.device_name}</span>
                          <span className="dot dot-ok" />
                        </div>
                        <div className="device-meta" style={{ marginTop: 4 }}>
                          {peer.device_id}
                        </div>
                        <div className="panel-meta mono">{peer.address}</div>
                      </div>
                      <button
                        className="btn btn-primary btn-sm"
                        style={{ width: "100%" }}
                        onClick={() => handleConnect(peer.device_id)}
                      >
                        Connect
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            {/* Recent Connections Preview */}
            {savedDevices.length > 0 && (
              <div className="panel">
                <div className="panel-header">
                  <span className="panel-title">Recent Connections</span>
                  <button className="btn btn-ghost btn-sm" onClick={() => setScreen("devices")}>
                    Manage all
                  </button>
                </div>
                <div className="grid-3">
                  {savedDevices.slice(0, 3).map((d) => (
                    <div className="device-card" key={d.device_id}>
                      <div>
                        <div className="row-between">
                          <span className="device-name">{d.name}</span>
                          <span className="tag">{d.preferred_codec ?? "Auto"}</span>
                        </div>
                        <div className="device-meta" style={{ marginTop: 4 }}>
                          {d.device_id}
                        </div>
                        <div className="panel-meta mono">{d.address}</div>
                      </div>
                      <button
                        className="btn btn-sm"
                        style={{ width: "100%" }}
                        onClick={() => handleConnect(d.address)}
                      >
                        Reconnect
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Compact Collapsible Hardware Encoder Summary */}
            <div className="panel" style={{ padding: "12px 16px" }}>
              <div className="row-between">
                <div className="row" style={{ gap: 10, flexWrap: "wrap" }}>
                  <span className="panel-meta">Verified Encoders:</span>
                  {availableEncoders.length === 0 ? (
                    <span className="panel-meta">Probing...</span>
                  ) : (
                    availableEncoders.map((e) => (
                      <span className="tag" key={e.ffmpeg_name}>
                        {e.ffmpeg_name}
                      </span>
                    ))
                  )}
                </div>
                <button
                  className="btn btn-ghost btn-sm"
                  onClick={() => setShowCodecsDetail((v) => !v)}
                >
                  {showCodecsDetail ? "Hide details" : "Details"}
                </button>
              </div>
              {showCodecsDetail && (
                <table className="table" style={{ marginTop: 10 }}>
                  <thead>
                    <tr>
                      <th>Codec</th>
                      <th>Encoder</th>
                      <th>Backend</th>
                      <th>Status</th>
                      <th>Probe</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(deviceInfo?.hardware_probe.encoders ?? []).map((enc) => (
                      <tr key={enc.ffmpeg_name}>
                        <td>{enc.codec}</td>
                        <td className="mono">{enc.ffmpeg_name}</td>
                        <td>{enc.accel}</td>
                        <td>
                          <span className={`tag ${enc.available ? "tag-ok" : ""}`}>
                            {enc.available ? "Available" : "Unavailable"}
                          </span>
                        </td>
                        <td className="mono">{enc.probe_ms.toFixed(0)} ms</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </div>
          </>
        )}

        {/* DEVICES */}
        {screen === "devices" && (
          <>
            <div className="header-row">
              <div>
                <h1 className="h1">Saved &amp; Recent Devices</h1>
                <p className="subtitle">Reconnect to computers you have accessed before</p>
              </div>
            </div>
            {savedDevices.length === 0 ? (
              <div className="empty-box">
                No saved devices yet. Connect to a computer from the Connect screen to save it here.
              </div>
            ) : (
              <div className="grid-3">
                {savedDevices.map((d) => (
                  <div className="device-card" key={d.device_id}>
                    <div>
                      <div className="row-between">
                        <span className="device-name">{d.name}</span>
                        <span className="tag">{d.preferred_codec ?? "Auto"}</span>
                      </div>
                      <div className="device-meta" style={{ marginTop: 4 }}>
                        {d.device_id}
                      </div>
                      <div className="panel-meta mono">{d.address}</div>
                    </div>
                    <div className="row">
                      <button
                        className="btn btn-primary btn-sm"
                        style={{ flex: 1 }}
                        onClick={() => handleConnect(d.address)}
                      >
                        Connect
                      </button>
                      <button
                        className="btn btn-ghost btn-sm"
                        title="Remove saved device"
                        onClick={async () => {
                          if (!isTauri()) return;
                          const next = await invoke<SavedDevice[]>("delete_saved_device", {
                            deviceId: d.device_id,
                          });
                          setSavedDevices(next);
                        }}
                      >
                        <IconTrash />
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}

        {/* EDGE-TO-EDGE REMOTE VIEWER */}
        {screen === "viewer" && (
          <div className="viewer-root" ref={viewerRootRef}>
            <div className="viewer-bar">
              <div className="row" style={{ gap: 8 }}>
                <span className={`dot ${session?.active ? "dot-ok" : "dot-off"}`} />
                <strong style={{ fontSize: 12.5 }}>
                  {session?.active ? session.peer_device_name : "No active session"}
                </strong>
                {session?.active && (
                  <>
                    <span className="viewer-stat-pill">
                      {lastFrameInfo?.codec ?? telemetry?.active_codec ?? streamCfg.codec}
                    </span>
                    <span className="viewer-stat-pill">
                      {(lat?.total_e2e_ms ?? 0).toFixed(0)} ms
                    </span>
                    <span className="viewer-stat-pill">
                      {(telemetry?.effective_fps ?? 0).toFixed(0)} fps &middot;{" "}
                      {(net?.bitrate_mbps ?? 0).toFixed(1)} Mbps
                    </span>
                  </>
                )}
              </div>

              <div className="row" style={{ gap: 6 }}>
                {session?.active && (
                  <>
                    <button
                      className={`btn btn-sm ${remoteControlEnabled ? "btn-primary" : ""}`}
                      onClick={() => setRemoteControlEnabled((v) => !v)}
                      title={`Input events sent: ${inputCount}`}
                    >
                      <IconMouse />
                      {remoteControlEnabled ? "Control On" : "View Only"}
                    </button>
                    <button
                      className="btn btn-sm"
                      title="Send Win + D"
                      onClick={() => sendShortcut([0x5b, 0x44])}
                    >
                      Win+D
                    </button>
                    <button
                      className="btn btn-sm"
                      title="Send Ctrl + Shift + Esc"
                      onClick={() => sendShortcut([0xa2, 0xa0, 0x1b])}
                    >
                      Task Mgr
                    </button>
                    {session.monitors.length > 1 && (
                      <select
                        className="select"
                        style={{ width: 136, padding: "4px 8px" }}
                        onChange={(e) => {
                          if (isTauri()) {
                            invoke("select_monitor", { monitorId: Number(e.target.value) });
                          }
                        }}
                      >
                        {session.monitors.map((m) => (
                          <option key={m.id} value={m.id}>
                            Display {m.id + 1} ({m.width}x{m.height})
                          </option>
                        ))}
                      </select>
                    )}
                    <button className="btn btn-sm" onClick={toggleFullscreen} title="Fullscreen">
                      <IconMaximize />
                      {isFullscreen ? "Exit" : "Full"}
                    </button>
                    <button className="btn btn-danger btn-sm" onClick={handleDisconnect}>
                      Disconnect
                    </button>
                  </>
                )}
                {!session?.active && (
                  <button className="btn btn-primary btn-sm" onClick={handleLoopbackTest}>
                    Start Loopback Test
                  </button>
                )}
              </div>
            </div>

            <div className="viewer-canvas-area">
              <canvas
                ref={canvasRef}
                tabIndex={0}
                className="viewer-canvas"
                style={{ cursor: remoteControlEnabled ? "default" : "not-allowed" }}
                onPointerMove={handleCanvasPointerMove}
                onPointerDown={handleCanvasPointerDown}
                onPointerUp={handleCanvasPointerUp}
                onWheel={handleCanvasWheel}
                onContextMenu={(e) => e.preventDefault()}
              />
              {!session?.active && (
                <div className="viewer-empty">
                  <p style={{ color: "var(--text-secondary)", marginBottom: 12 }}>
                    No remote session is open. Connect to a computer from the Connect tab or run a local loopback test.
                  </p>
                  <button className="btn btn-primary" onClick={() => setScreen("connect")}>
                    Go to Connect
                  </button>
                </div>
              )}
            </div>
          </div>
        )}

        {/* FILE TRANSFER */}
        {screen === "files" && (
          <>
            <div className="header-row">
              <div>
                <h1 className="h1">File Transfer</h1>
                <p className="subtitle">
                  Send files directly to the connected laptop (end-to-end encrypted, saved in Downloads\RustCast)
                </p>
              </div>
              <button
                className="btn btn-sm"
                onClick={() => {
                  if (isTauri()) {
                    invoke<string>("open_downloads_folder")
                      .then((dir) => notify(`Opened ${dir}`))
                      .catch((e) => notify(String(e)));
                  }
                }}
              >
                Open Downloads Folder
              </button>
            </div>
            <div className="panel">
              <div className="panel-header">
                <span className="panel-title">
                  {session?.active
                    ? `Send File to ${session.peer_device_name}`
                    : "Connect to a remote laptop first to send files"}
                </span>
                <span className="panel-meta">SHA-256 verified · 64 KB chunks</span>
              </div>
              <input
                type="file"
                className="input"
                disabled={!session?.active || sendingFile}
                onChange={async (e) => {
                  const f = e.target.files?.[0];
                  e.target.value = "";
                  if (!f || !isTauri()) return;
                  if (f.size > 50 * 1024 * 1024) {
                    notify("File exceeds 50 MB single-transfer limit.");
                    return;
                  }
                  setSendingFile(true);
                  notify(`Encrypting and sending ${f.name}...`);
                  try {
                    const buf = await f.arrayBuffer();
                    const bytes = new Uint8Array(buf);
                    let bin = "";
                    const chunkSize = 0x8000;
                    for (let i = 0; i < bytes.length; i += chunkSize) {
                      bin += String.fromCharCode(...bytes.subarray(i, i + chunkSize));
                    }
                    const dataB64 = btoa(bin);
                    const msg = await invoke<string>("send_file_to_peer", {
                      fileName: f.name,
                      dataB64,
                    });
                    setTransfers((prev) => [
                      {
                        id: Date.now(),
                        direction: "Sent",
                        name: f.name,
                        size: f.size,
                        status: "Delivered (SHA-256 Verified)",
                      },
                      ...prev,
                    ]);
                    notify(msg);
                  } catch (err) {
                    notify(String(err));
                  } finally {
                    setSendingFile(false);
                  }
                }}
              />
              <table className="table" style={{ marginTop: 12 }}>
                <thead>
                  <tr>
                    <th>Direction</th>
                    <th>Filename</th>
                    <th>Size</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {transfers.length === 0 ? (
                    <tr>
                      <td colSpan={4} className="panel-meta">
                        No files sent or received in this session yet. Incoming files from remote peers are saved automatically to Downloads\RustCast.
                      </td>
                    </tr>
                  ) : (
                    transfers.map((t) => (
                      <tr key={t.id}>
                        <td>
                          <span className={`tag ${t.direction === "Received" ? "tag-ok" : ""}`}>
                            {t.direction}
                          </span>
                        </td>
                        <td>{t.name}</td>
                        <td className="mono">{(t.size / 1024).toFixed(1)} KB</td>
                        <td>
                          <span className="tag tag-ok">{t.status}</span>
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* DIAGNOSTICS */}
        {screen === "diagnostics" && (
          <>
            <div className="header-row">
              <div>
                <h1 className="h1">Connection Diagnostics</h1>
                <p className="subtitle">
                  Stage-by-stage latency breakdown and live pipeline telemetry
                </p>
              </div>
              <span className="tag mono">
                Epoch #{telemetry?.codec_epoch ?? 1} &middot; {telemetry?.active_codec ?? "H265"} (
                {telemetry?.encoder_accel ?? "Probe"})
              </span>
            </div>

            <div className="kpi-strip">
              <div className="kpi-cell">
                <div className="kpi-label">End-to-End Latency</div>
                <div className="kpi-val">{(lat?.total_e2e_ms ?? 0).toFixed(1)} ms</div>
                <div className="kpi-sub mono">P95 {(lat?.p95_e2e_ms ?? 0).toFixed(1)} ms</div>
              </div>
              <div className="kpi-cell">
                <div className="kpi-label">Frame Rate</div>
                <div className="kpi-val">{(telemetry?.effective_fps ?? 0).toFixed(1)} fps</div>
                <div className="kpi-sub">Target {telemetry?.target_fps ?? 60} fps</div>
              </div>
              <div className="kpi-cell">
                <div className="kpi-label">Bitrate &amp; Loss</div>
                <div className="kpi-val">{(net?.bitrate_mbps ?? 0).toFixed(2)} Mbps</div>
                <div className="kpi-sub mono">
                  Loss {(net?.packet_loss_pct ?? 0).toFixed(1)}% &middot; Jitter{" "}
                  {(net?.jitter_ms ?? 0).toFixed(1)} ms
                </div>
              </div>
              <div className="kpi-cell">
                <div className="kpi-label">System Load</div>
                <div className="kpi-val">
                  {(sys?.cpu_usage_pct ?? 0).toFixed(0)}% / {(sys?.gpu_usage_pct ?? 0).toFixed(0)}%
                </div>
                <div className="kpi-sub mono">
                  CPU / GPU &middot; {(sys?.process_memory_mb ?? 0).toFixed(0)} MB RAM
                </div>
              </div>
            </div>

            <div className="panel">
              <div className="panel-header">
                <span className="panel-title">End-to-End Latency Breakdown</span>
                <span className="panel-meta mono">
                  Skipped idle frames: {net?.frames_skipped_unchanged ?? 0} &middot; Dropped late:{" "}
                  {net?.frames_dropped_late ?? 0}
                </span>
              </div>
              {(() => {
                const segs = [
                  { name: "Capture", val: lat?.capture_ms ?? 0, color: "#38bdf8" },
                  { name: "Encode", val: lat?.encode_ms ?? 0, color: "#e05d44" },
                  { name: "Network (1-way)", val: lat?.network_one_way_ms ?? 0, color: "#a78bfa" },
                  { name: "Decode", val: lat?.decode_ms ?? 0, color: "#22c55e" },
                  { name: "Render", val: lat?.render_ms ?? 0, color: "#eab308" },
                ];
                const tot = Math.max(
                  segs.reduce((a, b) => a + b.val, 0),
                  0.1,
                );
                return (
                  <>
                    <div className="stacked-bar">
                      {segs.map((s) => (
                        <div
                          key={s.name}
                          style={{ width: `${(s.val / tot) * 100}%`, background: s.color }}
                          title={`${s.name}: ${s.val.toFixed(2)} ms`}
                        />
                      ))}
                    </div>
                    <div className="row" style={{ gap: 18, flexWrap: "wrap" }}>
                      {segs.map((s) => (
                        <span className="row" key={s.name} style={{ gap: 6, fontSize: 12 }}>
                          <span className="dot" style={{ background: s.color }} />
                          <span style={{ color: "var(--text-secondary)" }}>{s.name}</span>
                          <strong className="mono">{s.val.toFixed(2)} ms</strong>
                        </span>
                      ))}
                    </div>
                  </>
                );
              })()}
            </div>

            <div className="grid-2">
              <div className="panel">
                <div className="panel-header">
                  <span className="panel-title">Latency Trend (ms)</span>
                  <span className="panel-meta">{history.length} samples</span>
                </div>
                <Sparkline values={history.map((h) => h.e2e_ms)} color="#e05d44" />
              </div>
              <div className="panel">
                <div className="panel-header">
                  <span className="panel-title">Bitrate Trend (Mbps)</span>
                  <span className="panel-meta">Adaptive rate control</span>
                </div>
                <Sparkline values={history.map((h) => h.bitrate_mbps)} color="#22c55e" />
              </div>
            </div>

            <div className="panel">
              <div className="panel-header">
                <span className="panel-title">Codec Switch History</span>
              </div>
              <table className="table">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Transition</th>
                    <th>Epoch</th>
                    <th>Duration</th>
                    <th>Reason</th>
                  </tr>
                </thead>
                <tbody>
                  {(telemetry?.recent_switches ?? []).length === 0 ? (
                    <tr>
                      <td colSpan={5} className="panel-meta">
                        No automatic switches triggered in this session.
                      </td>
                    </tr>
                  ) : (
                    telemetry!.recent_switches.map((sw, i) => (
                      <tr key={i}>
                        <td className="mono">{new Date(sw.timestamp).toLocaleTimeString()}</td>
                        <td>
                          {sw.from_codec} &rarr; <strong>{sw.to_codec}</strong>
                        </td>
                        <td className="mono">#{sw.epoch}</td>
                        <td className="mono">{sw.switch_duration_ms.toFixed(1)} ms</td>
                        <td>{sw.reason}</td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* SETTINGS (CLEAN TABBED INTERFACE) */}
        {screen === "settings" && (
          <>
            <div className="header-row">
              <div>
                <h1 className="h1">Settings</h1>
                <p className="subtitle">Video pipeline, network discovery, security, and tuning</p>
              </div>
            </div>

            <div className="tabs">
              {(
                [
                  ["streaming", "Streaming"],
                  ["network", "Network & Relay"],
                  ["security", "Security & Audit"],
                  ["advanced", "Advanced"],
                ] as [SettingsTab, string][]
              ).map(([id, label]) => (
                <button
                  key={id}
                  className={`tab-btn ${settingsTab === id ? "active" : ""}`}
                  onClick={() => setSettingsTab(id)}
                >
                  {label}
                </button>
              ))}
            </div>

            {settingsTab === "streaming" && (
              <div className="panel" style={{ maxWidth: 680 }}>
                <div className="field">
                  <label>Adaptive Mode</label>
                  <div className="segmented">
                    {(
                      [
                        ["Auto", "Auto"],
                        ["LowLatency", "Low Latency"],
                        ["Balanced", "Balanced"],
                        ["HighQuality", "High Quality"],
                        ["LowBandwidth", "Low Bandwidth"],
                        ["Manual", "Manual"],
                      ] as [AdaptiveMode, string][]
                    ).map(([m, label]) => (
                      <button
                        key={m}
                        className={`seg-btn ${streamCfg.mode === m ? "active" : ""}`}
                        onClick={() => saveStreamSettings({ ...streamCfg, mode: m }, thresholds)}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="grid-2" style={{ marginTop: 14 }}>
                  <div className="field">
                    <label>Preferred Codec</label>
                    <div className="segmented">
                      {(
                        [
                          ["H265", "H.265 / HEVC"],
                          ["H264", "H.264"],
                          ["Av1", "AV1"],
                        ] as [VideoCodec, string][]
                      ).map(([c, label]) => (
                        <button
                          key={c}
                          className={`seg-btn ${streamCfg.codec === c ? "active" : ""}`}
                          onClick={() =>
                            saveStreamSettings({ ...streamCfg, codec: c }, thresholds)
                          }
                        >
                          {label}
                        </button>
                      ))}
                    </div>
                  </div>
                  <div className="field">
                    <label>Target Frame Rate</label>
                    <div className="segmented">
                      {[30, 60, 120].map((fps) => (
                        <button
                          key={fps}
                          className={`seg-btn ${streamCfg.target_fps === fps ? "active" : ""}`}
                          onClick={() =>
                            saveStreamSettings({ ...streamCfg, target_fps: fps }, thresholds)
                          }
                        >
                          {fps} FPS
                        </button>
                      ))}
                    </div>
                  </div>
                </div>

                <div className="grid-2">
                  <div className="field">
                    <label>
                      Target Bitrate:{" "}
                      <strong className="mono">
                        {(streamCfg.target_bitrate_kbps / 1000).toFixed(1)} Mbps
                      </strong>
                    </label>
                    <input
                      type="range"
                      className="range"
                      min={1000}
                      max={40000}
                      step={500}
                      value={streamCfg.target_bitrate_kbps}
                      onChange={(e) =>
                        saveStreamSettings(
                          { ...streamCfg, target_bitrate_kbps: Number(e.target.value) },
                          thresholds,
                        )
                      }
                    />
                  </div>
                  <div className="field">
                    <label>Encoder Preset</label>
                    <select
                      className="select"
                      value={streamCfg.quality_preset}
                      onChange={(e) =>
                        saveStreamSettings(
                          { ...streamCfg, quality_preset: e.target.value as QualityPreset },
                          thresholds,
                        )
                      }
                    >
                      <option value="UltraLowLatency">Ultra Low Latency</option>
                      <option value="Balanced">Balanced</option>
                      <option value="HighQuality">High Quality</option>
                      <option value="BandwidthSaver">Bandwidth Saver</option>
                    </select>
                  </div>
                </div>

                <div style={{ marginTop: 6 }}>
                  <SwitchRow
                    label="Hardware Acceleration"
                    desc="Use NVENC, Intel Quick Sync, or AMD AMF when verified available"
                    checked={streamCfg.hardware_accel}
                    onChange={(v) =>
                      saveStreamSettings({ ...streamCfg, hardware_accel: v }, thresholds)
                    }
                  />
                  <SwitchRow
                    label="Zero B-Frame Low-Latency Tuning"
                    desc="Disable frame reordering delay for H.265 and H.264"
                    checked={streamCfg.zero_bframes}
                    onChange={(v) =>
                      saveStreamSettings({ ...streamCfg, zero_bframes: v }, thresholds)
                    }
                  />
                  <SwitchRow
                    label="Clipboard Synchronization"
                    desc="Sync text clipboard changes between host and viewer"
                    checked={streamCfg.clipboard_enabled}
                    onChange={(v) =>
                      saveStreamSettings({ ...streamCfg, clipboard_enabled: v }, thresholds)
                    }
                  />
                </div>
              </div>
            )}

            {settingsTab === "network" && (
              <div className="panel" style={{ maxWidth: 620 }}>
                <div className="field">
                  <label>Host Listen Port (UDP / QUIC)</label>
                  <input
                    className="input mono"
                    type="number"
                    style={{ maxWidth: 160 }}
                    value={hostPort}
                    onChange={(e) => setHostPort(Number(e.target.value))}
                  />
                </div>
                <div className="field">
                  <label>Self-Hosted Signaling &amp; Relay Server (Optional)</label>
                  <div className="row">
                    <input
                      className="input mono"
                      value={signalServerInput}
                      onChange={(e) => setSignalServerInput(e.target.value)}
                      placeholder="e.g. my-server.example.com:21115"
                    />
                    <button
                      className="btn btn-primary"
                      onClick={async () => {
                        if (!isTauri()) return;
                        try {
                          const msg = await invoke<string>("configure_signaling_server", {
                            signalAddr: signalServerInput,
                            stunAddr: null,
                          });
                          notify(msg);
                        } catch (e) {
                          notify(String(e));
                        }
                      }}
                    >
                      Save
                    </button>
                  </div>
                  <span className="panel-meta">
                    Leave empty for zero-config Wi-Fi LAN auto-discovery. Set your rustcast-server address to resolve 9-digit IDs over the internet.
                  </span>
                </div>
              </div>
            )}

            {settingsTab === "security" && (
              <div className="grid-2">
                <div className="panel">
                  <div className="panel-header">
                    <span className="panel-title">
                      <IconShield /> Unattended Access
                    </span>
                    <span className={`tag ${unattendedEnabled ? "tag-ok" : ""}`}>
                      {unattendedEnabled ? "Enabled" : "Approval Required"}
                    </span>
                  </div>
                  <p className="subtitle" style={{ marginBottom: 14 }}>
                    By default, every incoming session requires clicking Accept on the host screen.
                  </p>
                  <div className="field">
                    <label>Unattended Passphrase (min 6 characters)</label>
                    <input
                      className="input"
                      type="password"
                      value={unattendedPass}
                      onChange={(e) => setUnattendedPass(e.target.value)}
                      placeholder="Enter strong passphrase"
                    />
                  </div>
                  <div className="row">
                    <button className="btn btn-primary btn-sm" onClick={() => applyUnattended(true)}>
                      Enable
                    </button>
                    <button className="btn btn-sm" onClick={() => applyUnattended(false)}>
                      Disable
                    </button>
                  </div>
                </div>

                <div className="panel">
                  <div className="panel-header">
                    <span className="panel-title">Security Audit Log</span>
                    <span className="panel-meta">{auditEvents.length} events</span>
                  </div>
                  <div style={{ maxHeight: 240, overflowY: "auto" }}>
                    {auditEvents.length === 0 ? (
                      <div className="panel-meta">No security events recorded yet.</div>
                    ) : (
                      auditEvents
                        .slice()
                        .reverse()
                        .map((ev, i) => (
                          <div
                            key={i}
                            style={{
                              padding: "7px 0",
                              borderBottom: "1px solid var(--border)",
                              fontSize: 12,
                            }}
                          >
                            <span className="tag" style={{ marginRight: 6 }}>
                              {ev.event_type}
                            </span>
                            <strong>{ev.outcome}</strong> &mdash;{" "}
                            <span style={{ color: "var(--text-secondary)" }}>{ev.detail}</span>
                          </div>
                        ))
                    )}
                  </div>
                </div>
              </div>
            )}

            {settingsTab === "advanced" && (
              <div className="panel" style={{ maxWidth: 680 }}>
                <div className="panel-header">
                  <span className="panel-title">Adaptive Codec Switching Thresholds</span>
                </div>
                <div className="grid-2">
                  <div className="field">
                    <label>Switch Cooldown (seconds)</label>
                    <input
                      className="input mono"
                      type="number"
                      value={thresholds.cooldown_secs}
                      onChange={(e) =>
                        saveStreamSettings(streamCfg, {
                          ...thresholds,
                          cooldown_secs: Number(e.target.value),
                        })
                      }
                    />
                  </div>
                  <div className="field">
                    <label>Hysteresis Windows</label>
                    <input
                      className="input mono"
                      type="number"
                      value={thresholds.hysteresis_windows}
                      onChange={(e) =>
                        saveStreamSettings(streamCfg, {
                          ...thresholds,
                          hysteresis_windows: Number(e.target.value),
                        })
                      }
                    />
                  </div>
                  <div className="field">
                    <label>Max Encode Budget (ms)</label>
                    <input
                      className="input mono"
                      type="number"
                      value={thresholds.max_encode_latency_ms}
                      onChange={(e) =>
                        saveStreamSettings(streamCfg, {
                          ...thresholds,
                          max_encode_latency_ms: Number(e.target.value),
                        })
                      }
                    />
                  </div>
                  <div className="field">
                    <label>Keyframe GOP Interval (frames)</label>
                    <input
                      className="input mono"
                      type="number"
                      value={streamCfg.gop_length}
                      onChange={(e) =>
                        saveStreamSettings(
                          { ...streamCfg, gop_length: Number(e.target.value) },
                          thresholds,
                        )
                      }
                    />
                  </div>
                </div>
              </div>
            )}
          </>
        )}
      </main>

      {/* Incoming Connection Approval Sheet */}
      {incomingReq && (
        <div className="modal-overlay">
          <div className="modal-sheet">
            <div className="row" style={{ gap: 8, marginBottom: 10 }}>
              <IconShield />
              <span className="tag tag-accent">Incoming Connection Request</span>
            </div>
            <h2 style={{ fontSize: 16, fontWeight: 600, marginBottom: 6 }}>
              {incomingReq.peer_device_name}
            </h2>
            <p className="subtitle" style={{ marginBottom: 16 }}>
              Device ID: <strong className="mono" style={{ color: "var(--text-primary)" }}>{incomingReq.peer_device_id}</strong>
              <br />
              Source: <span className="mono">{incomingReq.peer_addr}</span>
            </p>
            <div className="row" style={{ justifyContent: "flex-end" }}>
              <button className="btn" onClick={() => respondIncoming(false)}>
                Decline
              </button>
              <button className="btn btn-primary" onClick={() => respondIncoming(true)}>
                Accept Connection
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function SwitchRow({
  label,
  desc,
  checked,
  onChange,
}: {
  label: string;
  desc: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <div className="switch-row">
      <div>
        <div className="switch-label">{label}</div>
        <div className="switch-desc">{desc}</div>
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        className={`switch ${checked ? "on" : ""}`}
        onClick={() => onChange(!checked)}
      />
    </div>
  );
}

function Sparkline({ values, color }: { values: number[]; color: string }) {
  const w = 420;
  const h = 84;
  if (values.length < 2) {
    return (
      <div className="panel-meta" style={{ height: h, display: "flex", alignItems: "center" }}>
        Waiting for active session telemetry...
      </div>
    );
  }
  const max = Math.max(...values, 1);
  const coords = values.map((v, i) => ({
    x: (i / (values.length - 1)) * w,
    y: h - (v / max) * (h - 12) - 6,
  }));
  const line = coords.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(" ");
  const area = `0,${h} ${line} ${w},${h}`;

  return (
    <svg viewBox={`0 0 ${w} ${h}`} style={{ width: "100%", height: h, display: "block" }}>
      <polygon fill={color} fillOpacity="0.12" points={area} />
      <polyline fill="none" stroke={color} strokeWidth="1.8" points={line} />
    </svg>
  );
}
