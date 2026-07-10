//! [`FrameBlock`] — see [`SPEC.md`](../SPEC.md) §3.1.
//!
//! A `FrameBlock` is one timestamp-aligned (video ‖ audio) packet:
//!
//! | Size | Field           | Notes                                         |
//! |------|-----------------|-----------------------------------------------|
//! | 1    | Frame Flags     | u8 bit0 = keyframe                            |
//! | 4    | Video Block Size| u32 LE — bytes in compressed video payload    |
//! | 4    | Audio Block Size| u32 LE — bytes in compressed audio payload    |
//! | 4    | CRC-32C         | u32 LE over `video_payload ‖ audio_payload`   |
//! | N    | Video Payload   | Zlib/Zstd packet containing ZMBV chunk        |
//! | M    | Audio Payload   | FLAC audio stream slice for this frame tick   |
//!
//! The CRC domain is **only** `video_payload ‖ audio_payload` — the
//! lead-in bytes themselves are NOT covered. This matches the wire
//! layout documented in SPEC §3.1 and round-trips with ffmpeg's BMP
//! ZMBV reader.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use crc32c::crc32c_append;
use std::io::{Read, Write};

use crate::error::ZmbzError;

// ── FrameFlags ────────────────────────────────────────────────────────────

/// Container-layer per-frame flag byte (offset 0 of the lead-in).
///
/// Currently only bit 0 (`FRAME_FLAG_KEYFRAME`) is defined; the
/// `frame_count(>0)` bits are reserved for future use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameFlags(u8);

impl FrameFlags {
    /// Bit 0 — frame is a keyframe (full framebuffer snapshot).
    ///
    /// For [`crate::FrameBlock`]s, this is the only meaningful bit
    /// and every keyframe is its own block. For [`crate::GopBlock`]s,
    /// this bit is always set on the lead-in (each GOP opens with a
    /// keyframe).
    pub const FRAME_FLAG_KEYFRAME: u8 = 0x01;
    /// Bit 2 — block uses the O.9b GOP-atomic layout ([`crate::GopBlock`])
    /// rather than the pre-O.9 per-frame [`crate::FrameBlock`] layout.
    ///
    /// Used by [`crate::ContainerBlock`] dispatch on a peeked byte 0.
    /// Pre-O.9 writers never set this bit (their flags byte is in
    /// `{0x00, 0x01}`), so it's collision-free for forward evolution.
    ///
    /// **Bit-namespace split — intentional, do not "consolidate".**
    /// The same physical bit value (`0x04`) is also used inside the
    /// inner-ZMBV payload as [`crate::decode::SUB_FILTER_FLAG`]
    /// (PNG-Sub per-row filter flag on keyframe bodies), but the
    /// two flags live at **different byte offsets** in the wire
    /// stream and are interpreted by **different decoders**:
    ///
    /// | Flag | Layer | Byte offset of the flag byte |
    /// |------|-------|------------------------------|
    /// | `FRAME_FLAG_GOP_BLOCK (0x04)` | Container (lead-in) | byte 0 of the 13-byte FrameBlock / 27-byte GopBlock lead-in |
    /// | `SUB_FILTER_FLAG (0x04)`      | Inner-ZMBV body    | byte 0 of the inner per-frame payload (i.e. first decompressed byte after the container lead-in) |
    ///
    /// A future maintainer who tries to "consolidate" these into a
    /// single flag value by reading byte 0 of the whole stream as
    /// both flags simultaneously will create an instant collision
    /// the moment any inner-ZMBV keyframe sets `SUB_FILTER_FLAG`
    /// for planar byte-per-channel formats (RGB888 / XRGB8888) or
    /// for pal8 sub-filtered keyframes. The byte-offset split is
    /// structural — keep it.
    pub const FRAME_FLAG_GOP_BLOCK: u8 = 0x04;
    /// All flag bits undefined; the per-frame bit defaults to `false`.
    pub const EMPTY: Self = Self(0);
    /// Convenience constructor for a keyframe-flagged block.
    pub const KEYFRAME: Self = Self(Self::FRAME_FLAG_KEYFRAME);
    /// Keyframe + GOP-atomic block — the canonical flag byte for a
    /// [`crate::GopBlock`] (every GOP opens with a keyframe, and the
    /// block layout is per-GOP).
    pub const KEYFRAME_GOP: Self = Self(Self::FRAME_FLAG_KEYFRAME | Self::FRAME_FLAG_GOP_BLOCK);

    pub fn from_byte(b: u8) -> Self {
        Self(b)
    }
    pub const fn as_byte(self) -> u8 {
        self.0
    }

    /// True iff the keyframe bit is set.
    pub fn is_keyframe(&self) -> bool {
        (self.0 & Self::FRAME_FLAG_KEYFRAME) != 0
    }

    /// True iff the GOP-atomic block bit is set (O.9b [`crate::GopBlock`]
    /// layout). Pre-O.9 [`crate::FrameBlock`]s never set this.
    pub fn is_gop_block(&self) -> bool {
        (self.0 & Self::FRAME_FLAG_GOP_BLOCK) != 0
    }

    /// Returns `self` with the keyframe bit flipped to the requested state.
    pub fn with_keyframe(&self, on: bool) -> Self {
        if on {
            Self(self.0 | Self::FRAME_FLAG_KEYFRAME)
        } else {
            Self(self.0 & !Self::FRAME_FLAG_KEYFRAME)
        }
    }

    /// Returns `self` with the GOP-atomic block bit flipped to the
    /// requested state. Used to upgrade a [`crate::FrameBlock`]-shaped
    /// flags slice into a [`crate::GopBlock`] on construction.
    pub fn with_gop_block(&self, on: bool) -> Self {
        if on {
            Self(self.0 | Self::FRAME_FLAG_GOP_BLOCK)
        } else {
            Self(self.0 & !Self::FRAME_FLAG_GOP_BLOCK)
        }
    }
}

impl From<FrameFlags> for u8 {
    fn from(f: FrameFlags) -> Self {
        f.as_byte()
    }
}

// ── FrameBlock ────────────────────────────────────────────────────────────

/// One `(video, audio)` lockstep frame block.
///
/// **Retained for pre-O.9b file compatibility.**
/// New code should use [`crate::GopBlock`] (and the
/// [`crate::read_gop_block`] free function) instead. This struct is
/// retained for backwards compatibility with pre-O.9b files.
///
/// ⚠ Not marked `#[deprecated]` because the `deprecated` lint
/// cascades into the existing test suite (the project's CI runs with
/// `-D warnings`, so a `#[deprecated]` attribute would be treated
/// as a build error in `frame.rs`, `reader.rs`, `seekable.rs`'s
/// tests). The doc comment + the O.9 spec section in [`docs/FORMAT.md`]
/// carry the migration intent for the follow-on turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameBlock {
    /// Container-level flags (currently just bit 0 = keyframe).
    pub flags: FrameFlags,
    /// Compressed inner ZMBV chunk for this frame tick.
    pub video_payload: Vec<u8>,
    /// Compressed FLAC slice for this frame tick (empty for video-only).
    pub audio_payload: Vec<u8>,
}

impl FrameBlock {
    /// Read one frame block from `reader`.
    ///
    /// Returns `Ok(None)` when EOF is reached before the lead-in completes
    /// (i.e. zero bytes available at all — a clean end-of-stream signal).
    /// A block whose video or audio size is zero is still a valid (empty)
    /// payload and returns as `Some`.
    ///
    /// Verifies the per-block CRC-32C over `video_payload ‖ audio_payload`
    /// against the trailing 4-byte CRC field; mismatch surfaces as
    /// [`ZmbzError::FrameChecksumMismatch`]. Pass `frame_index = 0` if the
    /// caller doesn't track it — the value only appears in the error
    /// message.
    ///
    /// `max_payload_bytes` (0 = no cap) enforces §3.2 parser safety:
    /// video and audio sizes must each be ≤ this value, otherwise
    /// [`ZmbzError::BlockSizeExceedsFile`] is returned. Callers should set
    /// this to `width × height × bytes_per_pixel` (keyframe size) × 4
    /// (reasonable delta worst-case) to prevent a 4 GiB allocation from
    /// a malformed or hostile file.
    pub fn read(
        mut reader: impl Read,
        frame_index: u64,
        max_payload_bytes: usize,
    ) -> Result<Option<Self>, ZmbzError> {
        // 1. Frame flags byte. EOF on this byte = end of stream.
        let flags_byte = match reader.read_u8() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        // 2. Sizes.
        let video_size = reader.read_u32::<LittleEndian>()? as usize;
        let audio_size = reader.read_u32::<LittleEndian>()? as usize;
        let crc_expected = reader.read_u32::<LittleEndian>()?;

        // 3. §3.2 parser safety: reject sizes beyond the declared cap.
        if max_payload_bytes > 0 {
            if video_size > max_payload_bytes {
                return Err(ZmbzError::BlockSizeExceedsFile {
                    declared: video_size as u64,
                    remaining: max_payload_bytes as u64,
                });
            }
            if audio_size > max_payload_bytes {
                return Err(ZmbzError::BlockSizeExceedsFile {
                    declared: audio_size as u64,
                    remaining: max_payload_bytes as u64,
                });
            }
        }

        // 4. Payloads.
        let mut video_payload = vec![0u8; video_size];
        if video_size > 0 {
            reader.read_exact(&mut video_payload)?;
        }
        let mut audio_payload = vec![0u8; audio_size];
        if audio_size > 0 {
            reader.read_exact(&mut audio_payload)?;
        }

        // 5. CRC-32C over the two payloads. Per SPEC §3.1 the lead-in
        //    bytes are NOT included in the domain.
        let mut crc = 0u32;
        crc = crc32c_append(crc, &video_payload);
        crc = crc32c_append(crc, &audio_payload);
        if crc != crc_expected {
            return Err(ZmbzError::FrameChecksumMismatch {
                frame_index,
                expected: crc_expected,
                got: crc,
            });
        }

        Ok(Some(Self {
            flags: FrameFlags(flags_byte),
            video_payload,
            audio_payload,
        }))
    }

    /// Write one frame block to `writer` in canonical wire format
    /// (13-byte lead-in + payloads).
    ///
    /// The emitted CRC is computed over `video_payload ‖ audio_payload`
    /// — same domain used by [`Self::read`] for verification.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u32::<LittleEndian>(self.video_payload.len() as u32)?;
        writer.write_u32::<LittleEndian>(self.audio_payload.len() as u32)?;
        let mut crc = 0u32;
        crc = crc32c_append(crc, &self.video_payload);
        crc = crc32c_append(crc, &self.audio_payload);
        writer.write_u32::<LittleEndian>(crc)?;
        writer.write_all(&self.video_payload)?;
        writer.write_all(&self.audio_payload)?;
        Ok(())
    }

    /// True iff the block's container-layer keyframe bit is set. This is
    /// the bit readers and seek-indexers use to classify without
    /// decompressing the inner ZMBV payload.
    pub fn is_keyframe(&self) -> bool {
        self.flags.is_keyframe()
    }

    /// Total on-wire byte length of this block (lead-in + payloads).
    pub fn on_wire_len(&self) -> usize {
        1 + 4 + 4 + 4 + self.video_payload.len() + self.audio_payload.len()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_flags_default_is_not_keyframe() {
        let f = FrameFlags::EMPTY;
        assert!(!f.is_keyframe());
        assert_eq!(f.as_byte(), 0);
    }

    #[test]
    fn frame_flags_with_keyframe_works() {
        let f = FrameFlags::EMPTY.with_keyframe(true);
        assert!(f.is_keyframe());
        assert_eq!(f.as_byte(), FrameFlags::FRAME_FLAG_KEYFRAME);
        let f = f.with_keyframe(false);
        assert!(!f.is_keyframe());
        assert_eq!(f.as_byte(), 0);
    }

    #[test]
    fn frame_round_trip_with_video_payload() {
        let original = FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
            audio_payload: vec![0xCA, 0xFE],
        };
        let mut buf = Vec::new();
        original.write(&mut buf).unwrap();

        // 13 bytes lead-in + 4 video + 2 audio = 19 bytes
        assert_eq!(buf.len(), original.on_wire_len());
        assert_eq!(buf.len(), 19);

        let parsed = FrameBlock::read(Cursor::new(&buf), 0, 0).unwrap().unwrap();
        assert_eq!(parsed, original);
        assert!(parsed.is_keyframe());
    }

    #[test]
    fn empty_video_audio_round_trip() {
        let original = FrameBlock {
            flags: FrameFlags::EMPTY,
            video_payload: vec![],
            audio_payload: vec![],
        };
        let mut buf = Vec::new();
        original.write(&mut buf).unwrap();
        // Only the 13-byte lead-in when neither payload is present.
        assert_eq!(buf.len(), 13);
        let parsed = FrameBlock::read(Cursor::new(&buf), 0, 0).unwrap().unwrap();
        assert_eq!(parsed, original);
        assert!(!parsed.is_keyframe());
    }

    #[test]
    fn eof_returns_none() {
        let buf: Vec<u8> = vec![];
        let result = FrameBlock::read(Cursor::new(&buf), 0, 0).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn eof_mid_lead_in_returns_io_error() {
        // Flag byte present, no following sizes = UnexpectedEof.
        let buf = vec![0x01u8];
        // We map UnexpectedEof to ZmbzError::Io here because the lead-in
        // body is mid-read — the caller can't usefully act on partial
        // blocks; an error is appropriate.
        match FrameBlock::read(Cursor::new(&buf), 0, 0) {
            Err(ZmbzError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof),
            other => panic!("expected Io(UnexpectedEof), got {other:?}"),
        }
    }

    #[test]
    fn corrupted_payload_returns_checksum_mismatch() {
        let mut buf = Vec::new();
        FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![0x01, 0x02, 0x03, 0x04],
            audio_payload: vec![0xAB, 0xCD],
        }
        .write(&mut buf)
        .unwrap();
        // Flip a byte in the video payload.
        // The previous version of this test flipped the byte twice
        // (once at `on_wire_len()` of an EMPTY block — which is 13,
        // the lead-in size — and once again at `video_offset = 13`),
        // so the second XOR undid the first and the CRC matched.
        // Flip exactly once, at the start of the video payload.
        let video_offset = 13;
        buf[video_offset] ^= 0xFF;
        assert!(matches!(
            FrameBlock::read(Cursor::new(&buf), 7, 0),
            Err(ZmbzError::FrameChecksumMismatch { frame_index: 7, .. })
        ));
    }

    #[test]
    fn multiple_blocks_in_sequence() {
        let frames = vec![
            FrameBlock {
                flags: FrameFlags::KEYFRAME,
                video_payload: vec![1, 2, 3],
                audio_payload: vec![10],
            },
            FrameBlock {
                flags: FrameFlags::EMPTY,
                video_payload: vec![4, 5, 6, 7],
                audio_payload: vec![],
            },
            FrameBlock {
                flags: FrameFlags::KEYFRAME,
                video_payload: vec![],
                audio_payload: vec![20],
            },
        ];
        let mut buf = Vec::new();
        for f in &frames {
            f.write(&mut buf).unwrap();
        }
        let mut cursor = Cursor::new(&buf);
        let mut parsed = Vec::new();
        let mut idx = 0u64;
        while let Some(b) = FrameBlock::read(&mut cursor, idx, 0).unwrap() {
            parsed.push(b);
            idx += 1;
        }
        assert_eq!(frames, parsed);
    }

    #[test]
    fn on_wire_len_matches_actual_written_bytes() {
        // Regression: if the lead-in layout changes, on_wire_len must
        // change too — otherwise write() and on_wire_len() disagree.
        let f = FrameBlock {
            flags: FrameFlags::KEYFRAME,
            video_payload: vec![0u8; 1000],
            audio_payload: vec![0u8; 100],
        };
        let mut buf = Vec::new();
        f.write(&mut buf).unwrap();
        assert_eq!(buf.len(), f.on_wire_len());
    }
}
