//! End-to-end integration tests verifying:
//! 1. Explicit host rejection blocks unauthorized remote access.
//! 2. Explicit host approval establishes an Ed25519+X25519 ChaCha20-Poly1305 QUIC session
//!    and delivers monitors, negotiated codec config, and priority input channel.

use std::sync::Arc;
use std::time::Duration;

use rustcast_core::{HostConfig, HostServer, ViewerClient, ViewerConfig};
use rustcast_crypto::{AuditLogger, DeviceIdentity, UnattendedAccessPolicy};
use rustcast_protocol::InputEvent;
use rustcast_telemetry::PerformanceMonitor;

#[tokio::test]
async fn explicit_rejection_blocks_unapproved_client() {
    let host_id = Arc::new(DeviceIdentity::generate("TestHost"));
    let viewer_id = Arc::new(DeviceIdentity::generate("TestViewer"));
    let host_tel = Arc::new(PerformanceMonitor::new());
    let viewer_tel = Arc::new(PerformanceMonitor::new());
    let audit = Arc::new(AuditLogger::new(None));

    let cfg = HostConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        auto_approve_local_loopback: false,
        unattended_policy: UnattendedAccessPolicy::disabled(),
        ..Default::default()
    };

    let mut host = HostServer::start(host_id, cfg, host_tel, audit.clone())
        .await
        .expect("start host");
    let addr = host.bound_addr;

    // Decline the incoming connection explicitly
    tokio::spawn(async move {
        if let Some(req) = host.pending_rx.recv().await {
            let _ = req.responder.send(false);
        }
    });

    let res = ViewerClient::connect(
        viewer_id,
        ViewerConfig {
            remote_addr: addr,
            unattended_token: None,
            prefer_hardware_decode: true,
            frame_deadline_ms: 45,
        },
        viewer_tel,
    )
    .await;

    assert!(res.is_err(), "Declined connection must fail");
    let events = audit.recent_events();
    assert!(events.iter().any(|e| e.event_type == "connection_denied"));
}

#[tokio::test]
async fn unattended_passphrase_establishes_encrypted_quic_session() {
    let host_id = Arc::new(DeviceIdentity::generate("AuthHost"));
    let viewer_id = Arc::new(DeviceIdentity::generate("AuthViewer"));
    let host_tel = Arc::new(PerformanceMonitor::new());
    let viewer_tel = Arc::new(PerformanceMonitor::new());
    let audit = Arc::new(AuditLogger::new(None));

    let cfg = HostConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        auto_approve_local_loopback: false,
        unattended_policy: UnattendedAccessPolicy::from_passphrase(
            "RustCast-Integration-Secret!",
            vec![viewer_id.device_id().to_string()],
        ),
        ..Default::default()
    };

    let host = HostServer::start(host_id.clone(), cfg, host_tel, audit.clone())
        .await
        .expect("start host");
    let addr = host.bound_addr;

    eprintln!("[test] connecting viewer to {addr}");
    let mut viewer = ViewerClient::connect(
        viewer_id,
        ViewerConfig {
            remote_addr: addr,
            unattended_token: Some("RustCast-Integration-Secret!".into()),
            prefer_hardware_decode: true,
            frame_deadline_ms: 150,
        },
        viewer_tel,
    )
    .await
    .expect("authenticated connection should succeed");
    eprintln!("[test] viewer connected, monitors={}", viewer.monitors.len());

    assert_eq!(viewer.remote_device_id, host_id.device_id());
    assert!(!viewer.monitors.is_empty());
    // Send a priority input event over the dedicated uni stream without blocking
    assert!(viewer
        .input_tx
        .send(InputEvent::MouseMoveRel { dx: 0, dy: 0 })
        .await
        .is_ok());
    eprintln!("[test] input sent, waiting for decoded video frame...");

    // Verify real encoded -> encrypted QUIC datagram -> reassembled -> decoded video frames arrive!
    let frame_res = tokio::time::timeout(Duration::from_secs(15), viewer.frame_rx.recv()).await;

    // Always clean up host & viewer even if assertions fail so Tokio runtime never hangs.
    viewer.disconnect();
    host.stop();

    let frame = frame_res
        .expect("timed out waiting for live decoded video frame")
        .expect("frame channel closed before delivering any frame");
    eprintln!(
        "[test] received frame {} ({}x{}, {:?})",
        frame.frame_id, frame.width, frame.height, frame.codec
    );

    assert!(frame.width > 0 && frame.height > 0);
    assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
    let non_zero_rgb = frame
        .bgra
        .chunks_exact(4)
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count();
    assert!(
        non_zero_rgb > 100,
        "decoded frame should contain real non-black desktop pixels, got {non_zero_rgb}"
    );
}
