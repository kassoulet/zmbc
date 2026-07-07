//! Minimal RIFF/AVI reader: pulls stream dimensions/fps/codec from `hdrl`
//! and streams raw compressed video chunks out of `LIST movi`.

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
                        let info = info
                            .ok_or_else(|| "AVI: 'movi' found before 'hdrl'".to_string())?;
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

    let mut info = video.ok_or_else(|| "AVI: no video ('vids') stream found in hdrl".to_string())?;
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
