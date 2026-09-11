//! `validate` subcommand — fast accept/reject of a `.zmbc` upload.
//!
//! Three checks, in cost order, targeting a sub-second verdict on the
//! strict reject path (no full decode):
//!
//! 1. **Header chunk** — first fourcc chunk must be `"ZMBC"`, content
//!    length must cover `HEADER_SIZE - 4`, and `ZmbcHeader::read`
//!    hard-rejects unknown magic/version/enums and reserved flag bits.
//! 2. **ZIDX walk** — `ZmbcIndex::parse_from_start` reads the §E.7
//!    at-start ZIDX chunk right after the header and verifies its CRC-32C,
//!    entry-count sanity (vs. header `gop_count`), and zero-size entries.
//!    A missing / corrupt index is itself a reject case.
//! 3. **First-GOP CRC spot-check** — seek to the first `"GOP\0"` chunk and
//!    verify its CRC-32C via `read_chunk`. This costs one full GOP read,
//!    so the strict sub-second path can defer deeper per-GOP CRCs to a
//!    background scan (`zmbc-encoder verify` does the full walk).
//!
//! The verdict is `Ok(())` for valid, `Err(reason)` for invalid — the CLI
//! prints `VALID`/`INVALID` and the caller (presign backend wrapper) can
//! gate `put_object` / catalog updates on it.

use std::fs::File;
use std::io::{BufReader, Cursor, Seek, SeekFrom};
use std::time::Instant;

use zmbc_core::{chunk::read_chunk, footer::ZmbcIndex, ZmbcHeader, HEADER_SIZE};

/// Run the fast validation checks and print a verdict.
///
/// `Ok(())`  — file passed all three checks (valid `.zmbc`).
/// `Err(msg)` — file failed one of the checks; `msg` names the first
/// failed stage. The CLI exits 1 on `Err`.
pub(crate) fn run_validate(input: &str, verbose: bool) -> Result<(), String> {
    let start = Instant::now();
    let file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut reader = BufReader::new(file);
    let file_size = reader.get_ref().metadata().map(|m| m.len()).unwrap_or(0);

    // ── 1. Header chunk ──────────────────────────────────────────────
    let (hdr_name, hdr_content) =
        read_chunk(&mut reader).map_err(|e| format!("header chunk: {e}"))?;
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
    // §E.7: the index always sits right after the ZMBC header chunk. The
    // parse verifies the chunk CRC and rejects zero-size /
    // mismatched-partition entries. A missing index is a reject case.
    // Passing 0 as declared_frames intentionally selects the
    // auto-derive mode (entry count is derived from the partition,
    // not compared against a declared value); the header's u24 gop_count
    // is passed as `declared_gops` so a stale index is rejected. The real
    // frame_count is cross-checked against it below.
    let mut index = ZmbcIndex::parse_from_start(&mut reader, 0, header.gop_count, file_size)
        .map_err(|e| format!("at-start index: {e}"))?;
    index.declared_frames = header.frame_count;

    if header.frame_count == 0 {
        return Err("frame_count is 0 — empty file cannot be a valid upload".to_string());
    }
    if index.gop_count() > header.frame_count as usize {
        return Err(format!(
            "index has {} GOP entries but header declares {} frames (each GOP has ≥1 frame)",
            index.gop_count(),
            header.frame_count
        ));
    }

    // ── 3. First-GOP CRC spot-check ──────────────────────────────────
    // §E.7 at-start files place the ZIDX chunk right after the header, so
    // the walk starts at the index's gop_base; legacy files may have a
    // leading META chunk. Skip non-GOP chunks until the
    // first `GOP\0` is found.
    reader
        .seek(SeekFrom::Start(index.gop_base))
        .map_err(|e| format!("seek to first GOP: {e}"))?;
    let first_payload = loop {
        let (name, payload) =
            read_chunk(&mut reader).map_err(|e| format!("first GOP chunk: {e}"))?;
        if &name == b"GOP\0" {
            break payload;
        }
        // Skip META / ZIDX / unknown leading chunks — resilient to the
        // §E.7 at-start index and future metadata-like chunks.
    };
    // `read_chunk` above already verified the stored CRC-32C against the
    // payload (it returns ChunkCrcMismatch on corruption), so the first-GOP
    // spot-check is complete at this point — no separate CRC pass needed.

    let elapsed = start.elapsed();

    if verbose {
        println!("VALID: {input}");
        println!(
            "  header: {}x{} {:?} ({} bpp), {} frame(s), {} fps",
            header.width,
            header.height,
            header.pixel_format,
            header.pixel_format.bpp(),
            header.frame_count,
            header.framerate.hz()
        );
        println!("  index: {} GOP entries at EOF", index.gop_count());
        println!(
            "  first GOP chunk: {} bytes, CRC-32C ok",
            first_payload.len()
        );
        println!("  checked in {:.3}s", elapsed.as_secs_f64());
    } else {
        println!(
            "VALID: {input} — {}x{} {:?} ({} bpp), {} frame(s), {} GOP(s), CRC-32C ok, {:.3}s",
            header.width,
            header.height,
            header.pixel_format,
            header.pixel_format.bpp(),
            header.frame_count,
            index.gop_count(),
            elapsed.as_secs_f64()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// Build a tiny chunked `.zmbc` fixture with `n_gops` GOP chunks,
    /// each containing `frames_per_gop` frames. Returns the file bytes
    /// and the header frame count.
    fn build_chunked_fixture(n_gops: usize, frames_per_gop: u16) -> (Vec<u8>, u32) {
        build_chunked_fixture_with_frame_count(n_gops, frames_per_gop, None)
    }

    /// Like [`build_chunked_fixture`] but lets the caller override the
    /// header `frame_count` (e.g. `Some(0)` for the empty-file reject
    /// path). The GOP blocks still carry `frames_per_gop` frames so the
    /// ZIDX/CRC checks stay meaningful.
    fn build_chunked_fixture_with_frame_count(
        n_gops: usize,
        frames_per_gop: u16,
        frame_count_override: Option<u32>,
    ) -> (Vec<u8>, u32) {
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
            frame_count: frame_count_override.unwrap_or(total_frames),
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

        (buf, total_frames)
    }

    /// Like [`build_chunked_fixture`] but lets the caller corrupt bytes
    /// after the fact (e.g. flip a GOP payload bit to trip the CRC).
    fn write_fixture_to(path: &str, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn validate_accepts_wellformed_chunked_file() {
        let (bytes, _) = build_chunked_fixture(3, 4);
        let path = std::env::temp_dir().join("zmbc-validate-ok.zmbc");
        let path = path.to_str().unwrap().to_string();
        write_fixture_to(&path, &bytes);

        let result = run_validate(&path, true);
        assert!(result.is_ok(), "valid file must pass: {result:?}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn validate_accepts_meta_chunk_after_gops() {
        // §E.7: the META chunk is **appended after the GOP stream** (the
        // at-start ZIDX gives the GOP stream end from the Σ of entry
        // sizes), so the validator must accept a trailing META chunk and
        // still spot-check the first GOP.
        let (bytes, _) = build_chunked_fixture(2, 4);
        let meta = zmbc_core::Metadata::single("title", "Test");
        let meta_content = zmbc_core::write_metadata(&meta).unwrap();
        let mut with_meta = Vec::new();
        with_meta.extend_from_slice(&bytes);
        write_chunk(&mut with_meta, b"META", &meta_content).unwrap();

        let path = std::env::temp_dir().join("zmbc-validate-meta.zmbc");
        let path = path.to_str().unwrap().to_string();
        write_fixture_to(&path, &with_meta);

        let result = run_validate(&path, false);
        assert!(result.is_ok(), "META after GOPs must pass: {result:?}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn validate_rejects_corrupted_first_gop_crc() {
        let (mut bytes, _) = build_chunked_fixture(2, 4);
        // Corrupt a byte inside the first GOP payload (past the ZMBC
        // chunk: 12 header + 32 content = 44).
        let gop_start = 44 + 12; // first GOP chunk header
        bytes[gop_start + 20] ^= 0xFF; // inside first GOP payload
        let path = std::env::temp_dir().join("zmbc-validate-badcrc.zmbc");
        let path = path.to_str().unwrap().to_string();
        write_fixture_to(&path, &bytes);

        let result = run_validate(&path, false);
        assert!(result.is_err(), "corrupted first GOP must fail");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("first GOP") || msg.contains("CRC"),
            "error should name the first-GOP CRC stage: {msg}"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn validate_rejects_truncated_header() {
        let (bytes, _) = build_chunked_fixture(1, 4);
        let path = std::env::temp_dir().join("zmbc-validate-short.zmbc");
        let path = path.to_str().unwrap().to_string();
        // Truncate to just past the ZMBC chunk header (12 bytes).
        write_fixture_to(&path, &bytes[..12]);

        let result = run_validate(&path, false);
        assert!(result.is_err(), "truncated header must fail");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn validate_rejects_missing_sentinel() {
        let (mut bytes, _) = build_chunked_fixture(1, 4);
        // Truncate the final 4 bytes of the last GOP chunk: the GOP stream
        // no longer matches the index's Σ-of-sizes, so the validation
        // walk rejects the file.
        bytes.truncate(bytes.len() - 4);
        let path = std::env::temp_dir().join("zmbc-validate-badsentinel.zmbc");
        let path = path.to_str().unwrap().to_string();
        write_fixture_to(&path, &bytes);

        let result = run_validate(&path, false);
        assert!(
            result.is_err(),
            "truncated GOP stream must fail (index walk reject)"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn validate_rejects_zero_frame_count() {
        // Header declares 0 frames (GOPs still carry 4 frames each, so
        // the ZIDX/CRC checks stay valid — only frame_count is bogus).
        let (bytes, _) = build_chunked_fixture_with_frame_count(1, 4, Some(0));
        let path = std::env::temp_dir().join("zmbc-validate-zeroframes.zmbc");
        let path = path.to_str().unwrap().to_string();
        write_fixture_to(&path, &bytes);

        let result = run_validate(&path, false);
        assert!(result.is_err(), "frame_count=0 must fail");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("frame_count"),
            "error should name frame_count: {msg}"
        );
        std::fs::remove_file(&path).ok();
    }
}
