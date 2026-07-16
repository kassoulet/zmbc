#![allow(clippy::doc_lazy_continuation)]
//! Random-access reader for `.zmbc` files — requires `Read + Seek` to
//! exploit the optional footer index (see [`crate::footer`]).
//!
//! Use [`SeekableZmbcReader::new`] when you have a file or byte source
//! that can seek; this will parse the header and (if present) the
//! footer seek index. Use [`SeekableZmbcReader::seek_to_frame`] to jump
//! straight to a target frame without re-decoding from frame 0.

use std::io::{BufReader, Read, Seek, SeekFrom};

use crate::container_block::{read_container_block, ContainerBlock};
use crate::decode::{DecodedFrame, ZmbzDecoder};
use crate::error::ZmbzError;
use crate::footer::ZmbzIndex;
use crate::frame::FrameFlags;
use crate::gop_block::{read_gop_block, GopTimeAudio};
use crate::header::ZmbzHeader;
use crate::FrameBlock;

/// Serialize any `ContainerBlock` back to its canonical wire bytes.
/// Used by the stream-CRC walker so the same integrity calculation
/// runs against legacy per-frame `Frame` and O.9b `Gop` variants uniformly.
///
/// **CRC-domain clarification (the asymmetry easy to flip).** The
/// per-GopBlock [`crate::GopBlock::gop_crc32c`] field has its CRC
/// taken over `(gop_video_payload ‖ gop_audio_payload)` ONLY — it
/// does NOT cover the 29-byte GopBlock lead-in. The per-file
/// `stream_crc32c` stamped in the trailer (and the value the walker
/// here recomputes) DOES cover every on-disk byte: the lead-in +
/// every gop_video_payload + every gop_audio_payload, in declared
/// order. The two CRCs live at different granularities; both are
/// required. A future maintainer touching this fn must keep the
/// walker domain equal to `[header || every block.write() bytes]`,
/// not `[header || every payload-only region]`, or every footer
/// `StreamChecksumMismatch` check will start red-lighting valid
/// files. Mirror of [`crate::gop_block::GopBlock::with_audio`]'s
/// CRC computation confirms the per-GopBlock `gop_crc32c` domain.
///
/// Inner errors are surfaced so the caller can return them as
/// [`ZmbzError::Io`] contexts to the user.
fn serialize_container_block_for_crc(
    block: &ContainerBlock,
    out: &mut Vec<u8>,
) -> Result<(), std::io::Error> {
    match block {
        ContainerBlock::Frame(f) => f.write(out),
        ContainerBlock::Gop(g) => g.write(out),
    }
    .map_err(|e| match e {
        ZmbzError::Io(inner) => inner,
        other => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{other}")),
    })
}

/// Random-access `.zmbc` reader backed by `Read + Seek`.
///
/// Construct with [`SeekableZmbcReader::new`] — that reads the header
/// and, when [`crate::header::FLAG_FOOTER_INDEX_PRESENT`] is set in
/// the header, also parses the footer index by seeking to the end of
/// the file. If the flag is clear, [`Self::index`] returns `None` and
/// [`Self::seek_to_frame`] returns [`ZmbzError::NoFooterIndex`].
///
/// O.9b support: `next_frame` and `seek_to_frame` dispatch on the
/// GOP_BLOCK bit of byte 0, so legacy per-frame files (per-frame) and O.9b
/// files (per-GOP-atomic) share the same interface. The CRC walker
/// in `new` and `seek_to_frame` walk the polymorphic
/// [`ContainerBlock`] enum and serialize each variant back to its
/// canonical wire bytes for the CRC calculation.
pub struct SeekableZmbcReader<R: Read + Seek> {
    header: ZmbzHeader,
    source: BufReader<R>,
    /// `Some(idx)` if the footer was parsed successfully —
    /// `None` for files without `FLAG_FOOTER_INDEX_PRESENT` or
    /// when the footer is corrupt/unreadable.
    index: Option<ZmbzIndex>,
    /// Byte offset where frame blocks end. When a footer index
    /// was parsed this is `index.index_start()`; otherwise it is
    /// computed from `header.frame_count` (fallback).
    stream_end: u64,
    /// Total file size, captured at construction time so the parser
    /// can validate offset bounds without re-seeking today.
    file_size: u64,
    /// Monotonically-increasing block counter for `next_frame()`
    /// diagnostics — so CRC mismatches blame the correct unit
    /// instead of always reporting unit 0. (Numbered per
    /// container-block, not per-frame — the GOP-atomic case where one
    /// container holds multiple frames.)
    next_block_index: u64,
    /// Whole-stream CRC-32C recomputed and verified at construction
    /// time whenever the footer index parses successfully. Cached so
    /// `info --footer-details` (and any other caller that wants the
    /// value) can avoid re-walking the file. `None` if no footer
    /// was parsed (no `FLAG_FOOTER_INDEX_PRESENT`, or footer corrupt
    /// and the graceful-degradation path ran) — in that case callers
    /// either report "ABSENT" or fall back to walking themselves.
    computed_stream_crc: Option<u32>,
}

impl<R: Read + Seek> SeekableZmbcReader<R> {
    /// Read the header and (if the header advertises one) the footer
    /// index. The source must be at byte 0.
    ///
    /// When `FLAG_FOOTER_INDEX_PRESENT` is set and a footer index is
    /// parsed, this also verifies the whole-stream CRC-32C (§3.2): it
    /// re-reads header + all frame blocks, computes the CRC, and
    /// compares against the trailer's `stream_crc32c`. A mismatch is a
    /// hard error ([`ZmbzError::StreamChecksumMismatch`]) — the reader
    /// will not open a file with a corrupted stream CRC.
    pub fn new(mut source: R) -> Result<Self, ZmbzError> {
        // Capture total size before consuming the header — `seek_to_end`
        // is cheap on std `File`.
        let file_size = source.seek(std::io::SeekFrom::End(0))?;
        source.seek(std::io::SeekFrom::Start(0))?;
        let mut buf = BufReader::new(source);

        let header = ZmbzHeader::read(&mut buf)?;

        // ── Footer index parsing (best-effort) ──
        //
        // If the header advertises a footer index, try to parse it.
        // When the footer is corrupt or unreadable, set `index = None`
        // and fall back to a computed `stream_end` based on
        // `header.frame_count` — the player can still stream frames
        // sequentially, just without random-access seeking.
        let (index, stream_end, computed_stream_crc) = if header.flags.has_footer_index() {
            // Post-O.9 the index is per-GOP (not per-frame), so the
            // header's `frame_count` no longer matches the entry count.
            // Pass 0 as the declared GOP count to read all available
            // entries; the stream CRC provides integrity.
            match ZmbzIndex::parse_from_end(&mut buf, 0, file_size) {
                Ok(mut idx) => {
                    // Set declared_frames from the header so
                    // gop_frame_count() and nearest_prior_keyframe()
                    // work correctly for GOP-atomic files. parse_from_end
                    // can't set this itself because it receives
                    // declared_count=0 (read all entries regardless of
                    // count), leaving declared_frames=0.
                    idx.declared_frames = header.frame_count;

                    buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;

                    // Verify the whole-stream CRC-32C.
                    let stored_crc = idx.trailer.stream_crc32c;
                    let payload_cap = header.width as usize
                        * header.height as usize
                        * header.pixel_format.bpp_bytes()
                        * 4;

                    buf.seek(std::io::SeekFrom::Start(0))?;
                    let mut header_bytes = [0u8; crate::header::HEADER_SIZE];
                    std::io::Read::read_exact(&mut buf, &mut header_bytes)?;
                    let mut crc = crc32c::crc32c(&header_bytes);

                    buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;
                    let frame_bytes = idx
                        .index_start()
                        .saturating_sub(crate::header::HEADER_SIZE as u64);
                    {
                        let mut limited = (&mut buf).take(frame_bytes);
                        let mut fi: u64 = 0;
                        let expect_time_audio = header.flags.has_per_gop_time_audio_block();
                        while let Some(block) =
                            read_container_block(&mut limited, fi, payload_cap, expect_time_audio)?
                        {
                            let mut block_bytes = Vec::new();
                            serialize_container_block_for_crc(&block, &mut block_bytes).map_err(
                                |e| {
                                    ZmbzError::Io(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        format!("serialize block {fi} for CRC: {e}"),
                                    ))
                                },
                            )?;
                            crc = crc32c::crc32c_append(crc, &block_bytes);
                            fi += 1;
                        }
                    }

                    if crc != stored_crc {
                        return Err(ZmbzError::StreamChecksumMismatch {
                            header_crc: crc,
                            footer_crc: stored_crc,
                        });
                    }

                    // Cache the verified CRC. Callers that need to
                    // display it (`info --footer-details`, audit
                    // tooling, etc.) read it from `computed_stream_crc()`
                    // — saving a second EOF-walk that the old code path
                    // performed redundantly. The constructor already
                    // verified `crc == stored_crc` for the file to open,
                    // so attributing "[matches]" to the cached value is
                    // exact, not a heuristic.
                    let verified_crc = crc;
                    buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;

                    let index_start = idx.index_start();
                    (Some(idx), index_start, Some(verified_crc))
                }
                Err(_) => {
                    // Footer corrupt or missing — degrade gracefully.
                    let end = if header.frame_count > 0 {
                        let footer_size = header.frame_count as u64
                            * crate::footer::INDEX_ENTRY_SIZE as u64
                            + crate::footer::TRAILER_SIZE as u64;
                        file_size
                            .saturating_sub(footer_size)
                            .max(crate::header::HEADER_SIZE as u64)
                    } else {
                        file_size
                    };
                    buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;
                    (None, end, None)
                }
            }
        } else {
            buf.seek(std::io::SeekFrom::Start(crate::header::HEADER_SIZE as u64))?;
            (None, file_size, None)
        };

        Ok(Self {
            header,
            source: buf,
            index,
            stream_end,
            file_size,
            next_block_index: 0,
            computed_stream_crc,
        })
    }

    /// Borrow the parsed header (no allocation).
    pub fn header(&self) -> &ZmbzHeader {
        &self.header
    }

    /// Parsed footer index, if `FLAG_FOOTER_INDEX_PRESENT` was set in
    /// the header and parsing succeeded.
    pub fn index(&self) -> Option<&ZmbzIndex> {
        self.index.as_ref()
    }

    /// Total file size in bytes (snapshot taken at construction time).
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Whole-stream CRC-32C recomputed and verified against the
    /// trailer at construction time, cached so callers (notably
    /// `info --footer-details`) can read it without re-walking the
    /// file. Returns `None` for files that didn't have a parsable
    /// footer index — the constructor's graceful-degradation path
    /// returns a streaming-only reader in that case and has no
    /// CRC to cache.
    ///
    /// When this returns `Some(crc)`, it is **the same value** as
    /// `index().expect("footer present").stream_crc32c()`, having
    /// been verified equal to that stored value at construction.
    /// Reporting it as `[matches]` in any printed surface is exact,
    /// not a re-walked heuristic.
    ///
    /// **Precondition for `Some`:** `flags.has_footer_index()` was
    /// `true` AND `ZmbzIndex::parse_from_end` succeeded (i.e. the
    /// magic / index_start bounds / partition-sum checks all passed).
    /// If those hold, the constructor ran its CRC walk over header +
    /// every container block and validated equality with
    /// `trailer.stream_crc32c`. Callers that already gate on those
    /// preconditions (the `info` subcommand does both) can safely
    /// `.expect()` this getter.
    pub fn computed_stream_crc(&self) -> Option<u32> {
        self.computed_stream_crc
    }

    /// Sequential read compatibility — mirrors [`crate::ZmbzReader::next_frame`]
    /// so the seekable reader is a drop-in upgrade. Returns the
    /// polymorphic [`ContainerBlock`] enum: legacy per-frame files yield
    /// `Frame`, O.9b files yield `Gop`.
    pub fn next_frame(&mut self) -> Result<Option<ContainerBlock>, ZmbzError> {
        // Guard the stream boundary so we never wander into the index
        // array / trailer and misinterpret footer bytes as a frame
        // lead-in (which would yield a bogus huge `audio_size` and
        // panic with UnexpectedEof on `read_exact`). Note we use
        // `stream_position()` which discards the BufReader's internal
        // 8 KiB buffer — that's the trade-off the seekable reader
        // makes for random-access support; the streaming reader above
        // tracks `bytes_read` manually to avoid this cost.
        if self.source.stream_position()? >= self.stream_end {
            return Ok(None);
        }
        // §3.2 cap from header dimensions.
        let max_payload = self.header.width as usize
            * self.header.height as usize
            * self.header.pixel_format.bpp_bytes()
            * 4;
        let idx = self.next_block_index;
        let result = read_container_block(
            &mut self.source,
            idx,
            max_payload,
            self.header.flags.has_per_gop_time_audio_block(),
        );
        if result.is_ok() {
            self.next_block_index += 1;
        }
        result
    }

    /// Seek to `target_frame` and decode it.
    ///
    /// Returns [`ZmbzError::NoFooterIndex`] if the footer was corrupt at
    /// open time (see [`Self::new`]) — random-access requires a valid
    /// footer. The streaming [`Self::next_frame`] path remains usable
    /// when seek is not.
    ///
    /// Algorithm (legacy per-frame / per-frame GOP layout):
    /// 1. Validate `target_frame` is in range and the footer index is parsed.
    /// 2. Find the nearest prior keyframe (linear walk backwards — keyed
    /// frames in DOSBox-style ZMBV are typically a few blocks apart).
    /// 3. Seek the underlying source to that keyframe's offset.
    /// 4. Construct a fresh [`ZmbzDecoder`] — its inflater state and
    /// `prev_frame` must match the keyframe that initializes them.
    /// 5. Walk forward, decoding each frame, until `target_frame` is reached.
    /// Return the decoded RGBA framebuffer.
    ///
    /// Algorithm (O.9b / per-GOP-atomic layout):
    /// 1–4 are identical up to the seek step.
    /// 5. Decode the entire GOP via [`ZmbzDecoder::decode_gop_atomic`].
    /// Pick the decoded RGBA framebuffer at `target_frame`'s
    /// `offset_in_gop`.
    ///
    /// The dispatch between the two layouts is on bit 2 of byte 0 at
    /// `start_offset`. legacy per-frame writers never set this bit — so the
    /// dispatch is unambiguous.
    ///
    /// This is the fast path the SPEC §3.1 web player uses: range-requests
    /// only the trailer + index + keyframe + deltas-in-between.
    pub fn seek_to_frame(&mut self, target_frame: u64) -> Result<DecodedFrame, ZmbzError> {
        let index = self.index.as_ref().ok_or(ZmbzError::NoFooterIndex)?;
        let target_us = target_frame as usize;
        if target_us >= self.header.frame_count as usize {
            return Err(ZmbzError::FrameOutOfRange {
                target: target_frame,
                count: self.header.frame_count as u64,
            });
        }
        let kf_idx =
            index
                .nearest_prior_keyframe(target_us)
                .ok_or(ZmbzError::NoKeyframeInIndex {
                    target: target_frame,
                })?;
        let start_offset = index
            .gop_offset(kf_idx)
            .ok_or(ZmbzError::NoKeyframeInIndex {
                target: target_frame,
            })?;

        // Seek the underlying source to the chosen keyframe and lay down
        // a fresh decoder that sees the keyframe first. We then peek
        // byte 0 to decide between O.9b (GOP-atomic) and pre-O.9b
        // (per-frame).
        self.source.seek(std::io::SeekFrom::Start(start_offset))?;
        let mut decoder = ZmbzDecoder::new(
            self.header.width,
            self.header.height,
            self.header.pixel_format.bpp(),
        );

        let max_payload = self.height_bpp4_payload_cap();

        // Peek byte 0 to dispatch on the GOP_BLOCK bit. Restore the
        // cursor via SeekFrom::Current(-1) so the chosen reader's
        // read_u8 sees the byte at byte 0.
        let mut peek = [0u8; 1];
        let n = self.source.read(&mut peek)?;
        if n == 0 {
            return Err(ZmbzError::EmptyFrame);
        }
        self.source.seek(SeekFrom::Current(-1))?;
        let is_gop = peek[0] & FrameFlags::FRAME_FLAG_GOP_BLOCK != 0;

        if is_gop {
            // O.9b per-GOP path. Read one GopBlock and decode all K
            // frames; pick the one at `target_frame`'s offset_in_gop.
            // The `gop_frame_count` from declared_frames may differ
            // from the on-disk `gop.frame_count` — the on-disk value
            // is authoritative (it's stamped in the GOP lead-in and
            // validated by `read_gop_block`).
            let gop = read_gop_block(
                &mut self.source,
                kf_idx as u64,
                self.header.flags.has_per_gop_time_audio_block(),
            )?
            .ok_or(ZmbzError::EmptyFrame)?;
            let k = gop.frame_count as usize;
            let gop_start_frame = kf_idx * k;
            let offset_in_gop = target_us
                .saturating_sub(gop_start_frame)
                .min(k.saturating_sub(1));
            let frames = decoder.decode_gop_atomic(
                &gop.video.gop_video_payload,
                self.header.compression,
                gop.video.gop_video_uncompressed,
                gop.video.keyframe_decompressed,
                k.saturating_sub(1) as u32,
            )?;
            return Ok(frames
                .get(offset_in_gop)
                .cloned()
                .unwrap_or_else(|| frames.last().cloned().unwrap()));
        }

        // Pre-O.9b per-frame path (legacy). The decoder will panic on
        // a width/height / bpp mismatch with the first keyframe — but
        // the inner keyframe header carries the authoritative `bpp`,
        // so any disagreement is real corruption.
        let gop_sz = if index.declared_frames > 0 {
            index.gop_frame_count()
        } else {
            // When declared_frames is unknown, assume each GOP is 1 frame.
            1usize
        };
        let gop_start_frame = kf_idx * gop_sz;
        let offset_in_gop = target_us.saturating_sub(gop_start_frame);
        let block = match FrameBlock::read(&mut self.source, gop_start_frame as u64, max_payload)? {
            Some(b) => b,
            None => return Err(ZmbzError::EmptyFrame),
        };
        let mut decoded = decoder.decode(&block.video_payload, self.header.compression)?;

        // Then decode deltas within the GOP to reach the target frame.
        for i in 1..=offset_in_gop {
            let frame_abs = (gop_start_frame + i) as u64;
            let block = match FrameBlock::read(&mut self.source, frame_abs, max_payload)? {
                Some(b) => b,
                None => return Err(ZmbzError::EmptyFrame),
            };
            decoded = decoder.decode(&block.video_payload, self.header.compression)?;
        }
        Ok(decoded)
    }

    /// §3.2 payload cap reused by `seek_to_frame` for the per-frame
    /// path. Returns `width × height × bpp_bytes × 4`; the GopBlock
    /// path has its own internal validation.
    fn height_bpp4_payload_cap(&self) -> usize {
        self.header.width as usize
            * self.header.height as usize
            * self.header.pixel_format.bpp_bytes()
            * 4
    }

    /// Read per-GOP stats (frame_count + compressed video size) from
    /// each GopBlock lead-in on disk.
    ///
    /// Returns an empty `Vec` when no footer index is present (the
    /// encoder's `--no-footer-index` opt-out path); callers that
    /// need per-GOP stats in that case should fall back to walking
    /// `next_frame()` and reading the `GopBlock` directly.
    ///
    /// The seekable reader is the right home for this method: it
    /// already owns the underlying `BufReader<R>` and the parsed
    /// `ZmbzIndex`, so the per-GOP seek+read+parse loop stays in
    /// one place. The reader's internal `BufReader` buffer is
    /// invalidated by each `seek` — that's the standard trade-off
    /// the seekable reader already makes for random-access support.
    ///
    /// Implementation cost: O(M) seeks + 32-byte reads (+15 more per
    /// GOP when §6.35's per-GOP time/audio block is active) where M is
    /// the GOP count. For a 2-hour movie at the default ~10s GOP
    /// interval (M ≈ 720) this is ≈23 KB of read traffic — cheap.
    ///
    /// Per-GOP stats are derived from the on-disk lead-in (NOT
    /// from `declared_frames / entries.len()` — that ceiling-div
    /// derivation is wrong for the trailing GOP, which almost
    /// always has a different frame count than the rest).
    pub fn gop_stats(&mut self) -> Result<Vec<crate::footer::GopStat>, ZmbzError> {
        use crate::footer::GopStat;

        let index = match &self.index {
            Some(idx) => idx,
            None => return Ok(Vec::new()),
        };
        let n = index.entries.len();
        let expect_time_audio = self.header.flags.has_per_gop_time_audio_block();
        let mut stats = Vec::with_capacity(n);
        for i in 0..n {
            // `gop_offset(i)` returns `HEADER_SIZE + prefix_sum(entries[..i])`,
            // which is the absolute byte offset of GOP `i`'s lead-in.
            let offset = index.gop_offset(i).expect("i in range of entries.len()");
            self.source.seek(SeekFrom::Start(offset))?;
            // 32-byte GopBlock lead-in (see `gop_block::GopBlock`) —
            // unconditional since §6.34 (commit `9a772b2`).
            let mut lead_in = [0u8; 32];
            self.source.read_exact(&mut lead_in)?;
            // gop_video_compressed: u32 LE at offset 0x05.
            let video_compressed =
                u32::from_le_bytes([lead_in[0x05], lead_in[0x06], lead_in[0x07], lead_in[0x08]]);
            // gop_audio_compressed: u32 LE at offset 0x13.
            let audio_compressed =
                u32::from_le_bytes([lead_in[0x13], lead_in[0x14], lead_in[0x15], lead_in[0x16]]);
            // frame_count: u16 LE at offset 0x11.
            let frame_count = u16::from_le_bytes([lead_in[0x11], lead_in[0x12]]);

            // §6.35: read the optional 15-byte block right after the
            // 32-byte lead-in, or fall back to the header's uniform
            // values so every caller gets a resolved per-GOP view.
            let (gop_framerate_num, gop_framerate_den, gop_audio_sample_rate) = if expect_time_audio
            {
                let ta = GopTimeAudio::read(&mut self.source)?;
                (
                    ta.gop_framerate_num,
                    ta.gop_framerate_den,
                    ta.gop_audio_sample_rate,
                )
            } else {
                (
                    self.header.framerate.num,
                    self.header.framerate.den,
                    self.header.audio_sample_rate,
                )
            };

            // The parser-safety sanity in `read_gop_block` rejects
            // frame_count == 0; the on-disk value is authoritative.
            // If somehow it slipped through (corrupt file), the
            // `GopStat::new_with_time_audio` constructor returns
            // avg = 0.0 so the caller doesn't divide by zero.
            stats.push(GopStat::new_with_time_audio(
                frame_count,
                video_compressed,
                audio_compressed,
                gop_framerate_num,
                gop_framerate_den,
                gop_audio_sample_rate,
            ));
        }
        Ok(stats)
    }

    /// §6.35 R.8 lockstep migration: cumulative PCM-sample offsets at
    /// each GOP boundary, computed from [`Self::gop_stats`]'s resolved
    /// per-GOP framerate/sample-rate (on-disk when §6.35 is active,
    /// else the header's uniform values). `offsets[i]` is the total
    /// PCM sample count emitted by GOPs `0..i`; `offsets.len() ==
    /// gop_stats().len() + 1`.
    ///
    /// No current production caller needs random access into this
    /// table — `zmbc-player`'s audio decode walks GOPs sequentially
    /// and only needs GOP-relative math (see `zmbc-player/src/audio.rs`).
    /// This is the primitive ROADMAP §6.35 asks for as a `verify`-audit
    /// building block and for future random-access/export-audio use.
    pub fn gop_pcm_offsets(&mut self) -> Result<Vec<u64>, ZmbzError> {
        let stats = self.gop_stats()?;
        let mut offsets = Vec::with_capacity(stats.len() + 1);
        let mut cum: u64 = 0;
        offsets.push(0);
        for s in &stats {
            let num = s.gop_framerate_num.max(1) as u128;
            cum += ((s.frame_count as u128
                * s.gop_audio_sample_rate as u128
                * s.gop_framerate_den as u128)
                / num) as u64;
            offsets.push(cum);
        }
        Ok(offsets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{FrameBlock, FrameFlags};
    use crate::header::{
        AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, HEADER_SIZE,
    };
    use std::io::Cursor;

    fn make_header(width: u16, height: u16, count: u32) -> ZmbzHeader {
        ZmbzHeader {
            width,
            height,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: count,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: crate::header::PAR_SQUARE,
            metadata_size: 0,
        }
    }

    /// Write a.zmbc file that contains `frames` + optional footer index.
    /// Each element of `frames` is `(raw_rgb565_pixels, is_keyframe)`.
    /// If `with_footer` is true, emits Index Array + trailer and sets the
    /// footer flag in the header.
    fn write_zmbc(frames: &[(Vec<u8>, bool)], with_footer: bool) -> Vec<u8> {
        let width: u16 = 8;
        let height: u16 = 1;
        let mut buf = Vec::new();
        let mut header = make_header(width, height, frames.len() as u32);
        if with_footer {
            header.flags = HeaderFlags::FOOTER_PRESENT;
        }
        header.write(&mut buf).unwrap();

        // Track positions and stream-CRC so we can write a matching footer.
        let mut offsets: Vec<u64> = Vec::with_capacity(frames.len());
        let mut frame_crc = crc32c::crc32c(&buf[..HEADER_SIZE]); // include header

        // The previous version of this helper hand-rolled the inner
        // ZMBV wire format (a single byte flag + 6-byte preamble +
        // raw zlib-compressed pixels). The decoder rejects that with
        // "corrupt deflate stream" because the inner payload doesn't
        // match the format `ZmbzEncoder` actually produces. Use the
        // real encoder so the seekable tests exercise the same
        // path the production CLI does.
        let mut encoder = crate::encode::ZmbzEncoder::new(
            width,
            height,
            crate::header::PixelFormat::Rgb565,
            crate::header::CompressionType::Zlib,
        );

        for (raw_pixels, is_kf) in frames {
            let inner = if *is_kf {
                encoder.encode_keyframe(raw_pixels, None).unwrap()
            } else {
                encoder.encode_delta(raw_pixels).unwrap()
            };

            offsets.push(buf.len() as u64);
            let block = FrameBlock {
                flags: if *is_kf {
                    FrameFlags::EMPTY.with_keyframe(true)
                } else {
                    FrameFlags::EMPTY
                },
                video_payload: inner,
                audio_payload: vec![],
            };
            // Update stream CRC before writing — the CRC domain is
            // header + every frame block, NOT the index/trailer.
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            frame_crc = crc32c::crc32c_append(frame_crc, &block_bytes);
            buf.extend_from_slice(&block_bytes);
        }

        if with_footer {
            use crate::footer::{IndexEntry, Trailer};

            // Build GOPs: each GOP starts at a keyframe and contains all
            // frames up to (but not including) the next keyframe.
            let mut gop_sizes: Vec<u32> = Vec::new();
            let mut gop_start = 0usize;
            for (i, (_, kf)) in frames.iter().enumerate().skip(1) {
                if *kf {
                    // Size of GOP from gop_start to i-1.
                    let end_off = offsets[i];
                    let start_off = offsets[gop_start];
                    gop_sizes.push((end_off - start_off) as u32);
                    gop_start = i;
                }
            }
            // Last GOP runs to end of data.
            let last_size = (buf.len() as u64 - offsets[gop_start]) as u32;
            gop_sizes.push(last_size);

            let index_start = buf.len() as u64;
            for &size in &gop_sizes {
                IndexEntry {
                    keyframe_block_size: size,
                }
                .write(&mut buf)
                .unwrap();
            }
            Trailer::new(index_start, frame_crc)
                .write(&mut buf)
                .unwrap();

            // Update the header's frame_count to reflect how many GOPs
            // were actually written (though we still track frame count
            // as frames.len() — the header frame_count is the old
            // declared_count; the parse_from_end handler will detect
            // the mismatch and report FooterIndexWrongCount if needed).
        }
        buf
    }

    /// Build a minimal GOP-atomic `.zmbc` file: `gops` is
    /// `(frame_count, time_audio)` per GOP, each with empty video/audio
    /// payloads (sufficient for exercising `gop_stats`/`gop_pcm_offsets`,
    /// which only read lead-in fields). Always emits a footer index.
    fn write_zmbc_gop(
        header_flags: HeaderFlags,
        gops: &[(u16, Option<crate::GopTimeAudio>)],
    ) -> Vec<u8> {
        use crate::footer::{IndexEntry, Trailer};
        use crate::gop_block::{GopAudioStream, GopBlock, GopVideoStream};

        let mut header = make_header(8, 8, 0);
        header.flags = header_flags.with_footer_index(true);
        let mut buf = Vec::new();
        header.write(&mut buf).unwrap();
        let mut crc = crc32c::crc32c(&buf[..HEADER_SIZE]);

        let mut gop_sizes: Vec<u32> = Vec::new();
        for (frame_count, time_audio) in gops {
            let video = GopVideoStream {
                gop_video_compressed: 0,
                gop_video_uncompressed: 0,
                keyframe_decompressed: 0,
                gop_video_payload: Vec::new(),
            };
            let block =
                GopBlock::with_audio(*frame_count, video, GopAudioStream::default(), 8, 8, 0xFF)
                    .with_time_audio(*time_audio);
            let start = buf.len();
            block.write(&mut buf).unwrap();
            gop_sizes.push((buf.len() - start) as u32);
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            crc = crc32c::crc32c_append(crc, &block_bytes);
        }

        let index_start = buf.len() as u64;
        for &size in &gop_sizes {
            IndexEntry {
                keyframe_block_size: size,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, crc).write(&mut buf).unwrap();
        buf
    }

    #[test]
    fn gop_stats_resolves_uniform_from_header_when_time_audio_absent() {
        let buf = write_zmbc_gop(HeaderFlags::EMPTY, &[(3, None), (5, None)]);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 2);
        for s in &stats {
            // make_header() sets framerate 60/1, audio_sample_rate 0.
            assert_eq!(s.gop_framerate_num, 60);
            assert_eq!(s.gop_framerate_den, 1);
            assert_eq!(s.gop_audio_sample_rate, 0);
        }
        assert_eq!(stats[0].frame_count, 3);
        assert_eq!(stats[1].frame_count, 5);
    }

    #[test]
    fn gop_stats_resolves_per_gop_values_when_time_audio_present() {
        let ta0 = crate::GopTimeAudio {
            gop_framerate_num: 50,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 48_000,
            gop_audio_bits_per_sample: 16,
        };
        let ta1 = crate::GopTimeAudio {
            gop_framerate_num: 25,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 44_100,
            gop_audio_bits_per_sample: 16,
        };
        let flags = HeaderFlags::EMPTY.with_per_gop_framerate(true);
        let buf = write_zmbc_gop(flags, &[(50, Some(ta0)), (25, Some(ta1))]);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let stats = reader.gop_stats().unwrap();
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].gop_framerate_num, 50);
        assert_eq!(stats[0].gop_audio_sample_rate, 48_000);
        assert_eq!(stats[1].gop_framerate_num, 25);
        assert_eq!(stats[1].gop_audio_sample_rate, 44_100);

        // gop_pcm_offsets: GOP 0 = 50 frames @ 50fps @ 48kHz -> 48000
        // samples; GOP 1 = 25 frames @ 25fps @ 44.1kHz -> 44100 samples.
        let offsets = reader.gop_pcm_offsets().unwrap();
        assert_eq!(offsets, vec![0, 48_000, 48_000 + 44_100]);
    }

    #[test]
    fn constructors_compiles_and_header_visible() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], false);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert!(reader.index().is_none());
        assert!(matches!(
            reader.seek_to_frame(0).err(),
            Some(ZmbzError::NoFooterIndex)
        ));
    }

    #[test]
    fn no_footer_index_bit_set_zeroes_index_pointer() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], false);
        let reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        // Two different ways of expressing "no index".
        assert!(reader.index().is_none());
        assert_eq!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            0
        );
    }

    #[test]
    fn header_footer_flag_round_trips_through_seekable_constructor() {
        let buf = write_zmbc(&[(vec![0u8; 16], true)], true);
        let reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(
            reader.index().is_some(),
            "writer set the bit; reader should parse index"
        );
        assert_eq!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            crate::header::FLAG_FOOTER_INDEX_PRESENT,
        );
    }

    #[test]
    fn seek_to_frame_0_walks_a_single_keyframe() {
        let pixels = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let buf = write_zmbc(&[(pixels, true)], true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let frame = reader.seek_to_frame(0).unwrap();
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 1);
        assert_eq!(frame.pixels.len(), 8 * 4);
        for chunk in frame.pixels.chunks_exact(4) {
            assert_eq!(chunk[0], 255, "R of RGB565 0xF800 must be 255");
            assert_eq!(chunk[1], 0, "G of RGB565 0xF800 must be 0");
            assert_eq!(chunk[2], 0, "B of RGB565 0xF800 must be 0");
            assert_eq!(chunk[3], 255);
        }
    }

    #[test]
    fn seek_to_mid_stream_frame_finds_nearest_prior_keyframe() {
        // Stream pattern: K D D D K D D D (frames 0..7, 2 GOPs × 4 frames).
        // The O.9/GOP index assumes a uniform keyframe interval, so GOP
        // boundaries line up with uniform frame-per-GOP division.
        // All frames carry the same RGB565 red pixels for simplicity so
        // a regression in `seek_to_frame` lands as pixel bytes wrong,
        // not as RGBA channel drift.
        let red_pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (red_pixels.clone(), true),  // 0 K — GOP 0
            (red_pixels.clone(), false), // 1 D
            (red_pixels.clone(), false), // 2 D
            (red_pixels.clone(), false), // 3 D
            (red_pixels.clone(), true),  // 4 K — GOP 1
            (red_pixels.clone(), false), // 5 D
            (red_pixels.clone(), false), // 6 D
            (red_pixels.clone(), false), // 7 D
        ];
        let buf = write_zmbc(&frames, true);
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();

        // Seeking past the last keyframe should still work — it picks
        // the previous keyframe at offset 4 and replays 3 deltas.
        for target in 0..frames.len() as u64 {
            let frame = reader.seek_to_frame(target).unwrap();
            assert_eq!(frame.pixels.len(), 8 * 4);
            for chunk in frame.pixels.chunks_exact(4) {
                assert_eq!(chunk[0], 255);
            }
        }
    }

    #[test]
    fn seek_to_frame_out_of_range_errors_with_frame_out_of_range() {
        let buf = write_zmbc(
            &[(
                vec![0xF800u16.to_le_bytes(); 8]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
                true,
            )],
            true,
        );
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        let err = reader.seek_to_frame(99).err().unwrap();
        assert!(matches!(
            err,
            ZmbzError::FrameOutOfRange {
                target: 99,
                count: 1
            }
        ));
    }

    #[test]
    fn streamer_with_footer_still_works_as_a_plain_zmbc_reader() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames = vec![
            (pixels.clone(), true),
            (pixels.clone(), false),
            (pixels, true),
        ];
        let buf = write_zmbc(&frames, true);

        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        // First frame is a keyframe per the index. The container
        // dispatcher picks `Frame` here (no GOP_BLOCK bit set on these
        // test blocks); match into Frame{..} to access the inner flag
        // byte without breaking the polymorphic return type.
        let f0 = reader.next_frame().unwrap().unwrap();
        match &f0 {
            ContainerBlock::Frame(f) => {
                assert_ne!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        let f1 = reader.next_frame().unwrap().unwrap();
        match &f1 {
            ContainerBlock::Frame(f) => {
                assert_eq!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        let f2 = reader.next_frame().unwrap().unwrap();
        match &f2 {
            ContainerBlock::Frame(f) => {
                assert_ne!(f.flags.as_byte() & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            }
            other => panic!("expected Frame variant, got {other:?}"),
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    /// Regression: corrupt reserved header bytes (offset 0x21..0x27) must
    /// NOT shift the frame block read position. The scratch_pal8 encoder bug
    /// wrote non-zero bytes (0xF9 / 0x76) into the reserved region. The
    /// reader consumes exactly 40 bytes for the header regardless of reserved
    /// byte values, so frame blocks that follow must still parse correctly.
    ///
    /// This guards the "non-zero reserved bytes" symptom. See also
    /// [`corrupt_reserved_byte_causes_frame_block_size_blowup`] for the
    /// "frame size miscalc" symptom.
    #[test]
    fn non_zero_reserved_bytes_do_not_shift_frame_block_position() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (pixels.clone(), true),  // 0 K
            (pixels.clone(), false), // 1 D
            (pixels.clone(), true),  // 2 K
        ];
        // Write without footer index so the CRC walk doesn't fail — the
        // corruption happens AFTER CRC computation. The seekable reader
        // will still stream frames sequentially.
        let mut buf = write_zmbc(&frames, false);

        // Sanity: reserved bytes start zero before corruption.
        // (Offset 0x25 = byte 37; the 3 post-metadata reserved bytes.)
        assert_eq!(&buf[37..40], &[0u8; 3], "precondition: reserved bytes zero");

        // Corrupt reserved byte at offset 0x25 (byte 37) with 0xF9,
        // matching the scratch_pal8 m0 fingerprint.
        buf[37] = 0xF9;

        // The reader must still parse the header and every frame block.
        // The 40-byte header consumption is byte-accurate regardless of
        // reserved byte values.
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert_eq!(reader.header().width, 8);
        assert_eq!(reader.header().height, 1);
        assert!(
            reader.index().is_none(),
            "no footer index (write_zmbc with with_footer=false)"
        );

        // All three frame blocks must read correctly.
        let mut count = 0usize;
        while let Some(block) = reader
            .next_frame()
            .expect("frame block must read despite corrupted reserved bytes")
        {
            count += 1;
            match &block {
                ContainerBlock::Frame(f) => {
                    assert!(
                        !f.video_payload.is_empty(),
                        "video payload must be non-empty"
                    );
                }
                ContainerBlock::Gop(g) => {
                    assert!(
                        !g.video.gop_video_payload.is_empty(),
                        "video payload must be non-empty"
                    );
                }
            }
        }
        assert_eq!(
            count,
            frames.len(),
            "all frame blocks must be readable despite corrupted reserved bytes"
        );
    }

    /// Regression: a corrupt frame block size field (reading as ~3.3 GiB,
    /// matching the scratch_pal8 fingerprint `0xd10c024f` = 3.5 GB) must
    /// be rejected with an appropriate error, not cause undefined behaviour.
    /// The reserved byte is also corrupted (0xF9 at offset 0x21) to match
    /// the full scratch_pal8 scenario: both symptoms present simultaneously.
    #[test]
    fn corrupt_reserved_byte_causes_frame_block_size_blowup() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        // Write a valid single-frame .zmbc (no footer) first.
        let mut buf = write_zmbc(&[(pixels, true)], false);

        // Sanity: reserved bytes start zero.
        // (Offset 0x25 = byte 37; the 3 post-metadata reserved bytes.)
        assert_eq!(&buf[37..40], &[0u8; 3], "precondition");

        // Corrupt reserved byte at offset 0x25 (byte 37) with 0xF9
        // (scratch_pal8 m0 fingerprint).
        buf[37] = 0xF9;

        // Now overwrite the frame block's size field (u32 LE at header
        // offset + 1 byte for the flags byte) with the scratch_pal8
        // fingerprint value 0xd10c024f = 3,507,225,167 bytes.
        // The frame block starts at byte 40 (after the 40-byte header).
        // Offset: 40 (header) + 1 (flags byte) = 41.
        let frame_size_offset = crate::header::HEADER_SIZE + 1;
        assert!(
            buf.len() > frame_size_offset + 4,
            "buffer must be large enough to patch the size field"
        );
        let huge_size: u32 = 0xd10c024f; // 3,507,225,167 — scratch_pal8 value
        buf[frame_size_offset..frame_size_offset + 4].copy_from_slice(&huge_size.to_le_bytes());

        // Open with SeekableZmbcReader — header parsing must succeed
        // despite the corrupted reserved byte.
        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).expect("header must parse");

        // Attempting to read the corrupt frame block must fail with a
        // block-size-related error (not a panic or silent misinterpretation).
        let err = reader
            .next_frame()
            .expect_err("corrupt frame block size must be rejected");
        match &err {
            ZmbzError::BlockSizeExceedsFile { .. } | ZmbzError::Io(_) => {
                // Any of these is an appropriate rejection.
            }
            other => panic!("expected block-size or IO error, got {other:?}"),
        }
    }

    /// Regression test for the graceful corrupt-footer fallback:
    /// when `FLAG_FOOTER_INDEX_PRESENT` is set but the trailer bytes are
    /// unreadable, `SeekableZmbcReader::new` must still succeed and expose
    /// when `FLAG_FOOTER_INDEX_PRESENT` is set but the trailer bytes are
    /// unreadable, `SeekableZmbcReader::new` must still succeed and expose
    /// a streaming-only reader (`index() == None`). Sequential
    /// `next_frame()` must walk every intact frame block without panic.
    #[test]
    fn corrupt_footer_falls_back_to_streaming_only() {
        let pixels: Vec<u8> = vec![0xF800u16.to_le_bytes(); 8]
            .into_iter()
            .flatten()
            .collect();
        let frames: Vec<(Vec<u8>, bool)> = vec![
            (pixels.clone(), true),  // 0 K
            (pixels.clone(), false), // 1 D
            (pixels.clone(), true),  // 2 K
        ];
        let mut buf = write_zmbc(&frames, true);

        // Stomp the trailer (last TRAILER_SIZE bytes) so
        // `ZmbzIndex::parse_from_end` fails on magic / CRC, while the
        // frame blocks themselves stay intact.
        let stomp_off = buf.len() - crate::footer::TRAILER_SIZE;
        for b in &mut buf[stomp_off..] {
            *b ^= 0xFF;
        }

        let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
        assert!(reader.index().is_none(), "corrupt footer → index is None");
        assert_ne!(
            reader.header().flags.as_byte() & crate::header::FLAG_FOOTER_INDEX_PRESENT,
            0,
            "header bit still set — we degrade, we don't lie about it"
        );

        let mut decoded = 0;
        while let Some(_block) = reader
            .next_frame()
            .expect("frame block must decode despite corrupt trailer")
        {
            decoded += 1;
        }
        assert_eq!(
            decoded,
            frames.len(),
            "streamed every frame; corrupt trailer did not prevent sequential reads"
        );

        // Random-access should be unavailable, but cleanly — not a panic.
        // The corrupt-footer contract is: we degrade to streaming-only.
        assert!(
            matches!(reader.seek_to_frame(0), Err(ZmbzError::NoFooterIndex)),
            "seek_to_frame must report NoFooterIndex when footer is corrupt"
        );
    }
}
