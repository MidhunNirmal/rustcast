# RustCast Measured Benchmark Report

- **Generated**: `2026-12-24T17:21:51.258097+00:00`
- **Platform**: `windows x86_64` (12 logical cores)
- **Codec Engine**: `ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright (c) 2000-2026 the FFmpeg developers`
- **ChaCha20-Poly1305 AEAD Throughput**: `1996.7 Mbps` (1200B media datagrams, encrypt + decrypt)
- **Live Keyframe-Synced Codec Hot-Swap**: `941.0 ms` (zero disconnection)

## 1. Probed Hardware & Software Encoders

| Codec | Encoder | Acceleration | Status | Probe Time (ms) | Notes |
|---|---|---|---|---|---|
| H.265 / HEVC | `hevc_nvenc` | NVIDIA NVENC | Unavailable | 82.7 | [hevc_nvenc @ 000001f726eb7ec0] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0 |
| H.265 / HEVC | `hevc_qsv` | Intel Quick Sync | Available | 1009.3 | Verified 1-frame encode |
| H.265 / HEVC | `hevc_amf` | AMD AMF | Unavailable | 57.0 | [AMF @ 0000025e46673400] DLL amfrt64.dll failed to open |
| H.265 / HEVC | `libx265` | Software (CPU) | Available | 89.1 | Verified 1-frame encode |
| H.264 / AVC | `h264_nvenc` | NVIDIA NVENC | Unavailable | 55.4 | [h264_nvenc @ 000001a9ab9f7280] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0 |
| H.264 / AVC | `h264_qsv` | Intel Quick Sync | Available | 821.5 | Verified 1-frame encode |
| H.264 / AVC | `h264_amf` | AMD AMF | Unavailable | 57.8 | [AMF @ 000001a9fae83980] DLL amfrt64.dll failed to open |
| H.264 / AVC | `libx264` | Software (CPU) | Available | 62.3 | Verified 1-frame encode |
| AV1 | `av1_nvenc` | NVIDIA NVENC | Unavailable | 57.1 | [av1_nvenc @ 000002adb10081c0] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0 |
| AV1 | `av1_qsv` | Intel Quick Sync | Unavailable | 757.5 | [av1_qsv @ 000002288cf7c180] This version of runtime doesn't support AV1 encoding |
| AV1 | `av1_amf` | AMD AMF | Unavailable | 58.0 | [AMF @ 000001def5d7cf80] DLL amfrt64.dll failed to open |
| AV1 | `libsvtav1` | Software (CPU) | Available | 99.4 | Verified 1-frame encode |

## 2. Screen Capture & Dirty-Region Detection

| Backend | Resolution | Avg Capture (ms) | P95 Capture (ms) | Unchanged Diff (ms) | Changed Diff (ms) |
|---|---|---|---|---|---|
| Windows DXGI Desktop Duplication | 1920x1080 | 37.72 | 53.86 | 0.82 | 1.72 |

## 3. H.264 vs H.265/HEVC vs AV1 Codec Benchmark Matrix

| Codec | Encoder | Accel | Res | Cap (ms) | Enc Avg (ms) | Enc P95 (ms) | Dec Avg (ms) | LAN RTT (ms) | Est E2E (ms) | Eff FPS | Bitrate (Mbps) | CPU % | GPU % | RAM (MB) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| H.264 / AVC | `h264_qsv` | Intel Quick Sync | 1920x1080 | 1.44 | 15.86 | 41.66 | 2.50 | 1.0 | **21.30** | 63.0 | 0.51 | 38.8 | 2.0 | 508.1 |
| H.265 / HEVC | `hevc_qsv` | Intel Quick Sync | 1920x1080 | 1.89 | 24.45 | 63.13 | 2.50 | 1.0 | **30.34** | 40.9 | 0.73 | 36.4 | 4.0 | 508.4 |
| H.264 / AVC | `libx264` | Software (CPU) | 1920x1080 | 2.00 | 1.29 | 5.21 | 2.50 | 1.0 | **7.28** | 777.6 | 0.45 | 46.9 | 6.0 | 510.1 |
| H.265 / HEVC | `libx265` | Software (CPU) | 1920x1080 | 1.68 | 19.83 | 51.58 | 2.50 | 1.0 | **25.51** | 50.4 | 4.19 | 62.5 | 6.0 | 509.4 |
| AV1 | `libsvtav1` | Software (CPU) | 1920x1080 | 1.58 | 18.50 | 48.24 | 2.50 | 1.0 | **24.08** | 54.1 | 2.16 | 57.6 | 5.0 | 510.1 |
| H.264 / AVC | `h264_qsv` | Intel Quick Sync | 1280x720 | 0.79 | 16.11 | 42.28 | 2.50 | 1.0 | **20.90** | 62.1 | 0.33 | 33.7 | 5.0 | 241.4 |
| H.265 / HEVC | `hevc_qsv` | Intel Quick Sync | 1280x720 | 0.61 | 15.66 | 41.14 | 2.50 | 1.0 | **20.26** | 63.9 | 0.44 | 35.7 | 3.0 | 242.4 |
| H.264 / AVC | `libx264` | Software (CPU) | 1280x720 | 0.64 | 1.42 | 3.24 | 2.50 | 1.0 | **6.06** | 704.0 | 0.22 | 36.4 | 4.0 | 243.7 |
| H.265 / HEVC | `libx265` | Software (CPU) | 1280x720 | 0.70 | 15.78 | 41.44 | 2.50 | 1.0 | **20.47** | 63.4 | 1.95 | 47.3 | 4.0 | 242.8 |
| AV1 | `libsvtav1` | Software (CPU) | 1280x720 | 0.80 | 15.67 | 40.83 | 2.50 | 1.0 | **20.46** | 63.8 | 1.55 | 42.9 | 6.0 | 242.0 |

## 4. Network Impairment & Congestion Simulation

| Network Profile | Codec | Packets Sent | Dropped | Loss % | Frames Delivered | Avg RTT (ms) | Jitter (ms) | CC Target (Mbps) | Est E2E (ms) |
|---|---|---|---|---|---|---|---|---|---|
| LAN (1 Gbps, 0.5ms) | H.264 / AVC | 75 | 0 | 0.00% | 59/59 | 1.2 | 0.1 | 9.55 | 21.39 |
| LAN (1 Gbps, 0.5ms) | H.265 / HEVC | 112 | 0 | 0.00% | 59/59 | 1.2 | 0.1 | 9.55 | 30.45 |
| LAN (1 Gbps, 0.5ms) | AV1 | 251 | 0 | 0.00% | 59/59 | 1.2 | 0.1 | 9.55 | 24.20 |
| High-Speed Internet (50 Mbps, 12ms) | H.264 / AVC | 75 | 0 | 0.00% | 59/59 | 24.9 | 2.0 | 9.55 | 33.25 |
| High-Speed Internet (50 Mbps, 12ms) | H.265 / HEVC | 112 | 0 | 0.00% | 59/59 | 25.7 | 2.0 | 9.55 | 42.70 |
| High-Speed Internet (50 Mbps, 12ms) | AV1 | 251 | 1 | 0.40% | 58/59 | 26.1 | 2.0 | 9.21 | 36.62 |
| High-Latency WAN (20 Mbps, 60ms) | H.264 / AVC | 75 | 1 | 1.33% | 58/59 | 122.1 | 8.0 | 1.97 | 81.84 |
| High-Latency WAN (20 Mbps, 60ms) | H.265 / HEVC | 112 | 1 | 0.89% | 58/59 | 127.0 | 8.0 | 1.00 | 93.33 |
| High-Latency WAN (20 Mbps, 60ms) | AV1 | 251 | 1 | 0.40% | 58/59 | 128.9 | 8.0 | 1.00 | 88.01 |
| Packet-Loss Wi-Fi (15 Mbps, 2.5% loss) | H.264 / AVC | 75 | 1 | 1.33% | 58/59 | 38.8 | 6.0 | 2.57 | 40.21 |
| Packet-Loss Wi-Fi (15 Mbps, 2.5% loss) | H.265 / HEVC | 112 | 1 | 0.89% | 58/59 | 41.4 | 6.0 | 3.38 | 50.56 |
| Packet-Loss Wi-Fi (15 Mbps, 2.5% loss) | AV1 | 251 | 2 | 0.80% | 57/59 | 43.1 | 6.0 | 1.00 | 45.12 |
| Congested Link (3.5 Mbps, 35ms, 1.5% loss) | H.264 / AVC | 75 | 1 | 1.33% | 58/59 | 77.8 | 12.0 | 1.00 | 59.72 |
| Congested Link (3.5 Mbps, 35ms, 1.5% loss) | H.265 / HEVC | 112 | 1 | 0.89% | 58/59 | 82.7 | 12.0 | 1.00 | 71.22 |
| Congested Link (3.5 Mbps, 35ms, 1.5% loss) | AV1 | 251 | 2 | 0.80% | 57/59 | 86.6 | 12.0 | 1.00 | 66.86 |

## Reproduce Locally

```bash
cargo run --release -p rustcast-bench -- --frames 60
```
