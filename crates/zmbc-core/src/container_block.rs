//! Polymorphic reader dispatch — currently only the GopBlock variant.
//!
//! One `.zmbc` v1 stream carries per-GOP [`GopBlock`] blocks — 28-byte
//! lead-in: `flags(1) + gop_video_(un)compressed(8) +
//! keyframe_decompressed(4) + frame_count(2) + gop_audio_(un)compressed(8)`)
//! followed by one zlib/zstd stream spanning the GOP's keyframe + K-1
//! deltas plus one continuous FLAC stream spanning the GOP's K audio slices.
//!
//! Each GOP block is wrapped in a `GOP\0` chunk with a 12-byte header
//! + CRC-32C.

use std::io::{Read, Seek, SeekFrom};

use crate::error::ZmbzError;
use crate::gop_block::{read_gop_block, GopBlock};

// ── ContainerBlock ────────────────────────────────────────────────────────

/// One wire block on disk — a per-GOP [`GopBlock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerBlock {
    /// O.9b per-GOP container block.
    Gop(GopBlock),
}

impl ContainerBlock {
    /// True if the block's container-layer keyframe bit is set.
    /// Always true for the `Gop` variant (every GOP opens with a keyframe).
    pub fn is_keyframe(&self) -> bool {
        match self {
            Self::Gop(b) => b.is_keyframe(),
        }
    }

    /// Total on-wire byte length of this block (lead-in + payloads).
    pub fn on_wire_len(&self) -> usize {
        match self {
            Self::Gop(b) => b.on_wire_len(),
        }
    }

    /// Returns the on-disk compressed video bytes.
    pub fn video_payload(&self) -> &[u8] {
        match self {
            Self::Gop(b) => &b.video.gop_video_payload,
        }
    }

    /// Returns the on-disk compressed audio bytes.
    pub fn audio_payload(&self) -> &[u8] {
        match self {
            Self::Gop(b) => &b.audio.gop_audio_payload,
        }
    }

    /// Number of video frames in this container unit (GOP's `frame_count`).
    pub fn frame_count(&self) -> u32 {
        match self {
            Self::Gop(b) => b.frame_count as u32,
        }
    }

    /// Returns the variant's container-layer flags byte.
    pub fn flags_byte(&self) -> u8 {
        match self {
            Self::Gop(b) => b.flags.as_byte(),
        }
    }
}

// ── read_container_block ──────────────────────────────────────────────────

/// Read one [`ContainerBlock`] from `source`.
///
/// Only handles the `GopBlock` path.
///
/// `block_index` is passed through to [`read_gop_block`] so CRC mismatches
/// can be reported against the right unit number.
///
/// `expect_per_gop_pixel_format` is forwarded to [`read_gop_block`] —
/// callers source it from the owning file's
/// `HeaderFlags::has_per_gop_pixel_format()`.
///
/// `expect_time_audio` is forwarded to [`read_gop_block`] — callers source
/// it from the owning file's `HeaderFlags::has_per_gop_time_audio_block()`.
///
/// `Read + Seek` is required for byte push-back (peek-based dispatch).
pub fn read_container_block<R: Read + Seek>(
    mut source: R,
    block_index: u64,
    expect_per_gop_pixel_format: bool,
    expect_time_audio: bool,
) -> Result<Option<ContainerBlock>, ZmbzError> {
    // Peek one byte to detect clean EOF.
    let mut peek = [0u8; 1];
    let n = source.read(&mut peek)?;
    if n == 0 {
        return Ok(None); // clean EOF.
    }
    // Push back so the chosen reader sees the byte at the start of its lead-in.
    source.seek(SeekFrom::Current(-1))?;

    // GOP block path.
    let gop = read_gop_block(
        source,
        block_index,
        expect_per_gop_pixel_format,
        expect_time_audio,
    )?;
    Ok(gop.map(ContainerBlock::Gop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gop_block::{GopAudioStream, GopVideoStream};
    use std::io::Cursor;

    fn write_gop_block_fixture() -> Vec<u8> {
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
    fn reads_o9b_gop_block_layout() {
        let buf = write_gop_block_fixture();
        let mut cursor = Cursor::new(&buf);
        let block = read_container_block(&mut cursor, 0, false, false)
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
        }
        let eof = read_container_block(&mut cursor, 1, false, false).unwrap();
        assert!(eof.is_none());
    }

    #[test]
    fn empty_stream_returns_none() {
        let mut cursor = Cursor::new(&[][..]);
        let result = read_container_block(&mut cursor, 0, false, false).unwrap();
        assert!(result.is_none());
    }
}
