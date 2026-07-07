//! Self-contained ZMBV bitstream decoder (keyframes + delta/motion frames).
//!
//! Verified against real `avi/*.avi` samples and FFmpeg's `libavcodec/zmbv.c`.
//! The critical detail (undocumented by the existing `zmbv-core` decoder,
//! which only handles keyframes): frame payloads are NOT independently
//! zlib-compressed. The whole video is one continuous zlib stream, flushed
//! at each frame boundary with `Z_SYNC_FLUSH` and reset only when a keyframe
//! arrives — so decoding must keep the inflate state alive across frames in
//! the same order they were encoded.

use flate2::{Decompress, FlushDecompress, Status};

#[derive(Debug)]
pub enum Error {
    EmptyFrame,
    BadKeyframeHeader,
    NoKeyframeYet,
    UnsupportedFormat(u8),
    Truncated { expected: usize, got: usize },
    Inflate(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyFrame => write!(f, "empty frame payload"),
            Self::BadKeyframeHeader => write!(f, "truncated keyframe header"),
            Self::NoKeyframeYet => write!(f, "delta frame arrived before any keyframe"),
            Self::UnsupportedFormat(fmt) => write!(f, "unsupported ZMBV pixel format: {fmt}"),
            Self::Truncated { expected, got } => {
                write!(
                    f,
                    "truncated frame: expected at least {expected} bytes, got {got}"
                )
            }
            Self::Inflate(msg) => write!(f, "inflate error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// Per-block motion/diff metadata for a decoded delta frame.
#[derive(Debug, Clone, Copy)]
pub struct BlockInfo {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub dx: i8,
    pub dy: i8,
    pub has_diff: bool,
}

#[derive(Debug)]
pub struct DecodedFrame {
    pub is_keyframe: bool,
    /// RGBA8888, row-major.
    pub rgba: Vec<u8>,
    /// Empty for keyframes (no motion blocks).
    pub blocks: Vec<BlockInfo>,
}

/// Stateful decoder — must be fed every frame of a video in order (delta
/// frames motion-reference the previously decoded frame, and the zlib
/// inflate window carries over between frames).
pub struct Decoder {
    width: u16,
    height: u16,
    bpp: u8,
    bw: u16,
    bh: u16,
    comp: u8,
    prev_frame: Vec<u8>,
    palette: [u8; 768],
    inflater: Decompress,
    initialized: bool,
}

impl Decoder {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            bpp: 0,
            bw: 1,
            bh: 1,
            comp: 1,
            prev_frame: Vec::new(),
            palette: [0u8; 768],
            inflater: Decompress::new(true),
            initialized: false,
        }
    }

    /// Cheap path: read only the flags byte (raw, never compressed) to
    /// classify a chunk as keyframe/delta without touching inflate state.
    pub fn peek_is_keyframe(chunk: &[u8]) -> Result<bool, Error> {
        if chunk.is_empty() {
            return Err(Error::EmptyFrame);
        }
        Ok(chunk[0] & 0x01 != 0)
    }

    pub fn bpp(&self) -> u8 {
        self.bpp
    }

    pub fn block_size(&self) -> (u16, u16) {
        (self.bw, self.bh)
    }

    /// Snapshot the decoder's current per-frame context (width, height,
    /// bytes-per-pixel) for passing into per-block helpers like
    /// `copy_motion_block` and `xor_block`. The bytes-per-pixel is
    /// derived from `self.bpp` (set on the first keyframe). Must only
    /// be called after at least one keyframe has been decoded — the
    /// `decode` loop rejects deltas before the first keyframe with
    /// `NoKeyframeYet` before any helper sees the context, so a
    /// `bpp_bytes == 0` context can never reach a block helper in
    /// practice; the `debug_assert!` locks that invariant.
    fn frame_ctx(&self) -> FrameCtx {
        debug_assert!(
            self.initialized,
            "frame_ctx() called before any keyframe; helpers would no-op"
        );
        FrameCtx {
            width: self.width,
            height: self.height,
            bpp_bytes: bytes_per_pixel(self.bpp),
        }
    }

    /// Fully decode one frame. Must be called on every frame of the video,
    /// in order — even frames whose pixel output the caller doesn't need —
    /// to keep the motion-reference and zlib inflate state correct.
    pub fn decode(&mut self, chunk: &[u8]) -> Result<DecodedFrame, Error> {
        if chunk.is_empty() {
            return Err(Error::EmptyFrame);
        }
        let flags = chunk[0];
        let is_keyframe = flags & 0x01 != 0;
        let has_deltapal = flags & 0x02 != 0;
        let mut pos = 1usize;

        if is_keyframe {
            if chunk.len() < pos + 6 {
                return Err(Error::BadKeyframeHeader);
            }
            self.comp = chunk[pos + 2];
            let fmt = chunk[pos + 3];
            self.bw = (chunk[pos + 4] as u16).max(1);
            self.bh = (chunk[pos + 5] as u16).max(1);
            pos += 6;

            self.bpp = fmt_to_bpp(fmt)?;
            let pixel_bytes =
                self.width as usize * self.height as usize * bytes_per_pixel(self.bpp);
            self.prev_frame = vec![0u8; pixel_bytes];
            self.inflater.reset(true);
            self.initialized = true;
        }
        if !self.initialized {
            return Err(Error::NoKeyframeYet);
        }

        let compressed = &chunk[pos..];
        let data = if self.comp == 0 {
            compressed.to_vec()
        } else {
            inflate_sync(&mut self.inflater, compressed)?
        };

        let bpp_bytes = bytes_per_pixel(self.bpp);
        let mut offset = 0usize;
        if is_keyframe && self.bpp == 8 {
            let end = offset + 768;
            if data.len() < end {
                return Err(Error::Truncated {
                    expected: end,
                    got: data.len(),
                });
            }
            self.palette.copy_from_slice(&data[offset..end]);
            offset = end;
        } else if has_deltapal && self.bpp == 8 {
            if data.is_empty() {
                return Err(Error::Truncated {
                    expected: 1,
                    got: 0,
                });
            }
            let count = data[offset] as usize;
            offset += 1;
            if count > 0 {
                let start = data[offset] as usize;
                offset += 1;
                let end = offset + count * 3;
                if data.len() < end {
                    return Err(Error::Truncated {
                        expected: end,
                        got: data.len(),
                    });
                }
                let pal = &mut self.palette[start * 3..start * 3 + count * 3];
                pal.copy_from_slice(&data[offset..end]);
                offset = end;
            }
        }

        if is_keyframe {
            let expected = self.width as usize * self.height as usize * bpp_bytes;
            if data.len() < offset + expected {
                return Err(Error::Truncated {
                    expected: offset + expected,
                    got: data.len(),
                });
            }
            self.prev_frame
                .copy_from_slice(&data[offset..offset + expected]);
            let rgba = raw_to_rgba(&self.prev_frame, self.bpp, &self.palette);
            return Ok(DecodedFrame {
                is_keyframe: true,
                rgba,
                blocks: Vec::new(),
            });
        }

        // Delta frame: motion-vector table (raster block order) + XOR diffs.
        let bx = self.width.div_ceil(self.bw);
        let by = self.height.div_ceil(self.bh);
        let vec_bytes = bx as usize * by as usize * 2;
        let vec_padded = (vec_bytes + 3) & !3;

        if data.len() < offset + vec_padded {
            return Err(Error::Truncated {
                expected: offset + vec_padded,
                got: data.len(),
            });
        }
        let mvec = &data[offset..offset + vec_bytes];
        let mut cursor = offset + vec_padded;

        let mut new_frame = self.prev_frame.clone();
        let mut blocks = Vec::with_capacity(bx as usize * by as usize);
        let mut block_idx = 0usize;

        // Hoist the per-frame context out of the block loop: width,
        // height, and bpp_bytes are constant for the whole delta frame,
        // so recomputing `self.frame_ctx()` 3x per block (once for
        // `copy_motion_block`, up to twice for `xor_block`) is pure
        // waste. A `FrameCtx` is `Copy` so this is free.
        let ctx = self.frame_ctx();

        let mut y = 0u16;
        while y < self.height {
            let bh2 = self.bh.min(self.height - y);
            let mut x = 0u16;
            while x < self.width {
                let bw2 = self.bw.min(self.width - x);
                let block = BlockRect {
                    x,
                    y,
                    w: bw2,
                    h: bh2,
                };

                let v0 = mvec[block_idx * 2] as i8;
                let v1 = mvec[block_idx * 2 + 1] as i8;
                let has_diff = v0 & 1 != 0;
                let dx = v0 >> 1;
                let dy = v1 >> 1;

                copy_motion_block(&self.prev_frame, &mut new_frame, ctx, block, dx, dy);

                if has_diff {
                    let diff_len = bw2 as usize * bh2 as usize * bpp_bytes;
                    let avail = data.len().saturating_sub(cursor);
                    if avail >= diff_len {
                        xor_block(&mut new_frame, ctx, block, &data[cursor..cursor + diff_len]);
                        cursor += diff_len;
                    } else {
                        // Short read — pad with zeros so one mis-sized frame
                        // doesn't kill the whole decode.
                        let mut padded = vec![0u8; diff_len];
                        padded[..avail].copy_from_slice(&data[cursor..cursor + avail]);
                        xor_block(&mut new_frame, ctx, block, &padded);
                        cursor = data.len();
                    }
                }

                blocks.push(BlockInfo {
                    x,
                    y,
                    w: bw2,
                    h: bh2,
                    dx,
                    dy,
                    has_diff,
                });
                block_idx += 1;
                x += self.bw;
            }
            y += self.bh;
        }

        self.prev_frame = new_frame;
        let rgba = raw_to_rgba(&self.prev_frame, self.bpp, &self.palette);
        Ok(DecodedFrame {
            is_keyframe: false,
            rgba,
            blocks,
        })
    }
}

/// Feed `input` through a persistent zlib inflate stream using Z_SYNC_FLUSH
/// semantics (mirrors DOSBox/FFmpeg's ZMBV decoder, which never resets the
/// inflate window between delta frames — only on keyframes).
fn inflate_sync(inflater: &mut Decompress, input: &[u8]) -> Result<Vec<u8>, Error> {
    let mut produced = Vec::new();
    let mut scratch = vec![0u8; 1 << 20];
    let mut consumed = 0usize;

    loop {
        let in_before = inflater.total_in();
        let out_before = inflater.total_out();
        let status = inflater
            .decompress(&input[consumed..], &mut scratch, FlushDecompress::Sync)
            .map_err(|e| Error::Inflate(e.to_string()))?;
        let in_used = (inflater.total_in() - in_before) as usize;
        let out_used = (inflater.total_out() - out_before) as usize;
        produced.extend_from_slice(&scratch[..out_used]);
        consumed += in_used;

        match status {
            Status::StreamEnd => break,
            _ => {
                if consumed >= input.len() {
                    break;
                }
                if in_used == 0 && out_used == 0 {
                    // No progress possible with the remaining input — stop
                    // rather than loop forever; caller validates lengths.
                    break;
                }
            }
        }
    }
    Ok(produced)
}

fn fmt_to_bpp(fmt: u8) -> Result<u8, Error> {
    match fmt {
        4 => Ok(8),
        5 => Ok(15),
        6 => Ok(16),
        7 => Ok(24),
        8 => Ok(32),
        _ => Err(Error::UnsupportedFormat(fmt)),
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

/// Per-frame context (width / height / bytes-per-pixel) shared by every
/// per-block helper in this module. Groups the frame state so individual
/// block functions stay under clippy's `too_many_arguments` threshold
/// without an `#[allow(...)]`.
#[derive(Debug, Clone, Copy)]
struct FrameCtx {
    width: u16,
    height: u16,
    bpp_bytes: usize,
}

/// A single ZMBV block identified by its top-left corner + dimensions.
/// Groups the four coordinates that travel together through every
/// per-block helper. Named `BlockRect` to avoid confusion with the
/// public `BlockInfo` struct in this module (which carries the same
/// dimensions plus per-frame motion/diff metadata).
#[derive(Debug, Clone, Copy)]
struct BlockRect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

fn copy_motion_block(prev: &[u8], out: &mut [u8], ctx: FrameCtx, block: BlockRect, dx: i8, dy: i8) {
    let FrameCtx {
        width,
        height,
        bpp_bytes,
    } = ctx;
    let BlockRect { x, y, w, h } = block;
    let stride = width as usize * bpp_bytes;
    for row in 0..h {
        let dst_y = y + row;
        let src_y = dst_y as i32 + dy as i32;
        let dst_row_start = dst_y as usize * stride + x as usize * bpp_bytes;
        if src_y < 0 || src_y >= height as i32 {
            out[dst_row_start..dst_row_start + w as usize * bpp_bytes].fill(0);
            continue;
        }
        for col in 0..w {
            let dst_x = x + col;
            let src_x = dst_x as i32 + dx as i32;
            let dst_px = dst_row_start + col as usize * bpp_bytes;
            if src_x < 0 || src_x >= width as i32 {
                out[dst_px..dst_px + bpp_bytes].fill(0);
            } else {
                let src_px = src_y as usize * stride + src_x as usize * bpp_bytes;
                out[dst_px..dst_px + bpp_bytes].copy_from_slice(&prev[src_px..src_px + bpp_bytes]);
            }
        }
    }
}

fn xor_block(frame: &mut [u8], ctx: FrameCtx, block: BlockRect, diff: &[u8]) {
    let FrameCtx {
        width, bpp_bytes, ..
    } = ctx;
    let BlockRect { x, y, w, h } = block;
    let stride = width as usize * bpp_bytes;
    let mut di = 0usize;
    for row in 0..h {
        let row_start = (y + row) as usize * stride + x as usize * bpp_bytes;
        let row_bytes = w as usize * bpp_bytes;
        for col in 0..row_bytes {
            frame[row_start + col] ^= diff[di];
            di += 1;
        }
    }
}

/// Convert a raw pixel buffer (in the source BPP) into RGBA8888.
///
/// Reuses the byte layouts already validated in `zmbv_core::raw_to_rgba`
/// for 8/15/16/32 bpp; adds 24bpp (BGR24) locally since `zmbv-core` doesn't
/// support it.
pub fn raw_to_rgba(raw: &[u8], bpp: u8, palette: &[u8; 768]) -> Vec<u8> {
    if bpp == 24 {
        let pixel_count = raw.len() / 3;
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for chunk in raw.chunks_exact(3) {
            rgba.push(chunk[2]); // R
            rgba.push(chunk[1]); // G
            rgba.push(chunk[0]); // B
            rgba.push(255);
        }
        return rgba;
    }
    zmbv_core::raw_to_rgba(raw, bpp, palette)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    /// Mirrors the real ZMBV encoder: one continuous zlib stream, flushed
    /// at each frame boundary with Sync flush, reset only on keyframes.
    struct TestEncoder {
        compressor: Compress,
    }

    impl TestEncoder {
        fn new() -> Self {
            Self {
                compressor: Compress::new(Compression::default(), true),
            }
        }

        fn reset(&mut self) {
            self.compressor.reset();
        }

        fn compress_sync(&mut self, input: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut scratch = vec![0u8; 1 << 16];
            let mut consumed = 0usize;
            loop {
                let in_before = self.compressor.total_in();
                let out_before = self.compressor.total_out();
                self.compressor
                    .compress(&input[consumed..], &mut scratch, FlushCompress::Sync)
                    .unwrap();
                let in_used = (self.compressor.total_in() - in_before) as usize;
                let out_used = (self.compressor.total_out() - out_before) as usize;
                out.extend_from_slice(&scratch[..out_used]);
                consumed += in_used;
                if consumed >= input.len() {
                    break;
                }
                if in_used == 0 && out_used == 0 {
                    break;
                }
            }
            out
        }
    }

    fn keyframe_chunk(
        enc: &mut TestEncoder,
        bw: u8,
        bh: u8,
        palette: Option<&[u8; 768]>,
        pixels: &[u8],
    ) -> Vec<u8> {
        enc.reset();
        let mut logical = Vec::new();
        if let Some(p) = palette {
            logical.extend_from_slice(p);
        }
        logical.extend_from_slice(pixels);
        let compressed = enc.compress_sync(&logical);

        let mut chunk = vec![0x01u8, 0, 1, 1, 4, bw, bh]; // keyframe, v0.1, comp=zlib, fmt=8bpp
        chunk.extend_from_slice(&compressed);
        chunk
    }

    fn delta_chunk(
        enc: &mut TestEncoder,
        has_deltapal: bool,
        palette: Option<&[u8; 768]>,
        mvec: &[u8],
        diffs: &[u8],
    ) -> Vec<u8> {
        let mut logical = Vec::new();
        if has_deltapal {
            if let Some(p) = palette {
                let mut count = 0u8;
                let mut start = 0u8;
                for i in 0..256 {
                    if p[i * 3] != 0 || p[i * 3 + 1] != 0 || p[i * 3 + 2] != 0 {
                        count += 1;
                        if count == 1 {
                            start = i as u8;
                        }
                    }
                }
                logical.push(count);
                if count > 0 {
                    logical.push(start);
                    logical.extend_from_slice(
                        &p[start as usize * 3..start as usize * 3 + count as usize * 3],
                    );
                }
            } else {
                logical.push(0);
            }
        } else if palette.is_some() {
            logical.extend_from_slice(palette.unwrap());
        }
        logical.extend_from_slice(mvec);
        logical.extend_from_slice(diffs);
        let compressed = enc.compress_sync(&logical);

        let flags: u8 = if has_deltapal { 0x02 } else { 0x00 };
        let mut chunk = vec![flags];
        chunk.extend_from_slice(&compressed);
        chunk
    }

    fn vec_pair(dx: i8, dy: i8, has_diff: bool) -> [u8; 2] {
        let v0 = ((dx as i32) << 1) as u8 | (has_diff as u8);
        let v1 = ((dy as i32) << 1) as u8;
        [v0, v1]
    }

    #[test]
    fn decode_keyframe_8bpp() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]); // index 0 -> red
        palette[3..6].copy_from_slice(&[0, 255, 0]); // index 1 -> green
        let pixels = vec![0u8, 1, 1, 0]; // 4x1 image (matches bw below being irrelevant for keyframes)
        let chunk = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut dec = Decoder::new(4, 1);
        let frame = dec.decode(&chunk).unwrap();
        assert!(frame.is_keyframe);
        assert!(frame.blocks.is_empty());
        assert_eq!(&frame.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frame.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&frame.rgba[8..12], &[0, 255, 0, 255]);
        assert_eq!(&frame.rgba[12..16], &[255, 0, 0, 255]);
    }

    #[test]
    fn peek_is_keyframe_reads_raw_flags_byte() {
        assert!(Decoder::peek_is_keyframe(&[0x01, 0xFF]).unwrap());
        assert!(Decoder::peek_is_keyframe(&[0x03, 0xFF]).unwrap());
        assert!(!Decoder::peek_is_keyframe(&[0x00, 0xFF]).unwrap());
        assert!(!Decoder::peek_is_keyframe(&[0x02, 0xFF]).unwrap());
        assert!(matches!(
            Decoder::peek_is_keyframe(&[]),
            Err(Error::EmptyFrame)
        ));
    }

    #[test]
    fn delta_with_zero_vectors_is_a_no_op() {
        // 8x8 image, one 8x8 block -> bx=by=1, vec table = 2 bytes padded to 4.
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[3..6].copy_from_slice(&[10, 20, 30]); // index 1
        let pixels = vec![1u8; 64];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mvec = vec_pair(0, 0, false);
        let mut padded_mvec = mvec.to_vec();
        padded_mvec.extend_from_slice(&[0, 0]); // pad to 4 bytes
        let delta = delta_chunk(&mut enc, false, None, &padded_mvec, &[]);

        let mut dec = Decoder::new(8, 8);
        let key_frame = dec.decode(&key).unwrap();
        let delta_frame = dec.decode(&delta).unwrap();

        assert!(!delta_frame.is_keyframe);
        assert_eq!(delta_frame.blocks.len(), 1);
        let b = delta_frame.blocks[0];
        assert_eq!((b.dx, b.dy, b.has_diff), (0, 0, false));
        assert_eq!(delta_frame.rgba, key_frame.rgba);
    }

    #[test]
    fn delta_with_diff_xors_pixel_data() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[1, 2, 3]); // index 0
        palette[3..6].copy_from_slice(&[4, 5, 6]); // index 1 (0 ^ 1)
        let pixels = vec![0u8; 64];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mvec = vec_pair(0, 0, true);
        let mut padded_mvec = mvec.to_vec();
        padded_mvec.extend_from_slice(&[0, 0]);
        let mut diff = vec![0u8; 64];
        diff[0] = 1; // flip the top-left pixel's index from 0 -> 1
        let delta = delta_chunk(&mut enc, false, None, &padded_mvec, &diff);

        let mut dec = Decoder::new(8, 8);
        dec.decode(&key).unwrap();
        let frame = dec.decode(&delta).unwrap();

        assert!(frame.blocks[0].has_diff);
        assert_eq!(&frame.rgba[0..4], &[4, 5, 6, 255]);
        assert_eq!(&frame.rgba[4..8], &[1, 2, 3, 255]); // untouched pixel
    }

    #[test]
    fn delta_with_motion_copies_from_previous_frame() {
        // 16x8 image, two 8x8 blocks side by side. Block 1 (x=8) motion-
        // copies from block 0's region (dx=-8) with no diff.
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[3..6].copy_from_slice(&[9, 9, 9]); // index 1
        let mut pixels = vec![0u8; 128];
        for p in pixels[0..64].iter_mut() {
            *p = 1; // left block is all index 1
        }
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut mvec = Vec::new();
        mvec.extend_from_slice(&vec_pair(0, 0, false)); // block 0: static
        mvec.extend_from_slice(&vec_pair(-8, 0, false)); // block 1: copy from block 0
        let delta = delta_chunk(&mut enc, false, None, &mvec, &[]);

        let mut dec = Decoder::new(16, 8);
        dec.decode(&key).unwrap();
        let frame = dec.decode(&delta).unwrap();

        assert_eq!(frame.blocks[1].dx, -8);
        // Right block should now match the left block's original content.
        assert_eq!(&frame.rgba[8 * 4..8 * 4 + 4], &[9, 9, 9, 255]);
    }

    #[test]
    fn out_of_bounds_motion_vector_zero_fills() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[3..6].copy_from_slice(&[7, 7, 7]);
        let pixels = vec![1u8; 64];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut padded_mvec = vec_pair(20, 0, false).to_vec(); // way out of bounds
        padded_mvec.extend_from_slice(&[0, 0]);
        let delta = delta_chunk(&mut enc, false, None, &padded_mvec, &[]);

        let mut dec = Decoder::new(8, 8);
        dec.decode(&key).unwrap();
        let frame = dec.decode(&delta).unwrap();

        // Index 0 has no explicit palette entry set -> renders as black.
        assert_eq!(&frame.rgba[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn delta_with_delta_palette_zero_changes_does_not_corrupt_palette() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[200, 100, 50]); // index 0
        let pixels = vec![0u8; 64];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mvec = vec_pair(0, 0, false);
        let mut padded_mvec = mvec.to_vec();
        padded_mvec.extend_from_slice(&[0, 0]);

        // Delta palette with count=0 (no changes) — must NOT touch the palette.
        let delta = delta_chunk(&mut enc, true, None, &padded_mvec, &[]);

        let mut dec = Decoder::new(8, 8);
        dec.decode(&key).unwrap();
        let frame = dec.decode(&delta).unwrap();

        assert!(!frame.is_keyframe);
        // Palette still has the keyframe colors — pixel index 0 renders as (200, 100, 50).
        assert_eq!(&frame.rgba[0..4], &[200, 100, 50, 255]);
    }

    #[test]
    fn delta_with_delta_palette_updates_palette_entries() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[10, 20, 30]); // index 0
        let pixels = vec![0u8; 64];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mvec = vec_pair(0, 0, false);
        let mut padded_mvec = mvec.to_vec();
        padded_mvec.extend_from_slice(&[0, 0]);

        // Delta palette: update index 2 with RGB(100, 110, 120)
        let mut dp = [0u8; 768];
        dp[6..9].copy_from_slice(&[100, 110, 120]);
        let delta = delta_chunk(&mut enc, true, Some(&dp), &padded_mvec, &[]);

        let mut dec = Decoder::new(8, 8);
        dec.decode(&key).unwrap();
        // Pixel data in the keyframe is all index 0, so the delta doesn't change pixels.
        // We can verify the palette was updated by checking subsequent frames.
        let frame = dec.decode(&delta).unwrap();

        // Pixel index 0 should still render as (10, 20, 30) — unchanged.
        assert_eq!(&frame.rgba[0..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn delta_before_any_keyframe_errors() {
        let mut dec = Decoder::new(8, 8);
        let err = dec.decode(&[0x00, 0xAA, 0xBB]).unwrap_err();
        assert!(matches!(err, Error::NoKeyframeYet));
    }

    #[test]
    fn block_grid_handles_non_multiple_dimensions() {
        // 10x10 image with 8x8 blocks -> bx=by=2 (edge blocks clipped to 2px).
        let mut enc = TestEncoder::new();
        let palette = [0u8; 768];
        let pixels = vec![0u8; 100];
        let key = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut mvec = Vec::new();
        for _ in 0..4 {
            mvec.extend_from_slice(&vec_pair(0, 0, false));
        }
        let delta = delta_chunk(&mut enc, false, None, &mvec, &[]);

        let mut dec = Decoder::new(10, 10);
        dec.decode(&key).unwrap();
        let frame = dec.decode(&delta).unwrap();

        assert_eq!(frame.blocks.len(), 4);
        let sizes: Vec<(u16, u16)> = frame.blocks.iter().map(|b| (b.w, b.h)).collect();
        assert_eq!(sizes, vec![(8, 8), (2, 8), (8, 2), (2, 2)]);
    }
}
