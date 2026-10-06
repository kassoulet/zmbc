#![allow(clippy::doc_lazy_continuation)]
//! Error types for ZMBZ parsing, decoding, encoding, and I/O operations.

// All error variants for the `.zmbc` format plus historical
// decoding / I/O errors. Display impls render a one-line
// message suitable for log output; tests assert against `format!("{err}")`.
#[derive(Debug)]
pub enum ZmbzError {
    // ── Low-level IO ────────────────────────────────────────────────────
    /// Underlying I/O error (read/write failures, EOF, etc.)
    Io(std::io::Error),

    // ── Header / version ────────────────────────────────────────────────
    /// The file does not start with the expected `"ZMBC"` magic bytes.
    BadMagic([u8; 4]),
    /// The version field is not supported by this parser.
    UnsupportedVersion(u16),
    /// Framerate numerator or denominator is zero (illegal — would cause div‑0).
    InvalidFramerate { num: u32, den: u32 },
    /// Width or height is zero (must each be ≥ 1).
    InvalidDimensions { width: u16, height: u16 },
    /// Audio fields are nonzero but audio codec is None.
    InvalidAudioParams {
        channels: u8,
        sample_rate: u32,
        bits: u8,
    },
    /// The `PixelFormat` byte was not recognised (`0x00` reserved).
    UnknownPixelFormat(u8),
    /// The `CompressionType` byte was not recognised.
    UnknownCompressionType(u8),
    /// The `AudioCodec` byte was not recognised.
    UnknownAudioCodec(u8),
    /// The `display_aspect_ratio` byte was not one of the closed enum
    /// values `PAR_SQUARE` (0x00) or `PAR_4_3` (0x01). See SPEC §3.1
    /// and FORMAT.md §"Display Aspect Ratio (PAR)" — any other value
    /// is treated as malformed and rejected at read time (E6 follow-up).
    UnknownDisplayAspectRatio(u8),

    // ── Per-frame decoding ──────────────────────────────────────────────
    /// A decompressed frame payload was empty (zero bytes after compress).
    EmptyFrame,
    /// Frame decompressed length is inconsistent with what the header asserts.
    TruncatedFrame { expected: usize, got: usize },
    /// Frame lead-in declares a video/audio size that exceeds the max allowed
    /// payload bytes (framebuffer cap — see SPEC §3.2).
    BlockSizeExceedsFile { declared: u64, remaining: u64 },
    /// Decoder was asked to apply a delta before seeing a keyframe.
    NoKeyframeYet,
    /// GOP lead-in declares frame_count > 255, exceeding the §E.7 index
    /// entry's u8 frame_count field (D7).
    InvalidFrameCount(u16),
    /// Frame lead-in CRC-32C did not match (corruption / bitrot).
    FrameChecksumMismatch {
        frame_index: u64,
        expected: u32,
        got: u32,
    },
    /// Inner-ZMBV delta opcode stream ran out of bytes mid-block.
    TruncatedDeltaOpcode,

    // ── Seek index (ZIDX) ────────────────────────────────────────────────
    /// No seek index is present on this file (no at-start `"ZIDX"` chunk).
    NoFooterIndex,
    /// The chunk right after the header is not a `"ZIDX"` index (magic mismatch).
    BadFooterMagic([u8; 4]),
    /// File ended before a full ZIDX index block could be read.
    FooterIndexTruncated {
        expected_bytes: usize,
        got_bytes: usize,
    },
    /// Seek index points outside the file (corruption).
    FooterIndexOutOfBounds { offset: u64, index_start: u64 },
    /// Seek index entries are not strictly monotonically increasing.
    FooterIndexNotMonotonic { prev: u64, next: u64, frame: usize },
    /// Seek index entry-count disagrees with the header's `frame_count`.
    FooterIndexWrongCount {
        header_count: u32,
        trailer_count: usize,
    },
    /// `seek_to_frame(target)` was called with `target >= index.len()`.
    FrameOutOfRange { target: u64, count: u64 },
    /// `nearest_prior_keyframe` returned `None` (no keyframe at or before target).
    NoKeyframeInIndex { target: u64 },
    // ── Decoder (delta opcode) ─────────────────────────────────────────
    /// Inner-ZMBV delta opcode stream contained an unrecognised opcode byte.
    UnknownDeltaOpcode(u8),

    // ── GOP-atomic (O.9) ────────────────────────────────────────────────
    /// `read_gop_atomic` hit EOF mid-keyframe-lead-in (no full 21-byte
    /// lead-in consumed) — clean end-of-stream; surfaces as `Ok(None)`
    /// at the API layer.
    GopTruncatedLeadIn,
    /// The keyframe block's `gop_video_uncompressed` and
    /// `keyframe_decompressed` fields are inconsistent: the
    /// keyframe body claims more bytes than the GOP stream can
    /// hold. Surfaces before the inner deplanarize/decode walk
    /// begins, so a parser-safety failure does not decode.
    GopInnerByteRangeInvalid {
        keyframe_decompressed: u32,
        gop_video_uncompressed: u32,
    },
    /// The GOP lead-in's `gop_width` / `gop_height` are out of range.
    ///
    /// §3.2 parser safety: these two fields come straight off the wire and
    /// are what every decode path sizes its framebuffer allocations from
    /// (`ZmbzDecoder::new_with_pixel_format`). `MAX_DIMENSION` is enforced on
    /// the *header* dims in `ZmbcHeader::read`, but nothing capped the
    /// per-GOP ones, so a crafted lead-in could drive a multi-gigabyte
    /// allocation (or, on wasm32, overflow the `usize` sizing arithmetic).
    /// Rejected at the parse boundary, before any allocation is sized.
    ///
    /// `max_width` / `max_height` carry the bound that was violated — the
    /// owning header's dims where the caller supplied them, otherwise
    /// [`crate::header::MAX_DIMENSION`].
    GopDimensionsOutOfRange {
        gop_width: u16,
        gop_height: u16,
        max_width: u16,
        max_height: u16,
    },
    /// A GOP declares audio while the header's `AudioCodec` is `None`.
    ///
    /// FORMAT.md states the invariant as a reader rule: with
    /// `AudioCodec = None`, every GOP MUST carry `gop_audio_compressed = 0`
    /// and `gop_audio_uncompressed = 0`, and `gop_audio_payload` is absent.
    /// It was previously checked only by the `zmbc-encoder verify` CLI.
    GopAudioPresentWithCodecNone {
        gop_audio_compressed: u32,
        gop_audio_uncompressed: u32,
    },
    /// The §6.35 Opus packet table's `packet_count` disagrees with the
    /// count implied by `gop_audio_samples`. Packets are a fixed 20 ms
    /// each, so the count is fully determined by the sample count —
    /// a mismatch means a corrupt or hand-built table, and is rejected
    /// before the length array is allocated.
    GopOpusPacketCountMismatch {
        gop_audio_samples: u32,
        declared: u32,
        expected: u32,
    },

    // ── Container block evolution ────────────────────────────────────
    /// The stream contained a [`crate::ContainerBlock`] variant that
    /// this reader does not support. Because `ContainerBlock` is
    /// `#[non_exhaustive]`, future format versions may add new
    /// variants; existing readers must surface them as a hard error
    /// rather than `unreachable!()` (which would panic on a
    /// well-formed future file).
    UnknownContainerVariant(u8),

    // ── Metadata (§6.5) ────────────────────────────────────────────
    /// Metadata block magic bytes did not match `b"META"`.
    BadMetadataMagic([u8; 4]),
    /// Metadata presence is determined by walking fourcc chunks for a
    /// `"META"` fourcc (no `metadata_size` in the header).
    MetadataTruncated { size: usize, file_size: usize },
    /// Metadata JSON is malformed.
    MetadataBadChunk { tag: [u8; 4], reason: String },

    // ── Fourcc-chunked container ────────────────────────────
    /// A chunk's CRC-32C did not match the computed value over its
    /// content. The chunk name identifies which block is corrupted.
    ChunkCrcMismatch {
        name: [u8; 4],
        expected: u32,
        computed: u32,
    },
}

impl std::fmt::Display for ZmbzError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // ── IO ──
            Self::Io(e) => write!(f, "I/O error: {e}"),

            // ── Header ──
            Self::BadMagic(b) => write!(f, "bad magic bytes: {b:02X?} (expected ZMBC)"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported version: {v}"),
            Self::InvalidFramerate { num, den } => {
                write!(f, "invalid framerate: {num}/{den} (num and den must be > 0)")
            }
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid dimensions: {width}×{height} (must each be ≥ 1)")
            }
            Self::InvalidAudioParams {
                channels,
                sample_rate,
                bits,
            } => write!(
                f,
                "audio codec is None, but audio params are nonzero: {channels} ch, {sample_rate} Hz, {bits} bit"
            ),
            Self::UnknownPixelFormat(b) => write!(f, "unknown pixel format: 0x{b:02X}"),
            Self::UnknownCompressionType(b) => write!(f, "unknown compression type: 0x{b:02X}"),
            Self::UnknownAudioCodec(b) => write!(f, "unknown audio codec: 0x{b:02X}"),
            Self::UnknownDisplayAspectRatio(b) => write!(
                f,
                "unknown display aspect ratio: 0x{b:02X} (expected PAR_SQUARE=0x00 or PAR_4_3=0x01)"
            ),

            // ── Per-frame ──
            Self::EmptyFrame => write!(f, "empty frame payload"),
            Self::TruncatedFrame { expected, got } => {
                write!(f, "truncated frame: expected {expected} bytes, got {got}")
            }
            Self::BlockSizeExceedsFile {
                declared,
                remaining,
            } => write!(
                f,
                "frame block size {declared} exceeds max allowed payload {remaining} bytes"
            ),
            Self::NoKeyframeYet => {
                write!(
                    f,
                    "delta frame before keyframe (decoder still initialising)"
                )
            }
            Self::InvalidFrameCount(count) => {
                write!(f, "GOP frame_count {count} exceeds maximum 255 (u8 in ZIDX index entry)")
            }
            Self::FrameChecksumMismatch {
                frame_index,
                expected,
                got,
            } => write!(
                f,
                "frame {frame_index} CRC-32C mismatch (expected 0x{expected:08X}, got 0x{got:08X})"
            ),
            Self::TruncatedDeltaOpcode => write!(f, "delta frame ran out of bytes mid-block"),

            // ── Seek index ──
            Self::NoFooterIndex => write!(f, "file has no seek index"),
            Self::BadFooterMagic(b) => write!(f, "bad ZIDX magic: {b:02X?} (expected ZIDX)"),
            Self::FooterIndexTruncated {
                expected_bytes,
                got_bytes,
            } => write!(
                f,
                "ZIDX index truncated: expected {expected_bytes} index-entry bytes, got {got_bytes}"
            ),
            Self::FooterIndexOutOfBounds {
                offset,
                index_start,
            } => write!(
                f,
                "seek index offset {offset} out of bounds [HEADER_SIZE, {index_start})"
            ),
            Self::FooterIndexNotMonotonic { prev, next, frame } => write!(
                f,
                "seek index non-monotonic at frame {frame}: prev {prev} >= next {next}"
            ),
            Self::FooterIndexWrongCount {
                header_count,
                trailer_count,
            } => write!(
                f,
                "seek index count {trailer_count} disagrees with header count {header_count}"
            ),
            Self::FrameOutOfRange { target, count } => {
                write!(
                    f,
                    "frame {target} out of range (only {count} frames indexed)"
                )
            }
            Self::NoKeyframeInIndex { target } => {
                write!(f, "no keyframe at or before frame {target} in index")
            }

            // ── Decoder ──
            Self::UnknownDeltaOpcode(b) => write!(f, "unknown delta opcode: 0x{b:02X}"),

            // ── GOP-atomic (O.9) ──
            Self::GopTruncatedLeadIn => {
                write!(f, "GOP keyframe lead-in truncated (clean EOF mid-read)")
            }
            Self::GopInnerByteRangeInvalid {
                keyframe_decompressed,
                gop_video_uncompressed,
            } => write!(
                f,
                "GOP inner byte range invalid: keyframe_decompressed={keyframe_decompressed} > gop_video_uncompressed={gop_video_uncompressed}"
            ),
            Self::GopDimensionsOutOfRange {
                gop_width,
                gop_height,
                max_width,
                max_height,
            } => write!(
                f,
                "GOP dimensions out of range: {gop_width}\u{00d7}{gop_height} (each must be \u{2265} 1 and \u{2264} {max_width}\u{00d7}{max_height})"
            ),
            Self::GopAudioPresentWithCodecNone {
                gop_audio_compressed,
                gop_audio_uncompressed,
            } => write!(
                f,
                "GOP declares audio (compressed={gop_audio_compressed} B, uncompressed={gop_audio_uncompressed} B) but the header's AudioCodec is None"
            ),
            Self::GopOpusPacketCountMismatch {
                gop_audio_samples,
                declared,
                expected,
            } => write!(
                f,
                "GOP Opus packet table declares {declared} packets but {gop_audio_samples} samples need {expected}"
            ),

            // ── Container evolution ──
            Self::UnknownContainerVariant(byte) => write!(
                f,
                "unknown ContainerBlock variant (flags byte 0x{byte:02X}); this file was written by a newer format version"
            ),

            // ── Metadata ──
            Self::BadMetadataMagic(b) => write!(
                f,
                "bad metadata magic: {b:02X?} (expected META)"
            ),
            Self::MetadataTruncated { size, file_size } => write!(
                f,
                "metadata truncated: claimed {size} bytes, file only {file_size}"
            ),
            Self::MetadataBadChunk { tag, reason } => {
                write!(f, "metadata chunk '{}' error: {reason}", String::from_utf8_lossy(tag))
            }

            // ── Chunk ──
            Self::ChunkCrcMismatch {
                name,
                expected,
                computed,
            } => {
                let n = String::from_utf8_lossy(name);
                write!(
                    f,
                    "chunk '{n}' CRC-32C mismatch (expected 0x{expected:08X}, computed 0x{computed:08X})"
                )
            }
        }
    }
}

impl std::error::Error for ZmbzError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ZmbzError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// `Display` should render a clean one-liner for every variant. This
    /// guard prevents dead variants from accumulating error-message drift.
    #[test]
    fn every_variant_has_a_meaningful_display() {
        let samples: Vec<ZmbzError> = vec![
            ZmbzError::Io(io::Error::other("boom")),
            ZmbzError::BadMagic(*b"XXXX"),
            ZmbzError::UnsupportedVersion(7),
            ZmbzError::InvalidFramerate { num: 0, den: 1 },
            ZmbzError::InvalidDimensions {
                width: 0,
                height: 200,
            },
            ZmbzError::InvalidAudioParams {
                channels: 2,
                sample_rate: 44100,
                bits: 16,
            },
            ZmbzError::UnknownPixelFormat(0x77),
            ZmbzError::UnknownCompressionType(0x99),
            ZmbzError::UnknownAudioCodec(0xAB),
            ZmbzError::UnknownDisplayAspectRatio(0x02),
            ZmbzError::EmptyFrame,
            ZmbzError::TruncatedFrame {
                expected: 100,
                got: 50,
            },
            ZmbzError::BlockSizeExceedsFile {
                declared: 200,
                remaining: 100,
            },
            ZmbzError::NoKeyframeYet,
            ZmbzError::FrameChecksumMismatch {
                frame_index: 3,
                expected: 1,
                got: 2,
            },
            ZmbzError::TruncatedDeltaOpcode,
            ZmbzError::NoFooterIndex,
            ZmbzError::BadFooterMagic(*b"BADM"),
            ZmbzError::FooterIndexTruncated {
                expected_bytes: 90,
                got_bytes: 18,
            },
            ZmbzError::FooterIndexOutOfBounds {
                offset: 100,
                index_start: 200,
            },
            ZmbzError::FooterIndexNotMonotonic {
                prev: 200,
                next: 100,
                frame: 5,
            },
            ZmbzError::FooterIndexWrongCount {
                header_count: 10,
                trailer_count: 9,
            },
            ZmbzError::FrameOutOfRange {
                target: 100,
                count: 50,
            },
            ZmbzError::NoKeyframeInIndex { target: 7 },
            ZmbzError::UnknownDeltaOpcode(0x04),
            ZmbzError::GopTruncatedLeadIn,
            ZmbzError::GopInnerByteRangeInvalid {
                keyframe_decompressed: 8000,
                gop_video_uncompressed: 1000,
            },
            ZmbzError::GopOpusPacketCountMismatch {
                gop_audio_samples: 4800,
                declared: 3,
                expected: 5,
            },
            ZmbzError::UnknownContainerVariant(0x08),
            // Metadata
            ZmbzError::BadMetadataMagic(*b"XXXX"),
            ZmbzError::MetadataTruncated {
                size: 100,
                file_size: 50,
            },
            ZmbzError::MetadataBadChunk {
                tag: *b"XXXX",
                reason: "payload too long".into(),
            },
            ZmbzError::ChunkCrcMismatch {
                name: *b"GOP\0",
                expected: 1,
                computed: 2,
            },
        ];
        for e in samples {
            let s = format!("{e}");
            assert!(!s.is_empty(), "Display produced empty string for {e:?}");
        }
    }

    #[test]
    fn io_error_carries_through_source_chain() {
        let inner = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let err: ZmbzError = inner.into();
        match err {
            ZmbzError::Io(e) => assert_eq!(e.kind(), io::ErrorKind::PermissionDenied),
            _ => unreachable!(),
        }
    }
}
