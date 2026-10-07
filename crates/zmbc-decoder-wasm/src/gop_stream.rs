//! Batch-at-a-time GOP frame delivery (ROADMAP ).
//!
//! `decode_frame_block` decodes a whole GOP into one buffer — 467 MiB at
//! 800x600 x 255 frames, of which the player needs one frame every ~14 ms.
//! This yields the same frames a batch at a time through a scratch buffer
//! sized for one batch, so decoded residency stops scaling with GOP length.
//!
//! The `ZmbzDecoder` is passed in per call rather than held, because a stored
//! `GopStreamDecoder<'a>` would borrow it for the struct's whole lifetime and
//! the owning `ZmbcWasmDecoder` could never touch it again.

use zmbc_core::{GopStreamDecoder, ZmbzDecoder};

/// One GOP held open for batch-at-a-time delivery.
pub(crate) struct GopStream {
    /// The GOP's decompressed inner body (keyframe + delta opcode streams).
    decompressed: Vec<u8>,
    keyframe_decompressed: u32,
    /// Resume point inside `decompressed`, from `GopStreamDecoder::position`.
    cursor: usize,
    frames_remaining: u32,
    /// True until the first batch is taken — `GopStreamDecoder::new` must be
    /// used for the keyframe, `resume` for everything after.
    at_start: bool,
    width: u16,
    height: u16,
    /// Reused across batches; grows on demand up to `batch_max x width x
    /// height x 4` — the entire point of this type is that this, not the
    /// GOP, bounds memory.
    scratch: Vec<u8>,
    /// Frames per batch ceiling (1 for frames >= 64 MiB).
    batch_max: u32,
    /// Set once `next_batch` returns an `Err`. A decode failure can happen
    /// after some frames within the batch already decoded successfully —
    /// which mutates the shared `ZmbzDecoder`'s reference-frame state —
    /// before `?` returns early, leaving `self.cursor` /
    /// `self.frames_remaining` (saved only after a batch fully succeeds)
    /// stale relative to that mutated decoder. Resuming from that stale
    /// position would replay deltas against the wrong reference frame, which
    /// is exactly what `GopStreamDecoder::resume`'s contract forbids. Once
    /// poisoned, every subsequent `next_batch` call fails fast instead of
    /// attempting to resume.
    poisoned: bool,
}

impl GopStream {
    /// Compute batch_max based on frame size to avoid OOM on wasm32.
    /// If a single frame is >= 64 MiB, only decode one frame at a time.
    fn compute_batch_max(width: u16, height: u16, batch_max: u32) -> u32 {
        let frame_size = (width as usize) * (height as usize) * 4;
        const FRAME_SIZE_64_MIB: usize = 64 * 1024 * 1024;
        if frame_size >= FRAME_SIZE_64_MIB {
            1
        } else {
            batch_max
        }
    }

    pub(crate) fn new(
        decompressed: Vec<u8>,
        keyframe_decompressed: u32,
        total_frames: u32,
        width: u16,
        height: u16,
        batch_max: u32,
    ) -> Self {
        GopStream {
            decompressed,
            keyframe_decompressed,
            cursor: keyframe_decompressed as usize,
            frames_remaining: total_frames,
            at_start: true,
            width,
            height,
            // D3: no eager reserve — `next_batch` grows it to what a batch
            // actually needs (a 64 MiB-frame GOP used to claim ~511 MiB here).
            scratch: Vec::new(),
            batch_max: Self::compute_batch_max(width, height, batch_max),
            poisoned: false,
        }
    }

    pub(crate) fn frames_remaining(&self) -> u32 {
        self.frames_remaining
    }

    /// P2: bytes of the most recent batch. The sequential-replay path in
    /// `decoder.rs` copies exactly one frame from here per `decode_frame`
    /// call (`batch_bytes(1)` after a `next_batch(decoder, 1)`).
    pub(crate) fn last_batch_bytes(&self) -> &[u8] {
        self.batch_bytes(1)
    }

    pub(crate) fn width(&self) -> u16 {
        self.width
    }

    pub(crate) fn height(&self) -> u16 {
        self.height
    }

    pub(crate) fn frame_size(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }

    /// Bytes of the batch just produced. `frames` MUST be the value the
    /// matching `next_batch` returned.
    pub(crate) fn batch_bytes(&self, frames: u32) -> &[u8] {
        &self.scratch[..self.frame_size().saturating_mul(frames as usize)]
    }

    /// Decode up to `max_frames` more frames into the scratch buffer.
    ///
    /// Returns how many were produced; 0 means the GOP is exhausted.
    /// `decoder` is a parameter, not a field: holding a `GopStreamDecoder`
    /// would borrow it for this struct's lifetime.
    pub(crate) fn next_batch(
        &mut self,
        decoder: &mut ZmbzDecoder,
        max_frames: u32,
    ) -> Result<u32, String> {
        if self.poisoned {
            return Err(
                "GopStream: a previous batch failed after partially mutating the shared \
                 decoder, leaving position and reference frame out of sync — this stream \
                 cannot be resumed"
                    .to_string(),
            );
        }
        if self.frames_remaining == 0 || max_frames == 0 {
            // `max_frames == 0` must be a true no-op: building a
            // `GopStreamDecoder` and reading `position()` without ever
            // calling `try_next()` on it would capture the "not started"
            // position (`(keyframe_decompressed, total_frames)`) — exactly
            // what `GopStreamDecoder::resume`'s documented precondition
            // forbids. Bail out before touching `at_start`/`cursor` at all.
            return Ok(0);
        }
        let frame_size = self.frame_size();
        let want = max_frames.min(self.frames_remaining).min(self.batch_max);
        let need = frame_size.saturating_mul(want as usize);
        if self.scratch.len() < need {
            self.scratch.resize(need, 0);
        }

        let mut stream = if self.at_start {
            GopStreamDecoder::new(
                decoder,
                &self.decompressed,
                self.keyframe_decompressed,
                self.frames_remaining.saturating_sub(1),
            )
        } else {
            GopStreamDecoder::resume(
                decoder,
                &self.decompressed,
                self.keyframe_decompressed,
                self.cursor,
                self.frames_remaining,
            )
        };

        let mut produced = 0u32;
        while produced < want {
            match stream.try_next() {
                Ok(Some(f)) => {
                    let at = frame_size.saturating_mul(produced as usize);
                    self.scratch[at..at + frame_size].copy_from_slice(&f.pixels);
                    produced += 1;
                }
                Ok(None) => break,
                Err(e) => {
                    // `stream` (and the `decoder` it borrows) may already be
                    // mutated past what `self.cursor`/`self.frames_remaining`
                    // record — frames before this one in the same batch may
                    // have decoded successfully. Do not save `stream`'s
                    // position: poison instead, so a later call cannot
                    // `resume` from a position that no longer matches the
                    // decoder's actual reference frame.
                    self.poisoned = true;
                    return Err(e.to_string());
                }
            }
        }
        let (cursor, remaining) = stream.position();
        self.cursor = cursor;
        self.frames_remaining = remaining;
        self.at_start = false;
        Ok(produced)
    }
}

#[cfg(test)]
mod test_fixture {
    use zmbc_core::{CompressionType, PixelFormat, ZmbzEncoder};

    pub const W: u16 = 32;
    pub const H: u16 = 16;
    pub const BPP: u8 = 32;

    /// A GOP of `n` frames whose pixels change every frame, so a decode that
    /// silently repeats or drops a frame cannot pass. Returns
    /// `(decompressed body, keyframe_decompressed, n_minus_one, w, h, bpp)`.
    pub fn gop_of(n: u32) -> (Vec<u8>, u32, u32, u16, u16, u8) {
        let frame_bytes = (W as usize) * (H as usize) * 4;
        let frames: Vec<Vec<u8>> = (0..n)
            .map(|f| {
                // A per-frame gradient: byte value tracks (frame, position).
                (0..frame_bytes)
                    .map(|i| ((i as u32).wrapping_add(f * 7) % 251) as u8)
                    .collect()
            })
            .collect();
        let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let mut enc = ZmbzEncoder::new(W, H, PixelFormat::Xrgb8888, CompressionType::Zlib);
        let video = enc
            .encode_gop_atomic_video(&slices, None)
            .expect("encode gop");
        let body = zmbc_core::decompress(
            &video.gop_video_payload,
            CompressionType::Zlib,
            video.gop_video_uncompressed as usize,
        )
        .expect("decompress");
        (body, video.keyframe_decompressed, n - 1, W, H, BPP)
    }

    /// The default fixture: 21 frames, so batches of 8 leave a short tail.
    pub fn gop() -> (Vec<u8>, u32, u32, u16, u16, u8) {
        gop_of(21)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode a GOP the old way — every frame concatenated — as the oracle.
    fn whole_gop(
        decompressed: &[u8],
        kf_len: u32,
        n_minus_one: u32,
        w: u16,
        h: u16,
        bpp: u8,
    ) -> Vec<u8> {
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStreamDecoder::new(&mut dec, decompressed, kf_len, n_minus_one);
        let mut out = Vec::new();
        while let Some(f) = stream.try_next().expect("decode") {
            out.extend_from_slice(&f.pixels);
        }
        out
    }

    #[test]
    fn batched_output_is_byte_identical_to_a_whole_gop_decode() {
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop();
        let want = whole_gop(&body, kf_len, n_minus_one, w, h, bpp);

        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body.clone(), kf_len, n_minus_one + 1, w, h, 8);
        let mut got = Vec::new();
        loop {
            let n = stream.next_batch(&mut dec, 8).expect("batch");
            if n == 0 {
                break;
            }
            got.extend_from_slice(stream.batch_bytes(n));
        }
        assert_eq!(got.len(), want.len(), "total byte count must match");
        assert_eq!(got, want, "batched decode must equal the whole-GOP decode");
    }

    /// A `max_frames == 0` call must be a true no-op. Before the fix, the
    /// first call built a fresh `GopStreamDecoder` but never called
    /// `try_next()` on it (the `want` loop bound was 0), yet still saved
    /// `stream.position()` and flipped `at_start` to false — capturing the
    /// "not started" position `(keyframe_decompressed, total_frames)` and
    /// handing it to `resume` on the next real call, which then skipped the
    /// keyframe decode and decoded deltas against an uninitialised reference
    /// frame. Asserting the zero-batch return value alone would not catch
    /// this; the real invariant is that a zero-sized batch leaves state
    /// untouched, so the following real batch must match an uninterrupted
    /// decode of the same GOP.
    #[test]
    fn a_zero_sized_batch_is_a_no_op_and_does_not_corrupt_later_batches() {
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop();
        let want = whole_gop(&body, kf_len, n_minus_one, w, h, bpp);

        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 8);

        // A zero-sized batch up front must report 0 frames produced...
        let n0 = stream.next_batch(&mut dec, 0).expect("zero batch");
        assert_eq!(n0, 0, "a zero-sized batch produces no frames");

        // ...and must not have disturbed the stream's resume state: the
        // rest of the GOP, decoded in real batches from here, must be
        // byte-identical to an uninterrupted whole-GOP decode.
        let mut got = Vec::new();
        loop {
            let n = stream.next_batch(&mut dec, 8).expect("batch");
            if n == 0 {
                break;
            }
            got.extend_from_slice(stream.batch_bytes(n));
        }
        assert_eq!(got.len(), want.len(), "total byte count must match");
        assert_eq!(
            got, want,
            "a leading zero-sized batch must not corrupt subsequent decodes"
        );
    }

    #[test]
    fn a_short_final_batch_reports_its_real_frame_count() {
        // 5 frames in batches of 2 => 2, 2, 1, then 0.
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop_of(5);
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 2);
        let mut counts = Vec::new();
        loop {
            let n = stream.next_batch(&mut dec, 2).expect("batch");
            counts.push(n);
            if n == 0 {
                break;
            }
        }
        assert_eq!(counts, vec![2, 2, 1, 0]);
    }

    #[test]
    fn a_batch_larger_than_the_gop_yields_the_whole_gop_once() {
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop_of(3);
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 64);
        assert_eq!(stream.next_batch(&mut dec, 64).expect("batch"), 3);
        assert_eq!(stream.frames_remaining(), 0);
        assert_eq!(stream.next_batch(&mut dec, 64).expect("batch"), 0);
    }

    /// D3: opening a stream allocates nothing; the scratch grows to the
    /// batch actually decoded, never past `batch_max` frames.
    #[test]
    fn scratch_is_allocated_lazily_and_capped_by_batch_max() {
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop_of(5);
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 2);
        assert_eq!(stream.scratch.capacity(), 0, "no eager reserve");
        assert_eq!(stream.next_batch(&mut dec, 64).expect("batch"), 2);
        assert_eq!(stream.scratch.len(), 2 * stream.frame_size());
    }

    #[test]
    fn frames_remaining_counts_down_by_the_batch() {
        let (body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop_of(5);
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 2);
        assert_eq!(stream.frames_remaining(), 5);
        stream.next_batch(&mut dec, 2).expect("batch");
        assert_eq!(stream.frames_remaining(), 3);
    }

    /// Reproduces the exact shape of the bug this poisoning fixes: truncate
    /// `decompressed` to hold only the keyframe. The keyframe decode
    /// succeeds — mutating `decoder`'s stored reference frame — and then the
    /// very next frame in the same batch (the first delta) hits
    /// `TruncatedFrame` because there is nothing left to read. Before the
    /// fix, `next_batch` would return that error without saving position,
    /// but a *later* call would still attempt `GopStreamDecoder::resume`
    /// from the stale `cursor`/`frames_remaining` against a decoder that had
    /// already advanced past the keyframe — decoding deltas against the
    /// wrong reference frame instead of failing loudly. The fix must make
    /// every subsequent call fail fast instead.
    #[test]
    fn a_mid_batch_decode_failure_poisons_the_stream() {
        let (mut body, kf_len, n_minus_one, w, h, bpp) = super::test_fixture::gop_of(21);
        body.truncate(kf_len as usize);

        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, n_minus_one + 1, w, h, 8);

        let err1 = stream
            .next_batch(&mut dec, 8)
            .expect_err("truncated delta data must surface as a decode error");
        assert!(
            !err1.contains("cannot be resumed"),
            "the first failure must be the real decode error, not the poison message: {err1}"
        );

        // A second call must not attempt to resume from the inconsistent
        // cursor/decoder pair — it must fail fast with the poison error,
        // not silently decode garbage or produce a different, misleading
        // error from a bogus resume.
        let err2 = stream
            .next_batch(&mut dec, 8)
            .expect_err("a poisoned stream must never resume");
        assert!(
            err2.contains("cannot be resumed"),
            "expected the terminal poison error on retry, got: {err2}"
        );

        // And it stays poisoned — not just for the one retry.
        let err3 = stream.next_batch(&mut dec, 8).expect_err("still poisoned");
        assert!(err3.contains("cannot be resumed"));
    }
}
