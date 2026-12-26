//! Real-time access-unit (frame) parser for Annex-B H.264/H.265 bitstreams and IVF AV1 streams.
//!
//! Splits a continuous elementary bitstream into discrete, decodable video frames
//! and accurately classifies IDR keyframes for safe codec switching & packet loss recovery.

use bytes::Bytes;
use rustcast_protocol::VideoCodec;

/// Parsed single encoded access unit (one complete video frame).
#[derive(Debug, Clone)]
pub struct AccessUnit {
    pub data: Bytes,
    pub is_keyframe: bool,
}

/// Inspect H.264 Annex-B buffer to determine if it contains an IDR slice (NAL type 5).
pub fn is_h264_keyframe(data: &[u8]) -> bool {
    for nal in iter_annexb_nals(data) {
        if let Some(&first) = nal.first() {
            let nal_type = first & 0x1F;
            if nal_type == 5 {
                return true;
            }
        }
    }
    false
}

/// Inspect H.265/HEVC Annex-B buffer to determine if it contains an IRAP/IDR/CRA frame
/// (NAL types 16..=21, specifically IDR_W_RADL=19, IDR_N_LP=20, CRA=21).
pub fn is_h265_keyframe(data: &[u8]) -> bool {
    for nal in iter_annexb_nals(data) {
        if let Some(&first) = nal.first() {
            let nal_type = (first >> 1) & 0x3F;
            if (16..=21).contains(&nal_type) {
                return true;
            }
        }
    }
    false
}

/// Check if an AV1 OBU frame is a keyframe (sequence header OBU type 1 or key frame header).
pub fn is_av1_keyframe(data: &[u8]) -> bool {
    // Sequence header OBU (obu_type == 1) precedes every random-access AV1 keyframe.
    let mut i = 0;
    while i < data.len() {
        let header = data[i];
        let obu_type = (header >> 3) & 0x0F;
        let has_ext = (header & 0x04) != 0;
        let has_size = (header & 0x02) != 0;
        if obu_type == 1 {
            return true;
        }
        i += 1 + usize::from(has_ext);
        if !has_size {
            break;
        }
        // Decode LEB128 OBU size
        let mut size = 0usize;
        let mut shift = 0u32;
        while i < data.len() {
            let b = data[i];
            i += 1;
            size |= ((b & 0x7F) as usize) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                return false;
            }
        }
        i = i.saturating_add(size);
    }
    false
}

/// Streaming Annex-B access-unit accumulator for H.264 and H.265.
///
/// Groups parameter sets (VPS/SPS/PPS/AUD/SEI) with their following VCL slice so
/// each emitted `AccessUnit` is independently decodable.
pub struct AnnexBAccessUnitSplitter {
    codec: VideoCodec,
    buf: Vec<u8>,
    current_au: Vec<u8>,
    current_has_vcl: bool,
    current_is_key: bool,
}

impl AnnexBAccessUnitSplitter {
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            buf: Vec::with_capacity(256 * 1024),
            current_au: Vec::with_capacity(128 * 1024),
            current_has_vcl: false,
            current_is_key: false,
        }
    }

    /// Push newly read bitstream bytes and extract all completed access units.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<AccessUnit> {
        self.buf.extend_from_slice(chunk);
        let mut completed = Vec::new();

        // Find all start code offsets in self.buf.
        let starts = find_start_codes(&self.buf);
        if starts.len() < 2 {
            return completed;
        }

        // Process every complete NAL unit (between starts[i] and starts[i+1]).
        let last_start = *starts.last().unwrap();
        for pair in starts.windows(2) {
            let (s0, sc0_len) = pair[0];
            let (s1, _) = pair[1];
            let nal_with_sc = &self.buf[s0..s1];
            let nal_body = &self.buf[s0 + sc0_len..s1];
            if nal_body.is_empty() {
                continue;
            }

            let (is_vcl, is_key, starts_new_au) = classify_nal(self.codec, nal_body);

            // If we already have a VCL slice in current_au and this NAL begins a new picture
            // (AUD, parameter set, or a new VCL slice), flush the previous access unit.
            if self.current_has_vcl && (starts_new_au || is_vcl) {
                completed.push(AccessUnit {
                    data: Bytes::from(std::mem::take(&mut self.current_au)),
                    is_keyframe: self.current_is_key,
                });
                self.current_has_vcl = false;
                self.current_is_key = false;
            }

            self.current_au.extend_from_slice(nal_with_sc);
            if is_vcl {
                self.current_has_vcl = true;
            }
            if is_key {
                self.current_is_key = true;
            }
        }

        // Retain the last incomplete NAL unit from last_start.0 onward.
        self.buf.drain(..last_start.0);
        completed
    }

    /// Flush any remaining buffered access unit (e.g., on encoder EOF).
    pub fn flush(&mut self) -> Option<AccessUnit> {
        if !self.buf.is_empty() {
            self.current_au.extend_from_slice(&self.buf);
            self.buf.clear();
        }
        if self.current_au.is_empty() {
            return None;
        }
        let data = Bytes::from(std::mem::take(&mut self.current_au));
        let is_key = match self.codec {
            VideoCodec::H264 => is_h264_keyframe(&data),
            VideoCodec::H265 => is_h265_keyframe(&data),
            VideoCodec::Av1 => is_av1_keyframe(&data),
        };
        self.current_has_vcl = false;
        self.current_is_key = false;
        Some(AccessUnit {
            data,
            is_keyframe: is_key,
        })
    }
}

/// Streaming IVF container parser for AV1 frames.
/// IVF header = 32 bytes; each frame = [u32 LE frame_size][u64 LE pts][frame_bytes].
pub struct IvfFrameSplitter {
    buf: Vec<u8>,
    header_consumed: bool,
}

impl IvfFrameSplitter {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256 * 1024),
            header_consumed: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<AccessUnit> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();

        if !self.header_consumed {
            if self.buf.len() < 32 {
                return out;
            }
            if &self.buf[0..4] == b"DKIF" {
                self.buf.drain(..32);
            }
            self.header_consumed = true;
        }

        loop {
            if self.buf.len() < 12 {
                break;
            }
            let frame_size = u32::from_le_bytes(self.buf[0..4].try_into().unwrap()) as usize;
            if self.buf.len() < 12 + frame_size {
                break;
            }
            let frame_bytes: Vec<u8> = self.buf[12..12 + frame_size].to_vec();
            self.buf.drain(..12 + frame_size);
            let is_keyframe = is_av1_keyframe(&frame_bytes);
            out.push(AccessUnit {
                data: Bytes::from(frame_bytes),
                is_keyframe,
            });
        }
        out
    }
}

impl Default for IvfFrameSplitter {
    fn default() -> Self {
        Self::new()
    }
}

/// Classify a NAL unit as `(is_vcl, is_keyframe, starts_new_au)`.
fn classify_nal(codec: VideoCodec, nal: &[u8]) -> (bool, bool, bool) {
    let first = nal[0];
    match codec {
        VideoCodec::H264 => {
            let nal_type = first & 0x1F;
            let is_vcl = (1..=5).contains(&nal_type);
            let is_key = nal_type == 5;
            // AUD (9), SPS (7), PPS (8), SEI (6) start a new access unit if preceded by VCL.
            let starts_new_au = matches!(nal_type, 6 | 7 | 8 | 9);
            (is_vcl, is_key, starts_new_au)
        }
        VideoCodec::H265 => {
            let nal_type = (first >> 1) & 0x3F;
            let is_vcl = nal_type <= 31;
            let is_key = (16..=21).contains(&nal_type);
            // VPS (32), SPS (33), PPS (34), AUD (35), PREFIX_SEI (39)
            let starts_new_au = matches!(nal_type, 32 | 33 | 34 | 35 | 39);
            (is_vcl, is_key, starts_new_au)
        }
        VideoCodec::Av1 => (true, is_av1_keyframe(nal), true),
    }
}

fn find_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let len = data.len();
    while i + 3 <= len {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                out.push((i, 3));
                i += 3;
                continue;
            }
            if i + 4 <= len && data[i + 2] == 0 && data[i + 3] == 1 {
                out.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn iter_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let starts = find_start_codes(data);
    let mut nals = Vec::with_capacity(starts.len());
    for (idx, &(pos, sc_len)) in starts.iter().enumerate() {
        let body_start = pos + sc_len;
        let body_end = starts.get(idx + 1).map(|s| s.0).unwrap_or(data.len());
        if body_start < body_end {
            nals.push(&data[body_start..body_end]);
        }
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_hevc_idr_and_p_frames() {
        let mut splitter = AnnexBAccessUnitSplitter::new(VideoCodec::H265);
        // Frame 1: VPS(32) + SPS(33) + PPS(34) + IDR_W_RADL(19)
        // Frame 2: TRAIL_R(1)
        // Frame 3: TRAIL_R(1) (triggers flush of Frame 2)
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1, 32 << 1, 0x01, 0xAA]);
        stream.extend_from_slice(&[0, 0, 0, 1, 33 << 1, 0x01, 0xBB]);
        stream.extend_from_slice(&[0, 0, 0, 1, 34 << 1, 0x01, 0xCC]);
        stream.extend_from_slice(&[0, 0, 0, 1, 19 << 1, 0x01, 0xDD]);
        stream.extend_from_slice(&[0, 0, 0, 1, 1 << 1, 0x01, 0x11]);
        stream.extend_from_slice(&[0, 0, 0, 1, 1 << 1, 0x01, 0x22]);

        let aus = splitter.push(&stream);
        assert_eq!(aus.len(), 1);
        assert!(aus[0].is_keyframe);
        let last = splitter.flush().unwrap();
        assert!(!last.is_keyframe);
    }
}
