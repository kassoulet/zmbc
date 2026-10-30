#![allow(clippy::doc_lazy_continuation)]
//! ZMBV delta-frame encoder — produces wire-format byte streams
//! that round-trip byte-for-byte against [`crate::decode::ZmbzDecoder`].
//!
//! ## Algorithm (exact-match full-grid search)
//!
//! For each `bw × bh` block, in row-major order (left to right across a row
//! of blocks, then top to bottom), the encoder scans the search window
//! `[-8, +8] × [-8, +8]` ([`SEARCH_WINDOW_RADIUS`]) for a displacement whose
//! source block in the previous frame is **byte-identical** to the
//! destination block. It then picks an emission rule per block:
//!
//! - **Skip** (`0x00`) when the zero offset already matches exactly.
//! - **Motion vector** (`0x01`) for the first non-zero displacement that
//! matches **exactly**. The match must be byte-for-byte: a motion vector
//! with a residual would write wrong pixels into `prev_frame` and compound
//! across the GOP, and `.zmbc` guarantees bit-identical output. An
//! SAD-scored "best candidate" rule — which an earlier revision of this
//! comment and of `docs/FORMAT.md` described — produces files that decode
//! cleanly and pass `zmbc-encoder verify` while being silently lossy.
//! [`ZmbzEncoder::best_motion`] returns `use_mv: false` when nothing
//! matches exactly, and there is no SAD threshold.
//! - **Per-pixel XOR records** (`0x02`) when the record list encodes smaller
//! than the raw block — each record costs `(2 + bppb)` bytes, so this trades
//! well for sparse changes.
//! - **Raw block** (`0x03`) once `xor_record_bytes ≥ block_bytes / 2`
//! ([`XOR_RAW_RATIO_NUMERATOR`] / [`XOR_RAW_RATIO_DENOMINATOR`]) — the
//! per-record overhead dominates past that point. Note the comparison is on
//! *encoded bytes*, not on a count of differing pixels.
//!
//! ## Wire format produced
//!
//! ```text
//! [1 byte] flags (0x01 = keyframe, 0x03 = keyframe+palette, 0x00 = delta)
//! Optional palette: 768 bytes for 8 bpp keyframes only.
//! Body:
//! keyframe → raw pixels (width × height × bppb bytes)
//! delta → block-by-block opcode stream (see [`crate::decode`])
//! ```
//!
//! The whole inner stream is compressed with the encoder's
//! [`CompressionType`] (Zlib or Zstd) before emission.

use byteorder::{LittleEndian, WriteBytesExt};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::Write;

use crate::decode::{block_dims_for_bpp, copy_block_raw, INNER_FLAG_SKIP_FRAME};
use crate::error::ZmbzError;
use crate::header::{CompressionType, PixelFormat};

// ── Public constants ──────────────────────────────────────────────────────

/// Per-block MV-search window radius. Matches FFmpeg `libavcodec/zmbv.c`
/// defaults. Larger windows cost more CPU without significant bitrate win
/// on screencast-style content.
pub const SEARCH_WINDOW_RADIUS: i16 = 8;

// `SKIP_REQUIRED_ZERO_SAD`, `MV_THRESHOLD_RATIO_NUMERATOR` and
// `MV_THRESHOLD_RATIO_DENOMINATOR` used to live here. They encoded an
// SAD-threshold rule for accepting a motion vector that this encoder has
// never implemented — `best_motion` requires an exact match, because an
// inexact MV would make the codec lossy. Nothing in the workspace read them,
// but they were `pub`, so a downstream encoder could have built the lossy
// rule from them in good faith. Removed rather than corrected: there is no
// threshold to expose.

/// When the XOR record list would encode to at least `XOR_RAW_RATIO` of the
/// block's raw byte size, fall back to the raw block opcode — the
/// `(2 + bppb)`-byte per-record overhead dominates past that point.
///
/// Note this is a comparison of *encoded bytes*, not of a count of differing
/// pixels.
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
/// Bit 2 of the inner keyframe flags byte — the planar body is PNG-Sub filtered
/// (per-row `diff = byte − left`). The decoder reverses this before de-planarizing.
pub const SUB_FILTER_FLAG: u8 = 0x04;

/// zstd level of the keyframe PNG-Sub trial. It only picks the
/// smaller of the plain and sub-filtered bodies; the winner is compressed
/// once, with its GOP, at the encoder's target level.
const SUB_TRIAL_ZSTD_LEVEL: i32 = 3;

/// Pixel formats that use planar layout for keyframes (byte-per-channel:
/// R, G, B planes). Packed formats (RGB555, RGB565) and pal8 are unchanged;
/// pal8 is already a single plane.
pub fn uses_planar_layout(pf: PixelFormat) -> bool {
    matches!(pf, PixelFormat::Rgb888 | PixelFormat::Xrgb8888)
}

/// Deinterleave interleaved BGR/BGRX pixels into separate R, G, B planes.
/// For RGB888: src is [B,G,R, B,G,R,...], out is [R₀R₁...Rₙ][G₀G₁...Gₙ][B₀Bₙ...Bₙ]
/// For XRGB8888: src is [B,G,R,X, B,G,R,X,...], X channel is dropped.
/// Optimized by Bolt: Uses `chunks_exact(bppb)` to iterate over interleaved segments,
/// completely eliminating index multiplication bounds checks for source reading.
pub fn planarize_pixels(src: &[u8], bppb: usize) -> Vec<u8> {
    let n = src.len() / bppb;
    let mut planes = vec![0u8; n * 3];
    let (r_plane, rest) = planes.split_at_mut(n);
    let (g_plane, b_plane) = rest.split_at_mut(n);
    if bppb == 3 {
        let chunks = src.chunks_exact(3);
        for ((chunk, r), (g, b)) in chunks.zip(r_plane).zip(g_plane.iter_mut().zip(b_plane)) {
            let chunk_arr: &[u8; 3] = chunk.try_into().unwrap();
            *r = chunk_arr[2]; // R
            *g = chunk_arr[1]; // G
            *b = chunk_arr[0]; // B
        }
    } else if bppb == 4 {
        let chunks = src.chunks_exact(4);
        for ((chunk, r), (g, b)) in chunks.zip(r_plane).zip(g_plane.iter_mut().zip(b_plane)) {
            let chunk_arr: &[u8; 4] = chunk.try_into().unwrap();
            *r = chunk_arr[2]; // R
            *g = chunk_arr[1]; // G
            *b = chunk_arr[0]; // B
        }
    } else {
        let chunks = src.chunks_exact(bppb);
        for ((chunk, r), (g, b)) in chunks.zip(r_plane).zip(g_plane.iter_mut().zip(b_plane)) {
            *r = chunk[2]; // R
            *g = chunk[1]; // G
            *b = chunk[0]; // B
        }
    }
    planes
}

/// Apply PNG-Sub filter per-row to a single plane of `width` pixels.
/// filtered[0] = raw[0]; filtered[i] = raw[i] − raw[i−1] (wrapping u8).
/// Optimized by Bolt: Uses `chunks_exact_mut` to partition the plane
/// into exact row slices, completely eliminating any indexing bounds checks on slice boundaries.
#[allow(clippy::needless_range_loop)]
pub fn sub_filter_plane(plane: &mut [u8], width: usize, height: usize) {
    for row_slice in plane.chunks_exact_mut(width).take(height) {
        if width > 1 {
            let mut prev = row_slice[0];
            for i in 1..width {
                let curr = row_slice[i];
                row_slice[i] = curr.wrapping_sub(prev);
                prev = curr;
            }
        }
    }
}

/// Sort palette entries by luma and remap pixel indices through the
/// permutation. Lossless relabelling — each palette entry keeps its RGB
/// values but moves to a new index. The sorted palette and remapped
/// indices compress better with the Sub filter because nearby luma values
/// appear at adjacent palette indices.
///
/// Returns `(sorted_palette, remapped_indices)` or `None` if the
/// pixel data is empty.
pub fn sort_palette_by_luma(palette: &[u8; 768], indices: &[u8]) -> Option<([u8; 768], Vec<u8>)> {
    if indices.is_empty() {
        return None;
    }

    // Compute luma for each palette entry.
    let luma: Vec<(usize, u32)> = (0..256)
        .map(|i| {
            let r = palette[i * 3] as u32;
            let g = palette[i * 3 + 1] as u32;
            let b = palette[i * 3 + 2] as u32;
            // ITU-R BT.601 luma: 0.299*R + 0.587*G + 0.114*B, scaled by 1000.
            let y = 299 * r + 587 * g + 114 * b;
            (i, y)
        })
        .collect();

    // Sort by luma ascending.
    let mut sorted = luma.clone();
    sorted.sort_by_key(|(_, y)| *y);

    // Build old → new index mapping.
    let mut old_to_new = [0u8; 256];
    for (new_idx, (old_idx, _)) in sorted.iter().enumerate() {
        old_to_new[*old_idx] = new_idx as u8;
    }

    // Build sorted palette.
    let mut new_palette = [0u8; 768];
    for (new_idx, (old_idx, _)) in sorted.iter().enumerate() {
        new_palette[new_idx * 3..new_idx * 3 + 3]
            .copy_from_slice(&palette[old_idx * 3..old_idx * 3 + 3]);
    }

    // Remap indices.
    let remapped: Vec<u8> = indices
        .iter()
        .map(|&idx| old_to_new[idx as usize])
        .collect();

    Some((new_palette, remapped))
}

pub fn sort_palette_by_luma_with_map(palette: &[u8; 768]) -> ([u8; 768], [u8; 256]) {
    let indices: Vec<u8> = (0u8..=255).collect();
    let (sorted, map) = sort_palette_by_luma(palette, &indices)
        .expect("sort_palette_by_luma_with_map: indices 0..255 always non-empty");
    let mut map_arr = [0u8; 256];
    map_arr.copy_from_slice(&map);
    (sorted, map_arr)
}

// ── ZmbzEncoder ───────────────────────────────────────────────────────────

/// Stateful ZMBV encoder tracking previous frame + 8 bpp palette.
pub struct ZmbzEncoder {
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
    /// Zstd compression level. `0` is mapped to `19` inside `compress()`
    /// so that a plain zstd encoder actually compresses tighter
    /// than `CompressionType::Zlib`, instead of silently falling back
    /// to libzstd's default of level 3.
    zstd_level: i32,
    /// Zlib compression level (0–9). `0` is mapped to `6` (flate2's default)
    /// inside `compress()`. Only used when `compression` is
    /// `CompressionType::Zlib`.
    zlib_level: i32,
    /// Held-open zstd context. `zstd::encode_all`
    /// is an unknown-size stream — every call set up a fresh level-19
    /// context (~72 ms per call at 2 KB input, vs ~4 µs with a reused
    /// `bulk::Compressor`), which dominated encode time (~50× slowdown
    /// across the browser encoder and the farm). `None` for zlib encoders
    /// or until first use.
    zstd_ctx: Option<zstd::bulk::Compressor<'static>>,
    /// Held-open [`SUB_TRIAL_ZSTD_LEVEL`] context for the keyframe
    /// PNG-Sub decision.
    trial_ctx: Option<zstd::bulk::Compressor<'static>>,
    /// Bytes handed to the target-level compressor (regression test).
    #[cfg(test)]
    compressed_input_bytes: usize,
}

impl ZmbzEncoder {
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
            zstd_level: 19,
            zlib_level: 6,
            zstd_ctx: None,
            trial_ctx: None,
            #[cfg(test)]
            compressed_input_bytes: 0,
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

    /// Set the zstd compression level used by `compress()` when this
    /// encoder is in `CompressionType::Zstd` mode. A value of `0`
    /// selects the project-chosen default (19) — see `compress()` for
    /// the rationale. The level is honored on every `encode_*` call;
    /// there is no caching of a streaming zstd state, so calls are
    /// independent and side-effect-free.
    pub fn set_zstd_level(&mut self, level: i32) {
        self.zstd_level = level;
    }

    /// Set the zlib compression level used by `compress()` when this
    /// encoder is in `CompressionType::Zlib` mode. A value of `0`
    /// selects flate2's default (6). Only used with zlib compression.
    pub fn set_zlib_level(&mut self, level: i32) {
        self.zlib_level = level;
    }

    /// Validate that `pixels` matches the encoder's declared dimensions
    /// and bpp.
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

    /// One GOP's worth of compressed video bytes — the inner-ZMBV
    /// per-frame bodies (1 keyframe + `K − 1` deltas) are concatenated
    /// uncompressed and compressed once with
    /// the encoder's [`CompressionType`] so the entire GOP shares one
    /// zlib/zstd dictionary — typically 12–25% tighter than per-frame
    /// compression on screencast content (see [`docs/FORMAT.md`](../docs/FORMAT.md)
    /// "GOP Block Layout").
    ///
    /// `frames[0]` is encoded as a keyframe (passing `palette` for the
    /// 8 bpp case) and `frames[1..K]` as deltas against the keyframe
    /// running state on `self.prev_frame`. `frames.len()` must be
    /// `≥ 1`; an empty `frames` slice returns [`ZmbzError::EmptyFrame`].
    ///
    /// The returned [`GopVideoStream`] exposes the on-disk payload
    /// (`gop_video_payload`), the keyboard-boundary split
    /// (`keyframe_decompressed` = bytes within `gop_video_uncompressed`
    /// consumed by the keyframe body), and the bomb caps
    /// (`gop_video_compressed` and `gop_video_uncompressed`). The
    /// caller combines this video side with the audio side
    /// ([`crate::gop_block::GopAudioStream`]) to build a
    /// [`crate::gop_block::GopBlock`] — audio tooling lives outside
    /// `zmbc-core` (the core lib has no FLAC encoder/decoder
    /// dependency).
    ///
    /// The encoder's `prev_frame` is left in the state that frame
    /// `K − 1`'s delta applied — i.e. ready to start the next GOP
    /// `encode_keyframe` call without re-decoding from frame `0`.
    ///
    /// Parser safety: the produced `gop_video_uncompressed`
    /// equals `Σ raw_per_frame_chunk.len()`; the encoder does NOT
    /// cap the GOP's video size, that's the caller's job (it must
    /// cover the worst-case `keyframe_decompressed + (K − 1) × framebuffer × 4`).
    pub fn encode_gop_atomic_video(
        &mut self,
        frames: &[&[u8]],
        palette: Option<&[u8; 768]>,
    ) -> Result<crate::gop_block::GopVideoStream, ZmbzError> {
        if frames.is_empty() {
            return Err(ZmbzError::EmptyFrame);
        }

        let mut raw_gop = Vec::new();
        let mut keyframe_decompressed = 0u32;
        for &frame in frames {
            self.push_gop_frame(&mut raw_gop, frame, palette)?;
            if keyframe_decompressed == 0 {
                keyframe_decompressed = raw_gop.len() as u32;
            }
        }
        self.compress_gop(&raw_gop, keyframe_decompressed)
    }

    /// Append one frame's inner-ZMBV body to `raw_gop`, the uncompressed
    /// GOP stream [`Self::compress_gop`] compresses — the frame-at-a-time
    /// half of [`Self::encode_gop_atomic_video`], for callers that cannot
    /// hold a whole GOP of raw frames (`encode --from-zmbc`).
    ///
    /// An empty `raw_gop` starts the GOP: the frame is a keyframe
    /// (`palette` required for pal8) and its body length is the GOP's
    /// `keyframe_decompressed`. Later frames are deltas against the
    /// running state, or a SKIP frame when byte-identical to it.
    pub fn push_gop_frame(
        &mut self,
        raw_gop: &mut Vec<u8>,
        frame: &[u8],
        palette: Option<&[u8; 768]>,
    ) -> Result<(), ZmbzError> {
        let body = if raw_gop.is_empty() {
            self.keyframe_body(frame, palette)?
        } else if frame == self.prev_frame.as_slice() {
            // SKIP-frame: this frame's pixel buffer is
            // byte-identical to the prior decoded buffer. Emit a
            // 1-byte inner body (`[INNER_FLAG_SKIP_FRAME]`). The
            // decoder early-returns on this byte pattern without
            // walking the per-block opcode stream, so a fully
            // static run of N frames costs one byte per frame in
            // the GOP body instead of `K × OP_SKIP` per-frame. The
            // byte-equality check delegates to memcmp
            // (SIMD-accelerated) and runs in <1 ms even at
            // 1920×1080×4B. `prev_frame` is already the reference
            // for the next delta.
            vec![INNER_FLAG_SKIP_FRAME]
        } else {
            self.delta_body(frame)?
        };
        // The body goes into the GOP stream uncompressed — the whole
        // GOP is compressed once by `compress_gop`, so a per-frame
        // compress → decompress round trip would only burn time.
        raw_gop.extend_from_slice(&body);
        Ok(())
    }

    /// Compress a GOP stream built by [`Self::push_gop_frame`] with the
    /// encoder's [`CompressionType`], so the entire GOP shares one
    /// zlib/zstd dictionary. `keyframe_decompressed` is the length of the
    /// first frame's body.
    pub fn compress_gop(
        &mut self,
        raw_gop: &[u8],
        keyframe_decompressed: u32,
    ) -> Result<crate::gop_block::GopVideoStream, ZmbzError> {
        let gop_video_payload = self.compress(raw_gop)?;
        Ok(crate::gop_block::GopVideoStream {
            gop_video_compressed: gop_video_payload.len() as u32,
            gop_video_uncompressed: raw_gop.len() as u32,
            keyframe_decompressed,
            gop_video_payload,
        })
    }

    /// Emit a compressed inner ZMBV payload.
    ///
    /// For `CompressionType::Zstd` the level is taken from
    /// `self.zstd_level`; a value of `0` is mapped to 19 (the
    /// project-chosen "deep" level) so that a plain
    /// `CompressionType::Zstd` encoder actually compresses tighter
    /// than `CompressionType::Zlib`, instead of silently falling back
    /// to libzstd's default of level 3. The previous version hardcoded
    /// `0` (= level 3) at both call sites, which made zstd files
    /// 12–25% larger than zlib on real captures.
    fn compress(&mut self, raw: &[u8]) -> Result<Vec<u8>, ZmbzError> {
        #[cfg(test)]
        {
            self.compressed_input_bytes += raw.len();
        }
        match self.compression {
            CompressionType::Zlib => {
                let lvl = if self.zlib_level == 0 {
                    6
                } else {
                    self.zlib_level as u32
                };
                let mut e = ZlibEncoder::new(Vec::new(), Compression::new(lvl));
                e.write_all(raw).map_err(ZmbzError::Io)?;
                e.finish().map_err(ZmbzError::Io)
            }
            CompressionType::Zstd => {
                let lvl = if self.zstd_level == 0 {
                    19
                } else {
                    self.zstd_level
                };
                // Reuse the held context (same level every call on this
                // encoder, so the context is exactly reusable).
                if self.zstd_ctx.is_none() {
                    self.zstd_ctx = Some(
                        zstd::bulk::Compressor::new(lvl)
                            .map_err(|e| ZmbzError::Io(std::io::Error::other(e)))?,
                    );
                }
                let ctx = self.zstd_ctx.as_mut().expect("just initialised");
                ctx.compress(raw)
                    .map(|v| v.into_iter().collect::<Vec<u8>>())
                    .map_err(|e| ZmbzError::Io(std::io::Error::other(e)))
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
    /// For byte-per-channel formats (RGB888, XRGB8888), the keyframe
    /// body is planar (R, G, B planes). For pal8, the identity plane
    /// is used. The encoder tries both with and without PNG-Sub
    /// per-row filtering and emits whichever compresses smaller,
    /// setting flags bit 2 (`SUB_FILTER_FLAG`) when sub is used.
    ///
    /// Returns a compressed inner-ZMBV byte stream ready to drop into
    /// a GopBlock's `video_payload`.
    pub fn encode_keyframe(
        &mut self,
        raw_pixels: &[u8],
        palette: Option<&[u8; 768]>,
    ) -> Result<Vec<u8>, ZmbzError> {
        let body = self.keyframe_body(raw_pixels, palette)?;
        self.compress(&body)
    }

    /// Uncompressed inner-ZMBV keyframe body (flags + optional palette +
    /// pixels); see [`Self::encode_keyframe`].
    fn keyframe_body(
        &mut self,
        raw_pixels: &[u8],
        palette: Option<&[u8; 768]>,
    ) -> Result<Vec<u8>, ZmbzError> {
        self.validate_input(raw_pixels)?;

        let planar = uses_planar_layout(self.pixel_format);
        let (w, h) = (self.width as usize, self.height as usize);
        let n = w * h;

        let body = if self.pixel_format == PixelFormat::Pal8 {
            let pal = palette.ok_or(ZmbzError::EmptyFrame)?; // 8 bpp keyframe needs palette.
            self.palette.copy_from_slice(pal);

            // pal8: single plane (identity), try sub on/off.
            let mut inner = Vec::with_capacity(1 + 768 + n);
            inner.push(KEYFRAME_PLUS_PALETTE_MARKER);
            inner.extend_from_slice(pal);
            inner.extend_from_slice(raw_pixels);
            let mut inner_sub = inner.clone();
            inner_sub[0] |= SUB_FILTER_FLAG;
            sub_filter_plane(&mut inner_sub[1 + 768..], w, h);
            self.smaller_after_trial(inner, inner_sub)?
        } else if planar {
            // RGB888 or XRGB8888: planarize R,G,B, then try sub on/off.
            let mut inner = Vec::with_capacity(1 + 3 * n);
            inner.push(KEYFRAME_MARKER);
            inner.extend_from_slice(&planarize_pixels(raw_pixels, self.bppb));
            let mut inner_sub = inner.clone();
            inner_sub[0] |= SUB_FILTER_FLAG;
            // PNG-Sub per-row on EACH plane separately — each plane
            // is `n = width × height` bytes and walks `height` rows of
            // `width` bytes, so `sub_filter_plane` cannot be called on
            // the concatenated 3*n buffer (it would only filter the
            // first n bytes — the R plane — and the decoder's
            // reverse-sub on planes 2 and 3 would garble G and B).
            // The decoder reverses sub on R, G, B individually
            // (`decode.rs::decode_keyframe`), so the encoder must
            // match that and produce sub-filtered planes consistently.
            for plane in inner_sub[1..].chunks_exact_mut(n) {
                sub_filter_plane(plane, w, h);
            }
            self.smaller_after_trial(inner, inner_sub)?
        } else {
            // Packed formats (RGB555, RGB565): no planar, no sub.
            let mut inner = Vec::with_capacity(1 + raw_pixels.len());
            inner.push(KEYFRAME_MARKER);
            inner.extend_from_slice(raw_pixels);
            inner
        };

        self.prev_frame.copy_from_slice(raw_pixels);
        self.have_keyframe = true;
        Ok(body)
    }

    /// The PNG-Sub decision: whichever of `plain` / `sub` compresses
    /// smaller at [`SUB_TRIAL_ZSTD_LEVEL`] (ties keep `plain`). The
    /// trial only decides — the winner is compressed once, at the target
    /// level, as part of its GOP.
    fn smaller_after_trial(&mut self, plain: Vec<u8>, sub: Vec<u8>) -> Result<Vec<u8>, ZmbzError> {
        if self.trial_ctx.is_none() {
            self.trial_ctx = Some(
                zstd::bulk::Compressor::new(SUB_TRIAL_ZSTD_LEVEL)
                    .map_err(|e| ZmbzError::Io(std::io::Error::other(e)))?,
            );
        }
        let ctx = self.trial_ctx.as_mut().expect("just initialised");
        let mut trial = |data: &[u8]| {
            ctx.compress(data)
                .map(|v| v.len())
                .map_err(|e| ZmbzError::Io(std::io::Error::other(e)))
        };
        Ok(if trial(&sub)? < trial(&plain)? {
            sub
        } else {
            plain
        })
    }

    /// Emit a delta frame against the most-recently-decoded `prev_frame`.
    ///
    /// Returns the compressed inner-ZMBV byte stream.
    ///
    /// Optimized by Bolt:
    /// 1. Reuses a pre-allocated `diff_pixels` vector and block scratch buffer `blk` across blocks
    ///    (clearing/reusing per block), completely eliminating per-block heap allocations (`vec![]`)
    ///    inside the hot grid loop regardless of block dimensions or color depth.
    /// 2. Eliminates per-pixel division/modulo (`pi % bw`, `pi / bw`) and per-pixel row address math
    ///    by using nested row/column loops with pre-computed row offsets in the XOR diff search.
    pub fn encode_delta(&mut self, raw_pixels: &[u8]) -> Result<Vec<u8>, ZmbzError> {
        let body = self.delta_body(raw_pixels)?;
        self.compress(&body)
    }

    /// Uncompressed inner-ZMBV delta body (flags + opcode stream); see
    /// [`Self::encode_delta`].
    fn delta_body(&mut self, raw_pixels: &[u8]) -> Result<Vec<u8>, ZmbzError> {
        if !self.have_keyframe {
            return Err(ZmbzError::NoKeyframeYet);
        }
        self.validate_input(raw_pixels)?;

        let block_pixels = (self.bw as usize) * (self.bh as usize);
        let block_bytes = block_pixels * self.bppb;
        let mut inner: Vec<u8> = Vec::with_capacity(self.width as usize * self.height as usize);

        // Pre-allocated scratch buffers to eliminate per-block heap allocations inside the grid loop.
        let mut diff_pixels: Vec<(usize, &[u8])> = Vec::with_capacity(block_pixels);
        let mut blk = vec![0u8; block_bytes];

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
                diff_pixels.clear();
                let mut pi = 0usize;
                for ly in 0..self.bh {
                    let gy = by + ly;
                    if gy >= self.height {
                        pi += self.bw as usize;
                        continue;
                    }
                    let row_off = gy as usize * self.width as usize * self.bppb;
                    for lx in 0..self.bw {
                        let gx = bx + lx;
                        if gx < self.width {
                            let off = row_off + gx as usize * self.bppb;
                            if raw_pixels[off..off + self.bppb]
                                != self.prev_frame[off..off + self.bppb]
                            {
                                diff_pixels.push((pi, &raw_pixels[off..off + self.bppb]));
                            }
                        }
                        pi += 1;
                    }
                }

                let xor_record_bytes = diff_pixels.len() * (2 + self.bppb);
                if xor_record_bytes * XOR_RAW_RATIO_DENOMINATOR as usize
                    >= block_bytes * XOR_RAW_RATIO_NUMERATOR as usize
                {
                    // Fall back to RAW. Clip the read to the framebuffer
                    // bottom/right so frames smaller than the block size
                    // (e.g. 8×1 with 16bpp 4×4 blocks) don't panic.
                    inner.push(OP_RAW);
                    blk.fill(0);
                    // Parser safety: clip right edge for non-block-aligned widths.
                    let row_bytes =
                        (self.bw as usize).min(self.width as usize - bx as usize) * self.bppb;
                    let full_row = (self.bw as usize) * self.bppb;
                    for row in 0..self.bh as usize {
                        let gy = by as usize + row;
                        if gy >= self.height as usize {
                            continue; // past the framebuffer bottom
                        }
                        let src_off =
                            gy * self.width as usize * self.bppb + bx as usize * self.bppb;
                        blk[row * full_row..row * full_row + row_bytes]
                            .copy_from_slice(&raw_pixels[src_off..src_off + row_bytes]);
                    }
                    inner.extend_from_slice(&blk);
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
            // a correct reference.
            blk.fill(0);
            // Parser safety: clip right edge for non-block-aligned widths.
            let row_bytes = (self.bw as usize).min(self.width as usize - bx as usize) * self.bppb;
            let full_row = (self.bw as usize) * self.bppb;
            for row in 0..self.bh as usize {
                // Clip to the framebuffer bottom — same rationale as
                // the RAW-fallback copy above.
                let gy = by as usize + row;
                if gy >= self.height as usize {
                    continue;
                }
                let src_off = gy * self.width as usize * self.bppb + bx as usize * self.bppb;
                blk[row * full_row..row * full_row + row_bytes]
                    .copy_from_slice(&raw_pixels[src_off..src_off + row_bytes]);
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

        // Prepend frame flags byte for delta.
        let mut framed = Vec::with_capacity(1 + inner.len());
        framed.push(DELTA_MARKER);
        framed.extend_from_slice(&inner);
        Ok(framed)
    }

    /// Compute the best motion vector + emission decision for the block
    /// at `(bx, by)`. Pure-function over `prev_frame` and `current`.
    /// Returns one of three branch tags so `encode_delta` can pick the
    /// right emission path without recomputing SAD.
    ///
    /// Optimized by Bolt: Since motion vectors are ONLY used if we can find an
    /// EXACT match (SAD == 0), we can completely skip the expensive Sum of Absolute
    /// Differences (SAD) arithmetic. Instead, we perform fast slice/row comparisons
    /// and early-abort individual candidates on the first mismatching byte. We also
    /// early-abort the entire candidate search the moment we find a valid offset with
    /// a 100% exact match.
    #[allow(clippy::needless_range_loop)]
    fn best_motion_vector(&self, current: &[u8], bx: u16, by: u16) -> BestMotionDecision {
        let width_bytes = self.width as usize * self.bppb;
        let bx_bytes = bx as usize * self.bppb;
        let mut len = self.bw as usize;
        if bx as usize + len > self.width as usize {
            len = self.width as usize - bx as usize;
        }
        let len_bytes = len * self.bppb;
        let cur_base = by as usize * width_bytes + bx_bytes;
        let bh = self.bh as usize;
        let height = self.height as usize;

        // Optimized by Bolt: Pre-slice the rows of the current block
        // to avoid slicing the current buffer repeatedly inside the loops.
        // We use a stack array here because bh is always <= 8 (8 for pal8, 4 for others).
        // To prevent release-mode panics if custom/malformed block dimensions exceed support,
        // we add a strict bounds check with a safe early-return fallback.
        if bh > 64 {
            return BestMotionDecision {
                dx: 0,
                dy: 0,
                skip: false,
                use_mv: false,
            };
        }
        let mut cur_rows = [&[] as &[u8]; 64];
        let mut num_rows = 0;
        for row in 0..bh {
            if by as usize + row >= height {
                break;
            }
            let cur_off = cur_base + row * width_bytes;
            cur_rows[row] = &current[cur_off..cur_off + len_bytes];
            num_rows += 1;
        }

        // ── 1) Check current vs prev_frame block at offset (0,0).
        // If the same-location block matches exactly, we can early-return OP_SKIP.
        let mut zero_offset_matches = true;
        for row in 0..num_rows {
            let cur_off = cur_base + row * width_bytes;
            if cur_rows[row] != &self.prev_frame[cur_off..cur_off + len_bytes] {
                zero_offset_matches = false;
                break;
            }
        }

        if zero_offset_matches {
            return BestMotionDecision {
                dx: 0,
                dy: 0,
                skip: true,
                use_mv: false,
            };
        }

        // ── 2) Search for a displacement with an EXACT match (SAD == 0).
        // Since we only use the motion vector if SAD == 0 (to preserve exact lossless decoding),
        // we can stop scanning as soon as we find the first displacement that is 100% identical,
        // and we can also early-abort any candidate check at the first row with mismatching bytes.
        //
        // Optimized by Bolt: Hoist the y-coordinate bounds check and the row offset base
        // calculation (dy loop-invariants) outside of the inner dx loop to avoid redundant operations.
        let r = SEARCH_WINDOW_RADIUS as i32;
        let w = self.width as i32;
        let h = self.height as i32;
        let bw_i32 = self.bw as i32;
        let bh_i32 = self.bh as i32;

        for dy in -r..=r {
            let by_src = by as i32 + dy;
            if by_src < 0 || by_src + bh_i32 > h {
                continue; // source row out of bounds
            }
            let row_offset_base = by_src as usize * width_bytes;

            for dx in -r..=r {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let bx_src = bx as i32 + dx;
                if bx_src < 0 || bx_src + bw_i32 > w {
                    continue; // source column out of bounds
                }

                // Verify if the displaced block is byte-exact identical to the current block.
                let mut candidate_matches = true;
                let prv_base = row_offset_base + (bx_src as usize * self.bppb);

                for row in 0..num_rows {
                    let prv = prv_base + row * width_bytes;
                    if cur_rows[row] != &self.prev_frame[prv..prv + len_bytes] {
                        candidate_matches = false;
                        break;
                    }
                }

                if candidate_matches {
                    return BestMotionDecision {
                        dx: dx as i16,
                        dy: dy as i16,
                        skip: false,
                        use_mv: true,
                    };
                }
            }
        }

        // ── 3) No exact matching block found. MV cannot be used (we do not allow lossy drift).
        BestMotionDecision {
            dx: 0,
            dy: 0,
            skip: false,
            use_mv: false,
        }
    }
}

struct BestMotionDecision {
    dx: i16,
    dy: i16,
    skip: bool,
    use_mv: bool,
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::ZmbzDecoder;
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
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunk = enc.encode_keyframe(&pixels, None).unwrap();
        assert!(enc.have_keyframe());

        let mut dec = ZmbzDecoder::new(w, h, 16);
        let decoded = dec.decode(&chunk, CompressionType::Zlib).unwrap();
        assert_eq!(decoded.pixels, expected_rgba(w, h, 0xF800));
    }

    #[test]
    fn encode_keyframe_then_delta_nochange_emits_skip_bytes() {
        let w: u16 = 8;
        let h: u16 = 8;
        let pixels = solid_rgb565(w, h, 0x07E0); // pure green.
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&pixels, None).unwrap();
        let delta = enc.encode_delta(&pixels).unwrap();

        // Decode: should still be green (delta-applied prev_frame unchanged).
        // The decoder's `have_keyframe` flag is independent of the
        // encoder's, so a fresh `ZmbzDecoder` must consume the keyframe
        // chunk before it can decode the delta — otherwise it returns
        // NoKeyframeYet.
        let mut dec = ZmbzDecoder::new(w, h, 16);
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

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let delta = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 16);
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

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunks: Vec<Vec<u8>> = vec![
            enc.encode_keyframe(&f0, None).unwrap(),
            enc.encode_delta(&f1).unwrap(),
            enc.encode_delta(&f2).unwrap(),
            enc.encode_keyframe(&f3, None).unwrap(),
        ];

        // Sequential decoding should match.
        let mut dec = ZmbzDecoder::new(w, h, 16);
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

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Pal8, CompressionType::Zlib);
        let chunk = enc.encode_keyframe(&pixels, Some(&palette)).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 8);
        let frame = dec.decode(&chunk, CompressionType::Zlib).unwrap();
        // First pixel → palette[0] = red.
        assert_eq!(&frame.pixels[0..4], &[255, 0, 0, 255]);
        // Second pixel → palette[1] = green.
        assert_eq!(&frame.pixels[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn encode_three_bbps_use_correct_block_dims() {
        // 8 bpp encoders should report bw=8, bh=8.
        let enc8 = ZmbzEncoder::new(16, 16, PixelFormat::Pal8, CompressionType::Zlib);
        assert_eq!((enc8.bw, enc8.bh), (8, 8));
        // 15, 16, 32 bpp encoders report bw=4, bh=4.
        let enc15 = ZmbzEncoder::new(16, 16, PixelFormat::Rgb555, CompressionType::Zlib);
        assert_eq!((enc15.bw, enc15.bh), (4, 4));
        let enc16 = ZmbzEncoder::new(16, 16, PixelFormat::Rgb565, CompressionType::Zlib);
        assert_eq!((enc16.bw, enc16.bh), (4, 4));
        let enc32 = ZmbzEncoder::new(16, 16, PixelFormat::Xrgb8888, CompressionType::Zlib);
        assert_eq!((enc32.bw, enc32.bh), (4, 4));
    }

    #[test]
    fn encode_delta_before_keyframe_errors_with_no_keyframe_yet() {
        let mut enc = ZmbzEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
        let pixels = vec![0u8; 8 * 8 * 2];
        assert!(matches!(
            enc.encode_delta(&pixels),
            Err(ZmbzError::NoKeyframeYet)
        ));
    }

    /// A GOP goes through the target-level compressor exactly once —
    /// no per-frame compress (→ decompress → recompress), and the keyframe's
    /// PNG-Sub trial runs at the fast trial level, not the target level.
    #[test]
    fn gop_is_compressed_once_at_the_target_level() {
        for pf in [
            PixelFormat::Pal8,
            PixelFormat::Xrgb8888,
            PixelFormat::Rgb565,
        ] {
            let (w, h) = (32u16, 32u16);
            let n = w as usize * h as usize * pf.bpp_bytes();
            let f0: Vec<u8> = (0..n).map(|i| (i * 7 % 251) as u8).collect();
            let mut f1 = f0.clone();
            f1[..64].fill(0xAA);
            let palette = [0x11u8; 768];
            let mut enc = ZmbzEncoder::new(w, h, pf, CompressionType::Zstd);
            let gop = enc
                .encode_gop_atomic_video(&[&f0, &f1, &f1], Some(&palette))
                .unwrap();
            assert_eq!(
                enc.compressed_input_bytes, gop.gop_video_uncompressed as usize,
                "{pf:?}: target-level compressor saw more than the GOP stream once"
            );
        }
    }

    // ── Empty raw_frames edge case ───────────────────────────────
    //
    // An empty frames slice passed to encode_gop_atomic_video must return
    // a clean ZmbzError::EmptyFrame — NOT panic on `raw_frames[0]` or any
    // other index-out-of-bounds path inside the encoder.

    #[test]
    fn encode_gop_atomic_video_empty_frames_errors_not_panics() {
        let mut enc = ZmbzEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
        let result = enc.encode_gop_atomic_video(&[], None);
        assert!(matches!(result, Err(ZmbzError::EmptyFrame)));
    }

    #[test]
    fn encode_gop_atomic_video_empty_frames_with_palette_errors_not_panics() {
        // pal8 path: the empty check fires before the palette is even
        // inspected, so passing None for palette is fine — the error
        // must still be EmptyFrame, not a palette-related error.
        let mut enc = ZmbzEncoder::new(8, 8, PixelFormat::Pal8, CompressionType::Zlib);
        let result = enc.encode_gop_atomic_video(&[], None);
        assert!(matches!(result, Err(ZmbzError::EmptyFrame)));
    }

    #[test]
    fn encode_wrong_pixels_length_errors_truncated() {
        let mut enc = ZmbzEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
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
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let chunk_kf = enc.encode_keyframe(&pixels_xrgb, None).unwrap();
        let delta_chunk = enc.encode_delta(&pixels_xrgb).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 32);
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

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb555, CompressionType::Zlib);
        let chunk_kf = enc.encode_keyframe(&pixels, None).unwrap();
        let chunk_dt = enc.encode_delta(&one_diff).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 15);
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
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let delta = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 16);
        // See encode_keyframe_then_delta_nochange_emits_skip_bytes for
        // why the decoder must consume the keyframe before the delta.
        dec.decode(&kf, CompressionType::Zlib).unwrap();
        let f1_decoded = dec.decode(&delta, CompressionType::Zlib).unwrap();
        let exp = raw_to_rgba(&f1, 16, &[0u8; 768]);
        assert_eq!(f1_decoded.pixels, exp);
    }

    #[test]
    fn rgb888_keyframe_then_delta_round_trips() {
        let (w, h) = (16u16, 16u16);
        let bppb = 3usize;
        let n = w as usize * h as usize * bppb;

        // Frame 0: deterministic gradient. Frame 1: same but +1 on every byte.
        let f0: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        let f1: Vec<u8> = f0.iter().map(|b| b.wrapping_add(1)).collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb888, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let df = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 24);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();
        let d1 = dec.decode(&df, CompressionType::Zlib).unwrap();
        assert_eq!(
            d0.pixels,
            raw_to_rgba(&f0, 24, &[0u8; 768]),
            "keyframe must round-trip pixel-exact"
        );
        assert_eq!(
            d1.pixels,
            raw_to_rgba(&f1, 24, &[0u8; 768]),
            "delta must round-trip pixel-exact"
        );
    }

    #[test]
    fn non_block_aligned_width_round_trips_without_panic() {
        // 10-wide × 4-tall frame, 8bpp (bw=8). The right-edge block clips
        // to 2 columns. This used to panic before right-edge clipping.
        let w: u16 = 10;
        let h: u16 = 4;
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 0, 0]); // index 0 → red
        palette[3..6].copy_from_slice(&[0, 255, 0]); // index 1 → green

        // f0: all index 0 (red). f1: all index 1 (green).
        let f0: Vec<u8> = vec![0u8; w as usize * h as usize];
        let f1: Vec<u8> = vec![1u8; w as usize * h as usize];

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Pal8, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, Some(&palette)).unwrap();
        let delta = enc.encode_delta(&f1).unwrap();

        let mut dec = ZmbzDecoder::new(w, h, 8);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();
        let d1 = dec.decode(&delta, CompressionType::Zlib).unwrap();

        // Verify: frame 0 should be all red, frame 1 all green.
        let expected_red = raw_to_rgba(&f0, 8, &palette);
        let expected_green = raw_to_rgba(&f1, 8, &palette);
        assert_eq!(d0.pixels, expected_red, "keyframe must be all red");
        assert_eq!(d1.pixels, expected_green, "delta must be all green");
    }

    // ── FH.6: sub-filter MUST be applied to every plane, not just R ─
    //
    // These tests use a smoothly-monotonic pixel byte sequence so
    // `chunk_sub` is unambiguously the smaller of the two candidates the
    // encoder trials — without this, the existing
    // `rgb888_planar_keyframe_round_trips_pixel_exact` test happens to
    // land on the no-sub branch for its `% 251` data, leaving the
    // sub-on-multiplane bug unobserved. With a strict-gradient input,
    // byte[i] − byte[i−1] = 1 for every plane, sub compresses far
    // smaller than no-sub, so the encoder *must* emit the
    // SUB_FILTER_FLAG chunk — and the round-trip must come back
    // pixel-exact across all three planes.

    #[test]
    fn rgb888_sub_filter_round_trips_pixel_exact() {
        // 32×32 RGB888 with a strict-gradient (byte[i] mod 256). Per
        // plane every adjacent diff is exactly 1 (mod 256), so the
        // sub-filtered payload compresses to a tiny constant, far
        // smaller than the no-sub variant — guaranteeing the encoder
        // emits chunk_sub and the SUB_FILTER_FLAG bit is set.
        let (w, h) = (32u16, 32u16);
        let bppb = 3usize;
        let n = w as usize * h as usize * bppb;
        let f0: Vec<u8> = (0..n).map(|i| (i & 0xFF) as u8).collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb888, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let mut dec = ZmbzDecoder::new(w, h, 24);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&f0, 24, &[0u8; 768]);
        assert_eq!(
            d0.pixels, expected,
            "RGB888 sub-filtered keyframe must round-trip pixel-exact (forces sub on every plane)"
        );
    }

    #[test]
    fn xrgb8888_sub_filter_round_trips_pixel_exact() {
        // Same strict-gradient input for XRGB8888; forces sub-emission
        // and ensures the encoder sub-filters all three planes (the
        // previous implementation only sub-filtered the first plane,
        // garbling G and B on every decoded keyframe).
        let (w, h) = (32u16, 32u16);
        let pixels_xrgb: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|i| {
                let g = (i & 0xFF) as u8;
                [g, g.wrapping_add(1), g.wrapping_add(2), 0x00]
            })
            .collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&pixels_xrgb, None).unwrap();
        let mut dec = ZmbzDecoder::new(w, h, 32);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&pixels_xrgb, 32, &[0u8; 768]);
        assert_eq!(
            d0.pixels, expected,
            "XRGB8888 sub-filtered keyframe must round-trip pixel-exact (forces sub on every plane)"
        );
    }

    // ── SUB trial: the emitted flag follows the smaller body ─────────────
    //
    // `keyframe_body` builds both candidates (plain and PNG-Sub filtered) and
    // `smaller_after_trial` keeps whichever compresses smaller at
    // `SUB_TRIAL_ZSTD_LEVEL`; a tie keeps the plain body. The round-trip tests
    // above force the sub branch but never pin those rules, so a regression
    // that always kept (or always dropped) the filter would still pass them.

    /// The trial's contract in one call: smallest compressed body wins, and
    /// the winner is returned verbatim — including the flag the caller set.
    #[test]
    fn sub_trial_keeps_the_plain_body_when_it_compresses_smaller() {
        let mut enc = ZmbzEncoder::new(16, 16, PixelFormat::Rgb888, CompressionType::Zstd);
        // Plain: one constant byte, a few bytes compressed. Sub: incompressible
        // noise, flagged as the sub candidate.
        let plain = vec![0u8; 16 * 16 * 3];
        let mut sub = vec![0u8; plain.len()];
        let mut x: u32 = 0x1234_5678;
        for b in sub.iter_mut() {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = (x >> 24) as u8;
        }
        sub[0] |= SUB_FILTER_FLAG;

        let chosen = enc.smaller_after_trial(plain.clone(), sub).unwrap();
        assert_eq!(
            chosen, plain,
            "a sub body that compresses larger must be discarded, not emitted"
        );
        assert_eq!(
            chosen[0] & SUB_FILTER_FLAG,
            0,
            "the chosen plain body carries no SUB_FILTER_FLAG"
        );
    }

    #[test]
    fn sub_trial_takes_the_sub_body_when_it_compresses_smaller() {
        let mut enc = ZmbzEncoder::new(16, 16, PixelFormat::Rgb888, CompressionType::Zstd);
        // Mirror image: incompressible plain, constant sub body.
        let mut plain = vec![0u8; 16 * 16 * 3];
        let mut x: u32 = 0x9E37_79B9;
        for b in plain.iter_mut() {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = (x >> 24) as u8;
        }
        let mut sub = vec![0u8; plain.len()];
        sub[0] |= SUB_FILTER_FLAG;

        let chosen = enc.smaller_after_trial(plain, sub.clone()).unwrap();
        assert_eq!(
            chosen, sub,
            "the sub body must be emitted when it compresses smaller"
        );
        assert_eq!(
            chosen[0] & SUB_FILTER_FLAG,
            SUB_FILTER_FLAG,
            "the emitted sub body is flagged"
        );
    }

    /// Both bodies compress identically (two constant runs, different bytes),
    /// so the trial must keep the plain one and leave the flag clear.
    #[test]
    fn sub_trial_keeps_the_plain_body_on_a_tie() {
        let mut enc = ZmbzEncoder::new(16, 16, PixelFormat::Rgb888, CompressionType::Zstd);
        let plain = vec![0x77u8; 16 * 16 * 3];
        let mut sub = vec![0x99u8; plain.len()];
        sub[0] |= SUB_FILTER_FLAG;
        assert_eq!(
            zstd::bulk::compress(&plain, SUB_TRIAL_ZSTD_LEVEL)
                .unwrap()
                .len(),
            zstd::bulk::compress(&sub, SUB_TRIAL_ZSTD_LEVEL)
                .unwrap()
                .len(),
            "the tie this test needs: identical trial sizes"
        );

        let chosen = enc.smaller_after_trial(plain.clone(), sub).unwrap();
        assert_eq!(chosen, plain, "a tie keeps the plain body");
    }

    /// End to end: a strict-gradient RGB888 keyframe compresses smaller
    /// sub-filtered, so `encode_keyframe` must emit the flagged body.
    #[test]
    fn gradient_keyframe_is_emitted_sub_filtered() {
        let (w, h) = (32u16, 32u16);
        let n = w as usize * h as usize * 3;
        let f0: Vec<u8> = (0..n).map(|i| (i & 0xFF) as u8).collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb888, CompressionType::Zstd);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let body = zstd::stream::decode_all(&kf[..]).unwrap();
        assert_eq!(
            body[0] & SUB_FILTER_FLAG,
            SUB_FILTER_FLAG,
            "a constant-diff plane compresses smallest sub-filtered, so the flag must be set"
        );
    }

    // ── FH.6: planar + sub keyframe round-trip tests ────────────────────

    #[test]
    fn rgb888_planar_keyframe_round_trips_pixel_exact() {
        // RGB888 now stores keyframes planar (R,G,B planes). Round-trip
        // through encoder → decoder must yield pixel-exact RGBA.
        let (w, h) = (16u16, 16u16);
        let bppb = 3usize;
        let n = w as usize * h as usize * bppb;
        let f0: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb888, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).unwrap();
        let mut dec = ZmbzDecoder::new(w, h, 24);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&f0, 24, &[0u8; 768]);
        assert_eq!(
            d0.pixels, expected,
            "RGB888 planar keyframe must round-trip pixel-exact"
        );
    }

    #[test]
    fn xrgb8888_planar_keyframe_round_trips_pixel_exact() {
        // XRGB8888: planar body is 3×n (X channel dropped). Round-trip
        // must yield pixel-exact RGBA with X re-filled as 0.
        let w: u16 = 8;
        let h: u16 = 8;
        let pixels_xrgb: Vec<u8> = (0..w as usize * h as usize)
            .flat_map(|i| {
                let g = (i * 7) as u8;
                [g, g.wrapping_mul(2), g.wrapping_mul(3), 0x00]
            })
            .collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&pixels_xrgb, None).unwrap();
        let mut dec = ZmbzDecoder::new(w, h, 32);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&pixels_xrgb, 32, &[0u8; 768]);
        assert_eq!(
            d0.pixels, expected,
            "XRGB8888 planar keyframe must round-trip pixel-exact"
        );
    }

    #[test]
    fn pal8_keyframe_sub_filter_round_trips() {
        // pal8 with a smooth gradient: sub filter should compress well.
        // Round-trip must still produce pixel-exact RGBA.
        let w: u16 = 16;
        let h: u16 = 16;
        let mut palette = [0u8; 768];
        // Build a simple grayscale palette: 256 shades from dark to light.
        for i in 0u8..=255 {
            let o = i as usize * 3;
            palette[o] = i;
            palette[o + 1] = i;
            palette[o + 2] = i;
        }
        // Horizontal gradient: each row goes 0..15, wrapping.
        let pixels: Vec<u8> = (0..w as usize * h as usize)
            .map(|i| (i % 256) as u8)
            .collect();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Pal8, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&pixels, Some(&palette)).unwrap();
        let mut dec = ZmbzDecoder::new(w, h, 8);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();

        let expected = raw_to_rgba(&pixels, 8, &palette);
        assert_eq!(
            d0.pixels, expected,
            "pal8 sub-filtered keyframe must round-trip pixel-exact"
        );
    }

    #[test]
    fn sort_palette_by_luma_preserves_pixel_colors() {
        // Build a palette with out-of-order luma: entry 0 = bright (255,255,255),
        // entry 1 = dark (0,0,0). After sorting by luma, the dark entry should
        // move to index 0 and bright to index 1. The remapped indices must
        // produce the same decoded colors.
        let mut palette = [0u8; 768];
        palette[0..3].copy_from_slice(&[255, 255, 255]); // index 0 = white (high luma)
        palette[3..6].copy_from_slice(&[0, 0, 0]); // index 1 = black (low luma)

        let indices = vec![0u8, 1, 0, 1];

        let (sorted_palette, remapped) = sort_palette_by_luma(&palette, &indices)
            .expect("non-empty indices must produce result");

        // After luma sort: black (lowest luma among all 256 entries) moves
        // to index 0. White (highest luma) ends up at the last index (255).
        assert_eq!(
            &sorted_palette[0..3],
            &[0, 0, 0],
            "darkest entry must move to index 0"
        );
        assert_eq!(
            &sorted_palette[255 * 3..255 * 3 + 3],
            &[255, 255, 255],
            "brightest entry must move to last index"
        );

        // Remapped indices: white (was 0, now 255) → [0→255, 1→0, 0→255, 1→0] = [255, 0, 255, 0].
        assert_eq!(remapped, vec![255, 0, 255, 0]);

        // Round-trip: decoding the remapped indices with the sorted palette
        // must produce the same RGBA as the original indices + palette.
        let original_rgba = raw_to_rgba(&indices, 8, &palette);
        let remapped_rgba = raw_to_rgba(&remapped, 8, &sorted_palette);
        assert_eq!(
            original_rgba, remapped_rgba,
            "palette relabelling must be lossless"
        );
    }

    #[test]
    fn sort_palette_by_luma_empty_indices_returns_none() {
        let palette = [0u8; 768];
        assert!(sort_palette_by_luma(&palette, &[]).is_none());
    }

    // ── Non-standard resolution round-trip tests ───────────────────────

    /// Build a deterministic pixel payload at 16bpp: each pixel gets a
    /// unique colour derived from its (x, y) position so we can verify
    /// pixel-exact round-trips at arbitrary resolutions.
    fn gradient_rgb565(w: u16, h: u16) -> Vec<u8> {
        let n = w as usize * h as usize;
        let mut raw = Vec::with_capacity(n * 2);
        for i in 0..n {
            let x = (i % w as usize) as u16;
            let y = (i / w as usize) as u16;
            // RGB565: pack (x & 0x1F, y & 0x3F, (x^y) & 0x1F) so every pixel is unique.
            let r = x & 0x1F;
            let g = y & 0x3F;
            let b = (x ^ y) & 0x1F;
            let px: u16 = (r << 11) | (g << 5) | b;
            raw.extend_from_slice(&px.to_le_bytes());
        }
        raw
    }

    /// Shift every pixel by +1 (wrapping) to create a delta frame.
    fn mutate_rgb565(pixels: &[u8]) -> Vec<u8> {
        let mut out = pixels.to_vec();
        for pair in out.chunks_exact_mut(2) {
            let px = u16::from_le_bytes([pair[0], pair[1]]);
            let new_px = px.wrapping_add(0x0821); // add 1 to each channel
            pair.copy_from_slice(&new_px.to_le_bytes());
        }
        out
    }

    fn round_trip_resolution(w: u16, h: u16, label: &str) {
        let f0 = gradient_rgb565(w, h);
        let f1 = mutate_rgb565(&f0);

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let kf = enc.encode_keyframe(&f0, None).expect("keyframe encode");
        let delta = enc.encode_delta(&f1).expect("delta encode");

        let mut dec = ZmbzDecoder::new(w, h, 16);
        let d0 = dec.decode(&kf, CompressionType::Zlib).unwrap();
        let d1 = dec.decode(&delta, CompressionType::Zlib).unwrap();

        let expected_f0 = raw_to_rgba(&f0, 16, &[0u8; 768]);
        let expected_f1 = raw_to_rgba(&f1, 16, &[0u8; 768]);
        assert_eq!(
            d0.pixels.len(),
            expected_f0.len(),
            "{label}: keyframe RGBA length matches {w}×{h}×4"
        );
        assert_eq!(
            d0.pixels, expected_f0,
            "{label}: keyframe round-trips pixel-exact at {w}×{h}"
        );
        assert_eq!(
            d1.pixels, expected_f1,
            "{label}: delta round-trips pixel-exact at {w}×{h}"
        );
    }

    #[test]
    fn round_trip_320x200_rgb565() {
        round_trip_resolution(320, 200, "320×200");
    }

    #[test]
    fn round_trip_320x240_rgb565() {
        round_trip_resolution(320, 240, "320×240");
    }

    #[test]
    fn round_trip_384x272_rgb565() {
        round_trip_resolution(384, 272, "384×272");
    }

    // ── SKIP-frame tests ────────────────────────────────────────

    #[test]
    fn encode_skip_frame_gop_atomic_round_trips_byte_identical() {
        // A 2-frame GOP-atomic encode where frame[1] is byte-exact
        // identical to frame[0]: the encoder must emit the inner
        // `[INNER_FLAG_SKIP_FRAME]` chunk for frame[1]. The GOP body
        // keeps the lead-in keyframe bit clear once we've moved past
        // the keyframe (the SKIP chunk is INSIDE the existing GOP
        // body — it doesn't reopen a keyframe slot).
        // Round-trip via `decode_gop_atomic` recovers the same RGBA
        // for both frames.
        let w: u16 = 16;
        let h: u16 = 16;
        let mut pixels: Vec<u8> = Vec::with_capacity(w as usize * h as usize * 2);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let color = ((x & 0x1F) << 11) | ((y & 0x3F) << 5) | ((x ^ y) & 0x1F);
                pixels.extend_from_slice(&(color as u16).to_le_bytes());
            }
        }
        let same = pixels.clone();

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let stream = enc
            .encode_gop_atomic_video(&[&pixels, &same], None)
            .expect("GOP atomic encode with skip-frame tail");

        // The compressed skip-frame tail adds tiny wire bytes on top
        // of the keyframe body. The exact counts vary, but a
        // byte-identical second frame should keep the GOP MUCH
        // smaller than a fully-different second frame (which would
        // emit per-block opcodes). Cross-check against a "different"
        // control encode below to pin this.
        let mut enc_diff = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let mut pixels_diff = pixels.clone();
        for pair in pixels_diff.chunks_exact_mut(2) {
            let px = u16::from_le_bytes([pair[0], pair[1]]).wrapping_add(0x0421);
            pair.copy_from_slice(&px.to_le_bytes());
        }
        let diff_stream = enc_diff
            .encode_gop_atomic_video(&[&pixels, &pixels_diff], None)
            .expect("GOP atomic encode with full delta");

        assert!(
            stream.gop_video_compressed < diff_stream.gop_video_compressed,
            "SKIP-frame GOP should be smaller than a full-delta GOP: {} < {}",
            stream.gop_video_compressed,
            diff_stream.gop_video_compressed
        );

        // Round-trip via decode_gop_atomic; both frames must come
        // back pixel-exact.
        let mut dec = ZmbzDecoder::new(w, h, 16);
        let frames = dec
            .decode_gop_atomic(
                &stream.gop_video_payload,
                CompressionType::Zlib,
                stream.gop_video_uncompressed,
                stream.keyframe_decompressed,
                1, // n_minus_one: one skip-frame delta
            )
            .expect("GOP atomic decode");

        let expected_rgba = raw_to_rgba(&pixels, 16, &[0u8; 768]);
        assert_eq!(frames.len(), 2, "keyframe + 1 skip-frame delta = 2 frames");
        assert_eq!(frames[0].pixels, expected_rgba, "keyframe RGBA");
        assert_eq!(
            frames[1].pixels, expected_rgba,
            "skip-frame RGBA reused as-is"
        );
    }

    #[test]
    fn encode_skip_frame_after_real_delta_round_trips_byte_identical() {
        // A 3-frame GOP-atomic encode: kf → real delta → skip-frame.
        // Verifies the byte-equality skip-frame check fires AFTER a
        // regular delta (where encoder prev_frame was block-updated
        // to match frame[1]) and BEFORE the cursor-walk would
        // exhaust the GOP body.
        let w: u16 = 8;
        let h: u16 = 8;
        let mut f0: Vec<u8> = Vec::with_capacity(w as usize * h as usize * 2);
        for _ in 0..w as usize * h as usize {
            f0.extend_from_slice(&0xF800u16.to_le_bytes()); // red
        }
        let mut f1 = f0.clone();
        // Flip 2 pixels to green so the encoder emits a real delta
        // (NOT a skip-frame).
        f1[0..2].copy_from_slice(&0x07E0u16.to_le_bytes());
        f1[2..4].copy_from_slice(&0x07E0u16.to_le_bytes());
        let f2 = f1.clone(); // identical to f1 → triggers SKIP-frame.

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let stream = enc
            .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
            .expect("GOP atomic encode");

        let mut dec = ZmbzDecoder::new(w, h, 16);
        let frames = dec
            .decode_gop_atomic(
                &stream.gop_video_payload,
                CompressionType::Zlib,
                stream.gop_video_uncompressed,
                stream.keyframe_decompressed,
                2, // kf + 2 deltas (one real, one skip-frame)
            )
            .expect("GOP atomic decode");

        assert_eq!(frames.len(), 3);
        let rgba_f0 = raw_to_rgba(&f0, 16, &[0u8; 768]);
        let rgba_f1 = raw_to_rgba(&f1, 16, &[0u8; 768]);
        assert_eq!(frames[0].pixels, rgba_f0, "frame 0 (keyframe) RGBA");
        assert_eq!(frames[1].pixels, rgba_f1, "frame 1 (real delta) RGBA");
        assert_eq!(
            frames[2].pixels, rgba_f1,
            "frame 2 (skip-frame) RGBA reused"
        );
    }

    #[test]
    #[ignore]
    #[allow(clippy::needless_range_loop)]
    fn benchmark_encode_delta() {
        let w = 320u16;
        let h = 240u16;
        let f0 = gradient_rgb565(w, h);
        let mut frames = vec![f0.clone()];
        for i in 1..50 {
            let mut f = frames[i - 1].clone();
            // Mutate a few blocks to force delta search.
            // Offset some parts of the frame to simulate displacement.
            for y in (20..100).step_by(2) {
                for x in 40..120 {
                    let off_src = (y * w as usize + x) * 2;
                    let off_dst = ((y + 2) * w as usize + x + 2) * 2;
                    if off_dst + 2 <= f.len() {
                        f[off_dst..off_dst + 2]
                            .copy_from_slice(&frames[i - 1][off_src..off_src + 2]);
                    }
                }
            }
            frames.push(f);
        }

        println!("\n--- encode_delta Micro-benchmark (320x240, 50 frames) ---");
        let start = std::time::Instant::now();
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let _kf = enc.encode_keyframe(&frames[0], None).unwrap();
        for i in 1..50 {
            let _delta = enc.encode_delta(&frames[i]).unwrap();
        }
        let duration = start.elapsed();
        println!("Elapsed for 50 frames: {:?}", duration);
        println!("---------------------------------------------------------");
    }
}
