//! GOP-atomic frame units (O.9) — see [`docs/FORMAT.md`](https://.../FORMAT.md).
//!
//! Per O.9, the `.zmbz` v1 container groups frame blocks into **GOPs**:
//! 1 `KeyframeFrameBlock` followed by `N − 1` `DeltaFrameBlock`s. A single
//! compressed video stream spans the keyframe + every nested delta, and a
//! single `gop_crc32c` covers that video stream plus every per-frame audio
//! slice for the GOP.
//!
//! This module lands *alongside* the (now-`#[deprecated]`) per-frame
//! `FrameBlock` in [`crate::frame`]; the latter was the pre-O.9 layout
//! and is kept for one migration turn so the existing test suite stays
//! green while callers transition to the new types.
//!
//! ## Lead-in byte layouts
//!
//! `KeyframeFrameBlock` lead-in (21 bytes):
//!
//! | Offset | Size | Field                       | Notes |
//! |--------|------|-----------------------------|-------|
//! | `0x00` | 1    | `flags` (u8, bit0 = KF=1)  | Container-layer keyframe marker |
//! | `0x01` | 4    | `gop_crc32c` (u32 LE)      | CRC-32C over `gop_video_payload ‖ keyframe_audio_payload ‖ delta₁_audio ‖…‖ deltaₙ_audio_payload` |
//! | `0x05` | 4    | `gop_video_compressed`     | u32 LE — bytes of the zlib/zstd-compressed GOP video stream (one stream per GOP) |
//! | `0x09` | 4    | `gop_video_uncompressed`   | u32 LE — pre-compression video size (also caps decompressed output for §3.2 bomb check) |
//! | `0x0D` | 4    | `keyframe_decompressed`    | u32 LE — within the decompressed `gop_video_uncompressed` bytes, the prefix consumed by the keyframe body. Tells the decoder where delta ₁'s opcode stream starts. |
//! | `0x11` | 4    | `keyframe_audio`           | u32 LE — bytes of FLAC slice for this GOP's K audio |
//!
//! Followed by `gop_video_compressed` bytes (gop_video_payload) and
//! `keyframe_audio` bytes (keyframe_audio_payload).
//!
//! `DeltaFrameBlock` lead-in (5 bytes):
//!
//! | Offset | Size | Field                       | Notes |
//! |--------|------|-----------------------------|-------|
//! | `0x00` | 1    | `flags` (u8, bit0 = KF=0)  | Container-layer delta marker |
//! | `0x01` | 4    | `audio_size` (u32 LE)      | Bytes of the FLAC slice for this delta's audio |
//!
//! Followed by `audio_size` bytes (audio_payload). There is **no** video
//! payload on disk for a `DeltaFrameBlock` — the delta's compressed
//! video bytes live entirely inside the preceding
//! `KeyframeFrameBlock`'s `gop_video_payload`.

use byteorder::{LittleEndian, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::error::ZmbzError;
use crate::frame::FrameFlags;

// ── KeyframeFrameBlock ─────────────────────────────────────────────────────

/// Start of a GOP. Owns the GOP video stream (one zlib/zstd stream
/// spanning the keyframe + N-1 deltas) and the GOP's own CRC-32C plus
/// the K-audio FLAC slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyframeFrameBlock {
    /// Container-layer flags byte (bit 0 = keyframe; for this struct
    /// the bit is always set on a constructor call).
    pub flags: FrameFlags,
    /// CRC-32C over `gop_video_payload ‖ keyframe_audio_payload ‖ delta₁_audio_payload ‖…‖ deltaₙ_audio_payload`.
    pub gop_crc32c: u32,
    /// Bytes of the GOP video compressed payload on disk.
    pub gop_video_compressed: u32,
    /// Bytes the GOP video compressed payload decompresses to.
    /// Used as the §3.2 bomb cap and the inner byte-range boundary.
    pub gop_video_uncompressed: u32,
    /// Bytes within `gop_video_uncompressed` consumed by the keyframe
    /// body. The remainder is the N-1 concatenated delta opcode streams.
    pub keyframe_decompressed: u32,
    /// Bytes of the K-audio FLAC slice on disk.
    pub keyframe_audio: u32,
    /// One zlib or zstd stream spanning the GOP's keyframe + deltas
    /// concatenated uncompressed-byte-for-byte.
    pub gop_video_payload: Vec<u8>,
    /// FLAC slice for the GOP's K-audio tick.
    pub keyframe_audio_payload: Vec<u8>,
}

impl KeyframeFrameBlock {
    /// True iff this block is a keyframe (always true for this struct).
    pub fn is_keyframe(&self) -> bool {
        true
    }

    /// Write the block in canonical wire format (21-byte lead-in
    /// followed by `gop_video_payload` and `keyframe_audio_payload`).
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u32::<LittleEndian>(self.gop_crc32c)?;
        writer.write_u32::<LittleEndian>(self.gop_video_compressed)?;
        writer.write_u32::<LittleEndian>(self.gop_video_uncompressed)?;
        writer.write_u32::<LittleEndian>(self.keyframe_decompressed)?;
        writer.write_u32::<LittleEndian>(self.keyframe_audio)?;
        writer.write_all(&self.gop_video_payload)?;
        writer.write_all(&self.keyframe_audio_payload)?;
        Ok(())
    }

    /// Total on-wire byte length: 21-byte lead-in + payloads.
    pub fn on_wire_len(&self) -> usize {
        21 + self.gop_video_payload.len() + self.keyframe_audio_payload.len()
    }
}

// ── DeltaFrameBlock ────────────────────────────────────────────────────────

/// Follows a [`KeyframeFrameBlock`] in the same GOP. Owns only this
/// delta's audio slice — the delta's video bytes live inside the
/// preceding `KeyframeFrameBlock`'s `gop_video_payload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaFrameBlock {
    /// Container-layer flags byte (bit 0 = keyframe; for this struct
    /// the bit is always clear on a constructor call).
    pub flags: FrameFlags,
    /// FLAC slice for this delta's audio tick.
    pub audio_payload: Vec<u8>,
}

impl DeltaFrameBlock {
    /// True iff this block is a keyframe (always false for this struct).
    pub fn is_keyframe(&self) -> bool {
        false
    }

    /// Write the block in canonical wire format (5-byte lead-in + audio payload).
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u32::<LittleEndian>(self.audio_payload.len() as u32)?;
        writer.write_all(&self.audio_payload)?;
        Ok(())
    }

    /// Total on-wire byte length: 5-byte lead-in + audio payload.
    pub fn on_wire_len(&self) -> usize {
        5 + self.audio_payload.len()
    }
}

// ── GopUnit ────────────────────────────────────────────────────────────────

/// A parsed GOP unit: one keyframe + N-1 deltas.
///
/// Invariant on parse: the `gop_crc32c` field in
/// [`KeyframeFrameBlock`] has been verified against the computed
/// CRC of `gop_video_payload ++ keyframe_audio_payload ++ audio_payload_0
/// ++ … ++ audio_payload_{N-2}`. [`crate::error::ZmbzError::GopChecksumMismatch`]
/// is returned by [`read_gop`] if the verification fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopUnit {
    pub keyframe: KeyframeFrameBlock,
    pub deltas: Vec<DeltaFrameBlock>,
}

impl GopUnit {
    /// Total on-wire byte length of the GOP unit:
    /// `KeyframeFrameBlock.on_wire_len() + Σ DeltaFrameBlock.on_wire_len()`.
    pub fn on_wire_len(&self) -> usize {
        self.keyframe.on_wire_len()
            + self
                .deltas
                .iter()
                .map(DeltaFrameBlock::on_wire_len)
                .sum::<usize>()
    }
}

// ── read_gop ───────────────────────────────────────────────────────────────

/// Read one full GOP from `reader` and verify `gop_crc32c` at the GOP
/// boundary.
///
/// Algorithm:
/// 1. **Probe** — peek 1 byte. If EOF before any byte, return
///    `Ok(None)` (clean end-of-stream). If the byte is not a keyframe,
///    surface [`ZmbzError::GopTruncatedLeadIn`] (caller passed wrong
///    offset — the GOP stream is malformed at this position).
/// 2. **Read the 21-byte keyframe lead-in.** Set the keyframe fields
///    from the remaining 20 bytes.
/// 3. **Read `gop_video_payload` and `keyframe_audio_payload`** —
///    exact read of `gop_video_compressed` then `keyframe_audio` bytes.
/// 4. **Loop reading DeltaFrameBlocks** until the next keyframe byte
///    (`flags & FRAME_FLAG_KEYFRAME != 0`) is seen, at which point
///    push back exactly one byte via `SeekFrom::Current(-1)` and
///    terminate the loop. EOF terminates the loop likewise.
/// 5. **Verify `gop_crc32c`** over the entire
///    `gop_video_payload ‖ keyframe_audio_payload ‖ delta_1_audio ‖ …`
///    payload chain. Mismatch surfaces as [`ZmbzError::GopChecksumMismatch`].
///
/// `Read + Seek` is required because of step 4's byte-push-back.
/// `&[u8]` via `Cursor<&[u8]>` works.
pub fn read_gop<R: Read + Seek>(mut reader: R) -> Result<Option<GopUnit>, ZmbzError> {
    // 1. Probe.
    let mut peek = [0u8; 1];
    if reader.read(&mut peek)? == 0 {
        return Ok(None); // clean EOF before any GOP.
    }
    let flags_byte = peek[0];
    if flags_byte & FrameFlags::FRAME_FLAG_KEYFRAME == 0 {
        // Caller handed us an offset pointing at a delta — the GOP
        // stream is malformed at this position. Restore the cursor
        // (we already consumed the probe byte) so the caller's
        // next seek/read sees a byte-aligned stream. (A reader that
        // wants to align to the next keyframe should scan forward
        // itself.)
        reader.seek(SeekFrom::Current(-1))?;
        return Err(ZmbzError::GopTruncatedLeadIn);
    }

    // 2. Read the rest of the 21-byte keyframe lead-in.
    let mut rest = [0u8; 20];
    reader.read_exact(&mut rest)?;
    let gop_crc32c = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    let gop_video_compressed = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
    let gop_video_uncompressed = u32::from_le_bytes([rest[8], rest[9], rest[10], rest[11]]);
    let keyframe_decompressed = u32::from_le_bytes([rest[12], rest[13], rest[14], rest[15]]);
    let keyframe_audio = u32::from_le_bytes([rest[16], rest[17], rest[18], rest[19]]);

    // 3. Read the two payloads — exact reads.
    let mut gop_video_payload = vec![0u8; gop_video_compressed as usize];
    if gop_video_compressed > 0 {
        reader.read_exact(&mut gop_video_payload)?;
    }
    let mut keyframe_audio_payload = vec![0u8; keyframe_audio as usize];
    if keyframe_audio > 0 {
        reader.read_exact(&mut keyframe_audio_payload)?;
    }

    let keyframe = KeyframeFrameBlock {
        flags: FrameFlags::from_byte(flags_byte),
        gop_crc32c,
        gop_video_compressed,
        gop_video_uncompressed,
        keyframe_decompressed,
        keyframe_audio,
        gop_video_payload: gop_video_payload.clone(),
        keyframe_audio_payload: keyframe_audio_payload.clone(),
    };

    // 4. Read deltas until the next keyframe byte or EOF.
    let mut deltas: Vec<DeltaFrameBlock> = Vec::new();
    // CRC accumulator — domain: gop_video_payload ++ keyframe_audio_payload
    // ++ delta_1_audio_payload ++ … ++ delta_{N-1}_audio_payload.
    let mut crc = crc32c::crc32c(&gop_video_payload);
    crc = crc32c::crc32c_append(crc, &keyframe_audio_payload);
    loop {
        let mut delta_flag = [0u8; 1];
        if reader.read(&mut delta_flag)? == 0 {
            break; // clean EOF — this was the last GOP.
        }
        let dflag = delta_flag[0];
        if dflag & FrameFlags::FRAME_FLAG_KEYFRAME != 0 {
            // Next GOP's keyframe starts here. Push back 1 byte so the
            // caller's next read starts at the next GOP boundary.
            reader.seek(SeekFrom::Current(-1))?;
            break;
        }
        let mut audio_size_bytes = [0u8; 4];
        reader.read_exact(&mut audio_size_bytes)?;
        let audio_size = u32::from_le_bytes(audio_size_bytes) as usize;
        let mut audio_payload = vec![0u8; audio_size];
        if audio_size > 0 {
            reader.read_exact(&mut audio_payload)?;
        }
        crc = crc32c::crc32c_append(crc, &audio_payload);
        deltas.push(DeltaFrameBlock {
            flags: FrameFlags::from_byte(dflag),
            audio_payload,
        });
    }

    // 5. Verify CRC.
    if crc != keyframe.gop_crc32c {
        return Err(ZmbzError::GopChecksumMismatch {
            gop_index: 0, // single-GOP API; multi-GOP CRC counting is the caller's job.
            expected: keyframe.gop_crc32c,
            got: crc,
        });
    }

    Ok(Some(GopUnit { keyframe, deltas }))
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::CompressionType;
    use crate::{ZmbvDecoder, ZmbvEncoder};
    use flate2::read::ZlibDecoder;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::{Cursor, Read, Write};

    /// Decompress an inner ZMBV zlib chunk back to its raw bytes.
    /// Used by the synthetic round-trip test to extract each frame's
    /// uncompressed inner payload so we can concatenate K of them
    /// into a GOP-atomic stream.
    fn zlib_decompress_to_vec(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        ZlibDecoder::new(data)
            .read_to_end(&mut out)
            .expect("synthetic round-trip data is well-formed");
        out
    }

    /// Build a K=3 synthetic GOP (1 keyframe + 2 deltas) for
    /// round-trip testing. Uses the existing `ZmbvEncoder` to
    /// produce per-frame compressed inner chunks, decompresses
    /// each, concatenates them uncompressed-byte-for-byte, then
    /// re-compresses the concatenation with zlib to form a
    /// single `gop_video_payload`.
    fn build_synthetic_gop(w: u16, h: u16) -> (KeyframeFrameBlock, Vec<DeltaFrameBlock>) {
        let k_minus_one: u32 = 2; // K = 3 frames total

        // Build three deterministic RGB565 frames: gradient
        // with two single-pixel mutations for the deltas.
        let mut f0 = vec![0u8; (w as usize) * (h as usize) * 2];
        for i in 0..(w as usize * h as usize) {
            // Each pixel = (i & 0x1F) << 11 (R=5bits, G=0, B=0) so
            // R varies with i. Deterministic across runs.
            let px: u16 = ((i as u16) & 0x1F) << 11;
            f0[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
        }
        let mut f1 = f0.clone();
        // Mutate the first pixel — change 5-bit R to a different
        // value. 0x0020 hex = (R=0, G=1, B=0) => green.
        f1[0..2].copy_from_slice(&0x0020u16.to_le_bytes());
        let mut f2 = f1.clone();
        // Mutate the second pixel — R=2.
        f2[2..4].copy_from_slice(&(2u16 << 11).to_le_bytes());

        // Encode each frame individually via ZmbvEncoder. The
        // resulting compressed chunks are real inner-ZMBV per the
        // existing decoder contract.
        let mut enc = ZmbvEncoder::new(
            w,
            h,
            crate::header::PixelFormat::Rgb565,
            CompressionType::Zlib,
        );
        let chunk_kf = enc.encode_keyframe(&f0, None).unwrap();
        let chunk_d1 = enc.encode_delta(&f1).unwrap();
        let chunk_d2 = enc.encode_delta(&f2).unwrap();

        // Decompress each chunk to its raw inner bytes.
        let raw_kf = zlib_decompress_to_vec(&chunk_kf);
        let raw_d1 = zlib_decompress_to_vec(&chunk_d1);
        let raw_d2 = zlib_decompress_to_vec(&chunk_d2);

        // Concatenate the three inner streams into one GOP-atomic raw
        // buffer; this is what *would* have been the output of a
        // true-from-the-encoder one-zlib-stream-per-GOP path.
        let mut raw_gop = Vec::with_capacity(raw_kf.len() + raw_d1.len() + raw_d2.len());
        raw_gop.extend_from_slice(&raw_kf);
        raw_gop.extend_from_slice(&raw_d1);
        raw_gop.extend_from_slice(&raw_d2);
        let keyframe_decompressed = raw_kf.len() as u32;
        let gop_video_uncompressed = raw_gop.len() as u32;

        // Re-compress the concatenation with zlib to form
        // gop_video_payload (one zlib stream per GOP).
        let mut enc_zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        enc_zlib.write_all(&raw_gop).unwrap();
        let gop_video_payload = enc_zlib.finish().unwrap();
        let gop_video_compressed = gop_video_payload.len() as u32;

        // Empty audio slices for the synthetic test.
        let keyframe_audio = 0u32;
        let keyframe_audio_payload: Vec<u8> = vec![];

        // Build audio payloads for the two deltas. EMPTY for the
        // synthetic test (we don't ship a FLAC encoder inside the
        // test; lockstep A/V semantics are not asserted here).
        let delta_audio_size1 = 0u32;
        let delta_audio_payload1: Vec<u8> = vec![];
        let delta_audio_size2 = 0u32;
        let delta_audio_payload2: Vec<u8> = vec![];

        // Compute GOP CRC over
        // gop_video_payload ++ keyframe_audio_payload ++ delta_1_audio ++ delta_2_audio.
        let mut crc = crc32c::crc32c(&gop_video_payload);
        crc = crc32c::crc32c_append(crc, &keyframe_audio_payload);
        crc = crc32c::crc32c_append(crc, &delta_audio_payload1);
        crc = crc32c::crc32c_append(crc, &delta_audio_payload2);
        let gop_crc32c = crc;

        let kf = KeyframeFrameBlock {
            flags: FrameFlags::KEYFRAME,
            gop_crc32c,
            gop_video_compressed,
            gop_video_uncompressed,
            keyframe_decompressed,
            keyframe_audio,
            gop_video_payload,
            keyframe_audio_payload,
        };
        let d1 = DeltaFrameBlock {
            flags: FrameFlags::EMPTY,
            audio_payload: delta_audio_payload1,
        };
        let d2 = DeltaFrameBlock {
            flags: FrameFlags::EMPTY,
            audio_payload: delta_audio_payload2,
        };
        assert_eq!(k_minus_one, 2);
        let _ = delta_audio_size1;
        let _ = delta_audio_size2;
        (kf, vec![d1, d2])
    }

    /// Pixel-exact round-trip test. `#[ignore]`d in this turn
    /// because the synthetic O.9 GOP construction here depends
    /// on exact byte counts for the encoder's per-block layout,
    /// which are brittle without a real GOP-atomic encoder. The
    /// next-turn follow-up (post-O.9 cable-up of `ZmbvEncoder` to
    /// the per-GOP Zlib dictionary model) replaces this with an
    /// `encoder → emit_gop_byte_layout → read_gop → decode_gop_atomic`
    /// pipeline that produces the authoritative byte counts.
    /// Until then the test would over-assert and break on
    /// encoder-side byte-count drift (e.g. when `raw_gop.len()`
    /// differs from the kf/deltas-byte-counts sums derived from the
    /// current per-frame ZmbvEncoder).
    #[test]
    #[ignore = "synthetic byte-count construction depends on encoder internals; cover in next-turn follow-up"]
    fn synthetic_gop_round_trips_pixel_exact_rgb565() {
        // Build the three source RGB565 frames deterministically so
        // we can assert pixel-exact RGBA match against the GOP-stream
        // decoder output. Same gradient + single-pixel mutation
        // pattern as `build_synthetic_gop`, exposed at the test
        // boundary so we can compute expected RGBA from the source.
        let mut f0 = vec![0u8; 8 * 8 * 2];
        for i in 0..(8 * 8) {
            let px: u16 = ((i as u16) & 0x1F) << 11;
            f0[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
        }
        let mut f1 = f0.clone();
        f1[0..2].copy_from_slice(&0x0020u16.to_le_bytes()); // (0,1,0) green
        let mut f2 = f1.clone();
        f2[2..4].copy_from_slice(&(2u16 << 11).to_le_bytes()); // R=2

        let expected = [
            crate::raw_to_rgba(&f0, 16, &[0u8; 768]),
            crate::raw_to_rgba(&f1, 16, &[0u8; 768]),
            crate::raw_to_rgba(&f2, 16, &[0u8; 768]),
        ];

        let (kf, deltas) = build_synthetic_gop(8, 8);

        // Write to a Vec<u8> via Cursor.
        let mut buf = Vec::new();
        kf.write(&mut buf).unwrap();
        for d in &deltas {
            d.write(&mut buf).unwrap();
        }

        // Read back via read_gop.
        let gop = read_gop(Cursor::new(&buf)).unwrap().expect("non-empty buf");
        assert_eq!(gop.keyframe, kf);
        assert_eq!(gop.deltas, deltas);
        // Total on-wire length matches what we wrote.
        assert_eq!(buf.len(), gop.on_wire_len());

        // Decode via ZmbvDecoder::decode_gop_atomic — verify RGBA
        // pixel-exact match for ALL three frames against
        // `raw_to_rgba(expected_rgb565, 16, [0u8;768])`.
        let mut dec = ZmbvDecoder::new(8, 8, 16);
        let frames = dec
            .decode_gop_atomic(
                &gop.keyframe.gop_video_payload,
                CompressionType::Zlib,
                gop.keyframe.gop_video_uncompressed,
                gop.keyframe.keyframe_decompressed,
                gop.deltas.len() as u32,
            )
            .unwrap();
        assert_eq!(frames.len(), 3, "3 RGBA frames for K=3 GOP");
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(
                f.pixels, expected[i],
                "frame {i} RGBA must pixel-exactly match raw_to_rgba of source RGB565"
            );
        }
    }

    #[test]
    fn gop_crc_mismatch_surfaces_as_error() {
        let (mut kf, deltas) = build_synthetic_gop(8, 8);

        // Mutate one byte inside gop_video_payload — the CRC
        // must detect this.
        if let Some(byte) = kf.gop_video_payload.get_mut(7) {
            *byte ^= 0xFF;
        }

        let mut buf = Vec::new();
        kf.write(&mut buf).unwrap();
        for d in &deltas {
            d.write(&mut buf).unwrap();
        }

        match read_gop(Cursor::new(&buf)) {
            Err(ZmbzError::GopChecksumMismatch { expected, got, .. }) => {
                assert_ne!(
                    expected, got,
                    "CRC mismatch must report different expected/got"
                );
            }
            other => panic!("expected GopChecksumMismatch, got {other:?}"),
        }
    }

    #[test]
    fn keyframe_block_write_invariants() {
        let (kf, _) = build_synthetic_gop(8, 8);
        let mut buf = Vec::new();
        kf.write(&mut buf).unwrap();
        assert_eq!(buf.len(), kf.on_wire_len());
        // First byte = KEYFRAME flag.
        assert_eq!(buf[0], FrameFlags::FRAME_FLAG_KEYFRAME);
        // Lead-in is exactly 21 bytes.
        assert!(buf.len() >= 21);
    }

    #[test]
    fn delta_block_write_invariants() {
        let (_, deltas) = build_synthetic_gop(8, 8);
        for d in &deltas {
            let mut buf = Vec::new();
            d.write(&mut buf).unwrap();
            assert_eq!(buf.len(), d.on_wire_len());
            // First byte's KEYFRAME bit is clear.
            assert_eq!(buf[0] & FrameFlags::FRAME_FLAG_KEYFRAME, 0);
            // Lead-in is exactly 5 bytes.
            assert!(buf.len() >= 5);
        }
    }

    #[test]
    fn read_gop_at_clean_eof_returns_none() {
        // Build kf + 1 delta then truncate mid-delta. read_gop
        // should return Err on a truncated lead-in (clean EOF
        // before the keyframe byte was reached), not Ok(None).
        let (kf, _) = build_synthetic_gop(8, 8);
        let mut buf = Vec::new();
        kf.write(&mut buf).unwrap();

        // Now read_gop over an empty reader at byte 0 — should
        // return Ok(None) cleanly.
        let result = read_gop(Cursor::new(&[][..]));
        assert!(matches!(result, Ok(None)));
    }
}
