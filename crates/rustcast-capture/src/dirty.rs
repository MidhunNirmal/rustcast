//! Fast SIMD-friendly 64x64 tile dirty-region detector.
//!
//! Compares BGRA frame buffers in 64-bit chunks so LLVM auto-vectorizes the inner loop
//! into SSE2/AVX2 instructions, skipping encoding completely when the desktop is idle.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct DirtyAnalysis {
    pub dirty_rects: Vec<DirtyRect>,
    pub dirty_ratio: f32,
    pub has_changes: bool,
}

pub struct DirtyRegionDetector {
    tile_size: u32,
    width: u32,
    height: u32,
    prev_frame: Vec<u8>,
}

impl DirtyRegionDetector {
    pub fn new(tile_size: u32) -> Self {
        Self {
            tile_size: tile_size.max(16),
            width: 0,
            height: 0,
            prev_frame: Vec::new(),
        }
    }

    /// Reset reference frame (e.g., on monitor switch or keyframe request).
    pub fn reset(&mut self) {
        self.prev_frame.clear();
        self.width = 0;
        self.height = 0;
    }

    /// Compare `current` BGRA buffer against the previous frame and return dirty tiles.
    pub fn detect(&mut self, width: u32, height: u32, stride: usize, current: &[u8]) -> DirtyAnalysis {
        let expected_len = stride * height as usize;
        if current.len() < expected_len {
            return DirtyAnalysis {
                dirty_rects: vec![DirtyRect { x: 0, y: 0, width, height }],
                dirty_ratio: 1.0,
                has_changes: true,
            };
        }

        if self.width != width || self.height != height || self.prev_frame.len() != expected_len {
            self.width = width;
            self.height = height;
            self.prev_frame.resize(expected_len, 0);
            self.prev_frame.copy_from_slice(&current[..expected_len]);
            return DirtyAnalysis {
                dirty_rects: vec![DirtyRect { x: 0, y: 0, width, height }],
                dirty_ratio: 1.0,
                has_changes: true,
            };
        }

        // Fast full-buffer equality check via u64 chunks first for static desktop scenes.
        if slices_equal_fast(&self.prev_frame, &current[..expected_len]) {
            return DirtyAnalysis {
                dirty_rects: Vec::new(),
                dirty_ratio: 0.0,
                has_changes: false,
            };
        }

        let tiles_x = width.div_ceil(self.tile_size);
        let tiles_y = height.div_ceil(self.tile_size);
        let total_tiles = (tiles_x * tiles_y).max(1);
        let mut dirty_rects = Vec::new();
        let mut dirty_tiles = 0u32;

        for ty in 0..tiles_y {
            let y0 = ty * self.tile_size;
            let y1 = (y0 + self.tile_size).min(height);
            for tx in 0..tiles_x {
                let x0 = tx * self.tile_size;
                let x1 = (x0 + self.tile_size).min(width);
                let row_bytes = ((x1 - x0) * 4) as usize;
                let x_byte_off = (x0 * 4) as usize;

                let mut tile_dirty = false;
                for y in y0..y1 {
                    let row_start = (y as usize) * stride + x_byte_off;
                    let row_end = row_start + row_bytes;
                    if !slices_equal_fast(
                        &self.prev_frame[row_start..row_end],
                        &current[row_start..row_end],
                    ) {
                        tile_dirty = true;
                        break;
                    }
                }

                if tile_dirty {
                    dirty_tiles += 1;
                    // Copy only changed tile rows into prev_frame to minimize memory writes.
                    for y in y0..y1 {
                        let row_start = (y as usize) * stride + x_byte_off;
                        let row_end = row_start + row_bytes;
                        self.prev_frame[row_start..row_end]
                            .copy_from_slice(&current[row_start..row_end]);
                    }
                    dirty_rects.push(DirtyRect {
                        x: x0,
                        y: y0,
                        width: x1 - x0,
                        height: y1 - y0,
                    });
                }
            }
        }

        let dirty_ratio = dirty_tiles as f32 / total_tiles as f32;
        DirtyAnalysis {
            has_changes: !dirty_rects.is_empty(),
            dirty_rects,
            dirty_ratio,
        }
    }
}

#[inline]
fn slices_equal_fast(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // Compare in 64-byte blocks (auto-vectorized by LLVM to AVX2/SSE2).
    let chunks_a = a.chunks_exact(64);
    let chunks_b = b.chunks_exact(64);
    let rem_a = chunks_a.remainder();
    let rem_b = chunks_b.remainder();
    for (ca, cb) in chunks_a.zip(chunks_b) {
        if ca != cb {
            return false;
        }
    }
    rem_a == rem_b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unchanged_and_partial_dirty_tile() {
        let mut det = DirtyRegionDetector::new(64);
        let w = 256u32;
        let h = 256u32;
        let stride = (w * 4) as usize;
        let mut frame = vec![0x20u8; stride * h as usize];

        let first = det.detect(w, h, stride, &frame);
        assert!(first.has_changes);
        assert!((first.dirty_ratio - 1.0).abs() < 0.001);

        let second = det.detect(w, h, stride, &frame);
        assert!(!second.has_changes);
        assert_eq!(second.dirty_ratio, 0.0);

        // Mutate a single pixel inside tile (1, 2)
        let px = (2 * 64 + 10) as usize * stride + (64 + 5) * 4;
        frame[px] = 0xFF;
        let third = det.detect(w, h, stride, &frame);
        assert!(third.has_changes);
        assert_eq!(third.dirty_rects.len(), 1);
        assert_eq!(third.dirty_rects[0], DirtyRect { x: 64, y: 128, width: 64, height: 64 });
        // 1 of 16 tiles changed = 0.0625
        assert!((third.dirty_ratio - 0.0625).abs() < 0.001);
    }
}
