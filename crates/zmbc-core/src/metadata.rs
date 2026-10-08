#![allow(clippy::doc_lazy_continuation)]
//! Metadata for `.zmbc` files — a generic string→string map stored as
//! null-separated `name=value` pairs in the `"META"` fourcc chunk.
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
//! ## Well-known keys (convention, not enforced)
//!
//! | Key               | Value type      | Description                         |
//! |-------------------|-----------------|-------------------------------------|
//! | `title`           | UTF-8 string    | Production title                    |
//! | `author`          | UTF-8 string    | Author or group name                |
//! | `capture_date`    | ISO 8601 string | Date the capture was created        |
//! | `description`     | UTF-8 string    | Short description                   |
//! | `tags`            | Comma-separated  | Filtering tags                     |
//! | `thumbnail_frame` | u32 decimal     | 0-indexed frame for thumbnail       |
//!
//! Any string→string pair is valid — there are no restrictions on key names
//! or value formats. Consumers that need typed values parse them ad-hoc.
//! Application-specific keys (e.g. `pouet_id`, `release_date`) belong in the
//! application layer, not in crate-level constants.

use crate::error::ZmbzError;

// ── Well-known key name constants (convenience, not enforced) ──────────────

/// Title key.
pub const TAG_TITLE: &str = "title";
/// Author key.
pub const TAG_AUTHOR: &str = "author";
/// Capture date key.
pub const TAG_DATE: &str = "capture_date";
/// Description key.
pub const TAG_DESCRIPTION: &str = "description";
/// Tags list key (comma-separated).
pub const TAG_TAGS: &str = "tags";

/// Thumbnail frame key.
pub const TAG_THUMBNAIL: &str = "thumbnail_frame";

// ── Metadata ──────────────────────────────────────────────────────────────

/// A generic string→string metadata map stored in the `"META"` fourcc chunk.
///
/// The entries are ordered — the encoder writes them in insertion order and
/// the parser preserves the order from the wire. Duplicate keys are allowed
/// (last-write-wins, as FORMAT.md specifies and [`Metadata::get`] applies).
///
/// An empty `entries` vec is valid and round-trips as an empty (omitted) META
/// chunk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Ordered list of `(key, value)` pairs.
    pub entries: Vec<(String, String)>,
}

impl Metadata {
    /// Create a single-entry metadata map.
    pub fn single<K: Into<String>, V: Into<String>>(key: K, value: V) -> Self {
        Self {
            entries: vec![(key.into(), value.into())],
        }
    }

    /// Build a metadata map from a slice of key-value pairs.
    pub fn from_pairs<K, V>(pairs: &[(K, V)]) -> Self
    where
        K: AsRef<str> + Into<String> + Clone,
        V: AsRef<str> + Into<String> + Clone,
    {
        Self {
            entries: pairs
                .iter()
                .map(|(k, v)| (k.clone().into(), v.clone().into()))
                .collect(),
        }
    }

    /// Get the value for a key. FORMAT.md: duplicate names are permitted
    /// and the last occurrence wins (D16).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rfind(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Insert or replace a key-value pair. If the key already exists,
    /// the last (winning) occurrence is replaced; otherwise the pair is
    /// appended.
    pub fn insert<K, V>(&mut self, key: K, value: V)
    where
        K: Into<String>,
        V: Into<String>,
    {
        let k = key.into();
        let v = value.into();
        if let Some(pos) = self.entries.iter().rposition(|(ek, _)| ek == &k) {
            self.entries[pos].1 = v;
        } else {
            self.entries.push((k, v));
        }
    }

    /// Returns `true` when there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

// ── Writer ────────────────────────────────────────────────────────────────

/// Serialize a [`Metadata`] struct into null-separated `name=value` bytes.
///
/// Returns the raw bytes suitable for writing as the `"META"` chunk content.
/// An empty `Metadata` produces an empty `Vec<u8>` (the chunk will be omitted
/// by the encoder).
pub fn write_metadata(meta: &Metadata) -> Result<Vec<u8>, ZmbzError> {
    let mut buf = Vec::new();

    for (key, value) in &meta.entries {
        // FORMAT.md: "`=` and `\0` are reserved delimiters and MUST NOT
        // appear inside names or values. There is no escape mechanism."
        // Enforced here rather than left to the caller: a `\0` anywhere
        // splits the entry on the wire and leaves a fragment with no `=`,
        // which `read_metadata` rejects — so an unvalidated write produces
        // a META chunk this crate's own reader refuses to parse. An `=` in
        // a key shifts the split point and silently renames the key.
        // `=` inside a *value* is fine: `split_once` takes the first one.
        if key.contains('\0') || value.contains('\0') {
            return Err(ZmbzError::MetadataBadChunk {
                tag: *b"NULB",
                reason: format!(
                    "metadata entry '{key}' contains a NUL byte in its name or value \
                     (NUL is the reserved entry separator; there is no escape mechanism)"
                ),
            });
        }
        if key.contains('=') {
            return Err(ZmbzError::MetadataBadChunk {
                tag: *b"KEQU",
                reason: format!(
                    "metadata name '{key}' contains '=' (reserved as the name/value \
                     separator; there is no escape mechanism)"
                ),
            });
        }
        if !buf.is_empty() {
            buf.push(0); // null separator
        }
        buf.extend_from_slice(key.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(value.as_bytes());
    }

    Ok(buf)
}

// ── Reader ────────────────────────────────────────────────────────────────

/// Parse null-separated `name=value` bytes into a [`Metadata`] struct.
///
/// Empty content (zero bytes) returns a default (empty) `Metadata`.
/// Empty entries (adjacent nulls, leading/trailing nulls) are silently
/// skipped.
///
/// Returns `Err` for non-UTF-8 content or missing `=` separator.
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

        let (key, value) = s.split_once('=').ok_or_else(|| {
            // Build a sentinel tag from the first 4 bytes of the entry
            let mut tag = [0u8; 4];
            let bytes = s.as_bytes();
            let len = bytes.len().min(4);
            tag[..len].copy_from_slice(&bytes[..len]);
            ZmbzError::MetadataBadChunk {
                tag,
                reason: format!("missing '=' separator in metadata entry: '{s}'"),
            }
        })?;

        meta.entries.push((key.to_string(), value.to_string()));
    }

    Ok(meta)
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// FORMAT.md: "`=` and `\0` are reserved delimiters and MUST NOT appear
    /// inside names or values. There is no escape mechanism." `write_metadata`
    /// enforced nothing, so a `\0` in a value split the entry on the wire and
    /// left a fragment with no `=` — which `read_metadata` rejects outright.
    /// The writer could produce a META chunk its own reader refused to parse.
    /// The exposure is the wasm encoder, which passes arbitrary JS strings
    /// from the studio/upload UI straight through.
    #[test]
    fn write_metadata_rejects_a_null_byte_in_a_value() {
        let meta = Metadata::single("title", "Second Reality\u{0}extra");
        let err =
            write_metadata(&meta).expect_err("a NUL in a value must be rejected, not written");
        assert!(
            matches!(err, ZmbzError::MetadataBadChunk { .. }),
            "expected MetadataBadChunk, got {err:?}"
        );
    }

    /// A key carrying `=` shifts the split point: `write` emits `a=b=c`, which
    /// `read` parses back as key `a`, value `b=c`. Silent key corruption.
    #[test]
    fn write_metadata_rejects_an_equals_sign_in_a_key() {
        let meta = Metadata::single("ti=tle", "Second Reality");
        let err = write_metadata(&meta).expect_err("an '=' in a key must be rejected, not written");
        assert!(
            matches!(err, ZmbzError::MetadataBadChunk { .. }),
            "expected MetadataBadChunk, got {err:?}"
        );
    }

    /// `=` inside a *value* is legal — `split_once` takes the first one, so it
    /// round-trips. Only keys are constrained.
    #[test]
    fn write_metadata_allows_an_equals_sign_in_a_value() {
        let meta = Metadata::single("cmdline", "dosbox -conf a=b");
        let bytes = write_metadata(&meta).expect("'=' in a value is legal");
        let back = read_metadata(&bytes).unwrap();
        assert_eq!(back.get("cmdline"), Some("dosbox -conf a=b"));
    }

    #[test]
    fn round_trip_single_entry() {
        let meta = Metadata::single("title", "Test Capture");
        let bytes = write_metadata(&meta).unwrap();
        assert!(!bytes.is_empty());
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn round_trip_empty() {
        let meta = Metadata::default();
        let bytes = write_metadata(&meta).unwrap();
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
    fn round_trip_multiple_entries() {
        let meta = Metadata::from_pairs(&[
            ("title", "Test Capture"),
            ("author", "Test Author"),
            ("capture_date", "2025-07-13"),
            ("description", "A test capture."),
            ("pouet_id", "62"),
            ("thumbnail_frame", "42"),
        ]);
        let bytes = write_metadata(&meta).unwrap();
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn round_trip_numeric_values_as_strings() {
        let meta = Metadata::from_pairs(&[("pouet_id", "62"), ("thumbnail_frame", "0")]);
        let bytes = write_metadata(&meta).unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "pouet_id=62\0thumbnail_frame=0"
        );
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn round_trip_tags() {
        let meta = Metadata::single("tags", "demoscene,dos,1993");
        let bytes = write_metadata(&meta).unwrap();
        let s = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(s, "tags=demoscene,dos,1993");
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn round_trip_empty_tags() {
        let meta = Metadata::single("tags", "");
        let bytes = write_metadata(&meta).unwrap();
        let s = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(s, "tags=");
        let parsed = read_metadata(&bytes).unwrap();
        assert_eq!(parsed, meta);
    }

    #[test]
    fn trailing_null_ignored() {
        let bytes = b"title=Hello\0author=World\0";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.get("title"), Some("Hello"));
        assert_eq!(parsed.get("author"), Some("World"));
    }

    #[test]
    fn leading_null_ignored() {
        let bytes = b"\0title=First";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.get("title"), Some("First"));
    }

    #[test]
    fn double_null_ignored() {
        let bytes = b"title=First\0\0author=Second";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.get("title"), Some("First"));
        assert_eq!(parsed.get("author"), Some("Second"));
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
    fn duplicate_key_preserves_both_entries() {
        // The generic map preserves all entries — duplicate keys are allowed.
        let bytes = b"title=First\0title=Second";
        let parsed = read_metadata(bytes).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.get("title"), Some("Second")); // FORMAT.md: last wins
    }

    #[test]
    fn insert_replaces_the_winning_duplicate() {
        let mut meta = read_metadata(b"title=First\0title=Second").unwrap();
        meta.insert("title", "New");
        assert_eq!(meta.get("title"), Some("New"));
    }

    #[test]
    fn insert_replaces_existing_key() {
        let mut meta = Metadata::from_pairs(&[("title", "Old"), ("author", "Alice")]);
        meta.insert("title", "New");
        assert_eq!(meta.get("title"), Some("New"));
        assert_eq!(meta.get("author"), Some("Alice"));
    }

    #[test]
    fn insert_appends_new_key() {
        let mut meta = Metadata::default();
        meta.insert("title", "Fresh");
        assert_eq!(meta.entries.len(), 1);
        assert_eq!(meta.get("title"), Some("Fresh"));
    }

    #[test]
    fn metadata_default_is_empty() {
        let m = Metadata::default();
        assert!(m.is_empty());
        assert_eq!(m.len(), 0);
    }

    #[test]
    fn write_metadata_no_trailing_null() {
        let meta = Metadata::single("title", "Hello");
        let bytes = write_metadata(&meta).unwrap();
        // Last byte should NOT be a null — the content has no trailing terminator.
        assert_ne!(bytes.last(), Some(&0));
    }
}
