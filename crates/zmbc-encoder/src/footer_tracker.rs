use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};

use crc32c::crc32c_append;
use zmbc_core::chunk::{compute_chunk_crc, ChunkHeader, CHUNK_HEADER_SIZE};
use zmbc_core::{GopBlock, IndexEntry, ZIDX_AT_START_COUNT_SIZE};

// ── Frame-count reconciliation (R.11) ────────────────────────────────────

/// Assert `footer.entries.len() == declared` and, if they disagree (should
/// never happen in the current code but guards against future bugs),
/// back-patch the on-disk header's `frame_count` field at content offset
/// `0x17` (file offset `0x23`) and, when `has_per_gop_pixel_format` is
/// true, the flags byte at content offset `0x1B` (file offset `0x27`).
///
/// When the footer tracker was constructed with `emit = false` its
/// entries vec stays empty — there is nothing to reconcile, and the
/// header's `frame_count` is always the declared value.
///
/// The `has_per_gop_pixel_format` parameter gates a second
/// back-patch that sets [`zmbc_core::FLAG_PER_GOP_PIXEL_FORMAT`] in the
/// header's flags byte. Both patches (frame_count + flags) are applied
/// before a single CRC recomputation so the ZMBC chunk CRC is correct
/// in one pass.
pub(crate) fn reconcile_written_frame_count(
    writer: &mut BufWriter<File>,
    footer: &mut FooterIndexTracker,
    declared: u32,
    has_per_gop_pixel_format: bool,
) -> Result<u32, String> {
    use std::io::Seek;
    // Flush any in-flight GOP so the index is in its final state.
    footer.flush_pending_gop();
    let actual = footer.recorded_frame_count;

    if actual == declared {
        return Ok(declared);
    }

    eprintln!(
        "[zmbc-encoder] warning: header frame_count={declared} disagrees with actual \
         {actual} frames written; back-patching header",
    );

    // Flush buffered writes so the on-disk file is up to date, then
    // seek to the frame_count field in the header.
    // the header is wrapped in a 12-byte ZMBC chunk, so
    // frame_count at content offset 0x17 is at file offset 0x23.
    writer
        .flush()
        .map_err(|e| format!("flush before back-patch: {e}"))?;
    writer
        .seek(std::io::SeekFrom::Start(0x23))
        .map_err(|e| format!("seek to header frame_count: {e}"))?;
    writer
        .write_all(&actual.to_le_bytes())
        .map_err(|e| format!("write corrected frame_count: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("flush after back-patch: {e}"))?;

    // the frame_count back-patch modified the ZMBC chunk content,
    // so the chunk CRC-32C at file offset 8..11 is now stale. Recompte
    // the CRC from the header content snapshot stored at construction
    // time (frame_count at content offset 0x17), with frame_count patched
    // to the actual value and, when `has_per_gop_pixel_format` is true,
    // the flags byte at content offset 0x1B patched with the
    // FLAG_PER_GOP_PIXEL_FORMAT bit.
    let mut content = footer.header_content;
    content[0x17..0x1B].copy_from_slice(&actual.to_le_bytes());
    if has_per_gop_pixel_format {
        content[0x1B] |= zmbc_core::FLAG_PER_GOP_PIXEL_FORMAT;
        // Also back-patch the on-disk flags byte at file offset 0x27.
        writer
            .seek(std::io::SeekFrom::Start(0x27))
            .map_err(|e| format!("seek to header flags byte: {e}"))?;
        writer
            .write_all(&[content[0x1B]])
            .map_err(|e| format!("write per-GOP pixel format flag: {e}"))?;
    }
    let new_crc = crc32c_append(0, &content);
    writer
        .seek(std::io::SeekFrom::Start(8))
        .map_err(|e| format!("seek to chunk CRC field: {e}"))?;
    writer
        .write_all(&new_crc.to_le_bytes())
        .map_err(|e| format!("write corrected CRC: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("flush after CRC back-patch: {e}"))?;

    // Persist the patched content so `FooterIndexTracker::finalize` can
    // recompute the ZMBC chunk CRC after its own gop_count back-patch
    // against the same (patched) header bytes.
    footer.header_content = content;

    // Seek back to EOF for the footer append that follows.
    writer
        .seek(std::io::SeekFrom::End(0))
        .map_err(|e| format!("seek to EOF: {e}"))?;

    Ok(actual)
}

// ── Footer index tracker (writer-side) ─────────────────────────────────────

/// Tracks per-GOP byte offsets for the seek index.
///
/// §E.7: the `"ZIDX"` chunk is **reserved right after the ZMBC header** at
/// a fixed size (`u32 entry_count` prefix + 5-byte entries, no ZMBC
/// sentinel) so the GOP stream can be written without knowing its own
/// length, then rewritten by [`Self::finalize`] once all GOPs are on disk.
/// `finalize` writes the chunk at its **exact** size (no zero padding) and,
/// when the reservation was larger than needed, compacts the file tail
/// (moves the GOPs forward and truncates) so there are no padding bytes in
/// or after the ZIDX chunk — the first GOP always starts immediately at the
/// ZIDX chunk's end.
///
/// The streaming encoder sizes the reservation EXACTLY from the known GOP
/// layout (`streaming::reserved_zidx_entries`), so `gap == 0` and no
/// compaction runs in the common case; the tail move here is the rare
/// fallback for inputs whose frame count was only estimated.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
pub(crate) struct FooterIndexTracker {
    pub(crate) entries: Vec<IndexEntry>,
    /// True if the user passed `--no-footer-index`.
    emit: bool,
    /// §E.7: output file path — reopened read+write by [`Self::finalize`]
    /// to compact the tail when the ZIDX reservation is larger than the
    /// actual index.
    output_path: String,
    /// §E.7: number of reserved entries (chunk content = 4 + 5 × this).
    reserved_entries: u32,
    /// §E.7: file-absolute offset of the reserved ZIDX chunk's content
    /// (chunk header at `zidx_content_offset - 12`).
    zidx_content_offset: u64,
    /// Accumulated `keyframe_block_size` for the current GOP (in bytes).
    /// Pushed into `entries` when the next GOP begins.
    current_gop_size: u32,
    /// Frame count accumulated for the current GOP (per-frame `record`
    /// path only — `record_gop_block` stores the whole-GOP count directly).
    current_gop_frame_count: u16,
    /// True once we have recorded at least one frame (so there is a GOP to
    /// flush on the next keyframe boundary or in `finalize`).
    has_pending: bool,
    /// Number of `record` calls made (equals the number of frames written).
    /// Used by `reconcile_written_frame_count` instead of `entries.len()`
    /// because entries are now per-GOP, not per-frame.
    pub(crate) recorded_frame_count: u32,
    /// §E.7 defensive invariant flag: `true` when the reservation was sized
    /// EXACTLY from known frame counts (every input reported
    /// `frame_count`). `finalize` then asserts the written entry count
    /// equals `reserved_entries` — an under-written index would mean the
    /// reservation and the GOP seal sites have drifted apart.
    reservation_exact: bool,
    /// the 32-byte header content (36-byte header minus 4-byte
    /// MAGIC) serialized at write time with frame_count=0. Used by
    /// `reconcile_written_frame_count` to recompute the ZMBC chunk CRC
    /// after the frame_count back-patch without needing to re-read the
    /// file (which requires read access that `File::create()` doesn't
    /// grant).
    header_content: [u8; 32],
}

impl FooterIndexTracker {
    pub(crate) fn new(
        header_bytes: [u8; zmbc_core::HEADER_SIZE],
        emit: bool,
        output_path: &str,
    ) -> Self {
        let mut header_content = [0u8; 32];
        header_content.copy_from_slice(&header_bytes[4..]); // strip MAGIC
        Self {
            entries: Vec::new(),
            emit,
            output_path: output_path.to_string(),
            reserved_entries: 0,
            zidx_content_offset: 0,
            current_gop_size: 0,
            current_gop_frame_count: 0,
            has_pending: false,
            recorded_frame_count: 0,
            reservation_exact: false,
            header_content,
        }
    }

    /// §E.7: reserve a fixed-size ZIDX chunk right after the ZMBC header.
    ///
    /// Writes a placeholder chunk header (length = `4 + 5 × reserved_entries`,
    /// CRC placeholder) followed by that many zero bytes. The caller must
    /// invoke this immediately after writing the ZMBC header chunk, before
    /// any GOP chunks. Callers SHOULD size `reserved_entries` exactly from
    /// the known GOP layout (`streaming::reserved_zidx_entries`) so
    /// `finalize` writes the chunk in place with no tail move; the
    /// reservation may still be an upper bound — GOPs are written right
    /// after it, and `finalize` seeks back, rewrites the chunk at its
    /// **exact** size and compacts the tail to remove any unused
    /// reservation — so the final file always has no padding in or after
    /// ZIDX.
    ///
    /// `reservation_exact` must be `true` when the reservation was sized
    /// from known frame counts (no estimate margin): `finalize` then fails
    /// loudly if the written entry count diverges (defensive invariant,
    /// mirror of the wasm encoder's `check_gop_count_invariant`).
    pub(crate) fn reserve_index_at_start(
        &mut self,
        buf: &mut BufWriter<File>,
        reserved_entries: u32,
        reservation_exact: bool,
    ) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        let content_len = ZIDX_AT_START_COUNT_SIZE
            + (reserved_entries as usize) * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
        // Flush + record the absolute content offset (header is 12 bytes).
        buf.flush()
            .map_err(|e| format!("flush before ZIDX reserve: {e}"))?;
        self.zidx_content_offset = buf
            .stream_position()
            .map_err(|e| format!("ZIDX reserve position: {e}"))?
            + CHUNK_HEADER_SIZE as u64;
        let header = ChunkHeader {
            name: *b"ZIDX",
            length: content_len as u32,
            crc32c: 0, // placeholder — recomputed in finalize
        };
        header
            .write(&mut *buf)
            .map_err(|e| format!("write ZIDX placeholder header: {e}"))?;
        let zeros = vec![0u8; content_len];
        buf.write_all(&zeros)
            .map_err(|e| format!("write ZIDX placeholder content: {e}"))?;
        self.reserved_entries = reserved_entries;
        self.reservation_exact = reservation_exact;
        Ok(())
    }

    /// Push the in-flight GOP accumulation into `self.entries` (if any).
    pub(crate) fn flush_pending_gop(&mut self) {
        if self.has_pending {
            self.entries.push(IndexEntry {
                keyframe_block_size: self.current_gop_size,
                frame_count: self.current_gop_frame_count,
            });
            self.current_gop_size = 0;
            self.current_gop_frame_count = 0;
            self.has_pending = false;
        }
    }

    #[allow(dead_code)]
    pub(crate) fn record(
        &mut self,
        _buf: &mut BufWriter<File>,
        _block_size: u32,
        is_keyframe: bool,
    ) -> Result<(), String> {
        self.recorded_frame_count += 1;
        if !self.emit {
            return Ok(());
        }

        // On a keyframe boundary, flush the completed GOP into the index.
        if is_keyframe && self.has_pending {
            self.flush_pending_gop();
        }

        self.current_gop_size += _block_size;
        self.current_gop_frame_count = self.current_gop_frame_count.saturating_add(1);
        self.has_pending = true;

        Ok(())
    }

    /// Record one [`GopBlock`] for the current GOP-atomic wire format.
    /// Pushes one [`IndexEntry`] per GOP storing the chunk-wrapped on-disk
    /// byte size (12-byte chunk header + serialized block bytes).
    /// `recorded_frame_count` is incremented by `block.frame_count`.
    pub(crate) fn record_gop_block(&mut self, block: &GopBlock) -> Result<(), String> {
        self.recorded_frame_count += block.frame_count as u32;
        if !self.emit {
            return Ok(());
        }
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize GopBlock: {e}"))?;
        // GOP block is wrapped in a 12-byte chunk header on disk.
        // Store the chunk-wrapped size so seekers compute correct offsets,
        // plus the GOP's frame count so backward seeks can map a target
        // frame to its containing GOP without decoding from block 0.
        let chunk_size = CHUNK_HEADER_SIZE as u32 + block_bytes.len() as u32;
        self.entries.push(IndexEntry {
            keyframe_block_size: chunk_size,
            frame_count: block.frame_count,
        });
        Ok(())
    }

    /// Write the final index array, compact the tail, and back-patch the
    /// header's GOP count.
    ///
    /// §E.7: seeks back to the reserved ZIDX chunk and rewrites the content
    /// (`u32 entry_count` + 5-byte entries — **exactly** `4 + 5 × actual
    /// entries` bytes, no zero padding) and the chunk-header CRC in place.
    /// When the reservation was larger than the actual index, the file tail
    /// (GOP stream) is compacted forward and the file truncated, so the
    /// first GOP always starts immediately at the ZIDX chunk's end — no
    /// padding bytes in or after the ZIDX chunk. Then back-patches the
    /// ZMBC header's `gop_count` u24 field (content offset 0x1D, file
    /// offset 0x29) with the actual GOP count — the header was written
    /// with 0 before the GOP count was known — plus its chunk CRC. Seeks
    /// back to EOF afterwards so appended chunks (META after the GOPs)
    /// land after the GOP stream.
    ///
    /// Returns the number of padding bytes compacted away from the
    /// reservation (`0` when the reservation was exact — the common case
    /// since `streaming::reserved_zidx_entries` sizes it from the known
    /// GOP layout). The caller can surface this in the `--report` HTML
    /// as an encode-time note: a nonzero value means the input's frame
    /// count was estimated (no exact `nb_frames`), so the reservation
    /// was sized as an upper bound and the tail had to be moved.
    pub(crate) fn finalize(&mut self, buf: &mut BufWriter<File>) -> Result<u64, String> {
        if !self.emit {
            return Ok(0);
        }
        self.flush_pending_gop();

        let reserved_len = ZIDX_AT_START_COUNT_SIZE
            + self.reserved_entries as usize * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
        if self.entries.len() > self.reserved_entries as usize {
            return Err(format!(
                "index reservation exceeded: {} GOP entries > reserved {} \
                 (re-encode with a smaller --keyframe-interval)",
                self.entries.len(),
                self.reserved_entries
            ));
        }
        // §E.7 defensive invariant (mirror of the wasm encoder's
        // `check_gop_count_invariant`): when every input had an EXACT frame
        // count, the reservation is the exact GOP layout, so the written
        // entry count must equal it. An under-written index means the
        // reservation and the GOP seal sites have drifted apart — fail
        // loudly instead of silently compacting a tail that was never
        // supposed to be reserved. (Estimate-only inputs legitimately
        // reserve a +1-GOP margin and reach the compaction path below.)
        if self.reservation_exact && self.entries.len() != self.reserved_entries as usize {
            return Err(format!(
                "index reservation invariant violated: wrote {} GOP entries but reserved {} \
                 for exact frame counts — the reservation and the GOP seal sites must agree \
                 (encode bug)",
                self.entries.len(),
                self.reserved_entries
            ));
        }
        // Build the exact content: u32 entry_count + 5-byte entries — no
        // padding to the reserved size.
        let actual_len =
            ZIDX_AT_START_COUNT_SIZE + self.entries.len() * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
        let mut content = vec![0u8; actual_len];
        content[..4].copy_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for (i, entry) in self.entries.iter().enumerate() {
            let off = ZIDX_AT_START_COUNT_SIZE + i * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
            content[off..off + 4].copy_from_slice(&entry.keyframe_block_size.to_le_bytes());
            content[off + 4] = entry.frame_count.min(u8::MAX as u16) as u8;
        }
        let crc = compute_chunk_crc(&content);
        let header = ChunkHeader {
            name: *b"ZIDX",
            length: actual_len as u32,
            crc32c: crc,
        };
        buf.flush()
            .map_err(|e| format!("flush before index rewrite: {e}"))?;
        buf.seek(SeekFrom::Start(
            self.zidx_content_offset
                .saturating_sub(CHUNK_HEADER_SIZE as u64),
        ))
        .map_err(|e| format!("seek to reserved ZIDX chunk: {e}"))?;
        header
            .write(&mut *buf)
            .map_err(|e| format!("write index chunk header: {e}"))?;
        buf.write_all(&content)
            .map_err(|e| format!("write index content: {e}"))?;
        buf.flush()
            .map_err(|e| format!("flush after index rewrite: {e}"))?;

        // ── Compact the tail when the reservation was larger ─────────
        // The GOPs were written right after the (oversized) reservation.
        // Move them forward by `gap` and truncate, so no zero padding sits
        // in or after the ZIDX chunk. The move is forward-ordered (dst <
        // src), so it never overwrites unread data. The BufWriter is
        // flushed and idle; a second read+write handle on the same path
        // does the copy, then the BufWriter re-seeks below.
        let gap = reserved_len.saturating_sub(actual_len);
        if gap > 0 {
            let src = self.zidx_content_offset + reserved_len as u64;
            let mut io = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.output_path)
                .map_err(|e| format!("open {} for ZIDX compaction: {e}", self.output_path))?;
            let file_len = io
                .metadata()
                .map_err(|e| format!("stat {} for ZIDX compaction: {e}", self.output_path))?
                .len();
            let mut pos = src;
            let mut chunk = vec![0u8; 1 << 20];
            while pos < file_len {
                let n = ((file_len - pos) as usize).min(chunk.len());
                io.seek(SeekFrom::Start(pos))
                    .map_err(|e| format!("ZIDX compaction seek (read {pos}): {e}"))?;
                io.read_exact(&mut chunk[..n])
                    .map_err(|e| format!("ZIDX compaction read @ {pos}: {e}"))?;
                io.seek(SeekFrom::Start(pos - gap as u64)).map_err(|e| {
                    format!("ZIDX compaction seek (write {}): {e}", pos - gap as u64)
                })?;
                io.write_all(&chunk[..n])
                    .map_err(|e| format!("ZIDX compaction write @ {}: {e}", pos - gap as u64))?;
                pos += n as u64;
            }
            io.set_len(file_len - gap as u64)
                .map_err(|e| format!("ZIDX compaction truncate: {e}"))?;
            eprintln!(
                "[zmbc-encoder] ZIDX: wrote {} entries ({} bytes), compacted {gap} padding byte(s)",
                self.entries.len(),
                actual_len
            );
        }
        // Exact reservation (the common path) prints nothing — the return
        // value carries the 0 to the caller for the --report note.

        // ── Back-patch the ZMBC header's gop_count u24 field ──────────
        // Header content offset 0x1D (file offset 0x29 = 12 + 0x1D), then
        // recompute the ZMBC chunk CRC from the patched header content.
        let gop_count = self.entries.len() as u32;
        let mut header_content = self.header_content;
        header_content[0x1D..0x20].copy_from_slice(&[
            (gop_count & 0xFF) as u8,
            ((gop_count >> 8) & 0xFF) as u8,
            ((gop_count >> 16) & 0xFF) as u8,
        ]);
        let header_crc = crc32c_append(0, &header_content);
        buf.seek(SeekFrom::Start(0x29))
            .map_err(|e| format!("seek to header gop_count: {e}"))?;
        buf.write_all(&header_content[0x1D..0x20])
            .map_err(|e| format!("write header gop_count: {e}"))?;
        buf.seek(SeekFrom::Start(8))
            .map_err(|e| format!("seek to ZMBC chunk CRC: {e}"))?;
        buf.write_all(&header_crc.to_le_bytes())
            .map_err(|e| format!("write header CRC: {e}"))?;
        buf.flush()
            .map_err(|e| format!("flush after header back-patch: {e}"))?;

        // Back to EOF so any appended chunks (e.g. META after the GOPs)
        // land after the GOP stream.
        buf.seek(SeekFrom::End(0))
            .map_err(|e| format!("seek to EOF after index rewrite: {e}"))?;
        Ok(gap as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::BufWriter;
    use zmbc_core::chunk::{write_chunk, CHUNK_HEADER_SIZE};
    use zmbc_core::{IndexEntry, ZIDX_AT_START_COUNT_SIZE};

    /// ZMBC header chunk end: 12-byte chunk header + (36-byte header − 4
    /// MAGIC bytes) = the fixed FIRST_GOP_OFFSET.
    fn first_gop_offset() -> u64 {
        (CHUNK_HEADER_SIZE + zmbc_core::HEADER_SIZE - 4) as u64
    }

    /// §E.7: an oversized ZIDX reservation must be rewritten at its exact
    /// size and the tail compacted — no zero padding in or after ZIDX.
    #[test]
    fn finalize_writes_exact_zidx_and_compacts_padding() {
        let dir = std::env::temp_dir().join("zmbc-footer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("compact.zmbc");
        let path_str = path.to_string_lossy().into_owned();

        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        // Fake ZMBC header chunk (32-byte content).
        write_chunk(&mut writer, b"ZMBC", &vec![0u8; zmbc_core::HEADER_SIZE - 4]).unwrap();

        let header_seed = [0u8; zmbc_core::HEADER_SIZE];
        let mut footer = FooterIndexTracker::new(header_seed, true, &path_str);
        // Reserve 10 entries — far more than the 3 GOPs we will write.
        // Simulates an estimate-only input (oversized reservation is the
        // legitimate compaction path), so reservation_exact = false.
        footer
            .reserve_index_at_start(&mut writer, 10, false)
            .unwrap();
        assert_eq!(
            footer.zidx_content_offset,
            first_gop_offset() + CHUNK_HEADER_SIZE as u64
        );

        // Write 3 GOP chunks of 30 content bytes each (0xAA filler),
        // with matching index entries (chunk-wrapped sizes).
        let gop_chunk_size = CHUNK_HEADER_SIZE as u32 + 30;
        for _ in 0..3u8 {
            footer.entries.push(IndexEntry {
                keyframe_block_size: gop_chunk_size,
                frame_count: 5,
            });
            footer.recorded_frame_count += 5;
            write_chunk(&mut writer, b"GOP\0", &vec![0xAAu8; 30]).unwrap();
        }
        // The return value is the number of padding bytes compacted:
        // reserved 10 entries (4 + 50 = 54) vs 3 actual (4 + 15 = 19) → 35.
        let compacted = footer.finalize(&mut writer).unwrap();
        writer.flush().unwrap();
        assert_eq!(compacted, 35, "finalize returns the compacted gap");

        let data = std::fs::read(&path).unwrap();
        let first_gop = first_gop_offset() as usize;

        // ZIDX chunk at FIRST_GOP_OFFSET, EXACT length (4 + 3×5 = 19).
        assert_eq!(&data[first_gop..first_gop + 4], b"ZIDX");
        let zidx_len = u32::from_le_bytes(data[first_gop + 4..first_gop + 8].try_into().unwrap());
        assert_eq!(zidx_len, 19, "ZIDX chunk must be exact size, no padding");

        // Content: count=3 + 3 entries, and the tail of the content is a
        // real entry (non-zero frame count) — not zero padding.
        let content = &data[first_gop + 12..first_gop + 12 + 19];
        let count = u32::from_le_bytes(content[0..4].try_into().unwrap());
        assert_eq!(count, 3);
        assert_ne!(content[18], 0, "last ZIDX byte is entry data, not padding");

        // First GOP must start IMMEDIATELY after the ZIDX chunk.
        let gop_start = first_gop + 12 + 19;
        assert_eq!(&data[gop_start..gop_start + 4], b"GOP\0");
        // File must end exactly at the last GOP's end (truncated — the 35
        // unused reservation bytes are gone).
        let expected_end = gop_start + 3 * (CHUNK_HEADER_SIZE + 30);
        assert_eq!(
            data.len(),
            expected_end,
            "file truncated to GOP stream end, no trailing padding"
        );

        // The GOP chunks must tile the file with no gaps: walk chunk
        // headers from gop_start and land exactly on EOF. Any leftover
        // zero padding between ZIDX and the GOP stream would break the
        // walk (the first chunk would not be at gop_start).
        let mut pos = gop_start;
        let mut seen = 0;
        while pos < expected_end {
            assert_eq!(&data[pos..pos + 4], b"GOP\0", "chunk @ {pos} is GOP");
            let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap());
            pos += CHUNK_HEADER_SIZE as usize + len as usize;
            seen += 1;
        }
        assert_eq!(pos, expected_end, "chunk walk lands exactly on EOF");
        assert_eq!(seen, 3);

        // Round-trip: parse_from_start sees 3 entries and gop_base exactly
        // at the first GOP chunk.
        let mut cursor = std::io::Cursor::new(&data);
        let idx =
            zmbc_core::ZmbcIndex::parse_from_start(&mut cursor, 0, 0, data.len() as u64).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.gop_base, gop_start as u64);
        assert_eq!(idx.stream_end(), expected_end as u64);
    }

    /// A chunk appended AFTER finalize (e.g. `"META"`) must land at the
    /// post-compaction EOF — `finalize` seeks back to End(0), not to the
    /// old (oversized) reservation end.
    #[test]
    fn append_after_finalize_lands_at_compacted_eof() {
        let dir = std::env::temp_dir().join("zmbc-footer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("append-meta.zmbc");
        let path_str = path.to_string_lossy().into_owned();

        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        write_chunk(&mut writer, b"ZMBC", &vec![0u8; zmbc_core::HEADER_SIZE - 4]).unwrap();

        let header_seed = [0u8; zmbc_core::HEADER_SIZE];
        let mut footer = FooterIndexTracker::new(header_seed, true, &path_str);
        footer
            .reserve_index_at_start(&mut writer, 10, false)
            .unwrap(); // oversized, estimate-only
        let gop_chunk_size = CHUNK_HEADER_SIZE as u32 + 30;
        for _ in 0..3u8 {
            footer.entries.push(IndexEntry {
                keyframe_block_size: gop_chunk_size,
                frame_count: 5,
            });
            footer.recorded_frame_count += 5;
            write_chunk(&mut writer, b"GOP\0", &vec![0xAAu8; 30]).unwrap();
        }
        footer.finalize(&mut writer).unwrap();
        // META appended after finalize.
        write_chunk(&mut writer, b"META", b"title=Hi\0").unwrap();
        writer.flush().unwrap();

        let data = std::fs::read(&path).unwrap();
        let first_gop = first_gop_offset() as usize;
        let zidx_len = u32::from_le_bytes(data[first_gop + 4..first_gop + 8].try_into().unwrap());
        assert_eq!(zidx_len, 19); // exact — compaction ran
        let gop_end = first_gop + 12 + zidx_len as usize + 3 * (CHUNK_HEADER_SIZE + 30);
        // META must start exactly at the GOP stream end — no padding
        // between the last GOP and META.
        assert_eq!(&data[gop_end..gop_end + 4], b"META");
        assert_eq!(data.len(), gop_end + CHUNK_HEADER_SIZE + 9);
    }

    /// No-compaction path: when the reservation is exact, the file layout
    /// is unchanged (no compaction runs, no truncation needed).
    #[test]
    fn finalize_exact_reservation_has_no_gap() {
        let dir = std::env::temp_dir().join("zmbc-footer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("exact.zmbc");
        let path_str = path.to_string_lossy().into_owned();

        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        write_chunk(&mut writer, b"ZMBC", &vec![0u8; zmbc_core::HEADER_SIZE - 4]).unwrap();

        let header_seed = [0u8; zmbc_core::HEADER_SIZE];
        let mut footer = FooterIndexTracker::new(header_seed, true, &path_str);
        // Exact reservation (3 GOPs for 3 written) — arms the invariant.
        footer.reserve_index_at_start(&mut writer, 3, true).unwrap();
        for i in 0..3u8 {
            footer.entries.push(IndexEntry {
                keyframe_block_size: CHUNK_HEADER_SIZE as u32 + 30 + i as u32,
                frame_count: 5,
            });
            footer.recorded_frame_count += 5;
            write_chunk(&mut writer, b"GOP\0", &vec![0xAAu8; 30]).unwrap();
        }
        footer.finalize(&mut writer).unwrap();
        writer.flush().unwrap();

        let data = std::fs::read(&path).unwrap();
        let first_gop = first_gop_offset() as usize;
        assert_eq!(&data[first_gop..first_gop + 4], b"ZIDX");
        let zidx_len = u32::from_le_bytes(data[first_gop + 4..first_gop + 8].try_into().unwrap());
        assert_eq!(zidx_len, (ZIDX_AT_START_COUNT_SIZE + 3 * 5) as u32);
        let gop_start = first_gop + 12 + zidx_len as usize;
        assert_eq!(&data[gop_start..gop_start + 4], b"GOP\0");
        assert_eq!(data.len(), gop_start + 3 * (CHUNK_HEADER_SIZE + 30));
    }

    /// §E.7 defensive invariant (mirror of the wasm encoder's
    /// `check_gop_count_invariant`): an EXACT reservation must find the
    /// written entry count equal to the reserved one. An under-written
    /// index means the reservation and the GOP seal sites have drifted
    /// apart — fail loudly instead of silently compacting a tail that was
    /// never supposed to be reserved.
    #[test]
    fn finalize_exact_reservation_rejects_under_written_entries() {
        let dir = std::env::temp_dir().join("zmbc-footer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drift.zmbc");
        let path_str = path.to_string_lossy().into_owned();

        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        write_chunk(&mut writer, b"ZMBC", &vec![0u8; zmbc_core::HEADER_SIZE - 4]).unwrap();

        let header_seed = [0u8; zmbc_core::HEADER_SIZE];
        let mut footer = FooterIndexTracker::new(header_seed, true, &path_str);
        // Exact reservation for 3 GOPs (e.g. 40 frames @ interval 15)…
        footer.reserve_index_at_start(&mut writer, 3, true).unwrap();
        // …but only 2 GOPs get sealed — the drift the invariant catches.
        for _ in 0..2u8 {
            footer.entries.push(IndexEntry {
                keyframe_block_size: CHUNK_HEADER_SIZE as u32 + 30,
                frame_count: 5,
            });
            footer.recorded_frame_count += 5;
            write_chunk(&mut writer, b"GOP\0", &vec![0xAAu8; 30]).unwrap();
        }
        let err = footer.finalize(&mut writer).unwrap_err();
        assert!(err.contains("invariant"), "{err}");
        assert!(err.contains("wrote 2 GOP entries but reserved 3"), "{err}");
    }

    /// An EXACT reservation that OVER-writes must hit the pre-existing
    /// overflow guard (the actionable "re-encode with a smaller interval"
    /// message), not the new under-write invariant — pins the guard
    /// ordering in `finalize`.
    #[test]
    fn finalize_exact_reservation_overflow_hits_legacy_guard() {
        let dir = std::env::temp_dir().join("zmbc-footer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("overflow-exact.zmbc");
        let path_str = path.to_string_lossy().into_owned();

        let file = File::create(&path).unwrap();
        let mut writer = BufWriter::new(file);
        write_chunk(&mut writer, b"ZMBC", &vec![0u8; zmbc_core::HEADER_SIZE - 4]).unwrap();

        let header_seed = [0u8; zmbc_core::HEADER_SIZE];
        let mut footer = FooterIndexTracker::new(header_seed, true, &path_str);
        footer.reserve_index_at_start(&mut writer, 2, true).unwrap();
        for _ in 0..3u8 {
            footer.entries.push(IndexEntry {
                keyframe_block_size: CHUNK_HEADER_SIZE as u32 + 30,
                frame_count: 5,
            });
            footer.recorded_frame_count += 5;
            write_chunk(&mut writer, b"GOP\0", &vec![0xAAu8; 30]).unwrap();
        }
        let err = footer.finalize(&mut writer).unwrap_err();
        assert!(err.contains("index reservation exceeded"), "{err}");
        assert!(!err.contains("invariant"), "{err}");
    }
}
