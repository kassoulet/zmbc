#![allow(clippy::doc_lazy_continuation)]
//! Metadata for `.zmbc` files — null-separated `name=value` format
//! stored as the content of the `"META"` fourcc chunk.
//!
//! ## Wire layout
//!
//! The `"META"` chunk content is a flat UTF-8 byte string:
//!
//! ```text
//! title=My Capture\0author=Alice\0tags=demo,1995
//! ```
//!
//! Each `name=value` pair is separated by a null byte (`\0`, ASCII NUL).
//! There is no trailing null terminator. Empty entries (adjacent nulls,
//! leading/trailing nulls) are ignored.
//!
//! ## Known keys
//!
//! | Key              | Field               | Value type            |
//! |------------------|---------------------|-----------------------|
//! | `title`          | `title`             | UTF-8 string          |
//! | `author`         | `author`            | UTF-8 string          |
//! | `date`           | `capture_date`      | ISO 8601 string       |
//! | `description`    | `description`       | UTF-8 string          |
//! | `tags`           | `tags`              | Comma-separated list  |
//! | `pouet_id`       | `pouet_id`          | u32 decimal string    |
//! | `thumbnail_frame`| `thumbnail_keyframe`| u32 decimal string    |
//!
//! Unknown keys are preserved in `custom` for forward-compatible
//! round-tripping.

use crate::error::ZmbzError;

// ── Key name constants ────────────────────────────────────────────────────

/// Title key — `"title"`.
pub const TAG_TITLE: &str = "title";
/// Author key — `"author"`.
pub const TAG_AUTHOR: &str = "author";
/// Capture date key — `"date"`.
pub const TAG_DATE: &str = "date";
/// Description key — `"description"`.
pub const TAG_DESCRIPTION: &str = "description";
/// Tags list key — `"tags"`.
pub const TAG_TAGS: &str = "tags";
/// Pouët ID key — `"pouet_id"`.
pub const TAG_POUET_ID: &str = "pouet_id";
/// Thumbnail frame key — `"thumbnail_frame"`. Stores the 0-indexed frame
/// number of the keyframe to use as a screenshot / browse-card thumbnail.
pub const TAG_THUMBNAIL: &str = "thumbnail_frame";

// ── Metadata ──────────────────────────────────────────────────────────────

/// Optional metadata tags embedded in a `.zmbc` file.
///
/// All standard fields are optional — an empty metadata chunk is valid
/// and round-trips cleanly. Unknown keys encountered during parsing
/// are preserved in [`Self::custom`] so forward-compatible tools can
/// round-trip entries they don't understand.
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
    /// on pouet.net. Serialized as a decimal string (e.g. `"62"`).
    pub pouet_id: Option<u32>,
    /// Thumbnail keyframe — 0-indexed frame number to use as a browse-card
    /// thumbnail / screenshot. Serialized as a decimal string (e.g. `"42"`).
    /// When absent, frame 0 is the default.
    pub thumbnail_keyframe: Option<u32>,
    /// Unknown / forward-compatible entries preserved as key-value pairs.
    /// Each entry is `(key, value)`.
    pub custom: Vec<(String, String)>,
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Build a sentinel `[u8; 4]` tag for [`ZmbzError::MetadataBadChunk`] from a
/// string key name (first 4 bytes, zero-padded if shorter).
fn tag_from_key(key: &str) -> [u8; 4] {
    let mut tag = [0u8; 4];
    let bytes = key.as_bytes();
    let len = bytes.len().min(4);
    tag[..len].copy_from_slice(&bytes[..len]);
    tag
}

/// Parse a u32 from a decimal-string value in a metadata entry.
fn parse_u32(key: &str, value: &str) -> Result<u32, ZmbzError> {
    value
        .parse::<u32>()
        .map_err(|_| ZmbzError::MetadataBadChunk {
            tag: tag_from_key(key),
            reason: format!("expected unsigned integer, got '{value}'"),
        })
}

/// Encode a tags list as a comma-separated string.
fn encode_tags(tags: &[String]) -> String {
    tags.join(",")
}

/// Decode a comma-separated tags string into a Vec<String>.
fn decode_tags(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

// ── Writer ────────────────────────────────────────────────────────────────

/// Serialize a [`Metadata`] struct into null-separated `name=value` bytes.
///
/// Returns the raw bytes suitable for writing as the `"META"` chunk content.
/// An empty metadata struct produces an empty `Vec<u8>`.
///
/// Unknown entries from [`Metadata::custom`] are written after the known
/// keys, preserving key-value round-trip fidelity.
pub fn write_metadata(meta: &Metadata) -> Vec<u8> {
    let mut buf = Vec::new();

    let mut push = |key: &str, value: &str| {
        if !buf.is_empty() {
            buf.push(0);
        }
        buf.extend_from_slice(key.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(value.as_bytes());
    };

    if let Some(ref v) = meta.title {
        push(TAG_TITLE, v);
    }
    if let Some(ref v) = meta.author {
        push(TAG_AUTHOR, v);
    }
    if let Some(ref v) = meta.capture_date {
        push(TAG_DATE, v);
    }
    if let Some(ref v) = meta.description {
        push(TAG_DESCRIPTION, v);
    }
    if let Some(ref tags) = meta.tags {
        push(TAG_TAGS, &encode_tags(tags));
    }
    if let Some(id) = meta.pouet_id {
        push(TAG_POUET_ID, &id.to_string());
    }
    if let Some(kf) = meta.thumbnail_keyframe {
        push(TAG_THUMBNAIL, &kf.to_string());
    }
    for (key, value) in &meta.custom {
        push(key, value);
    }

    buf
}

// ── Reader ────────────────────────────────────────────────────────────────

/// Parse null-separated `name=value` bytes into a [`Metadata`] struct.
///
/// Empty content (zero bytes) returns a default (all-None) `Metadata`.
/// Empty entries (adjacent nulls, leading/trailing nulls) are silently
/// skipped. Unknown keys are preserved in [`Metadata::custom`].
///
/// Returns `Err` for non-UTF-8 content, missing `=` separator, or invalid
/// u32 values for `pouet_id` / `thumbnail_frame`.
pub fn read_metadata(content: &[u8]) -> Result<Metadata, ZmbzError> {
    if content.is_empty() {
        return Ok(Metadata::default());
    }

    let mut meta = Metadata::default();

    for part in content.split(|&b| b == 0) {
        if part.is_empty() {
            continue; // skip empty entries (adjacent/leading/trailing nulls)
        }

        let s = std::str::from_utf8(part).map_err(|_| ZmbzError::MetadataBadChunk {
            tag: *b"NVAL",
            reason: "metadata entry contains non-UTF-8 bytes".to_string(),
        })?;

        let (key, value) = s
            .split_once('=')
            .ok_or_else(|| ZmbzError::MetadataBadChunk {
                tag: tag_from_key(s),
                reason: format!("missing '=' separator in metadata entry: '{s}'"),
            })?;

        match key {
            TAG_TITLE => meta.title = Some(value.to_string()),
            TAG_AUTHOR => meta.author = Some(value.to_string()),
            TAG_DATE => meta.capture_date = Some(value.to_string()),
            TAG_DESCRIPTION => meta.description = Some(value.to_string()),
            TAG_TAGS => meta.tags = Some(decode_tags(value)),
            TAG_POUET_ID => meta.pouet_id = Some(parse_u32(key, value)?),
            TAG_THUMBNAIL => meta.thumbnail_keyframe = Some(parse_u32(key, value)?),
            _ => meta.custom.push((key.to_string(), value.to_string())),
        }
    }

    Ok(meta)
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_all_fields() {
        let meta = Metadata {
            title: Some("Test Capture".into()),
            author: Some("Test Author".into()),
            capture_date: Some("2025-07-13".into()),
            description: Some("A test capture.".into()),
            tags: Some(vec!["demo".into(), "test".into()]),
            pouet_id: Some(62),
            thumbnail_keyframe: Some(42),
            custom: vec![],
        };
        let bytes = write_metadata(&meta);
        assert!(!bytes.is_empty());
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn round_trip_empty() {
        let meta = Metadata::default();
        let bytes = write_metadata(&meta);
        assert!(bytes.is_empty());
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, Metadata::default());
    }

    #[test]
    fn empty_content_returns_default() {
        let parsed = read_metadata(&[]).unwrap();
        assert_eq!(parsed, Metadata::default());
    }

    #[test]
    fn round_trip_title_only() {
        let meta = Metadata {
            title: Some("Just a Title".into()),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.title, Some("Just a Title".into()));
        assert!(parsed.author.is_none());
    }

    #[test]
    fn round_trip_pouet_id() {
        let meta = Metadata {
            pouet_id: Some(62),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        assert_eq!(std::str::from_utf8(&bytes).unwrap(), "pouet_id=62");
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.pouet_id, Some(62));
    }

    #[test]
    fn round_trip_pouet_id_zero() {
        let meta = Metadata {
            pouet_id: Some(0),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.pouet_id, Some(0));
    }

    #[test]
    fn round_trip_thumbnail_keyframe() {
        let meta = Metadata {
            thumbnail_keyframe: Some(42),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.thumbnail_keyframe, Some(42));
    }

    #[test]
    fn round_trip_tags() {
        let meta = Metadata {
            tags: Some(vec!["demoscene".into(), "dos".into(), "1993".into()]),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        let s = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(s, "tags=demoscene,dos,1993");
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(
            parsed.tags,
            Some(vec!["demoscene".into(), "dos".into(), "1993".into()])
        );
    }

    #[test]
    fn round_trip_tags_empty_list() {
        let meta = Metadata {
            tags: Some(vec![]),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        let s = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(s, "tags=");
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.tags, Some(vec![]));
    }

    #[test]
    fn round_trip_custom_entries() {
        let mut meta = Metadata {
            title: Some("With Custom".into()),
            ..Default::default()
        };
        meta.custom.push(("my_key".into(), "my_value".into()));
        meta.custom.push(("another".into(), "hello world".into()));
        let bytes = write_metadata(&meta);
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed.title, Some("With Custom".into()));
        assert_eq!(parsed.custom.len(), 2);
        assert_eq!(parsed.custom[0], ("my_key".into(), "my_value".into()));
        assert_eq!(parsed.custom[1], ("another".into(), "hello world".into()));
    }

    #[test]
    fn trailing_null_ignored() {
        // Simulate a writer that adds a trailing null.
        let bytes = b"title=Hello\0author=World\0";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.title, Some("Hello".into()));
        assert_eq!(parsed.author, Some("World".into()));
    }

    #[test]
    fn leading_null_ignored() {
        let bytes = b"\0title=First";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.title, Some("First".into()));
    }

    #[test]
    fn double_null_ignored() {
        let bytes = b"title=First\0\0author=Second";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.title, Some("First".into()));
        assert_eq!(parsed.author, Some("Second".into()));
    }

    #[test]
    fn missing_equals_rejected() {
        let bytes = b"title\0author=Alice";
        let err = read_metadata(bytes).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("missing '='"),
            "expected missing '=' error, got: {msg}"
        );
    }

    #[test]
    fn non_utf8_rejected() {
        let bytes = b"title=Hello\0\xFF\xFE\xFD=bad";
        let err = read_metadata(bytes).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("non-UTF-8"),
            "expected non-UTF-8 error, got: {msg}"
        );
    }

    #[test]
    fn bad_u32_rejected() {
        let bytes = b"pouet_id=notanumber";
        let err = read_metadata(bytes).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("unsigned integer"),
            "expected integer error, got: {msg}"
        );
    }

    #[test]
    fn bad_thumbnail_frame_rejected() {
        let bytes = b"thumbnail_frame=abc";
        let err = read_metadata(bytes).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("unsigned integer"),
            "expected integer error, got: {msg}"
        );
    }

    #[test]
    fn duplicate_key_last_wins() {
        let bytes = b"title=First\0title=Second";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.title, Some("Second".into()));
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
    fn tags_trims_whitespace_around_commas() {
        let bytes = b"tags=demo, test ,1993";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(
            parsed.tags,
            Some(vec!["demo".into(), "test".into(), "1993".into()])
        );
    }

    #[test]
    fn write_metadata_no_trailing_null() {
        let meta = Metadata {
            title: Some("Hello".into()),
            ..Default::default()
        };
        let bytes = write_metadata(&meta);
        // Last byte should NOT be a null — the content has no trailing terminator.
        assert_ne!(bytes.last(), Some(&0));
    }
}
