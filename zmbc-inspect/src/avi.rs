#![allow(clippy::doc_lazy_continuation)]
//! Minimal RIFF/AVI reader: pulls stream dimensions/fps/codec from `hdrl`
//! and streams raw compressed video chunks out of `LIST movi`.
//!
//! Recovered from `zmbv-inspect` (pre-rename commit) and lifted into
//! `zmbc-inspect` so the multiformat inspector can decode legacy DOSBox /
//! FFmpeg ZMBV captures without round-tripping through ffmpeg.

use byteorder::{LittleEndian, ReadBytesExt};
use std::io::{Read, Seek, SeekFrom};

/// Hard cap on a single AVI chunk payload — rejects malformed/hostile
/// `size` fields before allocating.
const MAX_CHUNK_BYTES: usize = 1 << 30;

#[derive(Debug, Clone)]
pub struct AviInfo {
    pub width: u16,
    pub height: u16,
    pub fps: f64,
    pub codec_fourcc: [u8; 4],
}

/// Streaming reader positioned at the start of `LIST movi`'s content.
pub struct AviReader<R: Read + Seek> {
    inner: R,
    movi_remaining: u64,
}

impl<R: Read + Seek> AviReader<R> {
    /// Parse the RIFF header + `hdrl`, then return a reader positioned to
    /// stream `LIST movi` chunks, together with the parsed stream info.
    pub fn open(mut inner: R) -> Result<(Self, AviInfo), String> {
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

        let mut info: Option<AviInfo> = None;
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
                        info = Some(parse_hdrl(&mut inner, content_len)?);
                    }
                    b"movi" => {
                        let info =
                            info.ok_or_else(|| "AVI: 'movi' found before 'hdrl'".to_string())?;
                        return Ok((
                            Self {
                                inner,
                                movi_remaining: content_len,
                            },
                            info,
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

    /// Yield raw compressed video chunk payloads (`00dc`/`00db`) in order,
    /// skipping audio and other chunks transparently.
    pub fn next_video_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        loop {
            if self.movi_remaining == 0 {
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
            let is_video = &tag == b"00dc" || &tag == b"00db";

            let mut payload = vec![0u8; size as usize];
            if size > 0 {
                self.inner
                    .read_exact(&mut payload)
                    .map_err(|e| format!("AVI: read chunk payload ({size} bytes): {e}"))?;
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = self.inner.read_exact(&mut pad);
            }
            self.movi_remaining = self.movi_remaining.saturating_sub(8 + padded);

            if is_video {
                return Ok(Some(payload));
            }
            // else: transparently skip non-video (audio) chunks
        }
    }
}

fn parse_hdrl<R: Read + Seek>(inner: &mut R, list_len: u64) -> Result<AviInfo, String> {
    let mut consumed: u64 = 0;
    let mut microsec_per_frame: u32 = 0;
    let mut video: Option<AviInfo> = None;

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
            let mut buf = vec![0u8; size as usize];
            inner
                .read_exact(&mut buf)
                .map_err(|e| format!("AVI: read avih: {e}"))?;
            if buf.len() >= 4 {
                microsec_per_frame = u32::from_le_bytes(buf[0..4].try_into().unwrap());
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
            if &list_type == b"strl" {
                if let Some(v) = parse_strl(inner, content_len)? {
                    if video.is_none() {
                        video = Some(v);
                    }
                }
            } else {
                inner
                    .seek(SeekFrom::Current(content_len as i64))
                    .map_err(|e| format!("AVI: skip hdrl LIST {list_type:?}: {e}"))?;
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

    let mut info =
        video.ok_or_else(|| "AVI: no video ('vids') stream found in hdrl".to_string())?;
    if info.fps <= 0.0 && microsec_per_frame > 0 {
        info.fps = 1_000_000.0 / microsec_per_frame as f64;
    }
    Ok(info)
}

fn parse_strl<R: Read + Seek>(inner: &mut R, list_len: u64) -> Result<Option<AviInfo>, String> {
    let mut consumed: u64 = 0;
    let mut fcc_type = [0u8; 4];
    let mut fcc_handler = [0u8; 4];
    let mut dw_rate: u32 = 0;
    let mut dw_scale: u32 = 1;
    let mut have_strh = false;

    let mut width: u16 = 0;
    let mut height: u16 = 0;
    let mut compression = [0u8; 4];
    let mut have_strf = false;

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
            let mut buf = vec![0u8; size as usize];
            inner
                .read_exact(&mut buf)
                .map_err(|e| format!("AVI: read strh: {e}"))?;
            if buf.len() >= 28 {
                fcc_type.copy_from_slice(&buf[0..4]);
                fcc_handler.copy_from_slice(&buf[4..8]);
                dw_scale = u32::from_le_bytes(buf[20..24].try_into().unwrap()).max(1);
                dw_rate = u32::from_le_bytes(buf[24..28].try_into().unwrap());
                have_strh = true;
            }
            if padded > size as u64 {
                let mut pad = [0u8; 1];
                let _ = inner.read_exact(&mut pad);
            }
        } else if &tag == b"strf" {
            let mut buf = vec![0u8; size as usize];
            inner
                .read_exact(&mut buf)
                .map_err(|e| format!("AVI: read strf: {e}"))?;
            if buf.len() >= 20 {
                width = i32::from_le_bytes(buf[4..8].try_into().unwrap()) as u16;
                height = i32::from_le_bytes(buf[8..12].try_into().unwrap()).unsigned_abs() as u16;
                compression.copy_from_slice(&buf[16..20]);
                have_strf = true;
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

    if have_strh && &fcc_type == b"vids" && have_strf {
        let fps = dw_rate as f64 / dw_scale as f64;
        let codec_fourcc = if compression != [0u8; 4] {
            compression
        } else {
            fcc_handler
        };
        Ok(Some(AviInfo {
            width,
            height,
            fps,
            codec_fourcc,
        }))
    } else {
        Ok(None)
    }
}

/// True if the AVI fourcc (or handler fourcc) is the canonical DOSBox/FFmpeg
/// ZMBV codec.
pub fn is_zmbv_fourcc(fourcc: &[u8; 4]) -> bool {
    let upper: Vec<u8> = fourcc.iter().map(|b| b.to_ascii_uppercase()).collect();
    upper.as_slice() == b"ZMBV"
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

    /// Builds a minimal but structurally valid AVI: RIFF/AVI -> LIST hdrl
    /// (avih + LIST strl (strh vids + strf BITMAPINFOHEADER)) -> LIST movi
    /// with the supplied (fourcc, payload) chunks.
    fn build_avi(
        width: i32,
        height: i32,
        dw_rate: u32,
        dw_scale: u32,
        video_chunks: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes()); // dwMicroSecPerFrame (fallback, unused here)

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&dw_scale.to_le_bytes());
        strh[24..28].copy_from_slice(&dw_rate.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
        strf[4..8].copy_from_slice(&width.to_le_bytes());
        strf[8..12].copy_from_slice(&height.to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes()); // biBitCount
        strf[16..20].copy_from_slice(b"ZMBV"); // biCompression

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

        let (mut reader, info) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(info.width, 384);
        assert_eq!(info.height, 272);
        assert!((info.fps - 50.12).abs() < 1e-6);
        assert_eq!(&info.codec_fourcc, b"ZMBV");

        assert_eq!(reader.next_video_chunk().unwrap(), Some(b"frame0".to_vec()));
        assert_eq!(reader.next_video_chunk().unwrap(), Some(b"frame1".to_vec()));
        assert_eq!(reader.next_video_chunk().unwrap(), None);
    }

    #[test]
    fn negative_biheight_is_treated_as_top_down_and_made_positive() {
        let avi = build_avi(320, -200, 6000, 100, &[]);
        let (_reader, info) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(info.height, 200);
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
}
