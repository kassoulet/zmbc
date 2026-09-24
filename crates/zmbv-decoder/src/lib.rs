//! Self-contained ZMBV bitstream decoder (keyframes + delta/motion frames).
//!
//! Extracted from `zmbc-encoder-wasm/src/zmbv.rs` into its own crate so it
//! can be reused independently. Provides a stateful [`Decoder`] that must be
//! fed every frame of a video in order (delta frames motion-reference the
//! previously decoded frame, and the zlib inflate window carries over between
//! frames).

use flate2::{Decompress, FlushDecompress, Status};
use zmbc_core::PixelFormat;

// ── Error type ───────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum Error {
    EmptyFrame,
    BadKeyframeHeader,
    NoKeyframeYet,
    UnsupportedFormat(u8),
    Truncated { expected: usize, got: usize },
    Inflate(String),
    NotZmbv,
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
            Self::NotZmbv => write!(f, "not a ZMBV codec stream (fourcc mismatch)"),
        }
    }
}

impl std::error::Error for Error {}

// ── Public types ─────────────────────────────────────────────────────────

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

// ── Stateful decoder ─────────────────────────────────────────────────────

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

    /// Pixel format byte from the ZMBV keyframe header.
    /// Returns: 4=8bpp, 5=15bpp, 6=16bpp, 7=24bpp, 8=32bpp.
    /// Returns 0 if no keyframe has been decoded yet.
    pub fn pixel_format_fmt(&self) -> u8 {
        match self.bpp {
            8 => 4,
            15 => 5,
            16 => 6,
            24 => 7,
            32 => 8,
            _ => 0,
        }
    }

    /// Map ZMBV fmt byte to PixelFormat. Returns None if format is unknown.
    pub fn fmt_to_pixel_format(fmt: u8) -> Option<PixelFormat> {
        match fmt {
            4 => Some(PixelFormat::Pal8),
            5 => Some(PixelFormat::Rgb555),
            6 => Some(PixelFormat::Rgb565),
            7 => Some(PixelFormat::Rgb888),
            8 => Some(PixelFormat::Xrgb8888),
            _ => None,
        }
    }

    /// The internal compression type byte (0 = uncompressed/stored, 1 = zlib).
    pub fn compression_type(&self) -> u8 {
        self.comp
    }

    /// Reference to the raw pixel buffer in source pixel format.
    /// Returns `None` if no keyframe has been decoded yet.
    pub fn raw_frame_ref(&self) -> Option<&[u8]> {
        if self.initialized {
            Some(&self.prev_frame)
        } else {
            None
        }
    }

    /// Reference to the current palette (256 × RGB, 768 bytes total).
    /// Meaningful only for 8 bpp streams.
    pub fn palette_ref(&self) -> &[u8; 768] {
        &self.palette
    }

    /// Snapshot the decoder's current per-frame context for passing into
    /// per-block helpers.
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
            // Output cap: palette + motion vectors + XOR data can never
            // exceed ~10 bytes per pixel (worst case 1×1 blocks at 32 bpp:
            // 2-byte vector + 4-byte diff, plus a 4-byte keyframe pixel).
            // Without it, a small crafted chunk inflates without bound.
            let max_out = 1024 + self.width as usize * self.height as usize * 10;
            inflate_sync(&mut self.inflater, compressed, max_out)?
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
            // A delta palette is a full 768-byte XOR mask over the current
            // palette — not a `[count][start][rgb…]` run of replacements.
            // DOSBox sets this flag on essentially every 8 bpp delta frame and
            // writes the mask even when it is all zeros, so consuming the
            // wrong number of bytes here shifts the motion-vector table and
            // every XOR diff after it, corrupting the whole frame.
            let end = offset + 768;
            if data.len() < end {
                return Err(Error::Truncated {
                    expected: end,
                    got: data.len(),
                });
            }
            for (p, x) in self.palette.iter_mut().zip(&data[offset..end]) {
                *p ^= *x;
            }
            offset = end;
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
                x = x.saturating_add(self.bw);
            }
            y = y.saturating_add(self.bh);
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

// ── Private helpers ──────────────────────────────────────────────────────

/// Feed `input` through a persistent zlib inflate stream using Z_SYNC_FLUSH
/// semantics (mirrors DOSBox/FFmpeg's ZMBV decoder).
fn inflate_sync(inflater: &mut Decompress, input: &[u8], max_out: usize) -> Result<Vec<u8>, Error> {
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
        if produced.len() > max_out {
            return Err(Error::Inflate(format!(
                "inflated frame exceeds {max_out}-byte limit"
            )));
        }
        consumed += in_used;

        match status {
            Status::StreamEnd => break,
            _ => {
                if consumed >= input.len() {
                    break;
                }
                if in_used == 0 && out_used == 0 {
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

#[derive(Debug, Clone, Copy)]
struct FrameCtx {
    width: u16,
    height: u16,
    bpp_bytes: usize,
}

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
/// 24-bpp is handled locally as BGR24 (B, G, R byte order); other
/// BPPs delegate to `zmbc_core::raw_to_rgba`.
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
    zmbc_core::raw_to_rgba(raw, bpp, palette)
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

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

        let mut chunk = vec![0x01u8, 0, 1, 1, 4, bw, bh]; // keyframe, v0.1, comp=1, fmt=4 (8bpp)
        chunk.extend_from_slice(&compressed);
        chunk
    }

    #[test]
    fn an_inflate_bomb_is_capped_at_the_frame_bound() {
        // 4×4 8 bpp frame: the bound is 1024 + 16×10 bytes. A keyframe whose
        // zlib stream inflates to 1 MiB must be refused, not buffered.
        let mut enc = TestEncoder::new();
        let chunk = keyframe_chunk(&mut enc, 4, 4, Some(&[0u8; 768]), &vec![0u8; 1 << 20]);
        let mut dec = Decoder::new(4, 4);
        match dec.decode(&chunk) {
            Err(Error::Inflate(msg)) => assert!(msg.contains("limit"), "{msg}"),
            other => panic!("expected an inflate-limit error, got {other:?}"),
        }
    }

    /// Build a delta chunk in the real DOSBox/FFmpeg wire layout: when the
    /// DELTAPAL flag is set, an 8 bpp frame carries a full **768-byte XOR
    /// mask** for the palette, then the (4-byte-aligned) motion-vector table,
    /// then the XOR diffs. `pal_xor` of `None` with `has_deltapal` writes the
    /// all-zero mask DOSBox emits on the vast majority of frames — which is
    /// exactly the case that used to misalign the block data.
    fn delta_chunk(
        enc: &mut TestEncoder,
        has_deltapal: bool,
        pal_xor: Option<&[u8; 768]>,
        mvec: &[u8],
        diffs: &[u8],
    ) -> Vec<u8> {
        let mut logical = Vec::new();
        if has_deltapal {
            match pal_xor {
                Some(p) => logical.extend_from_slice(p),
                None => logical.extend_from_slice(&[0u8; 768]),
            }
        }
        // The motion-vector table is padded to a 4-byte boundary (the decoder
        // pads `vec_bytes`, so pad on the table's own length, not `logical`'s).
        logical.extend_from_slice(mvec);
        logical.resize(logical.len() + (mvec.len().wrapping_neg() & 3), 0);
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
        palette[0..3].copy_from_slice(&[255, 0, 0]);
        palette[3..6].copy_from_slice(&[0, 255, 0]);
        let pixels = vec![0u8, 1, 1, 0];
        let chunk = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut dec = Decoder::new(4, 1);
        let frame = dec.decode(&chunk).unwrap();
        assert!(frame.is_keyframe);
        assert_eq!(&frame.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frame.rgba[4..8], &[0, 255, 0, 255]);

        // raw_frame_ref should return the palette indices
        let raw = dec.raw_frame_ref().unwrap();
        assert_eq!(raw, &[0, 1, 1, 0]);
    }

    /// An 8×1 pal8 keyframe of all-index-0 pixels, palette 0 = black,
    /// 1 = green. Returns the decoder primed with it.
    fn primed_8x1(enc: &mut TestEncoder) -> Decoder {
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[0, 0, 0]);
        palette[3..6].copy_from_slice(&[0, 255, 0]);
        let chunk = keyframe_chunk(enc, 8, 8, Some(&palette), &[0u8; 8]);
        let mut dec = Decoder::new(8, 1);
        dec.decode(&chunk).unwrap();
        dec
    }

    /// DOSBox sets DELTAPAL on **every** 8 bpp delta frame and writes a full
    /// 768-byte XOR mask, almost always all zeros. Consuming the wrong number
    /// of palette bytes shifts the motion-vector table and every XOR diff that
    /// follows it, so the whole frame decodes from the wrong offsets. This
    /// pins the byte count via the pixels, which is where the damage shows.
    #[test]
    fn deltapal_frame_decodes_blocks_at_the_right_offset() {
        let mut enc = TestEncoder::new();
        let mut dec = primed_8x1(&mut enc);

        // One 8×1 block, no motion, carrying a diff that flips the left half
        // of the row from palette index 0 to index 1.
        let mvec = vec_pair(0, 0, true);
        let diffs = [1u8, 1, 1, 1, 0, 0, 0, 0];
        let chunk = delta_chunk(&mut enc, true, None, &mvec, &diffs);

        let frame = dec.decode(&chunk).unwrap();
        assert!(!frame.is_keyframe);
        assert_eq!(
            dec.raw_frame_ref().unwrap(),
            &[1, 1, 1, 1, 0, 0, 0, 0],
            "diff applied at the wrong offset — palette byte count is wrong"
        );
        assert_eq!(&frame.rgba[0..4], &[0, 255, 0, 255]);
        assert_eq!(&frame.rgba[16..20], &[0, 0, 0, 255]);
    }

    /// The delta palette is an XOR mask over the *current* palette, not a
    /// `[count][start][rgb…]` run of replacement entries.
    #[test]
    fn deltapal_xors_the_existing_palette() {
        let mut enc = TestEncoder::new();
        let mut dec = primed_8x1(&mut enc);

        // Turn entry 1 from green (0,255,0) into blue (0,0,255).
        let mut pal_xor = [0u8; 768];
        pal_xor[3..6].copy_from_slice(&[0, 255, 255]);

        let mvec = vec_pair(0, 0, true);
        let diffs = [1u8, 0, 0, 0, 0, 0, 0, 0];
        let chunk = delta_chunk(&mut enc, true, Some(&pal_xor), &mvec, &diffs);

        let frame = dec.decode(&chunk).unwrap();
        assert_eq!(&dec.palette_ref()[3..6], &[0, 0, 255], "palette not XORed");
        // Pixel 0 now indexes the recoloured entry.
        assert_eq!(&frame.rgba[0..4], &[0, 0, 255, 255]);
        // Untouched entries survive the XOR.
        assert_eq!(&dec.palette_ref()[0..3], &[0, 0, 0]);
    }

    /// A delta frame without DELTAPAL carries no palette bytes at all, so the
    /// motion-vector table starts immediately. Guards the other direction of
    /// the same offset decision.
    #[test]
    fn delta_frame_without_deltapal_has_no_palette_bytes() {
        let mut enc = TestEncoder::new();
        let mut dec = primed_8x1(&mut enc);

        let mvec = vec_pair(0, 0, true);
        let diffs = [0u8, 1, 0, 1, 0, 1, 0, 1];
        let chunk = delta_chunk(&mut enc, false, None, &mvec, &diffs);

        dec.decode(&chunk).unwrap();
        assert_eq!(dec.raw_frame_ref().unwrap(), &[0, 1, 0, 1, 0, 1, 0, 1]);
        // The palette is left exactly as the keyframe set it.
        assert_eq!(&dec.palette_ref()[3..6], &[0, 255, 0]);
    }

    /// Motion vectors displace the block from the previous frame; the sign
    /// convention is `src = dst + d`.
    #[test]
    fn delta_frame_applies_motion_vectors() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[3..6].copy_from_slice(&[0, 255, 0]);
        // 4×1 frame, 2×2 blocks → two blocks of 2×1. Right block is index 1.
        let chunk = keyframe_chunk(&mut enc, 2, 2, Some(&palette), &[0u8, 0, 1, 1]);
        let mut dec = Decoder::new(4, 1);
        dec.decode(&chunk).unwrap();

        // Pull the left block's source 2 px to the right (dx = +2), so the
        // green pair slides left; leave the right block in place.
        let mut mvec = Vec::new();
        mvec.extend_from_slice(&vec_pair(2, 0, false));
        mvec.extend_from_slice(&vec_pair(0, 0, false));
        let chunk = delta_chunk(&mut enc, true, None, &mvec, &[]);

        let frame = dec.decode(&chunk).unwrap();
        assert_eq!(dec.raw_frame_ref().unwrap(), &[1, 1, 1, 1]);
        assert_eq!(frame.blocks.len(), 2);
        assert_eq!((frame.blocks[0].dx, frame.blocks[0].dy), (2, 0));
        assert!(!frame.blocks[0].has_diff);
    }

    #[test]
    fn raw_frame_ref_returns_none_before_keyframe() {
        let dec = Decoder::new(8, 8);
        assert!(dec.raw_frame_ref().is_none());
    }

    #[test]
    fn decode_keyframe_rgb565_and_check_raw() {
        let mut enc = TestEncoder::new();
        // Build an RGB565 keyframe (fmt 6, 16bpp)
        // Two pixels: red (0xF800) and green (0x07E0)
        let pixels: Vec<u8> = vec![
            0x00, 0xF8, // red
            0xE0, 0x07, // green
        ];

        enc.reset();
        let compressed = enc.compress_sync(&pixels);
        // Keyframe: flags=0x01, ver_hi=0, ver_lo=1, comp=1 (zlib), fmt=6 (16bpp), bw=8, bh=8
        let mut chunk = vec![0x01u8, 0, 1, 1, 6, 8, 8];
        chunk.extend_from_slice(&compressed);

        let mut dec = Decoder::new(2, 1);
        let frame = dec.decode(&chunk).unwrap();
        assert!(frame.is_keyframe);

        // Raw should match input pixels
        let raw = dec.raw_frame_ref().unwrap();
        assert_eq!(raw, &[0x00, 0xF8, 0xE0, 0x07]);
        assert_eq!(dec.pixel_format_fmt(), 6);
        assert_eq!(Decoder::fmt_to_pixel_format(6), Some(PixelFormat::Rgb565));
    }

    #[test]
    fn palette_ref_returns_current_palette() {
        let mut enc = TestEncoder::new();
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[10, 20, 30]);
        let pixels = vec![0u8; 64];
        let chunk = keyframe_chunk(&mut enc, 8, 8, Some(&palette), &pixels);

        let mut dec = Decoder::new(8, 8);
        dec.decode(&chunk).unwrap();
        assert_eq!(&dec.palette_ref()[0..3], &[10, 20, 30]);
    }

    #[test]
    fn peek_is_keyframe_reads_raw_flags_byte() {
        assert!(Decoder::peek_is_keyframe(&[0x01, 0xFF]).unwrap());
        assert!(!Decoder::peek_is_keyframe(&[0x00, 0xFF]).unwrap());
        assert!(matches!(
            Decoder::peek_is_keyframe(&[]),
            Err(Error::EmptyFrame)
        ));
    }

    #[test]
    fn delta_before_any_keyframe_errors() {
        let mut dec = Decoder::new(8, 8);
        let err = dec.decode(&[0x00, 0xAA, 0xBB]).unwrap_err();
        assert!(matches!(err, Error::NoKeyframeYet));
    }

    #[test]
    fn raw_to_rgba_handles_24bpp_as_bgr() {
        let raw = vec![0, 0, 255, 0, 255, 0, 255, 0, 0];
        let rgba = raw_to_rgba(&raw, 24, &[0u8; 768]);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]); // red
        assert_eq!(&rgba[4..8], &[0, 255, 0, 255]); // green
        assert_eq!(&rgba[8..12], &[0, 0, 255, 255]); // blue
    }

    #[test]
    fn fmt_to_pixel_format_maps_correctly() {
        assert_eq!(Decoder::fmt_to_pixel_format(4), Some(PixelFormat::Pal8));
        assert_eq!(Decoder::fmt_to_pixel_format(5), Some(PixelFormat::Rgb555));
        assert_eq!(Decoder::fmt_to_pixel_format(6), Some(PixelFormat::Rgb565));
        assert_eq!(Decoder::fmt_to_pixel_format(7), Some(PixelFormat::Rgb888));
        assert_eq!(Decoder::fmt_to_pixel_format(8), Some(PixelFormat::Xrgb8888));
        assert_eq!(Decoder::fmt_to_pixel_format(9), None);
    }
}
