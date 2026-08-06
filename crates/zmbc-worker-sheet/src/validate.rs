//! Fast accept/reject of an in-memory `.zmbc`.
//!
//! Mirrors `zmbc-inspect validate` on a `&[u8]` instead of a file, so the same
//! three checks run inside the Cloudflare Worker:
//!
//! 1. **Header chunk** — first fourcc must be `"ZMBC"`, content long enough to
//!    cover `HEADER_SIZE - 4`, and `ZmbcHeader::read` hard-rejects unknown
//!    magic/version/enums and reserved flag bits.
//! 2. **ZIDX walk** — `ZmbcIndex::parse_from_start` reads the §E.7
//!    at-start ZIDX chunk right after the header and verifies its CRC-32C,
//!    entry-count sanity, and zero-size entries. A missing / corrupt
//!    index is itself a reject.
//! 3. **First-GOP CRC spot-check** — `read_chunk` verifies the stored CRC-32C
//!    against the first `"GOP\0"` chunk's payload.
//!
//! The verdict is `Ok(ValidateOutcome)` for valid input, `Err(reason)` naming
//! the first failed stage otherwise.

use std::io::Cursor;

use zmbc_core::{chunk::read_chunk, footer::ZmbcIndex, ZmbcHeader, HEADER_SIZE};

/// Result of a successful validation.
#[derive(Debug, Clone)]
pub struct ValidateOutcome {
    /// Parsed header (after the `"ZMBC"` chunk is stripped).
    pub header: ZmbcHeader,
    /// Number of GOP entries in the footer index.
    pub gop_count: usize,
    /// Header's declared frame count.
    pub frame_count: u32,
    /// Size of the first GOP chunk's payload in bytes.
    pub first_gop_payload_len: usize,
}

/// Validate a full in-memory `.zmbc` file.
pub fn validate_zmbc(bytes: &[u8]) -> Result<ValidateOutcome, String> {
    let mut cur = Cursor::new(bytes);
    let file_size = bytes.len() as u64;

    // ── 1. Header chunk ──────────────────────────────────────────────
    let (hdr_name, hdr_content) = read_chunk(&mut cur).map_err(|e| format!("header chunk: {e}"))?;
    if &hdr_name != b"ZMBC" {
        return Err(format!(
            "first chunk is '{}', expected 'ZMBC'",
            String::from_utf8_lossy(&hdr_name)
        ));
    }
    if hdr_content.len() < HEADER_SIZE - 4 {
        return Err(format!(
            "header content too short: {} bytes (expected {})",
            hdr_content.len(),
            HEADER_SIZE - 4
        ));
    }
    let mut full_hdr = Vec::with_capacity(HEADER_SIZE);
    full_hdr.extend_from_slice(b"ZMBC");
    full_hdr.extend_from_slice(&hdr_content[..HEADER_SIZE - 4]);
    let header =
        ZmbcHeader::read(&mut Cursor::new(&full_hdr)).map_err(|e| format!("bad header: {e}"))?;

    // ── 2. ZIDX walk ─────────────────────────────────────────────────
    // §E.7: the index always sits right after the ZMBC header chunk.
    // Passing 0 declared_frames selects the auto-derive mode;
    // the real frame_count is cross-checked against it below. The
    // header's u24 gop_count is passed as `declared_gops` so a stale
    // index (mid-write / wrong reservation) is rejected.
    let mut index = ZmbcIndex::parse_from_start(&mut cur, 0, header.gop_count, file_size)
        .map_err(|e| format!("at-start index: {e}"))?;
    index.declared_frames = header.frame_count;

    if header.frame_count == 0 {
        return Err("frame_count is 0 — empty file cannot be a valid upload".to_string());
    }
    let gop_count = index.gop_count();
    if gop_count > header.frame_count as usize {
        return Err(format!(
            "index has {gop_count} GOP entries but header declares {} frames (each GOP has ≥1 frame)",
            header.frame_count
        ));
    }

    // ── 3. First-GOP CRC spot-check ──────────────────────────────────
    // §E.7 at-start files place the ZIDX chunk right after the header, so
    // the walk starts at the index's gop_base.
    cur.set_position(index.gop_base);
    let (first_name, first_payload) =
        read_chunk(&mut cur).map_err(|e| format!("first GOP chunk: {e}"))?;
    if &first_name != b"GOP\0" {
        return Err(format!(
            "first content chunk is '{}', expected 'GOP\\0'",
            String::from_utf8_lossy(&first_name)
        ));
    }
    // read_chunk verified the stored CRC-32C against the payload already
    // (returns ChunkCrcMismatch on corruption), so no separate CRC pass.

    Ok(ValidateOutcome {
        frame_count: header.frame_count,
        header,
        gop_count,
        first_gop_payload_len: first_payload.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// §E.7 at-start fixture: ZMBC header chunk | ZIDX (u32 count +
    /// 5-byte entries) | GOP chunks.
    fn build_chunked_fixture(n_gops: usize, frames_per_gop: u16) -> Vec<u8> {
        let width: u16 = 8;
        let height: u16 = 8;
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zlib;
        let total_frames = (n_gops as u32) * (frames_per_gop as u32);

        let header = zmbc_core::ZmbcHeader {
            width,
            height,
            pixel_format,
            compression,
            audio_codec: zmbc_core::AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            audio_bits_per_sample: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: total_frames,
            flags: HeaderFlags::EMPTY,
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            gop_count: n_gops as u32,
        };

        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        // Encode GOP blocks first — sizes are needed before the ZIDX.
        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let mut gop_chunks: Vec<Vec<u8>> = Vec::new();
        let mut gop_sizes: Vec<u32> = Vec::new();
        for gop_idx in 0..n_gops {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop as usize);
            for fi in 0..frames_per_gop as usize {
                let id = (gop_idx * frames_per_gop as usize + fi) as u8;
                frames.push(vec![id; width as usize * height as usize * 2]);
            }
            let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();
            let block = GopBlock::with_audio(
                frames_per_gop,
                video,
                GopAudioStream::default(),
                width,
                height,
                0xFF,
            );
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            let chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32;
            gop_chunks.push(block_bytes);
            gop_sizes.push(chunk_size);
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content =
            Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + n_gops * INDEX_ENTRY_SIZE_AT_START);
        zidx_content.extend_from_slice(&(n_gops as u32).to_le_bytes());
        for &size in &gop_sizes {
            zidx_content.extend_from_slice(&size.to_le_bytes());
            zidx_content.push(frames_per_gop.min(u8::MAX as u16) as u8);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for block_bytes in &gop_chunks {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    #[test]
    fn accepts_wellformed_chunked_file() {
        let bytes = build_chunked_fixture(3, 4);
        let outcome = validate_zmbc(&bytes).expect("valid file must pass");
        assert_eq!(outcome.gop_count, 3);
        assert_eq!(outcome.frame_count, 12);
        assert!(outcome.first_gop_payload_len > 0);
    }

    #[test]
    fn rejects_corrupted_first_gop_crc() {
        let mut bytes = build_chunked_fixture(2, 4);
        // First GOP chunk starts after header chunk (44) + ZIDX chunk
        // (12 + 4 + 2×5 = 26) = offset 70.
        let gop_start = 44 + 12 + 4 + 2 * INDEX_ENTRY_SIZE_AT_START;
        bytes[gop_start + 20] ^= 0xFF;
        let err = validate_zmbc(&bytes).unwrap_err();
        assert!(err.contains("first GOP") || err.contains("CRC"), "{err}");
    }

    #[test]
    fn rejects_truncated_header() {
        let bytes = build_chunked_fixture(1, 4);
        let err = validate_zmbc(&bytes[..12]).unwrap_err();
        assert!(err.contains("header"), "{err}");
    }

    #[test]
    fn rejects_bogus_index_crc() {
        // §E.7: no sentinel anymore — a corrupt ZIDX chunk (bad CRC) must
        // be rejected as a bogus index.
        let mut bytes = build_chunked_fixture(1, 4);
        let zidx_content_start = 44 + 12; // chunk header of the ZIDX
        let zidx_content_len = ZIDX_AT_START_COUNT_SIZE + 1 * INDEX_ENTRY_SIZE_AT_START;
        bytes[zidx_content_start + 6] ^= 0xFF;
        let err = validate_zmbc(&bytes).unwrap_err();
        assert!(
            err.contains("index") || err.contains("CRC") || err.contains("ZIDX"),
            "{err}"
        );
        let _ = zidx_content_len;
    }

    #[test]
    fn rejects_empty_input() {
        let err = validate_zmbc(&[]).unwrap_err();
        assert!(!err.is_empty());
    }
}
