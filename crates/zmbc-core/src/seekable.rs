#![allow(clippy::doc_lazy_continuation)]
//! Random-access reader for `.zmbc` files — requires `Read + Seek` to
//! exploit the optional footer index (see [`crate::footer`]).

use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::chunk::read_chunk;
#[cfg(test)]
use crate::chunk::CHUNK_HEADER_SIZE;
use crate::container_block::{read_container_block, ContainerBlock};
use crate::decode::{DecodedFrame, ZmbzDecoder};
use crate::error::ZmbzError;
use crate::footer::ZmbcIndex;
use crate::gop_block::{read_gop_block, GopTimeAudio};
use crate::header::{PixelFormat, ZmbcHeader, FIRST_GOP_OFFSET, HEADER_SIZE};

/// Serialize any `ContainerBlock` back to its canonical wire bytes.
#[allow(dead_code)]
fn serialize_container_block_for_crc(
    block: &ContainerBlock,
    out: &mut Vec<u8>,
) -> Result<(), std::io::Error> {
    match block {
        ContainerBlock::Gop(g) => g.write(out),
    }
    .map_err(|e| match e {
        ZmbzError::Io(inner) => inner,
        other => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{other}")),
    })
}

/// Random-access reader for `.zmbc` files.
pub struct SeekableZmbcReader<R: Read + Seek> {
    header: ZmbcHeader,
    source: BufReader<R>,
    index: Option<ZmbcIndex>,
    stream_end: u64,
    file_size: u64,
    next_block_index: u64,
    chunked: bool,
}

impl<R: Read + Seek> SeekableZmbcReader<R> {
    /// Read the header and the at-start ZIDX seek index.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        let file_size = source.seek(std::io::SeekFrom::End(0))?;
        source.seek(std::io::SeekFrom::Start(0))?;
        let mut buf = BufReader::new(source);

        let mut probe = [0u8; 12];
        let n = std::io::Read::read(&mut buf, &mut probe)?;
        if n < 12 {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file too small for header",
            )));
        }
        buf.seek(SeekFrom::Start(0))?;

        let chunked = ZmbcHeader::is_chunked(&probe);

        let header = if chunked {
            let (name, content) = read_chunk(&mut buf)?;
            if &name != b"ZMBC" {
                return Err(ZmbzError::BadMagic(name));
            }
            let mut full = Vec::with_capacity(HEADER_SIZE);
            full.extend_from_slice(&crate::header::MAGIC);
            full.extend_from_slice(&content);
            ZmbcHeader::read(&mut std::io::Cursor::new(&full))?
        } else {
            ZmbcHeader::read(&mut buf)?
        };

        // The ZIDX index chunk always sits right after the ZMBC
        // header (the only layout). Detection is a fourcc peek at
        // FIRST_GOP_OFFSET: "ZIDX" → parse the index; any other fourcc → no
        // index (e.g. `--no-footer-index`) and seeks degrade to a linear
        // scan. A bogus ZIDX CRC (mid-write / corruption) also falls back
        // to scanning, still skipping the ZIDX chunk via its header length.
        let (index, stream_end) = if chunked {
            buf.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
            let fourcc = match crate::chunk::read_chunk_header(&mut buf) {
                Ok(h) => h.name,
                Err(_) => [0u8; 4],
            };
            if &fourcc == b"ZIDX" {
                match ZmbcIndex::parse_from_start(&mut buf, 0, header.gop_count, file_size) {
                    Ok(mut idx) => {
                        idx.declared_frames = header.frame_count;
                        let stream_end = idx.stream_end();
                        buf.seek(SeekFrom::Start(idx.gop_base))?;
                        (Some(idx), stream_end)
                    }
                    Err(_) => {
                        // Bogus index: skip the ZIDX chunk (trust its header
                        // length, which is outside the CRC-covered content) to
                        // land on the first GOP, then scan to EOF.
                        buf.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
                        let gop_base = match crate::chunk::read_chunk_header(&mut buf) {
                            Ok(h) if &h.name == b"ZIDX" => {
                                FIRST_GOP_OFFSET
                                    + crate::chunk::CHUNK_HEADER_SIZE as u64
                                    + h.length as u64
                            }
                            _ => FIRST_GOP_OFFSET,
                        };
                        buf.seek(SeekFrom::Start(gop_base))?;
                        (None, file_size)
                    }
                }
            } else {
                let stream_pos = if chunked {
                    FIRST_GOP_OFFSET
                } else {
                    HEADER_SIZE as u64
                };
                buf.seek(SeekFrom::Start(stream_pos))?;
                (None, file_size)
            }
        } else {
            let stream_pos = if chunked {
                FIRST_GOP_OFFSET
            } else {
                HEADER_SIZE as u64
            };
            buf.seek(SeekFrom::Start(stream_pos))?;
            (None, file_size)
        };

        Ok(Self {
            header,
            source: buf,
            index,
            stream_end,
            file_size,
            next_block_index: 0,
            chunked,
        })
    }

    /// Borrow the parsed header.
    pub fn header(&self) -> &ZmbcHeader {
        &self.header
    }

    /// Parsed footer index, if present.
    pub fn index(&self) -> Option<&ZmbcIndex> {
        self.index.as_ref()
    }

    /// Total file size in bytes.
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Global stream CRC was removed (CRCs are per-GOP). Returns None.
    pub fn computed_stream_crc(&self) -> Option<u32> {
        None
    }

    /// Sequential read — returns the next [`ContainerBlock`].
    pub fn next_frame(&mut self) -> Result<Option<ContainerBlock>, ZmbzError> {
        if self.source.stream_position()? >= self.stream_end {
            return Ok(None);
        }
        let idx = self.next_block_index;

        if self.chunked {
            // Skip non-GOP chunks (the codebase's META convention
            // places the META chunk immediately after the header, before
            // the GOP stream; forward-compat unknown fourccs may also
            // precede or interleave GOPs). Iteration continues until the
            // footer index region is reached. Mirrors
            // `ZmbcReader::next_chunked_frame`.
            loop {
                if self.source.stream_position()? >= self.stream_end {
                    return Ok(None);
                }
                let (name, payload) = match crate::chunk::read_chunk(&mut self.source) {
                    Ok(c) => c,
                    Err(_) => return Ok(None),
                };
                if &name != b"GOP\0" {
                    continue;
                }
                let gop = read_gop_block(
                    &mut std::io::Cursor::new(&payload),
                    idx,
                    self.header.flags.has_per_gop_pixel_format(),
                    self.header.flags.has_per_gop_time_audio_block(),
                )?
                .ok_or(ZmbzError::EmptyFrame)?;
                // Parser safety: the GOP's own dims must not exceed the header's —
                // callers size their decoder from them.
                gop.validate_against_header(&self.header)?;
                self.next_block_index += 1;
                return Ok(Some(ContainerBlock::Gop(gop)));
            }
        }

        // Flat format GOP path.
        let result = read_container_block(
            &mut self.source,
            idx,
            self.header.flags.has_per_gop_pixel_format(),
            self.header.flags.has_per_gop_time_audio_block(),
        );
        match result {
            Ok(block) => {
                self.next_block_index += 1;
                Ok(block)
            }
            Err(ZmbzError::BlockSizeExceedsFile { .. }) if self.index.is_none() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Seek to `target_frame` and decode it.
    pub fn seek_to_frame(&mut self, target_frame: u64) -> Result<DecodedFrame, ZmbzError> {
        let index = self.index.as_ref().ok_or(ZmbzError::NoFooterIndex)?;
        let target_us = target_frame as usize;
        if target_us >= self.header.frame_count as usize {
            return Err(ZmbzError::FrameOutOfRange {
                target: target_frame,
                count: self.header.frame_count as u64,
            });
        }
        let kf_idx =
            index
                .nearest_prior_keyframe(target_us)
                .ok_or(ZmbzError::NoKeyframeInIndex {
                    target: target_frame,
                })?;
        let start_offset = index
            .gop_offset(kf_idx)
            .ok_or(ZmbzError::NoKeyframeInIndex {
                target: target_frame,
            })?;

        self.source.seek(SeekFrom::Start(start_offset))?;

        // Read GOP block (chunked or flat).
        let (gop, gop_start_frame) = if self.chunked {
            let (name, payload) = read_chunk(&mut self.source)?;
            if &name != b"GOP\0" {
                return Err(ZmbzError::EmptyFrame);
            }
            let gop = read_gop_block(
                &mut std::io::Cursor::new(&payload),
                kf_idx as u64,
                self.header.flags.has_per_gop_pixel_format(),
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            let gop_start = index.gop_start_frame(kf_idx);
            (gop, gop_start)
        } else {
            let mut peek = [0u8; 1];
            let n = self.source.read(&mut peek)?;
            if n == 0 {
                return Err(ZmbzError::EmptyFrame);
            }
            self.source.seek(SeekFrom::Current(-1))?;

            let gop = read_gop_block(
                &mut self.source,
                kf_idx as u64,
                self.header.flags.has_per_gop_pixel_format(),
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            let gop_start = index.gop_start_frame(kf_idx);
            (gop, gop_start)
        };

        // Parser safety: reject a GOP claiming dimensions larger than the header
        // before `ZmbzDecoder::new_with_pixel_format` below sizes
        // `prev_frame` + `rgba_scratch` from them.
        gop.validate_against_header(&self.header)?;

        let k = gop.frame_count as usize;
        let offset_in_gop = target_us
            .saturating_sub(gop_start_frame)
            .min(k.saturating_sub(1));

        // The encoder's per-GOP PAL8 auto-detection writes GOPs in a
        // different pixel format than the header (e.g. an RGB565 header with
        // pal8 GOPs for low-colour captures). Decode with the GOP's own
        // pixel format, falling back to the header — same rule `verify`
        // applies. Decoding with the header's bpp truncated the frame and
        // broke `seek_to_frame` (and `--report` captures) on such files.
        let gop_pf = if let Some(fmt_byte) = gop.gop_pixel_format {
            PixelFormat::try_from(fmt_byte).unwrap_or(self.header.pixel_format)
        } else {
            self.header.pixel_format
        };
        let mut decoder = ZmbzDecoder::new_with_pixel_format(gop.gop_width, gop.gop_height, gop_pf);

        // Walk the GOP one frame at a time and stop at the target, so
        // peak memory is one RGBA frame rather than the whole GOP.
        let n_minus_one = k.saturating_sub(1) as u32;
        let body = decoder.decompress_gop(
            &gop.video.gop_video_payload,
            self.header.compression,
            gop.video.gop_video_uncompressed,
            gop.video.keyframe_decompressed,
            n_minus_one,
        )?;
        let mut stream = crate::decode::GopStreamDecoder::new(
            &mut decoder,
            &body,
            gop.video.keyframe_decompressed,
            n_minus_one,
        );
        for _ in 0..offset_in_gop {
            stream.try_next()?;
        }
        stream.try_next()?.ok_or(ZmbzError::EmptyFrame)
    }

    /// Read per-GOP stats from each GopBlock lead-in on disk.
    pub fn gop_stats(&mut self) -> Result<Vec<crate::footer::GopStat>, ZmbzError> {
        use crate::footer::GopStat;

        let index = match &self.index {
            Some(idx) => idx,
            None => return Ok(Vec::new()),
        };
        let n = index.entries.len();
        let expect_time_audio = self.header.flags.has_per_gop_time_audio_block();
        let expect_pixel_format = self.header.flags.has_per_gop_pixel_format();
        let mut stats = Vec::with_capacity(n);
        for i in 0..n {
            let offset = index.gop_offset(i).expect("i in range of entries.len()");
            self.source.seek(SeekFrom::Start(offset))?;
            if self.chunked {
                self.source.seek(SeekFrom::Current(12))?;
            }
            let mut lead_in = [0u8; 28];
            self.source.read_exact(&mut lead_in)?;
            let video_compressed =
                u32::from_le_bytes([lead_in[0x01], lead_in[0x02], lead_in[0x03], lead_in[0x04]]);
            let audio_compressed =
                u32::from_le_bytes([lead_in[0x0F], lead_in[0x10], lead_in[0x11], lead_in[0x12]]);
            let frame_count = u16::from_le_bytes([lead_in[0x0D], lead_in[0x0E]]);
            // The GOP's own dims sit at lead-in offsets 0x17/0x19
            // (per-GOP variants: each input keeps its native resolution).
            let gop_width = u16::from_le_bytes([lead_in[0x17], lead_in[0x18]]);
            let gop_height = u16::from_le_bytes([lead_in[0x19], lead_in[0x1A]]);

            // Capture the per-GOP pixel-format byte (1 byte
            // right after the 28-byte lead-in) when the flag is set, instead
            // of just skipping it, so the resolved effective format can be
            // reported. Falls back to the header's global format otherwise.
            let mut gop_pixel_format = self.header.pixel_format as u8;
            if expect_pixel_format {
                let mut b = [0u8; 1];
                self.source.read_exact(&mut b)?;
                gop_pixel_format = b[0];
            }

            let (gop_framerate_num, gop_framerate_den, gop_audio_sample_rate) = if expect_time_audio
            {
                let ta = GopTimeAudio::read(&mut self.source)?;
                (
                    ta.gop_framerate_num,
                    ta.gop_framerate_den,
                    ta.gop_audio_sample_rate,
                )
            } else {
                (
                    self.header.framerate.num,
                    self.header.framerate.den,
                    self.header.audio_sample_rate,
                )
            };

            stats.push(GopStat::new_with_variants(
                frame_count,
                video_compressed,
                audio_compressed,
                gop_width,
                gop_height,
                gop_pixel_format,
                gop_framerate_num,
                gop_framerate_den,
                gop_audio_sample_rate,
            ));
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat};
    use std::io::Cursor;

    fn make_header(width: u16, height: u16, count: u32) -> ZmbcHeader {
        ZmbcHeader {
            width,
            height,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: count,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: crate::header::PAR_SQUARE,
            gop_count: 0,
        }
    }

    /// Write a .zmbc file with GOP blocks + optional at-start ZIDX index.
    /// The chunked at-start-index layout (ZMBC header chunk | ZIDX | GOP chunks) is
    /// always used — the ZIDX entries carry the per-GOP frame counts.
    fn write_zmbc_gop(gops: &[u16], with_footer: bool) -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::encode::ZmbzEncoder;
        use crate::gop_block::{GopAudioStream, GopBlock};

        let width: u16 = 8;
        let height: u16 = 8;
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zlib;

        let total_frames: u32 = gops.iter().map(|&n| n as u32).sum();
        let mut header = make_header(width, height, total_frames);
        header.gop_count = if with_footer { gops.len() as u32 } else { 0 };
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        // Encode GOP blocks first — sizes are needed before the ZIDX.
        let mut gop_bytes: Vec<Vec<u8>> = Vec::with_capacity(gops.len());
        let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(gops.len());
        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        for (gop_idx, &frame_count) in gops.iter().enumerate() {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frame_count as usize);
            for fi in 0..frame_count as usize {
                let id = (gop_idx * frame_count as usize + fi) as u8;
                frames.push(vec![
                    id.to_le_bytes()[0];
                    width as usize
                        * height as usize
                        * pixel_format.bpp_bytes()
                ]);
            }
            let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();
            let block = GopBlock::with_audio(
                frame_count,
                video,
                GopAudioStream::default(),
                width,
                height,
                0xFF,
            );
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            gop_chunk_sizes.push((CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
            gop_bytes.push(block_bytes);
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        if with_footer {
            // At-start ZIDX: u32 count + 5-byte entries (u32 size | u8
            // frame_count), no sentinel.
            let mut zidx_content = Vec::new();
            zidx_content.extend_from_slice(&(gops.len() as u32).to_le_bytes());
            for (i, &size) in gop_chunk_sizes.iter().enumerate() {
                zidx_content.extend_from_slice(&size.to_le_bytes());
                zidx_content.push(gops[i].min(u8::MAX as u16) as u8);
            }
            write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        }

        for block_bytes in &gop_bytes {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    fn write_zmbc_gop_chunked(
        header_flags: HeaderFlags,
        gops: &[(u16, Option<crate::GopTimeAudio>)],
    ) -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::gop_block::{GopAudioStream, GopBlock, GopVideoStream};

        let mut header = make_header(8, 8, 0);
        header.flags = header_flags;
        header.gop_count = gops.len() as u32;
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        let mut gop_sizes: Vec<u32> = Vec::new();
        let mut gop_bytes: Vec<Vec<u8>> = Vec::with_capacity(gops.len());
        for (frame_count, time_audio) in gops {
            let video = GopVideoStream {
                gop_video_compressed: 0,
                gop_video_uncompressed: 0,
                keyframe_decompressed: 0,
                gop_video_payload: Vec::new(),
            };
            let block =
                GopBlock::with_audio(*frame_count, video, GopAudioStream::default(), 8, 8, 0xFF)
                    .with_time_audio(*time_audio);
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            let chunk_size = (CHUNK_HEADER_SIZE + block_bytes.len()) as u32;
            gop_sizes.push(chunk_size);
            gop_bytes.push(block_bytes);
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // At-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&(gops.len() as u32).to_le_bytes());
        for (i, &size) in gop_sizes.iter().enumerate() {
            zidx_content.extend_from_slice(&size.to_le_bytes());
            zidx_content.push(gops[i].0.min(u8::MAX as u16) as u8);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for block_bytes in &gop_bytes {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    /// Chunked file with real encoded frames and at-start ZIDX
    /// entries (`u32 size | u8 frame_count`). Each frame is encoded with a
    /// distinct RGB565 red value (`fi + 1`, fi = global frame index) so a
    /// decoded frame's red channel uniquely identifies which frame was
    /// returned — used to prove `seek_to_frame` lands on the exact frame
    /// even with varying GOP sizes (short trailing GOPs).
    ///
    /// `insert_meta` writes a leading `META` chunk right after the header
    /// (the codebase's META convention) so tests can exercise the
    /// META-before-GOPs layout the `thumbnail_frame` stamp produces.
    fn write_zmbc_gop_chunked_frame_counts(gops: &[u16], insert_meta: bool) -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::encode::ZmbzEncoder;
        use crate::gop_block::{GopAudioStream, GopBlock};

        let width: u16 = 8;
        let height: u16 = 8;
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zlib;
        let total_frames: u32 = gops.iter().map(|&n| n as u32).sum();

        let mut header = make_header(width, height, total_frames);
        header.gop_count = gops.len() as u32;
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let mut gop_entries: Vec<(u32, u16, Vec<u8>)> = Vec::new();
        let mut global_fi: u16 = 0;
        for &frame_count in gops {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frame_count as usize);
            for _ in 0..frame_count {
                let red_5 = (global_fi + 1) & 0x1F;
                let color = red_5 << 11; // RGB565: red in the top 5 bits
                let bytes = color.to_le_bytes();
                let mut raw = Vec::with_capacity(width as usize * height as usize * 2);
                for _ in 0..(width as usize * height as usize) {
                    raw.extend_from_slice(&bytes);
                }
                frames.push(raw);
                global_fi += 1;
            }
            let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();
            let block = GopBlock::with_audio(
                frame_count,
                video,
                GopAudioStream::default(),
                width,
                height,
                0xFF,
            );
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            let chunk_size = (CHUNK_HEADER_SIZE + block_bytes.len()) as u32;
            gop_entries.push((chunk_size, frame_count, block_bytes));
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // At-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&(gops.len() as u32).to_le_bytes());
        for (size, frame_count, _) in &gop_entries {
            zidx_content.extend_from_slice(&size.to_le_bytes());
            zidx_content.push((*frame_count).min(u8::MAX as u16) as u8);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for (_, _, block_bytes) in &gop_entries {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }

        if insert_meta {
            // META appended after the GOPs — the at-start ZIDX lets readers
            // derive the GOP stream end from Σ entry sizes, so the appended
            // META chunk is never walked as frames.
            write_chunk(&mut buf, b"META", b"thumbnail_frame=0").unwrap();
        }
        buf
    }

    /// Chunked file whose header claims RGB565 while the single GOP is
    /// actually pal8 (per-GOP pixel format — what the encoder's PAL8
    /// auto-detection writes for low-colour captures). Proves
    /// `seek_to_frame` decodes with the GOP's own pixel format rather than
    /// the header's, which previously truncated the frame ("expected N
    /// bytes, got N − w×h") and broke `--report` captures.
    fn write_zmbc_gop_chunked_pal8_gop() -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::encode::ZmbzEncoder;
        use crate::gop_block::{GopAudioStream, GopBlock};

        let width: u16 = 8;
        let height: u16 = 8;
        let compression = CompressionType::Zlib;

        let mut header = make_header(width, height, 2);
        header.gop_count = 1;
        header.flags = HeaderFlags::EMPTY.with_per_gop_pixel_format(true);
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        // Grayscale palette (index i → (i, i, i)); two pal8 frames.
        let mut palette = [0u8; 768];
        for i in 0..256 {
            palette[i * 3] = i as u8;
            palette[i * 3 + 1] = i as u8;
            palette[i * 3 + 2] = i as u8;
        }
        let mut encoder = ZmbzEncoder::new(width, height, PixelFormat::Pal8, compression);
        let n = width as usize * height as usize;
        let frame_a = vec![0u8; n];
        let mut frame_b = vec![0u8; n];
        frame_b[0] = 1;
        let slices: Vec<&[u8]> = vec![frame_a.as_slice(), frame_b.as_slice()];
        let video = encoder
            .encode_gop_atomic_video(&slices, Some(&palette))
            .unwrap();
        let block = GopBlock::with_audio(2, video, GopAudioStream::default(), width, height, 0xFF)
            .with_per_gop_pixel_format(Some(PixelFormat::Pal8.into()));
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();
        let chunk_size = (CHUNK_HEADER_SIZE + block_bytes.len()) as u32;

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // At-start ZIDX: u32 count + one 5-byte entry.
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&1u32.to_le_bytes());
        zidx_content.extend_from_slice(&chunk_size.to_le_bytes());
        zidx_content.push(2u8); // frame count
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
        buf
    }

    /// A chunked file whose header says 8x8 but whose single GOP lead-in
    /// declares `gop_dims` — under `MAX_DIMENSION`, so `read_gop_block`'s
    /// absolute cap lets it through, but larger than the header advertises.
    /// The chunk CRC is computed over the patched bytes, exactly as a
    /// crafted file would carry it.
    fn write_zmbc_gop_chunked_oversized_gop(gop_w: u16, gop_h: u16) -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::gop_block::{GopAudioStream, GopBlock, GopVideoStream};

        let mut header = make_header(8, 8, 1);
        header.gop_count = 1;
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();

        let video = GopVideoStream {
            gop_video_compressed: 0,
            gop_video_uncompressed: 0,
            keyframe_decompressed: 0,
            gop_video_payload: Vec::new(),
        };
        let block = GopBlock::with_audio(1, video, GopAudioStream::default(), gop_w, gop_h, 0xFF);
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_buf[4..]).unwrap();
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&1u32.to_le_bytes());
        zidx_content
            .extend_from_slice(&((CHUNK_HEADER_SIZE + block_bytes.len()) as u32).to_le_bytes());
        zidx_content.push(1u8);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
        buf
    }

    /// The spec's `gop_width <= header.width` rule, enforced on the path
    /// that actually allocates: `seek_to_frame` builds a `ZmbzDecoder` sized
    /// to the GOP's own dims. A 4096x4096 GOP under an 8x8 header is a
    /// 64 MiB framebuffer the header gave no warning of.
    #[test]
    fn seek_to_frame_rejects_a_gop_larger_than_the_header() {
        let buf = write_zmbc_gop_chunked_oversized_gop(4096, 4096);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        let err = reader
            .seek_to_frame(0)
            .expect_err("a GOP larger than the header must be rejected before decode");
        assert!(
            matches!(err, ZmbzError::GopDimensionsOutOfRange { .. }),
            "expected GopDimensionsOutOfRange, got {err:?}"
        );
    }

    /// Same rule on the sequential walk, which hands the block to callers
    /// that then size their own decoder from it.
    #[test]
    fn next_frame_rejects_a_gop_larger_than_the_header() {
        let buf = write_zmbc_gop_chunked_oversized_gop(4096, 4096);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        let err = reader
            .next_frame()
            .expect_err("a GOP larger than the header must be rejected on the sequential walk");
        assert!(
            matches!(err, ZmbzError::GopDimensionsOutOfRange { .. }),
            "expected GopDimensionsOutOfRange, got {err:?}"
        );
    }

    #[test]
    fn seek_to_frame_honors_per_gop_pixel_format() {
        let buf = write_zmbc_gop_chunked_pal8_gop();
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        let frame0 = reader.seek_to_frame(0).unwrap();
        assert_eq!(frame0.width, 8);
        assert_eq!(frame0.height, 8);
        // Pal8 decodes to RGBA (4 bytes/pixel).
        assert_eq!(frame0.pixels.len(), 8 * 8 * 4);
        // All-zero frame → black; the grayscale palette maps index i → (i,i,i).
        assert_eq!(&frame0.pixels[0..3], &[0, 0, 0]);

        let frame1 = reader.seek_to_frame(1).unwrap();
        assert_eq!(frame1.pixels.len(), 8 * 8 * 4);
        // Frame B's first pixel is palette index 1 → (1, 1, 1).
        assert_eq!(&frame1.pixels[0..3], &[1, 1, 1]);
    }

    #[test]
    fn gop_stats_resolves_uniform_from_header_when_time_audio_absent() {
        let buf = write_zmbc_gop_chunked(HeaderFlags::EMPTY, &[(3, None), (5, None)]);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 2);
        for s in &stats {
            assert_eq!(s.gop_framerate_num, 60);
            assert_eq!(s.gop_framerate_den, 1);
            // No per-GOP pixel-format flag: resolved format = header's.
            assert_eq!(s.gop_pixel_format, PixelFormat::Rgb565 as u8);
        }
        assert_eq!(stats[0].frame_count, 3);
        assert_eq!(stats[1].frame_count, 5);
    }

    /// `gop_stats` surfaces each GOP's own resolution + pixel
    /// format from the lead-in — the per-GOP variants / per-GOP PAL8 case
    /// the encode report's Per-GOP detail table renders.
    #[test]
    fn gop_stats_reports_per_gop_dims_and_pixel_format() {
        let buf = write_zmbc_gop_chunked_pal8_gop();
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 1);
        // The pal8 fixture's GOP is 8×8 and stamps Pal8 under an RGB565
        // header — the resolved per-GOP values must win over the header.
        assert_eq!(stats[0].gop_width, 8);
        assert_eq!(stats[0].gop_height, 8);
        assert_eq!(stats[0].gop_pixel_format, PixelFormat::Pal8 as u8);
    }

    #[test]
    fn constructors_compiles_and_header_visible() {
        let buf = write_zmbc_gop(&[1], false);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert!(reader.index().is_none());
        assert!(matches!(
            reader.seek_to_frame(0).err(),
            Some(ZmbzError::NoFooterIndex)
        ));
    }

    #[test]
    fn header_footer_flag_round_trips_through_seekable_constructor() {
        let buf = write_zmbc_gop(&[1, 1], true);
        let reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.index().is_some());
        assert_eq!(reader.header().gop_count, 2);
    }

    #[test]
    fn seek_to_frame_0_walks_a_single_keyframe() {
        let buf = write_zmbc_gop(&[1], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let frame = reader.seek_to_frame(0).unwrap();
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 8);
        assert_eq!(frame.pixels.len(), 8 * 8 * 4);
    }

    #[test]
    fn seek_to_mid_stream_frame_finds_nearest_prior_keyframe() {
        let red_pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (red_pixels.clone(), true),
            (red_pixels.clone(), false),
            (red_pixels.clone(), false),
            (red_pixels.clone(), false),
            (red_pixels.clone(), true),
            (red_pixels.clone(), false),
            (red_pixels.clone(), false),
            (red_pixels.clone(), false),
        ];
        let buf = write_zmbc_gop(&[4, 4], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        for target in 0..frames.len() as u64 {
            let frame = reader.seek_to_frame(target).unwrap();
            assert_eq!(frame.pixels.len(), 8 * 8 * 4);
        }
    }

    #[test]
    fn seek_to_frame_uses_per_gop_frame_counts_for_variable_gop_sizes() {
        // GOPs [3, 2, 4] → 9 frames: frames 0-2 in GOP 0, 3-4 in GOP 1,
        // 5-8 in GOP 2. The short trailing GOPs prove `gop_start_frame`
        // (cumulative frame counts) + `offset_in_gop` land on the exact
        // frame, not the uniform-estimate offset.
        let buf = write_zmbc_gop_chunked_frame_counts(&[3, 2, 4], false);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.index().unwrap().has_frame_counts());

        for fi in 0..9u16 {
            let frame = reader.seek_to_frame(fi as u64).unwrap();
            assert_eq!(frame.pixels.len(), 8 * 8 * 4);
            // Frame fi was encoded with red_5 = fi + 1; RGB565 red upscales.
            let red_5 = fi + 1;
            let expected_r = (((red_5 << 3) | (red_5 >> 2)) & 0xFF) as u8;
            assert_eq!(
                frame.pixels[0], expected_r,
                "seek to frame {fi} returned the wrong frame (wrong GOP or offset)"
            );
        }
    }

    #[test]
    fn seek_to_frame_out_of_range_errors_with_frame_out_of_range() {
        let buf = write_zmbc_gop(&[1], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let err = reader.seek_to_frame(99).err().unwrap();
        assert!(matches!(err, ZmbzError::FrameOutOfRange { target: 99, .. }));
    }

    /// Regression: with the at-start ZIDX, appended chunks (META
    /// written after the GOP stream) must never be walked as frames — the
    /// reader derives the GOP stream end from Σ ZIDX entry sizes, so
    /// `next_frame()` stops at the last GOP and `seek_to_frame` stays exact.
    #[test]
    fn meta_after_gops_does_not_break_index_walk_or_seek() {
        let buf = write_zmbc_gop_chunked_frame_counts(&[2, 3], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        // Footer index parses.
        let index = reader
            .index()
            .expect("footer index must parse with appended META");
        assert!(index.has_frame_counts());
        assert_eq!(index.entries.len(), 2);
        // gop_base is exactly the ZIDX chunk's end (no leading META).
        let zidx_len =
            crate::footer::ZIDX_AT_START_COUNT_SIZE + 2 * crate::footer::INDEX_ENTRY_SIZE_AT_START;
        assert_eq!(
            index.gop_base,
            crate::header::FIRST_GOP_OFFSET
                + crate::chunk::CHUNK_HEADER_SIZE as u64
                + zidx_len as u64
        );

        // Sequential walk yields every GOP, stopping at the GOP stream end
        // (never walking the appended META chunk as a frame).
        let mut walked = 0usize;
        while let Some(ContainerBlock::Gop(gop)) = reader.next_frame().unwrap() {
            walked += 1;
            assert!(gop.frame_count > 0);
        }
        assert_eq!(walked, 2, "next_frame must stop at the GOP stream end");

        // Random access lands on the exact frames (red_5 = fi + 1).
        for fi in 0..5u16 {
            let frame = reader.seek_to_frame(fi as u64).unwrap();
            assert_eq!(frame.pixels.len(), 8 * 8 * 4);
            let red_5 = fi + 1;
            let expected_r = (((red_5 << 3) | (red_5 >> 2)) & 0xFF) as u8;
            assert_eq!(
                frame.pixels[0], expected_r,
                "seek to frame {fi} wrong with appended META (wrong GOP offset)"
            );
        }
    }
}
