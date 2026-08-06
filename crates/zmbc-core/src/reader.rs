#![allow(clippy::doc_lazy_continuation)]
use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::chunk::{read_chunk, CHUNK_HEADER_SIZE};
use crate::container_block::{read_container_block, ContainerBlock};
use crate::error::ZmbzError;
use crate::footer::ZmbcIndex;
use crate::gop_block::read_gop_block;
use crate::header::{ZmbcHeader, FIRST_GOP_OFFSET, HEADER_SIZE, MAGIC};

/// A streaming reader for `.zmbc` files.
///
/// Wraps a buffered byte source, parses the header on construction, and
/// provides an iterator-like interface for reading successive [`ContainerBlock`]s.
///
/// **Index-aware:** the §E.7 at-start ZIDX chunk (detected by the `ZIDX`
/// fourcc at [`FIRST_GOP_OFFSET`]) marks where the GOP stream ends; the
/// reader stops there and never reads appended chunks (e.g. `META`) as
/// frame blocks.
pub struct ZmbcReader<R: Read + Seek> {
    header: ZmbcHeader,
    source: BufReader<R>,
    frame_index: u64,
    bytes_read: u64,
    stream_end: Option<u64>,
    chunked: bool,
}

impl<R: Read + Seek> ZmbcReader<R> {
    /// Construct a new `ZmbcReader` by reading and validating the header from `source`.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        let file_size = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let mut buf_reader = BufReader::new(source);

        let mut probe = [0u8; 12];
        let n = std::io::Read::read(&mut buf_reader, &mut probe)?;
        if n < 12 {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file too small for header",
            )));
        }
        buf_reader.seek(SeekFrom::Start(0))?;

        let chunked = ZmbcHeader::is_chunked(&probe);

        let header = if chunked {
            let (name, content) = read_chunk(&mut buf_reader)?;
            if &name != b"ZMBC" {
                return Err(ZmbzError::BadMagic(name));
            }
            let mut full = Vec::with_capacity(HEADER_SIZE);
            full.extend_from_slice(&MAGIC);
            full.extend_from_slice(&content);
            ZmbcHeader::read(&mut std::io::Cursor::new(&full))?
        } else {
            ZmbcHeader::read(&mut buf_reader)?
        };

        let base_offset = if chunked {
            FIRST_GOP_OFFSET
        } else {
            HEADER_SIZE as u64
        };

        // §E.7: the ZIDX index chunk always sits right after the ZMBC
        // header (the only layout). Detection is a fourcc peek at
        // FIRST_GOP_OFFSET: "ZIDX" → parse the index (the sequential walk
        // starts at gop_base and ends at gop_base + Σ entry sizes, so
        // appended chunks like META are never walked as frames); any other
        // fourcc → no index (e.g. `--no-footer-index`) and the walk scans
        // to EOF. A bogus ZIDX CRC falls back to scanning to EOF, still
        // trusting only the chunk header's length to skip the ZIDX chunk.
        let mut start_offset = base_offset;
        let stream_end = if chunked {
            buf_reader.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
            let fourcc = match crate::chunk::read_chunk_header(&mut buf_reader) {
                Ok(h) => h.name,
                Err(_) => [0u8; 4],
            };
            if &fourcc == b"ZIDX" {
                match ZmbcIndex::parse_from_start(&mut buf_reader, 0, header.gop_count, file_size) {
                    Ok(idx) => {
                        start_offset = idx.gop_base;
                        let end = idx.stream_end();
                        buf_reader.seek(SeekFrom::Start(start_offset))?;
                        Some(end)
                    }
                    Err(_) => {
                        buf_reader.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
                        let gop_base = match crate::chunk::read_chunk_header(&mut buf_reader) {
                            Ok(h) if &h.name == b"ZIDX" => {
                                FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + h.length as u64
                            }
                            _ => FIRST_GOP_OFFSET,
                        };
                        start_offset = gop_base;
                        buf_reader.seek(SeekFrom::Start(start_offset))?;
                        None
                    }
                }
            } else {
                buf_reader.seek(SeekFrom::Start(base_offset))?;
                None
            }
        } else {
            buf_reader.seek(SeekFrom::Start(base_offset))?;
            None
        };

        Ok(Self {
            header,
            source: buf_reader,
            frame_index: 0,
            bytes_read: start_offset,
            stream_end,
            chunked,
        })
    }

    /// Borrow the parsed header.
    pub fn header(&self) -> &ZmbcHeader {
        &self.header
    }

    /// Read the next [`ContainerBlock`] from the stream.
    ///
    /// For fourcc-chunked files, each block is wrapped in a `GOP\0`
    /// chunk with a 12-byte header + CRC.
    ///
    /// Returns `Ok(None)` when the end of the stream is reached cleanly.
    pub fn next_frame(&mut self) -> Result<Option<ContainerBlock>, ZmbzError> {
        if let Some(end) = self.stream_end {
            if self.bytes_read >= end || end.saturating_sub(self.bytes_read) < 13 {
                return Ok(None);
            }
        }

        let idx = self.frame_index;

        if self.chunked {
            return self.next_chunked_frame(idx);
        }

        let block = read_container_block(
            &mut self.source,
            idx,
            self.header.flags.has_per_gop_pixel_format(),
            self.header.flags.has_per_gop_time_audio_block(),
        )?;
        if let Some(ref b) = block {
            self.frame_index += 1;
            self.bytes_read += b.on_wire_len() as u64;
        }
        Ok(block)
    }

    /// chunked path for `next_frame`.
    fn next_chunked_frame(&mut self, idx: u64) -> Result<Option<ContainerBlock>, ZmbzError> {
        loop {
            if let Some(stream_end) = self.stream_end {
                if self.bytes_read >= stream_end {
                    return Ok(None);
                }
            }

            let mut peek = [0u8; 1];
            let n = self.source.read(&mut peek)?;
            if n == 0 {
                return Ok(None);
            }
            self.source.seek(SeekFrom::Current(-1))?;

            let (name, payload) = read_chunk(&mut self.source)?;
            let chunk_len = (CHUNK_HEADER_SIZE + payload.len()) as u64;

            match &name {
                b"GOP\0" => {
                    let gop = read_gop_block(
                        &mut std::io::Cursor::new(&payload),
                        idx,
                        self.header.flags.has_per_gop_pixel_format(),
                        self.header.flags.has_per_gop_time_audio_block(),
                    )?
                    .ok_or(ZmbzError::EmptyFrame)?;
                    self.frame_index += 1;
                    self.bytes_read += chunk_len;
                    return Ok(Some(ContainerBlock::Gop(gop)));
                }
                b"ZIDX" => {
                    if let Some(stream_end) = self.stream_end {
                        self.bytes_read = stream_end;
                    }
                    return Ok(None);
                }
                _ => {
                    self.bytes_read += chunk_len;
                }
            }
        }
    }

    /// Consume the reader and return the inner buffered source.
    pub fn into_inner(self) -> BufReader<R> {
        self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::write_chunk;
    use crate::encode::ZmbzEncoder;
    use crate::gop_block::{GopAudioStream, GopBlock};
    use crate::header::{AudioCodec, CompressionType, Framerate, PixelFormat};
    use std::io::Cursor;

    fn sample_header() -> ZmbcHeader {
        ZmbcHeader {
            width: 320,
            height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
            audio_channels: 2,
            audio_sample_rate: 44_100,
            framerate: Framerate {
                num: 6000,
                den: 100,
            },
            frame_count: 0,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 16,
            display_aspect_ratio: crate::header::PAR_SQUARE,
            gop_count: 0,
        }
    }

    fn build_gop_block(encoder: &mut ZmbzEncoder, frame_count: u16, gop_idx: usize) -> GopBlock {
        let width = encoder.width();
        let height = encoder.height();
        let pf = encoder.pixel_format();
        let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frame_count as usize);
        for fi in 0..frame_count as usize {
            let id = (gop_idx * frame_count as usize + fi) as u8;
            frames.push(vec![
                id.to_le_bytes()[0];
                width as usize * height as usize * pf.bpp_bytes()
            ]);
        }
        let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let video = encoder
            .encode_gop_atomic_video(&slices, None)
            .expect("encode GOP video");
        GopBlock::with_audio(
            frame_count,
            video,
            GopAudioStream::default(),
            width,
            height,
            0xFF,
        )
    }

    #[test]
    fn read_header_then_gop_blocks() {
        let mut buf = Vec::new();
        let header = sample_header();
        header.write(&mut buf).unwrap();

        let mut enc = ZmbzEncoder::new(320, 200, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop1 = build_gop_block(&mut enc, 2, 0);
        gop1.write(&mut buf).unwrap();
        let gop2 = build_gop_block(&mut enc, 3, 1);
        gop2.write(&mut buf).unwrap();

        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);

        let b1 = reader.next_frame().unwrap().unwrap();
        match &b1 {
            ContainerBlock::Gop(g) => assert_eq!(g.frame_count, 2),
        }

        let b2 = reader.next_frame().unwrap().unwrap();
        match &b2 {
            ContainerBlock::Gop(g) => assert_eq!(g.frame_count, 3),
        }

        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn empty_file_after_header_returns_no_frames() {
        let mut buf = Vec::new();
        let h = ZmbcHeader {
            width: 640,
            height: 480,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate {
                num: 3000,
                den: 100,
            },
            frame_count: 0,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: crate::header::PAR_SQUARE,
            gop_count: 0,
        };
        h.write(&mut buf).unwrap();
        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn read_header_then_one_o9b_gop_block_dispatches_via_container_block() {
        let mut buf = Vec::new();
        let mut header = sample_header();
        header.frame_count = 1;
        header.audio_codec = AudioCodec::None;
        header.audio_channels = 0;
        header.audio_sample_rate = 0;
        header.audio_bits_per_sample = 0;
        header.write(&mut buf).unwrap();

        let mut enc = ZmbzEncoder::new(320, 200, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop = build_gop_block(&mut enc, 1, 0);
        gop.write(&mut buf).unwrap();

        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        let parsed = reader.next_frame().unwrap().expect("GOP must dispatch");
        match &parsed {
            ContainerBlock::Gop(g) => {
                assert!(g.is_keyframe());
                assert!(g.flags.is_gop_block());
                assert_eq!(g.frame_count, 1);
            }
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    /// §E.7 at-start helper: wrap GOP blocks as chunks and prepend a ZIDX
    /// chunk (u32 count + 5-byte entries) right after the ZMBC header chunk.
    fn build_at_start_zmbc(header: &ZmbcHeader, gop_blocks: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(gop_blocks.len());
        let mut gop_chunks: Vec<Vec<u8>> = Vec::with_capacity(gop_blocks.len());
        for (frame_count, block_bytes) in gop_blocks {
            gop_chunk_sizes.push((crate::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
            let _ = frame_count;
            gop_chunks.push(block_bytes.clone());
        }

        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&(gop_blocks.len() as u32).to_le_bytes());
        for (chunk_size, (frame_count, _)) in gop_chunk_sizes.iter().zip(gop_blocks.iter()) {
            zidx_content.extend_from_slice(&chunk_size.to_le_bytes());
            zidx_content.push((*frame_count).min(u8::MAX as u16) as u8);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for block_bytes in &gop_chunks {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    #[test]
    fn footer_aware_reader_stops_at_index_array_boundary() {
        let mut header = sample_header();
        header.frame_count = 2;
        header.gop_count = 2;

        let mut enc = ZmbzEncoder::new(320, 200, PixelFormat::Rgb565, CompressionType::Zlib);
        let gop1 = build_gop_block(&mut enc, 1, 0);
        let mut gop1_bytes = Vec::new();
        gop1.write(&mut gop1_bytes).unwrap();
        let gop2 = build_gop_block(&mut enc, 1, 1);
        let mut gop2_bytes = Vec::new();
        gop2.write(&mut gop2_bytes).unwrap();

        let buf = build_at_start_zmbc(&header, &[(1, gop1_bytes), (1, gop2_bytes)]);

        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().gop_count, 2);

        let fr1 = reader.next_frame().unwrap().unwrap();
        match &fr1 {
            ContainerBlock::Gop(_) => {}
        }

        let fr2 = reader.next_frame().unwrap().unwrap();
        match &fr2 {
            ContainerBlock::Gop(_) => {}
        }

        assert!(reader.next_frame().unwrap().is_none());
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn footer_aware_reader_handles_empty_frame_list_with_footer_only() {
        let mut header = sample_header();
        header.frame_count = 0;
        header.gop_count = 0;

        // At-start ZIDX with zero entries (u32 count = 0, no entry bytes).
        let mut buf = Vec::new();
        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&0u32.to_le_bytes());
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn read_chunked_gop_blocks_and_footer() {
        let width: u16 = 16;
        let height: u16 = 16;
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zlib;

        let mut header = sample_header();
        header.width = width;
        header.height = height;
        header.pixel_format = pixel_format;
        header.compression = compression;
        header.audio_codec = AudioCodec::None;
        header.audio_channels = 0;
        header.audio_sample_rate = 0;
        header.audio_bits_per_sample = 0;
        let frames_per_gop: &[usize] = &[3, 3];
        header.frame_count = frames_per_gop.iter().map(|&n| n as u32).sum();
        header.gop_count = frames_per_gop.len() as u32;

        let mut gop_blocks: Vec<(u16, Vec<u8>)> = Vec::new();
        let mut enc = ZmbzEncoder::new(width, height, pixel_format, compression);
        for (gop_idx, &gop_frame_count) in frames_per_gop.iter().enumerate() {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(gop_frame_count);
            for frame_idx in 0..gop_frame_count {
                let id = (gop_idx * gop_frame_count + frame_idx) as u8;
                frames.push(vec![
                    id.to_le_bytes()[0];
                    width as usize * height as usize * 2
                ]);
            }
            let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            let video_stream = enc
                .encode_gop_atomic_video(&slices, None)
                .expect("encode GOP");
            let block = GopBlock::with_audio(
                gop_frame_count as u16,
                video_stream,
                GopAudioStream::default(),
                width,
                height,
                0xFF,
            );
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            gop_blocks.push((gop_frame_count as u16, block_bytes));
        }

        let buf = build_at_start_zmbc(&header, &gop_blocks);

        let mut reader = ZmbcReader::new(Cursor::new(buf)).unwrap();
        let mut total_frames = 0usize;
        while let Some(block) = reader.next_frame().unwrap() {
            match block {
                ContainerBlock::Gop(g) => total_frames += g.frame_count as usize,
            }
        }
        assert_eq!(total_frames, header.frame_count as usize);
    }
}
