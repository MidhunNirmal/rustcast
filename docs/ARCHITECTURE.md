# RustCast Architecture & Engineering Decisions

## 1. System Architecture

RustCast uses a strict modular Cargo workspace separating capture, encoding, cryptography, transport, decoding, rendering, input injection, and session orchestration:

```mermaid
flowchart LR
  subgraph Host["RustCast Host"]
    CAP["rustcast-capture\nDXGI / GDI + 64x64 Dirty Diff"]
    ENC["rustcast-codec\nH.265 / H.264 / AV1\nNVENC / QSV / AMF / SW"]
    ADAPT["AdaptiveCodecController\nHysteresis + Cooldown + Hot-Swap"]
    CRYPTO_H["rustcast-crypto\nEd25519 + X25519 + ChaCha20"]
    INJ["rustcast-input\nPriority SendInput / Clipboard / Files"]
  end

  subgraph Net["rustcast-transport & rustcast-server"]
    QUIC["QUIC Datagrams (Video)\nQUIC Stream #0 (Priority Input)\nQUIC Stream #1 (Control/Files)"]
    NAT["RFC 5389 STUN + UDP Hole Punch\n+ Authenticated Relay Fallback"]
  end

  subgraph Viewer["RustCast Viewer (Tauri v2)"]
    REASM["Deadline-Aware FrameReassembler\nDrop Obsolete Frames"]
    DEC["rustcast-codec\nLow-Delay HW/SW Decoder"]
    UI["Tauri v2 + React Canvas\n+ Diagnostics Dashboard"]
  end

  CAP --> ENC --> CRYPTO_H --> QUIC --> REASM --> DEC --> UI
  UI -->|"Input Lane #0"| QUIC --> INJ
  REASM -->|"ReceiverFeedback"| ADAPT --> ENC
  NAT -.-> QUIC
```

## 2. Key Architectural Decisions (ADRs)

### ADR-01: Zero-Copy Fixed 24-Byte Media Header + `bincode` Control Plane
- **Decision**: Real-time video datagrams use a fixed 24-byte big-endian binary header (`RC` magic, version, packet type, codec ID, flags, 16-bit codec `epoch`, `frame_id`, `chunk_index/count`, `capture_timestamp_us`) carried in `bytes::Bytes` slices. Control/input/file/signaling traffic uses compact length-prefixed `bincode`.
- **Rationale**: Eliminates JSON parsing overhead on the hot media path, enables zero-copy packetization into 1200-byte MTU-safe chunks, and stamps every datagram with the host's monotonic capture clock for accurate end-to-end latency attribution.

### ADR-02: Priority Input Lane Separation
- **Decision**: Keyboard and mouse events travel on an independent QUIC bidirectional stream (`Stream #0`), completely decoupled from real-time video datagrams and reliable control/file streams (`Stream #1`).
- **Rationale**: Guarantees that mouse movement and keystrokes NEVER queue behind video frames, keyframe bursts, or bulk file transfers.

### ADR-03: First-Class H.265/HEVC Ultra-Low-Latency Pipeline & Honest Hardware Probing
- **Decision**: `rustcast-codec` never assumes hardware acceleration works; it probes every encoder (`hevc_nvenc`, `h264_nvenc`, `av1_nvenc`, `hevc_qsv`, `h264_qsv`, `hevc_amf`, `h264_amf`, `libx264`, `libx265`, `libsvtav1`) via a real 1-frame live test and caches the verified hardware capability table.
- **H.265 Tuning**:
  - Zero B-frames (`-bf 0`) to eliminate frame-reordering latency.
  - Ultra-low-latency presets (`-preset p1 -tune ull -zerolatency 1 -delay 0` on NVENC; `-preset ultrafast -tune zerolatency` with `bframes=0:rc-lookahead=0` on `libx265`).
  - Repeated parameter sets (`-repeat-headers 1`) so every IDR frame carries VPS/SPS/PPS for instant recovery after packet loss or mid-session codec switches.
  - Tight VBV buffer (~2 frame intervals) for smooth CBR/VBR pacing without burst bloat.

### ADR-04: Zero-Disconnect, Keyframe-Synchronized Codec Hot-Swapping
- **Decision**: `AdaptiveCodecController` requires sustained improvement across `hysteresis_windows` consecutive telemetry windows, enforces a `cooldown_secs` guard, and coordinates transitions via `CodecSwitchCoordinator`:
  1. Detect sustained opportunity or encode/decode latency overrun.
  2. Propose `(target_epoch = epoch + 1, target_codec, bitrate, fps)` via `CodecSwitchPropose`.
  3. Receiver spins up standby decoder BEFORE returning `CodecSwitchAck { decoder_ready: true }`.
  4. Sender initializes standby encoder in parallel while active video continues uninterrupted.
  5. First IDR keyframe from standby encoder is tagged with `epoch + 1` and `CODEC_SWITCH_SYNC`.
  6. Receiver atomically swaps decoder on receiving `epoch + 1`; sender drops old encoder safely.
  7. Any failure or timeout triggers `CodecSwitchAbort` and cleanly retains the previous working codec.

### ADR-05: End-to-End Authenticated Security
- **Decision**: Every device has a persistent Ed25519 identity keypair deriving its human-readable 9-digit Device ID. Sessions perform an Ed25519-signed ephemeral X25519 key exchange, derive directional ChaCha20-Poly1305 AEAD keys via HKDF-SHA256 bound to the handshake transcript, and enforce a 128-packet sliding anti-replay window.
- **Authorization**: Incoming sessions ALWAYS require explicit user approval unless unattended access is explicitly configured with a salted stretched passphrase (`UnattendedAccessPolicy`). All auth decisions are written to an append-only JSONL audit log.

## 3. Platform-Specific Capture & Limitations

| Platform | Primary Backend | Fallback | Notes / Limitations |
|---|---|---|---|
| **Windows** | DXGI Desktop Duplication (`IDXGIOutputDuplication` with hardware `GetFrameDirtyRects`) | Persistent zero-alloc GDI `BitBlt` DIBSection | On Optimus/hybrid laptops or UAC/RDP sessions where DXGI returns `E_ACCESSDENIED`, RustCast automatically falls back to persistent GDI `BitBlt` with 64x64 SIMD-friendly tile dirty detection. Elevated UIPI windows require running the host elevated for `SendInput`. |
| **Linux** | PipeWire (`org.freedesktop.portal.ScreenCast`) / X11 MIT-SHM | Synthetic test pattern | Architecture and trait hooks are implemented in `rustcast-capture::linux_backend`; native runtime testing requires a live X11/Wayland desktop session. |
| **macOS** | ScreenCaptureKit (`SCStream` / IOSurface) | Synthetic test pattern | Architecture and trait hooks are implemented in `rustcast-capture::macos_backend`; requires macOS Screen Recording & Accessibility TCC permissions at runtime. |
