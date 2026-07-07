use std::io::{BufReader, Read};

use crate::error::ZmbzError;
use crate::frame::{FrameBlock, FrameFlags};
use crate::header::ZmbzHeader;

/// A streaming reader for `.zmbz` files.
///
/// Wraps a buffered byte source, parses the header on construction, and
/// provides an iterator-like interface for reading successive [`FrameBlock`]s.
///
/// # Example
///
/// ```no_run
/// # use std::fs::File;
/// # use zmbv_core::ZmbzReader;
/// let file = File::open("demo.zmbz").unwrap();
/// let mut reader = ZmbzReader::new(file).unwrap();
/// println!("{}×{} @ {:.4} Hz", reader.header().width, reader.header().height,
///          reader.header().framerate.hz());
/// while let Some(frame) = reader.next_frame().unwrap() {
///     // decode frame.video_payload / frame.audio_payload
/// }
/// ```
pub struct ZmbzReader<R: Read> {
    header: ZmbzHeader,
    source: BufReader<R>,
    frame_index: u64,
}

impl<R: Read> ZmbzReader<R> {
    /// Construct a new `ZmbzReader` by reading and validating the header from
    /// `source`.
    pub fn new(source: R) -> Result<Self, ZmbzError> {
        let mut buf_reader = BufReader::new(source);
        let header = ZmbzHeader::read(&mut buf_reader)?;
        Ok(Self { header, source: buf_reader, frame_index: 0 })
    }

    /// Borrow the parsed header.
    pub fn header(&self) -> &ZmbzHeader { &self.header }

    /// Read the next [`FrameBlock`] from the stream.
    ///
    /// Returns `Ok(None)` when the end of the stream is reached cleanly.
    pub fn next_frame(&mut self) -> Result<Option<FrameBlock>, ZmbzError> {
        let idx = self.frame_index;
        let block = FrameBlock::read(&mut self.source, idx)?;
        if block.is_some() { self.frame_index += 1; }
        Ok(block)
    }

    /// Consume the reader and return the inner buffered source.
    pub fn into_inner(self) -> BufReader<R> { self.source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{AudioCodec, CompressionType, Framerate, PixelFormat};
    use std::io::Cursor;

    fn sample_header() -> ZmbzHeader {
        ZmbzHeader {
            width: 320, height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
            audio_channels: 2,
            audio_sample_rate: 44_100,
            framerate: Framerate { num: 6000, den: 100 },
            frame_count: 0,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 16,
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
        }.write(&mut buf).unwrap();
        FrameBlock {
            flags: FrameFlags::EMPTY,
            video_payload: vec![4, 5, 6],
            audio_payload: vec![],
        }.write(&mut buf).unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);

        let fr1 = reader.next_frame().unwrap().unwrap();
        assert_eq!(fr1.video_payload, vec![1, 2]);
        assert_eq!(fr1.audio_payload, vec![3]);
        assert!(fr1.is_keyframe());

        let fr2 = reader.next_frame().unwrap().unwrap();
        assert_eq!(fr2.video_payload, vec![4, 5, 6]);
        assert_eq!(fr2.audio_payload, vec![]);
        assert!(!fr2.is_keyframe());

        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn empty_file_after_header_returns_no_frames() {
        let mut buf = Vec::new();
        let h = ZmbzHeader {
            width: 640, height: 480,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0, audio_sample_rate: 0,
            framerate: Framerate { num: 3000, den: 100 },
            frame_count: 0,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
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
        let lead_in = 1 + 4 + 4 + 4;
        buf[lead_in] ^= 0xFF;
        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        let err = reader.next_frame().unwrap_err();
        assert!(matches!(err, ZmbzError::FrameChecksumMismatch { frame_index: 0, .. }));
    }
}
