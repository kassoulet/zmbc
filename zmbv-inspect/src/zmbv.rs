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
                write!(f, "truncated frame: expected at least {expected} bytes, got {got}")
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
            let pixel_bytes = self.width as usize * self.height as usize * bytes_per_pixel(self.bpp);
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
        let has_palette = (is_keyframe || has_deltapal) && self.bpp == 8;
        let mut offset = 0usize;
        if has_palette {
            let end = offset + 768;
            if data.len() < end {
                return Err(Error::Truncated { expected: end, got: data.len() });
            }
            self.palette.copy_from_slice(&data[offset..end]);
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
        let bx = (self.width + self.bw - 1) / self.bw;
        let by = (self.height + self.bh - 1) / self.bh;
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

        let mut y = 0u16;
        while y < self.height {
            let bh2 = self.bh.min(self.height - y);
            let mut x = 0u16;
            while x < self.width {
                let bw2 = self.bw.min(self.width - x);

                let v0 = mvec[block_idx * 2] as i8;
                let v1 = mvec[block_idx * 2 + 1] as i8;
                let has_diff = v0 & 1 != 0;
                let dx = v0 >> 1;
                let dy = v1 >> 1;

                copy_motion_block(
                    &self.prev_frame,
                    &mut new_frame,
                    self.width,
                    self.height,
                    x,
                    y,
                    bw2,
                    bh2,
                    dx,
                    dy,
                    bpp_bytes,
                );

                if has_diff {
                    let diff_len = bw2 as usize * bh2 as usize * bpp_bytes;
                    if data.len() < cursor + diff_len {
                        return Err(Error::Truncated {
                            expected: cursor + diff_len,
                            got: data.len(),
                        });
                    }
                    xor_block(
                        &mut new_frame,
                        self.width,
                        x,
                        y,
                        bw2,
                        bh2,
                        &data[cursor..cursor + diff_len],
                        bpp_bytes,
                    );
                    cursor += diff_len;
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

fn copy_motion_block(
    prev: &[u8],
    out: &mut [u8],
    width: u16,
    height: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    dx: i8,
    dy: i8,
    bpp_bytes: usize,
) {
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

fn xor_block(
    frame: &mut [u8],
    width: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    diff: &[u8],
    bpp_bytes: usize,
) {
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
