# RustCast

[![CI](https://github.com/MidhunNirmal/rustcast/actions/workflows/ci.yml/badge.svg)](https://github.com/MidhunNirmal/rustcast/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

RustCast is a fast, open-source remote desktop application written in Rust, Tokio, and Tauri. It lets you view and control another computer over Wi-Fi or the internet with low latency, adaptive video streaming, and end-to-end encryption.

Pre-built binaries are published on the [GitHub Releases](https://github.com/MidhunNirmal/rustcast/releases) page whenever a release tag is pushed.

## What RustCast Does

- Streams a remote screen in real time using H.264, H.265 (HEVC), or AV1.
- Probes your system for real hardware encoders (NVIDIA NVENC, Intel Quick Sync, AMD AMF, VA-API, VideoToolbox) and falls back to software encoding when hardware is unavailable.
- Switches video codecs and bitrates automatically when network or hardware conditions change, synchronized on keyframes without dropping the session.
- Composites the real Windows OS hardware cursor (arrow, text I-beam, resize arrows, hand pointer) directly into captured frames.
- Sends mouse movement, clicks, dragging, scrolling, and keyboard input on a dedicated high-priority unidirectional QUIC stream with isolated encryption keys so input never waits behind video frames.
- Automatically discovers other laptops running RustCast on the same Wi-Fi network for one-click connection or 9-digit Device ID lookup.
- Encrypts every connection end to end using Ed25519 device identities, X25519 key exchange, HKDF-SHA256 sub-channel keys, and ChaCha20-Poly1305 with a 128-packet anti-replay window.
- Requires explicit user approval before allowing remote control, with optional passphrase-based unattended access and JSONL audit logging.
- Includes a self-hostable signaling, STUN, and authenticated relay server for connecting across different networks.
- Includes a repeatable benchmarking suite measuring capture, encode, decode, network RTT, FPS, bitrate, CPU/GPU usage, and AEAD encryption throughput.

## Measured Benchmarks (Summary)

Measured with `cargo run --release -p rustcast-bench -- --frames 60` on Intel Core i7-10750H (Intel UHD Quick Sync + NVIDIA GTX 1660 Ti, Windows 11, FFmpeg 9.0.2). Full tables and network simulation results are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

| Workload | Encoder | Acceleration | Steady-State Encode (ms) | Est. LAN E2E (ms) | Effective FPS | CPU % |
|---|---|---|---|---|---|---|
| 1080p60 H.264 | `libx264` | Software (CPU) | 1.29 ms | 7.28 ms | 777.6 | 46.9% |
| 1080p60 H.264 | `h264_qsv` | Intel Quick Sync | 15.86 ms | 21.30 ms | 63.0 | 38.8% |
| 1080p60 H.265 | `hevc_qsv` | Intel Quick Sync | 24.45 ms | 30.34 ms | 40.9 | 36.4% |
| 1080p60 H.265 | `libx265` | Software (CPU) | 19.83 ms | 25.51 ms | 50.4 | 62.5% |
| 1080p60 AV1 | `libsvtav1` | Software (CPU) | 18.50 ms | 24.08 ms | 54.1 | 57.6% |
| 720p60 H.265 | `hevc_qsv` | Intel Quick Sync | 15.66 ms | 20.26 ms | 63.9 | 35.7% |
| 720p60 AV1 | `libsvtav1` | Software (CPU) | 15.67 ms | 20.46 ms | 63.8 | 42.9% |

Additional measured highlights:

- **ChaCha20-Poly1305 AEAD throughput**: 1,996.7 Mbps (encrypt + decrypt on 1200-byte media datagrams).
- **1080p dirty-region check**: 0.82 ms when unchanged (skips encoding completely), 1.72 ms when changed.
- **Zero-disconnect H.264 to H.265 keyframe-synced hot-swap**: 941.0 ms including standby encoder initialization.

## Project Layout

```text
RustCast/
|-- crates/
|   |-- rustcast-protocol/    Binary media framing and control messages
|   |-- rustcast-crypto/      Device IDs, key exchange, AEAD encryption, auth, and audit logs
|   |-- rustcast-capture/     Screen capture (DXGI Desktop Duplication, GDI fallback, OS cursor, dirty diff)
|   |-- rustcast-codec/       Hardware probing, portable FFmpeg discovery, H.264/H.265/AV1, adaptive controller
|   |-- rustcast-transport/   QUIC/UDP transport, congestion control, STUN, Wi-Fi discovery, relay tunnel
|   |-- rustcast-input/       Native mouse/keyboard injection, clipboard sync, SHA-256 file transfer
|   |-- rustcast-telemetry/   End-to-end latency breakdown and system usage metrics
|   |-- rustcast-core/        Host and viewer session orchestration
|   |-- rustcast-server/      Self-hosted signaling, STUN, and relay server
|   |-- rustcast-bench/       Benchmarking suite for codecs and network profiles
|-- apps/
|   |-- rustcast-desktop/     Tauri v2 desktop app (Rust backend + React/TypeScript UI)
|-- patches/
|   |-- webview2-com-sys/     Embedded WebView2Loader support for standalone Windows GNU builds
|-- .github/workflows/        CI and automated Release workflows
|-- docs/
    |-- ARCHITECTURE.md       System architecture and design notes
    |-- BENCHMARKS.md         Measured benchmark results
    |-- DEPLOYMENT.md         Self-hosting and security setup guide
```

## Requirements

- Rust 1.80 or newer
- Node.js 20 or newer (for building the desktop UI)
- FFmpeg (auto-detected from the app folder, WinGet, Scoop, Chocolatey, or `PATH`; Windows users can also click **Install FFmpeg (1-Click)** directly inside the app)
- Windows 10/11 (primary tested target; Linux and macOS backend layers are structured in `rustcast-capture` and `rustcast-input`)

## Building from Source

1. Run the Rust tests:

```powershell
cargo test --workspace --exclude rustcast-desktop
```

2. Build the desktop UI frontend:

```powershell
cd apps/rustcast-desktop
npm install
npm run build
cd ../..
```

3. Build the standalone desktop executable:

```powershell
cargo build --release -p rustcast-desktop
```

The built Windows executable is written to `target/release/rustcast-desktop.exe`.

4. Build the optional signaling/relay server and benchmark suite:

```powershell
cargo build --release -p rustcast-server -p rustcast-bench
```

## How to Connect Two Laptops

### Same Wi-Fi Network

1. Copy `rustcast-desktop.exe` to both laptops (or download it from GitHub Releases).
2. Open `rustcast-desktop.exe` on both laptops. Allow access if Windows Firewall prompts you. If FFmpeg is not installed yet, click **Install FFmpeg (1-Click)** on the dashboard.
3. On Laptop A, Laptop B will appear automatically under **Nearby Laptops on Same Wi-Fi**.
4. Click **Connect & Control** (or enter Laptop B's 9-digit Device ID in **Remote Desk**).
5. On Laptop B, click **Allow Remote Control** on the incoming request popup.

Note: To control Administrator windows on a Windows host, run `rustcast-desktop.exe` as Administrator on the host laptop.

### Different Networks (Over the Internet)

1. Run `rustcast-server` on a machine with a public IP (ports `21115/TCP` and `3478/UDP`):

```powershell
cargo run --release -p rustcast-server -- --signal-addr 0.0.0.0:21115 --stun-addr 0.0.0.0:3478
```

2. In the RustCast desktop app, open **Settings -> Internet Signaling Server** and enter `<server-host>:21115`.
3. Connect using the remote laptop's 9-digit Device ID.

Alternatively, you can connect both laptops over Tailscale or ZeroTier and connect directly using the host's virtual IP address.

## Fixes Applied and Planned Next

### Fixes Completed

- **Embedded UI in standalone release builds**: Enabled Tauri `custom-protocol` by default so `rustcast-desktop.exe` loads the bundled frontend directly instead of trying to reach `localhost:1420`.
- **Removed external `WebView2Loader.dll` dependency on Windows GNU builds**: Patched `webview2-com-sys` to embed `WebView2Loader.dll` inside the executable and load it automatically at runtime.
- **Fixed black screen during live video streaming**: Updated FFmpeg 9 decoder flags (`-fps_mode passthrough`), sized QUIC video datagrams dynamically to stay under the live QUIC MTU, added startup frame priming and static-screen capture fallback, and switched UI frame transport to compact JPEG.
- **Fixed remote mouse and keyboard control**: Derived independent HKDF sub-channel keys and replay windows for control, media, and priority input; moved input to a dedicated unidirectional QUIC stream; added DPI-consistent Windows cursor placement, wheel scrolling, extended keyboard key flags, and full browser-to-Windows key mapping.
- **Added real remote OS cursor rendering**: Composited the live Windows hardware cursor shape (`GetCursorInfo` + `DrawIconEx`) directly onto captured frames.
- **Added Wi-Fi auto-discovery and 9-digit Device ID lookup**: Enabled automatic host startup (still requiring explicit approval), UDP LAN beacons, and 9-digit ID resolution.
- **Added portable FFmpeg discovery and one-click installer**: Automatically locates `ffmpeg.exe` next to the app, in WinGet/Scoop/Chocolatey directories, or on `PATH`, with a one-click WinGet installer button in the desktop UI.
- **Added authenticated internet relay tunnel client**: Implemented `RelayTunnel` in `rustcast-transport` with end-to-end encrypted frame forwarding through `rustcast-server`.

### Planned Next (Contributions Welcome)

- **Direct in-process GPU encoders**: Replace the FFmpeg process pipe with native NVENC / Intel VPL / AMD AMF / Windows Media Foundation bindings to reduce capture-to-encode latency further and remove the external FFmpeg requirement completely.
- **Automatic desktop failover into `RelayTunnel`**: Wire automatic fallback from direct QUIC into `RelayTunnel` inside `HostServer` and `ViewerClient` when symmetric NAT blocks UDP.
- **Native Linux and macOS backends**: Complete runtime implementations for Linux (PipeWire/X11-SHM, evdev/XTest) and macOS (ScreenCaptureKit, CGEvent).
- **Remote audio streaming**: Connect platform loopback audio capture (WASAPI on Windows) and playback to the existing audio packet protocol.
- **File transfer UI wiring**: Connect the desktop file transfer screen to live encrypted `FileTransferManager` chunk streaming.

See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines on picking up any of these items.

## Documentation

- Architecture and design decisions: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Measured benchmark results: [docs/BENCHMARKS.md](docs/BENCHMARKS.md)
- Self-hosting and security guide: [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)

## License

This project is licensed under the Apache License, Version 2.0. See the [LICENSE](LICENSE) file for the full text.
