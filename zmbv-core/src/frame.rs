use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Write};

use crate::error::ZmbzError;

/// A single lockstep frame block — video + audio payload for exactly one frame tick.
///
/// In the .zmbz stream layout each frame block is:
///   Video Block Size [4 bytes u32 LE]
///   Audio Block Size [4 bytes u32 LE]
///   Video Payload   [N bytes]
///   Audio Payload   [M bytes]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameBlock {
    pub video_payload: Vec<u8>,
    pub audio_payload: Vec<u8>,
}

impl FrameBlock {
    /// Read the next frame block from `reader`.
    ///
    /// Returns `Ok(None)` when the reader is at EOF (zero bytes available for
    /// the size fields).  A block where either the video or audio size is zero
    /// is still a valid (empty) frame and will be returned as `Some`.
    pub fn read(mut reader: impl Read) -> Result<Option<Self>, ZmbzError> {
        // Read video block size
        let video_size = match reader.read_u32::<LittleEndian>() {
            Ok(s) => s as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        // Read audio block size
        let audio_size = reader.read_u32::<LittleEndian>()? as usize;

        // Read payloads
        let mut video_payload = vec![0u8; video_size];
        if video_size > 0 {
            reader.read_exact(&mut video_payload)?;
        }

        let mut audio_payload = vec![0u8; audio_size];
        if audio_size > 0 {
            reader.read_exact(&mut audio_payload)?;
        }

        Ok(Some(Self {
            video_payload,
            audio_payload,
        }))
    }

    /// Write this frame block in ZMBZ binary layout to `writer`.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u32::<LittleEndian>(self.video_payload.len() as u32)?;
        writer.write_u32::<LittleEndian>(self.audio_payload.len() as u32)?;
        writer.write_all(&self.video_payload)?;
        writer.write_all(&self.audio_payload)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_round_trip() {
        let original = FrameBlock {
            video_payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
            audio_payload: vec![0xCA, 0xFE],
        };

        let mut buf = Vec::new();
        original.write(&mut buf).unwrap();

        let parsed = FrameBlock::read(Cursor::new(&buf)).unwrap().unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn empty_frame() {
        let original = FrameBlock {
            video_payload: vec![],
            audio_payload: vec![],
        };

        let mut buf = Vec::new();
        original.write(&mut buf).unwrap();

        // Size fields should be zero, no payload bytes
        assert_eq!(buf.len(), 8);

        let parsed = FrameBlock::read(Cursor::new(&buf)).unwrap().unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn eof_returns_none() {
        let buf: Vec<u8> = vec![];
        let result = FrameBlock::read(Cursor::new(&buf)).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn multiple_frames() {
        let frames = vec![
            FrameBlock {
                video_payload: vec![1, 2, 3],
                audio_payload: vec![4, 5],
            },
            FrameBlock {
                video_payload: vec![6, 7, 8, 9],
                audio_payload: vec![],
            },
            FrameBlock {
                video_payload: vec![],
                audio_payload: vec![10],
            },
        ];

        let mut buf = Vec::new();
        for f in &frames {
            f.write(&mut buf).unwrap();
        }

        let mut cursor = Cursor::new(&buf);
        let mut parsed = Vec::new();
        loop {
            match FrameBlock::read(&mut cursor).unwrap() {
                Some(block) => parsed.push(block),
                None => break,
            }
        }

        assert_eq!(frames, parsed);
    }
}
