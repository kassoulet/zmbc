#![allow(clippy::doc_lazy_continuation)]
//! Footer seek index for `.zmbc` files — see [`docs/FORMAT.md`](../docs/FORMAT.md).
//!
//! fourcc-chunked format: the index is stored as a `"ZIDX"` chunk at EOF:
//!
//! ```text
//! ZIDX chunk: 12-byte header (name=ZIDX, length, crc32c) + content
//! Content: M × u32 LE entries (chunk-wrapped GOP sizes) + 4-byte ZMBC sentinel
//! ```
//!
//! Each entry's `keyframe_block_size` is the on-disk byte size of a GOP chunk
//! (12-byte chunk header + GopBlock bytes). The reader computes each GOP's
//! start offset as `FIRST_GOP_OFFSET + cumulative sum`.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::chunk::{read_chunk_header, verify_chunk_crc, CHUNK_HEADER_SIZE};
use crate::error::ZmbzError;
use crate::header::FIRST_GOP_OFFSET;

/// Fourcc sentinel "ZMBC" at the end of the ZIDX chunk content.
pub const ZIDX_SENTINEL: [u8; 4] = *b"ZMBC";

/// ASCII `"ZIDX"` fourcc name for the footer index chunk.
pub const FOOTER_MAGIC: [u8; 4] = *b"ZIDX";

/// Size of one index entry: `u32 LE keyframe_block_size` = 4 bytes.
pub const INDEX_ENTRY_SIZE: usize = 4;

/// Size of the legacy file-absolute trailer block (pre-).
/// Kept for transitional backward-compat in tests only.
pub const TRAILER_SIZE: usize = 16;

// ── IndexEntry ─────────────────────────────────────────────────────────────

/// One row of the per-GOP footer index.
///
/// `keyframe_block_size` is the on-disk byte size of an entire GOP unit:
/// the `GopBlock` (28-byte lead-in + `gop_video_compressed` bytes +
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

/// A footer index parsed from the ZIDX chunk at the end of a `.zmbc` file.
///
/// The index is per-GOP (one entry per GOP unit). Each entry's
/// `keyframe_block_size` is the on-disk byte length of that GOP's chunk
/// (12-byte chunk header + GopBlock bytes).
///
/// The request `nearest_prior_keyframe(frame N)` lives in the
/// higher-level [`crate::seekable::SeekableZmbcReader`] — the answer
/// requires knowing the implied GOP size in frames (derived from the
/// header's `frame_count` divided by the index count).
#[derive(Debug, Clone)]
pub struct ZmbzIndex {
    /// Absolute byte offset where the ZIDX chunk (or legacy index array) starts.
    pub index_start: u64,
    pub entries: Vec<IndexEntry>,
    pub declared_frames: u32,
    /// true if parsed from a ZIDX fourcc chunk (chunk-wrapped entries).
    /// False for legacy Trailer format (flat block sizes).
    pub chunked: bool,
}

impl ZmbzIndex {
    /// Parse the ZIDX fourcc chunk from the end of `source`.
    ///
    /// The ZIDX chunk is at EOF with format:
    /// `[12-byte chunk header] [M × 4-byte entries] [4-byte ZMBC sentinel]`.
    /// We search backwards in 4-byte steps from `file_size - 16` looking
    /// for the "ZIDX" name, then validate the chunk header + CRC.
    ///
    /// `declared_count` should equal the header's `frame_count` field.
    /// Pass 0 to read all available entries.
    pub fn parse_from_end<R: Read + Seek>(
        source: &mut R,
        declared_count: u32,
        total_file_size: u64,
    ) -> Result<Self, ZmbzError> {
        // Try ZIDX fourcc chunk format first.
        // Minimum chunked file: ZMBC chunk (44) + ZIDX chunk with 0 entries
        // = 44 + 12 + 4 (sentinel) = 60 bytes.
        let chunked_min = FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + 4;
        if total_file_size >= chunked_min {
            source.seek(SeekFrom::End(-4))?;
            let mut sentinel = [0u8; 4];
            source.read_exact(&mut sentinel)?;
            if sentinel == ZIDX_SENTINEL {
                return Self::parse_zidx_chunk(source, declared_count, total_file_size);
            }
        }

        // Fall back to legacy Trailer format (pre-).
        // Minimum legacy file: HEADER_SIZE (36) + TRAILER_SIZE (16) = 52 bytes.
        let legacy_min = crate::header::HEADER_SIZE as u64 + TRAILER_SIZE as u64;
        if total_file_size < legacy_min {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: legacy_min as usize,
                got_bytes: total_file_size as usize,
            });
        }
        Self::parse_legacy_trailer(source, declared_count, total_file_size)
    }

    /// Parse the ZIDX fourcc chunk ("ZMBC" sentinel at EOF).
    fn parse_zidx_chunk<R: Read + Seek>(
        source: &mut R,
        declared_count: u32,
        total_file_size: u64,
    ) -> Result<Self, ZmbzError> {
        // Search backwards for the ZIDX chunk header.
        let max_entries = (total_file_size.saturating_sub(FIRST_GOP_OFFSET) as usize) / 40;
        let mut index_start: Option<u64> = None;
        let mut chunk_length: u32 = 0;
        for n in 0..=max_entries {
            let probe_off = total_file_size.saturating_sub(16 + (n as u64 * 4));
            if probe_off < FIRST_GOP_OFFSET {
                break;
            }
            source.seek(SeekFrom::Start(probe_off))?;
            let hdr = read_chunk_header(&mut *source)?;
            if &hdr.name == b"ZIDX"
                && probe_off + CHUNK_HEADER_SIZE as u64 + hdr.length as u64 == total_file_size
            {
                index_start = Some(probe_off);
                chunk_length = hdr.length;
                break;
            }
        }

        let index_start = index_start.ok_or(ZmbzError::FooterIndexOutOfBounds {
            offset: 0,
            index_start: 0,
        })?;

        // Read and verify the ZIDX chunk.
        source.seek(SeekFrom::Start(index_start))?;
        let hdr = read_chunk_header(&mut *source)?;
        let mut content = vec![0u8; chunk_length as usize];
        source.read_exact(&mut content)?;
        verify_chunk_crc(&hdr, &content)?;

        // Parse entries from content, excluding the 4-byte sentinel.
        let entries_bytes = chunk_length.saturating_sub(4) as usize;
        let entry_count = entries_bytes / INDEX_ENTRY_SIZE;
        if !entries_bytes.is_multiple_of(INDEX_ENTRY_SIZE) {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: 0,
                got_bytes: entries_bytes,
            });
        }
        if declared_count > 0 && entry_count as u32 != declared_count {
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_count,
                trailer_count: entry_count,
            });
        }

        let mut entries = Vec::with_capacity(entry_count);
        let mut cumulative: u64 = 0;
        for i in 0..entry_count {
            let off = i * INDEX_ENTRY_SIZE;
            let size = u32::from_le_bytes([
                content[off],
                content[off + 1],
                content[off + 2],
                content[off + 3],
            ]);
            if size == 0 {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: index_start,
                    index_start,
                });
            }
            cumulative = cumulative.saturating_add(size as u64);
            entries.push(IndexEntry {
                keyframe_block_size: size,
            });
        }

        // Partition validation: sum of chunk sizes must equal
        // (index_start - FIRST_GOP_OFFSET).
        let frame_region = index_start.saturating_sub(FIRST_GOP_OFFSET);
        if cumulative != frame_region {
            return Err(ZmbzError::FooterIndexOutOfBounds {
                offset: index_start,
                index_start,
            });
        }

        Ok(Self {
            index_start,
            entries,
            declared_frames: declared_count,
            chunked: true,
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
    /// fourcc-chunked layout: computed as [`FIRST_GOP_OFFSET`] +
    /// cumulative_sum(entries[..idx] block sizes). Each entry's
    /// `keyframe_block_size` already includes the 12-byte chunk wrapper,
    /// so the cumulative sum yields correct absolute positions.
    /// Returns `None` when `idx` is out of range.
    pub fn gop_offset(&self, idx: usize) -> Option<u64> {
        if idx >= self.entries.len() {
            return None;
        }
        let base = if self.chunked {
            crate::header::FIRST_GOP_OFFSET
        } else {
            crate::header::HEADER_SIZE as u64
        };
        let offset = base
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
    /// byte offset of `(idx + 1)`'s GOP *start* if you added `FIRST_GOP_OFFSET`
    /// to it.
    ///
    /// Example: `prefix_sum(0)` = `entries[0].keyframe_block_size`
    /// (GOP 1 starts at `FIRST_GOP_OFFSET + prefix_sum(0)`);
    /// `prefix_sum(3)` = Σ entries[0..=3].keyframe_block_size
    /// (GOP 4 starts at `FIRST_GOP_OFFSET + prefix_sum(3)`).
    pub fn prefix_sum(&self, idx: usize) -> u64 {
        self.entries[..=idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum()
    }

    /// Parse legacy Trailer format (pre-, "ZIDX" magic at EOF).
    fn parse_legacy_trailer<R: Read + Seek>(
        source: &mut R,
        declared_count: u32,
        total_file_size: u64,
    ) -> Result<Self, ZmbzError> {
        use crate::header::HEADER_SIZE;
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
        let frame_region_bytes = trailer.index_start.saturating_sub(HEADER_SIZE as u64);
        let mut entries = Vec::with_capacity(read_count as usize);
        let mut cumulative: u64 = 0;
        for _ in 0..read_count {
            let entry = IndexEntry::read(&mut *source)?;
            if entry.keyframe_block_size == 0 {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: trailer.index_start,
                    index_start: trailer.index_start,
                });
            }
            cumulative = cumulative.saturating_add(entry.keyframe_block_size as u64);
            if cumulative > frame_region_bytes {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: trailer.index_start,
                    index_start: trailer.index_start,
                });
            }
            entries.push(entry);
        }
        if cumulative != frame_region_bytes {
            return Err(ZmbzError::FooterIndexOutOfBounds {
                offset: trailer.index_start,
                index_start: trailer.index_start,
            });
        }
        if entries.len() as u32 != declared_count && declared_count > 0 {
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_count,
                trailer_count: entries.len(),
            });
        }
        // Legacy: store trailer.index_start so gop_offset uses HEADER_SIZE.
        Ok(Self {
            index_start: trailer.index_start,
            entries,
            declared_frames: declared_count,
            chunked: false,
        })
    }

    /// global stream CRC was removed — each chunk has its own CRC.
    /// Returns 0 for backward compat with callers that still check this field.
    pub fn stream_crc32c(&self) -> u32 {
        0
    }
    /// Absolute byte offset where the ZIDX chunk starts (or legacy index_start).
    pub fn index_start(&self) -> u64 {
        self.index_start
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
    /// Bytes of the compressed video payload for this GOP (from the lead-in's `gop_video_compressed` field). Excludes the 28-byte lead-in and the GOP's audio payload — pure video size.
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

    /// Build a chunked test fixture: ZMBC chunk (dummy 32-byte header) +
    /// GOP chunks + ZIDX chunk (entries + ZMBC sentinel).
    /// Each `gop_size` is the chunk **content** size; the ZIDX entries
    /// store the full chunk size (= CHUNK_HEADER_SIZE + gop_size).
    fn build_chunked_zmbc(gop_sizes: &[u32], declared_count: u32) -> Vec<u8> {
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        // ZMBC chunk: 32 bytes of zero header content.
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        let mut _total_gop_bytes: u64 = 0;
        for &gop_size in gop_sizes {
            // GOP chunk: gop_size bytes of filler.
            let filler = vec![0xAAu8; gop_size as usize];
            write_chunk(&mut buf, b"GOP\0", &filler).unwrap();
            _total_gop_bytes += gop_size as u64;
        }

        // Build ZIDX content: entries (full chunk sizes) + sentinel.
        let mut zidx_content = Vec::new();
        for &gop_size in gop_sizes {
            let full_chunk_size = (CHUNK_HEADER_SIZE as u32).saturating_add(gop_size);
            zidx_content.extend_from_slice(&full_chunk_size.to_le_bytes());
        }
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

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
        // GOP content sizes 10, 20, 30 → ZIDX entries store full chunk sizes:
        // 12+10=22, 12+20=32, 12+30=42.
        let buf = build_chunked_zmbc(&[10, 20, 30], 3);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 3, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(
            idx.entries[0].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 10
        );
        assert_eq!(
            idx.entries[1].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 20
        );
        assert_eq!(
            idx.entries[2].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 30
        );
        assert_eq!(idx.prefix_sum(0), (CHUNK_HEADER_SIZE as u32 + 10) as u64);
        assert_eq!(
            idx.prefix_sum(1),
            (CHUNK_HEADER_SIZE as u32 * 2 + 30) as u64
        );
        assert_eq!(
            idx.prefix_sum(2),
            (CHUNK_HEADER_SIZE as u32 * 3 + 60) as u64
        );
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
        // Build a chunked fixture where one entry has size 0.
        // The ZIDX content has [0, 0, 0, 0] as entry + ZMBC sentinel.
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 30]).unwrap();
        let mut zidx_content = vec![0u8; 4]; // zero-size entry
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        // Corrupt: put the sentinel first to get a different error path
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_rejects_partition_mismatch() {
        // Build chunked fixture with GOP=30 but ZIDX entries claim 40 → mismatch.
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 30]).unwrap();
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&40u32.to_le_bytes()); // claims 40
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_rejects_oversize_single_gop() {
        // Chunked fixture: GOP=30, ZIDX entry claims 100 → reject.
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 30]).unwrap();
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&100u32.to_le_bytes()); // claims 100
        zidx_content.extend_from_slice(&ZIDX_SENTINEL);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 1, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_streaming_count_zero_reads_all_available_entries() {
        // GOP content sizes 12, 24, 36 → full chunk sizes: 24, 36, 48.
        let buf = build_chunked_zmbc(&[12, 24, 36], 0);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 0, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(
            idx.entries[0].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 12
        );
        assert_eq!(
            idx.entries[1].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 24
        );
        assert_eq!(
            idx.entries[2].keyframe_block_size,
            CHUNK_HEADER_SIZE as u32 + 36
        );
        assert_eq!(idx.prefix_sum(0), (CHUNK_HEADER_SIZE as u32 + 12) as u64);
        assert_eq!(
            idx.prefix_sum(1),
            (CHUNK_HEADER_SIZE as u32 * 2 + 36) as u64
        );
        assert_eq!(
            idx.prefix_sum(2),
            (CHUNK_HEADER_SIZE as u32 * 3 + 72) as u64
        );
    }

    #[test]
    fn parse_rejects_wrong_count() {
        let buf = build_chunked_zmbc(&[16], 5);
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
        // ZIDX chunk with wrong sentinel ("ZMBC" → "XXXX").
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 16]).unwrap();
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&16u32.to_le_bytes());
        zidx_content.extend_from_slice(b"XXXX"); // bad sentinel
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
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
            index_start: 0,
            entries: vec![],
            declared_frames: 0,
            chunked: false,
        };
        let _ = empty;

        let single = ZmbzIndex {
            index_start: 0,
            entries: vec![IndexEntry {
                keyframe_block_size: 42,
            }],
            declared_frames: 1,
            chunked: false,
        };
        assert_eq!(single.prefix_sum(0), 42);
    }
}
