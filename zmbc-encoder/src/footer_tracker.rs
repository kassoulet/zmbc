use std::fs::File;
use std::io::{BufWriter, Write};

use crc32c::crc32c_append;
use zmbc_core::{FrameBlock, GopBlock, IndexEntry, Trailer};

/// Re-derive the whole-stream CRC-32C from a fresh read of `path`.
///
/// The CRC domain is `header || each_container_block_serialized_bytes`
/// per SPEC §2 — same as what `FooterIndexTracker` accumulates at
/// write time. current GOP-atomic, `read_container_block` dispatches between
/// legacy per-frame `FrameBlock`s and O.9b `GopBlock`s based on the
/// `GOP_BLOCK` bit of byte 0. Each block is serialised back to its
/// canonical wire bytes via its `write()` method. Any silent
/// corruption in the per-block data surfaces as a per-block CRC
/// mismatch, not as a silent whole-stream CRC drift.
///
/// If the file ends with a 16-byte trailer (last 4 bytes = `"ZIDX"`),
/// the trailer's `index_start` field is used as the stream-end
/// boundary so the Index Array + Trailer bytes are NOT fed into the
/// CRC accumulator. The CRC domain is strictly the header + container
/// blocks; the footer is metadata about the stream, not part of it.
pub(crate) fn compute_stream_crc_via_walk(path: &str) -> Result<u32, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| format!("open: {e}"))?;
    let file_size = file.metadata().map_err(|e| format!("metadata: {e}"))?.len();

    // Read the header.
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek to start: {e}"))?;
    let mut header_bytes = [0u8; zmbc_core::HEADER_SIZE];
    file.read_exact(&mut header_bytes)
        .map_err(|e| format!("read header: {e}"))?;
    let mut crc = crc32c::crc32c(&header_bytes);

    // Determine the end of the frame block stream. If a 16-byte
    // trailer is present at EOF, the frame blocks end at
    // `index_start` (where the Index Array begins). Otherwise, they
    // go to EOF.
    let mut stream_end = file_size;
    if file_size >= zmbc_core::HEADER_SIZE as u64 + zmbc_core::TRAILER_SIZE as u64 {
        file.seek(SeekFrom::End(-(zmbc_core::TRAILER_SIZE as i64)))
            .map_err(|e| format!("seek to trailer: {e}"))?;
        let mut trailer_bytes = [0u8; zmbc_core::TRAILER_SIZE];
        file.read_exact(&mut trailer_bytes)
            .map_err(|e| format!("read trailer: {e}"))?;
        if trailer_bytes.ends_with(&zmbc_core::FOOTER_MAGIC)
            || trailer_bytes.ends_with(&zmbc_core::FOOTER_MAGIC_ZSTD)
        {
            // Parse index_start from the trailer's first 8 bytes
            // (LE u64). The frame block stream ends there; the
            // Index Array and Trailer are NOT part of the CRC
            // domain per FORMAT §2.
            let index_start = u64::from_le_bytes(
                trailer_bytes[0..8]
                    .try_into()
                    .expect("trailer index_start slice is 8 bytes"),
            );
            stream_end = index_start;
        }
    }

    // Read frame blocks from HEADER_SIZE to stream_end. Post-O.9b, the
    // stream may contain both FrameBlocks (pre-O.9b) and GopBlocks (O.9b).
    // `read_container_block` dispatches on the GOP_BLOCK bit of byte 0.
    //
    // `read_container_block` requires `Read + Seek` (it peeks byte 0 and
    // pushes back). `Take<File>` doesn't implement Seek, so we read all
    // frame bytes into memory and wrap with Cursor.
    file.seek(SeekFrom::Start(zmbc_core::HEADER_SIZE as u64))
        .map_err(|e| format!("seek to frames: {e}"))?;
    let frame_bytes = stream_end.saturating_sub(zmbc_core::HEADER_SIZE as u64);
    let mut frame_data = vec![0u8; frame_bytes as usize];
    file.read_exact(&mut frame_data)
        .map_err(|e| format!("read frame data: {e}"))?;
    let mut cursor = std::io::Cursor::new(frame_data);

    // Offset 0x1F per the header wire layout (`zmbc-core/src/header.rs`
    // doc comment) — only the raw byte is available here, not a parsed
    // `ZmbzHeader`, so the §6.35 disjunction is re-derived by hand.
    let expect_time_audio =
        zmbc_core::HeaderFlags::from_byte(header_bytes[0x1F]).has_per_gop_time_audio_block();

    let mut block_index: u64 = 0;
    loop {
        match zmbc_core::read_container_block(
            &mut cursor,
            block_index,
            u64::MAX as usize,
            expect_time_audio,
        ) {
            Ok(Some(block)) => {
                let mut block_bytes = Vec::new();
                match &block {
                    zmbc_core::ContainerBlock::Frame(f) => f
                        .write(&mut block_bytes)
                        .map_err(|e| format!("serialize FrameBlock {block_index}: {e}")),
                    zmbc_core::ContainerBlock::Gop(g) => g
                        .write(&mut block_bytes)
                        .map_err(|e| format!("serialize GopBlock {block_index}: {e}")),
                    _ => Err(format!("unknown ContainerBlock variant at {block_index}")),
                }?;
                crc = crc32c_append(crc, &block_bytes);
                block_index += 1;
            }
            Ok(None) => break,
            Err(e) => return Err(format!("read block {block_index}: {e}")),
        }
    }
    Ok(crc)
}

// ── Frame-count reconciliation (R.11) ────────────────────────────────────

/// Assert `footer.entries.len() == declared` and, if they disagree (should
/// never happen in the current code but guards against future bugs),
/// back-patch the on-disk header's `frame_count` field at offset `0x1B`
/// and recompute the stream CRC from the now-patched file.
///
/// When the footer tracker was constructed with `emit = false` its
/// entries vec stays empty — there is nothing to reconcile, and the
/// header's `frame_count` is always the declared value.
pub(crate) fn reconcile_written_frame_count(
    writer: &mut BufWriter<File>,
    output_path: &str,
    footer: &mut FooterIndexTracker,
    declared: u32,
) -> Result<u32, String> {
    use std::io::Seek;
    // Flush any in-flight GOP so the CRC table is in its final state
    // (the CRC domain is header + all frame blocks; the index array
    // and trailer come later).
    footer.flush_pending_gop();
    let actual = footer.recorded_frame_count;
    // **Why the `!footer.emit` short-circuit is gone:** the old code was
    //
    //     if !footer.emit { return Ok(declared); }
    //
    // which assumed "no footer → no need to touch the header". That's
    // wrong: the 40-byte ZMBC header's `frame_count` field is read by
    // `SeekableZmbcReader::seek_to_frame` regardless of whether a
    // footer index is present, and an incorrect `frame_count = 0` on
    // disk panics the bound-check. So even the streaming path with
    // `--no-footer-index` MUST patch the header when the streaming
    // sentinel `0` was stamped upfront. Skip the patch only when
    // `actual == declared` — that's the legacy `--input` paths
    // (which already pre-stamped the correct count).
    if actual == declared {
        return Ok(declared);
    }

    eprintln!(
        "[zmbc-encoder] warning: header frame_count={declared} disagrees with actual \
         {actual} frames written; back-patching header",
    );

    // Flush buffered writes so the on-disk file is up to date, then
    // seek to the frame_count field in the header (u32 LE at 0x1B).
    writer
        .flush()
        .map_err(|e| format!("flush before back-patch: {e}"))?;
    writer
        .seek(std::io::SeekFrom::Start(0x1B))
        .map_err(|e| format!("seek to header frame_count: {e}"))?;
    writer
        .write_all(&actual.to_le_bytes())
        .map_err(|e| format!("write corrected frame_count: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("flush after back-patch: {e}"))?;

    // Seek back to EOF for the footer append that follows.
    writer
        .seek(std::io::SeekFrom::End(0))
        .map_err(|e| format!("seek to EOF: {e}"))?;

    // Recompute the whole-stream CRC from the now-patched file (the
    // old CRC was seeded against the original header bytes, which have
    // changed). `compute_stream_crc_via_walk` opens its own `File`
    // handle and reads through the footer-detection boundary.
    footer.stream_crc = compute_stream_crc_via_walk(output_path)?;
    Ok(actual)
}

// ── Footer index tracker (writer-side) ─────────────────────────────────────

/// Tracks per-frame byte offsets, keyframe classification, and the running
/// whole-stream CRC-32C while frames stream past the BufWriter. Appends
/// the Index Array + Trailer to the file once the caller has finished
/// writing all frames, then seeks back to flip the header's footer-index
/// bit.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
pub(crate) struct FooterIndexTracker {
    pub(crate) entries: Vec<IndexEntry>,
    pub(crate) stream_crc: u32,
    /// True if the user passed `--no-footer-index`.
    emit: bool,
    /// Accumulated `keyframe_block_size` for the current GOP (in bytes).
    /// Pushed into `entries` when the next GOP begins.
    current_gop_size: u32,
    /// True once we have recorded at least one frame (so there is a GOP to
    /// flush on the next keyframe boundary or in `finalize`).
    has_pending: bool,
    /// Number of `record` calls made (equals the number of frames written).
    /// Used by `reconcile_written_frame_count` instead of `entries.len()`
    /// because entries are now per-GOP, not per-frame.
    pub(crate) recorded_frame_count: u32,
}

impl FooterIndexTracker {
    pub(crate) fn new(header_bytes: [u8; zmbc_core::HEADER_SIZE], emit: bool) -> Self {
        Self {
            entries: Vec::new(),
            stream_crc: if emit {
                crc32c::crc32c(&header_bytes)
            } else {
                0
            },
            emit,
            current_gop_size: 0,
            has_pending: false,
            recorded_frame_count: 0,
        }
    }

    /// Capture one frame's position + update the CRC-32C over its
    /// serialized bytes. Must be called **BEFORE** the frame is written
    /// to the BufWriter so the captured offset is the START of the
    /// block (not the end). The `buf.flush()` call drains any
    /// previously-buffered block so `metadata().len()` reflects the
    /// on-disk position where the next block will land.
    ///
    /// The CRC computation serialises the block to a private `Vec` —
    /// independent of the file position — so the CRC domain is
    /// `header || each_frame_block_bytes` regardless of call order.
    /// Push the in-flight GOP accumulation into `self.entries` (if any).
    pub(crate) fn flush_pending_gop(&mut self) {
        if self.has_pending {
            self.entries.push(IndexEntry {
                keyframe_block_size: self.current_gop_size,
            });
            self.current_gop_size = 0;
            self.has_pending = false;
        }
    }

    #[allow(dead_code)]
    pub(crate) fn record(
        &mut self,
        _buf: &mut BufWriter<File>,
        block: &FrameBlock,
        is_keyframe: bool,
    ) -> Result<(), String> {
        // **Why the `recorded_frame_count += 1` lives BEFORE the `!emit`
        // early-return:** the reconciler in
        // `reconcile_written_frame_count` reads this counter as the actual
        // frame count regardless of whether the footer index is being emitted.
        // Pre-O.9a this bump lived inside the `if self.emit` branch -- which
        // left `recorded_frame_count = 0` for any `--no-footer-index` encode
        // and caused the reconciler to short-circuit to `Ok(0)` or wrongly
        // back-patch `frame_count = 0`. CRC + entries bookkeeping IS still
        // gated on `emit`, but the count tracker is a header-reconciliation
        // concern, not a footer-only concern.
        self.recorded_frame_count += 1;
        if !self.emit {
            return Ok(());
        }
        // Serialise the block to measure its byte size (for the GOP
        // accumulator) and to update the stream CRC.  We do this
        // independently of the output writer because the caller will
        // also call `block.write` later.
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize block for CRC: {e}"))?;
        let block_size = block_bytes.len() as u32;
        self.stream_crc = crc32c_append(self.stream_crc, &block_bytes);

        // On a keyframe boundary, flush the completed GOP into the index.
        if is_keyframe && self.has_pending {
            self.flush_pending_gop();
        }

        self.current_gop_size += block_size;
        self.has_pending = true;

        Ok(())
    }

    /// Record one [`GopBlock`] for the current GOP-atomic wire format: serialize
    /// the block to a private `Vec` (independent of the file position)
    /// so the CRC-32C domain stays `header || every GopBlock`. Push one
    /// [`IndexEntry`] per GOP (the entry stores the on-disk byte size of
    /// the entire GopBlock — 32-byte lead-in + gop_video_payload +
    /// gop_audio_payload). `recorded_frame_count` is incremented by
    /// `block.frame_count` (one GOP may carry varying K frames, e.g. the
    /// trailing GOP of a non-multiple-of-K total).
    pub(crate) fn record_gop_block(&mut self, block: &GopBlock) -> Result<(), String> {
        // **Why the bump lives BEFORE the `!emit` early-return:** see the
        // parallel comment on `fn record` above. The counter tracks the
        // actual number of frames written, which is a header-reconciliation
        // concern (every on-disk file must have a correct `frame_count`
        // regardless of `--no-footer-index`); CRC + entries bookkeeping IS
        // still gated on `emit`.
        self.recorded_frame_count += block.frame_count as u32;
        if !self.emit {
            return Ok(());
        }
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize GopBlock for CRC: {e}"))?;
        self.stream_crc = crc32c_append(self.stream_crc, &block_bytes);
        let block_size = block_bytes.len() as u32;
        self.entries.push(IndexEntry {
            keyframe_block_size: block_size,
        });
        Ok(())
    }
    /// Append the Index Array + Trailer (if `emit` was true). The
    /// header's `FLAG_FOOTER_INDEX_PRESENT` bit is **already set** in
    /// the on-disk header from the start of the write — the caller
    /// (e.g. `run_encode_from_flat`) bakes the correct `flags` byte
    /// into the `ZmbcHeader` before `header.write`, which keeps the
    /// stream CRC aligned with the verifier's CRC domain. No
    /// post-write seek-back is needed.
    ///
    /// The previous design patched the header after the trailer was
    /// on disk, which silently desynced the writer's CRC (seeded
    /// against the unpatched header) from the verifier's CRC (read
    /// against the patched header). See `verify_against_trailer`
    /// for the regression test.
    pub(crate) fn finalize(&mut self, buf: &mut BufWriter<File>) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        self.flush_pending_gop();

        buf.flush()
            .map_err(|e| format!("flush before footer finalize: {e}"))?;
        let index_start = buf
            .get_ref()
            .metadata()
            .map_err(|e| format!("metadata: {e}"))?
            .len();

        for entry in &self.entries {
            entry
                .write(&mut *buf)
                .map_err(|e| format!("write index entry: {e}"))?;
        }
        Trailer::new(index_start, self.stream_crc)
            .write(&mut *buf)
            .map_err(|e| format!("write trailer: {e}"))?;
        Ok(())
    }
}
