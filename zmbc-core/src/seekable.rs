#![allow(clippy::doc_lazy_continuation)]
//! Random-access reader for `.zmbc` files — requires `Read + Seek` to
//! exploit the optional footer index (see [`crate::footer`]).
//!
//! Use [`SeekableZmbcReader::new`] when you have a file or byte source
//! that can seek; this will parse the header and (if present) the
//! footer seek index. Use [`SeekableZmbcReader::seek_to_frame`] to jump
//! straight to a target frame without re-decoding from frame 0.

use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::chunk::read_chunk;
#[cfg(test)]
use crate::chunk::CHUNK_HEADER_SIZE;
use crate::container_block::{read_container_block, ContainerBlock};
use crate::decode::{DecodedFrame, ZmbzDecoder};
use crate::error::ZmbzError;
use crate::footer::ZmbzIndex;
use crate::frame::FrameFlags;
use crate::gop_block::{read_gop_block, GopTimeAudio};
use crate::header::{ZmbzHeader, FIRST_GOP_OFFSET, HEADER_SIZE};
use crate::FrameBlock;

/// Serialize any `ContainerBlock` back to its canonical wire bytes.
/// (Kept for test helper backward compatibility.)
#[allow(dead_code)]
fn serialize_container_block_for_crc(
    block: &ContainerBlock,
    out: &mut Vec<u8>,
) -> Result<(), std::io::Error> {
    match block {
        ContainerBlock::Frame(f) => f.write(out),
        ContainerBlock::Gop(g) => g.write(out),
    }
    .map_err(|e| match e {
        ZmbzError::Io(inner) => inner,
        other => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{other}")),
    })
}

/// Remove the global stream CRC walk + cache.
/// each chunk carries its own CRC-32C, verified on read.
pub struct SeekableZmbcReader<R: Read + Seek> {
    header: ZmbzHeader,
    source: BufReader<R>,
    index: Option<ZmbzIndex>,
    /// Byte offset where frame blocks end (= index_start or file_size).
    stream_end: u64,
    /// Total file size, captured at construction time.
    file_size: u64,
    next_block_index: u64,
    /// true when the file uses fourcc-chunked format.
    #[allow(dead_code)]
    chunked: bool,
}

impl<R: Read + Seek> SeekableZmbcReader<R> {
    /// Read the header and (if the header advertises one) the footer
    /// index. The source must be at byte 0.
    ///
    /// auto-detects fourcc-chunked vs legacy flat format by
    /// peeking at the first 4 bytes. "ZMBC" → chunked (reads ZMBC
    /// chunk wrapper, verifies CRC, parses 32-byte header content).
    /// Otherwise → legacy flat format.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        let file_size = source.seek(std::io::SeekFrom::End(0))?;
        source.seek(std::io::SeekFrom::Start(0))?;
        let mut buf = BufReader::new(source);

        // Detect chunked vs flat: peek at first 4 bytes.
        let mut probe = [0u8; 12];
        let n = std::io::Read::read(&mut buf, &mut probe)?;
        if n < 12 {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file too small for header",
            )));
        }
        buf.seek(SeekFrom::Start(0))?;

        let chunked = ZmbzHeader::is_chunked(&probe);

        let header = if chunked {
            // read ZMBC chunk, verify CRC, parse header from content.
            // Prepend MAGIC since ZmbzHeader::read() expects 36 bytes.
            let (name, content) = read_chunk(&mut buf)?;
            if &name != b"ZMBC" {
                return Err(ZmbzError::BadMagic(name));
            }
            let mut full = Vec::with_capacity(HEADER_SIZE);
            full.extend_from_slice(&crate::header::MAGIC);
            full.extend_from_slice(&content);
            ZmbzHeader::read(&mut std::io::Cursor::new(&full))?
        } else {
            // Legacy flat format.
            ZmbzHeader::read(&mut buf)?
        };

        // ── Footer index parsing (best-effort) ──
        let (index, stream_end) = if header.flags.has_footer_index() {
            match ZmbzIndex::parse_from_end(&mut buf, 0, file_size) {
                Ok(mut idx) => {
                    idx.declared_frames = header.frame_count;

                    if chunked {
                        // each GOP chunk has its own CRC, verified
                        // on read. No global stream CRC walk needed.
                        buf.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
                    } else {
                        buf.seek(SeekFrom::Start(HEADER_SIZE as u64))?;
                    }

                    let index_start = idx.index_start();
                    (Some(idx), index_start)
                }
                Err(_) => {
                    // Footer corrupt — degrade gracefully.
                    let stream_pos = if chunked {
                        FIRST_GOP_OFFSET
                    } else {
                        HEADER_SIZE as u64
                    };
                    let end = file_size;
                    buf.seek(SeekFrom::Start(stream_pos))?;
                    (None, end)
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

    /// Borrow the parsed header (no allocation).
    pub fn header(&self) -> &ZmbzHeader {
        &self.header
    }

    /// Parsed footer index, if `FLAG_FOOTER_INDEX_PRESENT` was set in
    /// the header and parsing succeeded.
    pub fn index(&self) -> Option<&ZmbzIndex> {
        self.index.as_ref()
    }

    /// Total file size in bytes (snapshot taken at construction time).
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// global stream CRC was removed. Each chunk has its own
    /// CRC-32C, verified on read. Returns None.
    pub fn computed_stream_crc(&self) -> Option<u32> {
        None
    }

    /// Sequential read — returns the next [`ContainerBlock`].
    ///
    /// chunked format: reads the GOP\0 chunk (header + CRC-verified
    /// payload), then parses the GopBlock from the payload.
    /// Legacy flat format: dispatches on GOP_BLOCK bit as before.
    pub fn next_frame(&mut self) -> Result<Option<ContainerBlock>, ZmbzError> {
        if self.source.stream_position()? >= self.stream_end {
            return Ok(None);
        }
        let max_payload = self.header.width as usize
            * self.header.height as usize
            * self.header.pixel_format.bpp_bytes()
            * 4;
        let idx = self.next_block_index;

        if self.chunked {
            // Read GOP\0 chunk: header + CRC-verified payload.
            let (name, payload) = match crate::chunk::read_chunk(&mut self.source) {
                Ok(c) => c,
                Err(_) => return Ok(None),
            };
            if &name != b"GOP\0" {
                // Hit the ZIDX chunk or unknown chunk — end of GOPs.
                return Ok(None);
            }
            let gop = read_gop_block(
                &mut std::io::Cursor::new(&payload),
                idx,
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            self.next_block_index += 1;
            return Ok(Some(ContainerBlock::Gop(gop)));
        }

        // Legacy flat format.
        let result = read_container_block(
            &mut self.source,
            idx,
            max_payload,
            self.header.flags.has_per_gop_time_audio_block(),
        );
        match result {
            Ok(block) => {
                self.next_block_index += 1;
                Ok(block)
            }
            // When the footer index was advertised but is corrupt
            // (degraded streaming-only mode), BlockSizeExceedsFile means
            // we've read past the last frame into the index/trailer area —
            // treat as graceful EOF. A valid frame block never exceeds the
            // payload cap.
            Err(ZmbzError::BlockSizeExceedsFile { .. })
                if self.index.is_none() && self.header.flags.has_footer_index() =>
            {
                Ok(None)
            }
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

        if self.chunked {
            // read GOP\0 chunk, verify CRC, parse GopBlock from content.
            let (name, payload) = read_chunk(&mut self.source)?;
            if &name != b"GOP\0" {
                return Err(ZmbzError::EmptyFrame);
            }
            let gop = read_gop_block(
                &mut std::io::Cursor::new(&payload),
                kf_idx as u64,
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            let k = gop.frame_count as usize;
            let mut decoder = ZmbzDecoder::new(
                gop.gop_width,
                gop.gop_height,
                self.header.pixel_format.bpp(),
            );
            let gop_start_frame = kf_idx * k;
            let offset_in_gop = target_us
                .saturating_sub(gop_start_frame)
                .min(k.saturating_sub(1));
            let frames = decoder.decode_gop_atomic(
                &gop.video.gop_video_payload,
                self.header.compression,
                gop.video.gop_video_uncompressed,
                gop.video.keyframe_decompressed,
                k.saturating_sub(1) as u32,
            )?;
            return Ok(frames
                .get(offset_in_gop)
                .cloned()
                .unwrap_or_else(|| frames.last().cloned().unwrap()));
        }

        // Legacy flat format path.
        let mut decoder = ZmbzDecoder::new(
            self.header.width,
            self.header.height,
            self.header.pixel_format.bpp(),
        );
        let max_payload = self.height_bpp4_payload_cap();
        let mut peek = [0u8; 1];
        let n = self.source.read(&mut peek)?;
        if n == 0 {
            return Err(ZmbzError::EmptyFrame);
        }
        self.source.seek(SeekFrom::Current(-1))?;
        let is_gop = peek[0] & FrameFlags::FRAME_FLAG_GOP_BLOCK != 0;

        if is_gop {
            let gop = read_gop_block(
                &mut self.source,
                kf_idx as u64,
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            let k = gop.frame_count as usize;
            let gop_start_frame = kf_idx * k;
            let offset_in_gop = target_us
                .saturating_sub(gop_start_frame)
                .min(k.saturating_sub(1));
            let frames = decoder.decode_gop_atomic(
                &gop.video.gop_video_payload,
                self.header.compression,
                gop.video.gop_video_uncompressed,
                gop.video.keyframe_decompressed,
                k.saturating_sub(1) as u32,
            )?;
            return Ok(frames
                .get(offset_in_gop)
                .cloned()
                .unwrap_or_else(|| frames.last().cloned().unwrap()));
        }

        let gop_sz = if index.declared_frames > 0 {
            index.gop_frame_count()
        } else {
            1usize
        };
        let gop_start_frame = kf_idx * gop_sz;
        let offset_in_gop = target_us.saturating_sub(gop_start_frame);
        let block = match FrameBlock::read(&mut self.source, gop_start_frame as u64, max_payload)? {
            Some(b) => b,
            None => return Err(ZmbzError::EmptyFrame),
        };
        let mut decoded = decoder.decode(&block.video_payload, self.header.compression)?;
        for i in 1..=offset_in_gop {
            let frame_abs = (gop_start_frame + i) as u64;
            let block = match FrameBlock::read(&mut self.source, frame_abs, max_payload)? {
                Some(b) => b,
                None => return Err(ZmbzError::EmptyFrame),
            };
            decoded = decoder.decode(&block.video_payload, self.header.compression)?;
        }
        Ok(decoded)
    }

    /// §3.2 payload cap reused by `seek_to_frame` for the per-frame
    /// path. Returns `width × height × bpp_bytes × 4`; the GopBlock
    /// path has its own internal validation.
    fn height_bpp4_payload_cap(&self) -> usize {
        self.header.width as usize
            * self.header.height as usize
            * self.header.pixel_format.bpp_bytes()
            * 4
    }

    /// Read per-GOP stats (frame_count + compressed video size) from
    /// each GopBlock lead-in on disk.
    ///
    /// Returns an empty `Vec` when no footer index is present (the
    /// encoder's `--no-footer-index` opt-out path); callers that
    /// need per-GOP stats in that case should fall back to walking
    /// `next_frame()` and reading the `GopBlock` directly.
    ///
    /// The seekable reader is the right home for this method: it
    /// already owns the underlying `BufReader<R>` and the parsed
    /// `ZmbzIndex`, so the per-GOP seek+read+parse loop stays in
    /// one place. The reader's internal `BufReader` buffer is
    /// invalidated by each `seek` — that's the standard trade-off
    /// the seekable reader already makes for random-access support.
    ///
    /// Implementation cost: O(M) seeks + 28-byte reads (+15 more per
    /// GOP when §6.35's per-GOP time/audio block is active) where M is
    /// the GOP count. For a 2-hour movie at the default ~10s GOP
    /// interval (M ≈ 720) this is ≈20 KB of read traffic — cheap.
    ///
    /// Per-GOP stats are derived from the on-disk lead-in (NOT
    /// from `declared_frames / entries.len()` — that ceiling-div
    /// derivation is wrong for the trailing GOP, which almost
    /// always has a different frame count than the rest).
    pub fn gop_stats(&mut self) -> Result<Vec<crate::footer::GopStat>, ZmbzError> {
        use crate::footer::GopStat;

        let index = match &self.index {
            Some(idx) => idx,
            None => return Ok(Vec::new()),
        };
        let n = index.entries.len();
        let expect_time_audio = self.header.flags.has_per_gop_time_audio_block();
        let mut stats = Vec::with_capacity(n);
        for i in 0..n {
            let offset = index.gop_offset(i).expect("i in range of entries.len()");
            self.source.seek(SeekFrom::Start(offset))?;
            // chunked: skip the 12-byte GOP\0 chunk header.
            if self.chunked {
                self.source.seek(SeekFrom::Current(12))?;
            }
            // 28-byte GopBlock lead-in.
            let mut lead_in = [0u8; 28];
            self.source.read_exact(&mut lead_in)?;
            // gop_video_compressed: u32 LE at offset 0x01.
            let video_compressed =
                u32::from_le_bytes([lead_in[0x01], lead_in[0x02], lead_in[0x03], lead_in[0x04]]);
            // gop_audio_compressed: u32 LE at offset 0x0F.
            let audio_compressed =
                u32::from_le_bytes([lead_in[0x0F], lead_in[0x10], lead_in[0x11], lead_in[0x12]]);
            // frame_count: u16 LE at offset 0x0D.
            let frame_count = u16::from_le_bytes([lead_in[0x0D], lead_in[0x0E]]);

            // §6.35: read the optional 15-byte block right after the
            // 28-byte lead-in, or fall back to the header's uniform
            // values so every caller gets a resolved per-GOP view.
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

            // The parser-safety sanity in `read_gop_block` rejects
            // frame_count == 0; the on-disk value is authoritative.
            // If somehow it slipped through (corrupt file), the
            // `GopStat::new_with_time_audio` constructor returns
            // avg = 0.0 so the caller doesn't divide by zero.
            stats.push(GopStat::new_with_time_audio(
                frame_count,
                video_compressed,
                audio_compressed,
                gop_framerate_num,
                gop_framerate_den,
                gop_audio_sample_rate,
            ));
        }
        Ok(stats)
    }

    /// §6.35 R.8 lockstep migration: cumulative PCM-sample offsets at
    /// each GOP boundary, computed from [`Self::gop_stats`]'s resolved
    /// per-GOP framerate/sample-rate (on-disk when §6.35 is active,
    /// else the header's uniform values). `offsets[i]` is the total
    /// PCM sample count emitted by GOPs `0..i`; `offsets.len() ==
    /// gop_stats().len() + 1`.
    ///
    /// No current production caller needs random access into this
    /// table — `zmbc-player`'s audio decode walks GOPs sequentially
    /// and only needs GOP-relative math (see `zmbc-player/src/audio.rs`).
    /// This is the primitive ROADMAP §6.35 asks for as a `verify`-audit
    /// building block and for future random-access/export-audio use.
    pub fn gop_pcm_offsets(&mut self) -> Result<Vec<u64>, ZmbzError> {
        let stats = self.gop_stats()?;
        let mut offsets = Vec::with_capacity(stats.len() + 1);
        let mut cum: u64 = 0;
        offsets.push(0);
        for s in &stats {
            let num = s.gop_framerate_num.max(1) as u128;
            cum += ((s.frame_count as u128
                * s.gop_audio_sample_rate as u128
                * s.gop_framerate_den as u128)
                / num) as u64;
            offsets.push(cum);
        }
        Ok(offsets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{FrameBlock, FrameFlags};
    use crate::header::{
        AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, HEADER_SIZE,
    };
    use std::io::Cursor;

    fn make_header(width: u16, height: u16, count: u32) -> ZmbzHeader {
        ZmbzHeader {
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
        }
    }

    /// Write a.zmbc file that contains `frames` + optional footer index.
    /// Each element of `frames` is `(raw_rgb565_pixels, is_keyframe)`.
    /// If `with_footer` is true, emits Index Array + trailer and sets the
    /// footer flag in the header.
    fn write_zmbc(frames: &[(Vec<u8>, bool)], with_footer: bool) -> Vec<u8> {
        let width: u16 = 8;
        let height: u16 = 1;
        let mut buf = Vec::new();
        let mut header = make_header(width, height, frames.len() as u32);
        if with_footer {
            header.flags = HeaderFlags::FOOTER_PRESENT;
        }
        header.write(&mut buf).unwrap();

        // Track positions and stream-CRC so we can write a matching footer.
        let mut offsets: Vec<u64> = Vec::with_capacity(frames.len());
        let mut frame_crc = crc32c::crc32c(&buf[..HEADER_SIZE]); // include header

        // The previous version of this helper hand-rolled the inner
        // ZMBV wire format (a single byte flag + 6-byte preamble +
        // raw zlib-compressed pixels). The decoder rejects that with
        // "corrupt deflate stream" because the inner payload doesn't
        // match the format `ZmbzEncoder` actually produces. Use the
        // real encoder so the seekable tests exercise the same
        // path the production CLI does.
        let mut encoder = crate::encode::ZmbzEncoder::new(
            width,
            height,
            crate::header::PixelFormat::Rgb565,
            crate::header::CompressionType::Zlib,
        );

        for (raw_pixels, is_kf) in frames {
            let inner = if *is_kf {
                encoder.encode_keyframe(raw_pixels, None).unwrap()
            } else {
                encoder.encode_delta(raw_pixels).unwrap()
            };

            offsets.push(buf.len() as u64);
            let block = FrameBlock {
                flags: if *is_kf {
                    FrameFlags::EMPTY.with_keyframe(true)
                } else {
                    FrameFlags::EMPTY
                },
                video_payload: inner,
                audio_payload: vec![],
            };
            // Update stream CRC before writing — the CRC domain is
            // header + every frame block, NOT the index/trailer.
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            frame_crc = crc32c::crc32c_append(frame_crc, &block_bytes);
            buf.extend_from_slice(&block_bytes);
        }

        if with_footer {
            use crate::footer::{IndexEntry, Trailer};

            // Build GOPs: each GOP starts at a keyframe and contains all
            // frames up to (but not including) the next keyframe.
            let mut gop_sizes: Vec<u32> = Vec::new();
            let mut gop_start = 0usize;
            for (i, (_, kf)) in frames.iter().enumerate().skip(1) {
                if *kf {
                    // Size of GOP from gop_start to i-1.
                    let end_off = offsets[i];
                    let start_off = offsets[gop_start];
                    gop_sizes.push((end_off - start_off) as u32);
                    gop_start = i;
                }
            }
            // Last GOP runs to end of data.
            let last_size = (buf.len() as u64 - offsets[gop_start]) as u32;
            gop_sizes.push(last_size);

            let index_start = buf.len() as u64;
            for &size in &gop_sizes {
                IndexEntry {
                    keyframe_block_size: size,
                }
                .write(&mut buf)
                .unwrap();
            }
            Trailer::new(index_start, frame_crc)
                .write(&mut buf)
                .unwrap();

            // Update the header's frame_count to reflect how many GOPs
            // were actually written (though we still track frame count
            // as frames.len() — the header frame_count is the old
            // declared_count; the parse_from_end handler will detect
            // the mismatch and report FooterIndexWrongCount if needed).
        }
        buf
    }

    /// Build a chunked GOP-atomic `.zmbc` file for testing.
    fn write_zmbc_gop(
        header_flags: HeaderFlags,
        gops: &[(u16, Option<crate::GopTimeAudio>)],
    ) -> Vec<u8> {
        use crate::chunk::write_chunk;
        use crate::footer::ZIDX_SENTINEL;
        use crate::gop_block::{GopAudioStream, GopBlock, GopVideoStream};

        let mut header = make_header(8, 8, 0);
        header.flags = header_flags.with_footer_index(true);
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec(); // strip MAGIC

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        let mut gop_sizes: Vec<u32> = Vec::new();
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
            write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
            gop_sizes.push(chunk_size);
        }

        let mut zidx_content = Vec::new();
        for &size in &gop_sizes {
            zidx_content.extend_from_slice(&size.to_le_bytes());
        }
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        buf
    }

    #[test]
    fn gop_stats_resolves_uniform_from_header_when_time_audio_absent() {
        let buf = write_zmbc_gop(HeaderFlags::EMPTY, &[(3, None), (5, None)]);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 2);
        for s in &stats {
            // make_header() sets framerate 60/1, audio_sample_rate 0.
            assert_eq!(s.gop_framerate_num, 60);
            assert_eq!(s.gop_framerate_den, 1);
            assert_eq!(s.gop_audio_sample_rate, 0);
        }
        assert_eq!(stats[0].frame_count, 3);
        assert_eq!(stats[1].frame_count, 5);
    }

    #[test]
    fn gop_stats_resolves_per_gop_values_when_time_audio_present() {
        let ta0 = crate::GopTimeAudio {
            gop_framerate_num: 50,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 48_000,
            gop_audio_bits_per_sample: 16,
        };
        let ta1 = crate::GopTimeAudio {
            gop_framerate_num: 25,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 44_100,
            gop_audio_bits_per_sample: 16,
        };
        let flags = HeaderFlags::EMPTY.with_per_gop_framerate(true);
        let buf = write_zmbc_gop(flags, &[(50, Some(ta0)), (25, Some(ta1))]);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].gop_framerate_num, 50);
        assert_eq!(stats[0].gop_audio_sample_rate, 48_000);
        assert_eq!(stats[1].gop_framerate_num, 25);
        assert_eq!(stats[1].gop_audio_sample_rate, 44_100);

        // gop_pcm_offsets: GOP 0 = 50 frames @ 50fps @ 48kHz -> 48000
        // samples; GOP 1 = 25 frames @ 25fps @ 44.1kHz -> 44100 samples.
        let offsets = reader.gop_pcm_offsets().unwrap();
        assert_eq!(offsets, vec![0, 48_000, 48_000 + 44_100]);
    }

    #[test]
    fn constructors_compiles_and_header_visible() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], false);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert!(reader.index().is_none());
        assert!(matches!(
            reader.seek_to_frame(0).err(),
            Some(ZmbzError::NoFooterIndex)
        ));
    }

    #[test]
    fn no_footer_index_bit_set_zeroes_index_pointer() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], false);
        let reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        // Two different ways of expressing "no index".
        assert!(reader.index().is_none());
        assert_eq!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            0
        );
    }

    #[test]
    fn header_footer_flag_round_trips_through_seekable_constructor() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], true);
        let reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(
            reader.index().is_some(),
            "writer set the bit; reader should parse index"
        );
        assert_eq!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            crate::header::FLAG_FOOTER_INDEX_PRESENT,
        );
    }

    #[test]
    fn seek_to_frame_0_walks_a_single_keyframe() {
        let pixels = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let buf = write_zmbc(&[(pixels, true)], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let frame = reader.seek_to_frame(0).unwrap();
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 1);
        assert_eq!(frame.pixels.len(), 8 * 4);
        for chunk in frame.pixels.chunks_exact(4) {
            assert_eq!(chunk[0], 255, "R of RGB565 0xF800 must be 255");
            assert_eq!(chunk[1], 0, "G of RGB565 0xF800 must be 0");
            assert_eq!(chunk[2], 0, "B of RGB565 0xF800 must be 0");
            assert_eq!(chunk[3], 255);
        }
    }

    #[test]
    fn seek_to_mid_stream_frame_finds_nearest_prior_keyframe() {
        // Stream pattern: K D D D K D D D (frames 0..7, 2 GOPs × 4 frames).
        // The O.9/GOP index assumes a uniform keyframe interval, so GOP
        // boundaries line up with uniform frame-per-GOP division.
        // All frames carry the same RGB565 red pixels for simplicity so
        // a regression in `seek_to_frame` lands as pixel bytes wrong,
        // not as RGBA channel drift.
        let red_pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (red_pixels.clone(), true),  // 0 K — GOP 0
            (red_pixels.clone(), false), // 1 D
            (red_pixels.clone(), false), // 2 D
            (red_pixels.clone(), false), // 3 D
            (red_pixels.clone(), true),  // 4 K — GOP 1
            (red_pixels.clone(), false), // 5 D
            (red_pixels.clone(), false), // 6 D
            (red_pixels.clone(), false), // 7 D
        ];
        let buf = write_zmbc(&frames, true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        // Seeking past the last keyframe should still work — it picks
        // the previous keyframe at offset 4 and replays 3 deltas.
        for target in 0..frames.len() as u64 {
            let frame = reader.seek_to_frame(target).unwrap();
            assert_eq!(frame.pixels.len(), 8 * 4);
            for chunk in frame.pixels.chunks_exact(4) {
                assert_eq!(chunk[0], 255);
            }
        }
    }

    #[test]
    fn seek_to_frame_out_of_range_errors_with_frame_out_of_range() {
        let buf = write_zmbc(
            &[(
                vec![0xF800u16.to_le_bytes(); 8]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
                true,
            )],
            true,
        );
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let err = reader.seek_to_frame(99).err().unwrap();
        assert!(matches!(
            err,
            ZmbzError::FrameOutOfRange {
                target: 99,
                count: 1
            }
        ));
    }

    #[test]
    fn streamer_with_footer_still_works_as_a_plain_zmbc_reader() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames = vec![
            (pixels.clone(), true),
            (pixels.clone(), false),
            (pixels, true),
        ];
        let buf = write_zmbc(&frames, true);

        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        // First frame is a keyframe per the index. The container
        // dispatcher picks `Frame` here (no GOP_BLOCK bit set on these
        // test blocks); match into Frame{..} to access the inner flag
        // byte without breaking the polymorphic return type.
        let f0 = reader.next_frame().unwrap().unwrap();
        match &f0 {
            ContainerBlock::Frame(f) => {
                assert_ne!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        let f1 = reader.next_frame().unwrap().unwrap();
        match &f1 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        let f2 = reader.next_frame().unwrap().unwrap();
        match &f2 {
            ContainerBlock::Frame(f) => {
                assert_ne!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    /// Regression: corrupt reserved header bytes (offset 0x21..0x27) must
    /// NOT shift the frame block read position. The scratch_pal8 encoder bug
    /// wrote non-zero bytes (0xF9 / 0x76) into the reserved region. The
    /// reader consumes exactly HEADER_SIZE (36) bytes for the header regardless of reserved
    /// byte values, so frame blocks that follow must still parse correctly.
    ///
    /// This guards the "non-zero reserved bytes" symptom. See also
    /// [`corrupt_reserved_byte_causes_frame_block_size_blowup`] for the
    /// "frame size miscalc" symptom.
    #[test]
    fn non_zero_reserved_bytes_do_not_shift_frame_block_position() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (pixels.clone(), true),  // 0 K
            (pixels.clone(), false), // 1 D
            (pixels.clone(), true),  // 2 K
        ];
        // Write without footer index so the CRC walk doesn't fail — the
        // corruption happens AFTER CRC computation. The seekable reader
        // will still stream frames sequentially.
        let mut buf = write_zmbc(&frames, false);

        // Sanity: reserved bytes start zero before corruption.
        // (Offset 0x21 = byte 33 in the 36-byte header; the 3 reserved bytes.)
        let res_off = HEADER_SIZE - 3;
        assert_eq!(
            &buf[res_off..res_off + 3],
            &[0u8; 3],
            "precondition: reserved bytes zero"
        );

        // Corrupt reserved byte at offset 0x21 (byte 33) with 0xF9,
        // matching the scratch_pal8 m0 fingerprint.
        buf[res_off] = 0xF9;

        // The reader must still parse the header and every frame block.
        // The HEADER_SIZE-byte header consumption is byte-accurate regardless of
        // reserved byte values.
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert_eq!(reader.header().height, 1);
        assert!(
            reader.index().is_none(),
            "no footer index (write_zmbc with with_footer=false)"
        );

        // All three frame blocks must read correctly.
        let mut count = 0usize;
        while let Some(block) = reader
            .next_frame()
            .expect("frame block must read despite corrupted reserved bytes")
        {
            count += 1;
            match &block {
                ContainerBlock::Frame(f) => {
                    assert!(
                        !f.video_payload.is_empty(),
                        "video payload must be non-empty"
                    );
                }
                ContainerBlock::Gop(g) => {
                    assert!(
                        !g.video.gop_video_payload.is_empty(),
                        "video payload must be non-empty"
                    );
                }
            }
        }
        assert_eq!(
            count,
            frames.len(),
            "all frame blocks must be readable despite corrupted reserved bytes"
        );
    }

    /// Regression: a corrupt frame block size field (reading as ~3.3 GiB,
    /// matching the scratch_pal8 fingerprint `0xd10c024f` = 3.5 GB) must
    /// be rejected with an appropriate error, not cause undefined behaviour.
    /// The reserved byte is also corrupted (0xF9 at offset 0x21) to match
    /// the full scratch_pal8 scenario: both symptoms present simultaneously.
    #[test]
    fn corrupt_reserved_byte_causes_frame_block_size_blowup() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        // Write a valid single-frame .zmbc (no footer) first.
        let mut buf = write_zmbc(&[(pixels, true)], false);

        // Sanity: reserved bytes start zero.
        // (Offset 0x21 = byte 33 in the 36-byte header; the 3 reserved bytes.)
        let res_off = HEADER_SIZE - 3;
        assert_eq!(&buf[res_off..res_off + 3], &[0u8; 3], "precondition");

        // Corrupt reserved byte at offset 0x21 (byte 33) with 0xF9
        // (scratch_pal8 m0 fingerprint).
        buf[res_off] = 0xF9;

        // Now overwrite the frame block's size field (u32 LE at header
        // offset + 1 byte for the flags byte) with the scratch_pal8
        // fingerprint value 0xd10c024f = 3,507,225,167 bytes.
        // The frame block starts at byte HEADER_SIZE (36) (after the 36-byte header).
        // Offset: HEADER_SIZE (36) + 1 (flags byte) = 37.
        let frame_size_offset = crate::header::HEADER_SIZE + 1;
        assert!(
            buf.len() > frame_size_offset + 4,
            "buffer must be large enough to patch the size field"
        );
        let huge_size: u32 = 0xd10c024f; // 3,507,225,167 — scratch_pal8 value
        buf[frame_size_offset..frame_size_offset + 4].copy_from_slice(&huge_size.to_le_bytes());

        // Open with SeekableZmbcReader — header parsing must succeed
        // despite the corrupted reserved byte.
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).expect("header must parse");

        // Attempting to read the corrupt frame block must fail with a
        // block-size-related error (not a panic or silent misinterpretation).
        let err = reader
            .next_frame()
            .expect_err("corrupt frame block size must be rejected");
        match &err {
            ZmbzError::BlockSizeExceedsFile { .. } | ZmbzError::Io(_) => {
                // Any of these is an appropriate rejection.
            }
            other => panic!("expected block-size or IO error, got {other:?}"),
        }
    }

    /// Regression test for the graceful corrupt-footer fallback:
    /// when `FLAG_FOOTER_INDEX_PRESENT` is set but the trailer bytes are
    /// unreadable, `SeekableZmbcReader::new` must still succeed and expose
    /// when `FLAG_FOOTER_INDEX_PRESENT` is set but the trailer bytes are
    /// unreadable, `SeekableZmbcReader::new` must still succeed and expose
    /// a streaming-only reader (`index() == None`). Sequential
    /// `next_frame()` must walk every intact frame block without panic.
    #[test]
    fn corrupt_footer_falls_back_to_streaming_only() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (pixels.clone(), true),  // 0 K
            (pixels.clone(), false), // 1 D
            (pixels.clone(), true),  // 2 K
        ];
        let mut buf = write_zmbc(&frames, true);

        // Stomp the trailer (last TRAILER_SIZE bytes) so
        // `ZmbzIndex::parse_from_end` fails on magic / CRC, while the
        // frame blocks themselves stay intact.
        let stomp_off = buf.len() - crate::footer::TRAILER_SIZE;
        for b in &mut buf[stomp_off..] {
            *b ^= 0xFF;
        }

        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.index().is_none(), "corrupt footer → index is None");
        assert_ne!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            0,
            "header bit still set — we degrade, we don't lie about it"
        );

        let mut decoded = 0;
        while let Some(_block) = reader
            .next_frame()
            .expect("frame block must decode despite corrupt trailer")
        {
            decoded += 1;
        }
        assert_eq!(
            decoded,
            frames.len(),
            "streamed every frame; corrupt trailer did not prevent sequential reads"
        );

        // Random-access should be unavailable, but cleanly — not a panic.
        // The corrupt-footer contract is: we degrade to streaming-only.
        assert!(
            matches!(reader.seek_to_frame(0), Err(ZmbzError::NoFooterIndex)),
            "seek_to_frame must report NoFooterIndex when footer is corrupt"
        );
    }
}
