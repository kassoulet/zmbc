use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};

use crc32c::crc32c_append;
use zmbc_core::chunk::{compute_chunk_crc, write_chunk, ChunkHeader, CHUNK_HEADER_SIZE};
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
/// sentinel), then rewritten in place by [`Self::finalize`] once all GOPs
/// are on disk. The reserved length stays in the chunk header so the first
/// GOP never moves; extra reserved bytes are zero padding.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
pub(crate) struct FooterIndexTracker {
    pub(crate) entries: Vec<IndexEntry>,
    /// True if the user passed `--no-footer-index`.
    emit: bool,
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
    /// the 32-byte header content (36-byte header minus 4-byte
    /// MAGIC) serialized at write time with frame_count=0. Used by
    /// `reconcile_written_frame_count` to recompute the ZMBC chunk CRC
    /// after the frame_count back-patch without needing to re-read the
    /// file (which requires read access that `File::create()` doesn't
    /// grant).
    header_content: [u8; 32],
}

impl FooterIndexTracker {
    pub(crate) fn new(header_bytes: [u8; zmbc_core::HEADER_SIZE], emit: bool) -> Self {
        let mut header_content = [0u8; 32];
        header_content.copy_from_slice(&header_bytes[4..]); // strip MAGIC
        Self {
            entries: Vec::new(),
            emit,
            reserved_entries: 0,
            zidx_content_offset: 0,
            current_gop_size: 0,
            current_gop_frame_count: 0,
            has_pending: false,
            recorded_frame_count: 0,
            header_content,
        }
    }

    /// §E.7: reserve a fixed-size ZIDX chunk right after the ZMBC header.
    ///
    /// Writes a placeholder chunk header (length = `4 + 5 × reserved_entries`,
    /// CRC placeholder) followed by that many zero bytes. The caller must
    /// invoke this immediately after writing the ZMBC header chunk, before
    /// any GOP chunks. `finalize` later seeks back and rewrites the content
    /// (real entry count + 5-byte entries) and the header CRC in place;
    /// the chunk length stays at the reserved size so GOP offsets are
    /// unaffected.
    pub(crate) fn reserve_index_at_start(
        &mut self,
        buf: &mut BufWriter<File>,
        reserved_entries: u32,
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

    /// Write the final index array and back-patch the header's GOP count.
    ///
    /// §E.7: seeks back to the reserved ZIDX chunk and rewrites the content
    /// (`u32 entry_count` + 5-byte entries, zero-padded to the reserved
    /// size) and the chunk-header CRC in place, then back-patches the
    /// ZMBC header's `gop_count` u24 field (content offset 0x1D, file
    /// offset 0x29) with the actual GOP count — the header was written
    /// with 0 before the GOP count was known — plus its chunk CRC. Seeks
    /// back to EOF afterwards so appended chunks (META after the GOPs)
    /// land after the GOP stream. The ZIDX chunk length field is left at
    /// the reserved size so the first GOP never moves.
    pub(crate) fn finalize(&mut self, buf: &mut BufWriter<File>) -> Result<(), String> {
        if !self.emit {
            return Ok(());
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
        // Build content: u32 entry_count + 5-byte entries, zero-padded
        // to the reserved size.
        let mut content = vec![0u8; reserved_len];
        content[..4].copy_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for (i, entry) in self.entries.iter().enumerate() {
            let off = ZIDX_AT_START_COUNT_SIZE + i * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
            content[off..off + 4].copy_from_slice(&entry.keyframe_block_size.to_le_bytes());
            content[off + 4] = entry.frame_count.min(u8::MAX as u16) as u8;
        }
        let crc = compute_chunk_crc(&content);
        let header = ChunkHeader {
            name: *b"ZIDX",
            length: reserved_len as u32,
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
        Ok(())
    }
}
