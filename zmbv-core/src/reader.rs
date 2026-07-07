use std::io::{BufReader, Read};

use crate::error::ZmbzError;
use crate::frame::FrameBlock;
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
/// println!("{}×{} @ {}.{:02} Hz", reader.header().width, reader.header().height,
///          reader.header().framerate / 100, reader.header().framerate % 100);
/// while let Some(frame) = reader.next_frame().unwrap() {
///     // decode frame.video_payload / frame.audio_payload
/// }
/// ```
pub struct ZmbzReader<R: Read> {
    header: ZmbzHeader,
    source: BufReader<R>,
}

impl<R: Read> ZmbzReader<R> {
    /// Construct a new `ZmbzReader` by reading and validating the header from
    /// `source`.
    pub fn new(source: R) -> Result<Self, ZmbzError> {
        let mut buf_reader = BufReader::new(source);
        let header = ZmbzHeader::read(&mut buf_reader)?;
        Ok(Self {
            header,
            source: buf_reader,
        })
    }

    /// Borrow the parsed header.
    pub fn header(&self) -> &ZmbzHeader {
        &self.header
    }

    /// Read the next [`FrameBlock`] from the stream.
    ///
    /// Returns `Ok(None)` when the end of the stream is reached cleanly.
    pub fn next_frame(&mut self) -> Result<Option<FrameBlock>, ZmbzError> {
        FrameBlock::read(&mut self.source)
    }

    /// Consume the reader and return the inner buffered source.
    pub fn into_inner(self) -> BufReader<R> {
        self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{AudioCodec, CompressionType};
    use std::io::Cursor;

    #[test]
    fn read_header_and_frames() {
        let mut buf = Vec::new();

        // Write header
        let header = ZmbzHeader {
            width: 320,
            height: 200,
            framerate: 6000,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
        };
        header.write(&mut buf).unwrap();

        // Write two frames
        FrameBlock {
            video_payload: vec![1, 2],
            audio_payload: vec![3],
        }
        .write(&mut buf)
        .unwrap();
        FrameBlock {
            video_payload: vec![4, 5, 6],
            audio_payload: vec![],
        }
        .write(&mut buf)
        .unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header(), &header);

        let frame1 = reader.next_frame().unwrap().unwrap();
        assert_eq!(frame1.video_payload, vec![1, 2]);
        assert_eq!(frame1.audio_payload, vec![3]);

        let frame2 = reader.next_frame().unwrap().unwrap();
        assert_eq!(frame2.video_payload, vec![4, 5, 6]);
        assert_eq!(frame2.audio_payload, vec![]);

        // End of stream
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn empty_file_after_header() {
        let mut buf = Vec::new();
        ZmbzHeader {
            width: 640,
            height: 480,
            framerate: 3000,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
        }
        .write(&mut buf)
        .unwrap();

        let mut reader = ZmbzReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.next_frame().unwrap().is_none());
    }
}
