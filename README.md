# RustCast

RustCast is a fast, open-source remote desktop application written in Rust, Tokio, and Tauri. It lets you view and control another computer over Wi-Fi or the internet with low latency, adaptive video streaming, and end-to-end encryption.

## What RustCast Does

- Streams a remote screen in real time using H.264, H.265 (HEVC), or AV1.
- Checks your machine for real hardware encoders (NVIDIA NVENC, Intel Quick Sync, AMD AMF, VA-API, VideoToolbox) and falls back to software encoding when hardware is not available.
- Switches video codecs and bitrates automatically when network or hardware conditions change, without dropping the session.
- Sends mouse movement, clicks, dragging, scrolling, and keyboard input on a dedicated high-priority stream so input does not wait behind video frames.
- Automatically discovers other laptops running RustCast on the same Wi-Fi network and lets you connect with one click or a 9-digit Device ID.
- Encrypts every connection end to end using Ed25519 device identities, X25519 key exchange, and ChaCha20-Poly1305 with replay protection.
- Requires explicit user approval before allowing remote control, with optional passphrase-based unattended access.
- Includes a self-hostable signaling, STUN, and relay server for connecting across different networks.
- Includes a repeatable benchmarking tool to measure capture latency, encode/decode time, bitrate, FPS, CPU/GPU usage, and network behavior.

## Project Layout

```text
RustCast/
|-- crates/
|   |-- rustcast-protocol/    Binary media framing and control messages
|   |-- rustcast-crypto/      Device IDs, key exchange, AEAD encryption, auth, and audit logs
|   |-- rustcast-capture/     Screen capture (DXGI Desktop Duplication, GDI fallback, dirty-region diff)
|   |-- rustcast-codec/       Hardware probing, H.264/H.265/AV1 pipelines, adaptive codec controller
|   |-- rustcast-transport/   QUIC/UDP transport, congestion control, STUN, Wi-Fi discovery, signaling client
|   |-- rustcast-input/       Native mouse/keyboard injection, clipboard sync, SHA-256 file transfer
|   |-- rustcast-telemetry/   End-to-end latency breakdown and system usage metrics
|   |-- rustcast-core/        Host and viewer session orchestration
|   |-- rustcast-server/      Self-hosted signaling, STUN, and relay server
|   |-- rustcast-bench/       Benchmarking suite for codecs and network profiles
|-- apps/
|   |-- rustcast-desktop/     Tauri v2 desktop app (Rust backend + React/TypeScript UI)
|-- patches/
|   |-- webview2-com-sys/     Embedded WebView2Loader support for standalone Windows GNU builds
|-- docs/
    |-- ARCHITECTURE.md       System architecture and design notes
    |-- BENCHMARKS.md         Measured benchmark results
    |-- DEPLOYMENT.md         Self-hosting and security setup guide
```

## Requirements

- Rust 1.80 or newer
- Node.js 20 or newer (for building the desktop UI)
- FFmpeg available on `PATH` (for video encoding and decoding)
- Windows 10/11 (primary tested target; Linux and macOS backend layers are structured in `rustcast-capture` and `rustcast-input`)

On Windows, FFmpeg can be installed with:

```powershell
winget install Gyan.FFmpeg
```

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

The built Windows executable is written to:

```text
target/release/rustcast-desktop.exe
```

4. Build the optional signaling/relay server and benchmark suite:

```powershell
cargo build --release -p rustcast-server -p rustcast-bench
```

## How to Connect Two Laptops

### Same Wi-Fi Network

1. Copy `target/release/rustcast-desktop.exe` to both laptops (make sure FFmpeg is installed on both).
2. Open `rustcast-desktop.exe` on both laptops. Allow access if Windows Firewall prompts you.
3. On Laptop A, wait a few seconds and Laptop B will appear under **Nearby Laptops on Same Wi-Fi**.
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

## Running Benchmarks

To reproduce the codec and network benchmarks locally and refresh `docs/BENCHMARKS.md`:

```powershell
cargo run --release -p rustcast-bench -- --frames 60
```

## Fixes Applied and Known Fixes Needed

### Fixes Already Completed

- **Embedded UI in standalone release builds**: Enabled Tauri `custom-protocol` by default so `rustcast-desktop.exe` loads the bundled frontend directly instead of trying to reach `localhost:1420`.
- **Removed external `WebView2Loader.dll` dependency on Windows GNU builds**: Patched `webview2-com-sys` to embed `WebView2Loader.dll` inside the executable and load it automatically at runtime, preventing missing-DLL errors when copying the `.exe` to another folder or PC.
- **Fixed black screen during live video streaming**:
  - Updated FFmpeg decoder flags for FFmpeg 9 compatibility (replaced removed `-vsync 0` with `-fps_mode passthrough` and removed flags that blocked raw HEVC stream header detection).
  - Sized QUIC video chunks dynamically to stay below the live QUIC datagram MTU limit.
  - Added startup frame priming and static-screen fallback capture so the viewer gets a frame immediately even when nothing is moving on the host screen.
  - Switched desktop canvas IPC frames from uncompressed RGBA to compact JPEG frames to cut UI IPC overhead.
- **Fixed remote mouse and keyboard control**:
  - Separated encryption keys and replay windows across control, media, and priority input streams using HKDF sub-channels.
  - Moved priority input to a dedicated unidirectional QUIC stream so input is never blocked or dropped by video traffic.
  - Added DPI-consistent Windows cursor placement, scroll wheel forwarding, extended keyboard key flags, and full browser-to-Windows virtual key mapping.
- **Added Wi-Fi auto-discovery and 9-digit ID lookup**: Enabled automatic host startup (still requiring explicit approval), UDP LAN beacons, and 9-digit Device ID resolution.

### Fixes Requested / Planned Next

- **Direct GPU-to-GPU zero-copy codec path**: Replace the FFmpeg process pipe with native in-process Media Foundation / NVENC / VPL / AMF bindings to cut capture-to-encode latency further and remove the external FFmpeg runtime dependency.
- **Full internet relay data tunneling in the desktop client**: Wire automatic fallback through `rustcast-server` relay frames when direct UDP hole-punching is blocked by symmetric NAT or strict corporate firewalls.
- **Native Linux and macOS capture and input backends**: Complete runtime testing and native implementations for Linux (PipeWire/X11-SHM, evdev/XTest) and macOS (ScreenCaptureKit, CGEvent).
- **Remote audio streaming**: Connect platform loopback audio capture (WASAPI on Windows) and playback to the existing audio packet protocol.
- **Hardware cursor overlay**: Composite the remote OS cursor shape directly in the viewer so cursor changes (text I-beam, resize arrows, hand pointer) match the host screen.
- **File transfer UI wiring**: Connect the desktop file transfer screen to the live encrypted `FileTransferManager` chunk sender/receiver in active sessions.
- **Installer packages**: Add signed Windows MSI/NSIS installers, macOS DMG, and Linux AppImage/DEB bundles via `tauri bundle`.

## Documentation

- Architecture and design decisions: `docs/ARCHITECTURE.md`
- Measured benchmark results: `docs/BENCHMARKS.md`
- Self-hosting and security guide: `docs/DEPLOYMENT.md`

## License

This project is licensed under the Apache License, Version 2.0. See the [LICENSE](LICENSE) file for the full text.
