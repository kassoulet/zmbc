#![allow(clippy::doc_lazy_continuation)]
//! Per-frame records, aggregate summary, and motion-block statistics.
//!
//! `MotionStats` is unique to the legacy ZMBV-in-AVI path: the DOSBox ZMBV
//! inner stream carries a motion-vector table + per-block XOR diffs per
//! delta frame, which the recovered decoder exposes as `Vec<BlockInfo>`.
//! The modern ZMBC dialect in `zmbc-core` does not — so for `.zmbc`
//! inputs `MotionStats::default()` (all zero) is the right initial state.

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct FrameRecord {
    pub index: usize,
    pub compressed_size: u32,
    pub is_keyframe: bool,
}

/// Aggregated motion-block statistics from all decoded delta frames in
/// a `ZMBV-in-AVI` capture. All counts run cumulatively; `avg_magnitude()`
/// averages the vector magnitudes of moved/diff blocks.
#[derive(Debug, Default, Clone, Copy, serde::Serialize)]
pub struct MotionStats {
    pub total_blocks: u64,
    pub static_blocks: u64,
    pub moved_blocks: u64,
    pub diff_blocks: u64,
    pub magnitude_sum: f64,
}

impl MotionStats {
    pub fn accumulate(&mut self, blocks: &[crate::zmbv::BlockInfo]) {
        for b in blocks {
            self.total_blocks += 1;
            let moved = b.dx != 0 || b.dy != 0;
            if b.has_diff {
                self.diff_blocks += 1;
            } else if moved {
                self.moved_blocks += 1;
            } else {
                self.static_blocks += 1;
            }
            if moved {
                self.magnitude_sum += ((b.dx as f64).powi(2) + (b.dy as f64).powi(2)).sqrt();
            }
        }
    }

    pub fn pct_static(&self) -> f64 {
        pct(self.static_blocks, self.total_blocks)
    }
    pub fn pct_moved(&self) -> f64 {
        pct(self.moved_blocks, self.total_blocks)
    }
    pub fn pct_diff(&self) -> f64 {
        pct(self.diff_blocks, self.total_blocks)
    }
    pub fn avg_magnitude(&self) -> f64 {
        let moved_or_diff = self.moved_blocks + self.diff_blocks;
        if moved_or_diff == 0 {
            0.0
        } else {
            self.magnitude_sum / moved_or_diff as f64
        }
    }
}

fn pct(n: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * n as f64 / total as f64
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Summary {
    pub width: u16,
    pub height: u16,
    pub bpp: u8,
    pub block_size: (u16, u16),
    pub fps: f64,
    pub frame_count: usize,
    pub duration_secs: f64,
    pub total_compressed: u64,
    pub avg_frame_size: f64,
    pub min_frame_size: u32,
    pub max_frame_size: u32,
    pub keyframe_count: usize,
    pub keyframe_total: u64,
    pub delta_count: usize,
    pub delta_total: u64,
    pub compression_ratio: f64,
    /// Populated for legacy ZMBV-in-AVI; default (all-zero) for `.zmbc`
    /// (the modern ZMBC dialect does not carry per-block motion metadata).
    pub motion: MotionStats,
}

pub fn summarize(
    records: &[FrameRecord],
    width: u16,
    height: u16,
    bpp: u8,
    block_size: (u16, u16),
    fps: f64,
    motion: MotionStats,
) -> Summary {
    let frame_count = records.len();
    let total_compressed: u64 = records.iter().map(|r| r.compressed_size as u64).sum();
    let min_frame_size = records.iter().map(|r| r.compressed_size).min().unwrap_or(0);
    let max_frame_size = records.iter().map(|r| r.compressed_size).max().unwrap_or(0);
    let avg_frame_size = if frame_count > 0 {
        total_compressed as f64 / frame_count as f64
    } else {
        0.0
    };

    let keyframe_count = records.iter().filter(|r| r.is_keyframe).count();
    let keyframe_total: u64 = records
        .iter()
        .filter(|r| r.is_keyframe)
        .map(|r| r.compressed_size as u64)
        .sum();
    let delta_count = frame_count - keyframe_count;
    let delta_total = total_compressed - keyframe_total;

    let raw_bytes_per_frame = width as u64 * height as u64 * bytes_per_pixel(bpp) as u64;
    let raw_total = raw_bytes_per_frame * frame_count as u64;
    let compression_ratio = if total_compressed > 0 {
        raw_total as f64 / total_compressed as f64
    } else {
        0.0
    };

    let duration_secs = if fps > 0.0 {
        frame_count as f64 / fps
    } else {
        0.0
    };

    Summary {
        width,
        height,
        bpp,
        block_size,
        fps,
        frame_count,
        duration_secs,
        total_compressed,
        avg_frame_size,
        min_frame_size,
        max_frame_size,
        keyframe_count,
        keyframe_total,
        delta_count,
        delta_total,
        compression_ratio,
        motion,
    }
}

fn bytes_per_pixel(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        32 => 4,
        _ => 0,
    }
}

/// Pick the indices of the N largest delta frames by compressed size.
pub fn largest_delta_frames(records: &[FrameRecord], n: usize) -> Vec<usize> {
    let mut delta: Vec<&FrameRecord> = records.iter().filter(|r| !r.is_keyframe).collect();
    delta.sort_by_key(|b| std::cmp::Reverse(b.compressed_size));
    delta.into_iter().take(n).map(|r| r.index).collect()
}

/// Pick the indices of N frames evenly spaced throughout the video.
pub fn evenly_spaced_frames(records: &[FrameRecord], n: usize) -> Vec<usize> {
    if records.is_empty() || n == 0 {
        return vec![];
    }
    let total = records.len();
    if n == 1 || n >= total {
        return (0..total.min(n)).collect();
    }
    (0..n).map(|i| (i * (total - 1)) / (n - 1)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmbv::BlockInfo;

    fn rec(index: usize, size: u32, is_keyframe: bool) -> FrameRecord {
        FrameRecord {
            index,
            compressed_size: size,
            is_keyframe,
        }
    }

    #[test]
    fn largest_delta_frames_ignores_keyframes_and_sorts_descending() {
        let records = vec![
            rec(0, 5000, true), // keyframe, excluded regardless of size
            rec(1, 100, false),
            rec(2, 900, false),
            rec(3, 300, false),
        ];
        assert_eq!(largest_delta_frames(&records, 2), vec![2, 3]);
    }

    #[test]
    fn largest_delta_frames_caps_at_available_count() {
        let records = vec![rec(0, 10, true), rec(1, 50, false)];
        assert_eq!(largest_delta_frames(&records, 5), vec![1]);
    }

    #[test]
    fn evenly_spaced_picks_first_and_last() {
        let records: Vec<FrameRecord> = (0..100).map(|i| rec(i, 100, false)).collect();
        let indices = evenly_spaced_frames(&records, 5);
        assert_eq!(indices[0], 0);
        assert_eq!(indices[indices.len() - 1], 99);
    }

    #[test]
    fn evenly_spaced_with_n_equal_to_total() {
        let records: Vec<FrameRecord> = (0..5).map(|i| rec(i, 100, false)).collect();
        assert_eq!(evenly_spaced_frames(&records, 5), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn evenly_spaced_empty_records() {
        let records = vec![];
        assert!(evenly_spaced_frames(&records, 3).is_empty());
    }

    #[test]
    fn evenly_spaced_n_is_zero() {
        let records: Vec<FrameRecord> = (0..10).map(|i| rec(i, 100, false)).collect();
        assert!(evenly_spaced_frames(&records, 0).is_empty());
    }

    fn block(dx: i8, dy: i8, has_diff: bool) -> BlockInfo {
        BlockInfo {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
            dx,
            dy,
            has_diff,
        }
    }

    #[test]
    fn motion_stats_categorizes_and_averages_magnitude() {
        let mut m = MotionStats::default();
        m.accumulate(&[
            block(0, 0, false), // static
            block(3, 0, false), // moved, magnitude 3
            block(0, 4, true),  // diff (magnitude ignored for pct but counted in avg)
        ]);
        assert_eq!(m.total_blocks, 3);
        assert_eq!(m.static_blocks, 1);
        assert_eq!(m.moved_blocks, 1);
        assert_eq!(m.diff_blocks, 1);
        assert!((m.pct_static() - 33.333).abs() < 0.01);
        // avg magnitude averages over moved+diff blocks with nonzero vectors: (3 + 4) / 2
        assert!((m.avg_magnitude() - 3.5).abs() < 0.01);
    }

    #[test]
    fn motion_stats_zero_when_no_blocks() {
        let m = MotionStats::default();
        assert_eq!(m.total_blocks, 0);
        assert_eq!(m.avg_magnitude(), 0.0);
    }

    #[test]
    fn summarize_includes_motion_field() {
        let records = vec![rec(0, 1000, false)];
        let motion = MotionStats {
            total_blocks: 10,
            static_blocks: 5,
            moved_blocks: 3,
            diff_blocks: 2,
            magnitude_sum: 0.0,
        };
        let summary = summarize(&records, 320, 200, 16, (16, 16), 60.0, motion);
        assert_eq!(summary.motion.total_blocks, 10);
        assert_eq!(summary.duration_secs, 1.0 / 60.0);
        assert!(summary.compression_ratio > 0.0);
    }
}
