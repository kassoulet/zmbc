//! Random-access reader for `.zmbz` files — requires `Read + Seek` to
//! exploit the optional footer index (see [`crate::footer`]).
//!
//! Use [`SeekableZmbzReader::new`] when you have a file or byte source
//! that can seek; this will parse the header and (if present) the
//! footer seek index. Use [`SeekableZmbzReader::seek_to_frame`] to jump
//! straight to a target frame without re-decoding from frame 0.

use std::io::{BufReader, Read, Seek};

use crate::decode::{DecodedFrame, ZmbvDecoder};
use crate::error::ZmbzError;
use crate::footer::ZmbzIndex;
use crate::frame::FrameBlock;
use crate::header::ZmbzHeader;

/// Random-access `.zmbz` reader backed by `Read + Seek`.
///
/// Construct with [`SeekableZmbzReader::new`] — that reads the header
/// and, when [`crate::header::FLAG_FOOTER_INDEX_PRESENT`] is set in
/// the header, also parses the footer index by seeking to the end of
/// the file. If the flag is clear, [`Self::index`] returns `None` and
/// [`Self::seek_to_frame`] returns [`ZmbzError::NoFooterIndex`].
pub struct SeekableZmbzReader<R: Read + Seek> {
    header: ZmbzHeader,
    source: BufReader<R>,
    /// `Some(idx)` iff the footer was parsed successfully —
    /// `None` for files without `FLAG_FOOTER_INDEX_PRESENT`.
    index: Option<ZmbzIndex>,
    /// Total file size, captured at construction time so the parser
    /// can validate offset bounds without re-seeking today.
    file_size: u64,
    /// Monotonically-increasing frame counter for `next_frame()`
    /// diagnostics — so CRC mismatches blame the correct frame
    /// instead of always reporting frame 0.
    next_frame_index: u64,
}

impl<R: Read + Seek> SeekableZmbzReader<R> {
    /// Read the header and (if the header advertises one) the footer
    /// index. The source must be at byte 0.
    ///
    /// When `FLAG_FOOTER_INDEX_PRESENT` is set and a footer index is
    /// parsed, this also verifies the whole-stream CRC-32C (§3.2): it
    /// re-reads header + all frame blocks, computes the CRC, and
    /// compares against the trailer's `stream_crc32c`. A mismatch is a
    /// hard error ([`ZmbzError::StreamChecksumMismatch`]) — the reader
    /// will not open a file with a corrupted stream CRC.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        // Capture total size before consuming the header — `seek_to_end`
        // is cheap on std `File`.
        let file_size = source.seek(std::io::SeekFrom::End(0))?;
        source.seek(std::io::SeekFrom::Start(0))?;
        let mut buf = BufReader::new(source);

        let header = ZmbzHeader::read(&mut buf)?;
        let index = if header.flags.has_footer_index() {
            // header.byte() was at 0..32, we just consumed all of those.
            // Footer lives at `file_size - 16` per SPEC; that's the same
            // physical offset regardless of the current cursor position.
            //
            // Pass `&mut buf` (not `buf.get_mut()`) so the BufReader's
            // own Seek impl handles the seek — that correctly
            // invalidates its internal buffer. Using `get_mut()`
            // bypasses the BufReader, leaves its internal position
            // out of sync with the underlying cursor, and the next
            // `buf.seek(Start(HEADER_SIZE))` would serve stale
            // buffered bytes (the first few frames) before hitting
            // UnexpectedEof on the rest of the stream.
            Some(ZmbzIndex::parse_from_end(
                &mut buf,
                header.frame_count,
                file_size,
            )?)
        } else {
            None
        };

        // After parsing the footer, the BufReader's cursor is left
        // somewhere in the middle of the file (at the start of the
        // index array, not the frame blocks). Re-seek to
        // `HEADER_SIZE` so a subsequent `next_frame()` call starts
        // reading at the first frame block — this is what makes
        // `SeekableZmbzReader` a drop-in upgrade for the streaming
        // `ZmbzReader` (see `streamer_with_footer_still_works_as_a_plain_zmbz_reader`).
        buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;

        // §3.2: verify the whole-stream CRC-32C. Walk every frame block
        // and compute CRC over [header || each frame block]. Mismatch is
        // a hard error — the reader refuses to open a corrupted file.
        if let Some(ref idx) = index {
            let stored_crc = idx.trailer.stream_crc32c;
            let payload_cap = header.width as usize
                * header.height as usize
                * header.pixel_format.bpp_bytes()
                * 4;

            // Re-read header bytes for CRC seeding.
            buf.seek(std::io::SeekFrom::Start(0))?;
            let mut header_bytes = [0u8; crate::header::HEADER_SIZE];
            std::io::Read::read_exact(&mut buf, &mut header_bytes)?;
            let mut crc = crc32c::crc32c(&header_bytes);

            // Walk frame blocks up to index_start.
            buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;
            let stream_end = idx.index_start();
            let frame_bytes = stream_end.saturating_sub(crate::header::HEADER_SIZE as u64);
            {
                let mut limited = (&mut buf).take(frame_bytes);
                let mut fi: u64 = 0;
                while let Some(block) = FrameBlock::read(&mut limited, fi, payload_cap)? {
                    let mut block_bytes = Vec::new();
                    block.write(&mut block_bytes).map_err(|e| {
                        ZmbzError::Io(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("serialize block {fi} for CRC: {e}"),
                        ))
                    })?;
                    crc = crc32c::crc32c_append(crc, &block_bytes);
                    fi += 1;
                }
            }

            if crc != stored_crc {
                return Err(ZmbzError::StreamChecksumMismatch {
                    header_crc: crc,
                    footer_crc: stored_crc,
                });
            }

            // Re-seek to frame blocks for subsequent reads.
            buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;
        }

        Ok(Self {
            header,
            source: buf,
            index,
            file_size,
            next_frame_index: 0,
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

    /// Total file size in bytes (snapshottaken at construction time).
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Sequential read compatibility — mirrors [`crate::ZmbzReader::next_frame`]
    /// so the seekable reader is a drop-in upgrade.
    pub fn next_frame(&mut self) -> Result<Option<FrameBlock>, ZmbzError> {
        // If a footer index is present, guard the stream boundary so
        // a 4th `next_frame()` call doesn't wander into the index
        // array and misinterpret offset bytes as frame metadata
        // (which would yield a bogus huge `audio_size` and panic with
        // UnexpectedEof on `read_exact`). Use the parsed index's
        // recorded `index_start` rather than re-deriving it.
        if let Some(idx) = self.index.as_ref() {
            if self.source.stream_position()? >= idx.index_start() {
                return Ok(None);
            }
        }
        // §3.2 cap from header dimensions.
        let max_payload = self.header.width as usize
            * self.header.height as usize
            * self.header.pixel_format.bpp_bytes()
            * 4;
        let idx = self.next_frame_index;
        let result = FrameBlock::read(&mut self.source, idx, max_payload);
        if result.is_ok() {
            self.next_frame_index += 1;
        }
        result
    }

    /// Seek to `target_frame` and decode it.
    ///
    /// Algorithm:
    /// 1. Validate `target_frame` is in range and the footer index is parsed.
    /// 2. Find the nearest prior keyframe (linear walk backwards — keyed
    ///    frames in DOSBox-style ZMBV are typically a few blocks apart).
    /// 3. Seek the underlying source to that keyframe's offset.
    /// 4. Construct a fresh [`ZmbvDecoder`] — its inflater state and
    ///    `prev_frame` must match the keyframe that initializes them.
    /// 5. Walk forward, decoding each frame, until `target_frame` is reached.
    ///    Return the decoded RGBA framebuffer.
    ///
    /// This is the fast path the SPEC §3.1 web player uses: range-requests
    /// only the trailer + index + keyframe + deltas-in-between.
    pub fn seek_to_frame(&mut self, target_frame: u64) -> Result<DecodedFrame, ZmbzError> {
        let index = self.index.as_ref().ok_or(ZmbzError::NoFooterIndex)?;
        let target_us = target_frame as usize;
        if target_us >= index.len() {
            return Err(ZmbzError::FrameOutOfRange {
                target: target_frame,
                count: index.len() as u64,
            });
        }
        let kf_idx =
            index
                .nearest_prior_keyframe(target_us)
                .ok_or(ZmbzError::NoKeyframeInIndex {
                    target: target_frame,
                })?;
        let start_offset = index.entries[kf_idx].offset;

        // Seek the underlying source to the chosen keyframe and lay down
        // a fresh decoder that sees the keyframe first.
        self.source.seek(std::io::SeekFrom::Start(start_offset))?;
        let mut decoder = ZmbvDecoder::new(
            self.header.width,
            self.header.height,
            self.header.pixel_format.bpp(),
        );

        // The decoder will panic on a width/height / bpp mismatch with the
        // first keyframe — but the inner keyframe header carries the
        // authoritative `bpp`, so any disagreement is real corruption.
        let mut last_decoded: Option<DecodedFrame> = None;
        let mut current = kf_idx;
        while current <= target_us {
            // §3.2 cap from header dimensions.
            let max_payload = self.header.width as usize
                * self.header.height as usize
                * self.header.pixel_format.bpp_bytes()
                * 4;
            let block = match FrameBlock::read(&mut self.source, current as u64, max_payload)? {
                Some(b) => b,
                // Truncated stream mid-replay — surface as EmptyFrame
                // (the trailer records SUCCESS so EOF here = corruption,
                // not clean end-of-stream).
                None => return Err(ZmbzError::EmptyFrame),
            };
            let decoded = decoder.decode(&block.video_payload, self.header.compression)?;
            last_decoded = Some(decoded);
            current += 1;
        }
        Ok(last_decoded.expect("loop ran at least once"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameFlags;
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
        }
    }

    /// Write a .zmbz file that contains `frames` + optional footer index.
    /// Each element of `frames` is `(raw_rgb565_pixels, is_keyframe)`.
    /// If `with_footer` is true, emits Index Array + trailer and sets the
    /// footer flag in the header.
    fn write_zmbz(frames: &[(Vec<u8>, bool)], with_footer: bool) -> Vec<u8> {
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
        // match the format `ZmbvEncoder` actually produces. Use the
        // real encoder so the seekable tests exercise the same
        // path the production CLI does.
        let mut encoder = crate::encode::ZmbvEncoder::new(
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

            let index_start = buf.len() as u64;
            for (off, (_, kf)) in offsets.iter().zip(frames.iter()) {
                IndexEntry {
                    offset: *off,
                    is_keyframe: *kf,
                }
                .write(&mut buf)
                .unwrap();
            }
            Trailer::new(index_start, frame_crc)
                .write(&mut buf)
                .unwrap();

            // Footer flag was already set in the header before writing.
        }
        buf
    }

    #[test]
    fn constructors_compiles_and_header_visible() {
        let buf = write_zmbz(&[(vec![0u8; 16], true)], false);
        let mut reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert!(reader.index().is_none());
        assert!(matches!(
            reader.seek_to_frame(0).err(),
            Some(ZmbzError::NoFooterIndex)
        ));
    }

    #[test]
    fn no_footer_index_bit_set_zeroes_index_pointer() {
        let buf = write_zmbz(&[(vec![0u8; 16], true)], false);
        let reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
        // Two different ways of expressing "no index".
        assert!(reader.index().is_none());
        assert_eq!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            0
        );
    }

    #[test]
    fn header_footer_flag_round_trips_through_seekable_constructor() {
        let buf = write_zmbz(&[(vec![0u8; 16], true)], true);
        let reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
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
        let buf = write_zmbz(&[(pixels, true)], true);
        let mut reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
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
        // Stream pattern: K D D K D D D D (frames 0..7).
        // All frames carry the same RGB565 red pixels for simplicity so
        // a regression in `seek_to_frame` lands as pixel bytes wrong,
        // not as RGBA channel drift.
        let red_pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (red_pixels.clone(), true),  // 0 K
            (red_pixels.clone(), false), // 1 D
            (red_pixels.clone(), false), // 2 D
            (red_pixels.clone(), true),  // 3 K
            (red_pixels.clone(), false), // 4 D
            (red_pixels.clone(), false), // 5 D
            (red_pixels.clone(), false), // 6 D
            (red_pixels.clone(), false), // 7 D
        ];
        let buf = write_zmbz(&frames, true);
        let mut reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();

        // Seeking past the last keyframe should still work — it picks
        // the previous keyframe at offset 3 and replays 4 deltas.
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
        let buf = write_zmbz(
            &[(
                vec![0xF800u16.to_le_bytes(); 8]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
                true,
            )],
            true,
        );
        let mut reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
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
    fn streamer_with_footer_still_works_as_a_plain_zmbz_reader() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames = vec![
            (pixels.clone(), true),
            (pixels.clone(), false),
            (pixels, true),
        ];
        let buf = write_zmbz(&frames, true);

        let mut reader = SeekableZmbzReader::new(Cursor::new(buf)).unwrap();
        // First frame is a keyframe per the index.
        let f0 = reader.next_frame().unwrap().unwrap();
        assert_ne!(f0.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
        let f1 = reader.next_frame().unwrap().unwrap();
        assert_eq!(f1.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
        let f2 = reader.next_frame().unwrap().unwrap();
        assert_ne!(f2.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
        assert!(reader.next_frame().unwrap().is_none());
    }
}
