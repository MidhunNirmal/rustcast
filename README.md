# RustCast — Ultra-Low-Latency Remote Desktop & Screen Streaming

**RustCast** is a production-grade, modular remote desktop application written in **Rust**, **Tokio**, and **Tauri v2**, engineered for ultra-low end-to-end latency, high frame rates, first-class **H.265/HEVC** hardware streaming, intelligent adaptive codec switching (**H.264 / H.265 / AV1**), and zero-trust end-to-end encryption.

## Key Capabilities

- **First-Class Multi-Codec Video Engine (`rustcast-codec`)**:
  - Live hardware capability probing (`hevc_nvenc`, `h264_nvenc`, `av1_nvenc`, `hevc_qsv`, `h264_qsv`, `hevc_amf`, `h264_amf`, `libx264`, `libx265`, `libsvtav1`) with graceful software fallbacks.
  - Ultra-low-latency H.265/HEVC pipeline: zero B-frames, ULL presets, short GOP, repeated parameter headers, tight VBV rate control, and low-delay decoding (`d3d11va` / `cuvid` / `libdav1d`).
- **Intelligent Adaptive Codec Controller**:
  - 6 streaming modes: `AUTO`, `LOW_LATENCY`, `BALANCED`, `HIGH_QUALITY`, `LOW_BANDWIDTH`, and `MANUAL`.
  - Configurable hysteresis, cooldown windows, and minimum benefit thresholds.
  - Zero-disconnect, keyframe-synchronized 7-step codec renegotiation with automatic rollback on failure.
- **Ultra-Low-Latency Networking (`rustcast-transport` & `rustcast-server`)**:
  - QUIC (`quinn`) with unreliable video datagrams (zero head-of-line blocking), dedicated priority input stream (`Stream #0`), reliable control/file stream (`Stream #1`), and `TCP_NODELAY` fallback.
  - Deadline-aware frame reassembly that drops obsolete frames immediately without stalling.
  - GCC-inspired delay-gradient + packet-loss congestion controller.
  - RFC 5389 STUN client & server, UDP NAT hole punching, and self-hostable signaling/relay server.
- **Optimized Screen Capture (`rustcast-capture`)**:
  - Windows DXGI Desktop Duplication with hardware `GetFrameDirtyRects` + persistent zero-allocation GDI `BitBlt` fallback.
  - SIMD-friendly 64x64 tile dirty-region detector that skips encoding entirely when the desktop is unchanged.
  - Multi-monitor enumeration and live monitor switching.
- **Strong Security (`rustcast-crypto`)**:
  - Ed25519 device identity + signed ephemeral X25519 handshake + HKDF-SHA256 + ChaCha20-Poly1305 AEAD.
  - 128-packet sliding-window anti-replay protection.
  - Mandatory explicit user confirmation, optional salted unattended access, per-IP rate limiting, and append-only JSONL audit logs.
- **Modern Desktop UI (`apps/rustcast-desktop`)**:
  - Tauri v2 + React/TypeScript application featuring Home Dashboard, Connect, Saved/Recent Devices, Live Interactive Screen Viewer, SHA-256 Verified File Transfer, Basic & Advanced Settings, and Live End-to-End Latency Diagnostics.
- **Repeatable Benchmarking Suite (`rustcast-bench`)**:
  - Benchmarks real capture, ChaCha20-Poly1305 AEAD throughput, H.264 vs H.265 vs AV1 (HW & SW), network impairment profiles (LAN, WAN, Loss, Congestion), and live codec hot-swapping.

## Workspace Layout

```text
RustCast/
├── crates/
│   ├── rustcast-protocol/    # 24-byte media header, packetizer & bincode control protocol
│   ├── rustcast-crypto/      # Ed25519, X25519, ChaCha20-Poly1305, replay window, auth & audit
│   ├── rustcast-telemetry/   # End-to-end latency breakdown, CPU/GPU/RAM & diagnostics
│   ├── rustcast-capture/     # DXGI Desktop Duplication, GDI fallback, multi-monitor & dirty diff
│   ├── rustcast-codec/       # Live HW probe, H.264/H.265/AV1 pipelines & AdaptiveCodecController
│   ├── rustcast-transport/   # QUIC datagrams, STUN/P2P punch, congestion control & net simulator
│   ├── rustcast-input/       # Native SendInput, clipboard sync & SHA-256 chunked file transfer
│   ├── rustcast-core/        # HostServer & ViewerClient session orchestrators
│   ├── rustcast-server/      # Self-hostable signaling, STUN & relay server binary
│   └── rustcast-bench/       # Repeatable multi-codec & network benchmarking suite
├── apps/
│   └── rustcast-desktop/     # Tauri v2 desktop application (Rust + React/TypeScript)
└── docs/
    ├── ARCHITECTURE.md       # System design, diagrams, ADRs & platform limitations
    ├── BENCHMARKS.md         # Measured reproducible benchmark results
    └── DEPLOYMENT.md         # Build, self-hosting & security hardening guide
```

## Quick Start

```bash
# Run unit & integration tests
cargo test --workspace --exclude rustcast-desktop

# Run the repeatable benchmark suite (updates docs/BENCHMARKS.md & benchmark-results.json)
cargo run --release -p rustcast-bench -- --frames 45

# Start self-hosted signaling + STUN + relay server
cargo run --release -p rustcast-server

# Run the Tauri v2 desktop application
cd apps/rustcast-desktop && npm install && npm run build
cargo run -p rustcast-desktop
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md), and [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for details.
