#![allow(clippy::doc_lazy_continuation)]
//! Seek index for `.zmbc` files — see [`docs/FORMAT.md`](../docs/FORMAT.md).
//!
//! The seek index is stored as a `"ZIDX"` fourcc chunk that sits
//! **immediately after the ZMBC header chunk** (the only layout since §E.7;
//! there is no at-EOF legacy). Content:
//!
//! ```text
//! u32 entry_count (LE) | count × 5-byte entries
//! Entry: u32 keyframe_block_size | u8 frame_count
//! ```
//!
//! No ZMBC sentinel. The encoder reserves a fixed-size ZIDX chunk at the
//! start and rewrites it in place when encoding finishes. A CRC mismatch
//! means the index is bogus (mid-write / corruption) — readers fall back
//! to sequential scanning, trusting only the chunk-header length to locate
//! the first GOP. The GOP stream end is `ZIDX chunk end + Σ entry sizes`,
//! so appended chunks (e.g. META) are found after the GOPs without walking
//! them.
//!
//! Each entry's `keyframe_block_size` is the on-disk byte size of a GOP chunk
//! (12-byte chunk header + GopBlock bytes). The reader computes each GOP's
//! start offset as `gop_base + cumulative sum`.
//!
//! ## Entry format
//!
//! The §E.7 5-byte entry: `u32 keyframe_block_size | u8 frame_count`.
//! Frame count is a single byte, so GOPs are capped at 255 frames.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::chunk::{read_chunk_header, verify_chunk_crc, CHUNK_HEADER_SIZE};
use crate::error::ZmbzError;

/// ASCII `"ZIDX"` fourcc name for the seek index chunk.
pub const FOOTER_MAGIC: [u8; 4] = *b"ZIDX";

/// Size of the §E.7 at-start index entry: `u32 keyframe_block_size` +
/// `u8 frame_count` = 5 bytes.
pub const INDEX_ENTRY_SIZE_AT_START: usize = 5;

/// Size of the `u32 entry_count` prefix at the head of the §E.7 at-start
/// ZIDX content.
pub const ZIDX_AT_START_COUNT_SIZE: usize = 4;

/// §E.7: recover the first-GOP offset from a full-file buffer whose
/// at-start ZIDX chunk failed CRC (bogus index). Trusts the ZIDX chunk
/// header length (outside the CRC-covered content) to skip over it.
/// Returns `None` when the chunk at `FIRST_GOP_OFFSET` is not a ZIDX
/// header, the buffer is too short, or the declared length runs past the
/// buffer (D6: callers slice `buffer[base..]`, and a bad-CRC ZIDX declaring
/// `0x7FFFFFF0` bytes panicked the wasm full-buffer seek).
pub fn zidx_gop_base_from_buffer(buffer: &[u8]) -> Option<u64> {
    use crate::chunk::CHUNK_HEADER_SIZE;
    use crate::header::FIRST_GOP_OFFSET;
    let base = FIRST_GOP_OFFSET as usize;
    if buffer.len() < base + CHUNK_HEADER_SIZE {
        return None;
    }
    if buffer[base..base + 4] != FOOTER_MAGIC {
        return None;
    }
    let length = u32::from_le_bytes(buffer[base + 4..base + 8].try_into().ok()?);
    Some(FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + length as u64)
        .filter(|&end| end <= buffer.len() as u64)
}

// ── IndexEntry ─────────────────────────────────────────────────────────────

/// One row of the per-GOP seek index.
///
/// `keyframe_block_size` is the on-disk byte size of an entire GOP unit:
/// the `GopBlock` (28-byte lead-in + `gop_video_compressed` bytes +
/// `gop_audio_compressed` bytes). The reader computes the on-disk offset
/// of GOP `j` as `gop_base + Σ entries[i].keyframe_block_size` for
/// `i in 0..j`.
///
/// `frame_count` is the number of video frames in that GOP, capped at
/// 255 by the §E.7 5-byte wire form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub keyframe_block_size: u32,
    /// Frames in this GOP.
    pub frame_count: u16,
}

impl IndexEntry {
    /// Write the §E.7 5-byte wire form: `u32 keyframe_block_size` +
    /// `u8 frame_count`. D4 (OPUS.md 2026-09-28): a frame count above 255
    /// used to SILENTLY SATURATE, so the on-disk index disagreed with the
    /// real GOP (wrong seeks, misplaced audio). It is now a hard error —
    /// the format simply cannot represent it.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        if self.frame_count > u16::from(u8::MAX) {
            return Err(ZmbzError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "GOP frame_count {} exceeds the §E.7 index u8 maximum of 255",
                    self.frame_count
                ),
            )));
        }
        writer.write_u32::<LittleEndian>(self.keyframe_block_size)?;
        writer.write_u8(self.frame_count as u8)?;
        Ok(())
    }
    /// Read the §E.7 5-byte wire form.
    pub fn read<R: Read>(reader: &mut R) -> Result<Self, ZmbzError> {
        let keyframe_block_size = reader.read_u32::<LittleEndian>()?;
        let frame_count = reader.read_u8()? as u16;
        Ok(Self {
            keyframe_block_size,
            frame_count,
        })
    }
}

// ── ZmbcIndex ──────────────────────────────────────────────────────────────

/// A seek index parsed from the ZIDX chunk of a `.zmbc` file (at start for
/// §E.7 files, at EOF for legacy files).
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
pub struct ZmbcIndex {
    /// Absolute byte offset where the ZIDX chunk starts
    /// ([`crate::header::FIRST_GOP_OFFSET`]).
    pub index_start: u64,
    pub entries: Vec<IndexEntry>,
    pub declared_frames: u32,
    /// Byte offset of the **first GOP chunk** — the ZIDX chunk's end
    /// (`FIRST_GOP_OFFSET + 12 + content length`). `gop_offset` adds the
    /// cumulative index sums to this base, so GOP mapping stays exact.
    pub gop_base: u64,
}

impl ZmbcIndex {
    /// Parse the §E.7 at-start ZIDX chunk, located immediately after the
    /// ZMBC header chunk at [`crate::header::FIRST_GOP_OFFSET`]. This is
    /// the only index layout.
    ///
    /// Content layout: `u32 entry_count (LE)` followed by `entry_count`
    /// 5-byte entries (`u32 keyframe_block_size | u8 frame_count`). There is
    /// **no** ZMBC sentinel — the count prefix makes the entry count
    /// explicit. The chunk's CRC-32C covers the entire content; a mismatch
    /// means the index is bogus (mid-write or corrupted) and the caller
    /// should fall back to sequential scanning.
    ///
    /// `declared_gops` should equal the header's u24 `gop_count` field
    /// (0 = unknown/skip); a mismatch against the ZIDX entry count is how a
    /// stale index is detected.
    ///
    /// `declared_count` is a **leftover from the retired per-frame index** and
    /// every production caller passes `0`. It is compared against the entry
    /// count, which under §E.7 counts **GOPs, not frames** — so passing the
    /// header's real `frame_count` would reject every multi-frame file. Do
    /// not wire it up; use `declared_gops`.
    pub fn parse_from_start<R: Read + Seek>(
        source: &mut R,
        declared_count: u32,
        declared_gops: u32,
        total_file_size: u64,
    ) -> Result<Self, ZmbzError> {
        use crate::header::FIRST_GOP_OFFSET;

        source.seek(SeekFrom::Start(FIRST_GOP_OFFSET))?;
        let hdr = read_chunk_header(&mut *source)?;
        if hdr.name != FOOTER_MAGIC {
            return Err(ZmbzError::BadFooterMagic(hdr.name));
        }
        if FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + hdr.length as u64 > total_file_size {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: hdr.length as usize,
                got_bytes: total_file_size.saturating_sub(FIRST_GOP_OFFSET) as usize,
            });
        }
        let mut content = vec![0u8; hdr.length as usize];
        source.read_exact(&mut content)?;
        // CRC mismatch → bogus index. Return the specific error so callers
        // can distinguish "index bogus" from "file corrupt" and fall back
        // to sequential scanning.
        verify_chunk_crc(&hdr, &content)?;

        if content.len() < ZIDX_AT_START_COUNT_SIZE {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: ZIDX_AT_START_COUNT_SIZE,
                got_bytes: content.len(),
            });
        }
        let entry_count =
            u32::from_le_bytes(content[0..4].try_into().expect("4-byte slice")) as usize;
        let entries_bytes = content.len().saturating_sub(ZIDX_AT_START_COUNT_SIZE);
        if entry_count.saturating_mul(INDEX_ENTRY_SIZE_AT_START) > entries_bytes {
            return Err(ZmbzError::FooterIndexTruncated {
                expected_bytes: entry_count.saturating_mul(INDEX_ENTRY_SIZE_AT_START),
                got_bytes: entries_bytes,
            });
        }
        if declared_count > 0 && entry_count != declared_count as usize {
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_count,
                trailer_count: entry_count,
            });
        }
        if declared_gops > 0 && entry_count != declared_gops as usize {
            // §E.7: the header's u24 gop_count disagrees with the ZIDX
            // entry count — the index is stale/bogus.
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_gops,
                trailer_count: entry_count,
            });
        }

        let mut entries = Vec::with_capacity(entry_count);
        for i in 0..entry_count {
            let off = ZIDX_AT_START_COUNT_SIZE + i * INDEX_ENTRY_SIZE_AT_START;
            let size = u32::from_le_bytes(content[off..off + 4].try_into().expect("4-byte slice"));
            if size == 0 {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: 0,
                    index_start: FIRST_GOP_OFFSET,
                });
            }
            let frame_count = content[off + 4] as u16;
            entries.push(IndexEntry {
                keyframe_block_size: size,
                frame_count,
            });
        }

        // The GOP stream starts right after the ZIDX chunk. The encoder
        // reserves the chunk at a fixed size, so `gop_base` uses the chunk
        // header's declared length (not derived from the entry count).
        let gop_base = FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + hdr.length as u64;

        // §3.2 parser safety: the index's offsets must be in-bounds. The
        // entries are cumulative sizes, so strict monotonicity comes free
        // from the `size == 0` rejection above; what is left is proving the
        // walk stays inside the file. Without this, `gop_offset()` and
        // `stream_end()` hand callers offsets past EOF and the failure only
        // surfaces later, as a truncated read deep in the GOP walk.
        let sizes_sum: u64 = entries.iter().map(|e| e.keyframe_block_size as u64).sum();
        if gop_base.saturating_add(sizes_sum) > total_file_size {
            return Err(ZmbzError::FooterIndexOutOfBounds {
                offset: gop_base.saturating_add(sizes_sum),
                index_start: FIRST_GOP_OFFSET,
            });
        }

        Ok(Self {
            index_start: FIRST_GOP_OFFSET,
            entries,
            declared_frames: declared_count,
            gop_base,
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

    /// §E.7 5-byte entries always carry per-GOP frame counts.
    pub fn has_frame_counts(&self) -> bool {
        self.entries.first().is_some_and(|e| e.frame_count > 0)
    }

    /// Number of video frames in GOP `idx`. Returns 0 for out-of-range
    /// indices.
    pub fn frame_count_at(&self, idx: usize) -> u16 {
        self.entries.get(idx).map_or(0, |e| e.frame_count)
    }

    /// Absolute (0-indexed) frame number where GOP `idx` begins.
    ///
    /// Uses cumulative per-GOP frame counts — exact even when GOP sizes
    /// vary (e.g. a shorter trailing GOP). Returns 0 for an out-of-range
    /// index.
    pub fn gop_start_frame(&self, idx: usize) -> usize {
        if idx >= self.entries.len() {
            return 0;
        }
        self.entries[..idx]
            .iter()
            .map(|e| e.frame_count as usize)
            .sum()
    }

    /// File-absolute byte offset of GOP unit `idx` in the stream.
    ///
    /// Computed as [`crate::header::FIRST_GOP_OFFSET`] (actually
    /// `gop_base`, the ZIDX chunk's end) +
    /// cumulative_sum(entries[..idx] block sizes). Each entry's
    /// `keyframe_block_size` already includes the 12-byte chunk wrapper,
    /// so the cumulative sum yields correct absolute positions.
    /// Returns `None` when `idx` is out of range.
    pub fn gop_offset(&self, idx: usize) -> Option<u64> {
        if idx >= self.entries.len() {
            return None;
        }
        let offset = self.gop_base
            + self.entries[..idx]
                .iter()
                .map(|e| e.keyframe_block_size as u64)
                .sum::<u64>();
        Some(offset)
    }

    /// Nearest prior keyframe for a given frame number.
    ///
    /// With the current GOP-atomic per-GOP index, each GOP starts with a keyframe.
    /// The answer is therefore the GOP index that contains `target_frame`.
    ///
    /// Walks cumulative per-GOP frame counts to find the exact containing
    /// GOP — correct even when GOP sizes vary (e.g. a shorter trailing GOP).
    pub fn nearest_prior_keyframe(&self, target_frame: usize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.declared_frames > 0 && target_frame >= self.declared_frames as usize {
            return None;
        }
        let mut acc: u64 = 0;
        for (i, e) in self.entries.iter().enumerate() {
            acc += e.frame_count as u64;
            if (target_frame as u64) < acc {
                return Some(i);
            }
        }
        Some(self.entries.len() - 1)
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

    /// Each chunk has its own CRC — global stream CRC was removed.
    /// Returns 0 for backward compat with existing callers.
    pub fn stream_crc32c(&self) -> u32 {
        0
    }
    /// Absolute byte offset where the ZIDX chunk starts (or flat index_start).
    pub fn index_start(&self) -> u64 {
        self.index_start
    }

    /// Absolute byte offset where the GOP stream ends.
    ///
    /// `gop_base + Σ keyframe_block_size` — the last GOP's end. Appended
    /// chunks (e.g. the META chunk written after the GOPs) start at this
    /// offset.
    pub fn stream_end(&self) -> u64 {
        self.gop_base
            + self
                .entries
                .iter()
                .map(|e| e.keyframe_block_size as u64)
                .sum::<u64>()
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
    /// resolved per-GOP video dimensions — the GOP lead-in's
    /// `gop_width`/`gop_height` (each input keeps its own resolution in
    /// per-GOP variants concat; equal to the header for uniform files).
    /// `(0, 0)` for synthetic/legacy stats that never populated them.
    pub gop_width: u16,
    pub gop_height: u16,
    /// /resolved per-GOP pixel format byte — the lead-in's
    /// `gop_pixel_format` when `FLAG_PER_GOP_PIXEL_FORMAT` is set, else the
    /// header's global `pixel_format`. `0` (not a valid `PixelFormat`) for
    /// synthetic/legacy stats that never populated it.
    pub gop_pixel_format: u8,
}

impl GopStat {
    /// Construct from raw lead-in fields. `frame_count` MUST be > 0 for the derived `avg_frame_size_bytes` to be meaningful; this constructor guards against the degenerate case.
    pub fn new(frame_count: u16, video_compressed_bytes: u32, audio_compressed_bytes: u32) -> Self {
        Self::new_with_variants(
            frame_count,
            video_compressed_bytes,
            audio_compressed_bytes,
            0,
            0,
            0,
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
        Self::new_with_variants(
            frame_count,
            video_compressed_bytes,
            audio_compressed_bytes,
            0,
            0,
            0,
            gop_framerate_num,
            gop_framerate_den,
            gop_audio_sample_rate,
        )
    }

    /// Full constructor including per-GOP dimensions + pixel format.
    /// `gop_pixel_format` is the *resolved* effective format (per-GOP byte
    /// when `FLAG_PER_GOP_PIXEL_FORMAT` is set, else the header's global
    /// pixel format) — pass `0` when unknown. `gop_width`/`gop_height` are
    /// the GOP lead-in's own dims; pass `(0, 0)` when unknown.
    #[allow(clippy::too_many_arguments)] // house style: multi-arg ctors in this repo
    pub fn new_with_variants(
        frame_count: u16,
        video_compressed_bytes: u32,
        audio_compressed_bytes: u32,
        gop_width: u16,
        gop_height: u16,
        gop_pixel_format: u8,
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
            gop_width,
            gop_height,
            gop_pixel_format,
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Build a §E.7 at-start fixture: ZMBC header chunk + ZIDX chunk
    /// (`u32 count` + 5-byte entries, no sentinel) + GOP chunks. Each
    /// `gop_size` is the chunk **content** size; the ZIDX entries store
    /// the full chunk size (= CHUNK_HEADER_SIZE + gop_size).
    fn build_chunked_zmbc_at_start(gop_sizes: &[u32], frame_counts: &[u8]) -> Vec<u8> {
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // ZIDX chunk with u32 count + 5-byte entries.
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&(gop_sizes.len() as u32).to_le_bytes());
        for (&gop_size, &fc) in gop_sizes.iter().zip(frame_counts) {
            let full_chunk_size = (CHUNK_HEADER_SIZE as u32).saturating_add(gop_size);
            zidx_content.extend_from_slice(&full_chunk_size.to_le_bytes());
            zidx_content.push(fc);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for &gop_size in gop_sizes {
            let filler = vec![0xAAu8; gop_size as usize];
            write_chunk(&mut buf, b"GOP\0", &filler).unwrap();
        }
        buf
    }

    #[test]
    fn footer_magic_constants_are_canonical() {
        assert_eq!(FOOTER_MAGIC, *b"ZIDX");
        assert_eq!(INDEX_ENTRY_SIZE_AT_START, 5);
        assert_eq!(ZIDX_AT_START_COUNT_SIZE, 4);
    }

    #[test]
    fn index_entry_round_trip_is_5_bytes() {
        let entry = IndexEntry {
            keyframe_block_size: 0x1122_3344,
            frame_count: 0xAB,
        };
        let mut buf = Vec::new();
        entry.write(&mut buf).unwrap();
        assert_eq!(buf.len(), INDEX_ENTRY_SIZE_AT_START);
        assert_eq!(&buf[..4], &0x1122_3344u32.to_le_bytes());
        assert_eq!(buf[4], 0xAB);
        let parsed = IndexEntry::read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn parse_from_start_round_trip_with_per_gop_sizes_and_counts() {
        let buf = build_chunked_zmbc_at_start(&[10, 20, 30], &[5, 5, 5]);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbcIndex::parse_from_start(&mut cursor, 0, 0, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert!(idx.has_frame_counts());
        assert_eq!(idx.frame_count_at(0), 5);
        assert_eq!(idx.frame_count_at(2), 5);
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
        // gop_base = FIRST_GOP_OFFSET + ZIDX chunk (12 + content)
        let zidx_content_len = 4 + 3 * INDEX_ENTRY_SIZE_AT_START;
        assert_eq!(
            idx.gop_base,
            crate::header::FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + zidx_content_len as u64
        );
        // stream_end = gop_base + Σ sizes
        let sizes_sum = (CHUNK_HEADER_SIZE as u32
            + 10
            + CHUNK_HEADER_SIZE as u32
            + 20
            + CHUNK_HEADER_SIZE as u32
            + 30) as u64;
        assert_eq!(idx.stream_end(), idx.gop_base + sizes_sum);
        // gop_offset uses gop_base directly
        assert_eq!(idx.gop_offset(0), Some(idx.gop_base));
        assert_eq!(
            idx.gop_offset(1),
            Some(idx.gop_base + (CHUNK_HEADER_SIZE as u32 + 10) as u64)
        );
    }

    /// Parser Safety: "Validate seek-index (ZIDX) offsets are in-bounds and
    /// monotonically increasing before trusting them." `parse_from_start`
    /// already takes `total_file_size` — it must use it for the entries, not
    /// only for the ZIDX chunk itself. Otherwise `gop_offset()` and
    /// `stream_end()` hand callers offsets past EOF, and the failure only
    /// surfaces later as a confusing truncated-read deep in the GOP walk.
    #[test]
    fn parse_from_start_rejects_entries_that_run_past_the_end_of_the_file() {
        let mut buf = build_chunked_zmbc_at_start(&[10, 20], &[5, 5]);
        let total = buf.len() as u64;

        // Inflate the first entry's `keyframe_block_size` so the cumulative
        // sum overshoots the file, then re-stamp the ZIDX chunk's CRC so the
        // index looks authentic — exactly what a crafted file carries.
        let zidx_hdr = crate::header::FIRST_GOP_OFFSET as usize;
        let zidx_content = zidx_hdr + CHUNK_HEADER_SIZE;
        let entry0 = zidx_content + ZIDX_AT_START_COUNT_SIZE;
        buf[entry0..entry0 + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let content_len =
            u32::from_le_bytes(buf[zidx_hdr + 4..zidx_hdr + 8].try_into().unwrap()) as usize;
        let crc = crc32c::crc32c(&buf[zidx_content..zidx_content + content_len]);
        buf[zidx_hdr + 8..zidx_hdr + 12].copy_from_slice(&crc.to_le_bytes());

        let mut cursor = Cursor::new(buf);
        let err = ZmbcIndex::parse_from_start(&mut cursor, 0, 0, total)
            .expect_err("index entries running past EOF must be rejected");
        assert!(
            matches!(err, ZmbzError::FooterIndexOutOfBounds { .. }),
            "expected FooterIndexOutOfBounds, got {err:?}"
        );
    }

    #[test]
    fn parse_from_start_rejects_bogus_crc() {
        let mut buf = build_chunked_zmbc_at_start(&[10], &[5]);
        // Corrupt a byte inside the ZIDX content (not the header).
        let zidx_content_start = crate::header::FIRST_GOP_OFFSET as usize + CHUNK_HEADER_SIZE;
        buf[zidx_content_start + 4] ^= 0xFF;
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbcIndex::parse_from_start(&mut cursor, 0, 0, total),
            Err(ZmbzError::ChunkCrcMismatch { .. })
        ));
    }

    #[test]
    fn parse_from_start_rejects_wrong_frame_count_vs_declared() {
        let buf = build_chunked_zmbc_at_start(&[10, 20], &[5, 5]);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbcIndex::parse_from_start(&mut cursor, 5, 0, total),
            Err(ZmbzError::FooterIndexWrongCount {
                header_count: 5,
                trailer_count: 2,
            })
        ));
    }

    #[test]
    fn parse_from_start_rejects_wrong_gop_count_vs_header() {
        // §E.7: header gop_count (u24) must match the ZIDX entry count.
        let buf = build_chunked_zmbc_at_start(&[10, 20], &[5, 5]);
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbcIndex::parse_from_start(&mut cursor, 0, 7, total),
            Err(ZmbzError::FooterIndexWrongCount {
                header_count: 7,
                trailer_count: 2,
            })
        ));
    }

    #[test]
    fn parse_rejects_zero_size_entry() {
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        // ZIDX with count=1 but a zero-size entry.
        let mut zidx_content = Vec::new();
        zidx_content.extend_from_slice(&1u32.to_le_bytes());
        zidx_content.extend_from_slice(&0u32.to_le_bytes());
        zidx_content.push(5);
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 30]).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbcIndex::parse_from_start(&mut cursor, 0, 0, total),
            Err(ZmbzError::FooterIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn parse_rejects_bad_magic() {
        // First chunk at FIRST_GOP_OFFSET is not ZIDX → BadFooterMagic.
        use crate::chunk::write_chunk;
        let mut buf = Vec::new();
        let header_content = vec![0u8; crate::header::HEADER_SIZE - 4];
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &[0xAAu8; 16]).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbcIndex::parse_from_start(&mut cursor, 0, 0, total),
            Err(ZmbzError::BadFooterMagic(_))
        ));
    }

    #[test]
    fn nearest_prior_keyframe_uses_per_gop_frame_counts() {
        // Variable GOP sizes [3, 2, 4] → frames 0..=2 in GOP 0, 3..=4 in
        // GOP 1, 5..=8 in GOP 2. The cumulative walk must be exact.
        let idx = ZmbcIndex {
            index_start: crate::header::FIRST_GOP_OFFSET,
            entries: vec![
                IndexEntry {
                    keyframe_block_size: 100,
                    frame_count: 3,
                },
                IndexEntry {
                    keyframe_block_size: 100,
                    frame_count: 2,
                },
                IndexEntry {
                    keyframe_block_size: 100,
                    frame_count: 4,
                },
            ],
            declared_frames: 9,
            gop_base: crate::header::FIRST_GOP_OFFSET
                + 12
                + 4
                + 3 * INDEX_ENTRY_SIZE_AT_START as u64,
        };
        assert!(idx.has_frame_counts());
        assert_eq!(idx.nearest_prior_keyframe(0), Some(0));
        assert_eq!(idx.nearest_prior_keyframe(2), Some(0));
        assert_eq!(idx.nearest_prior_keyframe(3), Some(1));
        assert_eq!(idx.nearest_prior_keyframe(4), Some(1));
        assert_eq!(idx.nearest_prior_keyframe(5), Some(2));
        assert_eq!(idx.nearest_prior_keyframe(8), Some(2));
        assert_eq!(idx.gop_start_frame(0), 0);
        assert_eq!(idx.gop_start_frame(1), 3);
        assert_eq!(idx.gop_start_frame(2), 5);
        assert_eq!(idx.nearest_prior_keyframe(9), None); // past declared
    }

    #[test]
    fn prefix_sum_handles_single_element_indices() {
        let single = ZmbcIndex {
            index_start: crate::header::FIRST_GOP_OFFSET,
            entries: vec![IndexEntry {
                keyframe_block_size: 42,
                frame_count: 5,
            }],
            declared_frames: 5,
            gop_base: crate::header::FIRST_GOP_OFFSET + 12 + 4 + INDEX_ENTRY_SIZE_AT_START as u64,
        };
        assert_eq!(single.prefix_sum(0), 42);
        assert_eq!(single.stream_end(), single.gop_base + 42);
    }

    #[test]
    fn zidx_gop_base_from_buffer_rejects_a_length_past_the_buffer() {
        let mut buf = build_chunked_zmbc_at_start(&[10, 20], &[5, 5]);
        let len_at = crate::header::FIRST_GOP_OFFSET as usize + 4;
        buf[len_at..len_at + 4].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
        assert_eq!(zidx_gop_base_from_buffer(&buf), None);
    }

    #[test]
    fn zidx_gop_base_from_buffer_skips_bogus_index() {
        // §E.7: a bogus (CRC-mismatched) ZIDX is skipped via its chunk
        // header length so the first GOP can still be located.
        let buf = build_chunked_zmbc_at_start(&[10, 20], &[5, 5]);
        let zidx_content_len = 4 + 2 * INDEX_ENTRY_SIZE_AT_START;
        let expected =
            crate::header::FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE as u64 + zidx_content_len as u64;
        assert_eq!(zidx_gop_base_from_buffer(&buf), Some(expected));
    }
}
