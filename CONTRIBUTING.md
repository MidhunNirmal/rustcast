# Contributing to RustCast

Contributions of all sizes are welcome, from bug reports and benchmarks to platform backends and protocol improvements.

## Development Setup

1. Install Rust 1.80+, Node.js 20+, and FFmpeg.
2. Fork and clone the repository.
3. Verify tests pass locally:

```bash
cargo test --workspace --exclude rustcast-desktop
```

4. Verify the desktop frontend builds cleanly:

```bash
cd apps/rustcast-desktop
npm install
npm run build
```

## High-Impact Areas Looking for Contributors

- **Linux Native Capture & Input**: PipeWire (`org.freedesktop.portal.ScreenCast` + DMA-BUF) and X11 MIT-SHM capture in `crates/rustcast-capture/src/linux_backend.rs`, plus `evdev`/`XTest` input injection in `crates/rustcast-input`.
- **macOS Native Capture & Input**: ScreenCaptureKit (`SCStream`) capture in `crates/rustcast-capture/src/macos_backend.rs` and `CGEvent` input injection in `crates/rustcast-input`.
- **In-Process Zero-Copy Video Encoders**: Direct NVENC / Intel VPL / AMD AMF / Windows Media Foundation bindings behind the `rustcast-codec` interface to remove external FFmpeg runtime dependencies.
- **Remote Audio Streaming**: WASAPI (Windows), PulseAudio/PipeWire (Linux), and CoreAudio (macOS) capture/playback wired to `ControlMessage::Audio`.
- **Hardware Benchmarks**: Running `cargo run --release -p rustcast-bench -- --frames 60` on different GPUs (NVIDIA RTX 30/40/50, Intel Arc, AMD Radeon, Apple Silicon) and sharing reports.

## Engineering Standards

- Keep modules strictly separated by crate responsibility.
- Do not introduce `unsafe` Rust unless necessary for OS/FFI calls, and document safety invariants clearly.
- Avoid claiming performance improvements without reproducible `rustcast-bench` measurements.
- Keep all tests passing and ensure no credentials, keys, or personal runtime files are committed.

## License

By contributing to RustCast, you agree that your contributions will be licensed under the Apache License, Version 2.0.
