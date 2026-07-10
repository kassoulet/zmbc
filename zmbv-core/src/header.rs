//! `.zmbc` header parsing & writing — see [`SPEC.md`](../SPEC.md) §3.1.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Write};

use crate::error::ZmbzError;

// ── Constants ─────────────────────────────────────────────────────────────

/// Magic identifier for the `.zmbc` format: ASCII `"ZMBZ"`.
pub const MAGIC: [u8; 4] = *b"ZMBZ";

/// Current file-format version encoded as a little-endian u16.
///
/// Byte layout is `[0x01, 0x00]` → u16 LE value `1` = version 1.
/// SPEC §3.1 mandates `Version` stays at 1 — there are no
/// back-compatibility shims for older `.zmbc` files.
pub const VERSION: u16 = 1;

/// Size of the fixed ZMBZ header in bytes (SPEC §3.1).
///
/// Layout, 32-byte total:
///
/// | Offset | Size | Field                            |
/// |--------|------|----------------------------------|
/// | `0x00` | 4    | Magic `"ZMBZ"`                   |
/// | `0x04` | 2    | Version (LE u16)                 |
/// | `0x06` | 2    | Width (LE u16)                   |
/// | `0x08` | 2    | Height (LE u16)                  |
/// | `0x0A` | 1    | PixelFormat                      |
/// | `0x0B` | 1    | CompressionType                  |
/// | `0x0C` | 1    | AudioCodec                       |
/// | `0x0D` | 1    | AudioChannels                    |
/// | `0x0E` | 4    | AudioSampleRate (LE u32)         |
/// | `0x12` | 4    | Framerate.num (LE u32)           |
/// | `0x16` | 4    | Framerate.den (LE u32)           |
/// | `0x1A` | 4    | FrameCount (LE u32; 0=streaming) |
/// | `0x1E` | 1    | HeaderFlags (bit0=footer, bit1=4:3 PAR)|
/// | `0x1F` | 1    | AudioBitsPerSample               |
pub const HEADER_SIZE: usize = 32;

/// Header flag bit 0 — emit a footer index at EOF.
pub const FLAG_FOOTER_INDEX_PRESENT: u8 = 0x01;
/// Header flag bit 1 — display aspect ratio is 4:3 (stretched).
/// When clear, pixels are square (1:1). Set on DOS 320×200 captures.
pub const FLAG_PAR_4_3: u8 = 0x02;

// ── PixelFormat ───────────────────────────────────────────────────────────

/// Self-describing pixel format codes (SPEC §3.1 `0x0A`).
///
/// The format byte is the source of truth for every consumer — no
/// decoder reads `bpp` from a CLI flag or a filename heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit palettised — inner-ZMBV block has a `256 × RGB` palette.
    Pal8 = 0x08,
    /// 16-bit RGB555 (bit 15 ignored, RGB @ 5/5/5).
    Rgb555 = 0x0F,
    /// 16-bit RGB565 (R=5, G=6, B=5).
    Rgb565 = 0x10,
    /// 24-bit RGB888 (BGR byte order on disk; A filled to `0xFF` on read).
    Rgb888 = 0x18,
    /// 32-bit XRGB (BGRA LE on disk; A filled in to `0xFF` on read).
    Xrgb8888 = 0x20,
}

impl PixelFormat {
    /// Bits per pixel for the chosen format. Returns `8`, `15`, `16`, `32`.
    pub const fn bpp(self) -> u8 {
        match self {
            Self::Pal8 => 8,
            Self::Rgb555 => 15,
            Self::Rgb565 => 16,
            Self::Rgb888 => 24,
            Self::Xrgb8888 => 32,
        }
    }
    /// Bytes per pixel when serialising raw pixels (NOT the bpp integer).
    pub const fn bpp_bytes(self) -> usize {
        match self {
            Self::Pal8 => 1,
            Self::Rgb555 | Self::Rgb565 => 2,
            Self::Rgb888 => 3,
            Self::Xrgb8888 => 4,
        }
    }
    /// Map an ffmpeg `-pix_fmt` value to our `PixelFormat`.
    /// Recognised: `pal8`, `rgb555le`, `rgb565le`, `bgra`.
    pub fn from_pix_fmt(s: &str) -> Option<Self> {
        match s {
            "pal8" => Some(Self::Pal8),
            "rgb555le" => Some(Self::Rgb555),
            "rgb565le" => Some(Self::Rgb565),
            "bgr24" => Some(Self::Rgb888),
            "bgra" | "bgr0" => Some(Self::Xrgb8888),
            _ => None,
        }
    }
}

impl TryFrom<u8> for PixelFormat {
    type Error = ();
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x08 => Ok(Self::Pal8),
            0x0F => Ok(Self::Rgb555),
            0x10 => Ok(Self::Rgb565),
            0x18 => Ok(Self::Rgb888),
            0x20 => Ok(Self::Xrgb8888),
            _ => Err(()),
        }
    }
}

impl From<PixelFormat> for u8 {
    fn from(v: PixelFormat) -> Self {
        v as u8
    }
}

// ── CompressionType ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionType {
    /// Legacy Zlib — pass-through raw ZMBV container blocks.
    Zlib = 0x00,
    /// Modern Zstd — deep-packed delta frame optimisation.
    Zstd = 0x01,
}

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

impl From<CompressionType> for u8 {
    fn from(v: CompressionType) -> Self {
        v as u8
    }
}

// ── AudioCodec ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    None = 0x00,
    Flac = 0x01,
    Pcm = 0x02,
    Opus = 0x03,
}

impl TryFrom<u8> for AudioCodec {
    type Error = ();
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x00 => Ok(Self::None),
            0x01 => Ok(Self::Flac),
            0x02 => Ok(Self::Pcm),
            0x03 => Ok(Self::Opus),
            _ => Err(()),
        }
    }
}

impl From<AudioCodec> for u8 {
    fn from(v: AudioCodec) -> Self {
        v as u8
    }
}

// ── Framerate ─────────────────────────────────────────────────────────────

/// Exact rational framerate, never rounded to decimal.
///
/// Preserves NTSC-derived rates (`30000/1001`, `24000/1001`) bit-for-bit.
/// `hz()` returns the floating-point Hz only for human-readable output;
/// the integer `num`/`den` pair is the source of truth for frame
/// cadence on the decoder/encoder side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Framerate {
    pub num: u32,
    pub den: u32,
}

impl Framerate {
    /// Floating-point Hz (only meaningful for log output; never use for
    /// cadence math).
    pub fn hz(self) -> f64 {
        if self.den == 0 {
            0.0
        } else {
            self.num as f64 / self.den as f64
        }
    }

    /// Returns Err if `num == 0 || den == 0` (illegal framerate).
    pub fn validate(self) -> Result<(), ZmbzError> {
        if self.num == 0 || self.den == 0 {
            return Err(ZmbzError::InvalidFramerate {
                num: self.num,
                den: self.den,
            });
        }
        Ok(())
    }
}

impl std::fmt::Display for Framerate {
    /// Renders as `num/den` — matches the CLI `--framerate` input form
    /// so log lines can be round-tripped back into the CLI.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

// ── HeaderFlags ───────────────────────────────────────────────────────────

/// Header literal byte at offset `0x1E` — bit 0 = footer-index present,
/// bit 1 = 4:3 pixel aspect ratio (set on DOS 320×200).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderFlags(u8);

impl HeaderFlags {
    pub const EMPTY: Self = Self(0);
    pub const FOOTER_PRESENT: Self = Self(FLAG_FOOTER_INDEX_PRESENT);

    pub fn from_byte(b: u8) -> Self {
        Self(b)
    }
    pub fn as_byte(self) -> u8 {
        self.0
    }
    pub fn has_footer_index(self) -> bool {
        (self.0 & FLAG_FOOTER_INDEX_PRESENT) != 0
    }
    pub fn with_footer_index(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_FOOTER_INDEX_PRESENT)
        } else {
            Self(self.0 & !FLAG_FOOTER_INDEX_PRESENT)
        }
    }
    /// True when the display aspect ratio is 4:3 (non-square pixels).
    /// Set on DOS 320×200 captures; clear = square 1:1 pixels.
    pub fn has_par_4_3(self) -> bool {
        (self.0 & FLAG_PAR_4_3) != 0
    }
    pub fn with_par_4_3(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_PAR_4_3)
        } else {
            Self(self.0 & !FLAG_PAR_4_3)
        }
    }
}

// ── ZmbzHeader ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmbzHeader {
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub compression: CompressionType,
    pub audio_codec: AudioCodec,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub framerate: Framerate,
    pub frame_count: u32,
    pub flags: HeaderFlags,
    pub audio_bits_per_sample: u8,
}

impl ZmbzHeader {
    /// Read and validate a ZMBZ header from `reader`. Returns the parsed
    /// header or a [`ZmbzError`] if magic, version, format, compression,
    /// or audio codec byte are unrecognised.
    pub fn read(mut reader: impl Read) -> Result<Self, ZmbzError> {
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(ZmbzError::BadMagic(magic));
        }

        let version = reader.read_u16::<LittleEndian>()?;
        if version != VERSION {
            return Err(ZmbzError::UnsupportedVersion(version));
        }

        let width = reader.read_u16::<LittleEndian>()?;
        let height = reader.read_u16::<LittleEndian>()?;

        let pixel_byte = reader.read_u8()?;
        let pixel_format = PixelFormat::try_from(pixel_byte)
            .map_err(|_| ZmbzError::UnknownPixelFormat(pixel_byte))?;

        let comp_byte = reader.read_u8()?;
        let compression = CompressionType::try_from(comp_byte)
            .map_err(|_| ZmbzError::UnknownCompressionType(comp_byte))?;

        let audio_codec_byte = reader.read_u8()?;
        let audio_codec = AudioCodec::try_from(audio_codec_byte)
            .map_err(|_| ZmbzError::UnknownAudioCodec(audio_codec_byte))?;

        let audio_channels = reader.read_u8()?;
        let audio_sample_rate = reader.read_u32::<LittleEndian>()?;

        let fr_num = reader.read_u32::<LittleEndian>()?;
        let fr_den = reader.read_u32::<LittleEndian>()?;
        let framerate = Framerate {
            num: fr_num,
            den: fr_den,
        };

        let frame_count = reader.read_u32::<LittleEndian>()?;
        let flags_byte = reader.read_u8()?;
        let flags = HeaderFlags(flags_byte);

        let audio_bits_per_sample = reader.read_u8()?;

        // ── §3.2 validation: reject zero dimensions, bad framerate, and
        //    mismatched audio params before returning the header.
        if width == 0 || height == 0 {
            return Err(ZmbzError::InvalidDimensions { width, height });
        }
        framerate.validate()?;
        if audio_codec == AudioCodec::None
            && (audio_channels != 0 || audio_sample_rate != 0 || audio_bits_per_sample != 0)
        {
            return Err(ZmbzError::InvalidAudioParams {
                channels: audio_channels,
                sample_rate: audio_sample_rate,
                bits: audio_bits_per_sample,
            });
        }
        // PCM requires bits-per-sample > 0 (typically 8, 16, 24, or 32).
        if audio_codec == AudioCodec::Pcm && audio_bits_per_sample == 0 {
            return Err(ZmbzError::InvalidAudioParams {
                channels: audio_channels,
                sample_rate: audio_sample_rate,
                bits: audio_bits_per_sample,
            });
        }

        Ok(ZmbzHeader {
            width,
            height,
            pixel_format,
            compression,
            audio_codec,
            audio_channels,
            audio_sample_rate,
            framerate,
            frame_count,
            flags,
            audio_bits_per_sample,
        })
    }

    /// Write the header in canonical 32-byte ZMBZ binary layout to `writer`.
    /// Maximum bytes a single video payload should ever occupy.
    /// Used as a parser-safety cap: `width × height × bpp × 4`.
    pub fn max_video_payload_bytes(&self) -> usize {
        (self.width as usize) * (self.height as usize) * (self.pixel_format.bpp_bytes()) * 4
    }

    /// Maximum bytes a single audio payload should ever occupy.
    /// Used as a parser-safety cap.
    pub fn max_audio_payload_bytes(&self) -> usize {
        1024 * 1024 // 1 MB
    }

    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_all(&MAGIC)?;
        writer.write_u16::<LittleEndian>(VERSION)?;
        writer.write_u16::<LittleEndian>(self.width)?;
        writer.write_u16::<LittleEndian>(self.height)?;
        writer.write_u8(self.pixel_format.into())?;
        writer.write_u8(self.compression.into())?;
        writer.write_u8(self.audio_codec.into())?;
        writer.write_u8(self.audio_channels)?;
        writer.write_u32::<LittleEndian>(self.audio_sample_rate)?;
        writer.write_u32::<LittleEndian>(self.framerate.num)?;
        writer.write_u32::<LittleEndian>(self.framerate.den)?;
        writer.write_u32::<LittleEndian>(self.frame_count)?;
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u8(self.audio_bits_per_sample)?;
        Ok(())
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample() -> ZmbzHeader {
        ZmbzHeader {
            width: 320,
            height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
            audio_channels: 2,
            audio_sample_rate: 44_100,
            framerate: Framerate {
                num: 5012,
                den: 100,
            },
            frame_count: 0,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 16,
        }
    }

    #[test]
    fn header_size_is_32() {
        assert_eq!(HEADER_SIZE, 32);
        assert_eq!(MAGIC, *b"ZMBZ");
        assert_eq!(VERSION, 1);
        assert_eq!(FLAG_FOOTER_INDEX_PRESENT, 0x01);
    }

    #[test]
    fn header_round_trip_320x200_50_12hz_rgb565() {
        let h = sample();
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert_eq!(buf.len(), HEADER_SIZE);
        let parsed = ZmbzHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed, h);
    }

    #[test]
    fn pixel_format_rgb888_round_trips() {
        assert_eq!(PixelFormat::Rgb888 as u8, 0x18);
        assert_eq!(PixelFormat::Rgb888.bpp(), 24);
        assert_eq!(PixelFormat::Rgb888.bpp_bytes(), 3);
        assert_eq!(PixelFormat::try_from(0x18u8), Ok(PixelFormat::Rgb888));
        assert_eq!(
            PixelFormat::from_pix_fmt("bgr24"),
            Some(PixelFormat::Rgb888)
        );
    }

    #[test]
    fn header_layout_byte_for_byte() {
        let h = ZmbzHeader {
            width: 320,
            height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::Flac,
            audio_channels: 2,
            audio_sample_rate: 44_100,
            framerate: Framerate {
                num: 5012,
                den: 100,
            },
            frame_count: 5,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 16,
        };
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();

        // 0x00..0x04 magic
        assert_eq!(&buf[0..4], b"ZMBZ");
        // 0x04..0x06 version: 1 LE → [0x01, 0x00]
        assert_eq!(u16::from_le_bytes([buf[4], buf[5]]), 1);
        // 0x06..0x08 width 320
        assert_eq!(u16::from_le_bytes([buf[6], buf[7]]), 320);
        // 0x08..0x0A height 200
        assert_eq!(u16::from_le_bytes([buf[8], buf[9]]), 200);
        // 0x0A pixel = 0x10
        assert_eq!(buf[10], 0x10);
        // 0x0B compression = 0x00
        assert_eq!(buf[11], 0x00);
        // 0x0C audio = 0x01 (FLAC)
        assert_eq!(buf[12], 0x01);
        // 0x0D channels = 2
        assert_eq!(buf[13], 2);
        // 0x0E..0x12 sample rate 44100 = 0x0000AC44 LE
        assert_eq!(
            u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]),
            44_100
        );
        // 0x12..0x16 framerate.num = 5012 = 0x1394
        assert_eq!(
            u32::from_le_bytes([buf[18], buf[19], buf[20], buf[21]]),
            5012
        );
        // 0x16..0x1A framerate.den = 100
        assert_eq!(
            u32::from_le_bytes([buf[22], buf[23], buf[24], buf[25]]),
            100
        );
        // 0x1A..0x1E frame_count = 5
        assert_eq!(u32::from_le_bytes([buf[26], buf[27], buf[28], buf[29]]), 5);
        // 0x1E flags
        assert_eq!(buf[30], 0x00);
        // 0x1F audio bits/sample = 16
        assert_eq!(buf[31], 16);
    }

    #[test]
    fn header_bad_magic() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(b"XXXX");
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::BadMagic(_)) => {}
            other => panic!("expected BadMagic, got {other:?}"),
        }
    }

    #[test]
    fn header_bad_version() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&9999u16.to_le_bytes());
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnsupportedVersion(v)) => assert_eq!(v, 9999),
            other => panic!("expected UnsupportedVersion, got {other:?}"),
        }
    }

    #[test]
    fn header_zero_width_rejected() {
        let mut h = sample();
        h.width = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidDimensions {
                width: 0,
                height: _,
            }) => {}
            other => panic!("expected InvalidDimensions, got {other:?}"),
        }
    }

    #[test]
    fn header_zero_height_rejected() {
        let mut h = sample();
        h.height = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidDimensions {
                width: _,
                height: 0,
            }) => {}
            other => panic!("expected InvalidDimensions, got {other:?}"),
        }
    }

    #[test]
    fn header_zero_framerate_rejected() {
        // num = 0
        let mut h = sample();
        h.framerate.num = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidFramerate { num: 0, den: _ }) => {}
            other => panic!("expected InvalidFramerate, got {other:?}"),
        }

        // den = 0
        let mut h = sample();
        h.framerate.den = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidFramerate { num: _, den: 0 }) => {}
            other => panic!("expected InvalidFramerate, got {other:?}"),
        }
    }

    #[test]
    fn header_audio_params_must_be_zero_when_codec_none() {
        let mut h = sample();
        h.audio_codec = AudioCodec::None;
        // audio_channels is 2 from sample() — should be rejected.
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidAudioParams { .. }) => {}
            other => panic!("expected InvalidAudioParams, got {other:?}"),
        }

        // Now zero out audio params — should be accepted.
        h.audio_channels = 0;
        h.audio_sample_rate = 0;
        h.audio_bits_per_sample = 0;
        let mut buf2 = Vec::new();
        h.write(&mut buf2).unwrap();
        let parsed = ZmbzHeader::read(Cursor::new(&buf2)).unwrap();
        assert_eq!(parsed.audio_codec, AudioCodec::None);
        assert_eq!(parsed.audio_channels, 0);
        assert_eq!(parsed.audio_sample_rate, 0);
        assert_eq!(parsed.audio_bits_per_sample, 0);
    }

    #[test]
    fn header_unknown_pixel_format() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
        buf[10] = 0x77; // invalid pixel format byte
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownPixelFormat(0x77)) => {}
            other => panic!("expected UnknownPixelFormat, got {other:?}"),
        }
    }

    #[test]
    fn header_unknown_audio_codec() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
        buf[10] = 0x10; // PixelFormat::Rgb565 — must be valid or the header
                        // constructor returns UnknownPixelFormat before it
                        // ever inspects the audio codec byte.
        buf[11] = 0x00; // CompressionType::Zlib
        buf[12] = 0xAB;
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownAudioCodec(0xAB)) => {}
            other => panic!("expected UnknownAudioCodec, got {other:?}"),
        }
    }

    #[test]
    fn header_footer_flag_round_trips() {
        let mut h = sample();
        h.flags = HeaderFlags::EMPTY.with_footer_index(true);
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert_eq!(buf[30], FLAG_FOOTER_INDEX_PRESENT);
        let parsed = ZmbzHeader::read(Cursor::new(&buf)).unwrap();
        assert!(parsed.flags.has_footer_index());
        assert_eq!(parsed.flags, HeaderFlags::FOOTER_PRESENT);
    }

    #[test]
    fn header_pcm_requires_bits_per_sample() {
        let mut h = sample();
        h.audio_codec = AudioCodec::Pcm;
        h.audio_bits_per_sample = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbzHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidAudioParams { bits: 0, .. }) => {}
            other => panic!("expected InvalidAudioParams for PCM with bits=0, got {other:?}"),
        }

        // PCM with bits=16 should be accepted.
        h.audio_bits_per_sample = 16;
        let mut buf2 = Vec::new();
        h.write(&mut buf2).unwrap();
        let parsed = ZmbzHeader::read(Cursor::new(&buf2)).unwrap();
        assert_eq!(parsed.audio_codec, AudioCodec::Pcm);
        assert_eq!(parsed.audio_bits_per_sample, 16);
    }

    #[test]
    fn pixel_format_bpp_and_bytes() {
        assert_eq!(PixelFormat::Pal8.bpp(), 8);
        assert_eq!(PixelFormat::Pal8.bpp_bytes(), 1);
        assert_eq!(PixelFormat::Rgb555.bpp(), 15);
        assert_eq!(PixelFormat::Rgb555.bpp_bytes(), 2);
        assert_eq!(PixelFormat::Rgb565.bpp(), 16);
        assert_eq!(PixelFormat::Rgb565.bpp_bytes(), 2);
        assert_eq!(PixelFormat::Xrgb8888.bpp(), 32);
        assert_eq!(PixelFormat::Xrgb8888.bpp_bytes(), 4);
    }

    #[test]
    fn pixel_format_from_pix_fmt() {
        assert_eq!(PixelFormat::from_pix_fmt("pal8"), Some(PixelFormat::Pal8));
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb555le"),
            Some(PixelFormat::Rgb555)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb565le"),
            Some(PixelFormat::Rgb565)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("bgra"),
            Some(PixelFormat::Xrgb8888)
        );
        assert_eq!(PixelFormat::from_pix_fmt("yuv420p"), None);
    }

    #[test]
    fn framerate_hz_ntsc() {
        let f = Framerate {
            num: 30000,
            den: 1001,
        };
        assert!((f.hz() - 29.97).abs() < 0.01);
        assert_eq!(
            f,
            Framerate {
                num: 30000,
                den: 1001
            }
        );
    }

    #[test]
    fn framerate_50_12() {
        let f = Framerate {
            num: 5012,
            den: 100,
        };
        assert!((f.hz() - 50.12).abs() < 0.001);
    }

    #[test]
    fn header_flags_helper_methods() {
        let f = HeaderFlags::EMPTY;
        assert!(!f.has_footer_index());
        assert!(!f.has_par_4_3());
        let f = f.with_footer_index(true);
        assert!(f.has_footer_index());
        assert_eq!(f.as_byte(), FLAG_FOOTER_INDEX_PRESENT);
        let f = f.with_footer_index(false);
        assert!(!f.has_footer_index());
        let f = f.with_par_4_3(true);
        assert!(f.has_par_4_3());
        assert_eq!(f.as_byte(), FLAG_PAR_4_3);
        let f = f.with_par_4_3(false);
        assert!(!f.has_par_4_3());
        // Footer + PAR combined.
        let f = HeaderFlags::EMPTY
            .with_footer_index(true)
            .with_par_4_3(true);
        assert!(f.has_footer_index());
        assert!(f.has_par_4_3());
        assert_eq!(f.as_byte(), FLAG_FOOTER_INDEX_PRESENT | FLAG_PAR_4_3);
        let f = HeaderFlags::FOOTER_PRESENT;
        assert!(f.has_footer_index());
    }
}
