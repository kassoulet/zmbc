//! Content-based integer zoom detection.
//!
//! Used by both ZMBC encoders (the native `zmbc-encoder` and the WASM
//! `zmbc-encoder-wasm`) to detect pre-scaled captures (e.g., a 640×400
//! video that is actually a 2× scaled 320×200 source). This module is
//! the single source of truth for the detector — the encoders no longer
//! carry their own copies, so a fix here (like the deterministic
//! tie-break below) applies to both paths at once.
//!
//! Two entry points share the same vote core:
//! - [`detect_zoom_content_from_rgba_frames`] — vote over already-decoded
//!   RGBA frames (the historical ffmpeg-sampler shape).
//! - [`gop_integer_zoom_factor`] — vote over ALL raw frames of one GOP in
//!   the stream's own byte layout (per-GOP detection: the zoom
//!   decision cannot be made from a probe-time sample, because a capture
//!   may open with a solid intro and the answer can differ per GOP).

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

/// Known DOS display resolutions. Used by `detect_zoom` and the
/// content-based zoom detection to decide whether a source is already
/// at a native size or could be an integer zoom of a smaller base.
pub const DOS_RESOLUTIONS: [(u16, u16); 6] = [
    (320, 200),
    (320, 240),
    (320, 400),
    (360, 240),
    (640, 400),
    (640, 480),
];

/// True if the supplied dimensions exactly match a known DOS resolution.
pub fn is_dos_resolution(width: u16, height: u16) -> bool {
    DOS_RESOLUTIONS
        .iter()
        .any(|&(w, h)| w == width && h == height)
}

/// True if `(width, height)` is a plausible *native* size to downscale a
/// zoomed capture to: either a known DOS resolution or at least a minimum
/// capture size.
///
/// The content vote alone cannot tell a true integer zoom from a frame that
/// is merely mostly flat — uniform blocks pass at 4× for any flat content —
/// so a base the vote lands on is only trusted when it is a size a capture
/// plausibly uses. This is what keeps a 4× vote on flat 640×400 content from
/// rescaling to 160×100, while still admitting non-DOS bases such as
/// 800×600 → 400×300.
///
/// ponytail: the 256×192 floor is a heuristic, not a codec rule; raise it or
/// replace with a known-resolution table if a real capture is mis-scaled.
pub fn is_plausible_zoom_base(width: u16, height: u16) -> bool {
    is_dos_resolution(width, height) || (width >= 256 && height >= 192)
}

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
// Exact-match-first ordering (locked by the
// `detect_zoom_tests` module below — the cecea33 regression where
// 640×400 was mis-detected as 320×200@2× is fenced by
// `detect_zoom_640_400_is_native_not_2x_of_320_200`).
//
// When `force_zoom` is `true`, the exact-match-first loop is
// skipped entirely and only the integer-zoom scan runs. This allows
// opt-in downscaling of native DOS resolutions like 640×400 → 320×200
// for local-content workflows where the user knows the source is a
// 2× capture of a 320×200 signal.
pub fn detect_zoom(width: u16, height: u16, force_zoom: bool) -> Option<(u16, u16)> {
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

/// Per-GOP integer-zoom vote over ALL of a GOP's raw frames.
///
/// The streaming encoders cannot decide an ambiguous DOS resolution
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
pub fn gop_integer_zoom_factor(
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
pub fn detect_zoom_content_from_rgba_frames(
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

/// Integer scale factor of ONE decoded keyframe, for the streaming AV1
/// encoders.
///
/// Those encoders cannot vote over a whole GOP: they pull one frame at a time
/// and must know a frame's size before encoding it. A keyframe is the only
/// frame they can inspect in time, so the scan is keyframe-only — call this
/// per keyframe and keep the smallest factor the file's keyframes expose.
///
/// Unlike the `.zmbc` path's [`gop_integer_zoom_factor`] this applies to
/// **any** source size: there is no DOS-resolution whitelist, so an 800×600
/// capture that is really 400×300 is detected like a 640×400 one that is
/// really 320×200. What it does keep is a sanity bound on the *result*: a
/// factor is only reported when the base it implies is a size a capture could
/// plausibly use ([`is_plausible_zoom_base`]). Without it the largest passing
/// factor wins on flat content — a blocky 320×240 screen is 100 % uniform at
/// 4× — and a rendition at 80×60 is not a rescue of that capture, it is its
/// destruction. 320×240 is therefore native (its 2× and 4× bases are too
/// small to be framebuffers), while 640×480 → 320×240 and 1280×960 → 320×240
/// are detected.
///
/// Solid keyframes abstain outright: an all-black or all-blue screen is
/// trivially uniform at every factor and says nothing about the capture.
pub fn keyframe_integer_scale(pixels: &[u8], width: usize, height: usize) -> Option<usize> {
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return None;
    }
    if is_solid_frame(pixels, width, height) {
        return None;
    }
    // Largest factor first, as in `detect_zoom_content_frame`, but only bases
    // a framebuffer could actually be: the 4× reading of a 2×-uniform 640×400
    // keyframe lands on 160×100 and is skipped rather than believed.
    for &n in &[4usize, 3, 2] {
        if !width.is_multiple_of(n) || !height.is_multiple_of(n) {
            continue;
        }
        if !is_plausible_zoom_base((width / n) as u16, (height / n) as u16) {
            continue;
        }
        if frame_uniform_fraction(pixels, width, height, n) > ZOOM_UNIFORM_THRESHOLD {
            return Some(n);
        }
    }
    None
}

/// Nearest-neighbour downscale of an RGBA frame by an integer `factor`.
///
/// `factor` must divide both dimensions (the detector only reports such
/// factors); the top-left pixel of each `factor × factor` block is kept, which
/// is exact for a nearest-neighbour upscale and never blends unrelated pixels.
///
pub fn integer_downscale_rgba(src: &[u8], width: usize, height: usize, factor: usize) -> Vec<u8> {
    if factor < 2
        || width == 0
        || height == 0
        || !width.is_multiple_of(factor)
        || !height.is_multiple_of(factor)
        || src.len() < width * height * 4
    {
        return src.to_vec();
    }
    let dst_w = width / factor;
    let dst_h = height / factor;
    let mut dst = Vec::with_capacity(dst_w * dst_h * 4);
    for y in 0..dst_h {
        let row = y * factor * width * 4;
        for x in 0..dst_w {
            let at = row + x * factor * 4;
            dst.extend_from_slice(&src[at..at + 4]);
        }
    }
    dst
}

/// Analyze a single RGBA frame and return the largest integer zoom
/// factor `N` in `{4, 3, 2}` for which >95 % of N×N blocks are uniform.
fn detect_zoom_content_frame(pixels: &[u8], width: usize, height: usize) -> Option<usize> {
    [4usize, 3, 2]
        .into_iter()
        .find(|&n| frame_uniform_fraction(pixels, width, height, n) > ZOOM_UNIFORM_THRESHOLD)
}

/// Fraction of the frame's `n × n` blocks that are uniform (0 when `n` does
/// not tile the frame).
fn frame_uniform_fraction(pixels: &[u8], width: usize, height: usize, n: usize) -> f64 {
    if n == 0 || !width.is_multiple_of(n) || !height.is_multiple_of(n) {
        return 0.0;
    }
    let blocks_w = width / n;
    let blocks_h = height / n;
    let total_blocks = blocks_w * blocks_h;
    if total_blocks == 0 {
        return 0.0;
    }
    let mut uniform = 0usize;
    for by in 0..blocks_h {
        for bx in 0..blocks_w {
            if block_is_uniform(pixels, width, bx * n, by * n, n) {
                uniform += 1;
            }
        }
    }
    (uniform as f64) / (total_blocks as f64)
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
/// produced by the ffmpeg/raw-to-RGBA pipeline; other layouts are not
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
    use super::{
        detect_zoom_content_from_rgba_frames, integer_downscale_rgba, is_plausible_zoom_base,
        keyframe_integer_scale,
    };

    #[test]
    fn plausible_zoom_base_accepts_dos_and_large_non_dos_but_rejects_tiny() {
        assert!(is_plausible_zoom_base(320, 200), "DOS resolution");
        assert!(is_plausible_zoom_base(400, 300), "800×600 → 400×300");
        assert!(
            is_plausible_zoom_base(256, 192),
            "exactly at the plausibility floor"
        );
        assert!(
            !is_plausible_zoom_base(160, 100),
            "a 4× vote on flat 640×400 must not shrink to 160×100"
        );
        assert!(!is_plausible_zoom_base(200, 150), "just below the floor");
    }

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

    // ── keyframe_integer_scale (the AV1 encoders' keyframe-only scan) ──

    #[test]
    fn keyframe_scan_detects_scaled_content_at_any_size() {
        // No DOS-resolution whitelist: 800×600 is not a DOS mode, yet a
        // capture of a 400×300 framebuffer is recognised as 2×.
        let frame = make_scaled_rgba(400, 300, 2);
        assert_eq!(keyframe_integer_scale(&frame, 800, 600), Some(2));
        let frame = make_scaled_rgba(320, 200, 3);
        assert_eq!(keyframe_integer_scale(&frame, 960, 600), Some(3));
        let frame = make_scaled_rgba(320, 240, 4);
        assert_eq!(keyframe_integer_scale(&frame, 1280, 960), Some(4));
    }

    #[test]
    fn keyframe_scan_stops_at_the_smallest_plausible_base() {
        // 4×-uniform content of a 160×100 framebuffer on a 640×400 capture:
        // 160×100 is not a framebuffer, so the truthful 2× base wins.
        let frame = make_scaled_rgba(160, 100, 4);
        assert_eq!(keyframe_integer_scale(&frame, 640, 400), Some(2));
    }

    #[test]
    fn keyframe_scan_never_shrinks_below_a_framebuffer() {
        // A blocky 320×240 screen is uniform at 2× and 4×; coding it at
        // 80×60 would destroy it, so the scan reports nothing and the frame
        // stays native.
        let frame = make_scaled_rgba(80, 60, 4);
        assert_eq!(keyframe_integer_scale(&frame, 320, 240), None);
        let frame = make_scaled_rgba(160, 120, 2);
        assert_eq!(keyframe_integer_scale(&frame, 320, 240), None);
    }

    #[test]
    fn keyframe_scan_reports_native_content_as_none() {
        let frame = make_native_rgba(64, 48);
        assert_eq!(keyframe_integer_scale(&frame, 64, 48), None);
    }

    #[test]
    fn keyframe_scan_abstains_on_solid_frames() {
        // Every solid frame is 100 % uniform at 4× — it must say nothing
        // rather than shrink the whole file to a quarter of its size.
        let solid = vec![128u8; 640 * 400 * 4];
        assert_eq!(keyframe_integer_scale(&solid, 640, 400), None);
        let black = vec![0u8; 800 * 600 * 4];
        assert_eq!(keyframe_integer_scale(&black, 800, 600), None);
    }

    #[test]
    fn keyframe_scan_ignores_short_or_empty_buffers() {
        let frame = make_scaled_rgba(4, 4, 2);
        assert_eq!(keyframe_integer_scale(&frame, 8, 9), None);
        assert_eq!(keyframe_integer_scale(&[], 0, 0), None);
    }

    #[test]
    fn downscale_keeps_the_top_left_pixel_of_each_block() {
        // 4×2 → 2×1: pixels (0,0) and (2,0) survive untouched.
        let mut src = Vec::new();
        for value in 1..=8u8 {
            src.extend_from_slice(&[value, value, value, 255]);
        }
        let out = integer_downscale_rgba(&src, 4, 2, 2);
        assert_eq!(out.len(), 2 * 4, "2 pixels × RGBA");
        assert_eq!(&out[0..4], &[1, 1, 1, 255]);
        assert_eq!(&out[4..8], &[3, 3, 3, 255]);
    }

    #[test]
    fn downscale_reverses_a_nearest_neighbour_upscale_exactly() {
        for factor in [2usize, 3, 4] {
            let base = make_scaled_rgba(7, 5, 1);
            let scaled = make_scaled_rgba(7, 5, factor);
            let back = integer_downscale_rgba(&scaled, 7 * factor, 5 * factor, factor);
            assert_eq!(back, base, "factor {factor}");
        }
    }

    #[test]
    fn downscale_is_a_no_op_for_unusable_factors() {
        let src = make_scaled_rgba(4, 4, 2);
        // A factor of 1 is native, and 5 does not divide the width.
        assert_eq!(integer_downscale_rgba(&src, 8, 8, 1), src);
        assert_eq!(integer_downscale_rgba(&src, 8, 8, 5).len(), src.len());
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

    /// Tie-break regression-lock: equal 2× and 4× vote counts must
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

    /// A majority of 4× votes still wins as 4× — the tie-break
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

// ── Per-GOP integer-zoom unit tests ──────────────────────────────────────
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

// ── `detect_zoom` regression-lock module ────────────────────────────────
//
// Pins the "exact-match-first" ordering that cecea33 introduced to
// fix the regression where (640, 400) was detected as (320, 200) at
// 2× zoom and the encoder silently downscaled every XRGB8888
// xtal_004 frame to half its source resolution. Each test below
// would FAIL if the ordering were ever inverted back to
// "integer-zoom scan first, exact-match fallback".
//
// The 7 explicit cases cover the original spec + the (320, 240) and
// (360, 240) DOS_RES table-gap additions. Each DOS_RES entry that is itself native
// (no zoom) returns None, plus one synthetic 2× multiplier that
// exercises the post-fix integer-zoom branch on the positive path
// (not just the exact-match negative path).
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

    /// `--force-integer-zoom` on a zoomable DOS resolution.
    /// 640×480 forced detects as 2× of 320×240.
    #[test]
    fn detect_zoom_640_480_forced_is_2x_of_320_240() {
        assert_eq!(
            detect_zoom(640, 480, true),
            Some((320, 240)),
            "force_zoom=true: 640×480 is 2× of 320×240"
        );
    }

    /// Non-DOS resolution with force_zoom should still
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
