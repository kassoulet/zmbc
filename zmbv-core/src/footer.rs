//! Footer seek index for `.zmbz` files — see [`SPEC.md`](../SPEC.md) §3.1.
//!
//! The footer is appended at EOF iff the header's `FLAG_FOOTER_INDEX_PRESENT`
//! bit is set, and consists of:
//!
//! ```text
//! [Index Array: Frame Count entries × 9 bytes]
//!   u64 LE  File-absolute offset to the frame block's lead-in
//!   u8      Keyframe flag (1 = keyframe, 0 = delta)
//!
//! [Trailer: 16 bytes, at the very end of the file]
//!   u64 LE  index_start  (absolute offset where the Index Array begins)
//!   u32 LE  Stream CRC-32C (over the header + all frame blocks)
//!   u32     Footer Magic  (ASCII "ZIDX")
//! ```
//!
//! The `Read + Seek` reader parses this footer to enable
//! [`crate::seekable::SeekableZmbzReader::seek_to_frame`] — i.e. binary
//! search for the nearest prior keyframe, seek there, replay forward to
//! the target frame without re-decoding from frame 0.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::error::ZmbzError;
use crate::header::HEADER_SIZE;

/// ASCII `"ZIDX"` marker stamped as the last four bytes of every
/// `.zmbz` file terminated by a footer index.
pub const FOOTER_MAGIC: [u8; 4] = *b"ZIDX";

/// Size of one index entry: `u64 LE offset + u8 keyframe` = 9 bytes.
pub const INDEX_ENTRY_SIZE: usize = 9;

/// Size of the file-absolute trailer block: `u64 LE index_start + u32 LE
/// stream_crc32c + 4-byte magic` = 16 bytes.
pub const TRAILER_SIZE: usize = 16;

// ── IndexEntry ─────────────────────────────────────────────────────────────

/// One row of the index array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    /// File-absolute byte offset of the frame block's first byte
    /// (the frame-flags byte). Must lie in `[HEADER_SIZE, index_start)`.
    pub offset: u64,
    /// True iff the indexed frame is a keyframe.
    pub is_keyframe: bool,
}

impl IndexEntry {
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u64::<LittleEndian>(self.offset)?;
        writer.write_u8(if self.is_keyframe { 1 } else { 0 })?;
        Ok(())
    }
    pub fn read<R: Read>(reader: &mut R) -> Result<Self, ZmbzError> {
        let offset = reader.read_u64::<LittleEndian>()?;
        let is_keyframe = reader.read_u8()? != 0;
        Ok(Self {
            offset,
            is_keyframe,
        })
    }
}

// ── Trailer ────────────────────────────────────────────────────────────────

/// File-absolute trailer block at the very end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trailer {
    /// Absolute byte offset where the Index Array starts.
    pub index_start: u64,
    /// CRC-32C over header + every frame block (NOT the index array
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

/// A footer index parsed off the end of a `.zmbz` file.
#[derive(Debug, Clone)]
pub struct ZmbzIndex {
    pub trailer: Trailer,
    pub entries: Vec<IndexEntry>,
}

impl ZmbzIndex {
    /// Parse the trailer + index off the end of `source`.
    ///
    /// `declared_count` should equal the header's `frame_count` field.
    /// If fewer entries are available than declared (e.g. the writer
    /// back-patched the header after dropping frames), the parser reads
    /// only what is actually present — it never over-reads into the
    /// Index Array / Trailer region.
    /// `total_file_size` lets the parser reject any offset that points
    /// at or past the start of the index array itself.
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
        let mut entries: Vec<IndexEntry> = Vec::with_capacity(read_count as usize);
        for i in 0..read_count {
            let entry = IndexEntry::read(&mut *source)?;
            if entry.offset < HEADER_SIZE as u64 || entry.offset >= trailer.index_start {
                return Err(ZmbzError::FooterIndexOutOfBounds {
                    offset: entry.offset,
                    index_start: trailer.index_start,
                });
            }
            if let Some(prev) = entries.last() {
                if entry.offset <= prev.offset {
                    return Err(ZmbzError::FooterIndexNotMonotonic {
                        prev: prev.offset,
                        next: entry.offset,
                        frame: i as usize,
                    });
                }
            }
            entries.push(entry);
        }
        if entries.len() as u32 != declared_count && declared_count > 0 {
            // The header's frame_count disagrees with the actual index
            // entries on disk. This is recoverable — the index reflects
            // what was really written — but the mismatch means either
            // the writer back-patched the header after dropping frames,
            // or the file has been truncated post-write.
            return Err(ZmbzError::FooterIndexWrongCount {
                header_count: declared_count,
                trailer_count: entries.len(),
            });
        }
        Ok(Self { trailer, entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Index of the nearest prior keyframe at or before `target_frame`.
    /// `None` if no such keyframe exists.
    pub fn nearest_prior_keyframe(&self, target_frame: usize) -> Option<usize> {
        if self.entries.is_empty() || target_frame >= self.entries.len() {
            return None;
        }
        let mut i = target_frame;
        loop {
            if self.entries[i].is_keyframe {
                return Some(i);
            }
            if i == 0 {
                return None;
            }
            i -= 1;
        }
    }

    pub fn stream_crc32c(&self) -> u32 {
        self.trailer.stream_crc32c
    }
    pub fn index_start(&self) -> u64 {
        self.trailer.index_start
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn footer_magic_constants_are_canonical() {
        assert_eq!(FOOTER_MAGIC, *b"ZIDX");
        assert_eq!(TRAILER_SIZE, 16);
        assert_eq!(INDEX_ENTRY_SIZE, 9);
    }

    #[test]
    fn index_entry_round_trip_keyframe() {
        let entry = IndexEntry {
            offset: 0x11223344_55667788,
            is_keyframe: true,
        };
        let mut buf = Vec::new();
        entry.write(&mut buf).unwrap();
        assert_eq!(buf.len(), INDEX_ENTRY_SIZE);
        assert_eq!(buf[8], 1);
        let parsed = IndexEntry::read(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn index_entry_round_trip_delta() {
        let entry = IndexEntry {
            offset: 12345,
            is_keyframe: false,
        };
        let mut buf = Vec::new();
        entry.write(&mut buf).unwrap();
        assert_eq!(buf[8], 0);
        let parsed = IndexEntry::read(&mut Cursor::new(&buf)).unwrap();
        assert!(!parsed.is_keyframe);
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
    fn parse_from_end_round_trip_with_real_offsets() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        let frame_offsets: Vec<u64> = (0..4)
            .map(|i| {
                let off = buf.len() as u64;
                buf.push(0xAA);
                if i % 2 == 1 {
                    buf.push(0xBB);
                }
                off
            })
            .collect();
        let index_start = buf.len() as u64;
        for (i, off) in frame_offsets.iter().enumerate() {
            IndexEntry {
                offset: *off,
                is_keyframe: i == 0 || i == 3,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;

        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 4, total).unwrap();
        assert_eq!(idx.len(), 4);
        assert!(idx.entries[0].is_keyframe);
        assert!(!idx.entries[1].is_keyframe);
        assert!(!idx.entries[2].is_keyframe);
        assert!(idx.entries[3].is_keyframe);
        for i in 1..idx.entries.len() {
            assert!(idx.entries[i].offset > idx.entries[i - 1].offset);
        }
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
    fn parse_rejects_out_of_bounds_entry_offset() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.push(0xAA);
        let index_start = buf.len() as u64;
        IndexEntry {
            offset: index_start,
            is_keyframe: true,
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
    fn parse_rejects_entry_offset_before_header() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.push(0xAA);
        let index_start = buf.len() as u64;
        IndexEntry {
            offset: 5,
            is_keyframe: true,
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
    fn parse_rejects_non_monotonic_offsets() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.push(0xAA);
        buf.push(0xBB);
        let index_start = buf.len() as u64;
        IndexEntry {
            offset: 33u64,
            is_keyframe: true,
        }
        .write(&mut buf)
        .unwrap();
        IndexEntry {
            offset: 32u64,
            is_keyframe: false,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        assert!(matches!(
            ZmbzIndex::parse_from_end(&mut cursor, 2, total),
            Err(ZmbzError::FooterIndexNotMonotonic { frame: 1, .. })
        ));
    }

    #[test]
    fn parse_rejects_wrong_count() {
        // One entry on disk, but the header declares 5. The parser
        // reads the single entry it finds (no over-read into trailer)
        // and surfaces FooterIndexWrongCount because the counts
        // disagree.
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.push(0xAA);
        let index_start = buf.len() as u64;
        IndexEntry {
            offset: 32u64,
            is_keyframe: true,
        }
        .write(&mut buf)
        .unwrap();
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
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
    fn parse_streaming_frame_count_zero_reads_all_available_entries() {
        // declared_count=0 means "streaming / unknown" — accept
        // whatever is on disk.
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        // Three frame blocks, 8 bytes each.
        for _ in 0..3 {
            buf.extend(std::iter::repeat_n(0xAAu8, 8));
        }
        let index_start = buf.len() as u64;
        for i in 0..3u8 {
            IndexEntry {
                offset: HEADER_SIZE as u64 + i as u64 * 8,
                is_keyframe: i == 0,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        let total = buf.len() as u64;
        let mut cursor = Cursor::new(buf);
        let idx = ZmbzIndex::parse_from_end(&mut cursor, 0, total).unwrap();
        assert_eq!(idx.len(), 3);
        assert!(idx.entries[0].is_keyframe);
        assert!(!idx.entries[1].is_keyframe);
    }

    #[test]
    fn parse_rejects_bad_magic() {
        let mut buf = Vec::new();
        buf.extend(std::iter::repeat_n(0u8, HEADER_SIZE));
        buf.push(0xAA);
        let index_start = buf.len() as u64;
        IndexEntry {
            offset: 32u64,
            is_keyframe: true,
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
    fn nearest_prior_keyframe_works_across_kd_pattern() {
        let entries: Vec<IndexEntry> = (0..6)
            .map(|i| IndexEntry {
                offset: 32 + i * 8,
                is_keyframe: i == 0 || i == 3,
            })
            .collect();
        let idx = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries,
        };
        assert_eq!(idx.nearest_prior_keyframe(0), Some(0));
        assert_eq!(idx.nearest_prior_keyframe(1), Some(0));
        assert_eq!(idx.nearest_prior_keyframe(2), Some(0));
        assert_eq!(idx.nearest_prior_keyframe(3), Some(3));
        assert_eq!(idx.nearest_prior_keyframe(4), Some(3));
        assert_eq!(idx.nearest_prior_keyframe(5), Some(3));
    }

    #[test]
    fn nearest_prior_keyframe_target_out_of_range_returns_none() {
        let idx = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries: vec![IndexEntry {
                offset: 32,
                is_keyframe: true,
            }],
        };
        assert_eq!(idx.nearest_prior_keyframe(99), None);
    }

    #[test]
    fn nearest_prior_keyframe_no_prior_keyframe_returns_none() {
        let idx = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries: vec![IndexEntry {
                offset: 32,
                is_keyframe: false,
            }],
        };
        assert_eq!(idx.nearest_prior_keyframe(0), None);
    }

    #[test]
    fn nearest_prior_keyframe_empty_index_returns_none() {
        let idx = ZmbzIndex {
            trailer: Trailer::new(0, 0),
            entries: vec![],
        };
        assert_eq!(idx.nearest_prior_keyframe(0), None);
    }
}
