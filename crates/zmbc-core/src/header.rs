#![allow(clippy::doc_lazy_continuation)]
//! `.zmbc` header parsing & writing — see [`docs/FORMAT.md`](../docs/FORMAT.md).

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Cursor, Read, Write};

use crate::error::ZmbzError;
#[allow(unused_imports)]
use crate::opus::gop_sample_span;

// ── Constants ─────────────────────────────────────────────────────────────

/// Magic identifier for the `.zmbc` format: ASCII `"ZMBC"`.
pub const MAGIC: [u8; 4] = *b"ZMBC";

/// Current file-format version encoded as a little-endian u16.
///
/// Byte layout is `[0x01, 0x00]` → u16 LE value `1` = version 1.
/// SPEC §3.1 mandates `Version` stays at 1 — there are no
/// back-compatibility shims for older `.zmbc` files.
pub const VERSION: u16 = 1;

/// Size of the fixed ZMBC header in bytes (SPEC §3.1).
///
/// Layout, 36-byte total:
///
/// | Offset | Size | Field |
/// |--------|------|----------------------------------|
/// | `0x00` | 4 | Magic `"ZMBC"` |
/// | `0x04` | 2 | Version (LE u16) |
/// | `0x06` | 2 | Width (LE u16) |
/// | `0x08` | 2 | Height (LE u16) |
/// | `0x0A` | 1 | PixelFormat |
/// | `0x0B` | 1 | CompressionType |
/// | `0x0C` | 1 | AudioCodec |
/// | `0x0D` | 1 | AudioChannels |
/// | `0x0E` | 1 | AudioBitsPerSample |
/// | `0x0F` | 4 | AudioSampleRate (LE u32) |
/// | `0x13` | 4 | Framerate.num (LE u32) |
/// | `0x17` | 4 | Framerate.den (LE u32) |
/// | `0x1B` | 4 | FrameCount (LE u32; 0=streaming) |
/// | `0x1F` | 1 | HeaderFlags (see flag consts below) |
/// | `0x20` | 1 | DisplayAspectRatio (0=square,1=4:3)|
/// | `0x21` | 3 | GopCount (u24 LE; 0=unknown, back-patched at finalize) |
pub const HEADER_SIZE: usize = 36;

/// File-absolute byte offset where the first GOP chunk starts.
///
/// The ZMBC chunk wraps the 32-byte header content in a 12-byte chunk
/// header, so the first GOP starts at:
/// `CHUNK_HEADER_SIZE + (HEADER_SIZE - MAGIC.len()) = 12 + 32 = 44`.
pub const FIRST_GOP_OFFSET: u64 =
    (crate::chunk::CHUNK_HEADER_SIZE as u64) + (HEADER_SIZE as u64 - MAGIC.len() as u64);

/// Header flag bit 2 — per-GOP variant data is present in this file
/// (e.g. multi-resolution via `--multi-res`, per-GOP framerate/audio via
/// §6.35). Decoders can check this bit in O(1) at header read time to
/// determine whether per-GOP dimensions/framerates/audio params may vary
/// across GOPs, without walking every GOP block. See
/// [`HeaderFlags::has_per_gop_variants`] for the OR-disjunction that also
/// catches §6.35 bits 3/4.
pub const FLAG_HAS_PER_GOP_VARIANTS: u8 = 0x04;

/// Header flag bit 3 — §6.35: this GOP's `GopTimeAudio` block carries
/// meaningful per-GOP framerate values, audited by `verify`. See
/// [`HeaderFlags::has_per_gop_time_audio_block`] for the disjunction
/// with [`FLAG_PER_GOP_AUDIO`] that governs whether the 15-byte block
/// is present on disk at all.
pub const FLAG_PER_GOP_FRAMERATE: u8 = 0x08;

/// Header flag bit 4 — §6.35: this GOP's `GopTimeAudio` block carries
/// meaningful per-GOP audio parameters, audited by `verify`. See
/// [`HeaderFlags::has_per_gop_time_audio_block`].
pub const FLAG_PER_GOP_AUDIO: u8 = 0x10;

/// Header flag bit 5 — per-GOP pixel format. When set, each GOP
/// lead-in carries a 1-byte `gop_pixel_format` after `gop_par`, holding
/// the `PixelFormat` byte for that GOP's video payload. When clear, all
/// GOPs use the header's global `pixel_format`.
pub const FLAG_PER_GOP_PIXEL_FORMAT: u8 = 0x20;

/// §E.7 canonical layout: the ZIDX index chunk sits **immediately after the
/// ZMBC header chunk** (at file offset [`FIRST_GOP_OFFSET`]). This is the
/// only layout — there is no at-EOF legacy and no flag selects it.
///
/// ```text
/// ZMBC header chunk | ZIDX chunk | GOP\0 chunks... | [META chunk appended]
/// ```
///
/// The ZIDX content is `u32 entry_count (LE)` followed by `entry_count`
/// 5-byte entries (`u32 keyframe_block_size | u8 frame_count`) — **no ZMBC
/// sentinel**. The encoder reserves a fixed-size ZIDX chunk right after the
/// header and rewrites it in place when encoding finishes; a reader that
/// hits a CRC mismatch on the ZIDX chunk treats the index as bogus and
/// falls back to sequential scanning (the chunk header length is still
/// trusted to locate the first GOP). The reader computes the GOP stream
/// end as `ZIDX chunk end + Σ entry sizes`, so appended chunks (META) can
/// be found after the GOPs without walking them.
///
/// Readers detect the layout by peeking the chunk fourcc at
/// [`FIRST_GOP_OFFSET`]: `"ZIDX"` → index present; `"GOP\0"` (or any other
/// fourcc) → no index (e.g. files encoded with `--no-footer-index`).
/// Header flag bit 6 — §R.9: GOP audio payloads are stored **raw**.
///
/// When set, every GOP's `gop_audio_payload` is the codec's native
/// stream verbatim: one continuous FLAC stream for `AudioCodec::Flac`
/// or the concatenated raw §6.35 Opus packets for `AudioCodec::Opus`
/// (and raw s16le PCM for `AudioCodec::Pcm`). No zlib/zstd wrapper is
/// applied — FLAC/Opus are already entropy-coded, so the container
/// compression buys ~1% or less on them while costing a decode pass.
///
/// When clear (legacy files, and all files written before §R.9), the
/// payload is wrapped in the container's zlib/zstd [`CompressionType`]
/// exactly like the GOP video stream — decoders must decompress first.
/// Decoders that predate §R.9 cannot read raw-audio files, so the flag
/// is the format's backward-compat gate: writers set it, readers branch
/// on it, and old files keep working unchanged.
pub const FLAG_AUDIO_PAYLOAD_RAW: u8 = 0x40;

/// Display aspect ratio: square 1:1 pixels (default).
pub const PAR_SQUARE: u8 = 0x00;
/// Display aspect ratio: 4:3 stretched (non-square pixels, e.g. DOS 320×200).
pub const PAR_4_3: u8 = 0x01;

/// Maximum supported dimension (width or height) in pixels.
///
/// A normative cap that prevents `width × height × bpp` arithmetic
/// from overflowing `usize` on 32-bit targets (wasm32). At 65535×65535
/// × 4 bpp the product is ~17 GiB — well beyond `u32::MAX` and
/// potentially beyond the addressable space of a 32-bit WASM linear
/// memory. The cap is generous enough for any real capture (the
/// largest known DOS resolution is 1280×1024) while keeping cap math
/// safe on all targets.
pub const MAX_DIMENSION: u16 = 8192;

/// D9: absolute per-GOP audio span ceiling, in seconds.
pub const MAX_GOP_AUDIO_SECONDS: u64 = 30;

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
    /// Zlib compression (deprecated for encoding — decoder support retained).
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

    /// Returns Err if `num == 0 || den == 0` (illegal framerate) or if the
    /// framerate is outside the normative range 1 ≤ num/den ≤ 1000 (D2/D9).
    pub fn validate(self) -> Result<(), ZmbzError> {
        if self.num == 0 || self.den == 0 {
            return Err(ZmbzError::InvalidFramerate {
                num: self.num,
                den: self.den,
            });
        }
        // D2/D9: normative framerate range 1 ≤ num/den ≤ 1000
        let hz = self.hz();
        if !(1.0..=1000.0).contains(&hz) {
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

/// Header literal byte at offset `0x1F` — bit 0 = footer-index present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderFlags(u8);

impl HeaderFlags {
    pub const EMPTY: Self = Self(0);

    pub fn from_byte(b: u8) -> Self {
        Self(b)
    }
    pub fn as_byte(self) -> u8 {
        self.0
    }
    /// The ZIDX index chunk is detected by peeking the chunk fourcc at
    /// [`FIRST_GOP_OFFSET`] — the index is always at-start (§E.7), so there
    /// is no footer-presence flag.
    pub fn has_per_gop_framerate(self) -> bool {
        (self.0 & FLAG_PER_GOP_FRAMERATE) != 0
    }
    pub fn with_per_gop_framerate(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_PER_GOP_FRAMERATE)
        } else {
            Self(self.0 & !FLAG_PER_GOP_FRAMERATE)
        }
    }
    pub fn has_per_gop_audio(self) -> bool {
        (self.0 & FLAG_PER_GOP_AUDIO) != 0
    }
    pub fn with_per_gop_audio(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_PER_GOP_AUDIO)
        } else {
            Self(self.0 & !FLAG_PER_GOP_AUDIO)
        }
    }
    /// Return true if any per-GOP variant data is present in this file.
    /// This is an OR-disjunction:
    /// - Bit 2 (`FLAG_HAS_PER_GOP_VARIANTS`) is the explicit signal set
    ///   by the encoder when `--multi-res` produces per-GOP dims differing
    ///   from the header.
    /// - Bits 3/4 (`FLAG_PER_GOP_FRAMERATE` / `FLAG_PER_GOP_AUDIO`) also
    ///   imply per-GOP variant data is present (§6.35).
    /// - Bit 5 (`FLAG_PER_GOP_PIXEL_FORMAT`) also implies per-GOP variant
    ///   data is present.
    pub fn has_per_gop_variants(self) -> bool {
        (self.0 & FLAG_HAS_PER_GOP_VARIANTS) != 0
            || self.has_per_gop_framerate()
            || self.has_per_gop_audio()
            || self.has_per_gop_pixel_format()
    }
    pub fn with_per_gop_variants(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_HAS_PER_GOP_VARIANTS)
        } else {
            Self(self.0 & !FLAG_HAS_PER_GOP_VARIANTS)
        }
    }
    /// §6.35 interpretation (A): the 15-byte [`crate::gop_block::GopTimeAudio`]
    /// block is present on every GOP iff **either** bit is set — the two
    /// bits are advisory writer-capability metadata, not independent
    /// sub-block gates. Every read/write call site that needs to know
    /// "is the block on disk" should call this rather than OR-ing the
    /// two checks itself.
    pub fn has_per_gop_time_audio_block(self) -> bool {
        self.has_per_gop_framerate() || self.has_per_gop_audio()
    }

    /// per-GOP pixel format. When set, the header's global
    /// `pixel_format` is a sentinel (the greedy maximum across all GOPs)
    /// and each GOP lead-in carries its own `gop_pixel_format` byte.
    pub fn has_per_gop_pixel_format(self) -> bool {
        (self.0 & FLAG_PER_GOP_PIXEL_FORMAT) != 0
    }

    /// Set or clear the per-GOP pixel format flag.
    pub fn with_per_gop_pixel_format(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_PER_GOP_PIXEL_FORMAT)
        } else {
            Self(self.0 & !FLAG_PER_GOP_PIXEL_FORMAT)
        }
    }

    /// §R.9: GOP audio payloads are stored raw (native FLAC/Opus/PCM
    /// stream, no zlib/zstd wrapper). See [`FLAG_AUDIO_PAYLOAD_RAW`].
    pub fn has_audio_payload_raw(self) -> bool {
        (self.0 & FLAG_AUDIO_PAYLOAD_RAW) != 0
    }

    // §E.7 at-start ZIDX is the only layout — there is no index-location
    // flag. Readers peek the chunk fourcc at [`FIRST_GOP_OFFSET`] to
    // detect index presence.

    /// Set or clear the §R.9 raw-audio-payload flag.
    pub fn with_audio_payload_raw(self, on: bool) -> Self {
        if on {
            Self(self.0 | FLAG_AUDIO_PAYLOAD_RAW)
        } else {
            Self(self.0 & !FLAG_AUDIO_PAYLOAD_RAW)
        }
    }
}

// ── ZmbcHeader ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmbcHeader {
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
    /// Display aspect ratio: `PAR_SQUARE` (0x00) for square 1:1 pixels,
    /// `PAR_4_3` (0x01) for 4:3 stretched (DOS 320×200 / 640×400).
    ///
    /// Metadata is self-describing via the `"META"` fourcc chunk wrapper
    /// (no `metadata_size` or `FLAG_METADATA_PRESENT` in the header).
    pub display_aspect_ratio: u8,
    /// §E.7: total number of GOPs in the file, as a u24 LE at content
    /// offset 0x1D (file offset 0x29). `0` = unknown / not yet
    /// back-patched (streaming encodes, files without an index, or files
    /// written before the field existed). Encoders back-patch this along
    /// with `frame_count` at finalize; readers use it to validate the
    /// ZIDX entry count (a mismatch means the index is stale/bogus).
    pub gop_count: u32,
}

impl ZmbcHeader {
    /// Read and validate a ZMBC header from `reader`. Returns the parsed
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
        let audio_bits_per_sample = reader.read_u8()?;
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

        let display_aspect_ratio = reader.read_u8()?;

        // §E.7: 3-byte GOP count (u24 LE) at content offset 0x1D.
        // 0 = unknown (not yet back-patched).
        let gop_b0 = reader.read_u8()?;
        let gop_b1 = reader.read_u8()?;
        let gop_b2 = reader.read_u8()?;
        let gop_count = (gop_b0 as u32) | ((gop_b1 as u32) << 8) | ((gop_b2 as u32) << 16);
        let _ = gop_b0;
        let _ = gop_b1;
        let _ = gop_b2;

        // ── §3.2 validation: reject zero dimensions, bad framerate, and
        //    mismatched audio params before returning the header.
        if width == 0 || height == 0 {
            return Err(ZmbzError::InvalidDimensions { width, height });
        }
        // Issue #3 / ROADMAP O.3: enforce a normative max-dimension
        // bound so `width × height × bpp` cap arithmetic cannot
        // overflow `usize` on 32-bit targets (wasm32). Without this,
        // a crafted 65535×65535 header would wrap the decompression
        // bomb cap to a too-small value, defeating the guard.
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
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
        if audio_codec != AudioCodec::None {
            if audio_channels == 0 || audio_channels > 32 {
                return Err(ZmbzError::InvalidAudioParams {
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    bits: audio_bits_per_sample,
                });
            }
            // D2/D9: Opus channels ≤ 2
            if audio_codec == AudioCodec::Opus && audio_channels > 2 {
                return Err(ZmbzError::InvalidAudioParams {
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    bits: audio_bits_per_sample,
                });
            }
            // D10: 1000..=384000 Hz. A rate below the 1000 fps framerate
            // ceiling makes R.8 per-frame offsets outnumber samples
            // (`compute_pcm_frame_offsets` amplification); 384 kHz is the
            // top of real hardware. Captures sit at 8000–96000 Hz.
            if !(1_000..=384_000).contains(&audio_sample_rate) {
                return Err(ZmbzError::InvalidAudioParams {
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    bits: audio_bits_per_sample,
                });
            }
            if audio_bits_per_sample > 64 {
                return Err(ZmbzError::InvalidAudioParams {
                    channels: audio_channels,
                    sample_rate: audio_sample_rate,
                    bits: audio_bits_per_sample,
                });
            }
        }
        // PCM requires bits-per-sample > 0 (typically 8, 16, 24, or 32).
        if audio_codec == AudioCodec::Pcm && audio_bits_per_sample == 0 {
            return Err(ZmbzError::InvalidAudioParams {
                channels: audio_channels,
                sample_rate: audio_sample_rate,
                bits: audio_bits_per_sample,
            });
        }
        // E6 follow-up: `display_aspect_ratio` is a closed enum
        // (`PAR_SQUARE` = 0x00, `PAR_4_3` = 0x01). Any other value is
        // malformed and rejected at read time. This closes the spec
        // note's "no value range is enforced on the wire" gap — a
        // future writer bug that emits e.g. 0xFF will now be caught
        // by every reader, not silently accepted and treated as
        // `PAR_SQUARE` downstream.
        if display_aspect_ratio != PAR_SQUARE && display_aspect_ratio != PAR_4_3 {
            return Err(ZmbzError::UnknownDisplayAspectRatio(display_aspect_ratio));
        }

        // Metadata is discovered via fourcc chunk walk, not a header flag bit.

        Ok(ZmbcHeader {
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
            display_aspect_ratio,
            gop_count,
        })
    }

    /// Detect whether `data` starts with a fourcc-chunked ZMBC header.
    ///
    /// Both chunked and flat formats start with `"ZMBC"` at
    /// byte 0. The discriminant is bytes 4–7 as a u32 LE:
    /// - Chunked: `== 32` (the ZMBC chunk's content length = HEADER_SIZE - 4)
    /// - Flat:    `== 1`  (VERSION u16 LE = 0x0001)
    ///
    /// Returns `false` when `data` is shorter than 8 bytes.
    pub fn is_chunked(data: &[u8]) -> bool {
        data.len() >= 8
            && data[0..4] == MAGIC
            && u32::from_le_bytes([data[4], data[5], data[6], data[7]])
                == (HEADER_SIZE - MAGIC.len()) as u32
    }

    /// Auto-detect chunked vs flat format and read the header from a
    /// byte buffer.
    ///
    /// For chunked format: expects at least [`FIRST_GOP_OFFSET`] bytes
    /// (12-byte chunk header + 32-byte content). Strips the chunk
    /// wrapper, prepends MAGIC, and parses.
    ///
    /// For flat format: expects at least [`HEADER_SIZE`] bytes and
    /// parses directly.
    ///
    /// **Note:** This does NOT verify the chunk CRC-32C. Callers that
    /// need CRC verification (e.g. stream-based readers) should use
    /// [`Self::is_chunked`] for detection and handle the chunk read
    /// themselves via [`crate::chunk::read_chunk`].
    pub fn read_auto(buffer: &[u8]) -> Result<Self, ZmbzError> {
        if Self::is_chunked(buffer) {
            if buffer.len() < FIRST_GOP_OFFSET as usize {
                return Err(ZmbzError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "buffer too small for chunked ZMBC header",
                )));
            }
            let content = &buffer[crate::chunk::CHUNK_HEADER_SIZE..FIRST_GOP_OFFSET as usize];
            let mut full = Vec::with_capacity(HEADER_SIZE);
            full.extend_from_slice(&MAGIC);
            full.extend_from_slice(content);
            Self::read(&mut Cursor::new(&full))
        } else {
            Self::read(&mut Cursor::new(buffer))
        }
    }

    /// Write the header in canonical 36-byte ZMBC binary layout to `writer`.
    ///
    /// Computed via `u64` to avoid overflow on 32-bit targets
    /// (wasm32). The result is cast to `usize` only after the
    /// arithmetic — safe because `MAX_DIMENSION` enforcement in
    /// [`Self::read`] guarantees the product fits in `usize` on all
    /// supported targets (8192 × 8192 × 4 × 4 = 1 GiB < u32::MAX).
    pub fn max_video_payload_bytes(&self) -> usize {
        let bytes =
            (self.width as u64) * (self.height as u64) * (self.pixel_format.bpp_bytes() as u64) * 4;
        bytes as usize
    }

    /// Maximum bytes a single audio payload should ever occupy.
    /// Used as a parser-safety cap.
    ///
    /// Derived from the header's audio parameters rather than a hardcoded
    /// constant: `channels × bytes_per_sample × sample_rate` gives the
    /// absolute upper bound for one second of uncompressed PCM, which is
    /// the largest FLAC frame the encoder can produce for a single GOP.
    /// A 2-channel 48 kHz 16-bit stream yields 192 KiB — well below the
    /// old hardcoded 1 MiB cap but still generous enough for multi-second
    /// GOPs. Returns 0 when `audio_codec == None` (no audio track).
    pub fn max_audio_payload_bytes(&self) -> usize {
        if self.audio_codec == AudioCodec::None {
            return 0;
        }
        let bytes_per_sample = (self.audio_bits_per_sample as usize).div_ceil(8);
        let channels = self.audio_channels.max(1) as usize;
        let sample_rate = self.audio_sample_rate.max(1) as usize;
        // One second of uncompressed PCM is the absolute upper bound
        // for a single FLAC stream (even a multi-GOP-second GOP won't
        // produce a larger compressed payload than its raw PCM input).
        channels * bytes_per_sample * sample_rate
    }

    /// Physical upper bound for ONE GOP's uncompressed audio payload: the
    /// GOP's §R.8 sample span × channels × bytes/sample, plus a FLAC
    /// framing allowance. D2 (OPUS.md 2026-09-28): the lead-in's declared
    /// `gop_audio_uncompressed` is untrusted u32 — up to 4 GiB — so the cap
    /// for a GOP must come from the timeline math, not the file.
    ///
    /// `gop_start_frame` / `frame_count` place the GOP on the timeline; the
    /// span derives from the header's exact rational framerate, matching the
    /// writer's own slot math.
    pub fn max_gop_audio_payload_bytes(&self, gop_start_frame: u32, frame_count: u16) -> usize {
        if self.audio_codec == AudioCodec::None {
            return 0;
        }
        let bytes_per_sample = (self.audio_bits_per_sample as usize).div_ceil(8);
        let channels = self.audio_channels.max(1) as usize;
        // D2/D9: the GOP's own timeline span, hard-capped at 30 s of audio.
        // Real captures (50–70 fps) sit far below it; a 255-frame GOP only
        // reaches 30 s under ~8.5 fps.
        let rate = self.audio_sample_rate.max(1);
        let samples = gop_sample_span(
            u64::from(gop_start_frame),
            frame_count,
            self.framerate,
            rate,
        )
        .min(MAX_GOP_AUDIO_SECONDS as usize * rate as usize);
        // FLAC framing overhead (~42 B/GOP STREAMINFO + frame headers) plus
        // a small slack factor so legitimately dense streams are not
        // rejected; the result stays orders of magnitude below the u32 the
        // lead-in could declare.
        let pcm = samples
            .saturating_mul(channels)
            .saturating_mul(bytes_per_sample);
        pcm.saturating_mul(2).saturating_add(64 * 1024)
    }

    /// D2: decompression cap for one GOP's audio payload. The lead-in's
    /// `declared` `gop_audio_uncompressed` is untrusted, so it only ever
    /// tightens [`Self::max_gop_audio_payload_bytes`]. Raw payloads
    /// (§R.9) ignore it: nothing inflates, and the encoder declares PCM
    /// bytes there, which an incompressible FLAC stream can exceed.
    pub fn gop_audio_cap(&self, gop_start_frame: u32, frame_count: u16, declared: u32) -> usize {
        let physical = self.max_gop_audio_payload_bytes(gop_start_frame, frame_count);
        if declared == 0 || self.flags.has_audio_payload_raw() {
            physical
        } else {
            physical.min(declared as usize)
        }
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
        writer.write_u8(self.audio_bits_per_sample)?;
        writer.write_u32::<LittleEndian>(self.audio_sample_rate)?;
        writer.write_u32::<LittleEndian>(self.framerate.num)?;
        writer.write_u32::<LittleEndian>(self.framerate.den)?;
        writer.write_u32::<LittleEndian>(self.frame_count)?;
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u8(self.display_aspect_ratio)?;
        // §E.7: u24 LE GOP count (low 24 bits; 0 = unknown).
        writer.write_all(&[
            (self.gop_count & 0xFF) as u8,
            ((self.gop_count >> 8) & 0xFF) as u8,
            ((self.gop_count >> 16) & 0xFF) as u8,
        ])?;
        Ok(())
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample() -> ZmbcHeader {
        ZmbcHeader {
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
            display_aspect_ratio: PAR_SQUARE,
            gop_count: 0,
        }
    }

    #[test]
    fn header_size_is_36() {
        assert_eq!(HEADER_SIZE, 36);
        assert_eq!(MAGIC, *b"ZMBC");
        assert_eq!(VERSION, 1);
    }

    #[test]
    fn header_round_trip_320x200_50_12hz_rgb565() {
        let h = sample();
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert_eq!(buf.len(), HEADER_SIZE);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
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
        let h = ZmbcHeader {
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
            display_aspect_ratio: PAR_SQUARE,
            gop_count: 0,
        };
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();

        // 0x00..0x04 magic
        assert_eq!(&buf[0..4], b"ZMBC");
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
        // 0x0E audio bits/sample = 16
        assert_eq!(buf[14], 16);
        // 0x0F..0x13 sample rate 44100 = 0x0000AC44 LE
        assert_eq!(
            u32::from_le_bytes([buf[15], buf[16], buf[17], buf[18]]),
            44_100
        );
        // 0x13..0x17 framerate.num = 5012 = 0x1394
        assert_eq!(
            u32::from_le_bytes([buf[19], buf[20], buf[21], buf[22]]),
            5012
        );
        // 0x17..0x1B framerate.den = 100
        assert_eq!(
            u32::from_le_bytes([buf[23], buf[24], buf[25], buf[26]]),
            100
        );
        // 0x1B..0x1F frame_count = 5
        assert_eq!(u32::from_le_bytes([buf[27], buf[28], buf[29], buf[30]]), 5);
        // 0x1F flags
        assert_eq!(buf[31], 0x00);
        // 0x20 display_aspect_ratio = 0 (square)
        assert_eq!(buf[32], PAR_SQUARE);
        // 0x21..0x24 gop_count = 0 (unknown)
        assert_eq!(&buf[33..36], &[0u8; 3]);
    }

    #[test]
    fn header_bad_magic() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(b"XXXX");
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::BadMagic(_)) => {}
            other => panic!("expected BadMagic, got {other:?}"),
        }
    }

    #[test]
    fn header_bad_version() {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&9999u16.to_le_bytes());
        match ZmbcHeader::read(Cursor::new(&buf)) {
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidFramerate { num: 0, den: _ }) => {}
            other => panic!("expected InvalidFramerate, got {other:?}"),
        }

        // den = 0
        let mut h = sample();
        h.framerate.den = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbcHeader::read(Cursor::new(&buf)) {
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidAudioParams { .. }) => {}
            other => panic!("expected InvalidAudioParams, got {other:?}"),
        }

        // Now zero out audio params — should be accepted.
        h.audio_channels = 0;
        h.audio_sample_rate = 0;
        h.audio_bits_per_sample = 0;
        let mut buf2 = Vec::new();
        h.write(&mut buf2).unwrap();
        let parsed = ZmbcHeader::read(Cursor::new(&buf2)).unwrap();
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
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
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownAudioCodec(0xAB)) => {}
            other => panic!("expected UnknownAudioCodec, got {other:?}"),
        }
    }

    #[test]
    fn header_gop_count_round_trips() {
        let mut h = sample();
        h.gop_count = 0xABCDEF;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        // u24 LE at bytes 33..36.
        assert_eq!(&buf[33..36], &[0xEF, 0xCD, 0xAB]);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.gop_count, 0xABCDEF);
    }

    #[test]
    fn header_gop_count_zero_means_unknown() {
        let mut h = sample();
        h.gop_count = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.gop_count, 0);
    }

    #[test]
    fn header_per_gop_framerate_flag_round_trips() {
        let mut h = sample();
        h.flags = HeaderFlags::EMPTY.with_per_gop_framerate(true);
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert_eq!(buf[31], FLAG_PER_GOP_FRAMERATE);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert!(parsed.flags.has_per_gop_framerate());
        assert!(!parsed.flags.has_per_gop_audio());
    }

    #[test]
    fn header_per_gop_audio_flag_round_trips() {
        let mut h = sample();
        h.flags = HeaderFlags::EMPTY.with_per_gop_audio(true);
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert_eq!(buf[31], FLAG_PER_GOP_AUDIO);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert!(parsed.flags.has_per_gop_audio());
        assert!(!parsed.flags.has_per_gop_framerate());
    }

    #[test]
    fn header_per_gop_time_audio_block_is_or_of_both_bits() {
        // Neither bit set -> block absent.
        assert!(!HeaderFlags::EMPTY.has_per_gop_time_audio_block());
        // Either bit alone -> block present.
        assert!(HeaderFlags::EMPTY
            .with_per_gop_framerate(true)
            .has_per_gop_time_audio_block());
        assert!(HeaderFlags::EMPTY
            .with_per_gop_audio(true)
            .has_per_gop_time_audio_block());
        // Both bits -> block present.
        assert!(HeaderFlags::EMPTY
            .with_per_gop_framerate(true)
            .with_per_gop_audio(true)
            .has_per_gop_time_audio_block());
        // Independent of unrelated bits (raw-audio flag untouched).
        let f = HeaderFlags::EMPTY
            .with_audio_payload_raw(true)
            .with_per_gop_framerate(true);
        assert!(f.has_audio_payload_raw());
        assert!(f.has_per_gop_time_audio_block());
    }

    /// Build a minimal-valid 36-byte header buffer with the given
    /// width/height/PAR/reserved override.
    fn make_header_buf(width: u16, height: u16, par: u8, gop_count: [u8; 3]) -> Vec<u8> {
        let mut buf = vec![0u8; HEADER_SIZE];
        buf[..4].copy_from_slice(&MAGIC);
        buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
        buf[6..8].copy_from_slice(&width.to_le_bytes());
        buf[8..10].copy_from_slice(&height.to_le_bytes());
        buf[10] = PixelFormat::Rgb565 as u8; // 0x10
        buf[11] = CompressionType::Zlib as u8; // 0x00
        buf[12] = AudioCodec::None as u8; // 0x00 — audio fields stay zero
                                          // bytes 13..15 = audio_channels + audio_bits_per_sample (all zero)
                                          // bytes 15..19 = audio_sample_rate (all zero)
                                          // bytes 19..23 = framerate.num (use 60/1 LE)
        buf[19..23].copy_from_slice(&60u32.to_le_bytes());
        // bytes 23..27 = framerate.den
        buf[23..27].copy_from_slice(&1u32.to_le_bytes());
        // bytes 27..31 = frame_count (0 = streaming sentinel)
        // bytes 31..32 = flags + display_aspect_ratio placeholder
        buf[32] = par;
        // gop_count = 3 bytes at 0x21..0x23
        buf[33..36].copy_from_slice(&gop_count);
        buf
    }

    #[test]
    fn header_unknown_display_aspect_ratio_rejected() {
        // E6 follow-up: the closed enum {PAR_SQUARE=0x00, PAR_4_3=0x01}
        // is now enforced on read. 0x02 is not a valid PAR value and
        // must be rejected with `UnknownDisplayAspectRatio(0x02)`.
        let buf = make_header_buf(320, 200, 0x02, [0u8; 3]);
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownDisplayAspectRatio(0x02)) => {}
            other => panic!("expected UnknownDisplayAspectRatio(0x02), got {other:?}"),
        }

        // 0xFF (a "definitely malformed" value) is also rejected.
        let buf = make_header_buf(320, 200, 0xFF, [0u8; 3]);
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::UnknownDisplayAspectRatio(0xFF)) => {}
            other => panic!("expected UnknownDisplayAspectRatio(0xFF), got {other:?}"),
        }

        // The error message includes the actual value and the two
        // valid options, so an operator hitting this in production
        // knows exactly what to fix.
        let buf = make_header_buf(320, 200, 0x77, [0u8; 3]);
        let err = ZmbcHeader::read(Cursor::new(&buf))
            .expect_err("0x77 should be rejected as unknown PAR");
        let msg = format!("{err}");
        assert!(
            msg.contains("0x77"),
            "error message should include value: {msg}"
        );
        assert!(
            msg.contains("PAR_SQUARE") && msg.contains("PAR_4_3"),
            "error message should name the valid options: {msg}"
        );

        // Both valid values round-trip cleanly.
        for &valid in &[PAR_SQUARE, PAR_4_3] {
            let buf = make_header_buf(320, 200, valid, [0u8; 3]);
            let parsed = ZmbcHeader::read(Cursor::new(&buf)).expect("valid PAR value should parse");
            assert_eq!(parsed.display_aspect_ratio, valid);
            assert_eq!(parsed.width, 320);
            assert_eq!(parsed.height, 200);
        }
    }

    #[test]
    fn header_gop_count_bytes_round_trip() {
        // §E.7: the 3 reserved bytes now carry the u24 GOP count.
        let buf = make_header_buf(320, 200, PAR_SQUARE, [0x34, 0x12, 0x00]);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.gop_count, 0x1234);
        assert_eq!(parsed.width, 320);
        assert_eq!(parsed.height, 200);

        let buf = make_header_buf(320, 200, PAR_SQUARE, [0xFF, 0xFF, 0xFF]);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.gop_count, 0xFF_FFFF);

        // All-zero → 0 (unknown).
        let buf = make_header_buf(320, 200, PAR_SQUARE, [0u8; 3]);
        let parsed = ZmbcHeader::read(Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.gop_count, 0);
    }

    #[test]
    fn header_pcm_requires_bits_per_sample() {
        let mut h = sample();
        h.audio_codec = AudioCodec::Pcm;
        h.audio_bits_per_sample = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        match ZmbcHeader::read(Cursor::new(&buf)) {
            Err(ZmbzError::InvalidAudioParams { bits: 0, .. }) => {}
            other => panic!("expected InvalidAudioParams for PCM with bits=0, got {other:?}"),
        }

        // PCM with bits=16 should be accepted.
        h.audio_bits_per_sample = 16;
        let mut buf2 = Vec::new();
        h.write(&mut buf2).unwrap();
        let parsed = ZmbcHeader::read(Cursor::new(&buf2)).unwrap();
        assert_eq!(parsed.audio_codec, AudioCodec::Pcm);
        assert_eq!(parsed.audio_bits_per_sample, 16);
    }

    #[test]
    fn header_sanitizes_audio_parameters() {
        let mut h = sample();
        h.audio_codec = AudioCodec::Flac;

        // Zero channels should be rejected.
        h.audio_channels = 0;
        let mut buf = Vec::new();
        h.write(&mut buf).unwrap();
        assert!(matches!(
            ZmbcHeader::read(Cursor::new(&buf)),
            Err(ZmbzError::InvalidAudioParams { .. })
        ));

        // Excess channels should be rejected.
        let mut h2 = sample();
        h2.audio_channels = 33;
        let mut buf2 = Vec::new();
        h2.write(&mut buf2).unwrap();
        assert!(matches!(
            ZmbcHeader::read(Cursor::new(&buf2)),
            Err(ZmbzError::InvalidAudioParams { .. })
        ));

        // Excess sample rate should be rejected.
        let mut h3 = sample();
        h3.audio_sample_rate = 384_001;
        let mut buf3 = Vec::new();
        h3.write(&mut buf3).unwrap();
        assert!(matches!(
            ZmbcHeader::read(Cursor::new(&buf3)),
            Err(ZmbzError::InvalidAudioParams { .. })
        ));

        // D10: a sub-1 kHz rate is rejected; the real-capture range reads.
        for (rate, ok) in [
            (999, false),
            (1_000, true),
            (8_000, true),
            (96_000, true),
            (384_000, true),
        ] {
            let mut h = sample();
            h.audio_sample_rate = rate;
            let mut buf = Vec::new();
            h.write(&mut buf).unwrap();
            assert_eq!(
                ZmbcHeader::read(Cursor::new(&buf)).is_ok(),
                ok,
                "rate {rate}"
            );
        }

        // Excess bits per sample should be rejected.
        let mut h4 = sample();
        h4.audio_bits_per_sample = 65;
        let mut buf4 = Vec::new();
        h4.write(&mut buf4).unwrap();
        assert!(matches!(
            ZmbcHeader::read(Cursor::new(&buf4)),
            Err(ZmbzError::InvalidAudioParams { .. })
        ));
    }

    #[test]
    fn gop_audio_cap_never_trusts_the_declared_size() {
        let h = sample();
        let physical = h.max_gop_audio_payload_bytes(0, 10);
        // A 4 GiB declaration is clamped to the timeline bound (D2)...
        assert_eq!(h.gop_audio_cap(0, 10, u32::MAX), physical);
        // ...a smaller one tightens it, and 0 falls back to it.
        assert_eq!(h.gop_audio_cap(0, 10, 100), 100);
        assert_eq!(h.gop_audio_cap(0, 10, 0), physical);
        // Raw payloads ignore the declaration (PCM bytes, not FLAC bytes).
        let mut raw = h.clone();
        raw.flags = HeaderFlags::from_byte(FLAG_AUDIO_PAYLOAD_RAW);
        assert_eq!(raw.gop_audio_cap(0, 10, 100), physical);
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
        assert_eq!(f.as_byte(), 0);
        let f = f.with_audio_payload_raw(true);
        assert!(f.has_audio_payload_raw());
        assert_eq!(f.as_byte(), FLAG_AUDIO_PAYLOAD_RAW);
        let f = f.with_audio_payload_raw(false);
        assert!(!f.has_audio_payload_raw());
    }

    // ── per-GOP variants flag ────────────────────────────────────

    #[test]
    fn flag_has_per_gop_variants_default_false() {
        assert!(!HeaderFlags::EMPTY.has_per_gop_variants());
    }

    #[test]
    fn flag_has_per_gop_variants_set_after_set() {
        let f = HeaderFlags::EMPTY.with_per_gop_variants(true);
        assert!(f.has_per_gop_variants());
        assert_eq!(f.as_byte(), FLAG_HAS_PER_GOP_VARIANTS);
        let f = f.with_per_gop_variants(false);
        assert!(!f.has_per_gop_variants());
    }

    #[test]
    fn flag_has_per_gop_variants_or_with_per_gop_bits() {
        // FLAG_PER_GOP_FRAMERATE alone triggers it.
        let f = HeaderFlags::EMPTY.with_per_gop_framerate(true);
        assert!(f.has_per_gop_variants());
        // FLAG_PER_GOP_AUDIO alone triggers it.
        let f = HeaderFlags::EMPTY.with_per_gop_audio(true);
        assert!(f.has_per_gop_variants());
        // Both bits together.
        let f = HeaderFlags::EMPTY
            .with_per_gop_framerate(true)
            .with_per_gop_audio(true);
        assert!(f.has_per_gop_variants());
        // The explicit bit also works independently.
        let f = HeaderFlags::EMPTY
            .with_audio_payload_raw(true)
            .with_per_gop_variants(true);
        assert!(f.has_per_gop_variants());
        assert!(f.has_audio_payload_raw());
    }

    #[test]
    fn flag_has_per_gop_variants_unrelated_bits_do_not_trigger() {
        // Raw-audio alone should NOT trigger.
        let f = HeaderFlags::EMPTY.with_audio_payload_raw(true);
        assert!(!f.has_per_gop_variants());
        // Metadata presence is determined by walking fourcc chunks for a
        // "META" chunk.
    }

    // ── per-GOP pixel format flag ───────────────────────────────

    #[test]
    fn flag_per_gop_pixel_format_round_trips() {
        let f = HeaderFlags::EMPTY;
        assert!(!f.has_per_gop_pixel_format());
        let f = f.with_per_gop_pixel_format(true);
        assert!(f.has_per_gop_pixel_format());
        assert_eq!(f.as_byte(), FLAG_PER_GOP_PIXEL_FORMAT);
        let f = f.with_per_gop_pixel_format(false);
        assert!(!f.has_per_gop_pixel_format());
    }

    #[test]
    fn flag_per_gop_pixel_format_triggers_variants() {
        let f = HeaderFlags::EMPTY.with_per_gop_pixel_format(true);
        assert!(f.has_per_gop_variants());
    }

    #[test]
    fn flag_per_gop_pixel_format_with_raw_audio() {
        let f = HeaderFlags::EMPTY
            .with_audio_payload_raw(true)
            .with_per_gop_pixel_format(true);
        assert!(f.has_audio_payload_raw());
        assert!(f.has_per_gop_pixel_format());
        assert!(f.has_per_gop_variants());
        // Raw audio preserved, pixel format set.
        assert_eq!(
            f.as_byte(),
            FLAG_AUDIO_PAYLOAD_RAW | FLAG_PER_GOP_PIXEL_FORMAT
        );
    }
}
