#![allow(clippy::doc_lazy_continuation)]
//! Fourcc-chunked block I/O — uniform `[name / length / CRC32C / content]`
//! wrapper around every top-level container block.
//!
//! Each chunk is 12 bytes of header followed by `length` bytes of content:
//!
//! | Offset | Size | Field | Notes |
//! |--------|------|-------|-------|
//! | `0x00` | 4 | `name` | Four-character code identifying the chunk type (`b"ZMBC"`, `b"GOP\0"`, `b"META"`, `b"ZIDX"`) |
//! | `0x04` | 4 | `length` | u32 LE — byte length of `content` (not including the 12-byte header) |
//! | `0x08` | 4 | `crc32c` | u32 LE — CRC-32C of `content` |
//!
//! The crate-level `read_chunk` composes `read_chunk_header` → `read_chunk_payload`
//! → `verify_chunk_crc` in one call for convenience. Callers that need
//! forward-compatible unknown-chunk skipping can use the three lower-level
//! functions directly: read the header, check the name, seek past `length`
//! bytes if unknown, verify the CRC if known.

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use crc32c::crc32c_append;
use std::io::{Read, Write};

use crate::error::ZmbzError;

// ── Constants ─────────────────────────────────────────────────────────────

/// Size of a chunk header in bytes: 4 (name) + 4 (length) + 4 (CRC-32C).
pub const CHUNK_HEADER_SIZE: usize = 12;

// ── ChunkHeader ───────────────────────────────────────────────────────────

/// The 12-byte wrapper prefixing every top-level container block.
///
/// Four-character code names use printable ASCII — three-character codes are
/// right-padded with `\0` (e.g. `b"GOP\0"`); four-character codes use all four
/// bytes (e.g. `b"ZMBC"`, `b"META"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkHeader {
    /// Four-character chunk type identifier (e.g. `b"ZMBC"`, `b"GOP\0"`,
    /// `b"META"`, `b"ZIDX"`).
    pub name: [u8; 4],
    /// Byte length of the chunk content (NOT including this 12-byte header).
    pub length: u32,
    /// CRC-32C of the chunk content (not including the header).
    pub crc32c: u32,
}

impl ChunkHeader {
    /// Read a [`ChunkHeader`] from `reader` (exactly [`CHUNK_HEADER_SIZE`] bytes).
    pub fn read(mut reader: impl Read) -> Result<Self, ZmbzError> {
        let mut name = [0u8; 4];
        reader.read_exact(&mut name)?;
        let length = reader.read_u32::<LittleEndian>()?;
        let crc32c = reader.read_u32::<LittleEndian>()?;
        Ok(Self {
            name,
            length,
            crc32c,
        })
    }

    /// Write this header to `writer`.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_all(&self.name)?;
        writer.write_u32::<LittleEndian>(self.length)?;
        writer.write_u32::<LittleEndian>(self.crc32c)?;
        Ok(())
    }

    /// Human-readable name for log/diagnostic output.
    pub fn name_str(&self) -> String {
        String::from_utf8_lossy(&self.name).into_owned()
    }
}

// ── CRC helpers ───────────────────────────────────────────────────────────

/// Compute the CRC-32C of `content` starting from 0.
///
/// This is the same computation used by [`write_chunk`] to stamp the
/// `crc32c` field, so callers can pre-compute the CRC without writing.
pub fn compute_chunk_crc(content: &[u8]) -> u32 {
    crc32c_append(0, content)
}

/// Verify that `header.crc32c` matches the computed CRC-32C of `payload`.
///
/// Returns `Ok(())` on match, or [`ZmbzError::ChunkCrcMismatch`] on mismatch.
pub fn verify_chunk_crc(header: &ChunkHeader, payload: &[u8]) -> Result<(), ZmbzError> {
    let computed = compute_chunk_crc(payload);
    if computed == header.crc32c {
        Ok(())
    } else {
        Err(ZmbzError::ChunkCrcMismatch {
            name: header.name,
            expected: header.crc32c,
            computed,
        })
    }
}

// ── Write ─────────────────────────────────────────────────────────────────

/// Write a complete chunk: header + CRC-32C + content.
///
/// Equivalent to constructing a [`ChunkHeader`] with `compute_chunk_crc(content)`
/// and then writing the header followed by `content`.
pub fn write_chunk(
    mut writer: impl Write,
    name: &[u8; 4],
    content: &[u8],
) -> Result<(), ZmbzError> {
    let crc32c = compute_chunk_crc(content);
    let header = ChunkHeader {
        name: *name,
        length: content.len() as u32,
        crc32c,
    };
    header.write(&mut writer)?;
    writer.write_all(content)?;
    Ok(())
}

// ── Read ──────────────────────────────────────────────────────────────────

/// Low-level: read a chunk header without consuming the payload.
///
/// Use this when you need to inspect the chunk name before deciding
/// whether to read or skip the payload (forward-compatible unknown-chunk
/// skipping).
pub fn read_chunk_header(mut reader: impl Read) -> Result<ChunkHeader, ZmbzError> {
    ChunkHeader::read(&mut reader)
}

/// Up-front allocation for [`read_chunk_payload`]. Larger payloads grow the
/// buffer as bytes actually arrive.
const PAYLOAD_PREALLOC_CAP: usize = 1 << 20;

/// Low-level: read exactly `length` bytes of chunk content from `reader`.
///
/// `length` comes from the (untrusted) chunk header, so it is never used
/// as an allocation size on its own: at most [`PAYLOAD_PREALLOC_CAP`] is
/// reserved up front and the buffer grows only with bytes the reader really
/// delivers. A few-byte file declaring a 4 GiB chunk therefore fails with
/// `UnexpectedEof` after reading what exists, instead of aborting on a
/// 4 GiB allocation.
///
/// Does NOT verify the CRC — callers who need integrity checking should
/// call [`verify_chunk_crc`] after reading.
pub fn read_chunk_payload(reader: impl Read, length: u32) -> Result<Vec<u8>, ZmbzError> {
    let want = length as usize;
    let mut buf = Vec::with_capacity(want.min(PAYLOAD_PREALLOC_CAP));
    reader.take(u64::from(length)).read_to_end(&mut buf)?;
    if buf.len() != want {
        return Err(ZmbzError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("chunk payload truncated: {} of {want} bytes", buf.len()),
        )));
    }
    Ok(buf)
}

/// Read a full chunk — header + content — and verify the CRC-32C.
///
/// Returns the chunk name and content on success. On CRC mismatch,
/// returns [`ZmbzError::ChunkCrcMismatch`].
///
/// For forward-compatible skipping of unknown chunk types, use
/// [`read_chunk_header`] + [`read_chunk_payload`] + [`verify_chunk_crc`]
/// separately so you can skip the payload without reading it.
pub fn read_chunk(mut reader: impl Read) -> Result<([u8; 4], Vec<u8>), ZmbzError> {
    let header = read_chunk_header(&mut reader)?;
    let payload = read_chunk_payload(&mut reader, header.length)?;
    verify_chunk_crc(&header, &payload)?;
    Ok((header.name, payload))
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // ── Round-trip ──────────────────────────────────────────────────────

    #[test]
    fn round_trip_single_chunk() {
        let name = *b"GOP\0";
        let content = b"hello world";
        let mut buf = Vec::new();
        write_chunk(&mut buf, &name, content).unwrap();
        assert_eq!(buf.len(), CHUNK_HEADER_SIZE + content.len());

        let (got_name, got_content) = read_chunk(Cursor::new(&buf)).unwrap();
        assert_eq!(got_name, name);
        assert_eq!(got_content, content);
    }

    #[test]
    fn round_trip_empty_content() {
        let name = *b"FOOT";
        let content: &[u8] = &[];
        let mut buf = Vec::new();
        write_chunk(&mut buf, &name, content).unwrap();
        assert_eq!(buf.len(), CHUNK_HEADER_SIZE);

        let (got_name, got_content) = read_chunk(Cursor::new(&buf)).unwrap();
        assert_eq!(got_name, name);
        assert!(got_content.is_empty());
    }

    #[test]
    fn round_trip_large_content() {
        let name = *b"ZMBC";
        let content = vec![0xABu8; 4096];
        let mut buf = Vec::new();
        write_chunk(&mut buf, &name, &content).unwrap();
        assert_eq!(buf.len(), CHUNK_HEADER_SIZE + 4096);

        let (got_name, got_content) = read_chunk(Cursor::new(&buf)).unwrap();
        assert_eq!(got_name, name);
        assert_eq!(got_content, content);
    }

    #[test]
    fn round_trip_all_four_chunk_types() {
        let chunks: &[(&[u8; 4], &[u8])] = &[
            (b"ZMBC", b"header content"),
            (b"GOP\0", b"gop payload"),
            (b"META", b"metadata json"),
            (b"ZIDX", b"index array plus sentinel"),
        ];
        let mut buf = Vec::new();
        for (name, content) in chunks {
            write_chunk(&mut buf, name, content).unwrap();
        }

        let mut cursor = Cursor::new(&buf);
        for (expected_name, expected_content) in chunks {
            let (name, content) = read_chunk(&mut cursor).unwrap();
            assert_eq!(name, **expected_name);
            assert_eq!(content, *expected_content);
        }
    }

    // ── CRC verification ────────────────────────────────────────────────

    #[test]
    fn crc_mismatch_detected() {
        let name = *b"GOP\0";
        let content = b"original content";
        let mut buf = Vec::new();
        write_chunk(&mut buf, &name, content).unwrap();

        // Corrupt the content byte at offset 20 (past the 12-byte header).
        buf[20] ^= 0xFF;

        let result = read_chunk(Cursor::new(&buf));
        match result {
            Err(ZmbzError::ChunkCrcMismatch {
                name: err_name,
                expected,
                computed,
            }) => {
                assert_eq!(&err_name, b"GOP\0");
                assert_ne!(expected, computed);
            }
            other => panic!("expected ChunkCrcMismatch, got {other:?}"),
        }
    }

    #[test]
    fn crc_mismatch_in_header_still_reads_correct_name() {
        let name = *b"META";
        let content = b"metadata";
        let mut buf = Vec::new();
        write_chunk(&mut buf, &name, content).unwrap();

        // Corrupt one byte of the content.
        buf[CHUNK_HEADER_SIZE + 1] ^= 0x01;

        let err = read_chunk(Cursor::new(&buf)).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("META"), "error should name the chunk: {msg}");
        assert!(msg.contains("CRC"), "error should mention CRC: {msg}");
    }

    // ── Low-level API ───────────────────────────────────────────────────

    #[test]
    fn low_level_read_header_then_skip() {
        // Write two chunks; skip the first one by reading its header only.
        let mut buf = Vec::new();
        write_chunk(&mut buf, b"SKIP", b"skip me").unwrap();
        write_chunk(&mut buf, b"READ", b"read me").unwrap();

        let mut cursor = Cursor::new(&buf);

        // Read first header, skip its payload.
        let hdr = read_chunk_header(&mut cursor).unwrap();
        assert_eq!(&hdr.name, b"SKIP");
        assert_eq!(hdr.length, 7);
        // Skip by advancing past the payload.
        let mut skip_buf = vec![0u8; hdr.length as usize];
        cursor.read_exact(&mut skip_buf).unwrap();

        // Read second chunk fully.
        let (name, content) = read_chunk(&mut cursor).unwrap();
        assert_eq!(&name, b"READ");
        assert_eq!(content, b"read me");
    }

    #[test]
    fn low_level_verify_crc_separately() {
        let content = b"verify me";
        let crc = compute_chunk_crc(content);
        let header = ChunkHeader {
            name: *b"TEST",
            length: content.len() as u32,
            crc32c: crc,
        };
        assert!(verify_chunk_crc(&header, content).is_ok());

        // Bad CRC.
        let bad_header = ChunkHeader {
            name: *b"TEST",
            length: content.len() as u32,
            crc32c: 0xDEAD_BEEF,
        };
        assert!(verify_chunk_crc(&bad_header, content).is_err());
    }

    // ── Deterministic CRC ───────────────────────────────────────────────

    #[test]
    fn crc_is_deterministic() {
        let a = compute_chunk_crc(b"hello");
        let b = compute_chunk_crc(b"hello");
        assert_eq!(a, b);
    }

    #[test]
    fn crc_differs_for_different_content() {
        let a = compute_chunk_crc(b"hello");
        let b = compute_chunk_crc(b"world");
        assert_ne!(a, b);
    }

    // ── Edge cases ──────────────────────────────────────────────────────

    #[test]
    fn read_chunk_header_truncated_input() {
        let buf = vec![0u8; 5]; // too short for a 12-byte header
        let err = read_chunk_header(Cursor::new(&buf)).unwrap_err();
        assert!(
            matches!(err, ZmbzError::Io(_)),
            "expected Io error for truncated input, got {err:?}"
        );
    }

    #[test]
    fn read_chunk_payload_huge_declared_length_does_not_preallocate() {
        // A 12-byte header claiming ~4 GiB followed by 5 real bytes: must be
        // a clean truncation error, never a 4 GiB allocation.
        let mut buf = Vec::new();
        buf.extend_from_slice(b"GOP\0");
        buf.extend_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"short");
        let mut cursor = Cursor::new(&buf);
        let hdr = read_chunk_header(&mut cursor).unwrap();
        let err = read_chunk_payload(&mut cursor, hdr.length).unwrap_err();
        match err {
            ZmbzError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof),
            other => panic!("expected UnexpectedEof, got {other:?}"),
        }
    }

    #[test]
    fn read_chunk_payload_truncated() {
        let mut buf = Vec::new();
        write_chunk(&mut buf, b"GOP\0", b"full content").unwrap();
        // Truncate the last 3 bytes.
        buf.truncate(buf.len() - 3);

        let mut cursor = Cursor::new(&buf);
        let hdr = read_chunk_header(&mut cursor).unwrap();
        let err = read_chunk_payload(&mut cursor, hdr.length).unwrap_err();
        assert!(
            matches!(err, ZmbzError::Io(_)),
            "expected Io error for truncated payload, got {err:?}"
        );
    }

    #[test]
    fn chunk_header_size_constant() {
        assert_eq!(CHUNK_HEADER_SIZE, 12);
    }

    #[test]
    fn write_chunk_updates_position() {
        let mut buf = Vec::new();
        write_chunk(&mut buf, b"GOP\0", b"abc").unwrap();
        assert_eq!(buf.len(), CHUNK_HEADER_SIZE + 3);
    }

    #[test]
    fn name_str_handles_non_utf8() {
        let hdr = ChunkHeader {
            name: [0xFF, 0xFE, 0xFD, 0xFC],
            length: 0,
            crc32c: 0,
        };
        let s = hdr.name_str();
        assert!(!s.is_empty());
    }
}
