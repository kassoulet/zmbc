//! Per-frame records and aggregate summary for ZMBC inspection reports.

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct FrameRecord {
    pub index: usize,
    pub compressed_size: u32,
    pub is_keyframe: bool,
    /// resolved per-GOP pixel-format byte for the GOP this frame
    /// belongs to: the GOP lead-in's `gop_pixel_format` when the file
    /// carries per-GOP formats, else the header's global format. `0`
    /// (not a valid `PixelFormat`) for synthetic records that never
    /// populated it — the chart treats it as uniform.
    pub gop_pixel_format: u8,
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
}

pub fn summarize(
    records: &[FrameRecord],
    width: u16,
    height: u16,
    bpp: u8,
    block_size: (u16, u16),
    fps: f64,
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

    fn rec(index: usize, size: u32, is_keyframe: bool) -> FrameRecord {
        FrameRecord {
            index,
            compressed_size: size,
            is_keyframe,
            gop_pixel_format: 0,
        }
    }

    #[test]
    fn largest_delta_frames_ignores_keyframes_and_sorts_descending() {
        let records = vec![
            rec(0, 5000, true),
            rec(1, 100, false),
            rec(2, 900, false),
            rec(3, 300, false),
        ];
        assert_eq!(largest_delta_frames(&records, 2), vec![2, 3]);
    }

    #[test]
    fn evenly_spaced_picks_first_and_last() {
        let records: Vec<FrameRecord> = (0..100).map(|i| rec(i, 100, false)).collect();
        let indices = evenly_spaced_frames(&records, 5);
        assert_eq!(indices[0], 0);
        assert_eq!(indices[indices.len() - 1], 99);
    }

    #[test]
    fn summarize_includes_basic_fields() {
        let records = vec![rec(0, 1000, false)];
        let summary = summarize(&records, 320, 200, 16, (16, 16), 60.0);
        assert_eq!(summary.width, 320);
        assert_eq!(summary.duration_secs, 1.0 / 60.0);
        assert!(summary.compression_ratio > 0.0);
    }
}
