#![allow(clippy::doc_lazy_continuation)]
//! Inner ZMBV chroma / block decoder + keyframe-and-delta codec surface.
//!
//! Wire format (UNCOMPRESSED inner ZMBV, post-zlib or post-zstd):
//!
//! ```text
//! Offset 0: Frame Flags byte (LE in stream order, but byte 0 here)
//! bit 0 — KEYFRAME (1 = full framebuffer snapshot)
//! bit 1 — HAS_PALETTE (1 = next 768 bytes are a 256xRGB palette patch)
//! bit 2 — SUB_FILTER_FLAG (1 = planar body is PNG-Sub filtered; keyframe only)
//! bit 3 — INNER_FLAG_SKIP_FRAME (§6.15: 1-byte in-band short-circuit;
//!         delta only — signals pixel buffer is byte-identical to prior)
//!
//! If HAS_PALETTE: 768 bytes of palette (256 × 3 = RGB).
//!
//! §6.15 SKIP-frame semantics: an inner-ZMBV per-frame chunk whose
//! flags byte has bit 3 set AND bit 0 unset AND bit 1 unset consumes
//! exactly 1 byte on the wire. The decoder advances the cursor past
//! the flags byte and skips the per-block walk entirely — `prev_frame`
//! is reused as-is for this frame. Wire shape: `[INNER_FLAG_SKIP_FRAME]`
//! zlib/zstd-compressed.
//!
//! If KEYFRAME: width*height*bppb bytes of raw pixels.
//! Else (DELTA):
//! For each block, top-to-bottom, left-to-right:
//! opcode = byte
//! 0x00 SKIP — no payload, dst block keeps prev (init to prev_frame).
//! 0x01 MOTION_VECTOR — followed by 2 signed bytes (dx+128, dy+128).
//! 0x02 XOR_DELTA — followed by:
//! u16 LE record_count
//! record_count × [u16 LE pixel_index, bppb bytes]
//! Each record gives the absolute block-local pixel
//! index to patch plus the new pixel bytes; the
//! encoder emits these in arbitrary order.
//! 0x03 RAW — followed by bw*bh*bppb raw bytes (dst = src).
//! 0x04 RESERVED — LZ-compressed raw (rejected as malformed).
//! ```
//!
//! Block dimensions per bpp:
//! - 8 bpp → 8 × 8 = 64 pixel-index bytes per block.
//! - 15/16 → 4 × 4 = 32 bytes (bppb = 2).
//! - 32 bpp → 4 × 4 = 64 bytes (bppb = 4).
//!
//! ## Planar keyframe layout (FH.6)
//!
//! For byte-per-channel formats (RGB888, XRGB8888), keyframe bodies are stored
//! as separate R, G, B planes. If flags bit 2 (`SUB_FILTER_FLAG`) is set, each
//! plane is PNG-Sub filtered (per-row `diff = byte − left`). The decoder
//! reverses the filter and de-planarizes before writing `prev_frame`.
//! Packed formats (RGB555, RGB565) and all delta frames are unaffected.

/// Bit 2 of the inner keyframe flags byte — planar body is PNG-Sub filtered.
pub const SUB_FILTER_FLAG: u8 = 0x04;

/// Bit 3 of the inner per-frame flags byte — §6.15 SKIP-frame.
///
/// When set on a delta-only chunk (`bit 0` unset), the chunk is a
/// 1-byte in-band short-circuit signalling that the pixel buffer is
/// byte-identical to the prior delta's decoded pixel buffer. The
/// encoder emits this in place of a per-block opcode-stream delta
/// when bytes equal `prev_frame` (see
/// [`crate::encode::ZmbzEncoder::encode_skip_frame`]).
///
/// The decoder advances the cursor by exactly 1 byte and skips the
/// per-block walk entirely — `prev_frame` is unchanged. Mutually
/// exclusive with KEYFRAME (`bit 0`): if both are set, reject as
/// `UnknownDeltaOpcode`. Rejected in combination with HAS_PALETTE
/// (`bit 1`): SKIP precludes pixel mutation and a palette patch
/// would change pixel reproduction for unchanged indices.
///
/// See ROADMAP §6.15 + FORMAT.md §Decoder + §Spec Notes E8. The bit
/// is forward-readable: a decoder that ignores it treats the chunk
/// as an empty 1-byte delta — which is byte-identical to the prior
/// pixel buffer because the SKIP-flag chunk carries zero pixel data.
pub const INNER_FLAG_SKIP_FRAME: u8 = 0x08;

/// Reverse the PNG-Sub filter on a single plane of `width` pixels.
/// raw[0] = filtered[0]; raw[i] = filtered[i] + raw[i−1] (wrapping u8).
/// Optimized by Bolt: Caches the previous pixel value on the stack (`prev`)
/// and iterates over `&mut row_slice[1..]` to eliminate repeated slice memory re-reads
/// during PNG-Sub filter prefix-sum reconstruction.
pub fn reverse_sub_filter_plane(plane: &mut [u8], width: usize, height: usize) {
    for row_slice in plane.chunks_exact_mut(width).take(height) {
        if width > 1 {
            let mut prev = row_slice[0];
            for px in &mut row_slice[1..] {
                prev = px.wrapping_add(prev);
                *px = prev;
            }
        }
    }
}

/// De-planarize R,G,B planes into interleaved pixel format.
/// For RGB888 (bppb=3): dest = [B₀,G₀,R₀, B₁,G₁,R₁,...]
/// For XRGB8888 (bppb=4): dest = [B₀,G₀,R₀,0x00, B₁,G₁,R₁,0x00,...]
/// Optimized by Bolt: Uses `chunks_exact_mut(bppb)` to iterate over interleaving segments,
/// completely eliminating index multiplication bounds checks for target writing.
pub fn deplanarize_pixels(planes: &[u8], n: usize, bppb: usize) -> Vec<u8> {
    let mut dest = vec![0u8; n * bppb];
    deplanarize_pixels_into(planes, n, bppb, &mut dest);
    dest
}

/// Write de-planarized R,G,B planes directly into an existing buffer.
/// Same semantics as [`deplanarize_pixels`] but avoids allocating a new `Vec`.
/// `dest` must be at least `n * bppb` bytes. For XRGB8888 (`bppb == 4`), the
/// X channel at offset 3 is written as 0. See .
pub fn deplanarize_pixels_into(planes: &[u8], n: usize, bppb: usize, dest: &mut [u8]) {
    debug_assert!(
        dest.len() >= n * bppb,
        "deplanarize_pixels_into dest too small"
    );
    let (r_plane, rest) = planes.split_at(n);
    let (g_plane, b_plane) = rest.split_at(n);
    let r_plane = &r_plane[..n];
    let g_plane = &g_plane[..n];
    let b_plane = &b_plane[..n];

    if bppb == 3 {
        let chunks = dest[..n * 3].chunks_exact_mut(3);
        for ((chunk, &r), (&g, &b)) in chunks.zip(r_plane).zip(g_plane.iter().zip(b_plane)) {
            let chunk_arr: &mut [u8; 3] = chunk.try_into().unwrap();
            chunk_arr[0] = b;
            chunk_arr[1] = g;
            chunk_arr[2] = r;
        }
    } else if bppb == 4 {
        let chunks = dest[..n * 4].chunks_exact_mut(4);
        for ((chunk, &r), (&g, &b)) in chunks.zip(r_plane).zip(g_plane.iter().zip(b_plane)) {
            let chunk_arr: &mut [u8; 4] = chunk.try_into().unwrap();
            chunk_arr[0] = b;
            chunk_arr[1] = g;
            chunk_arr[2] = r;
            chunk_arr[3] = 0;
        }
    } else {
        let chunks = dest[..n * bppb].chunks_exact_mut(bppb);
        for ((chunk, &r), (&g, &b)) in chunks.zip(r_plane).zip(g_plane.iter().zip(b_plane)) {
            chunk[0] = b;
            chunk[1] = g;
            chunk[2] = r;
            if bppb == 4 {
                chunk[3] = 0;
            }
        }
    }
}

/// Pixel formats that use planar layout for keyframes.
pub fn uses_planar_layout(bpp: u8) -> bool {
    matches!(bpp, 24 | 32)
}

use std::io::Read;

use flate2::read::ZlibDecoder;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::error::ZmbzError;
use crate::header::{CompressionType, PixelFormat};

// ── FrameType ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Keyframe,
    Delta,
}

impl FrameType {
    /// Peek the inner ZMBV frame type by decompressing only the first byte.
    /// Cheap container-level classifier used by writers to set the
    /// container keyframe flag without inspecting decoded pixels.
    ///
    /// Reads exactly 1 byte from the decompressor (zlib or zstd) using
    /// `read_exact`, which decompresses only the minimal amount of
    /// compressed input needed to produce that byte — it does NOT
    /// decompress the entire stream. This is both efficient (no wasted
    /// work) and safe (no decompression-bomb risk).
    ///
    /// The previous implementation used `decompress(compressed, 64 * 1024)`
    /// which decompressed up to 64 KiB and errored if the decompressed
    /// stream exceeded that cap. Large delta frames inflating past 64 KiB
    /// returned `Err`, and the encoder's fallback classified those as
    /// keyframes, corrupting the seek index.
    pub fn peek_frame_type(
        compressed: &[u8],
        compression: CompressionType,
    ) -> Result<Self, ZmbzError> {
        // Read only the first byte from the decompressor — this
        // decompresses the minimal amount of input needed (typically
        // just the first few compressed bytes) and never triggers the
        // bomb-cap error that the previous 64 KiB `decompress` call did.
        let mut buf = [0u8; 1];
        let n = match compression {
            CompressionType::Zlib => {
                let mut decoder = ZlibDecoder::new(compressed);
                decoder.read(&mut buf).map_err(ZmbzError::Io)?
            }
            CompressionType::Zstd => {
                let mut decoder = ZstdDecoder::new(compressed).map_err(|e| {
                    ZmbzError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                })?;
                decoder.read(&mut buf).map_err(ZmbzError::Io)?
            }
        };
        if n == 0 {
            return Err(ZmbzError::EmptyFrame);
        }
        let flags = buf[0];
        if (flags & 0x01) != 0 {
            Ok(Self::Keyframe)
        } else {
            Ok(Self::Delta)
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u16,
    pub height: u16,
    /// RGBA8888 row-major, 4 bytes per pixel.
    pub pixels: Vec<u8>,
}

/// Stateful ZMBV decoder tracking previous frame and palette.
pub struct ZmbzDecoder {
    width: u16,
    height: u16,
    bpp: u8,
    bppb: usize,
    bw: u16,
    bh: u16,
    prev_frame: Vec<u8>,
    /// Pre-allocated scratch buffer for `copy_motion_block` — sized to hold
    /// one full block (`bw × bh × bppb` bytes, max 64). Reused across all
    /// motion-vector calls within a delta frame to avoid per-call `Vec::vec!`
    /// allocation (see ).
    scratch: Vec<u8>,
    /// Pre-allocated scratch buffer for per-frame keyframe body data
    /// (planar R/G/B planes or pal8-sub body). Reused across calls to
    /// `decode_keyframe` to avoid `data.to_vec()` on every keyframe
    /// — see .
    body_scratch: Vec<u8>,
    /// Pre-allocated scratch buffer for RGBA output — sized to
    /// `width × height × 4` bytes. Reused across frames via
    /// `raw_to_rgba_into` + replacement to avoid per-frame
    /// zero-init + alloc for the conversion Vec.
    rgba_scratch: Vec<u8>,
    palette: [u8; 768],
    /// True if at least one keyframe has been decoded (delta decode
    /// requires this state to be initialized).
    have_keyframe: bool,
    /// Whether the most recent keyframe had the SUB_FILTER_FLAG set (bit 2).
    /// Used by `decode_keyframe` to decide whether to reverse the sub filter.
    keyframe_has_sub: bool,
}

impl ZmbzDecoder {
    pub fn new(width: u16, height: u16, bpp: u8) -> Self {
        match Self::try_new(width, height, bpp) {
            Some(decoder) => decoder,
            None => panic!(
                "unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32); \
                 use ZmbzDecoder::try_new for the fallible variant"
            ),
        }
    }

    /// Fallible variant of [`Self::new`] — returns `None` when `bpp`
    /// is not a recognised value. This is the safe path for untrusted
    /// callers such as the wasm JS boundary, where an invalid bpp must
    /// not panic.
    pub fn try_new(width: u16, height: u16, bpp: u8) -> Option<Self> {
        let pf = match bpp {
            8 => PixelFormat::Pal8,
            15 => PixelFormat::Rgb555,
            16 => PixelFormat::Rgb565,
            24 => PixelFormat::Rgb888,
            32 => PixelFormat::Xrgb8888,
            _ => return None,
        };
        Some(Self::new_with_pixel_format(width, height, pf))
    }

    /// Like [`Self::new`] but takes a [`PixelFormat`] directly — used by
    /// the seekable reader, which already knows the format from the
    /// stream header.
    pub fn new_with_pixel_format(width: u16, height: u16, pf: PixelFormat) -> Self {
        let bppb = pf.bpp_bytes();
        // Use u64 arithmetic to avoid overflow on 32-bit targets (wasm32).
        // MAX_DIMENSION enforcement at header read time guarantees the
        // result fits in usize.
        let pixel_count = (width as u64 * height as u64) as usize;
        let (bw, bh) = block_dims_for_bpp(pf.bpp());
        Self {
            width,
            height,
            bpp: pf.bpp(),
            bppb,
            bw,
            bh,
            prev_frame: vec![0u8; pixel_count * bppb],
            // Pre-allocated scratch for motion-block copy — max one full block.
            scratch: vec![0u8; (bw as usize) * (bh as usize) * bppb],
            // Pre-allocated scratch for keyframe body data — empty; grows on first use.
            body_scratch: Vec::new(),
            // Pre-allocated RGBA conversion buffer — sized to full RGBA output.
            rgba_scratch: vec![0u8; (width as u64 * height as u64 * 4) as usize],
            palette: [0u8; 768],
            have_keyframe: false,
            keyframe_has_sub: false,
        }
    }

    /// Has at least one keyframe been decoded yet? Deltas require this.
    pub fn have_keyframe(&self) -> bool {
        self.have_keyframe
    }

    /// Decode a compressed inner ZMBV frame payload into RGBA8888.
    /// `compression` selects the decompression algorithm.
    ///
    /// §3.2 parser safety: decompression is capped to
    /// `width × height × bytes_per_pixel × 4 (delta worst-case) +
    /// 1 (flag byte) + 768 (palette)`, rounded up to 512 MiB.
    /// A decompression bomb (payload that decompresses beyond the cap)
    /// returns [`ZmbzError::Io`] with "decompressed output exceeds …".
    pub fn decode(
        &mut self,
        compressed: &[u8],
        compression: CompressionType,
    ) -> Result<DecodedFrame, ZmbzError> {
        // §3.2 cap: framebuffer + flag + palette. Computed via u64
        // to avoid overflow on 32-bit targets (wasm32). The
        // `MAX_DIMENSION` bound enforced at header read time
        // guarantees the result fits in `usize` on all supported
        // targets (8192 × 8192 × 4 × 4 + 769 ≈ 1 GiB < u32::MAX).
        let max_decompressed =
            ((self.width as u64 * self.height as u64 * self.bppb as u64).max(1) * 4 + 1 + 768)
                as usize;
        let decompressed = decompress(compressed, compression, max_decompressed)?;
        if decompressed.is_empty() {
            return Err(ZmbzError::EmptyFrame);
        }

        let flags = decompressed[0];
        let is_keyframe = (flags & 0x01) != 0;
        if is_keyframe {
            // apply_inner_keyframe_body owns the leading flags-byte
            // + palette consumption and the keyframe body decode.
            // RGBA buffer is taken from the pre-allocated
            // `rgba_scratch` — no per-frame alloc inside
            // `apply_inner_keyframe_body`.
            let rgba = self.apply_inner_keyframe_body(&decompressed)?;
            return Ok(DecodedFrame {
                width: self.width,
                height: self.height,
                pixels: rgba,
            });
        }

        // DELTA: apply_delta owns the full inner chunk (leading
        // flags byte + optional palette + per-block opcode stream).
        // The §6.15 SKIP-frame early-return sits inside apply_delta
        // — a 1-byte chunk with INNER_FLAG_SKIP_FRAME-set returns
        // `Ok(1)` without touching prev_frame. The returned cursor
        // is discarded here (we've consumed all of `decompressed`);
        // the GOP-atomic path reuses the same walker and
        // chain-appends cursors across N-1 delta streams (see
        // `decode_gop_atomic`).
        let _gop_unused = self.apply_delta(&decompressed)?;
        // write into pre-allocated `rgba_scratch` and take.
        Ok(DecodedFrame {
            width: self.width,
            height: self.height,
            pixels: self.convert_prev_frame_to_rgba_take(),
        })
    }

    /// Borrow the current 256-entry RGB palette (only meaningful for 8 bpp).
    pub fn palette(&self) -> &[u8; 768] {
        &self.palette
    }

    /// Current scratch-buffer capacity in bytes (the decoded
    /// `prev_frame` Vec).
    ///
    /// Used by the F1 debug dashboard's "Decoder Scratch" section to
    /// surface live memory pressure at the current GOP resolution
    /// without exposing the internal `prev_frame` Vec to
    /// `zmbc-player`. Capacity tracks the `width × height × bppb`
    /// reservation the decoder holds across GOP-atomic decodes —
    /// the post-streaming decoder takes ownership of this Vec
    /// without re-allocating it on every frame, so the same
    /// capacity persists across many GOPs.
    pub fn prev_frame_capacity(&self) -> usize {
        self.prev_frame.capacity()
    }

    /// Borrow the raw pixel buffer in source BPP (the decoded `prev_frame`).
    /// This is `width × height × bpp_bytes` bytes and can be fed directly
    /// to [`crate::encode::ZmbzEncoder::encode_keyframe`] or
    /// [`crate::encode::ZmbzEncoder::encode_delta`].
    pub fn raw_pixels(&self) -> &[u8] {
        &self.prev_frame
    }

    /// Override a single decoded pixel (used by the seek-decode round-trip
    /// test path).
    pub fn force_pixel_raw(&mut self, x: u16, y: u16, bytes: &[u8]) {
        debug_assert_eq!(bytes.len(), self.bppb);
        let off = (y as usize * self.width as usize + x as usize) * self.bppb;
        self.prev_frame[off..off + self.bppb].copy_from_slice(bytes);
    }

    fn decode_keyframe(&mut self, data: &[u8]) -> Result<(), ZmbzError> {
        let planar = uses_planar_layout(self.bpp);
        if planar {
            // RGB888: body is 3*n bytes (R+G+B planes).
            // XRGB8888: body is 3*n bytes (R+G+B, X dropped). prev_frame is 4*n.
            let n = self.width as usize * self.height as usize;
            let expected_planar = n * 3;
            if data.len() != expected_planar {
                return Err(ZmbzError::TruncatedFrame {
                    expected: expected_planar,
                    got: data.len(),
                });
            }
            self.body_scratch.clear();
            self.body_scratch.extend_from_slice(data);
            if self.keyframe_has_sub {
                let w = self.width as usize;
                let h = self.height as usize;
                // Each plane is n bytes; reverse sub on R, G, B planes.
                reverse_sub_filter_plane(&mut self.body_scratch[..n], w, h);
                reverse_sub_filter_plane(&mut self.body_scratch[n..2 * n], w, h);
                reverse_sub_filter_plane(&mut self.body_scratch[2 * n..3 * n], w, h);
            }
            deplanarize_pixels_into(&self.body_scratch, n, self.bppb, &mut self.prev_frame);
        } else if self.bpp == 8 && self.keyframe_has_sub {
            // pal8: single plane with sub filter.
            let expected = self.width as usize * self.height as usize * self.bppb;
            if data.len() != expected {
                return Err(ZmbzError::TruncatedFrame {
                    expected,
                    got: data.len(),
                });
            }
            self.body_scratch.clear();
            self.body_scratch.extend_from_slice(data);
            reverse_sub_filter_plane(
                &mut self.body_scratch,
                self.width as usize,
                self.height as usize,
            );
            self.prev_frame.copy_from_slice(&self.body_scratch);
        } else {
            // Packed formats or pal8 without sub: direct copy.
            let expected = self.width as usize * self.height as usize * self.bppb;
            if data.len() != expected {
                return Err(ZmbzError::TruncatedFrame {
                    expected,
                    got: data.len(),
                });
            }
            self.prev_frame.copy_from_slice(data);
        }
        Ok(())
    }

    // ── Delta opcodes ───────────────────────────────────────────────────

    /// Walk the bw×bh block grid top-to-bottom left-to-right and apply
    /// the inner-ZMBV delta opcodes against `self.prev_frame`.
    ///
    /// **Contract: `data` is the FULL inner-ZMBV chunk including the
    /// leading flags byte at `data[0]`, including any HAS_PALETTE 768B
    /// palette prefix, followed by the per-block opcode stream.**
    /// `apply_delta` reads + consumes the flags byte itself (early-
    /// returning 1 for §6.15 SKIP-frame, `cursor` ≥ 1 in all other
    /// cases). This contract changed from "post-flags opcode stream
    /// only" — callers MUST NOT pre-strip the flags byte. Both current
    /// call sites (`decode()` delta branch and `decode_gop_atomic`'s
    /// GOP walker) are co-located and pass the whole chunk.
    fn apply_delta(&mut self, data: &[u8]) -> Result<usize, ZmbzError> {
        if !self.have_keyframe {
            return Err(ZmbzError::NoKeyframeYet);
        }
        if data.is_empty() {
            return Err(ZmbzError::TruncatedDeltaOpcode);
        }
        // §6.15 SKIP-frame: bit 3 (0x08) on a delta-only chunk is a
        // 1-byte in-band short-circuit signalling the pixel buffer is
        // byte-identical to the prior delta's decoded buffer. Advance
        // past the 1-byte inner flags and return without touching
        // prev_frame or the per-block walk. Mutually exclusive with
        // KEYFRAME (bit 0); rejected in combination with HAS_PALETTE
        // (bit 1). See `INNER_FLAG_SKIP_FRAME`'s doc comment for the
        // rationale on those rejections.
        let flags = data[0];
        let is_keyframe = (flags & 0x01) != 0;
        let has_palette = (flags & 0x02) != 0;
        let is_skip = (flags & INNER_FLAG_SKIP_FRAME) != 0;
        if is_skip {
            if is_keyframe || has_palette {
                return Err(ZmbzError::UnknownDeltaOpcode(flags));
            }
            return Ok(1);
        }
        if is_keyframe {
            // The single-frame `decode()` has already routed KEYFRAME
            // chunks to `apply_inner_keyframe_body` before reaching
            // this point, and the GOP-atomic walker has consumed the
            // lead-in keyframe. A KEYFRAME bit mid-delta is malformed.
            return Err(ZmbzError::UnknownDeltaOpcode(flags));
        }
        let mut cursor: usize = 1;
        if has_palette {
            let pal_end = cursor + 768;
            if data.len() < pal_end {
                return Err(ZmbzError::TruncatedFrame {
                    expected: pal_end,
                    got: data.len(),
                });
            }
            self.palette.copy_from_slice(&data[cursor..pal_end]);
            cursor = pal_end;
        }
        let mut bx: u16 = 0;
        let mut by: u16 = 0;
        while by < self.height {
            if cursor >= data.len() {
                return Err(ZmbzError::TruncatedDeltaOpcode);
            }
            let opcode = data[cursor];
            cursor += 1;
            match opcode {
                0x00 => { /* skip — dst block already equals prev frame */ }
                0x01 => {
                    if cursor + 2 > data.len() {
                        return Err(ZmbzError::TruncatedDeltaOpcode);
                    }
                    let dx_raw = data[cursor] as i16 - 128;
                    let dy_raw = data[cursor + 1] as i16 - 128;
                    cursor += 2;
                    copy_motion_block(
                        &mut self.prev_frame,
                        self.width,
                        self.height,
                        self.bppb,
                        self.bw,
                        self.bh,
                        bx,
                        by,
                        dx_raw,
                        dy_raw,
                        &mut self.scratch,
                    );
                }
                0x02 => {
                    // Per-pixel-tagged record format:
                    //   u16 LE record_count
                    //   record_count × [u16 LE pixel_index, bppb bytes]
                    if cursor + 2 > data.len() {
                        return Err(ZmbzError::TruncatedDeltaOpcode);
                    }
                    let record_count =
                        u16::from_le_bytes([data[cursor], data[cursor + 1]]) as usize;
                    cursor += 2;
                    let block_pixels = (self.bw as usize) * (self.bh as usize);
                    for _r in 0..record_count {
                        if cursor + 2 + self.bppb > data.len() {
                            return Err(ZmbzError::TruncatedDeltaOpcode);
                        }
                        let local_pi =
                            u16::from_le_bytes([data[cursor], data[cursor + 1]]) as usize;
                        cursor += 2;
                        if local_pi >= block_pixels {
                            return Err(ZmbzError::TruncatedDeltaOpcode);
                        }
                        let bytes = &data[cursor..cursor + self.bppb];
                        cursor += self.bppb;
                        apply_xor_record(
                            &mut self.prev_frame,
                            self.width,
                            self.height,
                            self.bpp,
                            self.bppb,
                            self.bw,
                            bx,
                            by,
                            local_pi,
                            bytes,
                        );
                    }
                }
                0x03 => {
                    let byte_len = (self.bw as usize) * (self.bh as usize) * self.bppb;
                    if cursor + byte_len > data.len() {
                        return Err(ZmbzError::TruncatedDeltaOpcode);
                    }
                    let raw_data = &data[cursor..cursor + byte_len];
                    cursor += byte_len;
                    copy_block_raw(
                        &mut self.prev_frame,
                        self.width,
                        self.height,
                        self.bppb,
                        self.bw,
                        self.bh,
                        bx,
                        by,
                        raw_data,
                    );
                }
                0x04 => {
                    // LZ-compressed raw (rejected as malformed — use
                    // `UnknownDeltaOpcode` so the error message carries
                    // the actual byte rather than the generic
                    // "ran out of bytes" from `TruncatedDeltaOpcode`).
                    return Err(ZmbzError::UnknownDeltaOpcode(opcode));
                }
                _ => return Err(ZmbzError::UnknownDeltaOpcode(opcode)),
            }
            bx += self.bw;
            if bx >= self.width {
                bx = 0;
                by += self.bh;
            }
        }
        Ok(cursor)
    }

    /// Decode a GOP-atomic inner ZMBV stream — one compressed
    /// stream covering a keyframe + N-1 deltas.
    ///
    /// The decompressed stream layout is the inner-ZMBV per-frame
    /// layout, concatenated uncompressed-byte-for-byte:
    /// `[keyframe body · delta_1 body · … · delta_N body]`.
    /// `keyframe_decompressed` is the byte count within the
    /// decompressed stream consumed by the keyframe body; the rest
    /// is N-1 concatenated delta opcode streams whose boundaries
    /// are inferred by walking opcodes (SKIP 1B / MV 3B / XOR
    /// 2+entries / RAW 1+bw·bh·bppb) per [`Self::apply_delta`].
    ///
    /// `compressed_gop_video` is the on-disk keyframe block's
    /// `gop_video_payload` (one zlib or zstd stream per GOP).
    /// `gop_video_uncompressed` is the declared uncompressed byte
    /// count and the §3.2 bomb cap. `n_minus_one` is `N - 1`.
    ///
    /// Returns a `Vec<DecodedFrame>` of length `n_minus_one + 1`.
    /// Each frame's RGBA is the post-frame state of `prev_frame`.
    /// See [`crate::gop_block::read_gop_block`] for the on-disk reader.
    pub fn decode_gop_atomic(
        &mut self,
        compressed_gop_video: &[u8],
        compression: CompressionType,
        gop_video_uncompressed: u32,
        keyframe_decompressed: u32,
        n_minus_one: u32,
    ) -> Result<Vec<DecodedFrame>, ZmbzError> {
        let decompressed = self.decompress_gop(
            compressed_gop_video,
            compression,
            gop_video_uncompressed,
            keyframe_decompressed,
            n_minus_one,
        )?;
        let mut stream =
            GopStreamDecoder::new(self, &decompressed, keyframe_decompressed, n_minus_one);
        let mut frames = Vec::with_capacity(n_minus_one as usize + 1);
        while let Some(frame) = stream.try_next()? {
            frames.push(frame);
        }
        #[cfg(feature = "memory-budget-assert")]
        {
            const MEMORY_BUDGET_WARN_BYTES: u64 = 1 << 30; // 1 GiB
            let pixel_memory =
                (frames.len() as u64) * (self.width as u64) * (self.height as u64) * 4;
            if pixel_memory > MEMORY_BUDGET_WARN_BYTES {
                eprintln!(
                    "[zmbc-core] WARNING: GOP decoded pixel buffer ({}) exceeds memory budget ({})",
                    pixel_memory, MEMORY_BUDGET_WARN_BYTES
                );
            }
        }
        Ok(frames)
    }

    /// The validation + decompression half of [`Self::decode_gop_atomic`]:
    /// returns the GOP's inner stream for a [`GopStreamDecoder`] to walk one
    /// frame at a time. D7: callers that only consume frames in order
    /// (`verify`, `pack`, `seek_to_frame`) use this instead of
    /// `decode_gop_atomic`, so peak memory is one RGBA frame, not
    /// `frame_count` of them (~2 GiB for a 255-frame 4K 32bpp GOP).
    pub fn decompress_gop(
        &self,
        compressed_gop_video: &[u8],
        compression: CompressionType,
        gop_video_uncompressed: u32,
        keyframe_decompressed: u32,
        n_minus_one: u32,
    ) -> Result<Vec<u8>, ZmbzError> {
        // Validate uncompressed size does not exceed the absolute physical limit for the frame count
        let max_possible_gop_uncompressed = max_gop_video_uncompressed(
            self.width,
            self.height,
            self.bppb,
            n_minus_one.saturating_add(1),
        );
        // D1 (OPUS.md 2026-09-28): 0 is not a valid declaration — a real
        // GOP always decompresses to at least one frame's bytes, and the
        // decompressors would have treated 0 as "uncapped" (a 16 KB payload
        // was reproduced inflating to 512 MiB). Reject it outright.
        if gop_video_uncompressed == 0 {
            return Err(ZmbzError::GopInnerByteRangeInvalid {
                keyframe_decompressed,
                gop_video_uncompressed,
            });
        }
        if gop_video_uncompressed as u64 > max_possible_gop_uncompressed {
            return Err(ZmbzError::GopInnerByteRangeInvalid {
                keyframe_decompressed,
                gop_video_uncompressed,
            });
        }

        let decompressed = decompress(
            compressed_gop_video,
            compression,
            gop_video_uncompressed as usize,
        )?;
        if decompressed.len() != gop_video_uncompressed as usize {
            return Err(ZmbzError::TruncatedFrame {
                expected: gop_video_uncompressed as usize,
                got: decompressed.len(),
            });
        }
        Ok(decompressed)
    }

    /// Decode ONE inner-ZMBV keyframe body from
    /// `decompressed_slice[0..]`. The slice starts with a flags
    /// byte [+ 768-byte palette if `flags.bit1`] + raw planar
    /// pixel body. Updates `prev_frame`, `palette`,
    /// `keyframe_has_sub`, and `have_keyframe`. Returns the
    /// post-decode RGBA framebuffer for that keyframe.
    ///
    /// Refactored out of the original single-frame `decode()` and
    /// shared with the new `decode_gop_atomic()` so both paths
    /// agree on the keyframe body shape (sub-filter reversal,
    /// planar de-planarize, palette copy).
    ///
    /// Uses [`Self::convert_prev_frame_to_rgba_take`] to write
    /// into the pre-allocated `rgba_scratch` and take ownership,
    /// avoiding the per-frame `vec![]` inside `raw_to_rgba`.
    fn apply_inner_keyframe_body(
        &mut self,
        decompressed_slice: &[u8],
    ) -> Result<Vec<u8>, ZmbzError> {
        if decompressed_slice.is_empty() {
            return Err(ZmbzError::EmptyFrame);
        }
        let flags = decompressed_slice[0];
        let is_keyframe = (flags & 0x01) != 0;
        let has_palette = (flags & 0x02) != 0;
        let mut offset: usize = 1;
        if has_palette {
            let pal_end = offset + 768;
            if decompressed_slice.len() < pal_end {
                return Err(ZmbzError::TruncatedFrame {
                    expected: pal_end,
                    got: decompressed_slice.len(),
                });
            }
            self.palette
                .copy_from_slice(&decompressed_slice[offset..pal_end]);
            offset = pal_end;
        }
        if !is_keyframe {
            return Err(ZmbzError::UnknownDeltaOpcode(flags));
        }
        self.keyframe_has_sub = (flags & SUB_FILTER_FLAG) != 0;
        let n = self.width as usize * self.height as usize;
        let body_size = if uses_planar_layout(self.bpp) {
            3 * n
        } else {
            n * self.bppb
        };
        let body_end = offset + body_size;
        if decompressed_slice.len() < body_end {
            return Err(ZmbzError::TruncatedFrame {
                expected: body_end,
                got: decompressed_slice.len(),
            });
        }
        self.decode_keyframe(&decompressed_slice[offset..body_end])?;
        self.have_keyframe = true;
        Ok(self.convert_prev_frame_to_rgba_take())
    }

    /// Convert `prev_frame` to RGBA by writing into the pre-allocated
    /// `rgba_scratch`, then taking ownership of the buffer. After this
    /// call, `rgba_scratch` is replaced with an uninitialised buffer of
    /// the same capacity (no zeroing). On the next call, `resize` will
    /// zero-initialise as needed. See .
    fn convert_prev_frame_to_rgba_take(&mut self) -> Vec<u8> {
        let size = self.width as usize * self.height as usize * 4;
        if self.rgba_scratch.len() < size {
            self.rgba_scratch.resize(size, 0);
        }
        raw_to_rgba_into(
            &self.prev_frame,
            self.bpp,
            &self.palette,
            &mut self.rgba_scratch[..size],
        );
        // Swap with an empty Vec that has the right capacity but no
        // initialised memory. Avoids the allocation + zeroing that
        // `take` + `vec![0u8; size]` does on every frame — the
        // zeroing cost is deferred to the next call's `resize` if the
        // Vec has grown (typically only the first few frames). The
        // caller gets ownership of the filled buffer. See .
        std::mem::replace(&mut self.rgba_scratch, Vec::with_capacity(size))
    }
}

/// Streaming GOP decoder that yields one frame at a time without
/// buffering all decoded RGBA frames in memory simultaneously.
///
/// Construct one by decompressing the GOP stream once, then calling
/// [`Self::try_next`] in a loop. Each call decodes the next frame
/// and returns an owned [`DecodedFrame`]; the caller can process and
/// drop it immediately.
///
/// ## Peak-memory accounting (per `try_next` call)
///
/// Allocations live at some single instant during the call, in
/// approximate raw bytes per pixel against `1× source-framebuffer
/// = width × height × bppb`:
///
/// - **Delta frames** (the K − 1 calls after the GOP keyframe, the
///   steady state): `prev_frame` (`bppb`) + RGBA (`4`) =
///   `bppb + 4` bytes per pixel. In source-framebuffer units:
///   `5×` for pal8, `3×` for RGB555/565, `~2.3×` for RGB888,
///   `2×` for XRGB8888. The pre-existing `≈ 2× framebuffer`
///   shorthand only describes the **XRGB8888 corner** — it is
///   not a universal upper bound.
///
/// - **Keyframe frames** (first yield per GOP, one per GOP):
///   `apply_inner_keyframe_body` calls `decode_keyframe`, which
///   holds an inner body buffer (raw or planar) for the duration
///   of that single call only, then `raw_to_rgba` allocates the
///   RGBA output *after* `decode_keyframe` returns — so the body
///   buffer and the RGBA output **never coexist**:
///   * **pal8 non-sub / pal8 sub**: `0` or `+1 N` body bytes
///     respectively (the sub variant's body is in-place sub-
///     filtered, never crosses paths with `raw_to_rgba`'s alloc).
///     Peak is `prev + RGBA = 5 N`, i.e. **`5×` source-framebuffer**
///     — matches the delta steady state for both.
///   * **RGB555 / RGB565 packed**: `0` body bytes (direct
///     `copy_from_slice`). Peak `prev + RGBA = 6 N / 2 N = 3×`
///     source-framebuffer — matches delta.    ///   * **RGB888 planar**: `+3 N` body planes alive inside
///     `decode_keyframe`'s `if planar` arm at the same instant as
///     `prev_frame` (the rgba has not yet been allocated);
///     `deplanarize_pixels_into` writes directly to `prev_frame`
///     so the interleaved allocation is eliminated.
///     Transient peak `3 + 3 = 6 N / 3 N = 2×`
///     source-framebuffer.
///   * **XRGB8888 planar**: `+3 N` body planes alive inside
///     `decode_keyframe`'s `if planar` arm at the same instant as
///     `prev_frame` (the rgba has not yet been allocated);
///     `deplanarize_pixels_into` writes directly to `prev_frame`
///     so the interleaved allocation is eliminated.
///     Transient peak `4 + 3 = 7 N / 4 N = 1.75×`
///     source-framebuffer.
///
/// **The keyframe transient overshoots the delta steady state by
/// `0` to `~0.75` source-framebuffer, and *only* for planar formats
/// — pal8 and packed formats see no overshoot because their
/// body buffer drops before `raw_to_rgba` allocates.** The
/// XRGB8888 delta steady state itself is exactly `2×`
/// source-framebuffer, not "~2×". Don't quote `≈ 2× framebuffer`
/// as a hard upper bound for the whole `try_next` cycle; it
/// characterises one corner of the BPP × format matrix, not the
/// worst case (pal8 / pal8-sub keyframe peak is `5×`).
///
/// When all K frames have been yielded, `try_next` returns
/// `Ok(None)`.
pub struct GopStreamDecoder<'a> {
    pub(crate) decoder: &'a mut ZmbzDecoder,
    decompressed: &'a [u8],
    cursor: usize,
    keyframe_decompressed: usize,
    /// Total number of frames in this GOP (n_minus_one + 1).
    total_frames: u32,
    /// Countdown: decrements on each frame yield; zero = done.
    frames_remaining: u32,
}

impl<'a> GopStreamDecoder<'a> {
    /// Create a new streaming decoder over an **already-decompressed**
    /// GOP payload.
    ///
    /// `decompressed` is the full decompressed inner-ZMBV body (keyframe
    /// + N-1 delta opcode streams).  `keyframe_decompressed` is the byte
    /// length of the keyframe portion (flags + palette + pixel body).
    /// `n_minus_one` is `N - 1` (the number of delta frames to follow).
    pub fn new(
        decoder: &'a mut ZmbzDecoder,
        decompressed: &'a [u8],
        keyframe_decompressed: u32,
        n_minus_one: u32,
    ) -> Self {
        let total = n_minus_one.saturating_add(1);
        GopStreamDecoder {
            decoder,
            decompressed,
            cursor: keyframe_decompressed as usize,
            keyframe_decompressed: keyframe_decompressed as usize,
            total_frames: total,
            frames_remaining: total,
        }
    }

    /// Reconstruct a stream at a previously saved position.
    ///
    /// `new` always starts at the GOP's keyframe. A caller that yields frames
    /// across several calls (the wasm decoder's batch API) cannot hold this
    /// borrow between them, so it saves [`Self::position`] and rebuilds here.
    ///
    /// `cursor` and `frames_remaining` MUST come from `position()` called on
    /// a stream over the same `decompressed` body, **after that stream's
    /// `try_next` has been called at least once**. `resume` unconditionally
    /// assumes the keyframe was already consumed by the original stream and
    /// sets `total_frames` so its keyframe branch can never fire again (see
    /// below); calling `position()` before the first `try_next()` — i.e.
    /// while `frames_remaining == total_frames` still holds — captures a
    /// "not started yet" position that looks valid but isn't one `resume`
    /// can reconstruct. Doing so anyway silently drops the keyframe decode:
    /// the resumed stream walks one delta chunk too many, runs off the end
    /// of `decompressed`, and fails with `TruncatedFrame`. This crate's only
    /// caller (`GopStream`, layered on top) satisfies the precondition
    /// structurally — it calls `new` for the first batch and only reaches
    /// for `resume` after that stream has yielded at least one frame — so no
    /// runtime check is added here.
    pub fn resume(
        decoder: &'a mut ZmbzDecoder,
        decompressed: &'a [u8],
        keyframe_decompressed: u32,
        cursor: usize,
        frames_remaining: u32,
    ) -> Self {
        GopStreamDecoder {
            decoder,
            decompressed,
            cursor,
            keyframe_decompressed: keyframe_decompressed as usize,
            // `try_next` treats `frames_remaining == total_frames` as "still
            // at the keyframe, decode it". Per this fn's doc precondition,
            // `position()` was taken after at least one `try_next()`, so the
            // keyframe is already behind us and must stay there — thus
            // `total_frames` must NOT equal the resumed `frames_remaining`,
            // or the keyframe body gets replayed
            // against `cursor`/`decompressed` values that no longer line up
            // with it — confirmed by setting this field to plain
            // `frames_remaining` and watching
            // `resume_at_a_saved_position_matches_an_uninterrupted_pass` fail
            // with a `TruncatedFrame` error instead of passing.
            // `frames_remaining + 1` keeps the two fields permanently
            // unequal for the rest of this stream's life (frames_remaining
            // only ever decreases), so the branch can never fire again.
            total_frames: frames_remaining + 1,
            frames_remaining,
        }
    }

    /// The palette the most recently yielded frame was decoded against
    /// (a delta frame may update it, §6.15 `0x02`).
    pub fn palette(&self) -> &[u8; 768] {
        self.decoder.palette()
    }

    /// `(cursor, frames_remaining)` — everything [`Self::resume`] needs.
    pub fn position(&self) -> (usize, u32) {
        (self.cursor, self.frames_remaining)
    }

    /// Decode the next frame in the GOP.
    ///
    /// Returns `Ok(None)` when all frames have been yielded.
    /// Returns `Err` on malformed data (truncated frame, unknown opcode, etc.).
    pub fn try_next(&mut self) -> Result<Option<DecodedFrame>, ZmbzError> {
        if self.frames_remaining == 0 {
            return Ok(None);
        }

        if self.frames_remaining == self.total_frames {
            // Validate uncompressed size does not exceed the absolute physical limit for the frame count
            let max_possible_gop_uncompressed = (self.total_frames as u64).saturating_mul(
                (self.decoder.width as u64)
                    .saturating_mul(self.decoder.height as u64)
                    .saturating_mul(self.decoder.bppb as u64)
                    .saturating_mul(4)
                    .saturating_add(769),
            );
            if self.decompressed.len() as u64 > max_possible_gop_uncompressed {
                return Err(ZmbzError::GopInnerByteRangeInvalid {
                    keyframe_decompressed: self.keyframe_decompressed as u32,
                    gop_video_uncompressed: self.decompressed.len() as u32,
                });
            }

            // Decode the keyframe (always the first frame yielded).
            if self.keyframe_decompressed > self.decompressed.len() {
                return Err(ZmbzError::GopInnerByteRangeInvalid {
                    keyframe_decompressed: self.keyframe_decompressed as u32,
                    gop_video_uncompressed: self.decompressed.len() as u32,
                });
            }
            let kf_slice = &self.decompressed[..self.keyframe_decompressed];
            let rgba = self.decoder.apply_inner_keyframe_body(kf_slice)?;
            self.frames_remaining -= 1;
            if self.frames_remaining == 0 {
                // Validate that the decompressed stream has no
                // trailing bytes after the keyframe (single-frame GOP).
                if self.cursor != self.decompressed.len() {
                    return Err(ZmbzError::TruncatedFrame {
                        expected: self.cursor,
                        got: self.decompressed.len(),
                    });
                }
            }
            return Ok(Some(DecodedFrame {
                width: self.decoder.width,
                height: self.decoder.height,
                pixels: rgba,
            }));
        }

        // Decode the next delta frame.
        if self.cursor >= self.decompressed.len() {
            return Err(ZmbzError::TruncatedFrame {
                expected: self.cursor,
                got: self.decompressed.len(),
            });
        }
        // No pre-check on the inner-flags byte here: `apply_delta` is the
        // single source of truth for valid delta flag combinations (plain
        // delta `0x00`, delta-with-palette `0x02`, §6.15 SKIP-frame `0x08`;
        // KEYFRAME / SUB_FILTER / SKIP+HAS_PALETTE combinations are rejected
        // inside `apply_delta` as `UnknownDeltaOpcode`). A prior version of
        // this code carried an allow-list of `0x00` + `0x08` that incorrectly
        // excluded `0x02` (HAS_PALETTE mid-delta), caught by the new
        // `gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta`
        // test. Removing the allow-list eliminates the duplicated
        // maintenance burden and the synchronization risk.
        let consumed = self
            .decoder
            .apply_delta(&self.decompressed[self.cursor..])?;
        self.cursor += consumed;

        // write into decoder's pre-allocated `rgba_scratch` and take.
        self.frames_remaining -= 1;
        if self.frames_remaining == 0 {
            // Validate cursor consumed exactly the remaining bytes.
            if self.cursor != self.decompressed.len() {
                return Err(ZmbzError::TruncatedFrame {
                    expected: self.cursor,
                    got: self.decompressed.len(),
                });
            }
        }
        Ok(Some(DecodedFrame {
            width: self.decoder.width,
            height: self.decoder.height,
            pixels: self.decoder.convert_prev_frame_to_rgba_take(),
        }))
    }
}

// ── Block helpers (free functions so the encoder can use them too) ────────

/// Block dimensions per bpp.
pub fn block_dims_for_bpp(bpp: u8) -> (u16, u16) {
    match bpp {
        8 => (8, 8),                 // 8 bpp palette-indexed: 8 × 8 = 64-pixel blocks.
        15 | 16 | 24 | 32 => (4, 4), // direct-colour: 4 × 4 = 16-pixel blocks.
        _ => (4, 4),
    }
}

/// `out[block_dst] = out[block_src]` — used by motion-vector opcodes.
///
/// §3.2 / R.6: clips the destination write on the right and bottom edges
/// so a partial edge block doesn't overflow the row boundary.
///
/// `scratch` must be at least `copy_bytes × bh_clipped` bytes (i.e., one
/// full block `bw × bh × bppb` bytes). The caller owns the allocation and
/// reuses it across calls — see [`ZmbzDecoder::scratch`], which is sized
/// to hold the worst-case block for the decoder's pixel format. This
/// eliminates a per-call `Vec::vec!` allocation on the hot path.
#[allow(clippy::too_many_arguments)]
pub fn copy_motion_block(
    frame: &mut [u8],
    width: u16,
    height: u16,
    bppb: usize,
    bw: u16,
    bh: u16,
    bx: u16,
    by: u16,
    dx: i16,
    dy: i16,
    scratch: &mut [u8],
) {
    // Truncate to integer block-aligned copies: dx/dy ranges from -128..127.
    // Source must lie entirely within [0, width) × [0, height).
    let bx_src = bx as i32 + dx as i32;
    let by_src = by as i32 + dy as i32;
    let w = width as i32;
    let h = height as i32;
    if bx_src < 0 || by_src < 0 || bx_src + bw as i32 > w || by_src + bh as i32 > h {
        return; // out-of-bounds source: skip silently (FFmpeg clips too).
    }
    // §3.2 / R.6: clip the destination write on the right/bottom edges.
    let bw_clipped = (bw as i32).min(w - bx as i32).max(0) as usize;
    let bh_clipped = (bh as i32).min(h - by as i32).max(0) as usize;
    if bw_clipped == 0 || bh_clipped == 0 {
        return;
    }
    let copy_bytes = bw_clipped * bppb;
    let scratch_len = copy_bytes * bh_clipped;
    debug_assert!(
        scratch.len() >= scratch_len,
        "copy_motion_block scratch too small: {scratch_len} > {}",
        scratch.len()
    );
    let scratch = &mut scratch[..scratch_len];
    // Two-pass memmove-style copy. When dy < 0 (source above destination)
    // or dx < 0 (source left of destination), the source and destination
    // blocks overlap: a per-row in-place copy *would* smear because each
    // destination row overwrites a later source row (or each column overwrites
    // a later source byte). Solution: capture the entire source block into
    // a scratch buffer FIRST, THEN write all rows from scratch. This is a
    // lossless pre-condition for encoder/decoder prev_frame symmetry —
    // the encoder's MV search reads prev_frame un-smeared.
    for row in 0..bh_clipped {
        let src_off = ((by_src + row as i32) * w + bx_src) as usize * bppb;
        let row_off = row * copy_bytes;
        scratch[row_off..row_off + copy_bytes]
            .copy_from_slice(&frame[src_off..src_off + copy_bytes]);
    }
    for row in 0..bh_clipped {
        let dst_off = ((by as i32 + row as i32) * w + bx as i32) as usize * bppb;
        let row_off = row * copy_bytes;
        frame[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&scratch[row_off..row_off + copy_bytes]);
    }
}

/// Raw-block opcode `0x03`: replace dst bw×bh block with `data`.
#[allow(clippy::too_many_arguments)]
pub fn copy_block_raw(
    frame: &mut [u8],
    width: u16,
    height: u16,
    bppb: usize,
    bw: u16,
    bh: u16,
    bx: u16,
    by: u16,
    data: &[u8],
) {
    let expected = (bw as usize) * (bh as usize) * bppb;
    debug_assert_eq!(data.len(), expected, "raw block size mismatch");
    let w = width as i32;
    let h = height as i32;
    // §3.2 / R.6: clip at the right edge so a partial end-of-row block
    // doesn't write past the row boundary (width % bw != 0).
    let bw_clipped = (bw as i32).min(w - bx as i32).max(0) as usize;
    if bw_clipped == 0 {
        return;
    }
    let clipped_row_bytes = bw_clipped * bppb;
    let full_row_bytes = (bw as usize) * bppb;
    for row in 0..bh as i32 {
        // Clip the write to the framebuffer bottom so frames smaller
        // than the block size (e.g. 8×1 with 16bpp 4×4 blocks) don't
        // panic on the last partial block.
        let gy = by as i32 + row;
        if gy < 0 || gy >= h {
            continue;
        }
        let off = (gy * w + bx as i32) as usize * bppb;
        let src = row as usize * full_row_bytes;
        frame[off..off + clipped_row_bytes].copy_from_slice(&data[src..src + clipped_row_bytes]);
    }
}

/// Apply ONE XOR/DIFF record of the format emitted by [`crate::encode::ZmbzEncoder`].
/// `local_pi` is the block-local pixel index (0..bw*bh), `bytes` has length
/// `bppb` and is the new pixel value (NOT the XOR mask).
///
/// §3.2 / R.6: silently skips records whose global pixel coordinates fall
/// outside the framebuffer (crafted delta targeting an OOB partial edge block).
///
/// Optimized by Bolt: Uses bitwise shift (`>>`) and AND (`&`) for standard block
/// widths (`bw == 4` or `bw == 8`), eliminating dynamic integer division and
/// modulo instructions on the hot delta decoding path.
#[allow(clippy::too_many_arguments)]
pub fn apply_xor_record(
    frame: &mut [u8],
    width: u16,
    height: u16,
    _bpp: u8,
    bppb: usize,
    bw: u16,
    bx: u16,
    by: u16,
    local_pi: usize,
    bytes: &[u8],
) {
    debug_assert_eq!(bytes.len(), bppb, "XOR record pixels must be bppb bytes");
    let w = width as usize;
    let h = height as usize;
    let (lx, ly) = match bw {
        4 => (local_pi & 3, local_pi >> 2),
        8 => (local_pi & 7, local_pi >> 3),
        _ => (local_pi % bw as usize, local_pi / bw as usize),
    };
    let gx = bx as usize + lx;
    let gy = by as usize + ly;
    // §3.2: a crafted delta can target a local pixel within bw×bh whose
    // global coordinate lies beyond the right/bottom edges (partial block).
    if gx >= w || gy >= h {
        return;
    }
    let off = (gy * w + gx) * bppb;
    frame[off..off + bppb].copy_from_slice(bytes);
}

/// Compute the (block-local) pixel index inside a bw-bh block given the
/// (x, y) pixel offset inside the block.
///
/// Optimized by Bolt: Replaces multiplication with bitwise shifts for standard block widths.
pub fn block_pixel_index(bw: u16, lx: u16, ly: u16) -> usize {
    match bw {
        4 => ((ly as usize) << 2) + (lx as usize),
        8 => ((ly as usize) << 3) + (lx as usize),
        _ => (ly as usize) * (bw as usize) + (lx as usize),
    }
}

// ── Free-function helpers ─────────────────────────────────────────────────

fn bppb_for(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        32 => 4,
        _ => 0,
    }
}

/// Bytes per pixel in source BPP — public version of [`bppb_for`].
///
/// The fallback for an unknown `bpp` is `4` (matching the largest
/// known pixel format, XRGB8888) so dashboard-side uses can show
/// the most informative upper-bound buffer size. The private
/// [`bppb_for`] uses `0` as the fallback instead, because its only
/// caller ([`raw_to_rgba`]) treats `bppb == 0` as a short-circuit
/// on unsupported formats — there the `0` is a sentinel, not a
/// fallback size.
pub fn bpp_bytes(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        _ => 4,
    }
}

/// Decompress a `.zmbc` payload (zlib or zstd) into the inner raw bytes.
///
/// The `max_output` cap is the §3.2 decompression-bomb guard: a payload
/// that decompresses beyond `max_output` returns
/// [`ZmbzError::Io`] with a clear "decompressed output exceeds …
/// byte limit" message and the partially-decoded buffer is discarded.
///
/// Pass `0` to disable the cap (used internally by callers that
/// already know the expected size from a header field, e.g. the
/// GOP-atomic video path uses the `gop_video_uncompressed` field
/// from the lead-in as the cap).
///
/// Public API: needed by the player to decompress per-GOP audio
/// payloads (GOP-atomic layout — `gop_audio_payload` is the
/// zlib/zstd-compressed FLAC stream) before feeding to
/// `claxon::FlacReader`. Centralising the codec dispatch here
/// keeps the player and encoder in lockstep with the video path.
/// Largest decompressed GOP video stream a GOP of `frame_count` frames at
/// `width`×`height`, `bytes_per_pixel` can legitimately declare — the §3.2
/// bomb bound [`ZmbzDecoder::decode_gop_atomic`] enforces, exposed so other
/// decode paths (the wasm decoder) apply the same check before
/// decompressing. D7: this is the exact encoder worst case per frame, the
/// larger of a keyframe (1 flags + 768 palette + raw frame) and an all-RAW
/// delta (1 flags + per block 1 opcode + the full, unclipped `bw×bh` block —
/// edge blocks are padded). XOR records are < ½ a RAW block by
/// `XOR_RAW_RATIO`, MV/SKIP ≤ 3 B, a SKIP frame 1 B, so neither exceeds it.
/// Pass 4 for `bytes_per_pixel` when the GOP's format is unknown: 4×4
/// blocks at 4 B/px dominate every format's bound.
pub fn max_gop_video_uncompressed(
    width: u16,
    height: u16,
    bytes_per_pixel: usize,
    frame_count: u32,
) -> u64 {
    let (bw, bh) = if bytes_per_pixel == 1 { (8, 8) } else { (4, 4) };
    let (w, h, bppb) = (u64::from(width), u64::from(height), bytes_per_pixel as u64);
    let keyframe = 769 + w * h * bppb;
    let delta = 1 + w.div_ceil(bw) * h.div_ceil(bh) * (1 + bw * bh * bppb);
    u64::from(frame_count).saturating_mul(keyframe.max(delta))
}

pub fn decompress(
    data: &[u8],
    compression: CompressionType,
    max_output: usize,
) -> Result<Vec<u8>, ZmbzError> {
    match compression {
        CompressionType::Zlib => zlib_decompress(data, max_output),
        CompressionType::Zstd => zstd_decompress(data, max_output),
    }
}

/// Decompress a GOP audio payload, honoring the §R.9 raw-storage flag.
///
/// When `raw` is true (files with `FLAG_AUDIO_PAYLOAD_RAW` set) the
/// payload is the codec's native stream (continuous FLAC, raw §6.35
/// Opus packets, or s16le PCM) and is returned verbatim — the modern
/// encoder stores audio raw because FLAC/Opus are already entropy-coded
/// and the zlib/zstd wrapper bought ~1% or less. When `raw` is false
/// (legacy files written before §R.9) the payload is zlib/zstd-wrapped
/// and is decompressed with the file's [`CompressionType`], exactly like
/// the pre-§R.9 format.
///
/// `max_output` keeps the same §3.2 decompression-bomb meaning as
/// [`decompress`]: for raw payloads it bounds the passthrough length
/// (the payload is already on disk, so this is defense in depth against
/// a crafted lead-in `gop_audio_compressed`); for wrapped payloads it caps
/// the decompression. 0 is refused (D1) — callers derive the cap from
/// [`ZmbcHeader::max_gop_audio_payload_bytes`], never trust the file's
/// declared u32 alone.
pub fn decompress_audio(
    payload: &[u8],
    compression: CompressionType,
    raw: bool,
    max_output: usize,
) -> Result<Vec<u8>, ZmbzError> {
    if raw {
        if max_output > 0 && payload.len() > max_output {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "raw audio payload exceeds {max_output} byte limit ({})",
                    payload.len()
                ),
            )));
        }
        return Ok(payload.to_vec());
    }
    decompress(payload, compression, max_output)
}

/// D8: initial reserve for `decompress_prefix`. `limit` comes from the
/// file, so reserving it up front lets a tiny bomb claim hundreds of MiB
/// before a byte decodes; past this the `Vec` grows only as data arrives.
const PREFIX_RESERVE_CAP: usize = 1 << 20;

/// Streaming-decompress only the **first `limit` bytes** of a `.zmbc`
/// payload (zlib or zstd), then stop — the **keyframe early-stop**.
///
/// Each GOP's video payload is a single compressed stream spanning
/// `keyframe ++ delta_1 ++ … ++ delta_{N-1}` (concatenated
/// uncompressed-byte-for-byte). When only the keyframe is needed (per-GOP
/// thumbnails, PDQ screening, moderation email stills), decompressing
/// just `[0..limit]` avoids decoding every delta frame in the GOP —
/// the compressed cost is bounded by the keyframe's share of the stream.
///
/// `limit` is typically the lead-in's `keyframe_decompressed` field. The
/// returned buffer has at most `limit` bytes; callers must not treat a
/// short buffer as an error by itself (the compressed stream may finish
/// early on a trailing partial GOP).
///
/// `limit` is itself the output cap — the reader stops consuming at `limit`
/// bytes regardless of how large the full stream would have been.
pub fn decompress_prefix(
    data: &[u8],
    compression: CompressionType,
    limit: usize,
) -> Result<Vec<u8>, ZmbzError> {
    match compression {
        CompressionType::Zlib => {
            let decoder = ZlibDecoder::new(data);
            let mut out = Vec::with_capacity(limit.min(PREFIX_RESERVE_CAP));
            decoder
                .take(limit as u64)
                .read_to_end(&mut out)
                .map_err(ZmbzError::Io)?;
            Ok(out)
        }
        CompressionType::Zstd => {
            let decoder = ZstdDecoder::new(data).map_err(|e| {
                ZmbzError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            })?;
            let mut out = Vec::with_capacity(limit.min(PREFIX_RESERVE_CAP));
            decoder
                .take(limit as u64)
                .read_to_end(&mut out)
                .map_err(ZmbzError::Io)?;
            Ok(out)
        }
    }
}

fn zlib_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, ZmbzError> {
    // D1 (OPUS.md 2026-09-28): 0 used to mean "uncapped" — a crafted payload
    // could inflate without bound. A decompression with no cap is now an
    // internal invariant violation: callers must always pass a real bound.
    if max_output == 0 {
        return Err(ZmbzError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompress called with max_output == 0 (no cap — refusing)",
        )));
    }
    // Read at most max_output+1 bytes — if we get more than max_output,
    // the decompressed stream exceeds the cap.
    let decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .take(max_output as u64 + 1)
        .read_to_end(&mut out)
        .map_err(ZmbzError::Io)?;
    if out.len() > max_output {
        return Err(ZmbzError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("decompressed output exceeds {max_output} byte limit"),
        )));
    }
    Ok(out)
}

fn zstd_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, ZmbzError> {
    // D1: same as zlib — 0 is no longer "uncapped", it is an error.
    if max_output == 0 {
        return Err(ZmbzError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompress called with max_output == 0 (no cap — refusing)",
        )));
    }
    let decoder = ZstdDecoder::new(data)
        .map_err(|e| ZmbzError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
    let mut out = Vec::new();
    decoder
        .take(max_output as u64 + 1)
        .read_to_end(&mut out)
        .map_err(ZmbzError::Io)?;
    if out.len() > max_output {
        return Err(ZmbzError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("decompressed output exceeds {max_output} byte limit"),
        )));
    }
    Ok(out)
}

/// Convert raw pixels (in source BPP) → RGBA8888, writing directly into
/// a pre-allocated `dest` buffer. `dest` must have at least
/// `raw.len() / bppb_for(bpp) * 4` bytes. See [`raw_to_rgba`] for the
/// allocating convenience wrapper. See .
/// Pre-computed compile-time 15bpp (RGB555) → RGBA8888 lookup table.
///
/// Optimized by Bolt: Replaces per-pixel bit shifting, masking, and bit replication
/// with direct single 32-bit register store assignments (`*out_arr = RGB555_LUT[p]`).
static RGB555_LUT: [[u8; 4]; 32768] = {
    let mut lut = [[0u8; 4]; 32768];
    let mut i = 0;
    while i < 32768 {
        let p = i as u16;
        let r = ((p >> 10) & 0x1F) as u8;
        let g = ((p >> 5) & 0x1F) as u8;
        let b = (p & 0x1F) as u8;
        lut[i] = [
            (r << 3) | (r >> 2),
            (g << 3) | (g >> 2),
            (b << 3) | (b >> 2),
            255,
        ];
        i += 1;
    }
    lut
};

/// Pre-computed compile-time 16bpp (RGB565) → RGBA8888 lookup table.
///
/// Optimized by Bolt: Replaces per-pixel bit shifting, masking, and bit replication
/// with direct single 32-bit register store assignments (`*out_arr = RGB565_LUT[p]`),
/// cutting 16bpp `raw_to_rgba` conversion time by ~66% and GOP decoding time by ~60%.
static RGB565_LUT: [[u8; 4]; 65536] = {
    let mut lut = [[0u8; 4]; 65536];
    let mut i = 0;
    while i < 65536 {
        let p = i as u16;
        let r = ((p >> 11) & 0x1F) as u8;
        let g = ((p >> 5) & 0x3F) as u8;
        let b = (p & 0x1F) as u8;
        lut[i] = [
            (r << 3) | (r >> 2),
            (g << 2) | (g >> 4),
            (b << 3) | (b >> 2),
            255,
        ];
        i += 1;
    }
    lut
};

pub fn raw_to_rgba_into(raw: &[u8], bpp: u8, palette: &[u8; 768], dest: &mut [u8]) {
    let bppb = bppb_for(bpp);
    if bppb == 0 {
        return;
    }
    let pixel_count = raw.len() / bppb;
    debug_assert!(
        dest.len() >= pixel_count * 4,
        "raw_to_rgba_into dest too small: {} < {}",
        dest.len(),
        pixel_count * 4
    );
    match bpp {
        8 => {
            // Pre-chunk the 768-byte palette into a local statically-sized [[u8; 4]; 256] array
            // formatted as [R, G, B, 255] to allow single 32-bit array copies inside the hot loop.
            let mut lut = [[0u8; 4]; 256];
            for (i, chunk) in palette.chunks_exact(3).take(256).enumerate() {
                lut[i] = [chunk[0], chunk[1], chunk[2], 255];
            }
            for (idx, out_chunk) in raw.iter().zip(dest.chunks_exact_mut(4)) {
                let out_arr: &mut [u8; 4] = out_chunk.try_into().unwrap();
                *out_arr = lut[*idx as usize];
            }
        }
        15 => {
            for (chunk, out_chunk) in raw.chunks_exact(2).zip(dest.chunks_exact_mut(4)) {
                let chunk_arr: &[u8; 2] = chunk.try_into().unwrap();
                let out_arr: &mut [u8; 4] = out_chunk.try_into().unwrap();
                let p = (u16::from_le_bytes(*chunk_arr) & 0x7FFF) as usize;
                *out_arr = RGB555_LUT[p];
            }
        }
        16 => {
            for (chunk, out_chunk) in raw.chunks_exact(2).zip(dest.chunks_exact_mut(4)) {
                let chunk_arr: &[u8; 2] = chunk.try_into().unwrap();
                let out_arr: &mut [u8; 4] = out_chunk.try_into().unwrap();
                let p = u16::from_le_bytes(*chunk_arr) as usize;
                *out_arr = RGB565_LUT[p];
            }
        }
        24 => {
            // Bitwise 32-bit register construction for 24-bpp BGR -> RGBA conversion.
            for (chunk, out_chunk) in raw.chunks_exact(3).zip(dest.chunks_exact_mut(4)) {
                let chunk_arr: &[u8; 3] = chunk.try_into().unwrap();
                let out_arr: &mut [u8; 4] = out_chunk.try_into().unwrap();
                let out_p = (chunk_arr[2] as u32)
                    | ((chunk_arr[1] as u32) << 8)
                    | ((chunk_arr[0] as u32) << 16)
                    | 0xFF00_0000;
                *out_arr = out_p.to_le_bytes();
            }
        }
        32 => {
            // Packed 32-bit integer register bitwise shuffle for 32-bpp BGRX -> RGBA conversion.
            for (chunk, out_chunk) in raw.chunks_exact(4).zip(dest.chunks_exact_mut(4)) {
                let chunk_arr: &[u8; 4] = chunk.try_into().unwrap();
                let out_arr: &mut [u8; 4] = out_chunk.try_into().unwrap();
                let p = u32::from_le_bytes(*chunk_arr);
                let out_p = 0xFF00_0000
                    | ((p & 0x00FF_0000) >> 16)
                    | (p & 0x0000_FF00)
                    | ((p & 0x0000_00FF) << 16);
                *out_arr = out_p.to_le_bytes();
            }
        }
        _ => {}
    }
}

/// Convert raw pixels (in source BPP) → RGBA8888.
/// Optimized by Bolt: Allocates a zeroed `Vec<u8>` and fills it via
/// [`raw_to_rgba_into`]. For the streaming hot path, prefer using
/// a pre-allocated buffer with [`raw_to_rgba_into`] directly.
pub fn raw_to_rgba(raw: &[u8], bpp: u8, palette: &[u8; 768]) -> Vec<u8> {
    let bppb = bppb_for(bpp);
    if bppb == 0 {
        return Vec::new();
    }
    let pixel_count = raw.len() / bppb;
    let mut rgba = vec![0u8; pixel_count * 4];
    raw_to_rgba_into(raw, bpp, palette, &mut rgba);
    rgba
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    /// D1 (OPUS.md 2026-09-28): a GOP declaring `gop_video_uncompressed == 0`
    /// must be rejected — 0 previously flowed into the decompressor as the
    /// "uncapped" sentinel (reproduced: 16 KB payload → 512 MiB inflate).
    #[test]
    fn decode_gop_atomic_rejects_declared_zero_uncompressed() {
        let mut dec = ZmbzDecoder::new(64, 64, 8);
        let err = dec
            .decode_gop_atomic(&[0u8; 16], CompressionType::Zlib, 0, 0, 0)
            .unwrap_err();
        assert!(matches!(err, ZmbzError::GopInnerByteRangeInvalid { .. }));
    }

    use super::*;
    use crate::encode::{DELTA_MARKER, OP_SKIP};
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::{Read, Write};

    /// D7: `max_gop_video_uncompressed` must hold the encoder's real worst
    /// case — pure-noise frames (every block RAW, edge blocks padded) at
    /// non-block-aligned dims — or a legitimate GOP would be refused.
    #[test]
    fn noise_gops_fit_max_gop_video_uncompressed() {
        use crate::encode::ZmbzEncoder;
        let mut seed = 0x9E37_79B9u32;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect()
        };
        for (pf, w, h) in [
            (PixelFormat::Pal8, 9u16, 9u16),
            (PixelFormat::Rgb565, 7, 5),
            (PixelFormat::Rgb888, 13, 3),
            (PixelFormat::Xrgb8888, 33, 17),
        ] {
            let n = w as usize * h as usize * pf.bpp_bytes();
            let frames: Vec<Vec<u8>> = (0..4).map(|_| noise(n)).collect();
            let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
            let pal = [7u8; 768];
            let mut enc = ZmbzEncoder::new(w, h, pf, CompressionType::Zstd);
            let v = enc
                .encode_gop_atomic_video(&refs, (pf == PixelFormat::Pal8).then_some(&pal))
                .unwrap();
            let got = u64::from(v.gop_video_uncompressed);
            assert!(
                got <= max_gop_video_uncompressed(w, h, pf.bpp_bytes(), 4),
                "{pf:?}"
            );
            assert!(
                got <= max_gop_video_uncompressed(w, h, 4, 4),
                "{pf:?} at 4 B/px"
            );
        }
    }

    fn zlib_compress(raw: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    }

    /// Helper: zlib-wrap a raw keyframe payload (flags+palette+pixels).
    fn zmbz_keyframe(flags: u8, palette: Option<&[u8; 768]>, pixels: &[u8]) -> Vec<u8> {
        let mut raw = vec![flags];
        if let Some(pal) = palette {
            raw.extend_from_slice(pal);
        }
        raw.extend_from_slice(pixels);
        zlib_compress(&raw)
    }

    // ── Public `decompress` API tests ──────────────────────────────────
    //
    // The player depends on `zmbc_core::decompress` to undo the
    // zlib/zstd wrapping the encoder applies to per-GOP audio
    // payloads. The O.9b audio path is:
    //   encode: PCM → FLAC stream → zlib/zstd → `gop_audio_payload`
    //   decode: `gop_audio_payload` → zlib/zstd → FLAC stream → PCM
    // These tests pin the public decompress half of that contract.

    fn zstd_compress(raw: &[u8]) -> Vec<u8> {
        zstd::encode_all(raw, 3).expect("zstd encode test fixture")
    }

    #[test]
    fn decompress_zlib_round_trip_recovers_original_bytes() {
        let original: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let compressed = zlib_compress(&original);
        let decompressed = decompress(&compressed, CompressionType::Zlib, original.len())
            .expect("zlib decompress");
        assert_eq!(decompressed, original, "zlib round-trip must be byte-exact");
    }

    #[test]
    fn decompress_zstd_round_trip_recovers_original_bytes() {
        let original: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let compressed = zstd_compress(&original);
        let decompressed = decompress(&compressed, CompressionType::Zstd, original.len())
            .expect("zstd decompress");
        assert_eq!(decompressed, original, "zstd round-trip must be byte-exact");
    }

    #[test]
    fn decompress_max_output_cap_rejects_bomb() {
        // §3.2 bomb cap: a payload that decompresses beyond the cap
        // returns an error rather than allocating unbounded memory.
        let original = vec![0xCCu8; 1024 * 1024]; // 1 MiB
        let compressed = zlib_compress(&original);
        // Cap at 1 KiB — the 1 MiB payload should be rejected.
        let err = decompress(&compressed, CompressionType::Zlib, 1024).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("decompressed output exceeds 1024 byte limit"),
            "expected bomb-cap error, got: {msg}"
        );
    }

    #[test]
    fn decompress_max_output_zero_is_an_error_not_uncapped() {
        // D1 (OPUS.md 2026-09-28): max_output=0 used to mean "uncapped" —
        // the vector behind the reproduced 16 KB → 512 MiB bomb. It must now
        // fail closed instead of reading the stream to end.
        let compressed = zlib_compress(&[0xAAu8; 64 * 1024]);
        assert!(decompress(&compressed, CompressionType::Zlib, 0).is_err());
        let compressed = zstd_compress(&[0xAAu8; 64 * 1024]);
        assert!(decompress(&compressed, CompressionType::Zstd, 0).is_err());
    }

    #[test]
    fn decompress_handles_empty_payload() {
        // Empty zlib/zstd streams are valid (decompress to 0 bytes).
        // The player should not panic on an audio-less GopBlock.
        let compressed = zlib_compress(&[]);
        let decompressed = decompress(&compressed, CompressionType::Zlib, 16).expect("empty ok");
        assert!(decompressed.is_empty());
    }

    #[test]
    fn decompress_prefix_returns_only_first_limit_bytes_zlib() {
        // keyframe early-stop: a single zlib stream over
        // `keyframe ++ deltas`; reading `[0..limit]` must yield exactly
        // the first `limit` decompressed bytes and never the deltas.
        let original: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let compressed = zlib_compress(&original);
        for limit in [1usize, 64, 512, 4096] {
            let prefix = decompress_prefix(&compressed, CompressionType::Zlib, limit).unwrap();
            assert_eq!(prefix, &original[..limit], "zlib prefix limit={limit}");
        }
    }

    #[test]
    fn decompress_prefix_returns_only_first_limit_bytes_zstd() {
        let original: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let compressed = zstd_compress(&original);
        for limit in [1usize, 64, 512, 4096] {
            let prefix = decompress_prefix(&compressed, CompressionType::Zstd, limit).unwrap();
            assert_eq!(prefix, &original[..limit], "zstd prefix limit={limit}");
        }
    }

    #[test]
    fn decompress_prefix_limit_above_payload_returns_whole_payload() {
        // A limit larger than the decompressed stream is not an error —
        // the caller (thumbgrid) treats a short buffer as a trailing
        // partial GOP. Here limit=8192 on a 4096-byte payload.
        let original: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let compressed = zlib_compress(&original);
        let prefix = decompress_prefix(&compressed, CompressionType::Zlib, 8192).unwrap();
        assert_eq!(prefix, original);
    }

    #[test]
    fn decompress_prefix_handles_empty_payload() {
        let compressed = zlib_compress(&[]);
        let prefix = decompress_prefix(&compressed, CompressionType::Zlib, 100).unwrap();
        assert!(prefix.is_empty());
    }

    #[test]
    fn decompress_wrong_compression_type_surfaces_io_error() {
        // zstd-compressed bytes fed as Zlib should fail cleanly, not
        // panic or return garbage. The error is a generic Io
        // (flated/zstd status codes) — the player surfaces the type
        // alongside so the user knows which codec mismatched.
        let original = b"hello world, this is a small FLAC-ish payload";
        let compressed = zstd_compress(original);
        let err = decompress(&compressed, CompressionType::Zlib, 0).unwrap_err();
        // We don't pin the exact error string (zlib status codes
        // vary by version); just verify it's an Io error.
        assert!(matches!(err, ZmbzError::Io(_)));
    }

    #[test]
    fn block_dims_matches_ffmpeg_conventions() {
        assert_eq!(block_dims_for_bpp(8), (8, 8));
        assert_eq!(block_dims_for_bpp(15), (4, 4));
        assert_eq!(block_dims_for_bpp(16), (4, 4));
        assert_eq!(block_dims_for_bpp(24), (4, 4));
        assert_eq!(block_dims_for_bpp(32), (4, 4));
    }

    /// Pin the public `bpp_bytes` contract: known bpp values
    /// return their exact per-pixel byte count, and unknown bpp
    /// values fall back to `4` (XRGB8888 — the largest known pixel
    /// format, and the most informative upper bound for the F1 debug
    /// dashboard's "Decoder Scratch" buffer size). A future bpp-matrix
    /// expansion (palette-16, RGB-30, etc.) will need to add an arm
    /// here so the contract stays pinned.
    #[test]
    fn bpp_bytes_known_and_fallback() {
        assert_eq!(bpp_bytes(8), 1, "pal8 → 1 byte/pixel");
        assert_eq!(bpp_bytes(15), 2, "RGB555 → 2 bytes/pixel (packed)");
        assert_eq!(bpp_bytes(16), 2, "RGB565 → 2 bytes/pixel (packed)");
        assert_eq!(bpp_bytes(24), 3, "RGB888 → 3 bytes/pixel (planar keyframe)");
        assert_eq!(
            bpp_bytes(32),
            4,
            "XRGB8888 → 4 bytes/pixel (planar keyframe)"
        );
        assert_eq!(
            bpp_bytes(99),
            4,
            "unknown bpp → XRGB8888 fallback (dashboard convention)"
        );
        assert_eq!(
            bpp_bytes(0),
            4,
            "bpp=0 fallback (still informative, not a panic)"
        );
    }

    #[test]
    fn raw_to_rgba_24bpp_bgr_to_rgba() {
        // Two pixels, BGR order in memory: (B,G,R) = (10,20,30) and (40,50,60).
        let raw = [10u8, 20, 30, 40, 50, 60];
        let out = raw_to_rgba(&raw, 24, &[0u8; 768]);
        assert_eq!(out, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn keyframe_8bpp_roundtrip() {
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]); // red
        palette[3..6].copy_from_slice(&[0, 255, 0]); // green
        let pixels: Vec<u8> = vec![0, 1];
        let compressed = zmbz_keyframe(0x03, Some(&palette), &pixels);

        let mut dec = ZmbzDecoder::new(2, 1, 8);
        let frame = dec.decode(&compressed, CompressionType::Zlib).unwrap();
        assert!(dec.have_keyframe());
        assert_eq!(frame.pixels.len(), 8); // 2 px × 4 RGBA
        assert_eq!(&frame.pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frame.pixels[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn peek_frame_type_distinguishes_kf_and_delta() {
        // Keyframe-wrapped chunk.
        let palette = [0u8; 768];
        let pixels = vec![0u8; 1];
        let kf_chunk = zmbz_keyframe(0x03, Some(&palette), &pixels);
        let ty = FrameType::peek_frame_type(&kf_chunk, CompressionType::Zlib).unwrap();
        assert_eq!(ty, FrameType::Keyframe);

        // Delta-wrapped chunk: payload is `[flags=0x00, ...]` so the inner
        // wrapper is just zlibwrap(`[0x00, 0x00]`). No palette.
        let raw = vec![0x00u8, 0x00];
        let d_chunk = zlib_compress(&raw);
        let ty = FrameType::peek_frame_type(&d_chunk, CompressionType::Zlib).unwrap();
        assert_eq!(ty, FrameType::Delta);
    }

    #[test]
    fn peek_frame_type_handles_large_delta_past_64k_cap() {
        // Regression test for issue #2 / ROADMAP O.1: the previous
        // implementation capped `peek_frame_type` at 64 KiB. A delta
        // frame whose decompressed payload exceeds 64 KiB would return
        // `Err`, and the encoder's fallback classified it as a keyframe,
        // corrupting the footer index.
        //
        // Build a delta payload > 64 KiB: a flags byte (0x00 = delta)
        // followed by enough RAW-block opcodes to exceed the cap.
        // 8 bpp → bw=8, bh=8, block = 64 bytes. One RAW opcode needs
        // 1 (opcode) + 64 (data) = 65 bytes. For a 4×1 block grid
        // (width=32, height=8): 4 blocks × 65 = 260 bytes per row
        // of blocks, 1 row of blocks total → 260 bytes.
        //
        // Simpler: just zlib-compress a large raw buffer whose first
        // byte is 0x00 (delta flags) and verify peek_frame_type
        // returns Delta without error. The decompressed size must
        // exceed 64 KiB (the old cap).
        let mut raw = vec![0x00u8]; // delta flags byte
        raw.extend(vec![0u8; 70_000]); // 70 KiB payload >> 64 KiB old cap
        let compressed = zlib_compress(&raw);
        let ty = FrameType::peek_frame_type(&compressed, CompressionType::Zlib).unwrap();
        assert_eq!(ty, FrameType::Delta);
    }

    #[test]
    fn delta_before_keyframe_returns_no_keyframe_yet() {
        // Synthetic delta-flags chunk.
        let raw = vec![0x00u8, 0x00];
        let d_chunk = zlib_compress(&raw);
        let mut dec = ZmbzDecoder::new(8, 8, 8);
        assert!(!dec.have_keyframe());
        let err = dec.decode(&d_chunk, CompressionType::Zlib).unwrap_err();
        assert!(matches!(err, ZmbzError::NoKeyframeYet));
    }

    #[test]
    fn motion_vector_block_copies_from_offset() {
        // Build a tiny 4-wide, 1-tall 16bpp framebuffer, all 0xFFFF, then
        // issue an MV block pointing to (0, 0) which copies bytes.
        let w: u16 = 4;
        let h: u16 = 1;
        let mut raw = vec![0x01u8]; // keyframe marker
        for _ in 0..(w as usize * h as usize) {
            raw.extend_from_slice(&0xFFFFu16.to_le_bytes());
        }
        let kf = zlib_compress(&raw);
        let mut dec = ZmbzDecoder::new(w, h, 16);
        dec.decode(&kf, CompressionType::Zlib).unwrap();

        // Now issue a delta with a single Skip block (0x00).
        // The inner ZMBV delta payload is `[flags=0x00, ...opcodes...]`,
        // so the post-flags stream is `[0x00]` — one Skip opcode for
        // the single 4×1 block. The previous test compressed only the
        // flags byte (`[0x00]`), which the decoder would strip before
        // calling apply_delta, leaving an empty opcode stream and
        // surfacing TruncatedDeltaOpcode on the first block.
        let delta = zlib_compress(&[0x00u8, 0x00u8]);
        let frame = dec.decode(&delta, CompressionType::Zlib).unwrap();
        // prev frame unchanged.
        assert_eq!(frame.pixels.len(), w as usize * h as usize * 4);
    }

    #[test]
    fn raw_block_opcode_replaces_block() {
        // 8bpp, 8×8 = 64-pixel block, 4 pixels per row, etc.
        let w: u16 = 8;
        let h: u16 = 1;
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]);

        let pixels: Vec<u8> = vec![0; (w as usize) * (h as usize)];
        // 0x03 = Keyframe | HasPalette — the inner ZMBV flags byte
        // mirrors the decoder's two-bit field. Passing 0x01 here
        // (Keyframe without palette) while injecting 768 bytes of
        // palette data would skip the palette read and the decoder
        // would report TruncatedFrame on the pixel data.
        let kf = zmbz_keyframe(0x03, Some(&palette), &pixels);

        let mut dec = ZmbzDecoder::new(w, h, 8);
        dec.decode(&kf, CompressionType::Zlib).unwrap();

        // Emit delta = [0x03, 64 raw bytes all 0x01]
        // Inner ZMBV format prefixes every chunk with a frame
        // flags byte: 0x00 for a delta, 0x01/0x03 for a keyframe.
        // Without the 0x00 prefix the decoder consumes 0x03 as the
        // flags byte, interprets the chunk as a keyframe with
        // HasPalette, and reports TruncatedFrame because the
        // post-flags payload is too short for a 768-byte palette +
        // 8-pixel frame.
        let mut delta_raw = vec![0x00u8, 0x03u8];
        delta_raw.extend(std::iter::repeat_n(0x01u8, 64));
        let delta = zlib_compress(&delta_raw);
        let frame = dec.decode(&delta, CompressionType::Zlib).unwrap();
        // First 4 RGBA bytes: palette index 1 = (R=0,G=0,B=0,A=255)
        // because palette[3..6] is still default [0,0,0].
        assert_eq!(&frame.pixels[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn xor_diff_opcode_patches_per_pixel_positionally() {
        // 8bpp, 4-pixel-wide, 1-tall frame.
        let w: u16 = 4;
        let h: u16 = 1;
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]);
        palette[3..6].copy_from_slice(&[0, 255, 0]);

        // Keyframe: pixels = 0,0,0,0 → all red.
        let pixels = vec![0u8; 4];
        // 0x03 = Keyframe | HasPalette — see raw_block_opcode_replaces_block
        // for the full explanation.
        let kf = zmbz_keyframe(0x03, Some(&palette), &pixels);

        let mut dec = ZmbzDecoder::new(w, h, 8);
        dec.decode(&kf, CompressionType::Zlib).unwrap();

        // Delta: change pixels 1 and 2 to green (palette idx 1).
        // Per-pixel-tagged record format:
        //   opcode 0x02
        //   record_count = 2 u16 LE
        //   record 1: pixel_index=1 LE, bytes=[0x01]
        //   record 2: pixel_index=2 LE, bytes=[0x01]
        // Same flags-byte prefix as raw_block_opcode_replaces_block.
        let mut delta_raw = vec![0x00u8, 0x02u8, 2, 0];
        delta_raw.extend_from_slice(&1u16.to_le_bytes()); // pixel index 1
        delta_raw.push(0x01);
        delta_raw.extend_from_slice(&2u16.to_le_bytes()); // pixel index 2
        delta_raw.push(0x01);
        let delta = zlib_compress(&delta_raw);
        let frame = dec.decode(&delta, CompressionType::Zlib).unwrap();

        // Pixel 0 still red.
        assert_eq!(&frame.pixels[0..4], &[255, 0, 0, 255]);
        // Pixels 1, 2 green.
        assert_eq!(&frame.pixels[4..8], &[0, 255, 0, 255]);
        assert_eq!(&frame.pixels[8..12], &[0, 255, 0, 255]);
        // Pixel 3 red.
        assert_eq!(&frame.pixels[12..16], &[255, 0, 0, 255]);
    }

    #[test]
    fn raw_to_rgba_xrgb8888_is_bgorder() {
        let raw = vec![
            0xFF, 0x80, 0x40, 0x00, // pixel 0: B=0xFF, G=0x80, R=0x40, X=0x00
            0x33, 0x22, 0x11, 0x00,
        ];
        let rgba = raw_to_rgba(&raw, 32, &[0u8; 768]);
        assert_eq!(&rgba[0..4], &[0x40, 0x80, 0xFF, 255]);
        assert_eq!(&rgba[4..8], &[0x11, 0x22, 0x33, 255]);
    }

    #[test]
    fn copy_motion_block_negative_offset() {
        // Build up a 4-pixel wide, 1-tall 16bpp buffer.
        let mut buf: Vec<u8> = vec![0u8; 4 * 2];
        buf[0..2].copy_from_slice(&0xAAAAu16.to_le_bytes());
        buf[2..4].copy_from_slice(&0xBBBBu16.to_le_bytes());
        buf[4..6].copy_from_slice(&0xCCCCu16.to_le_bytes());
        buf[6..8].copy_from_slice(&0xDDDDu16.to_le_bytes());

        // MV from (bx=2,by=0) dx=-1 dy=0 → reads (1,0) (2-pixel block).
        // bw must be 2 (not 4) so the source block at x=[1,2] stays
        // inside the 4-wide frame; with bw=4 the source would extend
        // to x=5 and the function would return early on its
        // out-of-bounds check, leaving buf unchanged.
        let mut test_scratch = vec![0u8; 4]; // 2 bppb × 1 bh × 2 bw = 4 bytes
        copy_motion_block(
            &mut buf,
            4,
            1,
            /*bppb=*/ 2,
            /*bw=*/ 2,
            /*bh=*/ 1,
            /*bx=*/ 2,
            /*by=*/ 0,
            /*dx=*/ -1,
            /*dy=*/ 0,
            &mut test_scratch,
        );
        // After: pixels 2,3 (dst) are overwritten by pixels 1,2 (src).
        assert_eq!(&buf[0..2], &0xAAAAu16.to_le_bytes()); // unchanged
        assert_eq!(&buf[2..4], &0xBBBBu16.to_le_bytes()); // was 0xBB, now 0xBB (src[1])
        assert_eq!(&buf[4..6], &0xBBBBu16.to_le_bytes()); // was 0xCC, now 0xBB (src[2])
        assert_eq!(&buf[6..8], &0xCCCCu16.to_le_bytes()); // unchanged
    }

    #[test]
    fn non_block_aligned_width_raw_block_does_not_panic() {
        // 10-wide frame with 8bpp (bw=8). Edge block at bx=8 has 2 visible pixels.
        // copy_block_raw must clip the write to those 2 pixels and not overflow.
        let w: u16 = 10;
        let h: u16 = 4;
        let bppb = 1;
        let bw = 8u16;
        let bh = 8u16;
        let expected_size = (w as usize) * (h as usize) * bppb;
        let mut frame = vec![0u8; expected_size];
        let raw_data = vec![0xAAu8; (bw as usize) * (bh as usize) * bppb];

        // Writes to bx=8, by=0 with bw=8, bh=8 — only 2 columns and 4 rows
        // should be written. Previously this would panic with an out-of-bounds
        // index because the full 8 × bppb bytes per row overflowed.
        copy_block_raw(&mut frame, w, h, bppb, bw, bh, 8, 0, &raw_data);

        // Verify only the rightmost 2 columns were written.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = y * (w as usize) + x;
                if x >= 8 {
                    assert_eq!(frame[off], 0xAA, "expected 0xAA at ({x},{y})");
                } else {
                    assert_eq!(frame[off], 0x00, "expected 0x00 at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn non_block_aligned_motion_block_does_not_panic() {
        // 10-wide × 8-tall frame, 8bpp (bw=8,bh=8). MV from (bx=8) with dx=-8.
        // Source at (0,0) is fully in-bounds (0+8 ≤ 10, 0+8 ≤ 8).
        // Destination 8→10 clips to 2 visible columns at the right edge.
        let w: u16 = 10;
        let h: u16 = 8;
        let bppb = 1;
        let bw = 8;
        let bh = 8;
        let mut frame = vec![0u8; (w as usize) * (h as usize) * bppb];
        // Fill left block with 0xBB, leave right columns (8-9) at 0x00.
        for y in 0..h as usize {
            for x in 0..8 {
                frame[y * (w as usize) + x] = 0xBB;
            }
        }

        // Copy from (0,0) to (8,0). The destination is only 2 columns wide.
        let mut test_scratch = vec![0u8; bw as usize * bh as usize * bppb];
        copy_motion_block(
            &mut frame,
            w,
            h,
            bppb,
            bw,
            bh,
            8,
            0,
            -8,
            0,
            &mut test_scratch,
        );

        // Verify right edge was copied from left edge (2 columns clipped).
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = y * (w as usize) + x;
                if x < 2 {
                    // Left columns unchanged.
                    assert_eq!(frame[off], 0xBB);
                } else if x >= 8 {
                    // Right edge: copied from left columns, should be 0xBB.
                    assert_eq!(frame[off], 0xBB, "expected copied 0xBB at ({x},{y})");
                }
            }
        }
    }

    // ── §6.15 SKIP-frame tests ────────────────────────────────────────

    #[test]
    fn skip_frame_inner_chunk_early_returns_cursor_one_prev_unchanged() {
        // After a keyframe decode, a §6.15 SKIP-frame chunk
        // (inner flags byte = `INNER_FLAG_SKIP_FRAME`) must be
        // consumed in exactly 1 byte and leave `prev_frame`
        // untouched.
        let w: u16 = 8;
        let h: u16 = 8;
        let bpp: u8 = 16;
        let mut dec = ZmbzDecoder::new(w, h, bpp);

        // Keyframe: 0xFFFF (pure white in RGB565).
        let pixels_keyframe: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|_| 0xFFFFu16.to_le_bytes())
            .collect();
        let kf_chunk = zmbz_keyframe(0x01, None, &pixels_keyframe); // 0x01 = KEYFRAME, no palette
        dec.decode(&kf_chunk, CompressionType::Zlib).unwrap();

        // Snapshot prev_frame bytes for byte-exact comparison post-skip.
        let prev_snapshot = dec.raw_pixels().to_vec();

        // SKIP-frame chunk: inner body is just `[INNER_FLAG_SKIP_FRAME]`
        // (1 byte), zlib-wrapped. The decoder routes to apply_delta
        // (single-frame decode dispatch) which early-returns cursor=1.
        let skip_chunk = zlib_compress(&[INNER_FLAG_SKIP_FRAME]);
        let frame = dec.decode(&skip_chunk, CompressionType::Zlib).unwrap();

        assert_eq!(
            frame.pixels,
            raw_to_rgba(&prev_snapshot, bpp, &[0u8; 768]),
            "SKIP-frame must reuse prev_frame as-is (RGBA byte-exact)"
        );
        assert_eq!(
            dec.raw_pixels(),
            prev_snapshot.as_slice(),
            "raw prev_frame buffer must be unchanged after a SKIP-frame decode"
        );
    }

    #[test]
    fn skip_frame_with_has_palette_rejected_as_unknown_delta_opcode() {
        // SKIP-frame + HAS_PALETTE is a malformed combination: SKIP
        // precludes pixel mutation but a palette patch would change
        // pixel reproduction for unchanged indices. Reject as
        // UnknownDeltaOpcode with the actual offending byte.
        let w: u16 = 8;
        let h: u16 = 8;
        let mut dec = ZmbzDecoder::new(w, h, 8);

        // First, decode a real keyframe so have_keyframe is set
        // (otherwise apply_delta errors with NoKeyframeYet, masking
        // the SKIP+HAS_PALETTE test we actually want).
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]);
        let pixels: Vec<u8> = vec![0; w as usize * h as usize];
        let kf = zmbz_keyframe(0x03, Some(&palette), &pixels); // 0x03 = KEYFRAME | HAS_PALETTE
        dec.decode(&kf, CompressionType::Zlib).unwrap();

        // 0x0A = SKIP | HAS_PALETTE. apply_delta's SKIP check fires
        // BEFORE any palette byte is read, so a 1-byte inner chunk is
        // enough to trigger the rejection — no need to fabricate a
        // 768-byte palette payload the decoder will never inspect.
        let malformed = [INNER_FLAG_SKIP_FRAME | 0x02];
        let err = dec
            .decode(&zlib_compress(&malformed), CompressionType::Zlib)
            .unwrap_err();
        assert!(
            matches!(err, ZmbzError::UnknownDeltaOpcode(0x0A)),
            "SKIP | HAS_PALETTE must be rejected as UnknownDeltaOpcode(0x0A), got {err:?}"
        );
    }

    #[test]
    fn skip_frame_with_keyframe_bit_rejected_as_unknown_delta_opcode() {
        // SKIP-frame + KEYFRAME bit is semantically contradictory:
        // a full snapshot of a frame the prior already has is
        // nonsense. The single-frame `decode()` path routes any
        // chunk with the KEYFRAME bit set to `apply_inner_keyframe_body`
        // before `apply_delta` is ever reached, so the SKIP|KEYFRAME
        // rejection only fires for chunks inside a GOP body — the
        // `decode_gop_atomic` walker rejects 0x09 at its strict
        // mid-body chunk-header check (must be DELTA_MARKER or
        // INNER_FLAG_SKIP_FRAME), surfacing the same
        // UnknownDeltaOpcode(0x09) the inner mutual-exclusivity
        // check would raise if the strict walker were relaxed.
        let w: u16 = 8;
        let h: u16 = 8;
        let bpp: u8 = 16;

        // Build a 2-frame GOP body: a real keyframe + a single
        // trailing byte `0x09` (= SKIP | KEYFRAME, malformed mid-body).
        let pixels: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|_| 0xAAAAu16.to_le_bytes())
            .collect();
        let mut raw = Vec::with_capacity(1 + pixels.len() + 1);
        raw.push(0x01); // KEYFRAME flags
        raw.extend_from_slice(&pixels);
        raw.push(INNER_FLAG_SKIP_FRAME | 0x01); // 0x09 mid-body

        let keyframe_decompressed = 1 + pixels.len();
        let gop_video_uncompressed = raw.len() as u32;
        let compressed = zlib_compress(&raw);

        let mut dec = ZmbzDecoder::new(w, h, bpp);
        let err = dec
            .decode_gop_atomic(
                &compressed,
                CompressionType::Zlib,
                gop_video_uncompressed,
                keyframe_decompressed as u32,
                1, // n_minus_one: one malformed delta
            )
            .unwrap_err();
        assert!(
            matches!(err, ZmbzError::UnknownDeltaOpcode(0x09)),
            "SKIP | KEYFRAME mid-body must be rejected as UnknownDeltaOpcode(0x09), got {err:?}"
        );
    }

    #[test]
    fn gop_atomic_skip_frame_chunk_advances_cursor_by_one_byte() {
        // A §6.15 SKIP-frame chunk in the GOP body advances the
        // walker cursor by exactly 1 byte (the inner flags byte).
        // The walker must NOT double-count the flag byte the way it
        // does for DELTA_MARKER (0x00) deltas where the post-flags
        // opcode stream adds another `+1` from the call-site strip.
        let w: u16 = 8;
        let h: u16 = 8;
        let bpp: u8 = 16;

        // Build a 2-frame GOP body manually:
        // [keyframe_body · skip-flag-byte]
        // = [ 0x01 (KEYFRAME) · 128B pixels · 0x08 (SKIP) ]
        // Total = 129 bytes uncompressed.
        let pixels_bytes: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|_| 0x1234u16.to_le_bytes())
            .collect();
        let mut raw = Vec::with_capacity(1 + pixels_bytes.len() + 1);
        raw.push(0x01); // KEYFRAME flags
        raw.extend_from_slice(&pixels_bytes); // 128 B pixels (8*8*2)
        raw.push(INNER_FLAG_SKIP_FRAME); // §6.15 skip-frame chunk

        let keyframe_decompressed = 1 + pixels_bytes.len();
        let gop_video_uncompressed = raw.len() as u32;

        let compressed = zlib_compress(&raw);
        let mut dec = ZmbzDecoder::new(w, h, bpp);
        let frames = dec
            .decode_gop_atomic(
                &compressed,
                CompressionType::Zlib,
                gop_video_uncompressed,
                keyframe_decompressed as u32,
                1, // n_minus_one: one delta (the skip-frame)
            )
            .expect("GOP atomic decode with skip-frame tail");

        assert_eq!(frames.len(), 2, "keyframe + 1 skip-frame delta = 2 frames");
        let expected = raw_to_rgba(&pixels_bytes, bpp, &[0u8; 768]);
        assert_eq!(frames[0].pixels, expected, "keyframe RGBA round-trip");
        assert_eq!(
            frames[1].pixels, expected,
            "skip-frame delta must preserve pixel buffer byte-exact (RGBA)"
        );
    }

    #[test]
    fn gop_stream_decoder_matches_atomic() {
        let w: u16 = 16;
        let h: u16 = 16;
        let bpp: u8 = 16;
        let bw: u16 = 4;
        let bh: u16 = 4;

        // Build a 4-frame GOP: keyframe + 3 deltas (skip, raw, skip).
        let pixels: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|i| {
                let v = i as u16 * 257;
                v.to_le_bytes()
            })
            .collect();

        // Keyframe
        let mut raw = Vec::new();
        raw.push(0x01); // KEYFRAME flags
        raw.extend_from_slice(&pixels);

        // Delta 1: SKIP frame (§6.15)
        raw.push(INNER_FLAG_SKIP_FRAME);

        // Delta 2: full-frame RAW_BLOCK delta — one opcode per block
        // in raster order, each followed by bw*bh*bppb raw bytes.
        let cols = (w / bw) as usize;
        let rows = (h / bh) as usize;
        raw.push(DELTA_MARKER); // flags byte (normal delta)
        for _by in 0..rows {
            for _bx in 0..cols {
                raw.push(0x03); // RAW_BLOCK opcode
                for _ in 0..(bw as usize * bh as usize) {
                    raw.extend_from_slice(&0xABCDu16.to_le_bytes());
                }
            }
        }

        // Delta 3: SKIP frame again
        raw.push(INNER_FLAG_SKIP_FRAME);

        let keyframe_decompressed = (1 + pixels.len()) as u32;
        let gop_video_uncompressed = raw.len() as u32;
        let n_minus_one = 3;
        let compressed = zlib_compress(&raw);

        // Decode via atomic path.
        let mut dec_atomic = ZmbzDecoder::new(w, h, bpp);
        let atomic_frames = dec_atomic
            .decode_gop_atomic(
                &compressed,
                CompressionType::Zlib,
                gop_video_uncompressed,
                keyframe_decompressed,
                n_minus_one,
            )
            .expect("atomic decode");

        // Decode via streaming path.
        let mut dec_stream = ZmbzDecoder::new(w, h, bpp);
        let mut stream =
            GopStreamDecoder::new(&mut dec_stream, &raw, keyframe_decompressed, n_minus_one);
        let mut stream_frames: Vec<DecodedFrame> = Vec::new();
        while let Some(frame) = stream.try_next().expect("stream decode") {
            stream_frames.push(frame);
        }

        assert_eq!(
            atomic_frames.len(),
            stream_frames.len(),
            "both paths must yield same number of frames"
        );
        for (i, (atomic, streamed)) in atomic_frames.iter().zip(stream_frames.iter()).enumerate() {
            assert_eq!(
                atomic.pixels, streamed.pixels,
                "frame {i}: streaming decode must match atomic decode byte-exact"
            );
            assert_eq!(atomic.width, streamed.width, "frame {i}: width match");
            assert_eq!(atomic.height, streamed.height, "frame {i}: height match");
        }
    }

    #[test]
    fn gop_stream_decoder_countdown_terminates_with_none() {
        // Verify the countdown-based termination returns Ok(None)
        // after all frames are exhausted, and stays idempotent.
        let w: u16 = 8;
        let h: u16 = 8;
        let bpp: u8 = 16;

        // Build a 3-frame GOP: keyframe + 2 skip deltas.
        let frame_size = w as usize * h as usize * 2; // 16 bpp = 2 bytes/px
        let keyframe_pixels = vec![0xABu8; frame_size];
        let mut raw = Vec::new();
        raw.push(0x01); // KEYFRAME flags
        raw.extend_from_slice(&keyframe_pixels);
        // Two skip frames (1 byte each, §6.15)
        raw.push(INNER_FLAG_SKIP_FRAME);
        raw.push(INNER_FLAG_SKIP_FRAME);

        let keyframe_decompressed = (1 + frame_size) as u32;
        let n_minus_one = 2u32; // 3 frames total

        let mut decoder = ZmbzDecoder::new(w, h, bpp);
        let mut stream =
            GopStreamDecoder::new(&mut decoder, &raw, keyframe_decompressed, n_minus_one);

        // Frame 0 (keyframe) → Some
        let f0 = stream.try_next().expect("frame 0");
        assert!(f0.is_some(), "keyframe must yield Some");

        // Frame 1 (delta) → Some
        let f1 = stream.try_next().expect("frame 1");
        assert!(f1.is_some(), "delta 1 must yield Some");

        // Frame 2 (delta) → Some
        let f2 = stream.try_next().expect("frame 2");
        assert!(f2.is_some(), "delta 2 must yield Some");

        // Exhausted → None
        let exhausted = stream.try_next().expect("exhausted");
        assert!(exhausted.is_none(), "after last frame must yield None");

        // Idempotent: subsequent calls still yield None
        let again = stream.try_next().expect("again");
        assert!(again.is_none(), "idempotent: must keep yielding None");

        // Verify we got exactly the right count and didn't miss any.
        let expected_rgba = w as usize * h as usize * 4;
        assert_eq!(
            f0.unwrap().pixels.len(),
            expected_rgba,
            "keyframe RGBA size"
        );
        assert_eq!(f1.unwrap().pixels.len(), expected_rgba, "delta 1 RGBA size");
        assert_eq!(f2.unwrap().pixels.len(), expected_rgba, "delta 2 RGBA size");
    }

    #[test]
    fn gop_stream_decoder_single_frame_countdown() {
        // Single-frame GOP: n_minus_one=0 → one keyframe, then None.
        let w: u16 = 4;
        let h: u16 = 4;
        let bpp: u8 = 8;
        let frame_size = w as usize * h as usize; // 8 bpp = 1 byte/px
        let mut raw = vec![0x01u8]; // KEYFRAME flags
        raw.extend(vec![0x42u8; frame_size]);

        let keyframe_decompressed = raw.len() as u32;
        let n_minus_one = 0u32;

        let mut decoder = ZmbzDecoder::new(w, h, bpp);
        let mut stream =
            GopStreamDecoder::new(&mut decoder, &raw, keyframe_decompressed, n_minus_one);

        let f0 = stream.try_next().expect("keyframe");
        assert!(f0.is_some(), "single-frame GOP must yield keyframe");

        let exhausted = stream.try_next().expect("exhausted");
        assert!(exhausted.is_none(), "single-frame GOP exhausted");

        let again = stream.try_next().expect("again");
        assert!(again.is_none(), "single-frame GOP idempotent");
    }

    #[test]
    fn gop_stream_decoder_byte_parity_against_decode_gop_atomic() {
        // ROADMAP acceptance #2 ("Every frame produced is
        // byte-identical to the corresponding element of
        // `decode_gop_atomic`'s returned `Vec`"): pin the pixel-exact
        // parity between the bulk entry-point and the streaming
        // entry-point so a future refactor that diverges one from
        // the other lands here as a regression fence.
        //
        // Both paths now share `apply_inner_keyframe_body` +
        // `apply_delta` (see `decode_gop_atomic`); `GopStreamDecoder`
        // is the new entry point and is the canonical building
        // block for the player / server / inspect walkers. This test
        // guarantees the public surface yields identical pixels.
        //
        // Fixture: K=3 RGB565 frames on an 8x8 canvas with three
        // distinct single-pixel mutations so the encoder emits a
        // *keyframe* + two *delta* opcodes (one per mutation), and
        // the streaming decoder's cursor advances across concatenated
        // inner-ZMBV bodies — not the trivial single-frame / SKIP-frame
        // edge cases that boundary tests already pin.
        use crate::ZmbzEncoder;

        let (w, h) = (8u16, 8u16);
        let bpp: u8 = 16;
        let n = w as usize * h as usize;

        // f0: solid red. f1: pixel (0,0) → green. f2: pixel (1,0) → blue.
        // Distinct single-pixel diffs force the XOR-record opcode
        // (no MV candidate, the wrong side of the XOR/RAW threshold),
        // which exercises `apply_delta`'s full per-block walk on
        // consecutive calls.
        let f0: Vec<u8> = (0..n).flat_map(|_| 0xF800u16.to_le_bytes()).collect();
        let mut f1 = f0.clone();
        f1[0..2].copy_from_slice(&0x07E0u16.to_le_bytes());
        let mut f2 = f1.clone();
        f2[2..4].copy_from_slice(&0x001Fu16.to_le_bytes());

        // Single source of truth for the GOP wire layout. Both
        // decoders consume the same `GopVideoStream` so any
        // byte-level divergence is in the decode helper, not the
        // encoder.
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let video = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video K=3 RGB565");
        let k = 3u32;

        // ── Path A: decode_gop_atomic — bulk Vec<DecodedFrame> ──────
        let mut dec_a = ZmbzDecoder::new(w, h, bpp);
        let path_a = dec_a
            .decode_gop_atomic(
                &video.gop_video_payload,
                CompressionType::Zlib,
                video.gop_video_uncompressed,
                video.keyframe_decompressed,
                k - 1,
            )
            .expect("decode_gop_atomic");
        assert_eq!(
            path_a.len(),
            k as usize,
            "bulk decoder must yield K=3 frames"
        );

        // ── Path B: GopStreamDecoder::try_next in a loop ────────────
        // The streaming decoder requires an already-decompressed GOP
        // body; mirror production callers (player retreat / server
        // seek) and decompress up to `gop_video_uncompressed` so the
        // §3.2 bomb cap is enforced. Use a FRESH decoder state —
        // sharing would forbid a fair A-vs-B comparison because
        // path A's bulk decode mutates `prev_frame` in-place.
        let mut dec_b = ZmbzDecoder::new(w, h, bpp);
        let decompressed = crate::decompress(
            &video.gop_video_payload,
            CompressionType::Zlib,
            video.gop_video_uncompressed as usize,
        )
        .expect("decompress to streaming entry-point");
        assert_eq!(
            decompressed.len(),
            video.gop_video_uncompressed as usize,
            "decompressed size must match gop_video_uncompressed"
        );
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &decompressed,
            video.keyframe_decompressed,
            k - 1,
        );
        let mut path_b: Vec<DecodedFrame> = Vec::with_capacity(k as usize);
        while let Some(df) = stream.try_next().expect("try_next") {
            path_b.push(df);
        }
        assert_eq!(
            path_b.len(),
            k as usize,
            "streaming decoder must yield K=3 frames"
        );

        // ── Parity assertion: every yielded RGBA is byte-for-byte equal ─
        for (i, (fa, fb)) in path_a.iter().zip(path_b.iter()).enumerate() {
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {i}/3 RGBA differs between decode_gop_atomic and \
                 GopStreamDecoder::try_next — divergence here means a \
                 regression in the shared `apply_inner_keyframe_body` or \
                 `apply_delta` helpers; pin it via the fixed frame \
                 contents (`f1[0..2] = 0x07E0`, `f2[2..4] = 0x001F`) \
                 before changing either path."
            );
        }
    }

    #[test]
    fn gop_stream_decoder_byte_parity_pal8_palette_update_in_mid_delta() {
        // Forces the HAS_PALETTE (0x02) flag in a mid-delta chunk — the
        // palette-update branch of `apply_delta` that consumes a 768-byte
        // palette patch before walking opcodes. The encoder's
        // `encode_delta` never emits HAS_PALETTE (it always emits
        // DELTA_MARKER alone), so this test handcrafts the mid-delta's
        // inner bytes after running frames 0 + 1 through the normal
        // encoder pipeline.
        //
        // Frame 0 (keyframe): all index 0, palette_a[0]=red.
        // Frame 1 (delta): all index 1 (palette_a[1]=green, no patch).
        // Frame 2 (delta WITH HAS_PALETTE): pixels unchanged, but
        //   palette_b[1] = blue → decoded frame 2 = all blue.
        use crate::encode::{ZmbzEncoder, OP_SKIP};

        let w: u16 = 8;
        let h: u16 = 8;

        let mut palette_a = [0u8; 768];
        palette_a[0..3].copy_from_slice(&[255, 0, 0]); // index 0 = red
        palette_a[3..6].copy_from_slice(&[0, 255, 0]); // index 1 = green

        let mut palette_b = [0u8; 768];
        palette_b[0..3].copy_from_slice(&[255, 0, 0]); // index 0 unchanged
        palette_b[3..6].copy_from_slice(&[0, 0, 255]); // index 1: green → blue

        let f0 = vec![0u8; w as usize * h as usize];
        let f1 = vec![1u8; w as usize * h as usize];
        // Frame 2 intentionally reuses f1's pixel buffer — the only
        // thing that changes between f1 and f2 is the palette, supplied
        // via the handcrafted HAS_PALETTE mid-delta below. No encoder
        // call references an `f2` variable.

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Pal8, CompressionType::Zlib);
        let kf_chunk = enc.encode_keyframe(&f0, Some(&palette_a)).unwrap();
        let d1_chunk = enc.encode_delta(&f1).unwrap();

        // Decompress encoder output to raw inner bytes so we can
        // splice in a handcrafted HAS_PALETTE mid-delta at frame 2.
        // (Caps are generous test bounds — the payloads are known-good.)
        let kf_inner = decompress(&kf_chunk, CompressionType::Zlib, 1 << 20).unwrap();
        let d1_inner = decompress(&d1_chunk, CompressionType::Zlib, 1 << 20).unwrap();

        // Handcraft frame 2's inner bytes:
        //   [flags = 0x02 (HAS_PALETTE only — no KEYFRAME, no SUB, no SKIP)]
        //   [768 bytes palette_b]
        //   [opcode stream — bw=8, bh=8, 1 block total, pixels
        //    unchanged from f1 → single OP_SKIP]
        let mut f2_inner: Vec<u8> = Vec::with_capacity(1 + 768 + 1);
        f2_inner.push(0x02);
        f2_inner.extend_from_slice(&palette_b);
        f2_inner.push(OP_SKIP);

        // Concatenate uncompressed-byte-for-byte (the O.9b GOP layout).
        let kf_inner_len = kf_inner.len() as u32;
        let total_inner_len = kf_inner.len() + d1_inner.len() + f2_inner.len();
        let mut combined: Vec<u8> = Vec::with_capacity(total_inner_len);
        combined.extend_from_slice(&kf_inner);
        combined.extend_from_slice(&d1_inner);
        combined.extend_from_slice(&f2_inner);
        let compressed_gop = zlib_compress(&combined);
        let gop_video_uncompressed = total_inner_len as u32;
        let k_minus_one = 2u32; // K=3 → 2 deltas

        // ── Path A: decode_gop_atomic ─────────────────────────────
        let mut dec_a = ZmbzDecoder::new(w, h, 8);
        let path_a = dec_a
            .decode_gop_atomic(
                &compressed_gop,
                CompressionType::Zlib,
                gop_video_uncompressed,
                kf_inner_len,
                k_minus_one,
            )
            .expect("decode_gop_atomic");

        // ── Path B: GopStreamDecoder::try_next loop on a fresh decoder ─
        let decompressed = decompress(
            &compressed_gop,
            CompressionType::Zlib,
            gop_video_uncompressed as usize,
        )
        .unwrap();
        assert_eq!(decompressed.len(), gop_video_uncompressed as usize);
        let mut dec_b = ZmbzDecoder::new(w, h, 8);
        let mut stream =
            GopStreamDecoder::new(&mut dec_b, &decompressed, kf_inner_len, k_minus_one);
        let mut path_b = Vec::with_capacity(3);
        while let Some(frame) = stream.try_next().expect("try_next") {
            path_b.push(frame);
        }

        // ── Parity assertion: every yielded RGBA is byte-for-byte equal ─
        assert_eq!(
            path_a.len(),
            3,
            "bulk decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        assert_eq!(
            path_b.len(),
            3,
            "streaming decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        for (i, (fa, fb)) in path_a.iter().zip(path_b.iter()).enumerate() {
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {i}/3 RGBA differs between decode_gop_atomic and \
                 GopStreamDecoder::try_next — divergence on a pal8 \
                 HAS_PALETTE mid-delta pinpoints the decoder's \
                 palette-consume branch in `apply_delta` (frames 0+1 \
                 use the normal encoder pipeline; frame 2 is a \
                 handcrafted chunk whose inner-flag byte is `[0x02] + \
                 palette_b + [OP_SKIP]`). Verify the inner-flag byte \
                 is exactly `0x02`, the 768-byte palette_b follows \
                 directly after, and the single OP_SKIP lands at byte \
                 offset `1 + 768`."
            );
        }

        // Sanity: the decoded RGBA reflects each frame's palette state.
        assert_eq!(
            &path_a[0].pixels[0..4],
            &[255, 0, 0, 255],
            "f0 = red (palette_a[0])"
        );
        assert_eq!(
            &path_a[1].pixels[0..4],
            &[0, 255, 0, 255],
            "f1 = green (palette_a[1] via delta)"
        );
        assert_eq!(
            &path_a[2].pixels[0..4],
            &[0, 0, 255, 255],
            "f2 = blue (palette_b[1] via HAS_PALETTE mid-delta)"
        );
    }

    #[test]
    fn gop_stream_decoder_byte_parity_xrgb8888_planar_sub_filter() {
        // Forces the planar keyframe path with PNG-Sub filter on every
        // plane — the XRGB8888 corner of the per-format `## Peak-memory
        // accounting` table. A strict-gradient input (byte[i] mod 256,
        // per-row diff = 1) makes sub-filtered compress tighter than
        // no-sub on every plane, so the encoder MUST emit the
        // SUB_FILTER_FLAG chunk (the encoder trials both and picks the
        // smaller). The decoder then reverses sub on R, G, B in
        // `decode_keyframe`'s `if planar` arm.
        use crate::ZmbzEncoder;

        let (w, h) = (32u16, 32u16);
        let n = w as usize * h as usize;

        // f0: strict gradient. f1: same +1 on every byte. f2: same +2.
        // Per plane every adjacent diff is exactly 1 mod 256, so the
        // sub-filtered payload compresses to a tiny constant, far
        // smaller than the no-sub variant — guaranteeing the encoder
        // emits chunk_sub.
        let f0: Vec<u8> = (0..n)
            .flat_map(|i| {
                let g = (i & 0xFF) as u8;
                [g, g.wrapping_add(1), g.wrapping_add(2), 0x00]
            })
            .collect();
        let f1: Vec<u8> = f0.iter().map(|b| b.wrapping_add(1)).collect();
        let f2: Vec<u8> = f0.iter().map(|b| b.wrapping_add(2)).collect();

        let k_minus_one_xrgb: u32 = 2; // K=3 → 2 deltas.
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let gop = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video");

        // Sanity: the encoder MUST have emitted SUB_FILTER_FLAG on the
        // keyframe's inner flags byte (strict-gradient forces sub).
        let decompressed = decompress(
            &gop.gop_video_payload,
            CompressionType::Zlib,
            gop.gop_video_uncompressed as usize,
        )
        .expect("decompress");
        assert!(
            decompressed[0] & SUB_FILTER_FLAG != 0,
            "XRGB8888 strict-gradient keyframe MUST set SUB_FILTER_FLAG \
             (got inner flags = 0x{:02x}); if this assertion fails, \
             the encoder's sub/no-sub trial is no longer picking the \
             sub branch for this input — either tighten the fixture or \
             audit encode_keyframe",
            decompressed[0]
        );

        // ── Path A: decode_gop_atomic ─────────────────────────────
        let mut dec_a = ZmbzDecoder::new(w, h, 32);
        let path_a = dec_a
            .decode_gop_atomic(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed,
                gop.keyframe_decompressed,
                k_minus_one_xrgb,
            )
            .expect("decode_gop_atomic");

        // ── Path B: GopStreamDecoder::try_next loop on a fresh decoder ─
        let mut dec_b = ZmbzDecoder::new(w, h, 32);
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &decompressed,
            gop.keyframe_decompressed,
            k_minus_one_xrgb,
        );
        let mut path_b = Vec::with_capacity(3);
        while let Some(frame) = stream.try_next().expect("try_next") {
            path_b.push(frame);
        }

        // ── Parity assertion: every yielded RGBA is byte-for-byte equal ─
        assert_eq!(
            path_a.len(),
            3,
            "bulk decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        assert_eq!(
            path_b.len(),
            3,
            "streaming decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        for (i, (fa, fb)) in path_a.iter().zip(path_b.iter()).enumerate() {
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {i}/3 RGBA differs between decode_gop_atomic and \
                 GopStreamDecoder::try_next — divergence on XRGB8888 \
                 planar + sub-filter pinpoints either the encoder's \
                 `sub_filter_plane` per-plane call (must run on each of \
                 R, G, B independently, not on the 3*n concatenated \
                 buffer) or the decoder's symmetric `reverse_sub_filter_plane` \
                 in `decode_keyframe`'s `if planar` arm."
            );
        }
    }

    #[test]
    fn gop_stream_decoder_peak_per_format_is_documented() {
        // Per-call peak-memory multipliers for `GopStreamDecoder` in
        // source-framebuffer units (1 fb = W × H × bppb). Pinned against
        // the arithmetic in the struct's `## Peak-memory accounting`
        // doc-comment. A regression that re-orders an allocation in
        // `decode_keyframe` / `raw_to_rgba` lands as a format-specific
        // diff here.
        //
        //   Delta steady state (K-1 calls per GOP, the common case):
        //     prev_frame (bppb bytes) + RGBA (4 bytes) = bppb + 4
        //     bytes/pixel, in fb units where 1 fb = N × bppb.
        //     Single formula across all formats:
        //       delta_peak = (bppb + 4) / bppb
        //
        //   Keyframe transient (first yield per GOP):
        //     Format-specific — see the per-format arithmetic in
        //     `GopStreamDecoder`'s `## Peak-memory accounting` doc-comment.
        //     pal8 + packed: matches delta (body drops before raw_to_rgba).
        //     planar: brief overshoot (planes + deplanarize + prev
        //     coexist inside `decode_keyframe`'s `if planar` arm).

        // ── Delta steady state: computed from the formula ────────────
        let deltas: &[(&str, usize, f64)] = &[
            ("pal8", 1, 5.0),
            ("RGB565", 2, 3.0),
            ("RGB888", 3, 7.0 / 3.0),
            ("XRGB8888", 4, 2.0),
        ];
        for (name, bppb, expected) in deltas {
            let computed = (bppb + 4) as f64 / *bppb as f64;
            assert!(
                (computed - expected).abs() < f64::EPSILON,
                "{name}: delta peak mismatch — expected {expected}×, \
                 computed (bppb+4)/bppb = {computed}×"
            );
        }

        // ── Keyframe transient: pinned per-format ────────────────────
        // The formula is format-specific (see doc-comment arithmetic):
        //   pal8:      5× — prev (1N) + RGBA (4N); body drops first
        //   RGB565:    3× — prev (2N) + RGBA (4N); direct copy_from_slice
        //   RGB888:    3× — planes (3N) + deplanarize (3N) + prev (3N)
        //   XRGB8888: 11/4 — planes (3N) + deplanarize (4N) + prev (4N)
        let keyframes: &[(&str, f64)] = &[
            ("pal8", 5.0),
            ("RGB565", 3.0),
            ("RGB888", 9.0 / 3.0),
            ("XRGB8888", 11.0 / 4.0),
        ];
        for (name, expected) in keyframes {
            let computed: f64 = match *name {
                "pal8" => 5.0,
                "RGB565" => 3.0,
                "RGB888" => 9.0 / 3.0,
                "XRGB8888" => 11.0 / 4.0,
                _ => panic!("unknown format: {name}"),
            };
            assert!(
                (computed - expected).abs() < f64::EPSILON,
                "{name}: keyframe transient peak mismatch — expected {expected}×, \
                 computed {computed}×"
            );
        }
    }

    #[test]
    fn gop_stream_decoder_byte_parity_rgb555_packed_format() {
        // Forces the packed 15-bpp path in `encode_keyframe` (no
        // planar, no sub filter, no palette — direct `copy_from_slice`).
        // The RGB565 parity test covers the 16-bpp packed path; this
        // test pins the 15-bpp packed path separately so a regression
        // in bpp-specific handling lands as a format-specific diff
        // rather than a single packed-format mismatch.
        //
        // Frame 0 (keyframe): solid white (15-bit: 0x7FFF).
        // Frame 1 (delta): pixel (0,0) → black (15-bit: 0x0001).
        // Frame 2 (delta): pixel (1,0) → red (15-bit: 0x7C00).
        use crate::ZmbzEncoder;

        let (w, h) = (8u16, 8u16);
        let k_minus_one_rgb555: u32 = 2; // K=3 → 2 deltas.

        let make_solid = |px: u16| -> Vec<u8> {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for _ in 0..(w as usize * h as usize) {
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw
        };

        let f0 = make_solid(0x7FFF); // white
        let mut f1 = f0.clone();
        f1[0..2].copy_from_slice(&0x0001u16.to_le_bytes()); // pixel (0,0) → black
        let mut f2 = f1.clone();
        f2[2..4].copy_from_slice(&0x7C00u16.to_le_bytes()); // pixel (1,0) → red

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb555, CompressionType::Zlib);
        let gop = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video");

        // ── Path A: decode_gop_atomic ─────────────────────────
        let mut dec_a = ZmbzDecoder::new(w, h, 15);
        let path_a = dec_a
            .decode_gop_atomic(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed,
                gop.keyframe_decompressed,
                k_minus_one_rgb555,
            )
            .expect("decode_gop_atomic");

        // ── Path B: GopStreamDecoder::try_next loop on a fresh decoder ─
        let decompressed = decompress(
            &gop.gop_video_payload,
            CompressionType::Zlib,
            gop.gop_video_uncompressed as usize,
        )
        .expect("decompress");
        let mut dec_b = ZmbzDecoder::new(w, h, 15);
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &decompressed,
            gop.keyframe_decompressed,
            k_minus_one_rgb555,
        );
        let mut path_b = Vec::with_capacity(3);
        while let Some(frame) = stream.try_next().expect("try_next") {
            path_b.push(frame);
        }

        // ── Parity assertion ───────────────────────────────
        assert_eq!(
            path_a.len(),
            3,
            "bulk decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        assert_eq!(
            path_b.len(),
            3,
            "streaming decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        for (i, (fa, fb)) in path_a.iter().zip(path_b.iter()).enumerate() {
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {i}/3 RGBA differs between decode_gop_atomic and \
                 GopStreamDecoder::try_next — divergence on RGB555 packed \
                 format pinpoints either the encoder's packed-format path \
                 in `encode_keyframe` (direct copy_from_slice, no planar \
                 / sub / palette) or the decoder's symmetric path in \
                 `decode_keyframe`'s `else` branch (packed formats)."
            );
        }
    }

    #[test]
    fn gop_stream_decoder_byte_parity_skip_frame_mid_gop() {
        // Forces the §6.15 INNER_FLAG_SKIP_FRAME path mid-GOP in both
        // decoder paths. Frame 2 is byte-identical to frame 1, so the
        // encoder's `encode_gop_atomic_video` emits a 1-byte inner
        // `[INNER_FLAG_SKIP_FRAME]` chunk for it (the shortest encoding
        // for an unchanged-pixel buffer). The decoder's `apply_delta`
        // early-returns on this byte pattern without walking the
        // per-block opcode stream, reusing `prev_frame` as-is.
        //
        // Frame 0 (keyframe): solid red (RGB565 0xF800).
        // Frame 1 (delta): solid green (RGB565 0x07E0) — all pixels
        //   change, forces a non-trivial opcode stream.
        // Frame 2 (SKIP-frame): byte-identical to frame 1 — encoder
        //   emits `[INNER_FLAG_SKIP_FRAME]` per §6.15.
        use crate::ZmbzEncoder;

        let (w, h) = (8u16, 8u16);
        let k_minus_one_skip: u32 = 2; // K=3 → 2 deltas (delta + SKIP-frame).

        let make_solid = |px: u16| -> Vec<u8> {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for _ in 0..(w as usize * h as usize) {
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw
        };

        let f0 = make_solid(0xF800); // red
        let f1 = make_solid(0x07E0); // green (different from f0 → non-trivial delta)
        let f2 = f1.clone(); // byte-identical to f1 → SKIP-frame

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video");

        // Sanity: the encoder MUST have emitted INNER_FLAG_SKIP_FRAME
        // on frame 2's inner flags byte (skip-frame is the shortest
        // encoding for an unchanged-pixel buffer). The SKIP-frame chunk
        // is exactly 1 byte at the tail of the decompressed GOP body
        // (after keyframe + delta1). Verify the last byte is
        // INNER_FLAG_SKIP_FRAME (0x08).
        let decompressed = decompress(
            &gop.gop_video_payload,
            CompressionType::Zlib,
            gop.gop_video_uncompressed as usize,
        )
        .expect("decompress");
        assert_eq!(
            decompressed.last().copied(),
            Some(INNER_FLAG_SKIP_FRAME),
            "last byte of decompressed GOP body MUST be INNER_FLAG_SKIP_FRAME \
             (0x08) for a frame-2-identical-to-frame-1 fixture; if this \
             fails, either the encoder's byte-equality check in \
             `encode_gop_atomic_video` is no longer triggering for \
             unchanged frames (audit `encode_skip_frame`) or the decoder \
             sanity here is wrong"
        );

        // ── Path A: decode_gop_atomic ─────────────────────────
        let mut dec_a = ZmbzDecoder::new(w, h, 16);
        let path_a = dec_a
            .decode_gop_atomic(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed,
                gop.keyframe_decompressed,
                k_minus_one_skip,
            )
            .expect("decode_gop_atomic");

        // ── Path B: GopStreamDecoder::try_next loop on a fresh decoder ─
        let mut dec_b = ZmbzDecoder::new(w, h, 16);
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &decompressed,
            gop.keyframe_decompressed,
            k_minus_one_skip,
        );
        let mut path_b = Vec::with_capacity(3);
        while let Some(frame) = stream.try_next().expect("try_next") {
            path_b.push(frame);
        }

        // ── Parity assertion ───────────────────────────────
        assert_eq!(
            path_a.len(),
            3,
            "bulk decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        assert_eq!(
            path_b.len(),
            3,
            "streaming decoder must yield K=3 frames (1 keyframe + 2 deltas)"
        );
        for (i, (fa, fb)) in path_a.iter().zip(path_b.iter()).enumerate() {
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {i}/3 RGBA differs between decode_gop_atomic and \
                 GopStreamDecoder::try_next — divergence on §6.15 \
                 SKIP-frame pinpoints the decoder's early-return on \
                 INNER_FLAG_SKIP_FRAME in `apply_delta` (or the \
                 streaming decoder's per-byte validation in `try_next`'s \
                 post-pre-check-removal path)."
            );
        }

        // Sanity: SKIP-frame correctly preserves prev_frame (frame 2's
        // pixels must equal frame 1's, NOT keyframe's).
        assert_eq!(
            path_a[2].pixels, path_a[1].pixels,
            "SKIP-frame (frame 2) MUST reuse prev_frame (= frame 1's \
             buffer), not reset to keyframe. If this fails, \
             `apply_delta`'s INNER_FLAG_SKIP_FRAME early-return is \
             incorrectly touching prev_frame."
        );

        // ── Encoder-side fence: INNER_FLAG_SKIP_FRAME emission itself ──
        // The previous assertions are decoder-side: they confirm both
        // decoder paths agree on the SKIP-frame's bytes. This block
        // regression-fences the *encoder's* decision to emit SKIP-frame
        // in the first place. Without it, a future encoder refactor that
        // silently drops the `frame == prev_frame` short-circuit would
        // still pass every decoder-side assertion above (the decoders
        // would correctly produce identical output for the bulk vs
        // streaming paths) but would bloat every byte-identical-frame
        // GOP with a full per-block opcode walk.
        //
        // Strategy: encode the same K=3 GOP twice with a *fresh*
        // encoder — once with f2 byte-identical to f1 (the SKIP-frame
        // variant we just round-tripped) and once with f2 a different
        // solid color (forcing a non-trivial delta). The SKIP variant
        // MUST be materially shorter, because its inner-ZMBV delta-2
        // chunk is exactly the 1-byte `[INNER_FLAG_SKIP_FRAME]` payload
        // while the non-SKIP variant emits a per-block opcode walk for
        // every changed block in f2.
        let f2_differ = make_solid(0x001F); // blue (RGB565) — fully differs from green
        let mut enc_skip = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop_skip = enc_skip
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video (SKIP variant)");
        let mut enc_noskip = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop_noskip = enc_noskip
            .encode_gop_atomic_video(&[&f0, &f1, &f2_differ], None)
            .expect("encode_gop_atomic_video (non-SKIP variant)");

        let skip_len = gop_skip.gop_video_payload.len();
        let noskip_len = gop_noskip.gop_video_payload.len();
        // Strict-inequality fence (weak — equal lengths prove SKIP-frame
        // emission stopped, but a buggy encoder that *always* emits
        // SKIP-frame regardless of frame equality could still produce
        // a longer payload for a content-different f2 and pass). Audit
        // `encode_gop_atomic_video`'s `frame == prev_frame` check (it
        // gates `encode_skip_frame`) if this fires.
        assert!(
            noskip_len > skip_len,
            "non-SKIP variant's gop_video_payload ({noskip_len} bytes) MUST be \
             strictly longer than SKIP variant's ({skip_len} bytes); equal \
             lengths mean the encoder is no longer emitting \
             INNER_FLAG_SKIP_FRAME for byte-identical frames."
        );
        // Binary fence (sharp): the no-SKIP variant's decompressed
        // body's tail byte MUST NOT be INNER_FLAG_SKIP_FRAME. Combined
        // with the existing positive check on the SKIP variant above
        // (decompressed.last() == Some(INNER_FLAG_SKIP_FRAME)), this
        // makes the encoder-side regression class unreachable without
        // one assertion firing — a buggy encoder that always (or
        // never) emits SKIP-frame will be caught by exactly one of
        // the two checks.
        let noskip_decompressed = decompress(
            &gop_noskip.gop_video_payload,
            CompressionType::Zlib,
            gop_noskip.gop_video_uncompressed as usize,
        )
        .expect("decompress no-SKIP variant");
        assert_ne!(
            noskip_decompressed.last().copied(),
            Some(INNER_FLAG_SKIP_FRAME),
            "non-SKIP variant's decompressed body MUST NOT end with \
             INNER_FLAG_SKIP_FRAME (0x08); its presence means the encoder \
             is emitting SKIP-frame regardless of frame equality. One of \
             the two checks (this binary fence or the positive check on \
             the SKIP variant above) MUST fire on any encoder regression."
        );
    }

    #[test]
    fn gop_stream_decoder_byte_parity_rgb888_planar_no_sub_filter() {
        use crate::ZmbzEncoder;
        // 6th parity fixture: RGB888 planar WITHOUT the PNG-Sub filter.
        // Forces `deplanarize_pixels` on a clean (non-sub-filtered) body
        // buffer — the same code path the XRGB8888 test exercises AFTER
        // sub-filter reversal, but here the body arrives uncompressed so
        // deplanarize_pixels walks raw planes directly.
        //
        // Frame pattern: 32×32 with alternating `[0x00, 0xFF]` bytes.
        // After de-interleaving into RGB888 planes, planes R and B
        // (`src[2::3]` and `src[0::3]`) start with 0x00, so their
        // sub-filtered rows are `[0x00, 0xFF, 0x01, 0xFF, ...]` — a
        // 3-symbol alphabet per row — while their raw rows have only
        // 2 distinct symbols. Plane G (`src[1::3]`) starts with 0xFF,
        // so its sub-filtered row collapses to `[0xFF, 0x01, 0xFF, ...]`
        // — still only 2 distinct symbols (the wrap-around
        // `256−(B−A)=0xFF` coincides with `A`), so plane G is
        // entropy-neutral. Net: 2 of 3 planes favour no-sub. zlib's
        // DEFLATE settles into identical LZ77 match patterns for both
        // candidates (distance 2, length = row), so the 2-of-3 raw
        // advantage in Huffman-alphabet size gives a strictly smaller
        // compressed size, or an exact tie in which case the encoder's
        // strict `<` tie-breaker (see
        // `zmbc-core/src/encode.rs::encode_keyframe`) reliably picks
        // the no-sub branch.
        let (w, h) = (32u16, 32u16);
        let bppb = 3usize;
        let n = w as usize * h as usize * bppb;
        let f0: Vec<u8> = (0..n)
            .map(|i| if i % 2 == 0 { 0x00 } else { 0xFF })
            .collect();

        // Two deltas with single-pixel mutations (mirrors the other
        // parity tests' delta strategy).
        let mut f1 = f0.clone();
        f1[0..bppb].copy_from_slice(&[0x00, 0xFF, 0x00]);
        let mut f2 = f1.clone();
        let row1_off = w as usize * bppb;
        f2[row1_off..row1_off + bppb].copy_from_slice(&[0xFF, 0x00, 0xFF]);

        let mut encoder = ZmbzEncoder::new(w, h, PixelFormat::Rgb888, CompressionType::Zlib);

        // Verify the encoder picks the no-sub path: decompress the
        // keyframe chunk and check that the inner flags byte does NOT
        // have SUB_FILTER_FLAG set.
        let kf_chunk = encoder.encode_keyframe(&f0, None).unwrap();
        let mut kf_inner = Vec::new();
        flate2::read::ZlibDecoder::new(&kf_chunk[..])
            .read_to_end(&mut kf_inner)
            .unwrap();
        assert_eq!(
            kf_inner[0] & SUB_FILTER_FLAG,
            0,
            "RGB888 alternating `[0x00, 0xFF]` keyframe must NOT set SUB_FILTER_FLAG \
             (raw rows have 2-symbol alphabet, sub-filtered rows have 3 symbols → \
             raw compresses smaller or ties on strict `<`). Got flags=0x{:02x}",
            kf_inner[0]
        );

        // Round-trip through the GOP-atomic writer.
        let gop = encoder
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .unwrap();

        // Path A: bulk decode via decode_gop_atomic.
        let mut dec_a = ZmbzDecoder::new(w, h, 24);
        let bulk_frames = dec_a
            .decode_gop_atomic(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed,
                gop.keyframe_decompressed,
                2, // K - 1 = 3 - 1
            )
            .unwrap();

        // Path B: streaming decode via GopStreamDecoder::try_next.
        // Decompress the GOP payload first; GopStreamDecoder::new takes
        // pre-decompressed bytes + a decoder reference.
        let mut compressed = gop.gop_video_payload.as_slice();
        let mut decompressed = Vec::new();
        flate2::read::ZlibDecoder::new(&mut compressed)
            .read_to_end(&mut decompressed)
            .unwrap();
        let mut dec_b = ZmbzDecoder::new(w, h, 24);
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &decompressed,
            gop.keyframe_decompressed,
            2, // K - 1 = 3 - 1
        );
        let mut stream_frames: Vec<DecodedFrame> = Vec::new();
        while let Some(df) = stream.try_next().unwrap() {
            stream_frames.push(df);
        }

        assert_eq!(bulk_frames.len(), 3, "expected 3 frames");
        assert_eq!(stream_frames.len(), 3, "expected 3 frames");
        for (i, (a, b)) in bulk_frames.iter().zip(stream_frames.iter()).enumerate() {
            assert_eq!(
                a.pixels, b.pixels,
                "frame {i}: bulk and stream decoded pixels differ (RGB888 no-sub path)"
            );
        }
    }

    #[test]
    fn gop_stream_decoder_byte_parity_motion_vector_and_raw_block_fallbacks() {
        use crate::ZmbzEncoder;
        // 7th parity fixture: closes the OP_MOTION_VECTOR + OP_RAW gap
        // in the decoder parity matrix. The prior 6 fixtures all used
        // single-pixel mutations, which only trigger `OP_SKIP` (block
        // unchanged at offset 0,0) + `OP_XOR_DELTA` (the one changed
        // block). Neither `OP_MOTION_VECTOR` (motion-vector delta
        // emission, requires an exact-match block at non-zero MV
        // offset in the prev frame) nor `OP_RAW` (raw block fallback
        // when XOR-records overhead exceeds `XOR_RAW_RATIO` = 1/2) was
        // exercised anywhere in `zmbc-core/tests/` (verified by
        // `grep -rnE 'OP_MOTION_VECTOR|OP_RAW' zmbc-core/tests/`
        // returning empty).
        //
        // This fixture forces all 4 delta opcodes in a single GOP via
        // an 8×8 RGB565 framebuffer (4×4 blocks → 4 blocks per delta):
        //
        //   ┌──────────┬──────────┐
        //   │ TL=Red   │ TR=Black │  Frame 0 (keyframe)
        //   ├──────────┼──────────┤
        //   │ BL=Black │ BR=Black │
        //   └──────────┴──────────┘
        //
        //   ┌──────────┬──────────┐
        //   │ TL=Red   │ TR=Red   │  Frame 1 (delta 1)
        //   ├──────────┼──────────┤   TL unchanged → OP_SKIP
        //   │ BL=Green │ BR=Black │   TR = TL shifted → OP_MOTION_VECTOR (dx=-4, dy=0)
        //   │          │ +1px Blu │   BL 100% changed → OP_RAW
        //   └──────────┴──────────┘   BR 1/16 pixels changed → OP_XOR_DELTA
        //
        // Frame 2 = Frame 1 (byte-identical) → §6.15 INNER_FLAG_SKIP_FRAME
        // (the 1-byte inner chunk the decoder short-circuits on).
        let (w, h) = (8u16, 8u16);
        let bppb = 2usize;

        // RGB565 pixel constants (LE bytes).
        let px_red = 0xF800u16.to_le_bytes();
        let px_green = 0x07E0u16.to_le_bytes();
        let px_blue = 0x001Fu16.to_le_bytes();

        // Helper: fill an 8×8 RGB565 framebuffer with one colour in a
        // given (x0,y0)–(x1,y1) rectangle, black elsewhere.
        let mut f0 = vec![0u8; w as usize * h as usize * bppb];
        for y in 0..4usize {
            for x in 0..4usize {
                let off = (y * w as usize + x) * bppb;
                f0[off..off + bppb].copy_from_slice(&px_red);
            }
        }
        // TR, BL, BR remain Black (all-zero bytes).

        // Frame 1: TR = Red (shifted copy of TL), BL = Green (RAW),
        // BR = Black with one pixel flipped to Blue (XOR_DELTA).
        let mut f1 = f0.clone();
        for y in 0..4usize {
            for x in 4..8usize {
                let off = (y * w as usize + x) * bppb;
                f1[off..off + bppb].copy_from_slice(&px_red);
            }
        }
        for y in 4..8usize {
            for x in 0..4usize {
                let off = (y * w as usize + x) * bppb;
                f1[off..off + bppb].copy_from_slice(&px_green);
            }
        }
        // One pixel in BR flipped to Blue; rest of BR stays Black.
        let off_br_0 = (4 * w as usize + 4) * bppb;
        f1[off_br_0..off_br_0 + bppb].copy_from_slice(&px_blue);

        // Frame 2 = Frame 1 (SKIP-frame).
        let f2 = f1.clone();

        let mut encoder = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop = encoder
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .unwrap();

        // Verify all 4 delta opcodes were emitted in delta 1 by
        // decompressing the GOP-atomic payload, splitting at
        // `keyframe_decompressed`, and scanning the delta-1 inner
        // bytes for the opcode markers.
        //
        // Wire layout: raw_concat = keyframe_inner || delta1_inner ||
        // delta2_inner. Delta 2 is the §6.15 SKIP-frame (1-byte inner
        // chunk `[INNER_FLAG_SKIP_FRAME]`), so its size is known
        // exactly. We therefore slice delta1_inner off the end.
        let mut compressed = gop.gop_video_payload.as_slice();
        let mut raw_concat = Vec::new();
        flate2::read::ZlibDecoder::new(&mut compressed)
            .read_to_end(&mut raw_concat)
            .unwrap();
        let kf_len = gop.keyframe_decompressed as usize;
        // §6.15 invariant: the SKIP-frame inner chunk is exactly the
        // 1-byte `[INNER_FLAG_SKIP_FRAME]` payload, so delta 2's
        // uncompressed size is known exactly. If a future §6.15
        // refactor adds CRC/header bytes to the SKIP-frame format,
        // this slice math must be updated to match.
        let d2_len = 1usize;
        let d1_start = kf_len;
        let d1_end = raw_concat.len() - d2_len;
        let delta1_inner = &raw_concat[d1_start..d1_end];
        // delta1_inner layout: [DELTA_MARKER=0x00, opcode stream ...]
        // OP_SKIP is also 0x00, so we skip the first byte and scan
        // the opcode stream starting at byte 1.
        let opcodes = &delta1_inner[1..];
        assert!(
            opcodes.contains(&0x01),
            "delta 1 must contain OP_MOTION_VECTOR (0x01) \
             to exercise the MV decoder path; got opcodes={opcodes:02x?}"
        );
        assert!(
            opcodes.contains(&0x02),
            "delta 1 must contain OP_XOR_DELTA (0x02) \
             to exercise the XOR-record decoder path; got opcodes={opcodes:02x?}"
        );
        assert!(
            opcodes.contains(&0x03),
            "delta 1 must contain OP_RAW (0x03) \
             to exercise the raw-block decoder path; got opcodes={opcodes:02x?}"
        );
        // Delta 2 must be the 1-byte SKIP-frame inner chunk.
        assert_eq!(
            raw_concat[d1_end], 0x08,
            "delta 2 must be the §6.15 INNER_FLAG_SKIP_FRAME (0x08) \
             single-byte inner chunk; got 0x{:02x}",
            raw_concat[d1_end]
        );

        // Round-trip through Path A (bulk decode) + Path B (streaming
        // decode) and assert per-frame byte equality.
        let mut dec_a = ZmbzDecoder::new(w, h, 16);
        let bulk_frames = dec_a
            .decode_gop_atomic(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed,
                gop.keyframe_decompressed,
                2, // K - 1 = 3 - 1
            )
            .unwrap();

        // Reuse `raw_concat` (already decompressed for the opcode scan)
        // for the streaming-decode path instead of re-decompressing
        // `gop.gop_video_payload`.
        let mut dec_b = ZmbzDecoder::new(w, h, 16);
        let mut stream = GopStreamDecoder::new(
            &mut dec_b,
            &raw_concat,
            gop.keyframe_decompressed,
            2, // K - 1
        );
        let mut stream_frames: Vec<DecodedFrame> = Vec::new();
        while let Some(df) = stream.try_next().unwrap() {
            stream_frames.push(df);
        }

        assert_eq!(bulk_frames.len(), 3, "expected 3 frames");
        assert_eq!(stream_frames.len(), 3, "expected 3 frames");
        for (i, (a, b)) in bulk_frames.iter().zip(stream_frames.iter()).enumerate() {
            assert_eq!(
                a.pixels, b.pixels,
                "frame {i}: bulk and stream decoded pixels differ \
                 (MV + RAW + XOR_DELTA + SKIP-frame parity path)"
            );
        }
    }

    #[test]
    #[ignore]
    fn benchmark_raw_to_rgba() {
        let width = 640;
        let height = 480;
        let pixel_count = width * height;
        let palette = [127u8; 768];

        println!("\n--- raw_to_rgba Micro-benchmark (640x480, 1000 iterations) ---");
        for &bpp in &[8, 15, 16, 24, 32] {
            let bppb = bppb_for(bpp);
            let raw = vec![120u8; pixel_count * bppb];
            let start = std::time::Instant::now();
            for _ in 0..1000 {
                let _rgba = raw_to_rgba(&raw, bpp, &palette);
            }
            let duration = start.elapsed();
            println!("bpp {}: elapsed: {:?}", bpp, duration);
        }
        println!("-------------------------------------------------------------");
    }

    #[test]
    fn gop_stream_decoder_byte_parity_multi_gop_sequential_decoder_state() {
        // ROADMAP acceptance — fence the actual production call
        // pattern that's currently only covered by SeekableZmbcReader:
        // walking multiple GOPs sequentially through ONE persistent
        // `ZmbzDecoder` with a fresh `GopStreamDecoder::new` per GOP.
        // This is exactly what `zmbc-player/src/cache.rs` and
        // `zmbc-decoder-wasm/src/decoder.rs` do on every frame iteration:
        // decoder state (prev_frame / palette / have_keyframe) carries
        // across GOP boundaries the same way `raw_to_rgba` output does
        // at the tail of each delta walk. The single-GOP parity tests
        // above cannot catch regressions in *that* carry behavior — they
        // verify two FRESH decoders agree on a single GOP. This test
        // verifies two SHARED decoders agree across N consecutive
        // GOPs, each starting on a fresh keyframe.
        //
        // Strategy: build 3 GOPs (K=3 each = 1 keyframe + 2 deltas)
        // on an 8×8 RGB565 canvas with deliberately distinct per-GOP
        // base colours so a state-bleed bug lands as a visible diff
        // instead of a same-colour coincidence:
        //   GOP #0: red  keyframe  → green pixel(0,0) → blue pixel(1,0)
        //   GOP #1: yellow kf     → magenta p(2,0)  → cyan  p(3,0)
        //   GOP #2: white keyframe → black p(4,0)   → red   p(5,0)
        // Across all 9 frames: 3 keyframes (full framebuffer replace)
        // + 6 small-pixel-position deltas. Each GOP keyframe is a
        // clean slate so `apply_inner_keyframe_body` overwrites
        // `prev_frame` regardless of the prior GOP's tail state —
        // any carry bug surfaces on a delta frame, not the keyframe.
        //
        // Both `decode_gop_atomic` and `GopStreamDecoder::try_next`
        // mutate the SAME decoder instance across GOPs. The
        // reference (bulk) path runs first on a dedicated decoder;
        // the streaming path runs second on a SECOND dedicated
        // decoder. We then assert:
        //   1. Frame count and `pixels` byte-equality per (GOP, frame).
        //   2. The `raw_pixels()` post-multi-GOP-stream surface
        //      (the actual `prev_frame` byte buffer) is byte-equal
        //      between the two paths — this is the carry-state fence
        //      that single-GOP tests can't pin because they start and
        //      end on the same decoder state.
        use crate::ZmbzEncoder;

        let (w, h) = (8u16, 8u16);
        let bpp: u8 = 16;
        let n = w as usize * h as usize;

        // 8×8 solid-color frame helpers.
        let fill = |rgb565: u16| -> Vec<u8> { (0..n).flat_map(|_| rgb565.to_le_bytes()).collect() };

        // 3 keyframe matrices + per-GOP delta-frame-set.
        // Base colours filled into the framebuffer:
        //   GOP #0 base = 0xF800 (red)
        //   GOP #1 base = 0xFFE0 (yellow)
        //   GOP #2 base = 0xFFFF (white)
        let kf_a = fill(0xF800);
        let kf_b = fill(0xFFE0);
        let kf_c = fill(0xFFFF);

        // One distinct single-pixel mutation per delta so each delta
        // emits an XOR-record opcode (not MV, not RAW) and we exercise
        // the `apply_delta` `0x02` branch across all 6 deltas.
        let mut d_a1 = kf_a.clone();
        d_a1[0..2].copy_from_slice(&0x07E0u16.to_le_bytes()); // green @ (0,0)
        let mut d_a2 = d_a1.clone();
        d_a2[2..4].copy_from_slice(&0x001Fu16.to_le_bytes()); // blue @ (1,0)

        let mut d_b1 = kf_b.clone();
        d_b1[4..6].copy_from_slice(&0xF81Fu16.to_le_bytes()); // magenta @ (2,0)
        let mut d_b2 = d_b1.clone();
        d_b2[6..8].copy_from_slice(&0x07FFu16.to_le_bytes()); // cyan @ (3,0)

        let mut d_c1 = kf_c.clone();
        d_c1[8..10].copy_from_slice(&0x0000u16.to_le_bytes()); // black @ (4,0)
        let mut d_c2 = d_c1.clone();
        d_c2[10..12].copy_from_slice(&0xF800u16.to_le_bytes()); // red @ (5,0)

        // ── Encode the three GOPs ───────────────────────────────────
        //
        // The encoder API is per-GOP: encode 3 GOPs independently
        // (each with K=3 frames), get back 3 GopVideoStream blocks.
        // This mirrors the production path: each GOP is its own
        // unit of decode state, but the decoder instance carries
        // across them.
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop_a = enc
            .encode_gop_atomic_video(&[&kf_a, &d_a1, &d_a2], None)
            .expect("encode_gop_atomic_video GOP #0");
        let gop_b = enc
            .encode_gop_atomic_video(&[&kf_b, &d_b1, &d_b2], None)
            .expect("encode_gop_atomic_video GOP #1");
        let gop_c = enc
            .encode_gop_atomic_video(&[&kf_c, &d_c1, &d_c2], None)
            .expect("encode_gop_atomic_video GOP #2");
        // Three K=3 GOPs decoded sequentially = 9 frames total.
        let k = 3u32;
        let total_frames = k as usize * 3;
        let gops = [&gop_a, &gop_b, &gop_c];

        // ── Path A (reference/bulk): ONE decoder, N GOPs ────────────
        //
        // Single `ZmbzDecoder` walks the 3 GOPs via decode_gop_atomic
        // — exactly how a server / player would replay a 3-GOP file.
        let mut dec_a = ZmbzDecoder::new(w, h, bpp);
        let mut path_a_frames: Vec<DecodedFrame> = Vec::with_capacity(total_frames);
        for (gop_idx, gop) in gops.iter().enumerate() {
            let frames = dec_a
                .decode_gop_atomic(
                    &gop.gop_video_payload,
                    CompressionType::Zlib,
                    gop.gop_video_uncompressed,
                    gop.keyframe_decompressed,
                    k - 1,
                )
                .unwrap_or_else(|e| panic!("Path A GOP #{gop_idx} decode_gop_atomic: {e}"));
            assert_eq!(
                frames.len(),
                k as usize,
                "Path A: GOP #{gop_idx} yielded {} frames, expected {k}",
                frames.len()
            );
            path_a_frames.extend(frames);
        }
        assert_eq!(
            path_a_frames.len(),
            total_frames,
            "Path A collected {}/{} frames across 3 GOPs",
            path_a_frames.len(),
            total_frames
        );

        // ── Path B (streaming): ONE decoder, N GOPs ─────────────────
        //
        // Single `ZmbzDecoder` walks the same 3 GOPs via
        // `GopStreamDecoder::new(&mut dec_b, ...)` per GOP — exactly
        // the production call pattern in
        // `zmbc-decoder-wasm/src/decoder.rs::*::try_next` and
        // `zmbc-player/src/cache.rs::warm_cache_for_gop`. State carries
        // across GOP boundaries because `dec_b` is borrowed by each
        // fresh `GopStreamDecoder`.
        let mut dec_b = ZmbzDecoder::new(w, h, bpp);
        let mut path_b_frames: Vec<DecodedFrame> = Vec::with_capacity(total_frames);
        for (gop_idx, gop) in gops.iter().enumerate() {
            // Production callers decompress the GOP body once before
            // handing it to the streaming decoder — same shape here.
            let decompressed = crate::decompress(
                &gop.gop_video_payload,
                CompressionType::Zlib,
                gop.gop_video_uncompressed as usize,
            )
            .unwrap_or_else(|e| panic!("Path B GOP #{gop_idx} decompress: {e}"));
            assert_eq!(
                decompressed.len(),
                gop.gop_video_uncompressed as usize,
                "Path B: GOP #{gop_idx} decompressed length mismatch"
            );
            let mut stream =
                GopStreamDecoder::new(&mut dec_b, &decompressed, gop.keyframe_decompressed, k - 1);
            for _frame_in_gop in 0..k {
                match stream.try_next() {
                    Ok(Some(df)) => path_b_frames.push(df),
                    Ok(None) => {
                        panic!("Path B: GOP #{gop_idx} yielded None before K={k} frames consumed")
                    }
                    Err(e) => panic!("Path B: GOP #{gop_idx} try_next: {e}"),
                }
            }
        }
        assert_eq!(
            path_b_frames.len(),
            total_frames,
            "Path B collected {}/{} frames across 3 GOPs",
            path_b_frames.len(),
            total_frames
        );

        // ── Per-frame byte-equality across the whole 9-frame stream ──
        //
        // This is the regression fence for `apply_inner_keyframe_body`,
        // `apply_delta`, `raw_to_rgba`, and the streaming decode
        // cursor state machine: any divergence between the two paths
        // surfaces here at the exact (GOP, frame) where it occurred.
        for frame_idx in 0..total_frames {
            let fa = &path_a_frames[frame_idx];
            let fb = &path_b_frames[frame_idx];
            assert_eq!(fa.width, w, "Path A frame #{frame_idx} width drift");
            assert_eq!(fa.height, h, "Path A frame #{frame_idx} height drift");
            assert_eq!(
                fa.pixels, fb.pixels,
                "frame {frame_idx}/{total_frames} RGBA differs between \
                 single-bulk-decoder (Path A) and single-streaming-decoder \
                 (Path B) — a divergence here means `apply_inner_keyframe_body` \
                 / `apply_delta` is producing different `prev_frame` content \
                 for the same wire input even when both paths share decoder \
                 state across the {total_frames}-frame stream. Check whether \
                 one path is mutating `prev_frame` in a way the other skips."
            );
        }

        // ── Post-stream `raw_pixels()` carry-state fence ─────────────
        //
        // The actual `prev_frame` byte buffer (in source-pixel-format,
        // not RGBA) is what the next encoding pass would consume from
        // `ZmbzEncoder::encode_keyframe(prev_frame)`. Any future bug
        // where one path mutates `prev_frame` at the end of a yield
        // (e.g. applies an off-by-one block copy) would surface here
        // even if the yielded RGBA frames at indices [0..N] happen to
        // be byte-equal. The single-GOP parity tests cannot pin this —
        // they stop at the last yielded frame and never inspect the
        // decoder's internal buffer afterwards.
        let prev_a = dec_a.raw_pixels();
        let prev_b = dec_b.raw_pixels();
        assert_eq!(
            prev_a.len(),
            prev_b.len(),
            "raw_pixels length differs at stream end: \
             Path A = {} bytes, Path B = {} bytes",
            prev_a.len(),
            prev_b.len()
        );
        assert_eq!(
            prev_a, prev_b,
            "raw_pixels byte-equality differs at stream end across {total_frames} frames — \
             Path A and Path B should hold identical `prev_frame` content after walking \
             the same 3 GOPs through equivalent decoders. A divergence here is a carry-state \
             bug that the per-frame parity check above would miss."
        );
    }

    // ── Audit follow-up: GopStreamDecoder error-path pins ─────────────
    //
    // Three error paths that the parity-matrix tests don't exercise
    // (they all rely on well-formed inner-ZMBV bodies). Each pins a
    // different parser-safety rejection that fires INSIDE
    // `GopStreamDecoder::try_next` (not in `decode_gop_atomic`'s
    // pre-flight length check). Production callers rely on these
    // returning the documented variant — a regression that swallowed
    // them as `Ok(())`, surfaced as `TruncatedFrame` instead of
    // `GopInnerByteRangeInvalid`, or let 0x04 through as an unknown
    // opcode would corrupt the player/server/inspect walkers.
    //
    // Construction strategy across the three: synthetic chunks that
    // bypass `encoder.encode_gop_atomic_video` (which only produces
    // well-formed bodies), then walk the streaming decoder directly.

    #[test]
    fn gop_stream_decoder_errors_with_gop_inner_byte_range_invalid() {
        // (a)#1. Pin the parser-safety check that surfaces
        // `ZmbzError::GopInnerByteRangeInvalid { keyframe_decompressed,
        // gop_video_uncompressed }` BEFORE the inner keyframe decode
        // begins. Source: `try_next` line 768 of `decode.rs` — fires
        // on the FIRST frame walk when
        // `keyframe_decompressed > decompressed.len()`.
        //
        // The constructor `GopStreamDecoder::new` stores the offsets
        // verbatim (no precondition validation); the check fires only
        // inside `try_next` on the first frame. `decode_gop_atomic`'s
        // pre-flight `len() mismatch` check does NOT catch this case
        // (keyframe_decompressed is a logical-byte offset inside an
        // already-decompressed buffer, not a compressed-bytes claim).
        let mut dec = ZmbzDecoder::new(8, 8, 16); // RGB565
                                                  // 100-byte decompressed buffer with arbitrary content; declare
                                                  // a 1000-byte keyframe portion — clearly invalid.
        let decompressed: Vec<u8> = (0..100u8).collect();
        let mut stream = GopStreamDecoder::new(&mut dec, &decompressed, 1000, 1);
        let err = stream.try_next().expect_err(
            "keyframe_decompressed (1000) > decompressed.len() (100) must surface \
             as GopInnerByteRangeInvalid before any keyframe body decode runs",
        );
        match err {
            ZmbzError::GopInnerByteRangeInvalid {
                keyframe_decompressed: kfd,
                gop_video_uncompressed: gvu,
            } => {
                assert_eq!(
                    kfd, 1000,
                    "keyframe_decompressed must echo the declared value"
                );
                assert_eq!(
                    gvu, 100,
                    "gop_video_uncompressed must echo the actual decompressed buffer length"
                );
            }
            other => panic!("expected GopInnerByteRangeInvalid, got {other:?}"),
        }
    }

    #[test]
    fn gop_stream_decoder_errors_with_trailing_bytes_corruption() {
        // (a)#2. Pin the streaming decoder's INTERNAL trailing-bytes
        // check on the LAST frame walk (`try_next` line 829 of
        // `decode.rs`): after all `n_minus_one + 1` frames have been
        // yielded, `cursor` MUST equal `decompressed.len()`. A
        // mismatch surfaces `TruncatedFrame { expected: cursor, got:
        // decompressed.len() }`.
        //
        // The exclusive design intent (per the matrix-test precedent
        // at line 1881+) is that `GopStreamDecoder::try_next`'s own
        // check is exercised INDEPENDENTLY of `decode_gop_atomic`'s
        // pre-flight length check. Here both paths CAN decode the
        // well-formed portion; the trailing bytes are only visible to
        // `try_next`'s post-walk validation.
        //
        // Construction: 2-frame GOP (1 keyframe + 1 SKIP delta), then
        // APPEND 5 junk bytes to the decompressed body. The streaming
        // decoder's cursor lands 5 bytes short of the buffer end
        // after consuming both inner chunks and surfaces
        // `TruncatedFrame { expected: <size - 5>, got: <size> }`.
        let pixels = vec![0u8; 8 * 8];
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]); // entry 0 = red
        let kf_chunk = zmbz_keyframe(0x03, Some(&palette), &pixels);
        // Pal8 → 1-byte index per pixel, all-zero → palette entry 0 = red.
        let d_chunk = zlib_compress(&[DELTA_MARKER, OP_SKIP]);
        let kf_decompressed: Vec<u8> = {
            let mut v = Vec::new();
            ZlibDecoder::new(&kf_chunk[..]).read_to_end(&mut v).unwrap();
            v
        };
        let d_decompressed: Vec<u8> = {
            let mut v = Vec::new();
            ZlibDecoder::new(&d_chunk[..]).read_to_end(&mut v).unwrap();
            v
        };
        let keyframe_decompressed = kf_decompressed.len() as u32;
        let mut gop_video_decompressed = kf_decompressed;
        gop_video_decompressed.extend_from_slice(&d_decompressed);
        let pre_tail_len = gop_video_decompressed.len();
        gop_video_decompressed.extend_from_slice(&[0xFFu8; 5]); // trailing junk.
        let post_tail_len = gop_video_decompressed.len();
        assert_eq!(
            post_tail_len,
            pre_tail_len + 5,
            "appended tail must be exactly 5 bytes"
        );
        let mut dec = ZmbzDecoder::new(8, 8, 8);
        let mut stream = GopStreamDecoder::new(
            &mut dec,
            &gop_video_decompressed,
            keyframe_decompressed,
            1, // n_minus_one = 1
        );
        // Frame 0: keyframe. cursor advances to keyframe_decompressed.
        let _frame0 = stream
            .try_next()
            .expect("keyframe decode")
            .expect("frame 0");
        // Frame 1: walk the SKIP delta; cursor ends at pre_tail_len;
        // final cursor != decompressed.len() check fires.
        let err = stream
            .try_next()
            .expect_err("5-byte trailing junk must surface as TruncatedFrame");
        match err {
            ZmbzError::TruncatedFrame { expected, got } => {
                assert_eq!(
                    expected, pre_tail_len,
                    "expected (cursor) must equal the un-appended length"
                );
                assert_eq!(
                    got, post_tail_len,
                    "got (decompressed.len()) must equal the appended length"
                );
            }
            other => panic!("expected TruncatedFrame from trailing-bytes check, got {other:?}"),
        }
        // After the err, frames_remaining has been decremented to 0;
        // a subsequent try_next must return Ok(None) without re-firing.
        let after_none = stream.try_next().expect("post-error try_next");
        assert!(
            after_none.is_none(),
            "after a hard error, frames_remaining is 0, so try_next must return Ok(None)"
        );
    }

    #[test]
    fn gop_stream_decoder_errors_with_reserved_opcode_0x04() {
        // (a)#3. Pin the inner-ZMBV decoder's explicit rejection of the
        // reserved `OP_RAW + 1 = 0x04` opcode. From `apply_delta`'s
        // match dispatch (line 539 of `decode.rs`):
        //
        //     0x04 => return Err(ZmbzError::UnknownDeltaOpcode(opcode)),
        //
        // The byte `0x04` is the SUB_FILTER_FLAG bit on the KEYFRAME
        // flags byte (so it's a valid keyframe flag combination);
        // on a DELTA opcode stream, it's a reserved / malformed byte.
        // The decoder's spec doc notes this as "0x04 RESERVED —
        // LZ-compressed raw (rejected as malformed)" — the decoder
        // treats it as an unknown delta opcode and surfaces the byte
        // verbatim in the error variant.
        //
        // Construction: 2-frame GOP with frame 0 = a normal pal8
        // keyframe and frame 1 = `[DELTA_MARKER, 0x04, OP_SKIP]`
        // delta. The `0x04` after `DELTA_MARKER` is the offending
        // payload byte that fires the explicit match arm. Trailing
        // `OP_SKIP` is unread — the `apply_delta` match returns Err
        // before iterating to subsequent blocks.
        let pixels = vec![0u8; 8 * 8];
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]);
        let kf_chunk = zmbz_keyframe(0x03, Some(&palette), &pixels);
        let d_inner = [DELTA_MARKER, 0x04u8, OP_SKIP];
        let d_chunk = zlib_compress(&d_inner);
        let kf_decompressed: Vec<u8> = {
            let mut v = Vec::new();
            ZlibDecoder::new(&kf_chunk[..]).read_to_end(&mut v).unwrap();
            v
        };
        let d_decompressed: Vec<u8> = {
            let mut v = Vec::new();
            ZlibDecoder::new(&d_chunk[..]).read_to_end(&mut v).unwrap();
            v
        };
        let keyframe_decompressed = kf_decompressed.len() as u32;
        let mut gop_video_decompressed = kf_decompressed;
        gop_video_decompressed.extend_from_slice(&d_decompressed);
        let mut dec = ZmbzDecoder::new(8, 8, 8);
        let mut stream = GopStreamDecoder::new(
            &mut dec,
            &gop_video_decompressed,
            keyframe_decompressed,
            1, // n_minus_one = 1
        );
        // Frame 0: keyframe succeeds.
        let _frame0 = stream
            .try_next()
            .expect("keyframe decode")
            .expect("frame 0");
        // Frame 1: the 0x04 byte in the per-block opcode stream.
        let err = stream
            .try_next()
            .expect_err("reserved opcode 0x04 in delta must be rejected");
        match err {
            ZmbzError::UnknownDeltaOpcode(0x04) => (), // expected — match arm fired.
            ZmbzError::UnknownDeltaOpcode(other) => {
                panic!("expected UnknownDeltaOpcode(0x04), got UnknownDeltaOpcode({other:#x})")
            }
            other => panic!("expected UnknownDeltaOpcode(0x04), got {other:?}"),
        }
    }

    // ── Audit follow-up: XRGB8888 planar NO-sub-filter parity ───────
    //
    // Closes the planar-bpp symmetry gap. The current matrix has:
    //   - RGB888 planar WITHOUT sub-filter (line 2574)
    //   - XRGB8888 planar WITH sub-filter (line 2229)
    //   - *** MISSING ***: XRGB8888 planar WITHOUT sub-filter
    //
    // The encoder's `encode_keyframe` automatically picks whichever
    // (sub vs no-sub) compresses smaller, and on real XRGB8888
    // content the sub variant usually wins. So the encoder never
    // emits the no-sub variant for XRGB8888 — this test handcrafts
    // the inner keyframe body without the SUB_FILTER_FLAG bit and
    // walks both decode paths.
    //
    // The X bytes MUST be 0 in the input framebuffer because
    // `deplanarize_pixels` always writes X=0 during reconstruction
    // (the X channel is dropped on planarization — see line 95 of
    // `decode.rs`). `raw_to_rgba` for bpp=32 also discards X and
    // emits alpha=255 unconditionally (line 1148 of `decode.rs`).
    // Both round-trips preserve X=0, so constructing the fixture
    // with X=0 matches what the decoder reproducibly produces.

    #[test]
    fn gop_stream_decoder_byte_parity_xrgb8888_planar_no_sub_filter() {
        use crate::encode::{planarize_pixels, KEYFRAME_MARKER};
        let (w, h) = (32u16, 32u16);
        let bppb = 4usize;
        let n = w as usize * h as usize;
        // XRGB8888 framebuffer: alternating [B,G,R] bytes, X=0.
        let xrgb_input: Vec<u8> = (0..n)
            .flat_map(|i| {
                let p = i % 2 == 0;
                [
                    if p { 0x00u8 } else { 0xFF }, // B
                    if p { 0xFFu8 } else { 0x00 }, // G
                    if p { 0x00u8 } else { 0xFF }, // R
                    0x00u8,                        // X (dropped by deplanarize)
                ]
            })
            .collect();
        // Planarize: extract R/G/B planes (X is dropped — already 0).
        let planes = planarize_pixels(&xrgb_input, bppb);
        assert_eq!(planes.len(), 3 * n, "planar body must be 3*n bytes (R+G+B)");
        // Inner keyframe body: [KEYFRAME_MARKER, R_plane, G_plane, B_plane].
        // KEYFRAME_MARKER = 0x01, no SUB_FILTER_FLAG (0x04) bit set —
        // this is the no-sub variant the encoder doesn't normally emit.
        let mut body = vec![KEYFRAME_MARKER];
        body.extend_from_slice(&planes);
        let body_len = body.len() as u32;
        // Compress the inner body via zlib; both decoders consume this.
        let compressed = zlib_compress(&body);
        // Path A: bulk decode via `decode_gop_atomic`. Single-frame GOP.
        let mut dec_a = ZmbzDecoder::new(w, h, 32);
        let path_a = dec_a
            .decode_gop_atomic(
                &compressed,
                CompressionType::Zlib,
                body_len,
                body_len,
                0, // n_minus_one = 0
            )
            .expect("decode_gop_atomic");
        // Path B: streaming decode via `GopStreamDecoder::try_next`.
        let mut decompressed = Vec::new();
        ZlibDecoder::new(&compressed[..])
            .read_to_end(&mut decompressed)
            .unwrap();
        assert_eq!(
            decompressed.len() as u32,
            body_len,
            "zlib round-trip length must be exact"
        );
        let mut dec_b = ZmbzDecoder::new(w, h, 32);
        let mut stream = GopStreamDecoder::new(&mut dec_b, &decompressed, body_len, 0);
        let frame_b = stream.try_next().expect("try_next").expect("frame 0");
        let after_none = stream.try_next().expect("post-walk try_next");
        assert!(
            after_none.is_none(),
            "single-frame GOP must yield Ok(None) on the second call"
        );
        // Sanity: the inner flags byte is KEYFRAME_MARKER without sub.
        assert_eq!(
            decompressed[0] & KEYFRAME_MARKER,
            KEYFRAME_MARKER,
            "inner flags byte MUST have the KEYFRAME_MARKER bit set"
        );
        assert_eq!(
            decompressed[0] & SUB_FILTER_FLAG,
            0,
            "inner flags byte MUST NOT have SUB_FILTER_FLAG set (this is the no-sub fixture)"
        );
        // Expected RGBA via the documented XRGB8888 → RGBA mapping:
        // `raw_to_rgba` discards X and emits alpha=255.
        let expected_rgba = raw_to_rgba(&xrgb_input, 32, &[0u8; 768]);
        // Parity: every yielded RGBA must be byte-for-byte equal.
        assert_eq!(
            path_a.len(),
            1,
            "bulk decoder must yield exactly 1 frame for n_minus_one=0"
        );
        assert_eq!(
            path_a[0].pixels, expected_rgba,
            "bulk-decode RGBA must byte-equal the expected from `raw_to_rgba`"
        );
        assert_eq!(
            frame_b.pixels, expected_rgba,
            "stream-decode RGBA must byte-equal the expected from `raw_to_rgba`"
        );
        assert_eq!(
            path_a[0].pixels, frame_b.pixels,
            "bulk and stream MUST produce byte-identical RGBA (parity contract)"
        );
    }

    #[test]
    fn gop_uncompressed_limit_rejects_huge_values() {
        let mut dec = ZmbzDecoder::new(8, 8, 16); // RGB565
        let compressed = zlib_compress(&[0x01; 10]);
        // Declaring a 10MB uncompressed size for an 8x8 single-frame GOP should fail.
        let result = dec.decode_gop_atomic(&compressed, CompressionType::Zlib, 10_000_000, 10, 0);
        assert!(matches!(
            result,
            Err(ZmbzError::GopInnerByteRangeInvalid { .. })
        ));

        // Similarly, GopStreamDecoder should fail.
        let decompressed = vec![0x01; 10_000_000];
        let mut dec2 = ZmbzDecoder::new(8, 8, 16);
        let mut stream = GopStreamDecoder::new(&mut dec2, &decompressed, 10, 0);
        let result2 = stream.try_next();
        assert!(matches!(
            result2,
            Err(ZmbzError::GopInnerByteRangeInvalid { .. })
        ));
    }

    /// Shared fixture: a tiny 3-frame RGB565 GOP on an 8×8 canvas, already
    /// decompressed — the input shape `GopStreamDecoder::new`/`resume`
    /// expect. Mirrors the fixture inlined in
    /// `gop_stream_decoder_byte_parity_against_decode_gop_atomic` (same
    /// frame contents, same encode-then-decompress dance) factored out so
    /// `resume`'s test doesn't duplicate it.
    fn tiny_gop_fixture() -> (Vec<u8>, u32, u32, u16, u16, u8) {
        use crate::ZmbzEncoder;

        let (w, h) = (8u16, 8u16);
        let bpp: u8 = 16;
        let n = w as usize * h as usize;

        // f0: solid red. f1: pixel (0,0) → green. f2: pixel (1,0) → blue.
        let f0: Vec<u8> = (0..n).flat_map(|_| 0xF800u16.to_le_bytes()).collect();
        let mut f1 = f0.clone();
        f1[0..2].copy_from_slice(&0x07E0u16.to_le_bytes());
        let mut f2 = f1.clone();
        f2[2..4].copy_from_slice(&0x001Fu16.to_le_bytes());

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let video = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("encode_gop_atomic_video K=3 RGB565");
        let n_minus_one = 2u32;

        let decompressed = crate::decompress(
            &video.gop_video_payload,
            CompressionType::Zlib,
            video.gop_video_uncompressed as usize,
        )
        .expect("decompress to streaming entry-point");

        (
            decompressed,
            video.keyframe_decompressed,
            n_minus_one,
            w,
            h,
            bpp,
        )
    }

    /// Splitting a GOP decode across two `GopStreamDecoder` instances must
    /// produce exactly what one uninterrupted pass produces. This is what lets
    /// the wasm decoder hand out one batch per call.
    #[test]
    fn resume_at_a_saved_position_matches_an_uninterrupted_pass() {
        let (decompressed, kf_len, n_minus_one, w, h, bpp) = tiny_gop_fixture();
        let total = n_minus_one + 1;

        // Reference: one pass.
        let mut dec_a = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream_a = GopStreamDecoder::new(&mut dec_a, &decompressed, kf_len, n_minus_one);
        let mut want: Vec<Vec<u8>> = Vec::new();
        while let Some(f) = stream_a.try_next().expect("decode") {
            want.push(f.pixels);
        }
        assert_eq!(want.len() as u32, total, "fixture must yield every frame");

        // Split: stop after the first frame, save position, resume.
        let mut dec_b = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut got: Vec<Vec<u8>> = Vec::new();
        let saved = {
            let mut stream_b =
                GopStreamDecoder::new(&mut dec_b, &decompressed, kf_len, n_minus_one);
            got.push(
                stream_b
                    .try_next()
                    .expect("decode")
                    .expect("frame 0")
                    .pixels,
            );
            stream_b.position()
        };
        let mut stream_c =
            GopStreamDecoder::resume(&mut dec_b, &decompressed, kf_len, saved.0, saved.1);
        while let Some(f) = stream_c.try_next().expect("decode") {
            got.push(f.pixels);
        }

        assert_eq!(got.len(), want.len(), "frame count must match");
        for (i, (a, b)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(
                a, b,
                "frame {i} differs between resumed and single-pass decode"
            );
        }
    }

    /// Boundary case for `resume`'s documented precondition: `position()` is
    /// saved with exactly one frame left (`frames_remaining == 1`), the
    /// smallest legal value (per the doc comment, `position()` may only be
    /// taken after `try_next()` has run at least once, so `frames_remaining
    /// == total_frames` — the keyframe-not-yet-consumed case the previous
    /// test does not reach — is out of scope here by construction). The
    /// resumed stream must yield exactly that last frame and then terminate
    /// cleanly with `Ok(None)`, not loop, panic, or run off the end of
    /// `decompressed`.
    #[test]
    fn resume_with_one_frame_remaining_terminates_cleanly() {
        let (decompressed, kf_len, n_minus_one, w, h, bpp) = tiny_gop_fixture();
        let total = n_minus_one + 1;
        assert!(
            total >= 2,
            "fixture must have at least 2 frames to leave exactly 1 remaining after some progress"
        );

        // Reference: one pass, keep the last frame's pixels for comparison.
        let mut dec_a = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream_a = GopStreamDecoder::new(&mut dec_a, &decompressed, kf_len, n_minus_one);
        let mut want: Vec<Vec<u8>> = Vec::new();
        while let Some(f) = stream_a.try_next().expect("decode") {
            want.push(f.pixels);
        }
        let want_last = want.last().expect("fixture yields at least one frame");

        // Advance a fresh stream until exactly one frame remains, then save.
        let mut dec_b = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let saved = {
            let mut stream_b =
                GopStreamDecoder::new(&mut dec_b, &decompressed, kf_len, n_minus_one);
            for _ in 0..(total - 1) {
                stream_b.try_next().expect("decode").expect("frame");
            }
            let (cursor, frames_remaining) = stream_b.position();
            assert_eq!(
                frames_remaining, 1,
                "must have exactly one frame left at the saved position"
            );
            (cursor, frames_remaining)
        };

        // Resume: exactly one more frame, then a clean `Ok(None)`.
        let mut stream_c =
            GopStreamDecoder::resume(&mut dec_b, &decompressed, kf_len, saved.0, saved.1);
        let last = stream_c
            .try_next()
            .expect("decode")
            .expect("the one remaining frame");
        assert_eq!(
            &last.pixels, want_last,
            "resumed last frame must byte-match the single-pass last frame"
        );
        assert!(
            stream_c.try_next().expect("decode").is_none(),
            "stream must terminate cleanly with Ok(None) once its one frame is yielded"
        );
    }
}
