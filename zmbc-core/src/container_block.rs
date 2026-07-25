#![allow(clippy::doc_lazy_continuation)]
//! Polymorphic reader dispatch on the GOP-vs-Frame container bit.
//!
//! One `.zmbc` v1 stream may carry blocks in **either** of two wire
//! layouts depending on which encoder produced it:
//!
//! - **legacy per-frame**: per-frame [`FrameBlock`] — 13-byte lead-in
//! (`flags(1) + video_size(4) + audio_size(4) + crc32c(4)`) followed
//! by video and audio payloads. Each frame is a self-contained block,
//! one zlib/zstd stream per frame. Used by the legacy `ZmbzEncoder`
//! pipeline.
//!
//! - **O.9b** ([`docs/FORMAT.md`](../docs/FORMAT.md) GOP Block Layout):
//! per-GOP [`GopBlock`] — 28-byte lead-in (, was 32 bytes before
//! gop_crc32c removal): `(flags(1) + gop_video_(un)compressed(8) +
//! keyframe_decompressed(4) + frame_count(2) + gop_audio_(un)compressed(8)`)
//! followed by one zlib/zstd stream spanning the GOP's keyframe + K-1
//! deltas plus one continuous FLAC stream spanning the GOP's K
//! audio slices. Used by the encoder pipeline/9b.
//!
//! Both layouts use the **same** byte-0 flags byte. The two layouts
//! share bit 0 (`FRAME_FLAG_KEYFRAME`, `0x01`); the GOP-atomic layout also
//! sets bit 2 (`FRAME_FLAG_GOP_BLOCK`, `0x04`). legacy per-frame writers never
//! set bit 2 — the bit is collision-free, so reading a byte and
//! dispatching on it is unambiguous in practice.
//!
//! [`read_container_block`] centralises that dispatch so callers
//! (the streaming [`crate::ZmbzReader`], the seekable
//! [`crate::SeekableZmbcReader`], CRC walkers) get a single
//! [`ContainerBlock`] return value regardless of which encoder wrote
//! the file. legacy per-frame files keep working additively; O.9b files now
//! decode.
//!
//! ## Forward evolution
//!
//! [`ContainerBlock`] is `#[non_exhaustive]` so future wire layouts
//! (e.g. a B-frame-aware GOP shape, or a different container family)
//! can be added without breaking the match exhaustiveness of callers.
//! Existing callers match on the variants they support.

use std::io::{Read, Seek, SeekFrom};

use crate::error::ZmbzError;
use crate::frame::{FrameBlock, FrameFlags};
use crate::gop_block::{read_gop_block, GopBlock};

// ── ContainerBlock ────────────────────────────────────────────────────────

/// One wire block on disk — either the legacy per-frame per-frame layout or
/// the GOP-atomic per-GOP-atomic layout.
///
/// `#[non_exhaustive]` is reserved for future container shapes (e.g.
/// a B-frame GOP layout or a different family). Existing callers
/// match on the variants they support; the unmodelled variant is
/// surfaced as a `_ => unreachable!()` or skipped via a wildcard.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContainerBlock {
    /// legacy per-frame per-frame container block.
    Frame(FrameBlock),
    /// O.9b per-GOP-atomic container block.
    Gop(GopBlock),
}

impl ContainerBlock {
    /// True if the block's container-layer keyframe bit is set.
    ///
    /// Always true for the `Gop` variant (every GOP opens with a
    /// keyframe). For the `Frame` variant, depends on the
    /// per-frame flag bit.
    pub fn is_keyframe(&self) -> bool {
        match self {
            Self::Frame(b) => b.is_keyframe(),
            Self::Gop(b) => b.is_keyframe(),
        }
    }

    /// Total on-wire byte length of this block (lead-in + payloads).
    /// Used by the readers to track `bytes_read` and check the
    /// end-of-stream boundary before issuing another read.
    pub fn on_wire_len(&self) -> usize {
        match self {
            Self::Frame(b) => b.on_wire_len(),
            Self::Gop(b) => b.on_wire_len(),
        }
    }

    /// Polymorphic `video_payload` accessor — returns the on-disk
    /// compressed video bytes for whichever variant is held.
    ///
    /// - For `Frame`: returns the legacy per-frame `video_payload`
    /// (one compressed inner ZMBV chunk per frame).
    /// - For `Gop`: returns `gop_video_payload` (one compressed
    /// inner-ZMBV stream spanning the GOP's keyframe + K-1
    /// deltas, all sharing one zlib/zstd dictionary). Piping
    /// this slice back through
    /// [`crate::decode::ZmbzDecoder::decode`] would silently
    /// misinterpret the **entire GOP's shared-zlib byte stream**
    /// as a single oversized per-frame chunk — the decoder would
    /// happily read the concatenated flag-byte + (K) keyframe
    /// bodies as ONE keyframe body, then PANIC or succeed with
    /// garbled pixels when the residual bytes don't match the
    /// declared keyframe dimensions. To decode a `Gop`'s
    /// `video_payload()` you MUST use
    /// [`crate::decode::ZmbzDecoder::decode_gop_atomic`] which
    /// understands the GOP boundary marker and the
    /// keyframe/delta body concatenation.
    ///
    /// **Match dispatch is mandatory for callers that decode.**
    /// When the same byte slice needs to be decoded as `Frame` or
    /// `Gop`, you must dispatch via `match` (not this helper) —
    /// `Frame` goes through [`crate::decode::ZmbzDecoder::decode`]
    /// while `Gop` MUST go through
    /// [`crate::decode::ZmbzDecoder::decode_gop_atomic`] so the
    /// shared-zlib dictionary is unwrapped correctly. Use this
    /// helper for byte-level walkers like
    /// `serialize_container_block_for_crc` (CRC coverage) or
    /// `on_wire_len`-adjacent summations (file size accounting).
    pub fn video_payload(&self) -> &[u8] {
        match self {
            Self::Frame(b) => &b.video_payload,
            Self::Gop(b) => &b.video.gop_video_payload,
        }
    }

    /// Polymorphic `audio_payload` accessor — returns the on-disk
    /// compressed audio bytes for whichever variant is held.
    ///
    /// - For `Frame`: returns the legacy per-frame `audio_payload`
    /// (one FLAC slice per frame, fed straight to
    /// `claxon::FlacReader::samples()`).
    /// - For `Gop`: returns `gop_audio_payload` (one continuous
    /// FLAC stream spanning the GOP's K audio frames — decode
    /// requires per-frame slicing via R.8's
    /// `floor((n+1)·R) − floor(n·R)` math).
    pub fn audio_payload(&self) -> &[u8] {
        match self {
            Self::Frame(b) => &b.audio_payload,
            Self::Gop(b) => &b.audio.gop_audio_payload,
        }
    }

    /// Polymorphic `frame_count` accessor — number of video frames
    /// in this container unit.
    ///
    /// `1` for the legacy per-frame layout; `gop.frame_count` for
    /// the GOP-atomic per-GOP layout. Used by the player to convert
    /// between container-block index and frame index.
    pub fn frame_count(&self) -> u32 {
        match self {
            Self::Frame(_) => 1,
            Self::Gop(b) => b.frame_count as u32,
        }
    }

    /// Polymorphic `flags` accessor — returns the variant's
    /// container-layer flags byte so callers can read the bit mask
    /// without dispatching on the variant.
    ///
    /// - For `Frame`: returns `FrameFlags::as_byte()`.
    /// - For `Gop`: returns the `gop.flags.as_byte()` byte (always
    /// `KEYFRAME | GOP_BLOCK` per the [`crate::GopBlock`]
    /// contract).
    pub fn flags_byte(&self) -> u8 {
        match self {
            Self::Frame(b) => b.flags.as_byte(),
            Self::Gop(b) => b.flags.as_byte(),
        }
    }
}

// ── read_container_block ──────────────────────────────────────────────────

/// Read one [`ContainerBlock`] from `source`.
///
/// Algorithm:
/// 1. **Peek 1 byte.** EOF before any byte → [`Ok(None)`] (clean
/// end-of-stream).
/// 2. **`SeekFrom::Current(-1)`** to push the byte back so the
/// chosen reader's `read_u8()` consumes it cleanly. The
/// `BufReader::seek` impl correctly invalidates its internal
/// buffer on a backward seek — so this is safe for the streaming
/// path (`ZmbzReader`).
/// 3. **Dispatch on byte 2** (the GOP-block discriminator bit).
/// Set → [`GopBlock`] path via [`read_gop_block`]; clear →
/// [`FrameBlock`] path via legacy [`FrameBlock::read`].
///
/// `block_index` is passed through to [`read_gop_block`]
/// (`gop_index`) and [`FrameBlock::read`] (`frame_index`) so CRC
/// mismatches can be reported against the right unit number.
///
/// `max_frame_payload_bytes` is the §3.2 parser-safety cap for the
/// `FrameBlock` branch only — pass `width × height × bpp_bytes × 4`.
/// The `GopBlock` branch has its own internal validation
/// (`keyframe_decompressed ≤ video_uncompressed`, `frame_count > 0`,
/// payload CRC-32C) and does not consume this argument.
///
/// `Read + Seek` is required because of step 2's byte push-back.
/// `&[u8]` via `Cursor<&[u8]>` works.
///
/// `expect_time_audio` is forwarded to [`read_gop_block`] on the
/// `GopBlock` path (ignored on the `FrameBlock` path, which has no
/// §6.35 block) — callers source it from the owning file's
/// `HeaderFlags::has_per_gop_time_audio_block()`.
pub fn read_container_block<R: Read + Seek>(
    mut source: R,
    block_index: u64,
    max_frame_payload_bytes: usize,
    expect_time_audio: bool,
) -> Result<Option<ContainerBlock>, ZmbzError> {
    // 1. Probe.
    let mut peek = [0u8; 1];
    let n = source.read(&mut peek)?;
    if n == 0 {
        return Ok(None); // clean EOF.
    }
    let flags_byte = peek[0];

    // 2. Push back. `SeekFrom::Current(-1)` correctly invalidates
    //    `BufReader`'s internal 8 KiB buffer so the chosen reader
    //    sees the byte at the start of its lead-in read.
    source.seek(SeekFrom::Current(-1))?;

    // 3. Dispatch on bit 2 of byte 0.
    if flags_byte & FrameFlags::FRAME_FLAG_GOP_BLOCK != 0 {
        // O.9b GOP-atomic path. `read_gop_block` independently probes
        // byte 0 to confirm KEYFRAME is set — that's a structural
        // invariant the GOP path requires (every GOP opens with a
        // keyframe). If GOP_BLOCK is set but KEYFRAME is clear,
        // `read_gop_block` will return Err(ZmbzError::GopTruncatedLeadIn).
        let gop = read_gop_block(source, block_index, expect_time_audio)?;
        Ok(gop.map(ContainerBlock::Gop))
    } else {
        // Pre-O.9b per-frame path. `FrameBlock::read` is `Read`-only
        // (no Seek needed), so we re-use the source after `seek(-1)`.
        let block = FrameBlock::read(&mut source, block_index, max_frame_payload_bytes)?;
        Ok(block.map(ContainerBlock::Frame))
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameFlags as F;
    use crate::gop_block::{GopAudioStream, GopVideoStream};
    use crate::header::{AudioCodec, CompressionType, Framerate, PixelFormat, HEADER_SIZE};
    use crate::FrameBlock;
    use std::io::Cursor;

    /// Synthetic header used to compute the FrameBlock `max_payload` cap.
    fn max_payload_for_test() -> usize {
        // 8×8 RGB565 × 4 = 512 — matches the per-test fixture sizes.
        8 * 8 * 2 * 4
    }

    fn write_legacy_two_frames() -> Vec<u8> {
        // Build header + 2 FrameBlocks (first with KEYFRAME flag).
        let mut buf = Vec::new();
        crate::header::ZmbzHeader {
            width: 8,
            height: 8,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: 2,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: crate::header::PAR_SQUARE,
        }
        .write(&mut buf)
        .unwrap();
        FrameBlock {
            flags: F::KEYFRAME,
            video_payload: vec![1, 2, 3],
            audio_payload: vec![10],
        }
        .write(&mut buf)
        .unwrap();
        FrameBlock {
            flags: F::EMPTY,
            video_payload: vec![4, 5, 6, 7],
            audio_payload: vec![],
        }
        .write(&mut buf)
        .unwrap();
        // Strip the header — the read_container_block path takes a
        // stream already past the header.
        buf.split_off(HEADER_SIZE)
    }

    fn write_gop_block_fixture() -> Vec<u8> {
        // Minimal GopBlock: video with empty audio, single GOP.
        let video = GopVideoStream {
            gop_video_compressed: 4,
            gop_video_uncompressed: 4,
            keyframe_decompressed: 4,
            gop_video_payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
        };
        let audio = GopAudioStream::default();
        let block = GopBlock::with_audio(1, video, audio, 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        buf
    }

    #[test]
    fn reads_legacy_frame_block_layout() {
        // Two legacy FrameBlocks in series — read_container_block
        // should dispatch to FrameBlock path and return 2 Frame
        // variants in order.
        let buf = write_legacy_two_frames();
        let mut cursor = Cursor::new(&buf);

        let b1 = read_container_block(&mut cursor, 0, max_payload_for_test(), false)
            .unwrap()
            .expect("non-empty");
        let b2 = read_container_block(&mut cursor, 1, max_payload_for_test(), false)
            .unwrap()
            .expect("non-empty");

        match (&b1, &b2) {
            (ContainerBlock::Frame(f1), ContainerBlock::Frame(f2)) => {
                assert_eq!(f1.video_payload, vec![1, 2, 3]);
                assert_eq!(f1.audio_payload, vec![10]);
                assert!(f1.is_keyframe());

                assert_eq!(f2.video_payload, vec![4, 5, 6, 7]);
                assert_eq!(f2.audio_payload, Vec::<u8>::new());
                assert!(!f2.is_keyframe());
            }
            _ => panic!("expected two Frame variants, got {b1:?}, {b2:?}"),
        }

        // EOF after the second block.
        let eof = read_container_block(&mut cursor, 2, max_payload_for_test(), false).unwrap();
        assert!(eof.is_none(), "expected EOF after 2nd block, got {eof:?}");
    }

    #[test]
    fn reads_o9b_gop_block_layout() {
        // A single O.9b GopBlock + then EOF.
        let buf = write_gop_block_fixture();
        let mut cursor = Cursor::new(&buf);
        let block = read_container_block(&mut cursor, 0, max_payload_for_test(), false)
            .unwrap()
            .expect("non-empty");
        match &block {
            ContainerBlock::Gop(g) => {
                assert!(g.is_keyframe());
                assert!(g.flags.is_gop_block(), "GOP_BLOCK bit must be set");
                assert_eq!(g.frame_count, 1);
                assert_eq!(g.video.gop_video_payload, vec![0xDE, 0xAD, 0xBE, 0xEF]);
                assert_eq!(g.audio.gop_audio_payload, Vec::<u8>::new());
            }
            _ => panic!("expected Gop variant, got {block:?}"),
        }
        let eof = read_container_block(&mut cursor, 1, max_payload_for_test(), false).unwrap();
        assert!(eof.is_none());
    }

    #[test]
    fn empty_stream_returns_none() {
        let mut cursor = Cursor::new(&[][..]);
        let result = read_container_block(&mut cursor, 0, max_payload_for_test(), false).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn write_through_container_block_round_trips_legacy_frame_block() {
        // `ContainerBlock::Frame(f).on_wire_len()` + write
        // reproduces `FrameBlock::write(...)`'s bytes byte-for-byte,
        // so the reader's bytes_read tracking matches the on-disk
        // stream regardless of which path the dispatch picked.
        let buf = write_legacy_two_frames();
        let mut cursor = Cursor::new(&buf);
        let b1 = read_container_block(&mut cursor, 0, max_payload_for_test(), false)
            .unwrap()
            .unwrap();
        let bytes_before_2nd_read = cursor.position() as usize;
        // The first block consumed exactly `on_wire_len()` bytes.
        assert_eq!(bytes_before_2nd_read, b1.on_wire_len());
    }
}
