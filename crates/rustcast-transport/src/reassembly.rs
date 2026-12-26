//! Deadline-aware video frame reassembler with packet-loss and RFC 3550 jitter tracking.
//!
//! Obsolete frames whose deadline has expired or that are superseded by a newer completed
//! frame are discarded immediately without stalling the decoder pipeline.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use rustcast_protocol::{MediaDatagram, VideoCodec};

#[derive(Debug, Clone)]
pub struct ReassembledFrame {
    pub codec: VideoCodec,
    pub epoch: u16,
    pub frame_id: u32,
    pub is_keyframe: bool,
    pub is_codec_switch_sync: bool,
    pub capture_timestamp_us: u64,
    pub data: Bytes,
}

struct PartialFrame {
    codec: VideoCodec,
    epoch: u16,
    is_keyframe: bool,
    is_codec_switch_sync: bool,
    capture_timestamp_us: u64,
    chunk_count: u16,
    received_chunks: u16,
    chunks: Vec<Option<Bytes>>,
    first_seen: Instant,
}

pub struct FrameReassembler {
    frame_deadline: Duration,
    current_epoch: u16,
    last_completed_frame_id: u32,
    inflight: BTreeMap<u32, PartialFrame>,
    // Loss & jitter tracking
    received_packets_window: VecDeque<(Instant, bool)>,
    dropped_late_frames: u64,
    last_arrival: Option<Instant>,
    last_transit_delta_ms: Option<f32>,
    jitter_ms: f32,
}

impl FrameReassembler {
    pub fn new(frame_deadline: Duration) -> Self {
        Self {
            frame_deadline,
            current_epoch: 0,
            last_completed_frame_id: 0,
            inflight: BTreeMap::new(),
            received_packets_window: VecDeque::with_capacity(512),
            dropped_late_frames: 0,
            last_arrival: None,
            last_transit_delta_ms: None,
            jitter_ms: 0.0,
        }
    }

    pub fn jitter_ms(&self) -> f32 {
        self.jitter_ms
    }

    pub fn dropped_late_frames(&self) -> u64 {
        self.dropped_late_frames
    }

    pub fn packet_loss_pct(&self) -> f32 {
        if self.received_packets_window.is_empty() {
            return 0.0;
        }
        let lost = self
            .received_packets_window
            .iter()
            .filter(|(_, ok)| !*ok)
            .count();
        (lost as f32 / self.received_packets_window.len() as f32) * 100.0
    }

    /// Push a received media datagram. Returns `Some(ReassembledFrame)` once all chunks arrive.
    pub fn push(&mut self, dgram: MediaDatagram) -> Option<ReassembledFrame> {
        let now = Instant::now();
        self.update_jitter(now);
        self.record_packet_outcome(now, true);
        self.evict_expired(now);

        let h = dgram.header;

        // Handle codec epoch transition atomically.
        if h.epoch > self.current_epoch {
            self.current_epoch = h.epoch;
            self.inflight.clear();
            self.last_completed_frame_id = 0;
        } else if h.epoch < self.current_epoch {
            // Stale packet from previous codec epoch — drop silently.
            return None;
        }

        // Discard chunks belonging to already-rendered or superseded frames.
        if h.frame_id <= self.last_completed_frame_id && !h.is_keyframe() {
            return None;
        }
        if h.chunk_count == 0 || h.chunk_index >= h.chunk_count {
            return None;
        }

        let entry = self.inflight.entry(h.frame_id).or_insert_with(|| PartialFrame {
            codec: h.codec,
            epoch: h.epoch,
            is_keyframe: h.is_keyframe(),
            is_codec_switch_sync: h.is_codec_switch_sync(),
            capture_timestamp_us: h.capture_timestamp_us,
            chunk_count: h.chunk_count,
            received_chunks: 0,
            chunks: vec![None; h.chunk_count as usize],
            first_seen: now,
        });

        let idx = h.chunk_index as usize;
        if entry.chunks[idx].is_none() {
            entry.chunks[idx] = Some(dgram.payload);
            entry.received_chunks += 1;
        }

        if entry.received_chunks == entry.chunk_count {
            let completed = self.inflight.remove(&h.frame_id)?;
            let total_len: usize = completed
                .chunks
                .iter()
                .map(|c| c.as_ref().map(|b| b.len()).unwrap_or(0))
                .sum();
            let mut merged = BytesMut::with_capacity(total_len);
            for c in completed.chunks.into_iter().flatten() {
                merged.extend_from_slice(&c);
            }

            // Drop any incomplete older frames immediately — never stall for obsolete frames.
            let stale_ids: Vec<u32> = self
                .inflight
                .keys()
                .copied()
                .filter(|&id| id < h.frame_id)
                .collect();
            for stale_id in stale_ids {
                if let Some(dropped) = self.inflight.remove(&stale_id) {
                    let missing = dropped.chunk_count.saturating_sub(dropped.received_chunks);
                    for _ in 0..missing {
                        self.record_packet_outcome(now, false);
                    }
                    self.dropped_late_frames += 1;
                }
            }

            self.last_completed_frame_id = h.frame_id;
            return Some(ReassembledFrame {
                codec: completed.codec,
                epoch: completed.epoch,
                frame_id: h.frame_id,
                is_keyframe: completed.is_keyframe,
                is_codec_switch_sync: completed.is_codec_switch_sync,
                capture_timestamp_us: completed.capture_timestamp_us,
                data: merged.freeze(),
            });
        }

        None
    }

    fn evict_expired(&mut self, now: Instant) {
        let deadline = self.frame_deadline;
        let expired: Vec<u32> = self
            .inflight
            .iter()
            .filter(|(_, f)| now.duration_since(f.first_seen) > deadline)
            .map(|(&id, _)| id)
            .collect();
        for id in expired {
            if let Some(dropped) = self.inflight.remove(&id) {
                let missing = dropped.chunk_count.saturating_sub(dropped.received_chunks);
                for _ in 0..missing {
                    self.record_packet_outcome(now, false);
                }
                self.dropped_late_frames += 1;
            }
        }
    }

    fn record_packet_outcome(&mut self, now: Instant, received: bool) {
        self.received_packets_window.push_back((now, received));
        let cutoff = now - Duration::from_secs(3);
        while self
            .received_packets_window
            .front()
            .is_some_and(|(t, _)| *t < cutoff)
        {
            self.received_packets_window.pop_front();
        }
    }

    fn update_jitter(&mut self, now: Instant) {
        if let Some(prev) = self.last_arrival {
            let delta = now.duration_since(prev).as_secs_f32() * 1000.0;
            if let Some(prev_delta) = self.last_transit_delta_ms {
                let d = (delta - prev_delta).abs();
                // RFC 3550 exponential smoothing: J = J + (|D| - J) / 16
                self.jitter_ms += (d - self.jitter_ms) / 16.0;
            }
            self.last_transit_delta_ms = Some(delta);
        }
        self.last_arrival = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcast_protocol::packetize_video_frame;

    #[test]
    fn reassembles_out_of_order_chunks_and_drops_obsolete_frames() {
        let mut r = FrameReassembler::new(Duration::from_millis(50));
        let frame1 = Bytes::from(vec![1u8; 2500]);
        let frame2 = Bytes::from(vec![2u8; 2500]);

        let p1 = packetize_video_frame(VideoCodec::H265, 1, 1, 1000, true, false, &frame1, 1200);
        let p2 = packetize_video_frame(VideoCodec::H265, 1, 2, 2000, false, false, &frame2, 1200);

        // Frame 1 misses chunk 1
        assert!(r.push(p1[0].clone()).is_none());
        assert!(r.push(p1[2].clone()).is_none());

        // Frame 2 arrives out of order and completes -> Frame 1 must be evicted immediately
        assert!(r.push(p2[2].clone()).is_none());
        assert!(r.push(p2[0].clone()).is_none());
        let completed = r.push(p2[1].clone()).expect("Frame 2 should complete");
        assert_eq!(completed.frame_id, 2);
        assert_eq!(completed.data, frame2);
        assert_eq!(r.dropped_late_frames(), 1);
    }
}
