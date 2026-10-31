//! Per-frame records and aggregate summary for ZMBC inspection reports.

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct FrameRecord {
    pub index: usize,
    pub compressed_size: u32,
    pub is_keyframe: bool,
    /// Resolved per-GOP pixel-format byte for the GOP this frame
    /// belongs to: the GOP lead-in's `gop_pixel_format` when the file
    /// carries per-GOP formats, else the header's global format. `0`
    /// (not a valid `PixelFormat`) for synthetic records that never
    /// populated it — the chart treats it as uniform.
    pub gop_pixel_format: u8,
}

/// One GOP, as stored on disk — the per-GOP detail the frame-level
/// [`FrameRecord`]s flatten away.
///
/// `keyframe_sub_filter` is the reason this exists: the encoder builds each
/// keyframe body twice (PNG-Sub filtered and plain) and keeps whichever
/// compresses smaller, so a single file can mix both. It is read from the
/// keyframe's inner flags byte (`decode::SUB_FILTER_FLAG`, bit 2), which sits
/// at the head of the GOP's decompressed stream.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GopRecord {
    pub index: usize,
    /// Index of the GOP's keyframe in the file-wide frame numbering.
    pub first_frame: usize,
    pub frame_count: u16,
    /// This GOP's own dims (`--multi-res` makes them vary).
    pub width: u16,
    pub height: u16,
    /// Effective pixel format byte for this GOP (its own stamp when the file
    /// carries per-GOP formats, else the header's global format).
    pub pixel_format: u8,
    /// Bytes of the GOP's single compressed video stream on disk.
    pub video_stored: u32,
    /// Bytes that stream decompresses to: keyframe body + `frame_count - 1`
    /// delta opcode streams.
    pub video_uncompressed: u32,
    /// Bytes of `video_uncompressed` consumed by the keyframe body.
    pub keyframe_body: u32,
    /// The keyframe chunk's inner flags byte (`0` when it was never
    /// decompressed — e.g. a failed/partial scan).
    pub keyframe_flags: u8,
    /// True when the keyframe body was stored PNG-Sub filtered (bit 2), false
    /// when it was stored as raw pixels (the trial kept the plain body, or the
    /// format is packed and has no planar body to filter).
    pub keyframe_sub_filter: bool,
    /// Audio bytes carried by the GOP (`0` for video-only files).
    pub audio_stored: u32,
}

impl GopRecord {
    /// `video_uncompressed / video_stored` — how much the GOP's single
    /// zstd/zlib stream shrank it. `0.0` when nothing is stored.
    pub fn ratio(&self) -> f64 {
        if self.video_stored == 0 {
            0.0
        } else {
            self.video_uncompressed as f64 / self.video_stored as f64
        }
    }

    /// Keyframe body as a share of the GOP's decompressed bytes, `0.0..=1.0`.
    pub fn keyframe_share(&self) -> f64 {
        if self.video_uncompressed == 0 {
            0.0
        } else {
            (self.keyframe_body as f64 / self.video_uncompressed as f64).min(1.0)
        }
    }

    /// Decompressed delta bytes (everything after the keyframe body).
    pub fn delta_bytes(&self) -> u32 {
        self.video_uncompressed.saturating_sub(self.keyframe_body)
    }
}

/// GOP-level roll-up: how many GOPs there are and whether their keyframes
/// were stored sub-filtered or raw.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GopSummary {
    pub count: usize,
    /// GOPs whose keyframe body is PNG-Sub filtered.
    pub sub_filtered: usize,
    /// GOPs whose keyframe body is stored unfiltered.
    pub raw: usize,
    pub frames: usize,
    pub stored_video: u64,
    pub uncompressed_video: u64,
    /// Sum of every GOP's keyframe body.
    pub keyframe_bytes: u64,
}

impl GopSummary {
    /// `uncompressed_video / stored_video`, `0.0` when nothing is stored.
    pub fn ratio(&self) -> f64 {
        if self.stored_video == 0 {
            0.0
        } else {
            self.uncompressed_video as f64 / self.stored_video as f64
        }
    }

    /// Mean frames per GOP (`0.0` for an empty scan).
    pub fn avg_frames(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.frames as f64 / self.count as f64
        }
    }
}

pub fn summarize_gops(gops: &[GopRecord]) -> GopSummary {
    let mut s = GopSummary {
        count: gops.len(),
        ..Default::default()
    };
    for g in gops {
        if g.keyframe_sub_filter {
            s.sub_filtered += 1;
        } else {
            s.raw += 1;
        }
        s.frames += g.frame_count as usize;
        s.stored_video += g.video_stored as u64;
        s.uncompressed_video += g.video_uncompressed as u64;
        s.keyframe_bytes += g.keyframe_body as u64;
    }
    s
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

    fn gop(index: usize, frames: u16, sub: bool, stored: u32, uncompressed: u32) -> GopRecord {
        GopRecord {
            index,
            first_frame: index * frames as usize,
            frame_count: frames,
            width: 320,
            height: 200,
            pixel_format: 24,
            video_stored: stored,
            video_uncompressed: uncompressed,
            keyframe_body: uncompressed / 4,
            keyframe_flags: if sub { 0x05 } else { 0x01 },
            keyframe_sub_filter: sub,
            audio_stored: 0,
        }
    }

    /// A file can mix both keyframe storage choices: the encoder keeps
    /// whichever of the sub-filtered / plain body compresses smaller, per
    /// keyframe. The roll-up must count the split, not assume one mode.
    #[test]
    fn summarize_gops_splits_sub_filtered_from_raw() {
        let gops = vec![
            gop(0, 255, true, 1_000, 40_000),
            gop(1, 255, true, 1_100, 40_000),
            gop(2, 100, false, 2_000, 16_000),
        ];
        let s = summarize_gops(&gops);
        assert_eq!(s.count, 3);
        assert_eq!(s.sub_filtered, 2, "two GOPs stored SUB-filtered");
        assert_eq!(s.raw, 1, "one GOP stored raw");
        assert_eq!(s.frames, 610);
        assert_eq!(s.stored_video, 4_100);
        assert_eq!(s.uncompressed_video, 96_000);
        assert!(
            (s.avg_frames() - 610.0 / 3.0).abs() < 1e-9,
            "mean frames per GOP"
        );
        assert!((s.ratio() - 96_000.0 / 4_100.0).abs() < 1e-9);
    }

    #[test]
    fn summarize_gops_of_nothing_is_zeroed() {
        let s = summarize_gops(&[]);
        assert_eq!((s.count, s.sub_filtered, s.raw, s.frames), (0, 0, 0, 0));
        assert_eq!(s.ratio(), 0.0);
        assert_eq!(s.avg_frames(), 0.0);
    }

    #[test]
    fn gop_record_reports_ratio_shares_and_deltas() {
        let g = gop(0, 4, true, 500, 4_000);
        assert!((g.ratio() - 8.0).abs() < 1e-9, "4000 stored as 500");
        assert!((g.keyframe_share() - 0.25).abs() < 1e-9);
        assert_eq!(g.delta_bytes(), 3_000, "everything after the keyframe");
        // Degenerate records must not divide by zero.
        let empty = GopRecord {
            video_stored: 0,
            video_uncompressed: 0,
            ..g
        };
        assert_eq!(empty.ratio(), 0.0);
        assert_eq!(empty.keyframe_share(), 0.0);
    }
}
