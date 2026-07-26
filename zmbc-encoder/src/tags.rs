//! `tags` subcommand — display and edit metadata tags on `.zmbc` files.
//!
//! metadata lives in a `"META"` fourcc chunk. Because the global
//! stream CRC was removed, replacing the META chunk does not invalidate
//! any existing integrity checks — each chunk carries its own CRC-32C.

use std::fs;
use std::io::{Cursor, Write};

use zmbc_core::{
    chunk::{
        read_chunk, read_chunk_header, read_chunk_payload, verify_chunk_crc, write_chunk,
        CHUNK_HEADER_SIZE,
    },
    read_metadata, write_metadata, Metadata, TAG_AUTHOR, TAG_DATE, TAG_DESCRIPTION, TAG_POUET_ID,
    TAG_TAGS, TAG_THUMBNAIL, TAG_TITLE,
};

use crate::info::emit;

// ── Show ─────────────────────────────────────────────────────────────────

pub(crate) fn run_tags_show(path: &str) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_tags_show_with_writer(path, &mut stdout)
}

pub(crate) fn run_tags_show_with_writer<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    let data = fs::read(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
    let meta = find_and_parse_metadata(&data)?;

    match meta {
        Some(m) => {
            emit!(w, "=== TAGS: {path} ===");
            if let Some(ref title) = m.title {
                emit!(w, "{TAG_TITLE:>16}: {title}");
            }
            if let Some(ref author) = m.author {
                emit!(w, "{TAG_AUTHOR:>16}: {author}");
            }
            if let Some(ref date) = m.capture_date {
                emit!(w, "{TAG_DATE:>16}: {date}");
            }
            if let Some(ref desc) = m.description {
                emit!(w, "{TAG_DESCRIPTION:>16}: {desc}");
            }
            if let Some(ref tags) = m.tags {
                emit!(w, "{TAG_TAGS:>16}: {}", tags.join(", "));
            }
            if let Some(id) = m.pouet_id {
                emit!(w, "{TAG_POUET_ID:>16}: {id}");
            }
            if let Some(kf) = m.thumbnail_keyframe {
                emit!(w, "{TAG_THUMBNAIL:>16}: {kf}");
            }
            for (key, value) in &m.custom {
                emit!(w, "{key:>16}: {value}");
            }
            if m.title.is_none()
                && m.author.is_none()
                && m.capture_date.is_none()
                && m.description.is_none()
                && m.tags.is_none()
                && m.pouet_id.is_none()
                && m.thumbnail_keyframe.is_none()
                && m.custom.is_empty()
            {
                emit!(w, "(no tags set)");
            }
            Ok(())
        }
        None => {
            emit!(w, "(no metadata chunk in file)");
            Ok(())
        }
    }
}

// ── Set ──────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_tags_set(
    path: &str,
    title: Option<String>,
    author: Option<String>,
    date: Option<String>,
    description: Option<String>,
    tags: Option<String>,
    pouet_id: Option<u32>,
    thumbnail_frame: Option<u32>,
    clear: bool,
) -> Result<(), String> {
    let data = fs::read(path).map_err(|e| format!("cannot read '{path}': {e}"))?;

    let new_meta = if clear {
        None // remove the META chunk entirely
    } else {
        // Read existing metadata and merge with provided values.
        let existing = find_and_parse_metadata(&data)?;
        let mut meta = existing.unwrap_or_default();

        if let Some(v) = title {
            meta.title = if v.is_empty() { None } else { Some(v) };
        }
        if let Some(v) = author {
            meta.author = if v.is_empty() { None } else { Some(v) };
        }
        if let Some(v) = date {
            meta.capture_date = if v.is_empty() { None } else { Some(v) };
        }
        if let Some(v) = description {
            meta.description = if v.is_empty() { None } else { Some(v) };
        }
        if let Some(v) = tags {
            if v.is_empty() {
                meta.tags = None;
            } else {
                meta.tags = Some(
                    v.split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect(),
                );
            }
        }
        if let Some(v) = pouet_id {
            meta.pouet_id = Some(v);
        }
        if let Some(v) = thumbnail_frame {
            meta.thumbnail_keyframe = Some(v);
        }

        Some(meta)
    };

    // Rebuild the file: walk chunks, replace/insert/remove META.
    let rewritten = rewrite_with_metadata(&data, new_meta.as_ref())?;
    fs::write(path, &rewritten).map_err(|e| format!("cannot write '{path}': {e}"))?;

    // Confirm with a brief display.
    let mut stdout = std::io::stdout().lock();
    if clear {
        writeln!(stdout, "Metadata cleared from {path}").map_err(|e| format!("write: {e}"))?;
    } else if let Some(ref meta) = new_meta {
        let summary = summarize_meta(meta);
        writeln!(stdout, "Tags updated on {path}: {summary}").map_err(|e| format!("write: {e}"))?;
    }
    Ok(())
}

// ── Internal helpers ─────────────────────────────────────────────────────

/// Walk chunks in `data` looking for a `"META"` chunk. Returns parsed
/// [`Metadata`] or `None` if no META chunk exists.
fn find_and_parse_metadata(data: &[u8]) -> Result<Option<Metadata>, String> {
    let mut cursor = Cursor::new(data);
    // Read ZMBC header chunk.
    let (hdr_name, _hdr_content) =
        read_chunk(&mut cursor).map_err(|e| format!("read header chunk: {e}"))?;
    if &hdr_name != b"ZMBC" {
        return Err(format!(
            "first chunk is '{}', expected 'ZMBC'",
            String::from_utf8_lossy(&hdr_name)
        ));
    }

    loop {
        let hdr = match read_chunk_header(&mut cursor) {
            Ok(h) => h,
            Err(zmbc_core::ZmbzError::Io(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(format!("read chunk header: {e}")),
        };

        match &hdr.name {
            b"META" => {
                let content = read_chunk_payload(&mut cursor, hdr.length)
                    .map_err(|e| format!("read META payload: {e}"))?;
                verify_chunk_crc(&hdr, &content).map_err(|e| format!("META CRC: {e}"))?;
                let meta = read_metadata(&content).map_err(|e| format!("parse metadata: {e}"))?;
                return Ok(Some(meta));
            }
            b"ZIDX" => break, // end of chunks
            _ => {
                // Skip unknown/GOP chunks.
                let _ = read_chunk_payload(&mut cursor, hdr.length);
            }
        }
    }

    Ok(None)
}

/// Rebuild the file with a new or removed META chunk.
/// The META chunk is inserted after the ZMBC header and before the first GOP.
fn rewrite_with_metadata(data: &[u8], new_meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    let mut cursor = Cursor::new(data);

    // Read and copy ZMBC header chunk.
    let (hdr_name, hdr_content) =
        read_chunk(&mut cursor).map_err(|e| format!("read header chunk: {e}"))?;
    if &hdr_name != b"ZMBC" {
        return Err("first chunk is not ZMBC".to_string());
    }

    let mut out = Vec::with_capacity(data.len() + 256);
    write_chunk(&mut out, b"ZMBC", &hdr_content).map_err(|e| format!("write ZMBC: {e}"))?;

    // Write new META chunk right after the header (if provided).
    if let Some(meta) = new_meta {
        let meta_content = write_metadata(meta);
        if !meta_content.is_empty() {
            write_chunk(&mut out, b"META", &meta_content)
                .map_err(|e| format!("write META: {e}"))?;
        }
    }

    // Skip any existing META chunk in the original, then copy the rest.
    loop {
        let pos_before = cursor.position();
        let hdr = match read_chunk_header(&mut cursor) {
            Ok(h) => h,
            Err(zmbc_core::ZmbzError::Io(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(format!("read chunk: {e}")),
        };

        match &hdr.name {
            b"META" => {
                // Skip the old META chunk content.
                let _ = read_chunk_payload(&mut cursor, hdr.length);
            }
            _ => {
                // Copy this chunk verbatim (it's a GOP or ZIDX chunk).
                let end = pos_before + CHUNK_HEADER_SIZE as u64 + hdr.length as u64;
                out.extend_from_slice(&data[pos_before as usize..end as usize]);
                // Advance cursor past the copied bytes.
                cursor.set_position(end);
            }
        }
    }

    Ok(out)
}

/// One-line summary of metadata for confirmation output.
fn summarize_meta(meta: &Metadata) -> String {
    let mut parts: Vec<String> = Vec::new();
    if meta.title.is_some() {
        parts.push("title".into());
    }
    if meta.author.is_some() {
        parts.push("author".into());
    }
    if meta.capture_date.is_some() {
        parts.push("date".into());
    }
    if meta.description.is_some() {
        parts.push("description".into());
    }
    if meta.tags.is_some() {
        parts.push("tags".into());
    }
    if meta.pouet_id.is_some() {
        parts.push("pouet_id".into());
    }
    if meta.thumbnail_keyframe.is_some() {
        parts.push("thumbnail_frame".into());
    }
    if parts.is_empty() {
        "(empty)".into()
    } else {
        parts.join(", ")
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal chunked .zmbc with a META chunk.
    fn make_test_zmbc(meta_content: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        // ZMBC chunk: 32 bytes of zeros.
        let hdr = vec![0u8; 32];
        write_chunk(&mut buf, b"ZMBC", &hdr).unwrap();

        // META chunk.
        if !meta_content.is_empty() {
            write_chunk(&mut buf, b"META", meta_content).unwrap();
        }

        // ZIDX chunk: no entries, just sentinel.
        write_chunk(&mut buf, b"ZIDX", b"ZMBC").unwrap();
        buf
    }

    #[test]
    fn show_empty_file_no_metadata() {
        let data = make_test_zmbc(&[]);
        let meta = find_and_parse_metadata(&data).unwrap();
        assert!(meta.is_none());
    }

    #[test]
    fn show_parses_title_and_author() {
        let meta_bytes = write_metadata(&Metadata {
            title: Some("Test Demo".into()),
            author: Some("Test Group".into()),
            ..Default::default()
        });
        let data = make_test_zmbc(&meta_bytes);
        let parsed = find_and_parse_metadata(&data).unwrap().unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Test Demo"));
        assert_eq!(parsed.author.as_deref(), Some("Test Group"));
    }

    #[test]
    fn show_parses_pouet_id_and_tags() {
        let meta_bytes = write_metadata(&Metadata {
            pouet_id: Some(62),
            tags: Some(vec!["demo".into(), "dos".into()]),
            ..Default::default()
        });
        let data = make_test_zmbc(&meta_bytes);
        let parsed = find_and_parse_metadata(&data).unwrap().unwrap();
        assert_eq!(parsed.pouet_id, Some(62));
        assert_eq!(parsed.tags, Some(vec!["demo".into(), "dos".into()]));
    }

    #[test]
    fn rewrite_adds_metadata_to_empty_file() {
        let original = make_test_zmbc(&[]);
        let new_meta = Metadata {
            title: Some("New Title".into()),
            ..Default::default()
        };
        let rewritten = rewrite_with_metadata(&original, Some(&new_meta)).unwrap();
        let parsed = find_and_parse_metadata(&rewritten).unwrap().unwrap();
        assert_eq!(parsed.title.as_deref(), Some("New Title"));
    }

    #[test]
    fn rewrite_replaces_existing_metadata() {
        let old_meta = write_metadata(&Metadata {
            title: Some("Old".into()),
            ..Default::default()
        });
        let original = make_test_zmbc(&old_meta);
        let new_meta = Metadata {
            title: Some("New".into()),
            ..Default::default()
        };
        let rewritten = rewrite_with_metadata(&original, Some(&new_meta)).unwrap();
        let parsed = find_and_parse_metadata(&rewritten).unwrap().unwrap();
        assert_eq!(parsed.title.as_deref(), Some("New"));
    }

    #[test]
    fn rewrite_removes_metadata_when_none() {
        let old_meta = write_metadata(&Metadata {
            title: Some("Gone".into()),
            ..Default::default()
        });
        let original = make_test_zmbc(&old_meta);
        let rewritten = rewrite_with_metadata(&original, None).unwrap();
        let parsed = find_and_parse_metadata(&rewritten).unwrap();
        assert!(parsed.is_none());
    }

    #[test]
    fn rewrite_empty_metadata_not_written() {
        let original = make_test_zmbc(&[]);
        let empty = Metadata::default();
        let rewritten = rewrite_with_metadata(&original, Some(&empty)).unwrap();
        // Empty metadata should produce no META chunk.
        let parsed = find_and_parse_metadata(&rewritten).unwrap();
        assert!(parsed.is_none());
    }

    #[test]
    fn tags_show_writer_output() {
        let meta_bytes = write_metadata(&Metadata {
            title: Some("Hello".into()),
            author: Some("World".into()),
            ..Default::default()
        });
        let data = make_test_zmbc(&meta_bytes);

        // Write the test data to a temp file, then read it with run_tags_show_with_writer.
        let tmp = std::env::temp_dir().join("zmbc_tags_test.zmbc");
        std::fs::write(&tmp, &data).unwrap();

        let mut output = Vec::new();
        run_tags_show_with_writer(tmp.to_str().unwrap(), &mut output).unwrap();

        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("title"), "expected 'title' in output: {text}");
        assert!(text.contains("Hello"), "expected 'Hello' in output: {text}");
        assert!(
            text.contains("author"),
            "expected 'author' in output: {text}"
        );
        assert!(text.contains("World"), "expected 'World' in output: {text}");

        let _ = std::fs::remove_file(&tmp);
    }
}
