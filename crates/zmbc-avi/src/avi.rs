//! Minimal RIFF/AVI reader: pulls stream dimensions/fps/codec from `hdrl`,
//! parses audio format info, and streams raw compressed video + audio chunks
//! out of `LIST movi`.
//!
//! Forked from `zmbc-inspect/src/avi.rs` with added audio support.

use byteorder::{LittleEndian, ReadBytesExt};
use std::io::{Read, Seek, SeekFrom};

/// Hard cap on a single AVI chunk payload — rejects malformed/hostile
/// `size` fields before allocating.
const MAX_CHUNK_BYTES: usize = 1 << 30;

/// Cap for `hdrl` / `strl` header sub-chunks (`avih`, `strh`, `strf`). Their
/// real sizes are 56 / 56 / 40 bytes (+ a 1 KiB palette at most); the u32
/// size comes from the file, and allocating it directly let a crafted
/// header request 4 GiB before a single payload byte was read.
const MAX_HEADER_SUBCHUNK_BYTES: u32 = 64 * 1024;

/// Largest frame dimension accepted from `BITMAPINFOHEADER` — the
/// container's own limit (`zmbc_core::MAX_DIMENSION`).
const MAX_DIMENSION: u32 = 8192;

/// Read a header sub-chunk body of `size` bytes, refusing sizes above
/// [`MAX_HEADER_SUBCHUNK_BYTES`].
fn read_header_subchunk<R: Read>(inner: &mut R, size: u32, what: &str) -> Result<Vec<u8>, String> {
    if size > MAX_HEADER_SUBCHUNK_BYTES {
        return Err(format!(
            "AVI: {what} size {size} exceeds {MAX_HEADER_SUBCHUNK_BYTES}-byte header cap (likely malformed)"
        ));
    }
    let mut buf = vec![0u8; size as usize];
    inner
        .read_exact(&mut buf)
        .map_err(|e| format!("AVI: read {what}: {e}"))?;
    Ok(buf)
}

#[derive(Debug, Clone)]
pub struct AviInfo {
    pub width: u16,
    pub height: u16,
    pub fps_num: u32,
    pub fps_den: u32,
    pub codec_fourcc: [u8; 4],
    pub pixel_format_fmt: Option<u8>, // ZMBV fmt byte; None = unknown (defer to stream)
}

#[derive(Debug, Clone)]
pub struct AudioInfo {
    pub channels: u8,
    pub sample_rate: u32,
    pub bits_per_sample: u8,
}

/// Streaming reader positioned at the start of `LIST movi`'s content.
///
/// A capture past the RIFF size limit is split into further `RIFF AVIX`
/// segments (OpenDML), each with its own `LIST movi`; the reader continues
/// into them when the current `movi` runs out, so the chunks it yields are the
/// whole file's, in order. `next_segment_at` is where that scan resumes.
pub struct AviReader<R: Read + Seek> {
    inner: R,
    movi_remaining: u64,
    /// Absolute offset of the top-level chunk just past the current `movi`
    /// (inside its `RIFF` segment). `None` once the file is exhausted.
    next_segment_at: Option<u64>,
}

impl<R: Read + Seek> AviReader<R> {
    /// Parse the RIFF header + `hdrl`, then return a reader positioned to
    /// stream `LIST movi` chunks, together with the parsed stream info
    /// and optional audio format info.
    pub fn open(mut inner: R) -> Result<(Self, AviInfo, Option<AudioInfo>), String> {
        let mut hdr = [0u8; 12];
        inner
            .read_exact(&mut hdr)
            .map_err(|e| format!("not an AVI: read header: {e}"))?;
        if &hdr[0..4] != b"RIFF" {
            return Err(format!(
                "not an AVI: missing RIFF magic, got {:?}",
                &hdr[0..4]
            ));
        }
        if &hdr[8..12] != b"AVI " {
            return Err(format!(
                "not an AVI: missing AVI magic, got {:?}",
                &hdr[8..12]
            ));
        }
        let form_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let form_end = 12u64 + form_size.saturating_sub(4);

        let mut video_info: Option<AviInfo> = None;
        let mut audio_info: Option<AudioInfo> = None;
        let mut microsec_per_frame: u32 = 0;
        let mut absolute: u64 = 12;

        while absolute < form_end {
            let mut tag = [0u8; 4];
            inner
                .read_exact(&mut tag)
                .map_err(|e| format!("AVI: read top-level tag: {e}"))?;
            let size = inner
                .read_u32::<LittleEndian>()
                .map_err(|e| format!("AVI: read top-level size: {e}"))?;
            let padded = size as u64 + (size as u64 & 1);
            absolute += 8 + padded;

            if &tag == b"LIST" {
                let mut list_type = [0u8; 4];
                inner
                    .read_exact(&mut list_type)
                    .map_err(|e| format!("AVI: read list type: {e}"))?;
                let content_len = (size as u64).saturating_sub(4);

                match &list_type {
                    b"hdrl" => {
                        parse_hdrl(
                            &mut inner,
                            content_len,
                            &mut video_info,
                            &mut audio_info,
                            &mut microsec_per_frame,
                        )?;
                    }
                    b"movi" => {
                        let info = video_info
                            .ok_or_else(|| "AVI: 'movi' found before 'hdrl'".to_string())?;
                        // `absolute` already counts this LIST chunk, so it sits
                        // on the chunk just past `movi` — the resume point for
                        // any `RIFF AVIX` segment that follows.
                        return Ok((
                            Self {
                                inner,
                                movi_remaining: content_len,
                                next_segment_at: Some(absolute),
                            },
                            info,
                            audio_info,
                        ));
                    }
                    _ => {
                        inner
                            .seek(SeekFrom::Current(content_len as i64))
                            .map_err(|e| format!("AVI: skip LIST {list_type:?}: {e}"))?;
                    }
                }
                if padded > size as u64 {
                    let mut pad = [0u8; 1];
                    let _ = inner.read_exact(&mut pad);
                }
            } else {
                inner
                    .seek(SeekFrom::Current(padded as i64))
                    .map_err(|e| format!("AVI: skip past {tag:?}: {e}"))?;
            }
        }
        Err("AVI: no 'LIST movi' found".into())
    }

    /// Read the next raw chunk from `movi`. Returns `(fourcc, payload)` for
    /// ANY chunk — video (`00dc`/`00db`), audio (`01wb`/`01bd`), or other.
    /// Returns `None` when all chunks have been consumed.
    /// Continue from the end of the current `LIST movi` into the next one.
    ///
    /// DOSBox writes one `RIFF AVI` with a single `movi`, but ffmpeg — and any
    /// OpenDML writer — splits a capture past 1 GiB into `RIFF AVIX` segments,
    /// each holding another `LIST movi`. Stopping at the first `movi` silently
    /// dropped every later frame: the encoder wrote a file missing a whole
    /// segment, and the browser's audio pre-encode (which walks the entire
    /// file) disagreed with the pass-1 frame count.
    ///
    /// Returns false when no further `movi` exists.
    fn advance_to_next_movi(&mut self) -> Result<bool, String> {
        while let Some(pos) = self.next_segment_at.take() {
            self.inner
                .seek(SeekFrom::Start(pos))
                .map_err(|e| format!("AVI: seek to chunk at {pos}: {e}"))?;
            let mut hdr = [0u8; 12];
            // Clean EOF at a chunk boundary is the normal end of the file.
            if self.inner.read_exact(&mut hdr[..8]).is_err() {
                return Ok(false);
            }
            let tag = [hdr[0], hdr[1], hdr[2], hdr[3]];
            let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
            let padded = size + (size & 1);
            match &tag {
                // Container: its content follows, so step inside rather than
                // skipping over the `movi` this segment holds.
                b"RIFF" => {
                    if self.inner.read_exact(&mut hdr[8..12]).is_err() {
                        return Ok(false);
                    }
                    if &hdr[8..12] != b"AVIX" && &hdr[8..12] != b"AVI " {
                        return Ok(false);
                    }
                    self.next_segment_at = Some(pos + 12);
                }
                b"LIST" => {
                    if self.inner.read_exact(&mut hdr[8..12]).is_err() {
                        return Ok(false);
                    }
                    self.next_segment_at = Some(pos + 8 + padded);
                    if &hdr[8..12] == b"movi" {
                        // Position is already at `movi`'s content.
                        self.movi_remaining = size.saturating_sub(4);
                        return Ok(self.movi_remaining > 0);
                    }
                }
                _ => {
                    self.next_segment_at = Some(pos + 8 + padded);
                }
            }
        }
        Ok(false)
    }

    #[allow(clippy::type_complexity)]
    pub fn next_chunk(&mut self) -> Result<Option<([u8; 4], Vec<u8>)>, String> {
        if self.movi_remaining == 0 && !self.advance_to_next_movi()? {
            return Ok(None);
        }

        let mut tag = [0u8; 4];
        match self.inner.read_exact(&mut tag) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(format!("AVI: read chunk tag: {e}")),
        }
        let size = self
            .inner
            .read_u32::<LittleEndian>()
            .map_err(|e| format!("AVI: read chunk size: {e}"))?;
        if size as usize > MAX_CHUNK_BYTES {
            return Err(format!(
                "AVI: chunk size {size} exceeds {MAX_CHUNK_BYTES}-byte safety cap (likely malformed)"
            ));
        }
        let padded = size as u64 + (size as u64 & 1);

        // The declared size must also fit in the
        // bytes actually remaining in `movi` — a 100-byte file used to be
        // able to force a 1 GiB zeroed allocation here before the read
        // failed. Grow-with-read instead of pre-zeroing the full size.
        if size as u64 > self.movi_remaining {
            return Err(format!(
                "AVI: chunk size {size} exceeds movi bytes remaining ({})",
                self.movi_remaining
            ));
        }
        let mut payload = Vec::with_capacity((size as usize).min(1 << 20));
        if size > 0 {
            (&mut self.inner)
                .take(size as u64)
                .read_to_end(&mut payload)
                .map_err(|e| format!("AVI: read chunk payload ({size} bytes): {e}"))?;
            if payload.len() != size as usize {
                return Err(format!(
                    "AVI: chunk payload truncated (wanted {size}, got {})",
                    payload.len()
                ));
            }
        }
        if padded > size as u64 {
            let mut pad = [0u8; 1];
            let _ = self.inner.read_exact(&mut pad);
        }
        self.movi_remaining = self.movi_remaining.saturating_sub(8 + padded);

        Ok(Some((tag, payload)))
    }

    /// Yield raw compressed video chunk payloads (`00dc`/`00db`) in order,
    /// skipping audio and other chunks transparently.
    #[allow(dead_code)]
    pub fn next_video_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        loop {
            match self.next_chunk()? {
                Some((tag, payload)) if &tag == b"00dc" || &tag == b"00db" => {
                    return Ok(Some(payload));
                }
                Some(_) => continue,
                None => return Ok(None),
            }
        }
    }

    /// Read the next chunk's fourcc + size and skip its payload (and
    /// padding) without buffering it. Used by cheap probe passes that only
    /// need counts/durations — a full `next_chunk` would transiently copy
    /// the whole `movi` payload for no reason.
    pub fn next_chunk_skip(&mut self) -> Result<Option<([u8; 4], u64)>, String> {
        if self.movi_remaining == 0 && !self.advance_to_next_movi()? {
            return Ok(None);
        }

        let mut tag = [0u8; 4];
        match self.inner.read_exact(&mut tag) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(format!("AVI: read chunk tag: {e}")),
        }
        let size = self
            .inner
            .read_u32::<LittleEndian>()
            .map_err(|e| format!("AVI: read chunk size: {e}"))?;
        if size as usize > MAX_CHUNK_BYTES {
            return Err(format!(
                "AVI: chunk size {size} exceeds {MAX_CHUNK_BYTES}-byte safety cap (likely malformed)"
            ));
        }
        let padded = size as u64 + (size as u64 & 1);
        self.inner
            .seek(SeekFrom::Current(padded as i64))
            .map_err(|e| format!("AVI: skip chunk payload: {e}"))?;
        self.movi_remaining = self.movi_remaining.saturating_sub(8 + padded);

        Ok(Some((tag, size as u64)))
    }
}

/// Check if a chunk fourcc is an audio chunk.
#[allow(dead_code)]
pub fn is_audio_chunk(tag: &[u8; 4]) -> bool {
    // Audio chunks have fourcc like "01wb", "01bd", etc.
    // The first two bytes are the stream number, the last two are the type.
    tag[2..4] == *b"wb" || tag[2..4] == *b"bd"
}

fn parse_hdrl<R: Read + Seek>(
    inner: &mut R,
    list_len: u64,
    video_info: &mut Option<AviInfo>,
    audio_info: &mut Option<AudioInfo>,
    microsec_per_frame: &mut u32,
) -> Result<(), String> {
    let mut consumed: u64 = 0;

    while consumed < list_len {
        let mut tag = [0u8; 4];
        inner
            .read_exact(&mut tag)
            .map_err(|e| format!("AVI hdrl: read tag: {e}"))?;
        let size = inner
            .read_u32::<LittleEndian>()
            .map_err(|e| format!("AVI hdrl: read size: {e}"))?;
        let padded = size as u64 + (size as u64 & 1);
        consumed += 8 + padded;

        if &tag == b"avih" {
            let buf = read_header_subchunk(inner, size, "avih")?;
            if buf.len() >= 4 {
                *microsec_per_frame = u32::from_le_bytes(buf[0..4].try_into().unwrap());
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else if &tag == b"LIST" {
            let mut list_type = [0u8; 4];
            inner
                .read_exact(&mut list_type)
                .map_err(|e| format!("AVI hdrl: read list type: {e}"))?;
            let content_len = (size as u64).saturating_sub(4);
            match &list_type {
                b"strl" => {
                    parse_strl(inner, content_len, video_info, audio_info)?;
                }
                _ => {
                    inner
                        .seek(SeekFrom::Current(content_len as i64))
                        .map_err(|e| format!("AVI: skip hdrl LIST {list_type:?}: {e}"))?;
                }
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else {
            inner
                .seek(SeekFrom::Current(padded as i64))
                .map_err(|e| format!("AVI hdrl: skip {tag:?}: {e}"))?;
        }
    }

    // Apply microsec_per_frame as fallback fps if not provided in strh.
    if let Some(ref mut info) = video_info {
        if info.fps_num == 0 || info.fps_den == 0 {
            if *microsec_per_frame > 0 {
                info.fps_num = 1_000_000;
                info.fps_den = *microsec_per_frame;
            } else {
                info.fps_num = 60;
                info.fps_den = 1;
            }
        }
    }
    Ok(())
}

fn parse_strl<R: Read + Seek>(
    inner: &mut R,
    list_len: u64,
    video_info: &mut Option<AviInfo>,
    audio_info: &mut Option<AudioInfo>,
) -> Result<(), String> {
    let mut consumed: u64 = 0;
    let mut fcc_type = [0u8; 4];
    let mut fcc_handler = [0u8; 4];
    let mut dw_rate: u32 = 0;
    let mut dw_scale: u32 = 1;
    let mut have_strh = false;
    let mut is_video = false;

    while consumed < list_len {
        let mut tag = [0u8; 4];
        inner
            .read_exact(&mut tag)
            .map_err(|e| format!("AVI strl: read tag: {e}"))?;
        let size = inner
            .read_u32::<LittleEndian>()
            .map_err(|e| format!("AVI strl: read size: {e}"))?;
        let padded = size as u64 + (size as u64 & 1);
        consumed += 8 + padded;

        if &tag == b"strh" {
            let buf = read_header_subchunk(inner, size, "strh")?;
            if buf.len() >= 28 {
                fcc_type.copy_from_slice(&buf[0..4]);
                fcc_handler.copy_from_slice(&buf[4..8]);
                dw_scale = u32::from_le_bytes(buf[20..24].try_into().unwrap()).max(1);
                dw_rate = u32::from_le_bytes(buf[24..28].try_into().unwrap());
                have_strh = true;
                is_video = &fcc_type == b"vids";
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else if &tag == b"strf" {
            let buf = read_header_subchunk(inner, size, "strf")?;
            if is_video && buf.len() >= 20 {
                // BITMAPINFOHEADER for video
                // biWidth is signed and biHeight negative for top-down
                // bitmaps; `as u16` used to truncate either silently
                // (70000 → 4464), so reject out-of-range values instead.
                let raw_w = i32::from_le_bytes(buf[4..8].try_into().unwrap());
                let raw_h = i32::from_le_bytes(buf[8..12].try_into().unwrap()).unsigned_abs();
                if raw_w <= 0 || raw_w as u32 > MAX_DIMENSION || raw_h == 0 || raw_h > MAX_DIMENSION
                {
                    return Err(format!(
                        "AVI: frame size {raw_w}×{raw_h} outside 1..={MAX_DIMENSION}"
                    ));
                }
                let width = raw_w as u16;
                let height = raw_h as u16;
                let mut compression = [0u8; 4];
                compression.copy_from_slice(&buf[16..20]);

                // Detect pixel format from biBitCount + biCompression.
                // Returns None when the AVI header doesn't reliably indicate
                // the format — the caller MUST defer to the ZMBV stream's
                // first keyframe instead of guessing.
                let bit_count = u16::from_le_bytes([buf[14], buf[15]]);
                let pix_fmt = detect_pixel_format(bit_count, &compression);

                if have_strh {
                    let fps_rate = if dw_rate > 0 { dw_rate } else { 60 };
                    let fps_scale = dw_scale.max(1);
                    *video_info = Some(AviInfo {
                        width,
                        height,
                        fps_num: fps_rate,
                        fps_den: fps_scale,
                        codec_fourcc: if compression != [0u8; 4] {
                            compression
                        } else {
                            fcc_handler
                        },
                        pixel_format_fmt: pix_fmt,
                    });
                }
            } else if !is_video && have_strh && buf.len() >= 16 {
                // WAVEFORMATEX for audio
                let w_format_tag = u16::from_le_bytes([buf[0], buf[1]]);
                let channels = u16::from_le_bytes([buf[2], buf[3]]) as u8;
                let sample_rate = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                let bits_per_sample = u16::from_le_bytes([buf[14], buf[15]]) as u8;

                // wFormatTag == 1 means PCM (uncompressed)
                if w_format_tag == 1 && channels > 0 && sample_rate > 0 && bits_per_sample > 0 {
                    *audio_info = Some(AudioInfo {
                        channels,
                        sample_rate,
                        bits_per_sample,
                    });
                }
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else if &tag == b"LIST" {
            let mut list_type = [0u8; 4];
            inner
                .read_exact(&mut list_type)
                .map_err(|e| format!("AVI strl: read list type: {e}"))?;
            let content_len = (size as u64).saturating_sub(4);
            inner
                .seek(SeekFrom::Current(content_len as i64))
                .map_err(|e| format!("AVI strl: skip nested LIST {list_type:?}: {e}"))?;
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else {
            inner
                .seek(SeekFrom::Current(padded as i64))
                .map_err(|e| format!("AVI strl: skip {tag:?}: {e}"))?;
        }
    }
    Ok(())
}

/// Map AVI biBitCount + biCompression to ZMBV fmt byte.
/// ZMBV fmt values: 4=8bpp, 5=15bpp, 6=16bpp, 7=24bpp, 8=32bpp.
/// Returns `None` when the header doesn't reliably indicate the pixel
/// format — the caller MUST defer to the actual ZMBV stream's fmt byte
/// (read from the first keyframe) instead of guessing.
pub fn detect_pixel_format(bit_count: u16, compression: &[u8; 4]) -> Option<u8> {
    match (bit_count, &compression[..]) {
        (8, _) => Some(4),                 // pal8
        (15, _) | (16, b"555") => Some(5), // RGB555
        (16, _) => Some(6),                // RGB565 (or high-color without fourcc)
        (24, _) => Some(7),                // BGR24
        (32, _) => Some(8),                // XRGB/BGR0
        // Unknown bit_count or compression: don't guess — the ZMBV
        // stream's first keyframe carries the real format. Guessing 32bpp
        // here would cause a "truncated frame" error if the stream is
        // actually 16bpp (the encoder expects width*height*4 bytes but
        // the decoded raw frame is only width*height*2 bytes).
        _ => None,
    }
}

/// True if the AVI fourcc (or handler fourcc) is the canonical DOSBox/FFmpeg
/// ZMBV codec.
pub fn is_zmbv_fourcc(fourcc: &[u8; 4]) -> bool {
    let upper: Vec<u8> = fourcc.iter().map(|b| b.to_ascii_uppercase()).collect();
    upper.as_slice() == b"ZMBV"
}

/// Concatenate raw PCM audio chunks into a single PCM buffer.
/// Each chunk is expected to contain raw PCM samples (16-bit little-endian).
/// Returns the concatenated bytes.
pub fn concat_audio_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    let mut out = Vec::with_capacity(total);
    for chunk in chunks {
        out.extend_from_slice(chunk);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn list(list_type: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(content);
        chunk(b"LIST", &payload)
    }

    fn build_avi(
        width: i32,
        height: i32,
        dw_rate: u32,
        dw_scale: u32,
        video_chunks: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&dw_scale.to_le_bytes());
        strh[24..28].copy_from_slice(&dw_rate.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&width.to_le_bytes());
        strf[8..12].copy_from_slice(&height.to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"ZMBV");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());

        let mut movi_content = Vec::new();
        for (fourcc, payload) in video_chunks {
            movi_content.extend_from_slice(&chunk(fourcc, payload));
        }
        let movi = list(b"movi", &movi_content);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);
        out
    }

    #[test]
    fn parses_header_and_streams_video_chunks_in_order() {
        let chunks: Vec<(&[u8; 4], &[u8])> = vec![
            (b"00dc", b"frame0"),
            (b"01wb", b"audio-slice"),
            (b"00dc", b"frame1"),
            (b"01wb", b"audio-slice"),
        ];
        let avi = build_avi(384, 272, 5012, 100, &chunks);

        let (mut reader, info, audio) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(info.width, 384);
        assert_eq!(info.height, 272);
        assert_eq!(info.fps_num, 5012);
        assert_eq!(info.fps_den, 100);
        assert_eq!(&info.codec_fourcc, b"ZMBV");
        assert!(audio.is_none());

        assert_eq!(reader.next_video_chunk().unwrap(), Some(b"frame0".to_vec()));
        assert_eq!(reader.next_video_chunk().unwrap(), Some(b"frame1".to_vec()));
        assert_eq!(reader.next_video_chunk().unwrap(), None);
    }

    #[test]
    fn reads_all_chunks_in_order() {
        let chunks: Vec<(&[u8; 4], &[u8])> = vec![
            (b"00dc", b"frame0"),
            (b"01wb", b"audio0"),
            (b"00dc", b"frame1"),
            (b"01wb", b"audio1"),
        ];
        let avi = build_avi(320, 200, 6000, 100, &chunks);
        let (mut reader, _info, _audio) = AviReader::open(Cursor::new(avi)).unwrap();

        let (t0, p0) = reader.next_chunk().unwrap().unwrap();
        assert_eq!(&t0, b"00dc");
        assert_eq!(p0, b"frame0");

        let (t1, p1) = reader.next_chunk().unwrap().unwrap();
        assert_eq!(&t1, b"01wb");
        assert_eq!(p1, b"audio0");

        let (t2, p2) = reader.next_chunk().unwrap().unwrap();
        assert_eq!(&t2, b"00dc");
        assert_eq!(p2, b"frame1");

        let (t3, p3) = reader.next_chunk().unwrap().unwrap();
        assert_eq!(&t3, b"01wb");
        assert_eq!(p3, b"audio1");

        assert!(reader.next_chunk().unwrap().is_none());
    }

    #[test]
    fn continues_into_opendml_avix_segments_after_the_first_movi() {
        // First segment: the standard `RIFF AVI` with `hdrl` + `movi`.
        let first = build_avi(
            320,
            200,
            6000,
            100,
            &[(b"00dc", b"frame0"), (b"01wb", b"audio0")],
        );
        // Second segment: `RIFF AVIX` carrying only another `LIST movi`.
        let mut movi2 = Vec::new();
        movi2.extend_from_slice(&chunk(b"00dc", b"frame1"));
        movi2.extend_from_slice(&chunk(b"01wb", b"audio1"));
        movi2.extend_from_slice(&chunk(b"00dc", b"frame2"));
        let avix = chunk(
            b"RIFF",
            &[b"AVIX".as_slice(), &list(b"movi", &movi2)].concat(),
        );
        let avi = [first, avix].concat();

        let (mut reader, _info, _audio) = AviReader::open(Cursor::new(avi)).unwrap();
        let mut tags = Vec::new();
        while let Some((tag, payload)) = reader.next_chunk().unwrap() {
            tags.push((String::from_utf8_lossy(&tag).to_string(), payload));
        }
        assert_eq!(
            tags,
            vec![
                ("00dc".to_string(), b"frame0".to_vec()),
                ("01wb".to_string(), b"audio0".to_vec()),
                ("00dc".to_string(), b"frame1".to_vec()),
                ("01wb".to_string(), b"audio1".to_vec()),
                ("00dc".to_string(), b"frame2".to_vec()),
            ]
        );
    }

    #[test]
    fn next_chunk_skip_crosses_avix_segments_too() {
        let first = build_avi(320, 200, 6000, 100, &[(b"00dc", b"frame0")]);
        let avix = chunk(
            b"RIFF",
            &[
                b"AVIX".as_slice(),
                &list(b"movi", &chunk(b"00dc", b"frame1")),
            ]
            .concat(),
        );
        let avi = [first, avix].concat();

        let (mut reader, _info, _audio) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(reader.next_chunk_skip().unwrap(), Some((*b"00dc", 6)));
        assert_eq!(reader.next_chunk_skip().unwrap(), Some((*b"00dc", 6)));
        assert_eq!(reader.next_chunk_skip().unwrap(), None);
    }

    #[test]
    fn negative_biheight_is_treated_as_top_down_and_made_positive() {
        let avi = build_avi(320, -200, 6000, 100, &[]);
        let (_reader, info, _audio) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(info.height, 200);
    }

    #[test]
    fn rejects_out_of_range_frame_dimensions_instead_of_truncating() {
        // 70000 used to wrap to 4464 via `as u16`.
        for (w, h) in [(70_000, 200), (0, 200), (-320, 200), (320, 0), (320, 9000)] {
            match AviReader::open(Cursor::new(build_avi(w, h, 6000, 100, &[]))) {
                Err(e) => assert!(e.contains("frame size"), "{w}×{h}: {e}"),
                Ok(_) => panic!("{w}×{h} accepted"),
            }
        }
    }

    #[test]
    fn a_header_subchunk_declaring_4_gib_is_refused_not_allocated() {
        let mut avi = build_avi(320, 200, 6000, 100, &[]);
        // Rewrite the `avih` size field (right after its tag) to ~4 GiB.
        let at = avi.windows(4).position(|w| w == b"avih").unwrap() + 4;
        avi[at..at + 4].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        match AviReader::open(Cursor::new(avi)) {
            Err(e) => assert!(e.contains("header cap"), "{e}"),
            Ok(_) => panic!("oversized avih accepted"),
        }
    }

    #[test]
    fn rejects_non_avi_input() {
        match AviReader::open(Cursor::new(b"not an avi file at all".to_vec())) {
            Err(e) => assert!(e.contains("RIFF")),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn is_zmbv_fourcc_is_case_insensitive() {
        assert!(is_zmbv_fourcc(b"ZMBV"));
        assert!(is_zmbv_fourcc(b"zmbv"));
        assert!(is_zmbv_fourcc(b"ZmBv"));
        assert!(!is_zmbv_fourcc(b"XVID"));
        assert!(!is_zmbv_fourcc(b"MJPG"));
    }

    #[test]
    fn parses_audio_format_from_header() {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut v_strh = vec![0u8; 56];
        v_strh[0..4].copy_from_slice(b"vids");
        v_strh[4..8].copy_from_slice(b"ZMBV");
        v_strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        v_strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut v_strf = vec![0u8; 40];
        v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        v_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        v_strf[8..12].copy_from_slice(&200i32.to_le_bytes());
        v_strf[14..16].copy_from_slice(&8u16.to_le_bytes());
        v_strf[16..20].copy_from_slice(b"ZMBV");

        let v_strl = list(
            b"strl",
            &[chunk(b"strh", &v_strh), chunk(b"strf", &v_strf)].concat(),
        );

        let mut a_strh = vec![0u8; 56];
        a_strh[0..4].copy_from_slice(b"auds");
        a_strh[4..8].copy_from_slice(b"\x01\x00\x00\x00");
        a_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        a_strh[24..28].copy_from_slice(&44100u32.to_le_bytes());

        let mut a_strf = vec![0u8; 18];
        a_strf[0..2].copy_from_slice(&1u16.to_le_bytes());
        a_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
        a_strf[4..8].copy_from_slice(&44100u32.to_le_bytes());
        a_strf[8..12].copy_from_slice(&176400u32.to_le_bytes());
        a_strf[12..14].copy_from_slice(&4u16.to_le_bytes());
        a_strf[14..16].copy_from_slice(&16u16.to_le_bytes());

        let a_strl = list(
            b"strl",
            &[chunk(b"strh", &a_strh), chunk(b"strf", &a_strf)].concat(),
        );

        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), v_strl, a_strl].concat());
        let movi = list(b"movi", &[]);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);

        let (_reader, _info, audio) = AviReader::open(Cursor::new(out)).unwrap();
        let ai = audio.expect("audio info should be parsed");
        assert_eq!(ai.channels, 2);
        assert_eq!(ai.sample_rate, 44100);
        assert_eq!(ai.bits_per_sample, 16);
    }
}
