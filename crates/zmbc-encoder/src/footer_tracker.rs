use std::fs::File;
use std::io::{BufWriter, Write};

use crc32c::crc32c_append;
use zmbc_core::chunk::{write_chunk, CHUNK_HEADER_SIZE};
use zmbc_core::{GopBlock, IndexEntry};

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

    // Seek back to EOF for the footer append that follows.
    writer
        .seek(std::io::SeekFrom::End(0))
        .map_err(|e| format!("seek to EOF: {e}"))?;

    Ok(actual)
}

// ── Footer index tracker (writer-side) ─────────────────────────────────────

/// Tracks per-GOP byte offsets for the seek index. Appends a fourcc-wrapped
/// `"ZIDX"` chunk to the file once the caller has finished writing all GOPs
///. The chunk content is `M` u32 LE entries + a 4-byte `"ZMBC"`
/// sentinel.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
pub(crate) struct FooterIndexTracker {
    pub(crate) entries: Vec<IndexEntry>,
    /// True if the user passed `--no-footer-index`.
    emit: bool,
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
            current_gop_size: 0,
            current_gop_frame_count: 0,
            has_pending: false,
            recorded_frame_count: 0,
            header_content,
        }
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
        self.current_gop_frame_count = self.current_gop_frame_count.saturating_add(1).min(u16::MAX);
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

    /// Append a fourcc-wrapped `"ZIDX"` chunk containing the index array
    /// and a 4-byte `"ZMBC"` sentinel. The chunk's CRC-32C covers
    /// the entire content (index entries + sentinel).
    ///
    /// The header's `FLAG_FOOTER_INDEX_PRESENT` bit is already set in the
    /// on-disk header from the start of the write — no post-write seek-back
    /// is needed.
    pub(crate) fn finalize(&mut self, buf: &mut BufWriter<File>) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        self.flush_pending_gop();

        // Build index content: M × 8-byte entries (`u32 size | u16
        // frame_count | u16 reserved`) + 4-byte ZMBC sentinel. The
        // header's FLAG_INDEX_FRAME_COUNTS bit is set by the encoder
        // (build_header/emit_footer call sites) so readers parse with
        // the 8-byte stride.
        let content_len = self.entries.len() * 8 + 4;
        let mut content = Vec::with_capacity(content_len);
        for entry in &self.entries {
            content.extend_from_slice(&entry.keyframe_block_size.to_le_bytes());
            content.extend_from_slice(&entry.frame_count.to_le_bytes());
            content.extend_from_slice(&0u16.to_le_bytes()); // reserved
        }
        content.extend_from_slice(b"ZMBC"); // sentinel

        write_chunk(buf, b"ZIDX", &content).map_err(|e| format!("write index chunk: {e}"))?;
        Ok(())
    }
}
