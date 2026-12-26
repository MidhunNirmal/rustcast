# RustCast Installation & Deployment Guide

## 1. Prerequisites

- **Rust**: 1.80+ (`rustup`, `cargo`)
- **Node.js**: 20+ & `npm` (for building the Tauri v2 desktop frontend)
- **FFmpeg** (with hardware encoders enabled such as `nvenc`, `qsv`, `amf`, `libx264`, `libx265`, `libsvtav1`, `libdav1d`) available on `PATH`.
- **Platform GPU drivers**:
  - NVIDIA: GeForce / Quadro driver supporting NVENC/NVDEC (GTX 10-series+ for H.265, RTX 40-series+ for AV1 HW).
  - Intel: Graphics driver supporting Intel Quick Sync Video (VPL/QSV).
  - AMD: Adrenalin driver supporting AMF.

## 2. Building from Source

```bash
# 1. Run the full Rust unit & integration test suite
cargo test --workspace --exclude rustcast-desktop

# 2. Build optimized release binaries (server + benchmark suite)
cargo build --release -p rustcast-server -p rustcast-bench

# 3. Build the Tauri v2 desktop UI frontend & binary
cd apps/rustcast-desktop
npm install
npm run build
cd ../..
cargo build --release -p rustcast-desktop
```

## 3. Running the Self-Hosted Signaling, STUN & Relay Server

`rustcast-server` bundles device rendezvous, NAT hole-punch coordination, an authenticated relay fallback, and a built-in RFC 5389 STUN responder into a single zero-dependency Rust binary:

```bash
cargo run --release -p rustcast-server -- \
  --signal-addr 0.0.0.0:21115 \
  --stun-addr 0.0.0.0:3478
```

### Firewall Ports

| Port | Protocol | Purpose |
|---|---|---|
| `21115` | TCP | Signaling, device discovery, NAT punch coordination, relay fallback |
| `3478` | UDP | Built-in RFC 5389 STUN reflexive address discovery |
| `21118` | UDP | Direct P2P QUIC remote desktop host listener (configurable in Settings) |

### Systemd Service Example (Linux VPS)

```ini
[Unit]
Description=RustCast Signaling, STUN & Relay Server
After=network-online.target

[Service]
ExecStart=/usr/local/bin/rustcast-server --signal-addr 0.0.0.0:21115 --stun-addr 0.0.0.0:3478
Restart=always
RestartSec=2
User=rustcast
NoNewPrivileges=true
ProtectSystem=strict

[Install]
WantedBy=multi-user.target
```

## 4. Security Hardening Checklist

1. **Never expose unattended access with weak passwords**: Use at least 12+ character passphrases; RustCast hashes unattended credentials using a per-host 16-byte OS CSPRNG salt and 50,000-round key stretching with constant-time verification.
2. **Explicit Host Approval**: By default, unattended access is disabled and every incoming session triggers an interactive approval prompt showing the remote Ed25519-authenticated Device ID.
3. **Audit Logs**: All connection requests, approvals, denials, rate limits, and session terminations are logged to `%APPDATA%/RustCast/audit.jsonl` (Windows) or `~/.config/RustCast/audit.jsonl` (Linux/macOS).
4. **Rate Limiting**: Both `HostServer` and `rustcast-server` enforce per-IP token-bucket rate limiting against brute-force and connection floods.
