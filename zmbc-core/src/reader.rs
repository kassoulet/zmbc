#![allow(clippy::doc_lazy_continuation)]
use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::chunk::{read_chunk, CHUNK_HEADER_SIZE};
use crate::container_block::{read_container_block, ContainerBlock};
use crate::error::ZmbzError;
use crate::footer::ZmbzIndex;
use crate::gop_block::read_gop_block;
use crate::header::{ZmbzHeader, FIRST_GOP_OFFSET, HEADER_SIZE, MAGIC};

/// A streaming reader for `.zmbc` files.
///
/// Wraps a buffered byte source, parses the header on construction, and
/// provides an iterator-like interface for reading successive [`FrameBlock`]s.
///
/// **Footer-aware:** if the header's `FLAG_FOOTER_INDEX_PRESENT` bit is
/// set, the reader stops at the start of the Index Array and never reads
/// the Trailer bytes as a frame block. This requires `R: Read + Seek`
/// so the constructor can determine the file size and compute the
/// footer boundary from `header.frame_count`. All real sources
/// (`File`, `Cursor`) implement both traits.
///
/// # Example
///
/// ```no_run
/// # use std::fs::File;
/// # use zmbc_core::ZmbcReader;
/// let file = File::open("demo.zmbc").unwrap();
/// let mut reader = ZmbcReader::new(file).unwrap();
/// println!("{}×{} @ {:.4} Hz", reader.header().width, reader.header().height,
/// reader.header().framerate.hz());
/// while let Some(frame) = reader.next_frame().unwrap() {
/// // decode frame.video_payload / frame.audio_payload
/// }
/// ```
pub struct ZmbzReader<R: Read + Seek> {
    header: ZmbzHeader,
    source: BufReader<R>,
    frame_index: u64,
    /// Number of bytes consumed from the stream by successful
    /// `FrameBlock::read` calls plus the header region. Tracked
    /// manually (not via `seek(SeekFrom::Current(0))`) so the
    /// BufReader's internal 8KB buffer is preserved across frame
    /// reads — `seek(Current(0))` would discard the buffer and force
    /// a re-fill from the inner reader on every call.
    bytes_read: u64,
    /// If `Some`, stop reading frame blocks when `bytes_read`
    /// reaches or exceeds this byte offset, or when fewer than 13
    /// bytes remain (the min FrameBlock lead-in size). Set when the
    /// header's `FLAG_FOOTER_INDEX_PRESENT` is set, so the Index
    /// Array bytes are not misread as frame blocks.
    stream_end: Option<u64>,
    /// true when the file uses fourcc-chunked format.
    #[allow(dead_code)]
    chunked: bool,
}

impl<R: Read + Seek> ZmbzReader<R> {
    /// Construct a new `ZmbcReader` by reading and validating the header from
    /// `source`.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        // Seek to EOF to get the total file size, then back to 0 so
        // the BufReader can re-read the header. This is the only way
        // to compute the footer boundary without a `Read` adapter.
        let file_size = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let mut buf_reader = BufReader::new(source);

        // auto-detect chunked vs flat format.
        // Both start with "ZMBC" at byte 0. Chunked: bytes 4-7 = length=32
        // (u32 LE → 0x20 0x00 0x00 0x00). Flat: bytes 4-5 = VERSION=1
        // (u16 LE → 0x01 0x00).
        let mut probe = [0u8; 12];
        let n = std::io::Read::read(&mut buf_reader, &mut probe)?;
        if n < 12 {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file too small for header",
            )));
        }
        buf_reader.seek(SeekFrom::Start(0))?;

        let chunked = ZmbzHeader::is_chunked(&probe);

        let header = if chunked {
            // read ZMBC chunk, verify CRC, parse header from
            // content (prepend MAGIC since ZmbzHeader::read expects 36 bytes).
            let (name, content) = read_chunk(&mut buf_reader)?;
            if &name != b"ZMBC" {
                return Err(ZmbzError::BadMagic(name));
            }
            let mut full = Vec::with_capacity(HEADER_SIZE);
            full.extend_from_slice(&MAGIC);
            full.extend_from_slice(&content);
            ZmbzHeader::read(&mut std::io::Cursor::new(&full))?
        } else {
            // Legacy flat format.
            ZmbzHeader::read(&mut buf_reader)?
        };

        let base_offset = if chunked {
            FIRST_GOP_OFFSET
        } else {
            HEADER_SIZE as u64
        };

        // Footer-awareness: use ZmbzIndex::parse_from_end (ZIDX
        // chunk discovery) when the footer flag is set. The old Trailer
        // path at EOF-16 is still handled as a legacy fallback inside
        // parse_from_end.
        let stream_end = if header.flags.has_footer_index() {
            match ZmbzIndex::parse_from_end(&mut buf_reader, 0, file_size) {
                Ok(idx) => {
                    let end = idx.index_start();
                    buf_reader.seek(SeekFrom::Start(base_offset))?;
                    Some(end)
                }
                Err(_) => {
                    // Footer corrupt — degrade gracefully.
                    buf_reader.seek(SeekFrom::Start(base_offset))?;
                    None
                }
            }
        } else {
            buf_reader.seek(SeekFrom::Start(base_offset))?;
            None
        };

        Ok(Self {
            header,
            source: buf_reader,
            frame_index: 0,
            bytes_read: base_offset,
            stream_end,
            chunked,
        })
    }

    /// Borrow the parsed header.
    pub fn header(&self) -> &ZmbzHeader {
        &self.header
    }

    /// Read the next [`ContainerBlock`] from the stream.
    ///
    /// Each call returns one container unit on disk — either a
    /// legacy per-frame [`crate::FrameBlock`] (13-byte lead-in + video/audio
    /// payloads) or an O.9b [`crate::GopBlock`] (28-byte lead-in +
    /// per-GOP video/audio blobs). For fourcc-chunked files, each
    /// block is wrapped in a `GOP\0` chunk with a 12-byte header + CRC.
    ///
    /// Returns `Ok(None)` when the end of the stream is reached
    /// cleanly. When the header advertises a footer, the reader also
    /// returns `Ok(None)` when it reaches the Index Array boundary so
    /// the footer bytes are never misread as a frame/block lead-in.
    pub fn next_frame(&mut self) -> Result<Option<ContainerBlock>, ZmbzError> {
        // Footer-awareness guard. Check `bytes_read` (tracked
        // manually) rather than calling `seek(SeekFrom::Current(0))`,
        // which would discard the BufReader's internal buffer and
        // force a re-fill on every frame.
        if let Some(end) = self.stream_end {
            if self.bytes_read >= end || end.saturating_sub(self.bytes_read) < 13 {
                return Ok(None);
            }
        }

        let idx = self.frame_index;

        if self.chunked {
            return self.next_chunked_frame(idx);
        }

        // §3.2 cap: 4× framebuffer covers worst-case delta. Only the
        // FrameBlock branch consumes this — the GopBlock branch has
        // its own internal validation.
        let max_payload = (self.header.width as u64
            * self.header.height as u64
            * self.header.pixel_format.bpp_bytes() as u64
            * 4) as usize;
        let block = read_container_block(
            &mut self.source,
            idx,
            max_payload,
            self.header.flags.has_per_gop_time_audio_block(),
        )?;
        if let Some(ref b) = block {
            self.frame_index += 1;
            self.bytes_read += b.on_wire_len() as u64;
        }
        Ok(block)
    }

    /// chunked path for `next_frame`.
    ///
    /// Reads chunks until it finds a `GOP\0` chunk (parsed into a
    /// [`ContainerBlock::Gop`]), reaches the `ZIDX` footer chunk, or
    /// hits EOF. Unknown chunk types are skipped, so the reader is
    /// forward-compatible with future chunks such as `META`.
    fn next_chunked_frame(&mut self, idx: u64) -> Result<Option<ContainerBlock>, ZmbzError> {
        loop {
            // Stop before the footer index chunk, if we know where it starts.
            if let Some(stream_end) = self.stream_end {
                if self.bytes_read >= stream_end {
                    return Ok(None);
                }
            }

            // Peek one byte to detect clean EOF at a chunk boundary. A
            // truncated chunk (EOF in the middle of header/payload) will
            // surface as an error from read_chunk below, not as a clean 0-byte
            // read, so we only return Ok(None) when there is genuinely no
            // more data.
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
                        self.header.flags.has_per_gop_time_audio_block(),
                    )?
                    .ok_or(ZmbzError::EmptyFrame)?;
                    self.frame_index += 1;
                    self.bytes_read += chunk_len;
                    return Ok(Some(ContainerBlock::Gop(gop)));
                }
                // Reached the footer index chunk — leave it unread and stop.
                b"ZIDX" => {
                    if let Some(stream_end) = self.stream_end {
                        self.bytes_read = stream_end;
                    }
                    return Ok(None);
                }
                // Skip unknown / metadata chunks in the streaming path.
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
    use crate::container_block::ContainerBlock;
    use crate::encode::ZmbzEncoder;
    use crate::footer::ZIDX_SENTINEL;
    use crate::frame::{FrameBlock, FrameFlags};
    use crate::gop_block::{GopAudioStream, GopBlock, GopVideoStream};
    use crate::header::{AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat};
    use std::io::Cursor;

    fn sample_header() -> ZmbzHeader {
        ZmbzHeader {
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
        }
    }

    #[test]
    fn read_header_then_two_frame_blocks() {
        let mut buf = Vec::new();
        let header = sample_header();
        header.write(&mut buf).unwrap();
        FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![1, 2],
            audio_payload: vec![3],
        }
        .write(&mut buf)
        .unwrap();
        FrameBlock {
            flags: FrameFlags::EMPTY,
            video_payload: vec![4, 5, 6],
            audio_payload: vec![],
        }
        .write(&mut buf)
        .unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);

        // ContainerBlock dispatch — pre-O.9b files come back as
        // `Frame` variants; O.9b files come back as `Gop`.
        let fr1 = reader.next_frame().unwrap().unwrap();
        match &fr1 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.video_payload, vec![1, 2]);
                assert_eq!(f.audio_payload, vec![3]);
                assert!(f.is_keyframe());
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }

        let fr2 = reader.next_frame().unwrap().unwrap();
        match &fr2 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.video_payload, vec![4, 5, 6]);
                assert_eq!(f.audio_payload, Vec::<u8>::new());
                assert!(!f.is_keyframe());
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }

        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn empty_file_after_header_returns_no_frames() {
        let mut buf = Vec::new();
        let h = ZmbzHeader {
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
        };
        h.write(&mut buf).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn corrupt_frame_payload_surfaces_checksum_mismatch() {
        let mut buf = Vec::new();
        sample_header().write(&mut buf).unwrap();
        let block = FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![0xAA, 0xBB],
            audio_payload: vec![],
        };
        block.write(&mut buf).unwrap();
        // Flip a byte in the video payload.
        // The previous test wrote the header (32 bytes) and then
        // computed `lead_in = 1 + 4 + 4 + 4 = 13`, so `buf[13]` was
        // inside the header's reserved/flags area, NOT in the frame
        // block's video payload. The frame's CRC never saw the flip
        // and decode() returned Ok instead of FrameChecksumMismatch.
        // Account for the 32-byte header when computing the offset.
        let lead_in = HEADER_SIZE + 1 + 4 + 4 + 4;
        buf[lead_in] ^= 0xFF;
        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        let err = reader.next_frame().unwrap_err();
        assert!(matches!(
            err,
            ZmbzError::FrameChecksumMismatch { frame_index: 0, .. }
        ));
    }

    #[test]
    fn read_header_then_one_o9b_gop_block_dispatches_via_container_block() {
        // Pin the O.9b path: when bit 2 of byte 0 is set, the reader
        // must dispatch to read_gop_block and return a `Gop` variant
        // — not try to interpret the 29-byte lead-in as a 13-byte
        // FrameBlock. Pre-migration this surfaced as a garbled
        // Io(`UnexpectedEof`).
        let mut buf = Vec::new();
        let mut header = sample_header();
        header.frame_count = 1;
        header.audio_codec = AudioCodec::None;
        header.audio_channels = 0;
        header.audio_sample_rate = 0;
        header.audio_bits_per_sample = 0;
        header.write(&mut buf).unwrap();

        let video = GopVideoStream {
            gop_video_compressed: 4,
            gop_video_uncompressed: 4,
            keyframe_decompressed: 4,
            gop_video_payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
        };
        let block = GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF);
        block.write(&mut buf).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        let parsed = reader
            .next_frame()
            .unwrap()
            .expect("O.9b GOP must dispatch through ContainerBlock");
        match &parsed {
            ContainerBlock::Gop(g) => {
                assert!(g.is_keyframe());
                assert!(g.flags.is_gop_block());
                assert_eq!(g.frame_count, 1);
                assert_eq!(g.video.gop_video_payload, vec![0xDE, 0xAD, 0xBE, 0xEF]);
            }
            other => panic!("expected Gop variant, got {other:?}"),
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn footer_aware_reader_stops_at_index_array_boundary() {
        // Pin the footer-awareness contract: when the header
        // advertises FLAG_FOOTER_INDEX_PRESENT and `frame_count`
        // matches the actual number of frame blocks, the reader must
        // stop after the last frame block and return `Ok(None)` \u2014
        // NOT an error from trying to parse the Index Array /
        // Trailer bytes as a frame block. Before this test, the
        // reader would surface "read error at frame N: failed to
        // fill whole buffer" on the third call.
        use crate::footer::{IndexEntry, Trailer};
        use crate::header::HeaderFlags;

        let mut buf = Vec::new();
        let mut header = sample_header();
        header.frame_count = 2;
        header.flags = HeaderFlags::FOOTER_PRESENT;
        header.write(&mut buf).unwrap();

        let block1 = FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![1, 2],
            audio_payload: vec![3],
        };
        let block2 = FrameBlock {
            flags: FrameFlags::EMPTY,
            video_payload: vec![4, 5, 6],
            audio_payload: vec![],
        };
        let block1_start = buf.len() as u64;
        block1.write(&mut buf).unwrap();
        let block2_start = buf.len() as u64;
        block2.write(&mut buf).unwrap();

        // Write the footer: 2 GOP index entries + 16-byte trailer.
        // Each frame is its own GOP (1 frame per GOP).
        let gop0_size = (block2_start - block1_start) as u32;
        let gop1_size = (buf.len() as u64 - block2_start) as u32;
        let index_start = buf.len() as u64;
        IndexEntry {
            keyframe_block_size: gop0_size,
        }
        .write(&mut buf)
        .unwrap();
        IndexEntry {
            keyframe_block_size: gop1_size,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.header().flags.has_footer_index());
        assert_eq!(reader.header().frame_count, 2);

        // The container dispatcher picks `Frame` here (no GOP_BLOCK
        // bit set on these test blocks). Match into `Frame` to access
        // the inner payload fields without breaking the polymorphic
        // return type.
        let fr1 = reader.next_frame().unwrap().unwrap();
        match &fr1 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.video_payload, vec![1, 2]);
                assert!(f.is_keyframe());
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }

        let fr2 = reader.next_frame().unwrap().unwrap();
        match &fr2 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.video_payload, vec![4, 5, 6]);
                assert!(!f.is_keyframe());
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }

        // The critical assertion: the third call must return
        // `Ok(None)`, not an `UnexpectedEof` error from trying to
        // read the Index Array's offset bytes as a frame-block
        // lead-in.
        assert!(reader.next_frame().unwrap().is_none());
        // Idempotent: a second call after EOF also returns `Ok(None)`.
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn footer_aware_reader_handles_empty_frame_list_with_footer_only() {
        // Edge case: `frame_count = 0` but the header still has the
        // footer flag set. The footer is then just the 16-byte
        // Trailer (no Index Array). The reader should report zero
        // frame blocks cleanly.
        use crate::footer::Trailer;
        use crate::header::HeaderFlags;

        let mut buf = Vec::new();
        let mut header = sample_header();
        header.frame_count = 0;
        header.flags = HeaderFlags::FOOTER_PRESENT;
        header.write(&mut buf).unwrap();
        // No frame blocks — just the trailer.
        let index_start = buf.len() as u64;
        Trailer::new(index_start, 0).write(&mut buf).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn read_chunked_gop_blocks_and_footer() {
        // a modern chunked .zmbc wraps every GOP in a GOP\0 chunk
        // and terminates with a ZIDX chunk. The streaming reader must
        // unwrap the chunk envelope and stop cleanly at the footer.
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
        header.framerate = Framerate { num: 60, den: 1 };
        header.flags = HeaderFlags::FOOTER_PRESENT;

        let frames_per_gop: &[usize] = &[3, 3];
        header.frame_count = frames_per_gop.iter().map(|&n| n as u32).sum();

        let mut buf = Vec::new();
        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(frames_per_gop.len());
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

            let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
            let video_stream = encoder
                .encode_gop_atomic_video(&slices, None)
                .expect("encode GOP video");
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
            write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
            gop_chunk_sizes.push((crate::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
        }

        let mut zidx_content = Vec::new();
        for size in &gop_chunk_sizes {
            zidx_content.extend_from_slice(&size.to_le_bytes());
        }
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.header().flags.has_footer_index());
        assert!(reader.chunked);

        let mut total_frames = 0usize;
        while let Some(block) = reader.next_frame().unwrap() {
            match block {
                ContainerBlock::Gop(g) => total_frames += g.frame_count as usize,
                _ => panic!("expected only GOP blocks in chunked file"),
            }
        }
        assert_eq!(total_frames, header.frame_count as usize);
    }
}
