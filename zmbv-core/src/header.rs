use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Write};

use crate::error::ZmbzError;

/// Magic identifier for the .zmbz format: ASCII "ZMBZ".
pub const MAGIC: [u8; 4] = *b"ZMBZ";

/// Current file-format version encoded as a little-endian u16.
/// Byte layout is `[0x00, 0x01]` → LE value `0x0100` = version 1.
pub const VERSION: u16 = 0x0100;

/// Size of the fixed ZMBZ header in bytes.
pub const HEADER_SIZE: usize = 16;

/// ZMBZ stream header — 16 bytes at the start of every .zmbz file.
///
/// Layout:
///   0x00: Magic [4 bytes]  "ZMBZ"
///   0x04: Version [2 bytes] LE
///   0x06: Width [2 bytes] LE
///   0x08: Height [2 bytes] LE
///   0x0A: Framerate [2 bytes] LE  (scaled integer, e.g. 5012 = 50.12 Hz)
///   0x0C: Compression Type [1 byte]
///   0x0D: Audio Codec [1 byte]
///   0x0E: Reserved [2 bytes]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmbzHeader {
    pub width: u16,
    pub height: u16,
    pub framerate: u16,
    pub compression: CompressionType,
    pub audio_codec: AudioCodec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionType {
    /// Legacy Zlib — pass-through raw ZMBV container blocks
    Zlib = 0x00,
    /// Modern Zstd — deep-packed delta frame optimization
    Zstd = 0x01,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    None = 0x00,
    Flac = 0x01,
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

impl ZmbzHeader {
    /// Read and validate a ZMBZ header from `reader`.
    ///
    /// Returns the parsed header or a [`ZmbzError`] if the magic, version,
    /// compression, or audio codec fields are unrecognized.
    pub fn read(mut reader: impl Read) -> Result<Self, ZmbzError> {
        // Magic
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(ZmbzError::BadMagic(magic));
        }

        // Version
        let version = reader.read_u16::<LittleEndian>()?;
        if version != VERSION {
            return Err(ZmbzError::UnsupportedVersion(version));
        }

        // Dimensions + framerate
        let width = reader.read_u16::<LittleEndian>()?;
        let height = reader.read_u16::<LittleEndian>()?;
        let framerate = reader.read_u16::<LittleEndian>()?;

        // Compression type
        let compression_byte = reader.read_u8()?;
        let compression = CompressionType::try_from(compression_byte)
            .map_err(|_| ZmbzError::UnknownCompressionType(compression_byte))?;

        // Audio codec
        let codec_byte = reader.read_u8()?;
        let audio_codec = AudioCodec::try_from(codec_byte)
            .map_err(|_| ZmbzError::UnknownAudioCodec(codec_byte))?;

        // Reserved (skip)
        let mut reserved = [0u8; 2];
        reader.read_exact(&mut reserved)?;

        Ok(Self {
            width,
            height,
            framerate,
            compression,
            audio_codec,
        })
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

impl ZmbzHeader {
    /// Write the header in ZMBZ binary layout to `writer`.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        // Magic
        writer.write_all(&MAGIC)?;
        // Version
        writer.write_u16::<LittleEndian>(VERSION)?;
        // Dimensions
        writer.write_u16::<LittleEndian>(self.width)?;
        writer.write_u16::<LittleEndian>(self.height)?;
        // Framerate
        writer.write_u16::<LittleEndian>(self.framerate)?;
        // Compression type
        writer.write_all(&[self.compression.into()])?;
        // Audio codec
        writer.write_all(&[self.audio_codec.into()])?;
        // Reserved
        writer.write_all(&[0u8; 2])?;

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

impl TryFrom<u8> for CompressionType {
    type Error = ();

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x00 => Ok(Self::Zlib),
            0x01 => Ok(Self::Zstd),
            _ => Err(()),
        }
    }
}

impl TryFrom<u8> for AudioCodec {
    type Error = ();

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x00 => Ok(Self::None),
            0x01 => Ok(Self::Flac),
            _ => Err(()),
        }
    }
}

impl From<CompressionType> for u8 {
    fn from(v: CompressionType) -> Self {
        v as u8
    }
}

impl From<AudioCodec> for u8 {
    fn from(v: AudioCodec) -> Self {
        v as u8
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_test_header() -> ZmbzHeader {
        ZmbzHeader {
            width: 320,
            height: 200,
            framerate: 5012, // 50.12 Hz
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
        }
    }

    #[test]
    fn header_round_trip() {
        let original = make_test_header();
        let mut buf = Vec::new();
        original.write(&mut buf).unwrap();

        assert_eq!(buf.len(), HEADER_SIZE);

        let parsed = ZmbzHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(original, parsed);
    }

    #[test]
    fn header_values() {
        let mut buf = Vec::new();
        make_test_header().write(&mut buf).unwrap();

        // Check magic
        assert_eq!(&buf[0..4], b"ZMBZ");
        // Version LE: 0x0100 → bytes [0x00, 0x01]
        assert_eq!(buf[4], 0x00);
        assert_eq!(buf[5], 0x01);
        // Width LE: 320 → bytes [0x40, 0x01]
        assert_eq!(u16::from_le_bytes([buf[6], buf[7]]), 320);
        // Height LE: 200 → bytes [0xC8, 0x00]
        assert_eq!(u16::from_le_bytes([buf[8], buf[9]]), 200);
        // Framerate LE: 5012 → 0x1394 → bytes [0x94, 0x13]
        assert_eq!(u16::from_le_bytes([buf[10], buf[11]]), 5012);
        // Compression type
        assert_eq!(buf[12], 0x00);
        // Audio codec
        assert_eq!(buf[13], 0x01);
        // Reserved
        assert_eq!(&buf[14..16], &[0x00, 0x00]);
    }

    #[test]
    fn bad_magic() {
        let buf = b"XXXX".to_vec(); // too short + wrong magic
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::BadMagic(_)) => {} // expected
            other => panic!("expected BadMagic, got {other:?}"),
        }
    }

    #[test]
    fn bad_version() {
        let mut buf = Vec::new();
        // Write good magic then wrong version
        buf.extend_from_slice(b"ZMBZ");
        buf.extend_from_slice(&9999u16.to_le_bytes()); // bad version
        buf.resize(16, 0);
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnsupportedVersion(v)) => assert_eq!(v, 9999),
            other => panic!("expected UnsupportedVersion, got {other:?}"),
        }
    }

    #[test]
    fn unknown_compression() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"ZMBZ");
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&320u16.to_le_bytes());
        buf.extend_from_slice(&200u16.to_le_bytes());
        buf.extend_from_slice(&6000u16.to_le_bytes());
        buf.push(0xFF); // bad compression byte
        buf.push(0x00);
        buf.extend_from_slice(&[0u8; 2]);
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownCompressionType(0xFF)) => {}
            other => panic!("expected UnknownCompressionType(0xFF), got {other:?}"),
        }
    }

    #[test]
    fn unknown_audio_codec() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"ZMBZ");
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.extend_from_slice(&320u16.to_le_bytes());
        buf.extend_from_slice(&200u16.to_le_bytes());
        buf.extend_from_slice(&6000u16.to_le_bytes());
        buf.push(0x00);
        buf.push(0xFF); // bad audio codec byte
        buf.extend_from_slice(&[0u8; 2]);
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownAudioCodec(0xFF)) => {}
            other => panic!("expected UnknownAudioCodec(0xFF), got {other:?}"),
        }
    }
}
