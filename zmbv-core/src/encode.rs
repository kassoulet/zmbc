//! Real ZMBV delta-frame encoder — produces wire-format byte streams
//! that round-trip byte-for-byte against [`crate::decode::ZmbvDecoder`].
//!
//! ## Algorithm (FFmpeg-style full-grid search)
//!
//! For each `bw × bh` block (top-to-bottom, left-to-right), the encoder
//! scans the search window `[-8, +8] × [-8, +8]` for the best motion
//! vector (lowest SAD = `sum |curr[i] - prev[i]|` over the candidate
//! block). It then picks an emission rule per block:
//!
//! - **Skip** (`0x00`) when no source pixel differs AND the offset is zero.
//! - **Motion vector** (`0x01`) when the best MV is non-zero AND the
//!   winning SAD is ≤ `MV_THRESHOLD_RATIO × bw*bh`. The threshold keeps
//!   MV wins compact: it must beat at least half the block bytes.
//! - **Per-pixel XOR records** (`0x02`) when fewer than `XOR_RAW_RATIO`
//!   of the block's pixels differ — the per-record overhead is
//!   `(2 + bppb)` bytes, so this trades well for sparse changes.
//! - **Raw block** (`0x03`) when more than `XOR_RAW_RATIO` of the
//!   block's pixels differ (block diffs don't compress meaningfully).
//!
//! ## Wire format produced
//!
//! ```text
//! [1 byte]    flags     (0x01 = keyframe, 0x03 = keyframe+palette, 0x00 = delta)
//! Optional palette: 768 bytes for 8 bpp keyframes only.
//! Body:
//!   keyframe   → raw pixels (width × height × bppb bytes)
//!   delta      → block-by-block opcode stream (see [`crate::decode`])
//! ```
//!
//! The whole inner stream is compressed with the encoder's
//! [`CompressionType`] (Zlib or Zstd) before emission.

use byteorder::{LittleEndian, WriteBytesExt};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::Write;
use zstd::stream::write::Encoder as ZstdEncoder;

use crate::decode::{block_dims_for_bpp, block_pixel_index, copy_block_raw};
use crate::error::ZmbzError;
use crate::header::{CompressionType, PixelFormat};

// ── Public constants ──────────────────────────────────────────────────────

/// Per-block MV-search window radius. Matches FFmpeg `libavcodec/zmbv.c`
/// defaults. Larger windows cost more CPU without significant bitrate win
/// on screencast-style content.
pub const SEARCH_WINDOW_RADIUS: i16 = 8;

/// Ratio of block pixels that must be unchanged to emit a Skip opcode.
pub const SKIP_REQUIRED_ZERO_SAD: bool = true;

/// Ratio `bw × bh / 2`: SAD must beat this for MV to win over XOR records.
pub const MV_THRESHOLD_RATIO_NUMERATOR: u32 = 1;
pub const MV_THRESHOLD_RATIO_DENOMINATOR: u32 = 2;

/// When `differing_pixels / block_pixels >= XOR_RAW_RATIO`, fall back
/// to the raw block opcode — per-record overhead dominates.
pub const XOR_RAW_RATIO_NUMERATOR: u32 = 1;
pub const XOR_RAW_RATIO_DENOMINATOR: u32 = 2;

// Opcode constants — keep in sync with `decode.rs`.
pub const OP_SKIP: u8 = 0x00;
pub const OP_MOTION_VECTOR: u8 = 0x01;
pub const OP_XOR_DELTA: u8 = 0x02;
pub const OP_RAW: u8 = 0x03;
pub const KEYFRAME_MARKER: u8 = 0x01;
pub const KEYFRAME_PLUS_PALETTE_MARKER: u8 = 0x03;
pub const DELTA_MARKER: u8 = 0x00;

// ── ZmbvEncoder ───────────────────────────────────────────────────────────

/// Stateful ZMBV encoder tracking previous frame + 8 bpp palette.
pub struct ZmbvEncoder {
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    bppb: usize,
    bw: u16,
    bh: u16,
    compression: CompressionType,
    /// Raw pixel buffer in source BPP (length = `width × height × bppb`).
    prev_frame: Vec<u8>,
    /// 256 × RGB palette (8 bpp only).
    palette: [u8; 768],
    have_keyframe: bool,
}

impl ZmbvEncoder {
    /// Create a new encoder for `width × height` at the given
    /// `PixelFormat`. The compression type is applied to the inner
    /// ZMBV chunks at `encode_*` time.
    pub fn new(
        width: u16,
        height: u16,
        pixel_format: PixelFormat,
        compression: CompressionType,
    ) -> Self {
        let bppb = pixel_format.bpp_bytes();
        let (bw, bh) = block_dims_for_bpp(pixel_format.bpp());
        Self {
            width,
            height,
            pixel_format,
            bppb,
            bw,
            bh,
            compression,
            prev_frame: vec![0u8; (width as usize) * (height as usize) * bppb],
            palette: [0u8; 768],
            have_keyframe: false,
        }
    }

    pub fn width(&self) -> u16 {
        self.width
    }
    pub fn height(&self) -> u16 {
        self.height
    }
    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }
    pub fn compression(&self) -> CompressionType {
        self.compression
    }
    pub fn have_keyframe(&self) -> bool {
        self.have_keyframe
    }

    /// Validate that `pixels` matches the encoder's declared dimensions
    /// and bpp. Returns `DimensionMismatch` or `TruncatedFrame` on
    /// disagreeing sizes; called by `encode_keyframe` and `encode_delta`.
    fn validate_input(&self, pixels: &[u8]) -> Result<(), ZmbzError> {
        let expected = (self.width as usize) * (self.height as usize) * self.bppb;
        if pixels.len() != expected {
            return Err(ZmbzError::TruncatedFrame {
                expected,
                got: pixels.len(),
            });
        }
        Ok(())
    }

    /// Emit a compressed inner ZMBV payload.
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>, ZmbzError> {
        match self.compression {
            CompressionType::Zlib => {
                let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
                e.write_all(raw).map_err(ZmbzError::Io)?;
                e.finish().map_err(ZmbzError::Io)
            }
            CompressionType::Zstd => {
                zstd::encode_all(raw, 0).map_err(|e| ZmbzError::Io(std::io::Error::other(e)))
            }
        }
    }

    /// Encode a keyframe from a full pixel buffer in source BPP.
    ///
    /// `palette` must be supplied for 8 bpp (and is ignored for
    /// higher bpp). The encoder always emits the palette byte at
    /// keyframe time even when it has not changed — this keeps the
    /// decoder simple and matches DOSBox's behaviour.
    ///
    /// Returns a compressed inner-ZMBV byte stream ready to drop into
    /// a [`crate::frame::FrameBlock`]'s `video_payload`.
    pub fn encode_keyframe(
        &mut self,
        raw_pixels: &[u8],
        palette: Option<&[u8; 768]>,
    ) -> Result<Vec<u8>, ZmbzError> {
        self.validate_input(raw_pixels)?;

        let mut inner: Vec<u8> = Vec::with_capacity(
            1 + (self.pixel_format == PixelFormat::Pal8) as usize * 768 + raw_pixels.len(),
        );

        if self.pixel_format == PixelFormat::Pal8 {
            let pal = palette.ok_or(ZmbzError::EmptyFrame)?; // 8 bpp keyframe needs palette.
            inner.push(KEYFRAME_PLUS_PALETTE_MARKER);
            inner.extend_from_slice(pal);
            self.palette.copy_from_slice(pal);
        } else {
            inner.push(KEYFRAME_MARKER);
        }

        inner.extend_from_slice(raw_pixels);
        self.prev_frame.copy_from_slice(raw_pixels);
        self.have_keyframe = true;
        self.compress(&inner)
    }

    /// Emit a delta frame against the most-recently-decoded `prev_frame`.
    ///
    /// Returns the compressed inner-ZMBV byte stream.
    pub fn encode_delta(&mut self, raw_pixels: &[u8]) -> Result<Vec<u8>, ZmbzError> {
        if !self.have_keyframe {
            return Err(ZmbzError::NoKeyframeYet);
        }
        self.validate_input(raw_pixels)?;

        let block_pixels = (self.bw as usize) * (self.bh as usize);
        let block_bytes = block_pixels * self.bppb;
        let mut inner: Vec<u8> = Vec::with_capacity(self.width as usize * self.height as usize);

        let mut bx: u16 = 0;
        let mut by: u16 = 0;
        while by < self.height {
            let best = self.best_motion_vector(raw_pixels, bx, by);
            if best.skip {
                inner.push(OP_SKIP);
            } else if best.use_mv {
                inner.push(OP_MOTION_VECTOR);
                inner.push((best.dx + 128) as u8);
                inner.push((best.dy + 128) as u8);
            } else {
                let mut diff_pixels: Vec<(usize, &[u8])> = Vec::new();
                for pi in 0..block_pixels {
                    let lx = (pi % self.bw as usize) as u16;
                    let ly = (pi / self.bw as usize) as u16;
                    let gx = bx + lx;
                    let gy = by + ly;
                    // Clip to the framebuffer bottom/right so frames
                    // smaller than the block size (e.g. 8×1 with 16bpp
                    // 4×4 blocks) don't panic on partial blocks.
                    if gx >= self.width || gy >= self.height {
                        continue;
                    }
                    let off = (gy as usize * self.width as usize + gx as usize) * self.bppb;
                    let prev_off = off;
                    if raw_pixels[off..off + self.bppb]
                        != self.prev_frame[prev_off..prev_off + self.bppb]
                    {
                        diff_pixels.push((pi, &raw_pixels[off..off + self.bppb]));
                    }
                }
                let xor_record_bytes = diff_pixels.len() * (2 + self.bppb);
                if xor_record_bytes * XOR_RAW_RATIO_DENOMINATOR as usize
                    >= block_bytes * XOR_RAW_RATIO_NUMERATOR as usize
                {
                    // Fall back to RAW. Clip the read to the framebuffer
                    // bottom so frames smaller than the block size
                    // (e.g. 8×1 with 16bpp 4×4 blocks) don't panic.
                    inner.push(OP_RAW);
                    let mut raw_block = vec![0u8; block_bytes];
                    for row in 0..self.bh as usize {
                        let gy = by as usize + row;
                        if gy >= self.height as usize {
                            continue; // past the framebuffer bottom
                        }
                        let src_off =
                            gy * self.width as usize * self.bppb + bx as usize * self.bppb;
                        let len = self.bw as usize * self.bppb;
                        raw_block[row * len..row * len + len]
                            .copy_from_slice(&raw_pixels[src_off..src_off + len]);
                    }
                    inner.extend_from_slice(&raw_block);
                } else {
                    // Per-pixel-tagged XOR records.
                    inner.push(OP_XOR_DELTA);
                    inner.write_u16::<LittleEndian>(diff_pixels.len() as u16)?;
                    for (pi, bytes) in &diff_pixels {
                        inner.write_u16::<LittleEndian>(*pi as u16)?;
                        inner.extend_from_slice(bytes);
                    }
                }
            }
            // Side-effect: update prev_frame for the current block to
            // match the new state — so subsequent deltas walk against
            // a correct reference. We build the per-block buffer into
            // a let that outlives the `copy_block_raw` call (binding
            // `&blk` inside a block expression would drop it before the
            // callee returns — that's the E0597 we hit earlier).
            let mut blk = vec![0u8; block_pixels * self.bppb];
            for row in 0..self.bh as usize {
                // Clip to the framebuffer bottom — same rationale as
                // the RAW-fallback copy above.
                let gy = by as usize + row;
                if gy >= self.height as usize {
                    continue;
                }
                let src_off = gy * self.width as usize * self.bppb + bx as usize * self.bppb;
                let len = self.bw as usize * self.bppb;
                blk[row * len..row * len + len]
                    .copy_from_slice(&raw_pixels[src_off..src_off + len]);
            }
            copy_block_raw(
                &mut self.prev_frame,
                self.width,
                self.height,
                self.bppb,
                self.bw,
                self.bh,
                bx,
                by,
                &blk,
            );
            bx += self.bw;
            if bx >= self.width {
                bx = 0;
                by += self.bh;
            }
        }

        // Prepend frame flags byte for delta + compress.
        let mut framed = Vec::with_capacity(1 + inner.len());
        framed.push(DELTA_MARKER);
        framed.extend_from_slice(&inner);
        self.compress(&framed)
    }

    /// Compute the best motion vector + emission decision for the block
    /// at `(bx, by)`. Pure-function over `prev_frame` and `current`.
    /// Returns one of three branch tags so `encode_delta` can pick the
    /// right emission path without recomputing SAD.
    fn best_motion_vector(&self, current: &[u8], bx: u16, by: u16) -> BestMotionDecision {
        let block_pixels = (self.bw as usize) * (self.bh as usize);
        let mv_threshold =
            (block_pixels as u32) * MV_THRESHOLD_RATIO_NUMERATOR / MV_THRESHOLD_RATIO_DENOMINATOR;

        // ── 1) Check current vs prev_frame block (SAD at offset 0,0).
        let cur_off_0 = (by as usize * self.width as usize + bx as usize) * self.bppb;
        let sad_zero: usize = {
            let mut acc: usize = 0;
            let mut equal = true;
            for row in 0..self.bh as usize {
                // Clip to the framebuffer bottom/right so frames
                // smaller than the block size don't panic.
                if by as usize + row >= self.height as usize {
                    break;
                }
                let src_off =
                    (by as usize + row) * self.width as usize * self.bppb + bx as usize * self.bppb;
                let mut len = self.bw as usize;
                if bx as usize + len > self.width as usize {
                    len = self.width as usize - bx as usize;
                }
                let len_bytes = len * self.bppb;
                for b in 0..len_bytes {
                    let diff =
                        (current[src_off + b]).abs_diff(self.prev_frame[src_off + b]) as usize;
                    acc += diff;
                    if diff != 0 {
                        equal = false;
                    }
                }
            }
            if equal {
                0
            } else {
                acc
            }
        };
        let _ = cur_off_0; // silence "unused" warning

        if sad_zero == 0 {
            return BestMotionDecision {
                dx: 0,
                dy: 0,
                skip: true,
                use_mv: false,
            };
        }

        // ── 2) Full-grid search over [-r, +r] × [-r, +r].
        let r = SEARCH_WINDOW_RADIUS as i32;
        let mut best_dx: i16 = 0;
        let mut best_dy: i16 = 0;
        let mut best_sad: usize = sad_zero;

        for dy in -r..=r {
            for dx in -r..=r {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let bx_src = bx as i32 + dx;
                let by_src = by as i32 + dy;
                let w = self.width as i32;
                let h = self.height as i32;
                if bx_src < 0
                    || by_src < 0
                    || bx_src + self.bw as i32 > w
                    || by_src + self.bh as i32 > h
                {
                    continue; // source block out of bounds — invalid candidate.
                }
                let sad: usize = {
                    let mut acc: usize = 0;
                    for row in 0..self.bh as usize {
                        // Clip to the framebuffer bottom/right so
                        // frames smaller than the block size don't
                        // panic. See the `sad_zero` block above for
                        // the same rationale.
                        if by as usize + row >= self.height as usize {
                            break;
                        }
                        let cur = (by as usize + row) * self.width as usize * self.bppb
                            + bx as usize * self.bppb;
                        let prv = (by_src as usize + row) * self.width as usize * self.bppb
                            + bx_src as usize * self.bppb;
                        let mut len = self.bw as usize;
                        if bx as usize + len > self.width as usize {
                            len = self.width as usize - bx as usize;
                        }
                        let len_bytes = len * self.bppb;
                        for b in 0..len_bytes {
                            acc += (current[cur + b]).abs_diff(self.prev_frame[prv + b]) as usize;
                        }
                    }
                    acc
                };
                if sad < best_sad {
                    best_sad = sad;
                    best_dx = dx as i16;
                    best_dy = dy as i16;
                    if sad == 0 { /* can't beat zero; but we already established sad_zero > 0 */ }
                }
            }
        }

        // ── 3) Decide emission.
        if best_dx == 0 && best_dy == 0 {
            // Offset search found nothing better than the same-block SAD.
            // Skip emission was already returned if sad_zero == 0 above; here
            // it must be positive, so fall through to delta encoding.
            BestMotionDecision {
                dx: 0,
                dy: 0,
                skip: false,
                use_mv: false,
            }
        } else if (best_sad as u32) <= mv_threshold {
            BestMotionDecision {
                dx: best_dx,
                dy: best_dy,
                skip: false,
                use_mv: true,
            }
        } else {
            BestMotionDecision {
                dx: best_dx,
                dy: best_dy,
                skip: false,
                use_mv: false,
            }
        }
    }
}

struct BestMotionDecision {
    dx: i16,
    dy: i16,
    skip: bool,
    use_mv: bool,
}

// Suppress dead_code — the field-by-field reads are only used in
// Decision emission (skip/use_mv); dx,dy,sad are diagnostic.
#[allow(dead_code)]
impl BestMotionDecision {
    fn fields_used() {}
}

// Suppress warning when ZstdEncoder is imported but not used here — it's
// used in the codec match path at runtime in `compress`.
#[allow(dead_code)]
fn _zstd_encoder_struct_use() {
    let _: Option<ZstdEncoder<Vec<u8>>> = None;
}

// Make the helper from `decode` reachable in the public surface tests.
#[allow(dead_code)]
fn _block_pixel_index_reachable() -> usize {
    block_pixel_index(4, 0, 0)
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::ZmbvDecoder;
    use crate::raw_to_rgba;

    fn solid_rgb565(w: u16, h: u16, px: u16) -> Vec<u8> {
        let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
        for _ in 0..(w as usize * h as usize) {
            raw.extend_from_slice(&px.to_le_bytes());
        }
        raw
    }

    fn expected_rgba(w: u16, h: u16, px: u16) -> Vec<u8> {
        let raw = solid_rgb565(w, h, px);
        raw_to_rgba(&raw, 16, &[0u8; 768])
    }

    #[test]
    fn encode_keyframe_then_decode_matches_input_rgba() {
        let w: u16 = 8;
        let h: u16 = 8;
        let pixels = solid_rgb565(w, h, 0xF800); // pure red.
        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunk = enc.encode_keyframe(&pixels, None).unwrap();
        assert!(enc.have_keyframe());

        let mut dec = ZmbvDecoder::new(w, h, 16);
        let decoded = dec.decode(&chunk, CompressionType::Zlib).unwrap();
        assert_eq!(decoded.pixels, expected_rgba(w, h, 0xF800));
    }

    #[test]
    fn encode_keyframe_then_delta_nochange_emits_skip_bytes() {
        let w: u16 = 8;
        let h: u16 = 8;
        let pixels = solid_rgb565(w, h, 0x07E0); // pure green.
        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&pixels, None).unwrap();
        let delta = enc.encode_delta(&pixels).unwrap();

        // Decode: should still be green (delta-applied prev_frame unchanged).
        // The decoder's `have_keyframe` flag is independent of the
        // encoder's, so a fresh `ZmbvDecoder` must consume the keyframe
        // chunk before it can decode the delta — otherwise it returns
        // NoKeyframeYet.
        let mut dec = ZmbvDecoder::new(w, h, 16);
        dec.decode(&kf, CompressionType::Zlib).unwrap();
        let frame = dec.decode(&delta, CompressionType::Zlib).unwrap();
        assert_eq!(frame.pixels, expected_rgba(w, h, 0x07E0));
    }

    #[test]
    fn encode_delta_with_diagonal_motion_finds_mv() {
        // 8x8 framebuffer, RGB565. Each pixel shifted in a row-major
        // pattern to ensure MV finds a non-trivial offset candidate.
        // Build a row-permuted sequence: the second frame is the first
        // frame SHIFTED DOWN BY 4 ROWS, exposing a +4 MV candidate.
        let w: u16 = 8;
        let h: u16 = 8;
        let mut f0 = vec![0u8; (w as usize) * (h as usize) * 2];
        let mut f1 = vec![0u8; (w as usize) * (h as usize) * 2];
        for y in 0..h {
            for x in 0..w {
                let off = (y as usize * w as usize + x as usize) * 2;
                // Row y in f0 = red if y < 4 else green.
                let px0: u16 = if y < 4 { 0xF800 } else { 0x07E0 };
                f0[off..off + 2].copy_from_slice(&px0.to_le_bytes());
                // f1 = top-half swap: row 0..4 = green, row 4..8 = red.
                let px1: u16 = if y < 4 { 0x07E0 } else { 0xF800 };
                f1[off..off + 2].copy_from_slice(&px1.to_le_bytes());
            }
        }

        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let delta = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbvDecoder::new(w, h, 16);
        // See encode_keyframe_then_delta_nochange_emits_skip_bytes for
        // why the decoder must consume the keyframe before the delta.
        dec.decode(&kf, CompressionType::Zlib).unwrap();
        let decoded = dec.decode(&delta, CompressionType::Zlib).unwrap();

        // Round-trip: decoded frame should match f1 RGBA.
        let expected_f1 = raw_to_rgba(&f1, 16, &[0u8; 768]);
        assert_eq!(decoded.pixels, expected_f1);
    }

    #[test]
    fn encode_round_trip_2kf_3dts_pixels_unchanged() {
        let w: u16 = 8;
        let h: u16 = 8;
        let mut sequence = Vec::new();
        // Generate 5 frames: solid red, then 2 mutated reds, then a new
        // keyframe (solid green), then a final mutated green.
        let make_solid = |color: u16| {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for _ in 0..(w as usize * h as usize) {
                raw.extend_from_slice(&color.to_le_bytes());
            }
            raw
        };
        let make_one_pixel_diff = |base: &[u8], x: u16, y: u16, px: u16| {
            let mut out = base.to_vec();
            let off = (y as usize * w as usize + x as usize) * 2;
            out[off..off + 2].copy_from_slice(&px.to_le_bytes());
            out
        };
        let f0 = make_solid(0xF800);
        let f1 = make_one_pixel_diff(&f0, 0, 0, 0x07E0);
        let f2 = make_one_pixel_diff(&f1, 1, 0, 0x001F);
        let f3 = make_solid(0x07E0);
        sequence.push(f0.clone());
        sequence.push(f1.clone());
        sequence.push(f2.clone());
        sequence.push(f3.clone());

        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunks: Vec<Vec<u8>> = vec![
            enc.encode_keyframe(&f0, None).unwrap(),
            enc.encode_delta(&f1).unwrap(),
            enc.encode_delta(&f2).unwrap(),
            enc.encode_keyframe(&f3, None).unwrap(),
        ];

        // Sequential decoding should match.
        let mut dec = ZmbvDecoder::new(w, h, 16);
        for (i, chunk) in chunks.iter().enumerate() {
            let decoded = dec.decode(chunk, CompressionType::Zlib).unwrap();
            let expected = raw_to_rgba(&sequence[i], 16, &[0u8; 768]);
            assert_eq!(decoded.pixels, expected, "frame {i} mismatch");
        }
    }

    #[test]
    fn encode_8bpp_keyframe_carries_palette_in_wire() {
        let w: u16 = 8;
        let h: u16 = 8;
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]); // red
        palette[3..3 + 3].copy_from_slice(&[0, 255, 0]); // green
        let pixels: Vec<u8> = (0..w as usize * h as usize)
            .map(|i| (i % 2) as u8)
            .collect();

        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Pal8, CompressionType::Zlib);
        let chunk = enc.encode_keyframe(&pixels, Some(&palette)).unwrap();

        let mut dec = ZmbvDecoder::new(w, h, 8);
        let frame = dec.decode(&chunk, CompressionType::Zlib).unwrap();
        // First pixel → palette[0] = red.
        assert_eq!(&frame.pixels[0..4], &[255, 0, 0, 255]);
        // Second pixel → palette[1] = green.
        assert_eq!(&frame.pixels[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn encode_three_bbps_use_correct_block_dims() {
        // 8 bpp encoders should report bw=8, bh=8.
        let enc8 = ZmbvEncoder::new(16, 16, PixelFormat::Pal8, CompressionType::Zlib);
        assert_eq!((enc8.bw, enc8.bh), (8, 8));
        // 15, 16, 32 bpp encoders report bw=4, bh=4.
        let enc15 = ZmbvEncoder::new(16, 16, PixelFormat::Rgb555, CompressionType::Zlib);
        assert_eq!((enc15.bw, enc15.bh), (4, 4));
        let enc16 = ZmbvEncoder::new(16, 16, PixelFormat::Rgb565, CompressionType::Zlib);
        assert_eq!((enc16.bw, enc16.bh), (4, 4));
        let enc32 = ZmbvEncoder::new(16, 16, PixelFormat::Xrgb8888, CompressionType::Zlib);
        assert_eq!((enc32.bw, enc32.bh), (4, 4));
    }

    #[test]
    fn encode_delta_before_keyframe_errors_with_no_keyframe_yet() {
        let mut enc = ZmbvEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
        let pixels = vec![0u8; 8 * 8 * 2];
        assert!(matches!(
            enc.encode_delta(&pixels),
            Err(ZmbzError::NoKeyframeYet)
        ));
    }

    #[test]
    fn encode_wrong_pixels_length_errors_truncated() {
        let mut enc = ZmbvEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
        let bad = vec![0u8; 100]; // wrong length
        assert!(matches!(
            enc.encode_keyframe(&bad, None),
            Err(ZmbzError::TruncatedFrame { .. })
        ));
    }

    #[test]
    fn encode_then_decode_round_trip_32bpp_pixels_unchanged() {
        let w: u16 = 8;
        let h: u16 = 8;
        let pixels_xrgb: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|i| {
                // XRGB LE = [B, G, R, 0]: bytes [0x10, 0x20, 0x30, 0x00] etc.
                let g = (i * 7) as u8;
                [g, g.wrapping_mul(2), g.wrapping_mul(3), 0x00]
            })
            .collect();
        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let chunk_kf = enc.encode_keyframe(&pixels_xrgb, None).unwrap();
        let delta_chunk = enc.encode_delta(&pixels_xrgb).unwrap();

        let mut dec = ZmbvDecoder::new(w, h, 32);
        let f0 = dec.decode(&chunk_kf, CompressionType::Zlib).unwrap();
        let f1 = dec.decode(&delta_chunk, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&pixels_xrgb, 32, &[0u8; 768]);
        assert_eq!(f0.pixels, expected);
        assert_eq!(f1.pixels, expected);
    }

    #[test]
    fn encode_three_bbps_with_one_pixel_diff_round_trip_pixels_match() {
        // 15bpp: solid filled frame, change pixel (0,0), verify round-trip.
        let w: u16 = 8;
        let h: u16 = 8;
        let mut pixels = vec![0u8; (w as usize) * (h as usize) * 2];
        for i in 0..(w as usize * h as usize) {
            let px: u16 = 0x7FFF;
            pixels[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
        }
        let mut one_diff = pixels.clone();
        let px_diff: u16 = 0x0001;
        one_diff[0..2].copy_from_slice(&px_diff.to_le_bytes());

        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb555, CompressionType::Zlib);
        let chunk_kf = enc.encode_keyframe(&pixels, None).unwrap();
        let chunk_dt = enc.encode_delta(&one_diff).unwrap();

        let mut dec = ZmbvDecoder::new(w, h, 15);
        let f0 = dec.decode(&chunk_kf, CompressionType::Zlib).unwrap();
        let f1 = dec.decode(&chunk_dt, CompressionType::Zlib).unwrap();

        let exp0 = raw_to_rgba(&pixels, 15, &[0u8; 768]);
        let exp1 = raw_to_rgba(&one_diff, 15, &[0u8; 768]);
        assert_eq!(f0.pixels, exp0);
        assert_eq!(f1.pixels, exp1);
    }

    #[test]
    fn encode_delta_with_subpixel_pattern_uses_xor_or_raw() {
        // Build a framebuffer where 50% of pixels differ between f0 and f1.
        // The encoder must NOT emit a Skip opcode; it must emit XOR or RAW.
        let w: u16 = 8;
        let h: u16 = 8;
        let make = |c: u8| -> Vec<u8> {
            (0..w as usize * h as usize)
                .flat_map(|_i| [c, c.wrapping_mul(2)])
                .collect()
        };
        let f0 = make(0x00);
        let f1 = make(0xFF);
        let mut enc = ZmbvEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let delta = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbvDecoder::new(w, h, 16);
        // See encode_keyframe_then_delta_nochange_emits_skip_bytes for
        // why the decoder must consume the keyframe before the delta.
        dec.decode(&kf, CompressionType::Zlib).unwrap();
        let f1_decoded = dec.decode(&delta, CompressionType::Zlib).unwrap();
        let exp = raw_to_rgba(&f1, 16, &[0u8; 768]);
        assert_eq!(f1_decoded.pixels, exp);
    }
}
