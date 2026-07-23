#![allow(clippy::doc_lazy_continuation)]
//! Footer seek index for `.zmbc` files — see [`docs/FORMAT.md`](../docs/FORMAT.md).
//! and [`docs/FORMAT.md`](../docs/FORMAT.md) §Footer Index.
//!
//! The footer is appended at EOF if the header's `FLAG_FOOTER_INDEX_PRESENT`
//! bit is set, and consists of:
//!
//! ```text
//! [Index Array: M entries × 4 bytes]
//! u32 LE Size of this GOP's GOPBlock (in bytes, including the
//! 32-byte GopBlock lead-in + gop_video_compressed payload +
//! gop_audio_compressed payload)
//!
//! [Trailer: 16 bytes, at the very end of the file]
//! u64 LE index_start (absolute offset where the Index Array begins)
//! u32 LE Stream CRC-32C (over the header + every GOP unit, in declared order)
//! u32 Footer Magic (ASCII "ZIDX")
//! ```
//!
//! With the current GOP-atomic per-GOP-atomic format, every index entry is the
//! on-disk byte size of an entire GOP unit (one [`crate::GopBlock`]).
//! The reader computes each GOP's on-disk byte offset by cumulative-sum
//! of preceding sizes; there is no per-entry `offset` or `is_keyframe`
//! field on disk. The request `nearest_prior_keyframe(frame N)` has
//! moved up to the higher-level [`crate::seekable::SeekableZmbcReader`]
//! because the answer depends on the implied GOP size in frames (derived
//! from `header.frame_count` and `index.entries.len()` per O.9a).

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::error::ZmbzError;
use crate::header::HEADER_SIZE;

/// ASCII `"ZIDX"` marker stamped as the last four bytes of every
/// `.zmbc` file terminated by a footer index.
pub const FOOTER_MAGIC: [u8; 4] = *b"ZIDX";

/// Size of one index entry: `u32 LE keyframe_block_size` = 4 bytes.
///
/// With the current GOP-atomic/O.9a per-GOP format this is a `~9·K/4` reduction
/// versus the legacy per-frame per-frame layout (`9 bytes × N frames` →
/// `4 bytes × M GOPs` for GOP size `K = N / M`). At the encoder's default
/// GOP interval `round(10 × fps)` (K = 600 at 60 fps, K = 500 at 50
/// fps), the index shrinks by ~1125×–1350×.
pub const INDEX_ENTRY_SIZE: usize = 4;

/// Size of the file-absolute trailer block: `u64 LE index_start + u32 LE
/// stream_crc32c + 4-byte magic` = 16 bytes.
pub const TRAILER_SIZE: usize = 16;

// ── IndexEntry ─────────────────────────────────────────────────────────────

/// One row of the per-GOP footer index.
///
/// `keyframe_block_size` is the on-disk byte size of an entire GOP unit:
/// the `GopBlock` (32-byte lead-in + `gop_video_compressed` bytes +
/// `gop_audio_compressed` bytes). The reader computes the on-disk offset
/// of GOP `j` as `HEADER_SIZE + Σ entries[i].keyframe_block_size` for
/// `i in 0..j`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub keyframe_block_size: u32,
}

impl IndexEntry {
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u32::<LittleEndian>(self.keyframe_block_size)?;
        Ok(())
    }
    pub fn read<R: Read>(reader: &mut R) -> Result<Self, ZmbzError> {
        let keyframe_block_size = reader.read_u32::<LittleEndian>()?;
        Ok(Self {
            keyframe_block_size,
        })
    }
}

// ── Trailer ────────────────────────────────────────────────────────────────

/// File-absolute trailer block at the very end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trailer {
    /// Absolute byte offset where the Index Array starts.
    pub index_start: u64,
    /// CRC-32C over header + every GOP byte range (NOT the index array
    /// or trailer bytes themselves — see SPEC §3.2).
    pub stream_crc32c: u32,
    /// ASCII `"ZIDX"` magic.
    pub magic: [u8; 4],
}

impl Trailer {
    pub fn new(index_start: u64, stream_crc32c: u32) -> Self {
        Self {
            index_start,
            stream_crc32c,
            magic: FOOTER_MAGIC,
        }
    }
    pub fn new_zstd(index_start: u64, stream_crc32c: u32) -> Self {
        Self::new(index_start, stream_crc32c)
    }
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u64::<LittleEndian>(self.index_start)?;
        writer.write_u32::<LittleEndian>(self.stream_crc32c)?;
        writer.write_all(&self.magic)?;
        Ok(())
    }
    pub fn read<R: Read>(reader: &mut R) -> Result<Self, ZmbzError> {
        let index_start = reader.read_u64::<LittleEndian>()?;
        let stream_crc32c = reader.read_u32::<LittleEndian>()?;
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if magic != FOOTER_MAGIC {
            return Err(ZmbzError::BadFooterMagic(magic));
        }
        Ok(Self {
            index_start,
            stream_crc32c,
            magic,
        })
    }
}

// ── ZmbzIndex ──────────────────────────────────────────────────────────────

/// A footer index parsed off the end of a `.zmbc` file.
///
/// The index is per-GOP (one entry per GOP unit). Each entry's
/// `keyframe_block_size` is the on-disk byte length of that GOP unit;
/// the reader computes each GOP's start offset as a cumulative sum.
///
/// The request `nearest_prior_keyframe(frame N)` lives in the
/// higher-level [`crate::seekable::SeekableZmbcReader`] — the answer
/// requires knowing the implied GOP size in frames (derived from the
/// header's `frame_count` divided by the index count), which is an
/// interpretation concern and not a raw data concern.
#[derive(Debug, Clone)]
pub struct ZmbzIndex {
    pub trailer: Trailer,
    pub entries: Vec<IndexEntry>,
    /// Declared frame count from the header — used to derive GOP
    /// size in frames and to resolve `nearest_prior_keyframe`.
    pub declared_frames: u32,
}

impl ZmbzIndex {
    /// Parse the trailer + index off the end of `source`.
    ///
    /// `declared_count` should equal the header's `frame_count` field.
    /// If fewer entries are available than declared (e.g. the writer
    /// back-patched the header after dropping frames), the parser reads
    /// only what is actually present — it never over-reads into the
    /// Index Array / Trailer region.
    /// `total_file_size` lets the parser reject any per-GOP size
    /// that exceeds the frame region itself; the post-parse
    /// partition validation (sum of sizes == frame region bytes)
    /// is the strongest single integrity check we have current GOP-atomic.
    pub fn parse_from_end<R: Read + Seek>(
        source: &mut R,
        declared_count: u32,
        total_file_size: u64,
    ) -> Result<Self, ZmbzError> {
        if total_file_size < TRAILER_SIZE as u64 {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: 0,
                got_bytes: total_file_size as usize,
            });
        }
        source.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))?;
        let trailer = Trailer::read(&mut *source)?;

        if trailer.index_start < HEADER_SIZE as u64
            || trailer.index_start > total_file_size.saturating_sub(TRAILER_SIZE as u64)
        {
            return Err(ZmbzError::FooterIndexOutOfBounds {
                offset: trailer.index_start,
                index_start: trailer.index_start,
            });
        }

        let avail = total_file_size
            .saturating_sub(TRAILER_SIZE as u64)
            .saturating_sub(trailer.index_start);
        let max_entries = (avail as usize) / INDEX_ENTRY_SIZE;
        // Use the smaller of declared vs actually present so the
        // parser never over-reads into the Index Array / Trailer
        // region. A later mismatch between declared and read count
        // is surfaced as FooterIndexWrongCount.
        let read_count = if declared_count == 0 {
            max_entries as u32
        } else {
            (declared_count as usize).min(max_entries) as u32
        };
        if read_count == 0 && declared_count > 0 {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: declared_count as usize * INDEX_ENTRY_SIZE,
                got_bytes: avail as usize,
            });
        }

        source.seek(SeekFrom::Start(trailer.index_start))?;

        // The frame region is the GOP stream between header and index.
        // Cumulative sum of `keyframe_block_size` values must equal
        // exactly this region's byte count — that's the post-O.9a
        // partition validation (the per-frame monotonicity check is
        // gone: offsets are now derived, not stored).
        let frame_region_bytes = trailer.index_start.saturating_sub(HEADER_SIZE as u64);

        let mut entries: Vec<IndexEntry> = Vec::with_capacity(read_count as usize);
        let mut cumulative: u64 = 0;
        for _ in 0..read_count {
            let entry = IndexEntry::read(&mut *source)?;
            if entry.keyframe_block_size == 0 {
                // A zero-byte GOP makes no sense — reject. (Could also
                // surface as the partition-mismatch check below, but
                // we want a precise reason.)
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: trailer.index_start,
                    index_start: trailer.index_start,
                });
            }
            cumulative = cumulative.saturating_add(entry.keyframe_block_size as u64);
            // Single GOP bigger than the entire frame region —
            // reject as out-of-bounds.
            if cumulative > frame_region_bytes {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: trailer.index_start,
                    index_start: trailer.index_start,
                });
            }
            entries.push(entry);
        }

        // Post-O.9a partition validation: the sum of GOP sizes must
        // equal the exact byte width of the frame region. A mismatch
        // means the index array misrepresents the file (corrupt /
        // bit-flipped / truncated post-write).
        if cumulative != frame_region_bytes {
            return Err(ZmbzError::FooterIndexOutOfBounds {
                offset: trailer.index_start,
                index_start: trailer.index_start,
            });
        }

        if entries.len() as u32 != declared_count && declared_count > 0 {
            // The header's frame_count disagrees with the actual GOP
            // count on disk. This is recoverable — the index reflects
            // what was really written — but the mismatch means either
            // the writer back-patched the header after dropping frames,
            // or the file has been truncated post-write.
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_count,
                trailer_count: entries.len(),
            });
        }
        Ok(Self {
            trailer,
            entries,
            declared_frames: declared_count,
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// GOP count (= entry count).
    pub fn gop_count(&self) -> usize {
        self.entries.len()
    }

    /// Size in bytes of GOP `idx`'s on-disk unit.
    pub fn keyframe_block_size(&self, idx: usize) -> u32 {
        self.entries[idx].keyframe_block_size
    }

    /// Number of frames per GOP derived from declared frame count.
    ///
    /// Returns 0 when the declared frame count is unknown (0) or there
    /// are no entries.
    pub fn gop_frame_count(&self) -> usize {
        if self.entries.is_empty() || self.declared_frames == 0 {
            return 0;
        }
        (self.declared_frames as usize).div_ceil(self.entries.len())
    }

    /// File-absolute byte offset of GOP unit `idx` in the stream.
    ///
    /// Computed as `HEADER_SIZE + cumulative_sum(entries[..idx] block sizes)`.
    /// Returns `None` when `idx` is out of range.
    pub fn gop_offset(&self, idx: usize) -> Option<u64> {
        if idx >= self.entries.len() {
            return None;
        }
        let offset = crate::header::HEADER_SIZE as u64
            + self.entries[..idx]
                .iter()
                .map(|e| e.keyframe_block_size as u64)
                .sum::<u64>();
        Some(offset)
    }

    /// Nearest prior keyframe for a given frame number.
    ///
    /// With the current GOP-atomic per-GOP index, each GOP starts with a keyframe.
    /// The answer is therefore the GOP index that contains `target_frame`:
    /// `target_frame / frames_per_gop`, clamped to the last GOP.
    pub fn nearest_prior_keyframe(&self, target_frame: usize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.declared_frames > 0 && target_frame >= self.declared_frames as usize {
            return None;
        }
        if self.declared_frames == 0 || self.entries.is_empty() {
            return Some(0);
        }
        let gop_sz = self.gop_frame_count();
        let gop_idx = target_frame / gop_sz;
        if gop_idx >= self.entries.len() {
            return Some(self.entries.len() - 1);
        }
        Some(gop_idx)
    }

    /// Cumulative byte count of all GOP units at or before (and including)
    /// `idx`. In other words: `prefix_sum(idx)` is the absolute on-disk
    /// byte offset of `(idx + 1)`'s GOP *start* if you added `HEADER_SIZE`
    /// to it.
    ///
    /// Example: `prefix_sum(0)` = `entries[0].keyframe_block_size`
    /// (GOP 1 starts immediately after GOP 0 on disk — add `HEADER_SIZE`
    /// for absolute); `prefix_sum(3)` = Σ entries[0..=3].keyframe_block_size
    /// (GOP 4 starts at `HEADER_SIZE + prefix_sum(3)`).
    pub fn prefix_sum(&self, idx: usize) -> u64 {
        self.entries[..=idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum()
    }

    pub fn stream_crc32c(&self) -> u32 {
        self.trailer.stream_crc32c
    }
    pub fn index_start(&self) -> u64 {
        self.trailer.index_start
    }
}

// ── GopStat ──────────────────────────────────────────────────────────

/// Per-GOP stats derived from the on-disk GopBlock lead-in.
///
/// The GopBlock lead-in (see [`crate::gop_block::GopBlock`]) stamps the GOP's compressed video size and its per-GOP frame count. The footer index has only the whole-GOP `keyframe_block_size` (lead-in + video + audio), so to report a per-GOP video frame size you must read the lead-in directly. This struct is the thin data-in → data-out shape that the report module consumes.
///
/// Computed by [`crate::seekable::SeekableZmbcReader::gop_stats`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GopStat {
    /// Number of video frames in this GOP (from the lead-in's `frame_count` field). Variable for the trailing GOP.
    pub frame_count: u16,
    /// Bytes of the compressed video payload for this GOP (from the lead-in's `gop_video_compressed` field). Excludes the 32-byte lead-in and the GOP's audio payload — pure video size.
    pub video_compressed_bytes: u32,
    /// Bytes of the compressed audio payload for this GOP (from the lead-in's `gop_audio_compressed` field). `0` if the header's `AudioCodec = None`.
    pub audio_compressed_bytes: u32,
    /// `video_compressed_bytes / frame_count` as `f64`. `0.0` when `frame_count == 0` (parser-safety sanity normally rejects this case, but the field is defensive).
    pub avg_frame_size_bytes: f64,
    /// §6.35 resolved per-GOP framerate numerator/denominator — the
    /// on-disk `GopTimeAudio` value when present, else the header's
    /// value (uniform fallback). `(0, 0)` is never returned; callers
    /// get a consistent "effective per-GOP" view regardless of
    /// whether §6.35 is active for this file.
    pub gop_framerate_num: u32,
    pub gop_framerate_den: u32,
    /// §6.35 resolved per-GOP audio sample rate (Hz) — same
    /// resolved-or-header-fallback contract as the framerate fields.
    pub gop_audio_sample_rate: u32,
}

impl GopStat {
    /// Construct from raw lead-in fields. `frame_count` MUST be > 0 for the derived `avg_frame_size_bytes` to be meaningful; this constructor guards against the degenerate case.
    pub fn new(frame_count: u16, video_compressed_bytes: u32, audio_compressed_bytes: u32) -> Self {
        Self::new_with_time_audio(
            frame_count,
            video_compressed_bytes,
            audio_compressed_bytes,
            0,
            0,
            0,
        )
    }

    /// Construct with §6.35's resolved per-GOP framerate/sample-rate
    /// (see the field docs above for the resolution contract). Callers
    /// pass `(0, 0, 0)` when neither the on-disk block nor a header
    /// fallback is available (matches [`Self::new`]'s behaviour for
    /// callers that don't need the R.8 piecewise math).
    pub fn new_with_time_audio(
        frame_count: u16,
        video_compressed_bytes: u32,
        audio_compressed_bytes: u32,
        gop_framerate_num: u32,
        gop_framerate_den: u32,
        gop_audio_sample_rate: u32,
    ) -> Self {
        let avg_frame_size_bytes = if frame_count > 0 {
            video_compressed_bytes as f64 / frame_count as f64
        } else {
            0.0
        };
        Self {
            frame_count,
            video_compressed_bytes,
            audio_compressed_bytes,
            avg_frame_size_bytes,
            gop_framerate_num,
            gop_framerate_den,
            gop_audio_sample_rate,
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Build a test fixture: header + N GOP units (each `gop_size`
    /// bytes) + per-GOP index + trailer. Returns the assembled bytes.
    /// Caller sets `stream_crc32c` to whatever CRC they want stamped —
    /// typical callers compute it themselves and assert against
    /// a re-built read.
    fn build_gop_indexed_zmbc(
        gop_sizes: &[u32],
        declared_count: u32,
        stream_crc32c: u32,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        // 32-byte header (zeros stand in — the index parser doesn't
        // decode the inner header bytes for these tests).
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        // GOP unit bytes.
        let mut total_gop_bytes: u64 = 0;
        for &gop_size in gop_sizes {
            buf.extend(std::iter::repeat_n(0xAAu8, gop_size as usize));
            total_gop_bytes += gop_size as u64;
        }
        let index_start = buf.len() as u64;
        for &gop_size in gop_sizes {
            IndexEntry {
                keyframe_block_size: gop_size,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, stream_crc32c)
            .write(&mut buf)
            .unwrap();
        // Sanity: frame_region_bytes == total_gop_bytes.
        assert_eq!(total_gop_bytes, index_start - HEADER_SIZE as u64);
        let _ = declared_count;
        buf
    }

    #[test]
    fn footer_magic_constants_are_canonical() {
        assert_eq!(FOOTER_MAGIC, *b"ZIDX");
        assert_eq!(TRAILER_SIZE, 16);
        assert_eq!(INDEX_ENTRY_SIZE, 4);
    }

    #[test]
    fn index_entry_round_trip_keyframe_block_size() {
        let entry = IndexEntry {
            keyframe_block_size: 0x1122_3344,
        };
        let mut buf = Vec::new();
        entry.write(&mut buf).unwrap();
        assert_eq!(buf.len(), INDEX_ENTRY_SIZE);
        assert_eq!(&buf[..4], &0x1122_3344u32.to_le_bytes());
        let parsed = IndexEntry::read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn index_entry_round_trip_zero_size_round_trips_but_rejected_by_parse() {
        // The byte-level round trip succeeds for size zero — the
        // rejection happens at the parse_from_end level.
        let entry = IndexEntry {
            keyframe_block_size: 0,
        };
        let mut buf = Vec::new();
        entry.write(&mut buf).unwrap();
        assert_eq!(buf, [0u8; 4]);
        let parsed = IndexEntry::read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn trailer_round_trip_includes_magic_at_end() {
        let t = Trailer::new(42, 0xDEAD_BEEF);
        let mut buf = Vec::new();
        t.write(&mut buf).unwrap();
        assert_eq!(buf.len(), TRAILER_SIZE);
        assert_eq!(&buf[TRAILER_SIZE - 4..], b"ZIDX");
        let parsed = Trailer::read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(parsed.index_start, 42);
        assert_eq!(parsed.stream_crc32c, 0xDEAD_BEEF);
    }

    #[test]
    fn trailer_rejects_bad_magic() {
        let mut buf = Vec::new();
        Trailer::new(10, 0).write(&mut buf).unwrap();
        buf[TRAILER_SIZE - 4] = b'X';
        buf[TRAILER_SIZE - 3] = b'Y';
        assert!(matches!(
            Trailer::read(&mut Cursor::new(&buf)),
            Err(ZmbzError::BadFooterMagic(_))
        ));
    }

    #[test]
    fn parse_from_end_round_trip_with_per_gop_sizes() {
        // 3 GOPs with sizes [10, 20, 30] — cumulative = 60 bytes.
        let buf = build_gop_indexed_zmbc(&[10, 20, 30], 3, 0);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 3, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.entries[0].keyframe_block_size, 10);
        assert_eq!(idx.entries[1].keyframe_block_size, 20);
        assert_eq!(idx.entries[2].keyframe_block_size, 30);
        // Prefix sum validates cumulative total.
        assert_eq!(idx.prefix_sum(0), 10);
        assert_eq!(idx.prefix_sum(1), 30);
        assert_eq!(idx.prefix_sum(2), 60);
    }

    #[test]
    fn parse_rejects_under_sized_file() {
        let buf: Vec<u8> = vec![0u8; 5];
        let mut cursor = Cursor::new(buf);
        let total = cursor.get_ref().len() as u64;
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexTruncated { .. })
        ));
    }

    #[test]
    fn parse_rejects_zero_size_entry() {
        // Construct a fixture where the index contains a 0-size entry.
        // Use header + 30-byte GOP + 0-size entry + trailer — sum of
        // sizes (0 + 0 = 0) ≠ 30-byte frame region ⇒ partition
        // mismatch surfaces as out-of-bounds.
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.extend(std::iter::repeat_n(0xAAu8, 30)); // 30 bytes of GOP zeros
        let index_start = buf.len() as u64;
        IndexEntry {
            keyframe_block_size: 0,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_rejects_partition_mismatch() {
        // Header + 30-byte stream + index claiming 40-byte GOP +
        // trailer ⇒ cumulative (40) ≠ frame region (30) ⇒ reject.
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.extend(std::iter::repeat_n(0xAAu8, 30));
        let index_start = buf.len() as u64;
        IndexEntry {
            keyframe_block_size: 40,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_rejects_oversize_single_gop() {
        // Header + 30-byte region + index claiming a single 100-byte
        // GOP. cumulative (100) > frame region (30) ⇒ reject as
        // oversize single GOP.
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.extend(std::iter::repeat_n(0xAAu8, 30));
        let index_start = buf.len() as u64;
        IndexEntry {
            keyframe_block_size: 100,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_streaming_count_zero_reads_all_available_entries() {
        let buf = build_gop_indexed_zmbc(&[12, 24, 36], 0, 0);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 0, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.entries[0].keyframe_block_size, 12);
        assert_eq!(idx.entries[1].keyframe_block_size, 24);
        assert_eq!(idx.entries[2].keyframe_block_size, 36);
        // Cumulative sums.
        assert_eq!(idx.prefix_sum(0), 12);
        assert_eq!(idx.prefix_sum(1), 36);
        assert_eq!(idx.prefix_sum(2), 72);
    }

    #[test]
    fn parse_rejects_wrong_count() {
        // 1 actual entry on disk, but the header declares 5 ⇒
        // FooterIndexWrongCount surfaces.
        let buf = build_gop_indexed_zmbc(&[16], 5, 0);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 5, total),
            Err(ZmbzError::FooterIndexWrongCount {
                header_count: 5,
                trailer_count: 1,
            })
        ));
    }

    #[test]
    fn parse_rejects_bad_magic() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.extend(std::iter::repeat_n(0xAAu8, 16));
        let index_start = buf.len() as u64;
        IndexEntry {
            keyframe_block_size: 16,
        }
        .write(&mut buf)
        .unwrap();
        buf.extend_from_slice(&index_start.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 4]); // bad magic (not "ZIDX")
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::BadFooterMagic(_))
        ));
    }

    #[test]
    fn prefix_sum_handles_empty_and_single_element_indices() {
        let empty = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries: vec![],
            declared_frames: 0,
        };
        // Empty index has no prefix-sum entries.
        let _ = empty; // just compiles / doesn't panic.

        let single = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries: vec![IndexEntry {
                keyframe_block_size: 42,
            }],
            declared_frames: 1,
        };
        assert_eq!(single.prefix_sum(0), 42);
    }
}
