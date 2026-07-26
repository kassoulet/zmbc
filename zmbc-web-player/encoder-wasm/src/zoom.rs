//! Content-based integer zoom detection.
//!
//! Used by the web encoder to detect pre-scaled captures (e.g., a 640×400
//! video that is actually a 2× scaled 320×200 source). The algorithm
//! samples decoded RGBA frames and looks for N×N blocks of nearly
//! identical pixels.

const ZOOM_CONTENT_TOLERANCE: u8 = 4;
const ZOOM_UNIFORM_THRESHOLD: f64 = 0.95;
const ZOOM_VOTE_THRESHOLD: f64 = 0.50;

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
        if is_solid_frame(frame) {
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

    if native_votes * 2 > valid {
        return None;
    }

    let threshold = (valid as f64 * ZOOM_VOTE_THRESHOLD).ceil() as usize;
    let mut candidates: Vec<_> = zoom_votes.into_iter().collect();
    candidates.sort_by_key(|b| std::cmp::Reverse(b.1));
    if let Some((n, count)) = candidates.first() {
        if *count >= threshold {
            return Some(*n);
        }
    }

    None
}

/// Analyze a single RGBA frame and return the largest integer zoom
/// factor `N` in `{4, 3, 2}` for which >95 % of N×N blocks are uniform.
pub fn detect_zoom_content_frame(pixels: &[u8], width: usize, height: usize) -> Option<usize> {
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

fn is_solid_frame(pixels: &[u8]) -> bool {
    let first = &pixels[..4];
    let tolerance = ZOOM_CONTENT_TOLERANCE as usize;
    let pixel_count = pixels.len() / 4;
    if pixel_count == 0 {
        return true;
    }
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
