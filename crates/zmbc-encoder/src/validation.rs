//! Validation + dimension helpers for the bin target.
//!
//! All helpers are `pub(crate)` so `streaming.rs`, `encode_one_gop.rs`,
//! and `pack.rs` can reach them via `crate::validation::*`. The
//! validation logic was previously inlined in
//! `zmbc-encoder/src/main.rs` and extracted here during the
//! REFACTOR.md Task #4 split (2026-07-20).
//!
//! Tests for each helper are colocated immediately below the function
//! they cover so future readers can jump straight from the helper to
//! its unit tests. The giant `mod tests` block at the bottom of
//! `main.rs` is intentionally NOT duplicated here — that block has
//! its own integration test scope that exercises everything through
//! `crate::*` at the main.rs level.
use std::io::Write;

use zmbc_core::PixelFormat;

use crate::ffmpeg::VideoProbe;

/// Known DOS display resolutions. Used by `detect_zoom` and the
/// content-based zoom detection to decide whether a source is already
/// at a native size or could be an integer zoom of a smaller base.
pub(crate) const DOS_RESOLUTIONS: [(u16, u16); 6] = [
    (320, 200),
    (320, 240),
    (320, 400),
    (360, 240),
    (640, 400),
    (640, 480),
];

// ── `detect_zoom` ─────────────────────────────────────────────────────────
//
// Detect if the source dimensions are an integer-scaled (zoomed)
// version of a common DOS resolution, and return the native
// (base_w, base_h) to rescale back to.
//
// Returns `None` when the source is already at native resolution
// or doesn't match any known DOS resolution. Only detects scale
// factors ≥ 2 (1× is native).
//
// A source that EXACTLY matches a DOS resolution is native and
// returns `None` — even if a smaller DOS resolution also divides
// it evenly (e.g. 640×400 matches 320×200 at 2×, but 640×400 is
// itself a DOS resolution, so it stays native).
//
// Common DOS resolutions checked:
// 320×200, 320×240, 320×400, 360×240, 640×400, 640×480
//
// §6.16 audit-spec exact-match-first ordering (locked by the
// `detect_zoom_tests` module below — the cecea33 regression where
// 640×400 was mis-detected as 320×200@2× is fenced by
// `detect_zoom_640_400_is_native_not_2x_of_320_200`).
//
// When `force_zoom` is `true`, the exact-match-first loop is
// skipped entirely and only the integer-zoom scan runs. This allows
// opt-in downscaling of native DOS resolutions like 640×400 → 320×200
// for local-content workflows where the user knows the source is a
// 2× capture of a 320×200 signal.
/// True if the supplied dimensions exactly match a known DOS resolution.
pub(crate) fn is_dos_resolution(width: u16, height: u16) -> bool {
    DOS_RESOLUTIONS
        .iter()
        .any(|&(w, h)| w == width && h == height)
}

pub(crate) fn detect_zoom(width: u16, height: u16, force_zoom: bool) -> Option<(u16, u16)> {
    // When `force_zoom` is true, skip the exact-match-first
    // loop so native DOS resolutions (e.g., 640×400) can still be
    // integer-zoomed down to a smaller base (e.g., 320×200).
    if !force_zoom {
        // A source that exactly matches a DOS resolution is native —
        // no rescaling needed, even if a smaller DOS resolution also
        // divides it evenly.
        for &(bw, bh) in &DOS_RESOLUTIONS {
            if width == bw && height == bh {
                return None;
            }
        }
    }
    // Otherwise, look for an integer zoom factor (≥ 2×). Process in
    // descending resolution order so larger base-res matches win
    // when multiple candidates divide the source evenly.
    for &(bw, bh) in DOS_RESOLUTIONS.iter().rev() {
        if width.is_multiple_of(bw) && height.is_multiple_of(bh) && width / bw == height / bh {
            let scale = width / bw;
            if scale >= 2 {
                return Some((bw, bh));
            }
        }
    }
    None
}

// ── Content-based integer-zoom detection ───────────────────────────────────
//
// The dimension-only `detect_zoom` cannot distinguish a true native
// DOS resolution (e.g., 640×400) from a 2× scaled capture of a smaller
// DOS resolution (e.g., 320×200). To resolve that ambiguity we sample
// decoded frames and look for N×N blocks of nearly-identical pixels.
//
// This module is used by `zmbc-encoder/src/streaming.rs` and is kept
// in `validation.rs` so both the desktop encoder and any future crate
// can share it.

/// RGB channel difference that still counts as "the same" pixel. This
/// absorbs mild re-compression artifacts while keeping the false-
/// positive rate low for native high-resolution content.
const ZOOM_CONTENT_TOLERANCE: u8 = 4;
/// Minimum fraction of uniform N×N blocks required to declare a frame
/// zoomed by factor N.
const ZOOM_UNIFORM_THRESHOLD: f64 = 0.95;
/// Minimum fraction of valid (non-solid) sample frames that must
/// agree on the same zoom factor for the vote to be accepted.
const ZOOM_VOTE_THRESHOLD: f64 = 0.50;

/// Per-GOP integer-zoom vote over ALL of a GOP's raw frames.
///
/// The streaming encoder cannot decide an ambiguous DOS resolution
/// (e.g. 640×400 — native, or a 2× capture of 320×200?) from a probe-time
/// sample: the capture may open with a solid intro and only later reveal
/// scaled content, and the answer can legitimately differ per GOP. So
/// when the encode loop seals a GOP, EVERY frame of that GOP is examined:
/// each non-solid frame is converted to RGBA and votes for its largest
/// uniform N×N block factor (see [`detect_zoom_content_frame`]); the
/// vote is resolved exactly like the batch sampler
/// ([`detect_zoom_content_from_rgba_frames`]) — a factor wins only with a
/// strict majority of the valid votes, ties toward the smaller factor.
///
/// `frames` are raw pixels in the stream's own layout (`bpp` bytes per
/// pixel per [`zmbc_core::PixelFormat::bpp`]); `palette` is only read for
/// 8bpp (pal8) frames. Solid frames abstain; an all-solid GOP (a long
/// intro/credits run) therefore votes `None` and keeps its source
/// resolution. The caller gates the result through
/// [`is_dos_resolution`] on the base dims and downscales when it holds.
pub(crate) fn gop_integer_zoom_factor(
    frames: &[Vec<u8>],
    width: usize,
    height: usize,
    bpp: u8,
    palette: Option<&[u8; 768]>,
) -> Option<usize> {
    let bppb = match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        _ => 4,
    };
    let frame_bytes = width * height * bppb;
    if frame_bytes == 0 {
        return None;
    }
    let palette = palette.unwrap_or(&[0u8; 768]);
    // Memory: the non-solid RGBA frames are all held simultaneously (up
    // to ~255 MiB at 640×400 × 255 frames) — within the pipeline's
    // documented ~2-GOP budget, and bounded by the GOP size. A future
    // streaming aggregation with a reused `raw_to_rgba_into` scratch
    // could bound this to one frame, at the cost of duplicating the
    // vote-resolution logic here.
    let mut rgba_frames: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
    for frame in frames {
        if frame.len() < frame_bytes {
            continue;
        }
        // Cheap raw pre-check: a frame that is uniform at the raw byte
        // level is certainly solid in RGBA too, and solid frames abstain
        // from the vote anyway — skip the conversion + full-frame scan
        // for intro/credits frames before the encoder is even asked.
        if raw_is_solid(frame, frame_bytes, bppb) {
            continue;
        }
        rgba_frames.push(zmbc_core::raw_to_rgba(frame, bpp, palette));
    }
    if rgba_frames.is_empty() {
        return None;
    }
    detect_zoom_content_from_rgba_frames(&rgba_frames, width, height)
}

/// Vote across several RGBA frames to determine an integer zoom factor.
///
/// Each non-solid frame contributes a zoom vote (`1` means native).
/// If a single zoom factor `N >= 2` wins with a strict majority of the
/// valid votes, that factor is returned.
pub(crate) fn detect_zoom_content_from_rgba_frames(
    frames: &[Vec<u8>],
    width: usize,
    height: usize,
) -> Option<usize> {
    let mut native_votes = 0usize;
    let mut zoom_votes: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut valid = 0usize;

    for frame in frames {
        if frame.len() < width * height * 4 {
            continue;
        }
        if is_solid_frame(frame, width, height) {
            continue;
        }
        valid += 1;

        match detect_zoom_content_frame(frame, width, height) {
            Some(n) if n >= 2 => {
                *zoom_votes.entry(n).or_insert(0) += 1;
            }
            _ => {
                native_votes += 1;
            }
        }
    }

    if valid == 0 {
        return None;
    }

    // If native content is the plurality, no zoom.
    if native_votes * 2 > valid {
        return None;
    }

    // Require a strict majority of all valid votes for a zoom factor.
    // Ties break toward the SMALLER zoom factor: the flat regions of a 2×
    // capture also look uniform at 4× (xtal_004's panels vote 4× but the
    // true zoom is 2×), so the smaller factor is the truthful reading.
    // Sorting by (count desc, factor asc) also makes the winner
    // deterministic — the previous `sort_by_key(Reverse(count))` left
    // ties to HashMap iteration order, which is nondeterministic across
    // runs and would flip the rescale decision for equally-voted inputs.
    let threshold = (valid as f64 * ZOOM_VOTE_THRESHOLD).ceil() as usize;
    let mut candidates: Vec<_> = zoom_votes.into_iter().collect();
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if let Some((n, count)) = candidates.first() {
        if *count >= threshold {
            return Some(*n);
        }
    }

    None
}

/// Analyze a single RGBA frame and return the largest integer zoom
/// factor `N` in `{4, 3, 2}` for which >95 % of N×N blocks are uniform.
fn detect_zoom_content_frame(pixels: &[u8], width: usize, height: usize) -> Option<usize> {
    for &n in &[4usize, 3, 2] {
        if !width.is_multiple_of(n) || !height.is_multiple_of(n) {
            continue;
        }
        let blocks_w = width / n;
        let blocks_h = height / n;
        let total_blocks = blocks_w * blocks_h;
        if total_blocks == 0 {
            continue;
        }

        let mut uniform = 0usize;
        for by in 0..blocks_h {
            for bx in 0..blocks_w {
                if block_is_uniform(pixels, width, bx * n, by * n, n) {
                    uniform += 1;
                }
            }
        }

        if (uniform as f64) / (total_blocks as f64) > ZOOM_UNIFORM_THRESHOLD {
            return Some(n);
        }
    }
    None
}

/// True if all pixels inside an N×N block differ from the block's
/// top-left pixel by no more than `ZOOM_CONTENT_TOLERANCE` in every
/// channel.
fn block_is_uniform(pixels: &[u8], width: usize, x0: usize, y0: usize, n: usize) -> bool {
    let stride = width * 4;
    let tl = y0 * stride + x0 * 4;
    let tl_r = pixels[tl];
    let tl_g = pixels[tl + 1];
    let tl_b = pixels[tl + 2];

    for dy in 0..n {
        for dx in 0..n {
            let idx = (y0 + dy) * stride + (x0 + dx) * 4;
            let r = pixels[idx];
            let g = pixels[idx + 1];
            let b = pixels[idx + 2];
            if r.max(tl_r) - r.min(tl_r) > ZOOM_CONTENT_TOLERANCE
                || g.max(tl_g) - g.min(tl_g) > ZOOM_CONTENT_TOLERANCE
                || b.max(tl_b) - b.min(tl_b) > ZOOM_CONTENT_TOLERANCE
            {
                return false;
            }
        }
    }
    true
}

/// A "solid" frame is one where every sampled pixel is within the
/// tolerance of the first sampled pixel. Solid frames are skipped so
/// they don't bias the vote toward a zoom factor.
///
/// This helper only operates on RGBA buffers (4 bytes per pixel) as
/// produced by the zoom-probe ffmpeg pipeline; other layouts are not
/// supported.
fn is_solid_frame(pixels: &[u8], _width: usize, _height: usize) -> bool {
    let first = &pixels[..4];
    let tolerance = ZOOM_CONTENT_TOLERANCE as usize;
    let pixel_count = pixels.len() / 4;
    if pixel_count == 0 {
        return true;
    }
    // Sample up to 32 pixels spread evenly across the frame.
    let step = (pixel_count / 32).max(1);
    for i in (0..pixel_count).step_by(step) {
        let chunk = &pixels[i * 4..i * 4 + 4];
        if (chunk[0].max(first[0]) - chunk[0].min(first[0])) as usize > tolerance
            || (chunk[1].max(first[1]) - chunk[1].min(first[1])) as usize > tolerance
            || (chunk[2].max(first[2]) - chunk[2].min(first[2])) as usize > tolerance
        {
            return false;
        }
    }
    true
}

/// Cheap "is this raw frame solid" pre-check over up to 32
/// sampled pixels in the frame's own byte layout, mirroring
/// [`is_solid_frame`]'s spread. Used to skip the RGBA conversion + full
/// block scan for obviously-solid frames (intros, credits, empty
/// screens) before the per-GOP zoom vote.
///
/// The comparison is BYTE-EXACT (tolerance 0): only a frame whose raw
/// bytes are identical across all samples is skipped, and byte-identical
/// raw pixels are certainly solid in RGBA, so skipping is exactly
/// equivalent to the RGBA solid-abstention. A tolerance on raw bytes
/// would NOT be equivalent — for rgb565 a 5-bit channel diff of 4
/// expands via bit-replication to an RGBA diff of ~32 (over the RGBA
/// check's tolerance), and for pal8 index diffs say nothing about
/// palette-colour distance — so tolerance-0 keeps the RGBA
/// [`is_solid_frame`] as the sole arbiter of near-solid frames.
fn raw_is_solid(raw: &[u8], frame_bytes: usize, bppb: usize) -> bool {
    let pixel_count = frame_bytes / bppb;
    if pixel_count == 0 {
        return true;
    }
    let first = &raw[..bppb];
    let step = (pixel_count / 32).max(1);
    for i in (0..pixel_count).step_by(step) {
        if &raw[i * bppb..i * bppb + bppb] != first {
            return false;
        }
    }
    true
}

// ── Content-based zoom detection unit tests ───────────────────────────────
#[cfg(test)]
mod zoom_content_tests {
    use super::detect_zoom_content_from_rgba_frames;

    fn make_native_rgba(width: usize, height: usize) -> Vec<u8> {
        // Checkerboard-ish pattern: every pixel is different from its
        // neighbours, so no 2×2 block is uniform.
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                pixels.push(((x * 17 + y * 31) & 0xFF) as u8);
                pixels.push(((x * 47 + y * 11) & 0xFF) as u8);
                pixels.push(((x * 73 + y * 53) & 0xFF) as u8);
                pixels.push(255);
            }
        }
        pixels
    }

    fn make_scaled_rgba(base_w: usize, base_h: usize, scale: usize) -> Vec<u8> {
        let mut base = Vec::with_capacity(base_w * base_h * 4);
        for y in 0..base_h {
            for x in 0..base_w {
                base.push(((x * 19 + y * 23) & 0xFF) as u8);
                base.push(((x * 41 + y * 29) & 0xFF) as u8);
                base.push(((x * 67 + y * 59) & 0xFF) as u8);
                base.push(255);
            }
        }

        let width = base_w * scale;
        let height = base_h * scale;
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let bx = x / scale;
                let by = y / scale;
                let off = (by * base_w + bx) * 4;
                pixels.push(base[off]);
                pixels.push(base[off + 1]);
                pixels.push(base[off + 2]);
                pixels.push(base[off + 3]);
            }
        }
        pixels
    }

    #[test]
    fn native_frame_is_not_detected_as_zoomed() {
        let frame = make_native_rgba(16, 16);
        assert_eq!(detect_zoom_content_from_rgba_frames(&[frame], 16, 16), None);
    }

    #[test]
    fn scaled_2x_frame_detected_as_2x() {
        let frame = make_scaled_rgba(4, 4, 2);
        assert_eq!(
            detect_zoom_content_from_rgba_frames(&[frame], 8, 8),
            Some(2)
        );
    }

    #[test]
    fn scaled_3x_frame_detected_as_3x() {
        let frame = make_scaled_rgba(4, 4, 3);
        assert_eq!(
            detect_zoom_content_from_rgba_frames(&[frame], 12, 12),
            Some(3)
        );
    }

    #[test]
    fn scaled_4x_frame_detected_as_4x() {
        let frame = make_scaled_rgba(4, 4, 4);
        assert_eq!(
            detect_zoom_content_from_rgba_frames(&[frame], 16, 16),
            Some(4)
        );
    }

    #[test]
    fn solid_frame_is_skipped_and_does_not_vote() {
        let native = make_native_rgba(8, 8);
        let solid = vec![128u8; 8 * 8 * 4];
        let frames = vec![solid, native];
        assert_eq!(detect_zoom_content_from_rgba_frames(&frames, 8, 8), None);
    }

    #[test]
    fn mixed_native_and_scaled_majority_wins() {
        let native = make_native_rgba(8, 8);
        let scaled = make_scaled_rgba(4, 4, 2);
        // 2 native + 3 scaled -> scaled wins majority.
        let frames = vec![
            scaled.clone(),
            scaled.clone(),
            scaled,
            native.clone(),
            native,
        ];
        assert_eq!(detect_zoom_content_from_rgba_frames(&frames, 8, 8), Some(2));
    }

    /// tie-break regression-lock: equal 2× and 4× vote counts must
    /// resolve deterministically toward the SMALLER factor. The flat
    /// regions of a 2× capture also look uniform at 4× (xtal_004's panels
    /// vote 4× while the true zoom is 2×), so 2 is the truthful reading.
    /// This pins the `sort_by(count desc, factor asc)` ordering — the old
    /// HashMap-iteration-order tie-break was nondeterministic and could
    /// flip the rescale decision run to run.
    #[test]
    fn equal_2x_and_4x_votes_break_toward_smaller_factor() {
        // Both frames are 16×16: the 2× frame is a scaled 8×8 base (2×2
        // blocks uniform → votes 2), the 4× frame a scaled 4×4 base
        // (4×4 blocks uniform → votes 4). Equal counts must break toward
        // the smaller factor — the truthful reading for a 2× capture
        // whose flat regions also look uniform at 4×.
        let scaled2 = make_scaled_rgba(8, 8, 2); // 16×16
        let scaled4 = make_scaled_rgba(4, 4, 4); // 16×16
        let frames = vec![
            scaled4.clone(),
            scaled2.clone(),
            scaled4.clone(),
            scaled2.clone(),
        ];
        assert_eq!(
            detect_zoom_content_from_rgba_frames(&frames, 16, 16),
            Some(2)
        );
    }

    /// a majority of 4× votes still wins as 4× — the tie-break
    /// only applies to equal counts, so genuinely-4×-scaled sources keep
    /// their true factor.
    #[test]
    fn majority_4x_votes_win_as_4x() {
        let scaled2 = make_scaled_rgba(8, 8, 2); // 16×16, votes 2
        let scaled4 = make_scaled_rgba(4, 4, 4); // 16×16, votes 4
        let frames = vec![
            scaled4.clone(),
            scaled4.clone(),
            scaled4.clone(),
            scaled2.clone(),
        ];
        assert_eq!(
            detect_zoom_content_from_rgba_frames(&frames, 16, 16),
            Some(4)
        );
    }
}

// ── per-GOP integer-zoom unit tests ────────────────────────────────
//
// `gop_integer_zoom_factor` votes over ALL frames of a GOP (raw byte
// layout, `bpp` bytes per pixel) instead of a probe-time sample. The
// builders below emit rgb565 (bpp 16) and pal8 (bpp 8) raw frames; the
// 640×400 dims mirror the xtal_004-style ambiguous DOS resolution.
#[cfg(test)]
mod gop_zoom_tests {
    use super::gop_integer_zoom_factor;

    const W: usize = 640;
    const H: usize = 400;

    /// rgb565 640×400 raw frame. When `scale` is 2, the frame is a
    /// nearest-neighbour 2× upscale of a 320×200 base pattern — every
    /// 2×2 block uniform (votes 2), 4×4 blocks non-uniform (gradient).
    /// When `scale` is 1 the pattern is native (nothing uniform).
    fn raw565(scale: usize) -> Vec<u8> {
        let mut raw = Vec::with_capacity(W * H * 2);
        for y in 0..H {
            for x in 0..W {
                let bx = x / scale;
                let by = y / scale;
                let r = ((bx * 19 + by * 23) % 32) as u16;
                let g = ((bx * 7 + by * 11) % 64) as u16;
                let b = ((bx * 13 + by * 17) % 32) as u16;
                let w = (r << 11) | (g << 5) | b;
                raw.extend_from_slice(&w.to_le_bytes());
            }
        }
        raw
    }

    fn solid565() -> Vec<u8> {
        vec![0u8; W * H * 2]
    }

    /// pal8 640×400 raw index frame. `scale` 2 upscales a 320×200 base
    /// index pattern (the palette is applied by `gop_integer_zoom_factor`).
    fn raw_pal8(scale: usize) -> Vec<u8> {
        let mut raw = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let bx = x / scale;
                let by = y / scale;
                raw.push(((bx * 31 + by * 17) % 256) as u8);
            }
        }
        raw
    }

    fn gray_palette() -> [u8; 768] {
        let mut p = [0u8; 768];
        for i in 0..256u16 {
            p[i as usize * 3] = i as u8;
            p[i as usize * 3 + 1] = i as u8;
            p[i as usize * 3 + 2] = i as u8;
        }
        p
    }

    /// An all-solid GOP (a long black intro) must abstain and vote None
    /// — the caller then keeps the source resolution.
    #[test]
    fn all_solid_gop_votes_none() {
        let frames = vec![solid565(), solid565(), solid565()];
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), None);
    }

    /// A GOP of genuinely-native 640×400 content must not be downscaled.
    #[test]
    fn native_content_gop_votes_none() {
        let frames = vec![raw565(1), raw565(1)];
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), None);
    }

    /// A GOP whose frames are all 2×-scaled content votes 2.
    #[test]
    fn scaled_content_gop_votes_2() {
        let frames = vec![raw565(2), raw565(2), raw565(2)];
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), Some(2));
    }

    /// The xtal_004 profile: a GOP that opens with solid black intro
    /// frames then reveals 2×-scaled content — the solid frames abstain
    /// and the content frames still carry a 2× majority.
    #[test]
    fn solid_intro_then_scaled_content_votes_2() {
        let mut frames: Vec<Vec<u8>> = vec![solid565(), solid565()];
        frames.extend([raw565(2), raw565(2), raw565(2)]);
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), Some(2));
    }

    /// A minority of native-content frames must not flip a scaled GOP.
    #[test]
    fn scaled_majority_beats_native_minority() {
        let mut frames = vec![raw565(1)];
        frames.extend([raw565(2), raw565(2), raw565(2)]);
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), Some(2));
    }

    /// pal8 frames vote through their palette (bpp 8 path): a 2×-scaled
    /// index pattern must still resolve to 2×.
    #[test]
    fn pal8_scaled_gop_votes_2_through_palette() {
        let palette = gray_palette();
        let frames = vec![raw_pal8(2), raw_pal8(2)];
        assert_eq!(
            gop_integer_zoom_factor(&frames, W, H, 8, Some(&palette)),
            Some(2)
        );
    }

    /// A frame that is solid at the raw byte level is skipped before the
    /// RGBA conversion — mixed with content frames the vote still lands.
    #[test]
    fn solid_frame_skipped_before_conversion() {
        let mut frames = vec![solid565(), raw565(1)];
        frames.extend([raw565(2), raw565(2)]);
        assert_eq!(gop_integer_zoom_factor(&frames, W, H, 16, None), Some(2));
    }
}

// ── `clip_to_block_aligned` ───────────────────────────────────────────────
//
// Floor-clip a (width, height) pair to the nearest multiple of the
// codec block size for that pixel format. Mirrors the existing
// width-side clipping in `zmbc-core/src/encode.rs` §3.2/R.6 — we
// extend it to height for dos transcode sources where
// `probe.height % bh != 0` (empirical failure case:
// `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511) with bh=4
// clips to 640×508, dropping 3 trailing rows).
//
// Floor semantics (lose pixels) rather than ceil (add black pad).
// Matches what DOSBox captures would do internally when capturing
// mode-X split-screen residue, avoids speculative content, and is
// the convention used for capture workflows. A future
// "preserve all source pixels, accept black padding" mode would
// invert the math here to a `+ bh - 1` rounding.
//
// Inputs that are already block-aligned pass through unchanged
// (`width - width % bw == width` when `width % bw == 0`).
pub(crate) fn clip_to_block_aligned(width: u16, height: u16, bw: u16, bh: u16) -> (u16, u16) {
    // Pin the precondition: `width % 0` would otherwise divide-by-zero
    // at the `is_multiple_of`-equivalent `% bw` check below, and the
    // `PixelFormat` enum is `non_exhaustive` — a future variant could
    // regress `zmbc_core::block_dims_for_bpp` to a (0, *). Don't pay
    // release-mode cost for this invariant.
    debug_assert!(bw > 0 && bh > 0, "block dims must be > 0; got {bw}x{bh}");
    (width - width % bw, height - height % bh)
}

// ── `validate_reencode_target` ────────────────────────────────────────────
//
// Defensive post-clip guard. The streaming `--from-video` path
// applies [`clip_to_block_aligned`] to the probed source dims BEFORE
// calling this function (mirrors the existing width-clip in
// `zmbc-core/src/encode.rs` §3.2/R.6, extended to height for non-DOS-res
// transcode sources like `avi-repack/no_003.mkv` / `stuff_002.mkv`
// (640×511 → 640×508)). By the time this function is called those
// clip adjustments have already been applied, so the check that
// follows is a belt-and-suspenders invariant — a future code path
// that bypasses the upstream clip would still get a clear error here
// instead of an encoder panic deep in the zlib/zstd decompressor.
// pal8 sources are unaffected (palettegen + paletteuse + luma sort +
// remap run end-to-end on every block-aligned dim).
pub(crate) fn validate_reencode_target(
    pf: PixelFormat,
    width: u16,
    height: u16,
) -> Result<(), String> {
    let (bw, bh) = zmbc_core::block_dims_for_bpp(pf.bpp());
    if !(width as usize).is_multiple_of(bw as usize)
        || !(height as usize).is_multiple_of(bh as usize)
    {
        return Err(format!(
            "dimensions {width}x{height} are not a multiple of the {bw}x{bh} codec block for \
             {pf:?}; upstream call site must apply `crate::clip_to_block_aligned` first \
             (see zmbc-encoder/src/streaming.rs §Block-align clip)"
        ));
    }
    Ok(())
}

// ── `validate_concat_inputs` ──────────────────────────────────────────────
//
// Reject `--from-video` batches whose inputs disagree on the wire-relevant
// header fields. Per ROADMAP §6.32 "Hard validation (fail fast, no silent
// coercion)". per-GOP variants — enabled by BOTH concat entry points
// (auto-detected `prefix_NNN` sequences and explicit `--concat`) — relaxes
// the three video-side checks below (resolution / pixel format / framerate)
// to a stderr warning, because heterogeneous values are representable inside
// ONE file. Audio stays strict in every mode: the container carries ONE
// audio stream for the whole file.
//
// - Width / height — in variants mode every input keeps its native
//   dimensions (header becomes the max, per-GOP `gop_width`/`gop_height`
//   carry each GOP's own); otherwise all inputs must probe to the same
//   dimensions, or pass `--loose-concat` to re-encode subsequent inputs to
//   the first input's dimensions.
// - Framerate — in variants mode mismatched rates are tolerated (each GOP
//   keeps its own frame cadence; the header states the first input's rate).
//   Otherwise an exact rational match on (`Framerate.num`, `Framerate.den`)
//   is required: `5012/100` and `50/1` are NOT equal under this check (they
//   round to the same `f64` but the header is `u32` × `u32`).
// - Pixel format — in variants mode each GOP keeps its native
//   [`PixelFormat`] (FLAG_PER_GOP_PIXEL_FORMAT + per-GOP `gop_pixel_format`
//   byte); otherwise every input must probe the same format.
// - Audio presence — every input has audio, or none do (a mixed batch is
//   rejected, the user can either add the missing track or `--no-audio`
//   to strip across the whole batch).
// - Audio codec / sample rate / channels — when both inputs have audio,
//   every probed field must match. Resampling or transcoding to a common
//   codec is an explicit non-goal for the first cut.
//
// Empty and single-element slices pass trivially (a 1-input concat is
// byte-identical to the existing single-file path; 0-input is unreachable
// from `run_encode_from_video`'s call site but accepted as a no-op so
// this helper is total).
pub(crate) fn validate_concat_inputs(
    probes: &[VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
    per_gop_variants: bool,
) -> Result<(), String> {
    validate_concat_inputs_with_writer(
        probes,
        input_paths,
        loose_concat,
        multi_res,
        per_gop_variants,
        &mut std::io::stderr(),
    )
}

pub(crate) fn validate_concat_inputs_with_writer<W: Write>(
    probes: &[VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
    per_gop_variants: bool,
    warn: &mut W,
) -> Result<(), String> {
    if probes.len() != input_paths.len() {
        return Err(format!(
            "validate_concat_inputs: probes.len() ({}) != input_paths.len() ({}); \
             internal invariant violated",
            probes.len(),
            input_paths.len()
        ));
    }
    if probes.len() < 2 {
        return Ok(());
    }
    // ── `--loose-concat` early-out ─────────────────────────────────
    // When the user opts into loose mode, the strict-equality check
    // is suppressed: `streaming.rs::run_encode_from_video` will
    // already force every input to the first input's spec via
    // per-input ffmpeg re-invocation (pix_fmt conversion,
    // nearest-neighbour scale, `-r` framerate coercion, audio
    // resampling to the first input's sample_rate / channels /
    // codec). We still emit a single stderr warning summarising the
    // coerced fields so a silent transcode doesn't sneak past
    // review. The warning is intentionally `eprintln!` (not
    // returned as `Err`) because loose_concat is opt-in: the user
    // already accepted the trade-off (frame drops/duplications on
    // framerate mismatch, audio resampling lossiness).
    if loose_concat {
        let first = &probes[0];
        let mut coerced: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for p in probes.iter().skip(1) {
            if p.width != first.width || p.height != first.height {
                coerced.insert("resolution");
            }
            if p.pixel_format != first.pixel_format {
                coerced.insert("pixel_format");
            }
            if p.framerate.num != first.framerate.num || p.framerate.den != first.framerate.den {
                coerced.insert("framerate");
            }
            if p.has_audio != first.has_audio {
                coerced.insert("has_audio");
            } else if p.has_audio {
                if p.audio_sample_rate != first.audio_sample_rate {
                    coerced.insert("audio_sample_rate");
                }
                if p.audio_channels != first.audio_channels {
                    coerced.insert("audio_channels");
                }
                if p.audio_codec != first.audio_codec {
                    coerced.insert("audio_codec");
                }
            }
        }
        if !coerced.is_empty() {
            let mut fields: Vec<&str> = coerced.into_iter().collect();
            fields.sort_unstable();
            writeln!(
                warn,
                "[zmbc-encoder] --loose-concat: {} input(s) re-encoded to first \
                 input's spec; coerced fields: {} (LOSSY: framerate coerce drops/duplicates \
                 frames, audio resampling is lossy, resolution scale may artefact)",
                probes.len() - 1,
                fields.join(", ")
            )
            .map_err(|e| format!("write loose-concat warning: {e}"))?;
        }
        return Ok(());
    }
    let first = &probes[0];
    let first_path = &input_paths[0];
    for (idx, (p, path)) in probes.iter().zip(input_paths.iter()).enumerate().skip(1) {
        // per-GOP variants: resolution, pixel format, and framerate
        // mismatches are all representable inside a single file — per-GOP
        // `gop_width`/`gop_height` (--multi-res), the per-GOP
        // `gop_pixel_format` byte (FLAG_PER_GOP_PIXEL_FORMAT), and
        // per-GOP frame cadence (the header states the first input's rate;
        // removed the old ffmpeg `-r` coercion). Both concat entry
        // points (auto sequences AND explicit `--concat`) therefore relax
        // those three to a single stderr warning instead of hard-rejecting.
        // Audio stays strict in all modes: the container carries ONE audio
        // stream (sample rate / channels / codec) for the whole file, so
        // audio specs must still match across all inputs.
        let mut relaxed: Vec<&str> = Vec::new();
        if !multi_res && (p.width != first.width || p.height != first.height) {
            if per_gop_variants {
                relaxed.push("resolution");
            } else {
                return Err(format!(
                    "--from-video concat: input {} ({}) is {}x{}, \
                     but input 1 ({}) is {}x{}; dimensions must match across all inputs \
                     (use --multi-res to keep each input's native resolution, or \
                     --loose-concat to re-encode to the first input's spec)",
                    idx + 1,
                    path,
                    p.width,
                    p.height,
                    first_path,
                    first.width,
                    first.height,
                ));
            }
        }
        if p.pixel_format != first.pixel_format {
            if per_gop_variants {
                relaxed.push("pixel_format");
            } else {
                return Err(format!(
                    "--from-video concat: input {} ({}) has pixel format {:?}, \
                     but input 1 ({}) is {:?}; pixel format must match across all inputs \
                     (only reachable with per_gop_variants=false — concat modes relax this via )",
                    idx + 1,
                    path,
                    p.pixel_format,
                    first_path,
                    first.pixel_format,
                ));
            }
        }
        if p.framerate.num != first.framerate.num || p.framerate.den != first.framerate.den {
            if per_gop_variants {
                relaxed.push("framerate");
            } else {
                return Err(format!(
                    "--from-video concat: input {} ({}) has framerate {}/{}, \
                     but input 1 ({}) is {}/{}; framerate must match exactly \
                     (rational num AND den, not float-equal)",
                    idx + 1,
                    path,
                    p.framerate.num,
                    p.framerate.den,
                    first_path,
                    first.framerate.num,
                    first.framerate.den,
                ));
            }
        }
        if per_gop_variants && !relaxed.is_empty() {
            writeln!(
                warn,
                "[zmbc-encoder] per-GOP variants: input {} ({}) differs from input 1 ({}): \
                 {} — each GOP keeps its own resolution + pixel format; mismatched framerates \
                 keep each GOP's own cadence (header states input 1's rate)",
                idx + 1,
                path,
                first_path,
                relaxed.join(", "),
            )
            .map_err(|e| format!("write per-GOP variants warning: {e}"))?;
        }
        if p.has_audio != first.has_audio {
            return Err(format!(
                "--from-video concat: input {} ({}) has_audio={}, \
                 but input 1 ({}) has_audio={}; the audio-presence flag must match \
                 — add audio to input 1 or strip with --no-audio across the whole batch",
                idx + 1,
                path,
                p.has_audio,
                first_path,
                first.has_audio,
            ));
        }
        if p.has_audio {
            if p.audio_sample_rate != first.audio_sample_rate {
                return Err(format!(
                    "--from-video concat: input {} ({}) has audio sample rate {} Hz, \
                     but input 1 ({}) is {} Hz; audio sample rate must match",
                    idx + 1,
                    path,
                    p.audio_sample_rate,
                    first_path,
                    first.audio_sample_rate,
                ));
            }
            if p.audio_channels != first.audio_channels {
                return Err(format!(
                    "--from-video concat: input {} ({}) has {} audio channels, \
                     but input 1 ({}) has {}; channel count must match",
                    idx + 1,
                    path,
                    p.audio_channels,
                    first_path,
                    first.audio_channels,
                ));
            }
            if p.audio_codec != first.audio_codec {
                return Err(format!(
                    "--from-video concat: input {} ({}) has audio codec {:?}, \
                     but input 1 ({}) is {:?}; audio codec must match \
                     (resampling or transcoding to a common codec is a follow-up)",
                    idx + 1,
                    path,
                    p.audio_codec,
                    first_path,
                    first.audio_codec,
                ));
            }
        }
    }
    Ok(())
}

// ── `clip_to_block_aligned` unit tests ────────────────────────────────────
//
// Locks the floor-clip semantics + the `width % bw == 0` pass-through
// so a future refactor that swaps floor for ceil (lossless but
// speculative black padding) can't silently regress the
// DOS-capture convention.
#[cfg(test)]
mod block_align_tests {
    use super::clip_to_block_aligned;

    #[test]
    fn aligned_dimensions_pass_through_unchanged() {
        // Both sides already on block boundary — no rows lost.
        assert_eq!(clip_to_block_aligned(640, 400, 4, 4), (640, 400));
        assert_eq!(clip_to_block_aligned(320, 200, 4, 4), (320, 200));
    }

    #[test]
    fn height_511_clips_to_508_for_xrgb8888_block_4() {
        // Empirical failure case from the §6.32 follow-ups:
        // `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511).
        // bh=4 ⟹ 511 - (511 % 4) = 511 - 3 = 508.
        assert_eq!(clip_to_block_aligned(640, 511, 4, 4), (640, 508));
    }

    #[test]
    fn width_side_clips_too_not_just_height() {
        // Symmetric: a 511-wide source would clip on the right edge.
        // 511 - (511 % 4) = 508.
        assert_eq!(clip_to_block_aligned(511, 200, 4, 4), (508, 200));
    }

    #[test]
    fn large_block_size_works_for_pal8_8bpp() {
        // Some pixel formats use a wider block (e.g. 8×4 for 32bpp).
        // Verify the helper is parametric in (bw, bh) — doesn't
        // hard-code 4×4.
        assert_eq!(clip_to_block_aligned(648, 513, 8, 4), (648, 512));
    }
}

// ── `validate_concat_inputs` unit tests (§6.32) ───────────────────────────
//
// `#[cfg(test)]` block immediately follows `validate_concat_inputs` so
// the table-driven tests are visible next to the function they cover.
// Each test name documents a specific branch of the validator; the
// `path(...)` and `mk_probe(...)` helpers construct synthetic
// `VideoProbe`s without going through `ffprobe_video` (so they run in
// `cargo test` without an ffmpeg/ffprobe dependency).
#[cfg(test)]
mod validate_concat_tests {
    use super::*;
    use zmbc_core::Framerate;

    fn mk_probe(
        fr: Framerate,
        pf: PixelFormat,
        has_audio: bool,
        rate: u32,
        ch: u8,
        codec: Option<&str>,
    ) -> VideoProbe {
        VideoProbe {
            width: 384,
            height: 272,
            framerate: fr,
            pixel_format: pf,
            has_audio,
            audio_sample_rate: rate,
            audio_channels: ch,
            container: None,
            pixel_format_str: None,
            duration_secs: 1.0,
            total_bitrate: None,
            audio_codec: codec.map(str::to_string),
        }
    }

    fn path(s: &str) -> String {
        s.to_string()
    }

    fn default_probe() -> VideoProbe {
        mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        )
    }

    #[test]
    fn empty_slice_passes() {
        assert!(
            validate_concat_inputs(&[], &[], false, false, false).is_ok(),
            "empty slice is a no-op"
        );
    }

    #[test]
    fn single_element_passes() {
        let probe = default_probe();
        assert!(
            validate_concat_inputs(&[probe], &[path("only.avi")], false, false, false).is_ok(),
            "single-element slice is byte-identical to the single-file path"
        );
    }

    #[test]
    fn two_identical_probes_pass() {
        let probe = default_probe();
        let probes = vec![probe.clone(), probe];
        let paths = vec![path("a.avi"), path("b.avi")];
        assert!(validate_concat_inputs(&probes, &paths, false, false, false).is_ok());
    }

    #[test]
    fn pixel_format_mismatch_rejects_and_names_both_files() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb555,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("pixel format"), "err names parameter: {err}");
        assert!(
            err.contains("b.avi") && err.contains("a.avi"),
            "err names both file paths so the user fixes the right input: {err}"
        );
    }

    #[test]
    fn framerate_num_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5000,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("framerate"), "err: {err}");
        assert!(
            err.contains("5012") && err.contains("5000"),
            "err exposes both numerators so the user can spot the diff: {err}"
        );
    }

    #[test]
    fn framerate_den_mismatch_rejects_implicit_rational_collisions() {
        // 50/1 and 5012/100 round to the same f64, but the header is
        // exact-rational (num AND den compared as u32). Validator
        // must reject.
        let a = mk_probe(
            Framerate { num: 50, den: 1 },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("framerate"),
            "exact-rational mismatch must be rejected even when floats round equal: {err}"
        );
    }

    #[test]
    fn has_audio_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("silent.avi"), path("loud.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("has_audio"), "err: {err}");
        assert!(
            err.contains("silent.avi") && err.contains("loud.avi"),
            "err: {err}"
        );
    }

    #[test]
    fn audio_sample_rate_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            44100,
            2,
            Some("aac"),
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("sample rate"), "err: {err}");
    }

    #[test]
    fn audio_channels_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            1,
            Some("aac"),
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("channel"), "err: {err}");
    }

    #[test]
    fn audio_codec_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("mp3"),
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("codec"), "err: {err}");
    }

    #[test]
    fn width_mismatch_rejects() {
        let a = default_probe();
        let mut b = default_probe();
        b.width = 768; // default_probe has width=384
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("384") && err.contains("768"),
            "err names both widths so the user can spot the diff: {err}"
        );
        assert!(
            err.contains("272"),
            "err still surfaces the unchanged height on a width mismatch: {err}"
        );
        assert!(
            err.contains("dimensions"),
            "err names the parameter class: {err}"
        );
        assert!(err.contains("b.avi"), "err names the offending file: {err}");
    }

    #[test]
    fn height_mismatch_rejects() {
        let a = default_probe();
        let mut b = default_probe();
        b.height = 480; // default_probe has height=272
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("272") && err.contains("480"),
            "err names both heights: {err}"
        );
        assert!(
            err.contains("384"),
            "err still surfaces the unchanged width on a height mismatch: {err}"
        );
        assert!(
            err.contains("dimensions"),
            "err names the parameter class: {err}"
        );
    }

    /// Three-input batch where only inputs 2 and 3 would mismatch —
    /// the loop short-circuits at probe[1] and the error names
    /// 1-based index 2 (probe[0] is index 1).
    #[test]
    fn three_input_batch_mismatch_at_second_input_reports_index_2() {
        let a = default_probe();
        let b = mk_probe(
            Framerate {
                num: 6000,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let c = a.clone();
        let err = validate_concat_inputs(
            &[a, b, c],
            &[path("a.avi"), path("b.avi"), path("c.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("input 2"),
            "1-based input index 2 = probe[1]; user-fixable: {err}"
        );
    }

    /// Probes/paths length invariant violation is a programmer error,
    /// not a mis-iteration. The error mentions "invariant" so a future
    /// grep for it surfaces the bug.
    #[test]
    fn mismatched_slice_lengths_returns_invariant_error() {
        let probe = default_probe();
        let err = validate_concat_inputs(&[probe], &[path("a"), path("b")], false, false, false)
            .unwrap_err();
        assert!(err.contains("invariant"), "err: {err}");
    }

    /// `--loose-concat` must accept mismatched inputs that would
    /// otherwise be hard-rejected, and it must emit a stderr warning
    /// naming the coerced fields so the user sees the lossy work
    /// being done on their behalf.
    #[test]
    fn loose_concat_mismatched_probes_passes_and_emits_warning() {
        let a = default_probe();
        let mut b = default_probe();
        b.width = 768;
        b.height = 544;
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            true,
            false,
            false,
            &mut buf,
        );
        assert!(result.is_ok(), "loose mode must accept mismatched inputs");
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("--loose-concat"),
            "warning must name the flag: {warning}"
        );
        assert!(
            warning.contains("resolution"),
            "warning must name the coerced field: {warning}"
        );
    }

    /// per-GOP variants: a pixel-format mismatch that would hard-reject
    /// in strict mode must pass with a stderr warning naming the relaxed
    /// field (each GOP carries its own `gop_pixel_format` byte under
    /// FLAG_PER_GOP_PIXEL_FORMAT).
    #[test]
    fn per_gop_variants_pixel_format_mismatch_passes_and_warns() {
        let a = default_probe();
        let mut b = default_probe();
        b.pixel_format = PixelFormat::Rgb555;
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            true,
            &mut buf,
        );
        assert!(
            result.is_ok(),
            "variants mode must accept a pixel-format mismatch"
        );
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("pixel_format"),
            "warning must name the relaxed field: {warning}"
        );
    }

    /// per-GOP variants: framerate mismatch passes (coerced to the
    /// first input's rate via ffmpeg `-r`), with a warning — unlike strict
    /// mode which hard-rejects on the exact rational.
    #[test]
    fn per_gop_variants_framerate_mismatch_passes_and_warns() {
        let a = default_probe();
        let mut b = default_probe();
        b.framerate = Framerate {
            num: 6000,
            den: 100,
        };
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            true,
            &mut buf,
        );
        assert!(
            result.is_ok(),
            "variants mode must accept a framerate mismatch"
        );
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("framerate"),
            "warning must name the relaxed field: {warning}"
        );
    }

    /// per-GOP variants: audio specs stay strict even in variants mode
    /// — the container carries ONE audio stream for the whole file, so a
    /// sample-rate mismatch must still hard-reject.
    #[test]
    fn per_gop_variants_audio_mismatch_still_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            44100,
            2,
            Some("aac"),
        );
        let err =
            validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false, true)
                .unwrap_err();
        assert!(err.contains("sample rate"), "err: {err}");
    }
}

// ── §6.16 `detect_zoom` regression-lock module ──────────────────────────
//
// Pins the "exact-match-first" ordering that cecea33 introduced to
// fix the regression where (640, 400) was detected as (320, 200) at
// 2× zoom and the encoder silently downscaled every XRGB8888
// xtal_004 frame to half its source resolution. Each test below
// would FAIL if the ordering were ever inverted back to
// "integer-zoom scan first, exact-match fallback".
//
// The 7 explicit cases match the audit spec + the (320, 240) and
// (360, 240) DOS_RES table-gap additions (REFACTOR.md Task #3
// follow-up, 2026-07-20). Each DOS_RES entry that is itself native
// (no zoom) returns None, plus one synthetic 2× multiplier that
// exercises the post-fix integer-zoom branch on the positive path
// (not just the exact-match negative path).
//
// Moved from `zmbc-encoder/src/main.rs ~line 2077` into this
// validation module during the REFACTOR.md Task #4 split
// (2026-07-20). The dedicated `mod tests` catch-all in main.rs:2154
// ALSO has bonus cases (`detect_zoom_two_pass_lookup`, 3× zoom,
// non-DOS resolution) — keeping both here is intentional symmetry
// with the §6.16 audit closure (REFACTOR.md Task #3 closeout).
#[cfg(test)]
mod detect_zoom_tests {
    use super::detect_zoom;

    /// 320×200 is itself a DOS native resolution (DOS_RES entry)
    /// — must NOT be zoom-detected. Locks the exact-match-first
    /// behavior on the most common DOS capture size.
    #[test]
    fn detect_zoom_320_200_is_native() {
        assert_eq!(detect_zoom(320, 200, false), None);
    }

    /// THE cecea33 regression: 640×400 is itself a DOS native
    /// resolution (DOS_RES entry). Pre-cecea33 this was detected as
    /// `Some((320, 200))` (an apparent 2× zoom of 320×200) and the
    /// encoder downscaled every XRGB8888 xtal_004 frame to 320×200.
    /// The exact-match-first ordering MUST short-circuit to None
    /// here — the canonical failure mode for the cecea33 fix.
    #[test]
    fn detect_zoom_640_400_is_native_not_2x_of_320_200() {
        assert_eq!(detect_zoom(640, 400, false), None);
    }

    /// 640×480 (VGA) is itself a DOS native resolution (DOS_RES
    /// entry). Exact-match-first MUST short-circuit to None.
    #[test]
    fn detect_zoom_640_480_is_native() {
        assert_eq!(detect_zoom(640, 480, false), None);
    }

    /// 320×400 is itself a DOS native resolution (DOS_RES entry).
    /// Exact-match-first MUST short-circuit to None. The aspect
    /// ratio (4:5) is non-standard — pins the height-side exact-
    /// match branch separately from the canonical 4:3 320×240.
    #[test]
    fn detect_zoom_320_400_is_native() {
        assert_eq!(detect_zoom(320, 400, false), None);
    }

    /// Synthetic 2× positive case: a source 1280×800 = 640×400 × 2
    /// must be detected as a 2× zoom so the encoder downsamples to
    /// native (640, 400) on write. This proves the post-fix
    /// integer-zoom branch still works on the positive path (not
    /// just the exact-match negative path the cecea33 fix was
    /// targeting). The (640, 400) base wins over (640, 480)
    /// because (640, 400) is iterated first in the descending-
    /// resolution scan.
    #[test]
    fn detect_zoom_synthetic_1280_800_is_2x_of_640_400() {
        assert_eq!(detect_zoom(1280, 800, false), Some((640, 400)));
    }

    /// 320×240 is itself a DOS native resolution (DOS_RES entry) —
    /// the classic DOS text-mode 80×25 cell-grid resolution.
    /// Exact-match-first MUST short-circuit to None. Note: this
    /// test pins the **exact-match-first branch** specifically,
    /// NOT the integer-zoom scan — a future refactor that removes
    /// (320, 240) from `DOS_RES` would still let this input
    /// return None (no scan candidate divides (320, 240) evenly
    /// at ≥ 2×), so this test does not catch regressions of the
    /// DOS_RES table itself.
    #[test]
    fn detect_zoom_320_240_is_native() {
        assert_eq!(detect_zoom(320, 240, false), None);
    }

    /// 360×240 is itself a DOS native resolution (DOS_RES entry) —
    /// the Atari-ST / Amiga low-resolution mode. Exact-match-first
    /// MUST short-circuit to None. Same limitation as
    /// `detect_zoom_320_240_is_native`: pins the exact-match-first
    /// branch only, not the DOS_RES table membership.
    #[test]
    fn detect_zoom_360_240_is_native() {
        assert_eq!(detect_zoom(360, 240, false), None);
    }

    /// `--force-integer-zoom` positive case. 640×400 is
    /// itself a DOS native resolution, but with `force_zoom=true`
    /// the exact-match-first loop is skipped and the integer-zoom
    /// scan detects it as a 2× zoom of 320×200.
    #[test]
    fn detect_zoom_640_400_forced_is_2x_of_320_200() {
        assert_eq!(
            detect_zoom(640, 400, true),
            Some((320, 200)),
            "force_zoom=true must bypass exact-match and detect 2× zoom"
        );
    }

    /// `--force-integer-zoom` on a non-zoomable resolution.
    /// 640×480 forced still returns None because no DOS resolution
    /// divides it evenly at ≥ 2× (320×240 = 2×, but that's also
    /// a DOS_RES entry — 640×480 / 320×240 = 2, so it IS
    /// detectable. Actually 640/320=2, 480/240=2, so this SHOULD
    /// work. Let's verify: 640×480 with force_zoom → should detect
    /// as 2× of 320×240.
    #[test]
    fn detect_zoom_640_480_forced_is_2x_of_320_240() {
        assert_eq!(
            detect_zoom(640, 480, true),
            Some((320, 240)),
            "force_zoom=true: 640×480 is 2× of 320×240"
        );
    }

    /// non-DOS resolution with force_zoom should still
    /// behave the same as without force_zoom — the flag only
    /// affects the exact-match-first loop, not the integer-zoom
    /// scan itself.
    #[test]
    fn detect_zoom_non_dos_resolution_unchanged_by_force_zoom() {
        // 800×600 is not a DOS_RES entry, so force_zoom has no effect.
        assert_eq!(
            detect_zoom(800, 600, false),
            None,
            "non-DOS resolution: not zoomable"
        );
        assert_eq!(
            detect_zoom(800, 600, true),
            None,
            "non-DOS resolution: force_zoom has no effect"
        );
        // 1280×1024 = 640×512 (not a DOS_RES) or 320×256 (not a DOS_RES)
        assert_eq!(
            detect_zoom(1280, 1024, false),
            None,
            "no candidate divides 1280×1024 evenly"
        );
        assert_eq!(
            detect_zoom(1280, 1024, true),
            None,
            "no candidate divides 1280×1024 evenly even with force_zoom"
        );
    }
}
