//! Deterministic network condition simulator for reproducible codec & transport benchmarking.
//!
//! Simulates LAN, high-speed internet, high-latency WAN, packet loss, and congested links
//! with exact serialization delay, propagation RTT, jitter, and stochastic packet drops.

use std::time::Duration;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rustcast_protocol::MediaDatagram;

#[derive(Debug, Clone)]
pub struct NetworkProfile {
    pub name: String,
    pub one_way_latency_ms: f32,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub bandwidth_kbps: u32,
}

impl NetworkProfile {
    pub fn lan() -> Self {
        Self {
            name: "LAN (1 Gbps, 0.5ms)".into(),
            one_way_latency_ms: 0.5,
            jitter_ms: 0.1,
            packet_loss_pct: 0.0,
            bandwidth_kbps: 100_000,
        }
    }

    pub fn high_speed_internet() -> Self {
        Self {
            name: "High-Speed Internet (50 Mbps, 12ms)".into(),
            one_way_latency_ms: 12.0,
            jitter_ms: 2.0,
            packet_loss_pct: 0.1,
            bandwidth_kbps: 50_000,
        }
    }

    pub fn high_latency_wan() -> Self {
        Self {
            name: "High-Latency WAN (20 Mbps, 60ms)".into(),
            one_way_latency_ms: 60.0,
            jitter_ms: 8.0,
            packet_loss_pct: 0.5,
            bandwidth_kbps: 20_000,
        }
    }

    pub fn lossy_wifi() -> Self {
        Self {
            name: "Packet-Loss Wi-Fi (15 Mbps, 2.5% loss)".into(),
            one_way_latency_ms: 18.0,
            jitter_ms: 6.0,
            packet_loss_pct: 2.5,
            bandwidth_kbps: 15_000,
        }
    }

    pub fn congested_link() -> Self {
        Self {
            name: "Congested Link (3.5 Mbps, 35ms, 1.5% loss)".into(),
            one_way_latency_ms: 35.0,
            jitter_ms: 12.0,
            packet_loss_pct: 1.5,
            bandwidth_kbps: 3_500,
        }
    }
}

pub struct SimulatedNetwork {
    profile: NetworkProfile,
    rng: StdRng,
    pub packets_sent: u64,
    pub packets_dropped: u64,
    pub bytes_sent: u64,
}

impl SimulatedNetwork {
    pub fn new(profile: NetworkProfile, seed: u64) -> Self {
        Self {
            profile,
            rng: StdRng::seed_from_u64(seed),
            packets_sent: 0,
            packets_dropped: 0,
            bytes_sent: 0,
        }
    }

    pub fn profile(&self) -> &NetworkProfile {
        &self.profile
    }

    /// Transmit a datagram through the simulated link; returns `Some((dgram, simulated_delay))`
    /// or `None` if dropped by packet loss.
    pub fn transmit(&mut self, dgram: MediaDatagram) -> Option<(MediaDatagram, Duration)> {
        self.packets_sent += 1;
        let wire_bytes = (dgram.payload.len() + 24 + 28) as u64; // Media header + IP/UDP
        self.bytes_sent += wire_bytes;

        if self.profile.packet_loss_pct > 0.0 {
            let roll: f32 = self.rng.gen_range(0.0..100.0);
            if roll < self.profile.packet_loss_pct {
                self.packets_dropped += 1;
                return None;
            }
        }

        let serialization_ms =
            (wire_bytes as f32 * 8.0) / (self.profile.bandwidth_kbps.max(100) as f32);
        let jitter = if self.profile.jitter_ms > 0.0 {
            self.rng.gen_range(-self.profile.jitter_ms..=self.profile.jitter_ms)
        } else {
            0.0
        };
        let delay_ms = (self.profile.one_way_latency_ms + serialization_ms + jitter).max(0.1);
        Some((dgram, Duration::from_secs_f32(delay_ms / 1000.0)))
    }
}
