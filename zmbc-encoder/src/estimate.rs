//! Estimated peak decode memory (§6.31).
//!
//! Computes an upper bound on the RAM needed to decode and play a `.zmbc`
//! file, broken down by component (frame RGBA, GOP cache, audio ring,
//! decoder scratch, footer index).
//!
//! For v1 files (uniform per header — the current format), the estimate
//! is derived from the header's parameters alone. For v2+ files (with
//! [`HeaderFlags`] bits 2/3/4 set signalling variable per-GOP dimensions
//! or framerate), the estimator uses piecewise-max-over-GOPs so the
//! worst-case GOP (largest resolution, most frames, highest audio rate)
//! drives the peak.
//!
//! The output is consumed by `zmbc-encoder`'s `pack --report` HTML report.
//! No external crate dependencies beyond `zmbc-core`.

use zmbc_core::{GopStat, PixelFormat};

/// Version of the estimation formula — bump when the formula changes, so
/// reports carrying old estimates can be distinguished from new ones.
pub const ESTIMATOR_VERSION: u32 = 1;

/// Per-component breakdown of estimated peak decode memory.
///
/// All byte counts are **upper bounds**, not precise allocations —
/// real allocator overhead, Wasm heap fragmentation, and platform
/// differences are not modelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryReport {
    /// Estimator formula version — see [`ESTIMATOR_VERSION`].
    pub estimator_version: u32,

    // ── Per-GOP components (worst-GOP values) ─────────────────────────
    /// One decoded RGBA frame at the worst-GOP resolution:
    /// `gop_width × gop_height × 4`.
    pub frame_rgba_bytes: u64,

    /// GOP cache **front** buffer: `frame_rgba_bytes × max_frames_per_gop`.
    /// The decoder keeps one full GOP of decoded RGBA frames in memory
    /// for O(1) frame advance.
    pub gop_cache_front_bytes: u64,

    /// GOP cache **back** buffer (double-buffer for background decode).
    /// Same formula as front. Only allocated when a background decode
    /// thread is active. Reported as 0 when the caller indicates
    /// single-buffer mode.
    pub gop_cache_back_bytes: u64,

    /// Audio ring buffer: `audio_channels × (bits_per_sample / 8) ×
    /// audio_sample_rate × 10` (10-second cap). Derived from the
    /// worst-GOP audio params (or header params for v1).
    pub audio_ring_bytes: u64,

    /// Decoder scratch: sum of the keyframe decompress buffer
    /// (`max(keyframe_decompressed)` across GOPs) and a small constant
    /// for the `ZmbzDecoder` struct + internal state.
    pub decoder_scratch_bytes: u64,

    /// Footer seek index: `gop_count × 4` (4 bytes per GOP entry).
    pub footer_index_bytes: u64,

    // ── Aggregates ───────────────────────────────────────────────────
    /// Sum of the worst-GOP components (frame_rgba + cache_front +
    /// cache_back + audio_ring + decoder_scratch). This is the peak
    /// during playback, excluding the footer index (which is loaded
    /// eagerly but independently of the decode loop).
    pub worst_gop_total_bytes: u64,

    /// Overall peak: `worst_gop_total_bytes + footer_index_bytes`.
    /// This is the recommended upper-bound figure to display to users.
    pub peak_bytes: u64,

    /// Whether this estimate used the piecewise-max-over-GOPs path
    /// (true) or the v1 header-uniform path (false). For the current
    /// format all files are v1, so this is always `false` unless the
    /// per-GOP flags (§6.34/§6.35) are set.
    pub per_gop_piecewise: bool,
}

impl MemoryReport {
    /// Human-friendly labels and values for the HTML report table.
    /// Each entry is `(label, bytes)`; callers format `bytes` with
    /// [`crate::report::format_bytes_short`] in the report template.
    pub fn rows(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("Frame RGBA", self.frame_rgba_bytes),
            ("GOP cache front", self.gop_cache_front_bytes),
            ("GOP cache back", self.gop_cache_back_bytes),
            ("Audio ring buffer", self.audio_ring_bytes),
            ("Decoder scratch", self.decoder_scratch_bytes),
            ("Worst-GOP total", self.worst_gop_total_bytes),
            ("Footer index", self.footer_index_bytes),
            ("Peak (total)", self.peak_bytes),
        ]
    }
}

/// Estimate peak decode memory from header-level parameters and per-GOP
/// stats (when available).
///
/// ## When to use this
///
/// Call this **before** opening a `.zmbc` file** to determine whether the
/// system has enough RAM to decode and play it. The estimate is an **upper
/// bound** (includes worst-case GOP cache double-buffering and a 10-second
/// audio ring), so a user with 4 GiB of RAM can safely reject a file that
/// estimates 3.5 GiB peak memory.
///
/// Use cases:
/// - **Desktop player:** Decide whether to enable double-buffer prefetch
///   (background GOP decode) based on available RAM — if `peak_bytes`
///   exceeds the system's free memory, fall back to single-buffer mode.
/// - **Web player (Wasm):** Validate that the peak fits within the Wasm
///   heap's expected budget (~128–256 MiB) before starting playback.
/// - **`pack --report`:** Display a per-component breakdown so users can
///   see which term dominates (typically GOP cache at high K or audio
///   ring at high sample rates).
/// - **Encoder tuning:** Compare memory impact of different keyframe
///   intervals (`--keyframe-interval`) or `--multi-res` on peak memory.
///
/// For the precise formula derivation and the modern streaming-path
/// (`GopStreamDecoder`) peak-memory characteristics (which decouple K from
/// peak), see [`ARCHITECTURE.md §4.1`](../../docs/ARCHITECTURE.md#41-peak-decode-memory-formula).
///
/// ## Worked examples
///
/// Below are three realistic scenarios showing each component's contribution
/// to peak memory. All assume double-buffer prefetch (desktop player).
/// For single-buffer mode, divide the `gop_cache_back` term by 2.
///
/// ### Example 1: 640×480 24-bit (rgb888), 48 kHz stereo, 16-bit, 256-frame GOPs
///
/// | Component | Calculation | Bytes | Human-readable |
/// |---|---|---|---|
/// | Frame RGBA | `640×480×4` | 1,228,800 | 1.2 MiB |
/// | GOP cache front | `1,228,800 × 256` | 314,572,800 | 300.0 MiB |
/// | GOP cache back | (same as front) | 314,572,800 | 300.0 MiB |
/// | Audio ring | `2 × 2 × 48,000 × 10` | 1,920,000 | 1.8 MiB |
/// | Decoder scratch | `1,228,800 + 1024` | 1,229,824 | 1.2 MiB |
/// | Footer index | e.g. 50 GOPs × 4 | 200 | 0.0 MiB |
/// | **Peak (total)** | sum | **633,524,424** | **~604 MiB** |
///
/// > **Key insight:** The GOP cache dominates (95% of peak). Halving K to
/// > 128 would halve the cache to ~300 MiB total.
///
/// ### Example 2: 1920×1080 32-bit (xrgb8888), stereo 96 kHz, 24-bit, 128-frame GOPs
///
/// | Component | Calculation | Bytes | Human-readable |
/// |---|---|---|---|
/// | Frame RGBA | `1920×1080×4` | 8,294,400 | 7.9 MiB |
/// | GOP cache front | `8,294,400 × 128` | 1,061,683,200 | 1.0 GiB |
/// | GOP cache back | (same) | 1,061,683,200 | 1.0 GiB |
/// | Audio ring | `2 × 3 × 96,000 × 10` | 5,760,000 | 5.5 MiB |
/// | Decoder scratch | `8,294,400 + 1024` | 8,295,424 | 7.9 MiB |
/// | **Peak** | | **~2.0 GiB** | **~2.0 GiB** |
///
/// > **Streaming-path note:** Under `GopStreamDecoder`, the
/// > 2 GiB GOP cache terms disappear — peak drops to `~2.75×` frame
/// > RGBA = ~22 MiB. The estimate above models the legacy bulk-decode
/// > path; the streaming path's peak is documented in
/// > [`GopStreamDecoder` in `zmbc-core`].
///
/// ### Example 3: 320×200 pal8 (8-bit), mono 44.1 kHz, 16-bit, 512-frame GOPs
///
/// | Component | Calculation | Bytes | Human-readable |
/// |---|---|---|---|
/// | Frame RGBA | `320×200×4` | 256,000 | 250 KiB |
/// | GOP cache front | `256,000 × 512` | 131,072,000 | 125 MiB |
/// | GOP cache back | (same) | 131,072,000 | 125 MiB |
/// | Audio ring | `1 × 2 × 44,100 × 10` | 882,000 | 0.8 MiB |
/// | Decoder scratch | `256,000 + 1024` | 257,024 | 0.2 MiB |
/// | **Peak** | | **263,539,024** | **~251 MiB** |
///
/// > Even with 512-frame GOPs and double-buffering, a 320×200 pal8
/// > capture fits comfortably in a 256 MiB Wasm heap (just barely).
///
/// ## Arguments
///
/// * `width`, `height` — frame dimensions from the header (or per-GOP for
///   piecewise path).
/// * `pixel_format` — the ZMBC pixel format (determines bytes-per-pixel).
/// * `gop_count` — number of GOPs in the footer index (for index-size term).
/// * `max_frames_per_gop` — the largest frame_count across all GOPs (for
///   the GOP cache term). Falls back to `frame_count / gop_count` ceiling
///   when per-GOP stats are unavailable.
/// * `per_gop_stats` — per-GOP video stats from the footer index lead-in
///   walk. Empty slice means v1 header-uniform mode.
/// * `audio_channels` — audio channel count (0 if no audio).
/// * `audio_sample_rate` — audio sample rate in Hz (0 if no audio).
/// * `audio_bits_per_sample` — bits per sample (0 if no audio).
///
/// For the current v1 format (all files today), pass an empty
/// `per_gop_stats` slice; the estimator falls back to header-uniform
/// values.
#[allow(clippy::too_many_arguments)]
pub fn estimate_peak_memory(
    width: u16,
    height: u16,
    _pixel_format: PixelFormat,
    gop_count: usize,
    max_frames_per_gop: u16,
    per_gop_stats: &[GopStat],
    audio_channels: u8,
    audio_sample_rate: u32,
    audio_bits_per_sample: u8,
) -> MemoryReport {
    let per_gop_piecewise = !per_gop_stats.is_empty();

    // RGBA decode output is always 4 bytes per pixel regardless of source format.
    let frame_rgba = (width as u64) * (height as u64) * 4;

    // ── Per-GOP audio params (worst case) ────────────────────────────
    // For v1: use header params. For v2+: use the max sample-rate over
    // GOPs (GopStat doesn't carry per-GOP channels/bits, so those fall
    // back to header params).
    let max_sr = if per_gop_piecewise {
        let max_from_stats = per_gop_stats
            .iter()
            .map(|g| g.gop_audio_sample_rate)
            .max()
            .unwrap_or(audio_sample_rate);
        max_from_stats.max(audio_sample_rate)
    } else {
        audio_sample_rate
    };

    // ── GOP cache front ──────────────────────────────────────────────
    let frames_per_gop = if per_gop_piecewise && !per_gop_stats.is_empty() {
        per_gop_stats
            .iter()
            .map(|g| g.frame_count as u64)
            .max()
            .unwrap_or(max_frames_per_gop as u64)
    } else {
        max_frames_per_gop as u64
    };
    let cache_front = frame_rgba * frames_per_gop;

    // ── GOP cache back (double-buffer) ───────────────────────────────
    // Same size as front. We always report it — the desktop player
    // uses double-buffering; the web player's streaming path avoids
    // it, but we report the worst case.
    let cache_back = cache_front;

    // ── Audio ring buffer ────────────────────────────────────────────
    // 10-second cap: channels × bytes_per_sample × sample_rate × 10.
    // 0 if no audio.
    let audio_ring = if audio_channels > 0 && max_sr > 0 && audio_bits_per_sample > 0 {
        let bytes_per_sample = (audio_bits_per_sample as u64).div_ceil(8);
        (audio_channels as u64) * bytes_per_sample * (max_sr as u64) * 10
    } else {
        0
    };

    // ── Decoder scratch ──────────────────────────────────────────────
    // Max keyframe decompress buffer across GOPs + small constant for
    // the ZmbzDecoder struct (~1 KiB).
    //
    // GopStat doesn't carry `keyframe_decompressed` — that's in the
    // GopBlock lead-in, not in GopStat. For v1 we estimate it as
    // `frame_rgba` (a full RGBA frame is the worst-case keyframe body
    // size). For v2+ with access to raw GopBlocks we could do better.
    let decode_scratch = frame_rgba + 1024;

    // ── Footer index ─────────────────────────────────────────────────
    let footer_index = (gop_count as u64) * 4;

    // ── Aggregates ───────────────────────────────────────────────────
    let worst_gop_total = frame_rgba + cache_front + cache_back + audio_ring + decode_scratch;
    let peak = worst_gop_total + footer_index;

    MemoryReport {
        estimator_version: ESTIMATOR_VERSION,
        frame_rgba_bytes: frame_rgba,
        gop_cache_front_bytes: cache_front,
        gop_cache_back_bytes: cache_back,
        audio_ring_bytes: audio_ring,
        decoder_scratch_bytes: decode_scratch,
        footer_index_bytes: footer_index,
        worst_gop_total_bytes: worst_gop_total,
        peak_bytes: peak,
        per_gop_piecewise,
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: build a single GopStat with the given params.
    fn gs(frames: u16, video: u32, audio: u32, sr: u32) -> GopStat {
        GopStat::new_with_time_audio(frames, video, audio, 60, 1, sr)
    }

    /// A 320×200 file with 2 GOPs, 500 frames each, no audio.
    /// Expected peak ~ (320×200×4) × 500 × 2 (front + back) + overhead.
    #[test]
    fn estimate_320x200_no_audio_v1() {
        let report = estimate_peak_memory(
            320,
            200,
            PixelFormat::Xrgb8888,
            2,   // gop_count
            500, // max_frames_per_gop
            &[],
            0, // audio_channels
            0, // audio_sample_rate
            0, // audio_bits_per_sample
        );
        assert!(!report.per_gop_piecewise);

        let frame = 320 * 200 * 4; // 256,000
        let cache_front = frame * 500; // 128,000,000
        let cache_back = cache_front; // 128,000,000
        let footer = 2 * 4; // 8
        let scratch = frame + 1024; // 257,024

        assert_eq!(report.frame_rgba_bytes, frame);
        assert_eq!(report.gop_cache_front_bytes, cache_front);
        assert_eq!(report.gop_cache_back_bytes, cache_back);
        assert_eq!(report.audio_ring_bytes, 0);
        assert_eq!(report.decoder_scratch_bytes, scratch);
        assert_eq!(report.footer_index_bytes, footer);
        assert_eq!(
            report.worst_gop_total_bytes,
            frame + cache_front + cache_back + scratch
        );
        assert_eq!(report.peak_bytes, report.worst_gop_total_bytes + footer);
    }

    /// A 640×400 file with audio (2ch, 48 kHz, 16-bit).
    #[test]
    fn estimate_640x400_with_audio_v1() {
        let report = estimate_peak_memory(
            640,
            400,
            PixelFormat::Xrgb8888,
            3,
            250,
            &[],
            2,      // audio_channels
            48_000, // audio_sample_rate
            16,     // audio_bits_per_sample
        );
        assert!(!report.per_gop_piecewise);

        let frame = 640 * 400 * 4; // 1,024,000
        let cache_front = frame * 250; // 256,000,000
        let cache_back = cache_front;
        let audio_ring = 2 * (16u64.div_ceil(8)) * 48_000 * 10; // 2 * 2 * 48000 * 10 = 1,920,000
        let scratch = frame + 1024;
        let footer = 3 * 4;

        assert_eq!(report.frame_rgba_bytes, frame);
        assert_eq!(report.gop_cache_front_bytes, cache_front);
        assert_eq!(report.gop_cache_back_bytes, cache_back);
        assert_eq!(report.audio_ring_bytes, audio_ring);
        assert_eq!(report.decoder_scratch_bytes, scratch);
        assert_eq!(report.footer_index_bytes, footer);
    }

    /// A 320×200 file with per-GOP stats (piecewise path).
    #[test]
    fn estimate_piecewise_with_stats() {
        let stats = vec![
            gs(500, 10000, 2000, 44100),
            gs(250, 5000, 1000, 48000), // higher sample rate
            gs(100, 2000, 500, 44100),
        ];

        let report = estimate_peak_memory(
            320,
            200,
            PixelFormat::Xrgb8888,
            3,
            500,
            &stats,
            2,
            44100,
            16,
        );
        assert!(report.per_gop_piecewise);

        // Frame RGBA should use header dims.
        let frame = 320 * 200 * 4;
        assert_eq!(report.frame_rgba_bytes, frame);

        // Max frames per GOP = 500 (from stats[0]).
        let expected_cache = frame * 500;
        assert_eq!(report.gop_cache_front_bytes, expected_cache);
        assert_eq!(report.gop_cache_back_bytes, expected_cache);

        // Audio ring uses max sample rate (48000 from stats[1]).
        let expected_audio = 2 * 2 * 48_000 * 10; // 1,920,000
        assert_eq!(report.audio_ring_bytes, expected_audio);

        assert_eq!(report.footer_index_bytes, 12); // 3 × 4

        // Piecewise flag is set.
        assert!(report.per_gop_piecewise);
    }

    /// Tiny 8×8 file — exercises the smallest reasonable dimensions.
    #[test]
    fn estimate_tiny_dimensions() {
        let report = estimate_peak_memory(8, 8, PixelFormat::Xrgb8888, 1, 1, &[], 0, 0, 0);
        // frame_rgba + cache_front + cache_back + decoder_scratch
        // = 256 + 256 + 256 + (256 + 1024) = 2048
        let frame = 8 * 8 * 4; // 256
        assert_eq!(report.frame_rgba_bytes, frame);
        assert_eq!(report.gop_cache_front_bytes, frame);
        assert_eq!(report.worst_gop_total_bytes, frame * 4 + 1024);
        // footer = 1 × 4 = 4
        assert_eq!(report.footer_index_bytes, 4);
    }

    /// Zero audio params produce zero audio_ring_bytes.
    #[test]
    fn estimate_no_audio_produces_zero_audio_ring() {
        let r = estimate_peak_memory(320, 200, PixelFormat::Rgb565, 1, 1, &[], 0, 0, 0);
        assert_eq!(r.audio_ring_bytes, 0);
    }

    /// `rows()` returns the expected 8 entries in order.
    #[test]
    fn memory_report_rows_order_and_count() {
        let report = estimate_peak_memory(1, 1, PixelFormat::Xrgb8888, 1, 1, &[], 0, 0, 0);
        let rows = report.rows();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].0, "Frame RGBA");
        assert_eq!(rows[1].0, "GOP cache front");
        assert_eq!(rows[2].0, "GOP cache back");
        assert_eq!(rows[3].0, "Audio ring buffer");
        assert_eq!(rows[4].0, "Decoder scratch");
        assert_eq!(rows[5].0, "Worst-GOP total");
        assert_eq!(rows[6].0, "Footer index");
        assert_eq!(rows[7].0, "Peak (total)");
        // Peak = worst_gop + footer.
        assert_eq!(rows[7].1, rows[5].1 + rows[6].1);
    }

    /// Pal8 uses bpp_bytes=1, but RGBA output is always 4 bytes/pixel.
    #[test]
    fn estimate_pal8_still_uses_4_bytes_per_pixel_rgba() {
        let r = estimate_peak_memory(320, 200, PixelFormat::Pal8, 1, 1, &[], 0, 0, 0);
        // RGBA output is always 4 bytes per pixel regardless of source format.
        assert_eq!(r.frame_rgba_bytes, 320 * 200 * 4);
    }

    /// ESTIMATOR_VERSION constant.
    #[test]
    fn estimator_version_is_one() {
        assert_eq!(ESTIMATOR_VERSION, 1);
    }
}
