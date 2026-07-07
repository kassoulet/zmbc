//! Per-frame records and aggregate summary/motion statistics.

use crate::zmbv::BlockInfo;

#[derive(Debug, Clone, Copy)]
pub struct FrameRecord {
    pub index: usize,
    pub compressed_size: u32,
    pub is_keyframe: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MotionStats {
    pub total_blocks: u64,
    pub static_blocks: u64,
    pub moved_blocks: u64,
    pub diff_blocks: u64,
    pub magnitude_sum: f64,
}

impl MotionStats {
    pub fn accumulate(&mut self, blocks: &[BlockInfo]) {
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

#[derive(Debug, Clone)]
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
    delta.sort_by(|a, b| b.compressed_size.cmp(&a.compressed_size));
    delta.into_iter().take(n).map(|r| r.index).collect()
}
