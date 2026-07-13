#![allow(clippy::doc_lazy_continuation)]
//! Metadata tags for `.zmbc` files — title, author, capture date, description,
//! tags, and custom chunks stored in a simple chunked binary format between
//! the footer index and the trailer.
//!
//! ## Wire layout
//!
//! The metadata block sits after the per-GOP index array and before the
//! 16-byte trailer. Its presence is indicated by `metadata_size > 0` in the
//! header (offset `0x21`, u32 LE). The block is:
//!
//! ```text
//! [4-byte magic "META"]
//! [Chunk 0: Tag(4B) + Length(2B u16 LE) + Payload(N)]
//! [Chunk 1: …]
//! ```
//!
//! ## Known tags
//!
//! | Tag    | Field          | Payload type              |
//! |--------|----------------|---------------------------|
//! | `TITL` | `title`        | UTF-8 string              |
//! | `AUTH` | `author`       | UTF-8 string              |
//! | `DATE` | `capture_date` | UTF-8 string (ISO 8601)   |
//! | `DESC` | `description`  | UTF-8 string              |
//! | `TAGS` | `tags`         | `\0`-delimited UTF-8 list |
//! | `POUT` | `pouet_id`     | u32 little-endian         |
//!
//! Unknown tags are preserved in `custom` as raw byte slices so
//! forward-compatible readers/writers can round-trip them unchanged.

use crate::error::ZmbzError;

/// ASCII `"META"` — magic bytes at the start of the metadata block.
pub const METADATA_MAGIC: [u8; 4] = *b"META";

/// Size of the metadata block lead-in: 4-byte magic.
pub const METADATA_LEAD_IN: usize = 4;

/// Size of one chunk header: 4-byte tag + 2-byte length.
pub const CHUNK_HEADER_SIZE: usize = 6;

/// Minimum legal chunk: valid tag + 0 payload = 6 bytes.
pub const CHUNK_MIN_SIZE: usize = CHUNK_HEADER_SIZE;

// ── Tag constants ─────────────────────────────────────────────────────────

/// Title tag — `"TITL"`.
pub const TAG_TITLE: [u8; 4] = *b"TITL";
/// Author tag — `"AUTH"`.
pub const TAG_AUTHOR: [u8; 4] = *b"AUTH";
/// Capture date tag — `"DATE"`.
pub const TAG_DATE: [u8; 4] = *b"DATE";
/// Description tag — `"DESC"`.
pub const TAG_DESCRIPTION: [u8; 4] = *b"DESC";
/// Tags list tag — `"TAGS"`.
pub const TAG_TAGS: [u8; 4] = *b"TAGS";
/// Pouët ID tag — `"POUT"`.
pub const TAG_POUET_ID: [u8; 4] = *b"POUT";
/// Thumbnail keyframe tag — `"THMB"`. Stores the 0-indexed frame number
/// of the keyframe to use as a screenshot / browse-card thumbnail.
pub const TAG_THUMBNAIL: [u8; 4] = *b"THMB";

// ── Metadata ──────────────────────────────────────────────────────────────

/// Optional metadata tags embedded in a `.zmbc` file.
///
/// All standard fields are optional — an empty metadata block is valid
/// and round-trips cleanly. Unknown tags encountered during parsing
/// are preserved in [`Self::custom`] so forward-compatible tools can
/// round-trip chunks they don't understand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Human-readable title (e.g. "Second Reality by Future Crew").
    pub title: Option<String>,
    /// Author or group name (e.g. "Future Crew").
    pub author: Option<String>,
    /// ISO 8601 capture date (e.g. "2025-03-15").
    pub capture_date: Option<String>,
    /// Short description for browse cards.
    pub description: Option<String>,
    /// Tags for filtering/grouping (e.g. ["demoscene", "dos", "1993"]).
    pub tags: Option<Vec<String>>,
    /// Pouët prod ID, when the capture is a demoscene production listed
    /// on pouet.net. Stored as a u32 little-endian in the `"POUT"` chunk.
    pub pouet_id: Option<u32>,
    /// Thumbnail keyframe — 0-indexed frame number to use as a browse-card
    /// thumbnail / screenshot. Stored as a u32 little-endian in the
    /// `"THMB"` chunk. When absent, frame 0 is the default.
    pub thumbnail_keyframe: Option<u32>,
    /// Unknown / forward-compatible chunks preserved byte-for-byte.
    /// Each entry is `(tag_bytes, payload_bytes)`.
    pub custom: Vec<([u8; 4], Vec<u8>)>,
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Encode a `&str` tag value into a chunk payload (UTF-8 bytes).
fn encode_str_chunk(tag: &[u8; 4], value: &str) -> Vec<u8> {
    let payload = value.as_bytes();
    let mut chunk = Vec::with_capacity(CHUNK_HEADER_SIZE + payload.len());
    chunk.extend_from_slice(tag);
    chunk.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    chunk.extend_from_slice(payload);
    chunk
}

/// Decode a UTF-8 string from chunk payload bytes.
fn decode_str_chunk(tag: &[u8; 4], payload: &[u8]) -> Result<String, ZmbzError> {
    String::from_utf8(payload.to_vec()).map_err(|_| ZmbzError::MetadataBadChunk {
        tag: *tag,
        reason: "payload is not valid UTF-8".to_string(),
    })
}

/// Encode a tags list as a `\0`-delimited UTF-8 byte sequence.
fn encode_tags_payload(tags: &[String]) -> Vec<u8> {
    let mut buf = Vec::new();
    for (i, t) in tags.iter().enumerate() {
        if i > 0 {
            buf.push(0u8);
        }
        buf.extend_from_slice(t.as_bytes());
    }
    buf
}

/// Decode a `\0`-delimited tags payload into a Vec<String>.
fn decode_tags_payload(payload: &[u8]) -> Result<Vec<String>, ZmbzError> {
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    let mut tags = Vec::new();
    for part in payload.split(|&b| b == 0u8) {
        if part.is_empty() {
            continue; // skip empty entries from leading/trailing/double nulls
        }
        let s = String::from_utf8(part.to_vec()).map_err(|_| ZmbzError::MetadataBadChunk {
            tag: TAG_TAGS,
            reason: "tag payload contains non-UTF-8 bytes".into(),
        })?;
        tags.push(s);
    }
    Ok(tags)
}

// ── Reader ────────────────────────────────────────────────────────────────

/// Read and parse the metadata block from a full `.zmbc` file buffer,
/// given the `metadata_size` field from the header.
///
/// Returns `None` when `metadata_size == 0` (no metadata present).
/// Returns `Err` for malformed magic, truncated chunks, or invalid
/// payloads for known tags.
pub fn read_metadata(full_file: &[u8], metadata_size: u32) -> Result<Option<Metadata>, ZmbzError> {
    if metadata_size == 0 {
        return Ok(None);
    }
    let ms = metadata_size as usize;

    let trailer_size = crate::footer::TRAILER_SIZE;
    if full_file.len() < trailer_size + ms {
        return Err(ZmbzError::MetadataTruncated {
            size: ms,
            file_size: full_file.len(),
        });
    }

    let meta_start = full_file.len() - trailer_size - ms;
    let block = &full_file[meta_start..meta_start + ms];

    if block.len() < METADATA_LEAD_IN {
        return Err(ZmbzError::MetadataTruncated {
            size: ms,
            file_size: full_file.len(),
        });
    }
    if block[..4] != METADATA_MAGIC {
        return Err(ZmbzError::BadMetadataMagic([
            block[0], block[1], block[2], block[3],
        ]));
    }

    let mut meta = Metadata::default();
    let mut pos = METADATA_LEAD_IN;

    while pos + CHUNK_MIN_SIZE <= block.len() {
        let tag: [u8; 4] = [block[pos], block[pos + 1], block[pos + 2], block[pos + 3]];
        let len = u16::from_le_bytes([block[pos + 4], block[pos + 5]]) as usize;
        pos += CHUNK_HEADER_SIZE;

        if pos + len > block.len() {
            return Err(ZmbzError::MetadataBadChunk {
                tag,
                reason: format!(
                    "chunk payload length {len} extends past metadata block boundary ({} bytes remaining)",
                    block.len().saturating_sub(pos)
                ),
            });
        }

        let payload = &block[pos..pos + len];
        pos += len;

        match tag {
            TAG_TITLE => meta.title = Some(decode_str_chunk(&tag, payload)?),
            TAG_AUTHOR => meta.author = Some(decode_str_chunk(&tag, payload)?),
            TAG_DATE => meta.capture_date = Some(decode_str_chunk(&tag, payload)?),
            TAG_DESCRIPTION => meta.description = Some(decode_str_chunk(&tag, payload)?),
            TAG_TAGS => meta.tags = Some(decode_tags_payload(payload)?),
            TAG_POUET_ID => {
                if payload.len() != 4 {
                    return Err(ZmbzError::MetadataBadChunk {
                        tag,
                        reason: format!("POUT payload must be 4 bytes, got {}", payload.len()),
                    });
                }
                let id = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                meta.pouet_id = Some(id);
            }
            TAG_THUMBNAIL => {
                if payload.len() != 4 {
                    return Err(ZmbzError::MetadataBadChunk {
                        tag,
                        reason: format!("THMB payload must be 4 bytes, got {}", payload.len()),
                    });
                }
                let kf = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                meta.thumbnail_keyframe = Some(kf);
            }
            _ => {
                // Preserve unknown tags for forward compatibility.
                meta.custom.push((tag, payload.to_vec()));
            }
        }
    }

    // Trailing bytes after the last full chunk are ignored (future padding).

    Ok(Some(meta))
}

// ── Writer ────────────────────────────────────────────────────────────────

/// Serialize a [`Metadata`] struct into the wire-format metadata block
/// bytes: `META` magic followed by one chunk per non-empty field.
///
/// Returns the raw block bytes (suitable for writing between the index
/// and the trailer) and the total block size (= `metadata_size` for the
/// header field).
///
/// Unknown tags from [`Metadata::custom`] are written verbatim after the
/// known tags, preserving byte-for-byte round-trip fidelity.
pub fn write_metadata(meta: &Metadata) -> Result<(Vec<u8>, u32), ZmbzError> {
    let mut chunks: Vec<Vec<u8>> = Vec::new();

    if let Some(ref v) = meta.title {
        chunks.push(encode_str_chunk(&TAG_TITLE, v));
    }
    if let Some(ref v) = meta.author {
        chunks.push(encode_str_chunk(&TAG_AUTHOR, v));
    }
    if let Some(ref v) = meta.capture_date {
        chunks.push(encode_str_chunk(&TAG_DATE, v));
    }
    if let Some(ref v) = meta.description {
        chunks.push(encode_str_chunk(&TAG_DESCRIPTION, v));
    }
    if let Some(ref tags) = meta.tags {
        let payload = encode_tags_payload(tags);
        let mut chunk = Vec::with_capacity(CHUNK_HEADER_SIZE + payload.len());
        chunk.extend_from_slice(&TAG_TAGS);
        chunk.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        chunk.extend_from_slice(&payload);
        chunks.push(chunk);
    }
    if let Some(id) = meta.pouet_id {
        let payload = id.to_le_bytes().to_vec();
        let mut chunk = Vec::with_capacity(CHUNK_HEADER_SIZE + 4);
        chunk.extend_from_slice(&TAG_POUET_ID);
        chunk.extend_from_slice(&4u16.to_le_bytes());
        chunk.extend_from_slice(&payload);
        chunks.push(chunk);
    }
    if let Some(kf) = meta.thumbnail_keyframe {
        let payload = kf.to_le_bytes().to_vec();
        let mut chunk = Vec::with_capacity(CHUNK_HEADER_SIZE + 4);
        chunk.extend_from_slice(&TAG_THUMBNAIL);
        chunk.extend_from_slice(&4u16.to_le_bytes());
        chunk.extend_from_slice(&payload);
        chunks.push(chunk);
    }

    // Preserve unknown/custom chunks verbatim.
    for (tag, payload) in &meta.custom {
        let mut chunk = Vec::with_capacity(CHUNK_HEADER_SIZE + payload.len());
        chunk.extend_from_slice(tag);
        chunk.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        chunk.extend_from_slice(payload);
        chunks.push(chunk);
    }

    let body_len: usize = chunks.iter().map(|c| c.len()).sum();
    let total_size = (METADATA_LEAD_IN + body_len) as u32;
    let mut block = Vec::with_capacity(total_size as usize);
    block.extend_from_slice(&METADATA_MAGIC);
    for c in chunks {
        block.extend_from_slice(&c);
    }

    Ok((block, total_size))
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::footer::Trailer;
    use crate::HEADER_SIZE;

    fn build_file_with_metadata(meta: &Metadata) -> (Vec<u8>, u32) {
        let mut buf = vec![0u8; HEADER_SIZE];
        let dummy_gops: Vec<u8> = vec![0xAAu8; 32];
        let index_start = (HEADER_SIZE + dummy_gops.len()) as u64;
        buf.extend_from_slice(&dummy_gops);

        // Index entries (2 dummy entries × 4 bytes each).
        use crate::footer::IndexEntry;
        IndexEntry {
            keyframe_block_size: 16,
        }
        .write(&mut buf)
        .unwrap();
        IndexEntry {
            keyframe_block_size: 16,
        }
        .write(&mut buf)
        .unwrap();

        // Metadata block.
        let (meta_block, meta_size) = write_metadata(meta).unwrap();
        buf.extend_from_slice(&meta_block);

        // Trailer.
        Trailer::new(index_start, 0).write(&mut buf).unwrap();

        // Back-patch metadata_size in the header at offset 0x21.
        buf[0x21..0x25].copy_from_slice(&meta_size.to_le_bytes());

        (buf, meta_size)
    }

    #[test]
    fn metadata_round_trip_all_fields() {
        let meta = Metadata {
            title: Some("Test Capture".into()),
            author: Some("Test Author".into()),
            capture_date: Some("2025-07-13".into()),
            description: Some("A test capture for unit tests.".into()),
            tags: Some(vec!["test".into(), "demo".into()]),
            pouet_id: Some(62),
            thumbnail_keyframe: Some(42),
            custom: vec![],
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn metadata_round_trip_empty_fields() {
        let meta = Metadata::default();
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed, meta);
        assert!(parsed.title.is_none());
        assert!(parsed.pouet_id.is_none());
    }

    #[test]
    fn metadata_size_zero_returns_none() {
        let buf = vec![0u8; 64];
        assert!(read_metadata(&buf, 0).unwrap().is_none());
    }

    #[test]
    fn metadata_bad_magic_rejected() {
        let meta = Metadata {
            title: Some("x".into()),
            ..Default::default()
        };
        let (mut buf, meta_size) = build_file_with_metadata(&meta);
        // Corrupt the magic bytes.
        let meta_start = buf.len() - crate::footer::TRAILER_SIZE - meta_size as usize;
        buf[meta_start] = b'X';
        assert!(matches!(
            read_metadata(&buf, meta_size),
            Err(ZmbzError::BadMetadataMagic(_))
        ));
    }

    #[test]
    fn metadata_truncated_file_rejected() {
        let meta = Metadata {
            title: Some("x".into()),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        // Claim a metadata_size larger than the file.
        let too_big = meta_size + 1000;
        assert!(matches!(
            read_metadata(&buf, too_big),
            Err(ZmbzError::MetadataTruncated { .. })
        ));
    }

    #[test]
    fn metadata_default_is_all_none() {
        let m = Metadata::default();
        assert!(m.title.is_none());
        assert!(m.author.is_none());
        assert!(m.capture_date.is_none());
        assert!(m.description.is_none());
        assert!(m.tags.is_none());
        assert!(m.pouet_id.is_none());
        assert!(m.thumbnail_keyframe.is_none());
        assert!(m.custom.is_empty());
    }

    #[test]
    fn pouet_id_round_trip() {
        let meta = Metadata {
            pouet_id: Some(62),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.pouet_id, Some(62));
    }

    #[test]
    fn pouet_id_zero_round_trips() {
        let meta = Metadata {
            pouet_id: Some(0),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.pouet_id, Some(0));
    }

    #[test]
    fn thumbnail_keyframe_round_trip() {
        let meta = Metadata {
            thumbnail_keyframe: Some(42),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.thumbnail_keyframe, Some(42));
    }

    #[test]
    fn thumbnail_keyframe_zero_round_trips() {
        let meta = Metadata {
            thumbnail_keyframe: Some(0),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.thumbnail_keyframe, Some(0));
    }

    #[test]
    fn custom_tags_preserved() {
        let mut meta = Metadata {
            title: Some("Custom Test".into()),
            ..Default::default()
        };
        meta.custom.push((*b"CSTM", vec![0x01, 0x02, 0x03]));
        meta.custom.push((*b"XTRA", b"hello world".to_vec()));

        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.title, Some("Custom Test".into()));
        assert_eq!(parsed.custom.len(), 2);
        assert_eq!(parsed.custom[0], (*b"CSTM", vec![0x01, 0x02, 0x03]));
        assert_eq!(parsed.custom[1], (*b"XTRA", b"hello world".to_vec()));
    }

    #[test]
    fn bad_chunk_length_rejected() {
        // Craft a block with a chunk that claims more bytes than available.
        let mut buf = vec![0u8; HEADER_SIZE];
        buf.extend_from_slice(b"META");
        // Valid-looking tag with impossible length.
        buf.extend_from_slice(b"TITL");
        buf.extend_from_slice(&999u16.to_le_bytes()); // 999 bytes but nothing follows
        buf.extend_from_slice(&[0u8; 20]); // padding, not 999 bytes

        // Add trailer so the size math works.
        use crate::footer::Trailer;
        let index_start = (HEADER_SIZE + 4 + 6 + 20) as u64;
        Trailer::new(index_start, 0).write(&mut buf).unwrap();

        let meta_size = (4 + 6 + 20) as u32;
        buf[0x21..0x25].copy_from_slice(&meta_size.to_le_bytes());

        let result = read_metadata(&buf, meta_size);
        assert!(
            matches!(&result, Err(ZmbzError::MetadataBadChunk { .. })),
            "expected MetadataBadChunk, got {result:?}"
        );
    }

    #[test]
    fn tags_round_trip_empty_list() {
        let meta = Metadata {
            tags: Some(vec![]),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        // Empty tags list: the chunk has zero-length payload, which
        // decode_tags_payload returns as an empty Vec.
        assert_eq!(parsed.tags, Some(vec![]));
    }

    #[test]
    fn tags_round_trip_single() {
        let meta = Metadata {
            tags: Some(vec!["demoscene".into()]),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(parsed.tags, Some(vec!["demoscene".into()]));
    }

    #[test]
    fn tags_round_trip_multi() {
        let meta = Metadata {
            tags: Some(vec!["demoscene".into(), "dos".into(), "1993".into()]),
            ..Default::default()
        };
        let (buf, meta_size) = build_file_with_metadata(&meta);
        let parsed = read_metadata(&buf, meta_size).unwrap().unwrap();
        assert_eq!(
            parsed.tags,
            Some(vec!["demoscene".into(), "dos".into(), "1993".into()])
        );
    }

    #[test]
    fn partial_block_trailing_bytes_ignored() {
        // A well-formed block with extra trailing bytes after the last
        // full chunk should parse the known chunks and ignore the remainder.
        let meta = Metadata {
            title: Some("X".into()),
            ..Default::default()
        };
        let (mut buf, meta_size) = build_file_with_metadata(&meta);

        // Append 3 trailing bytes to the metadata block (after the chunk
        // but before the trailer). read_metadata should parse the chunk
        // normally and ignore the extra bytes.
        let meta_start = buf.len() - crate::footer::TRAILER_SIZE - meta_size as usize;
        let old_len = buf.len();
        let insert_pos = meta_start + meta_size as usize;
        buf.resize(old_len + 3, 0);
        // Shift trailer right by 3 bytes.
        let trailer_start = old_len - crate::footer::TRAILER_SIZE;
        buf.copy_within(trailer_start..old_len, trailer_start + 3);
        // Insert padding bytes.
        buf[insert_pos] = 0xCC;
        buf[insert_pos + 1] = 0xDD;
        buf[insert_pos + 2] = 0xEE;

        // Update metadata_size in header to include padding.
        let new_meta_size = meta_size + 3;
        buf[0x21..0x25].copy_from_slice(&new_meta_size.to_le_bytes());
        // Update trailer's index_start to account for the padding.
        let new_index_start = u64::from_le_bytes([
            buf[0x28], buf[0x29], buf[0x2A], buf[0x2B], buf[0x2C], buf[0x2D], buf[0x2E], buf[0x2F],
        ]) + 3;
        buf[0x28..0x30].copy_from_slice(&new_index_start.to_le_bytes());

        let parsed = read_metadata(&buf, new_meta_size).unwrap().unwrap();
        assert_eq!(parsed.title, Some("X".into()));
    }
}
